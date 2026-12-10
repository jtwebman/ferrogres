//! Inlining of simple SQL-language functions (src/backend/optimizer/util/
//! clauses.c `inline_function`): a call of a function whose body is a
//! single `SELECT expr` becomes that expression with the arguments put in
//! for its parameters, when that can't change the result (volatility,
//! strictness, arguments used more than once). Done on the analyzed query
//! before planning, as `eval_const_expressions` does.
//!
//! Set-returning SQL functions in FROM are inlined as subqueries
//! ([`inline_srfs`], `inline_function_in_from`) at the end of rewriting.
//!
//! Not here: constant folding (stock folds the inlined expression, so a
//! constant error like `1/0` comes from planning), and the CollateExpr
//! stock adds when the body's collation differs from the call's (we don't
//! inline those).

use crate::analyze::{CoercionContext, Cx, FnParams};
use crate::exec::sqlfunc::add_context;
use crate::nodes::*;
use catalog::{CatalogSnapshot, SearchPath};
use errors::{Arg, Msg, Result, error, sqlstate};
use parser::ast::CoercionForm;
use storage::Oid;

/// Inline in every expression of `q` and of the queries nested in it.
pub(crate) fn inline_query(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    user: Option<Oid>,
    q: &mut Query,
) -> Result<()> {
    for e in q.exprs_mut() {
        inline_expr(cat, sp, dt, user, e, &mut Vec::new())?;
    }
    for rte in &mut q.rtable {
        match &mut rte.kind {
            RteKind::Subquery(sq) => inline_query(cat, sp, dt, user, sq)?,
            // preprocess_function_rtes' eval_const_expressions (a function
            // returning a set is inline_srfs')
            RteKind::Function { functions, .. } => {
                for f in functions {
                    if matches!(&f.funcexpr, Expr::Func(fe) if !fe.funcretset) {
                        inline_expr(cat, sp, dt, user, &mut f.funcexpr, &mut Vec::new())?;
                    }
                }
            }
            _ => {}
        }
    }
    for c in &mut q.cte_list {
        inline_query(cat, sp, dt, user, &mut c.query)?;
    }
    Ok(())
}

/// Inline the SQL functions `e` calls (`expression_planner`'s part).
pub(crate) fn inline_one(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    e: &mut Expr,
) -> Result<()> {
    inline_expr(cat, sp, dt, None, e, &mut Vec::new())
}

/// The body of SQL function `funcid` over `args`, for calls that never pass
/// NULL (so a strict function's body needn't be strict).
pub(crate) fn inline_call_lax(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    funcid: Oid,
    rettype: Oid,
    args: &[Expr],
) -> Result<Option<Expr>> {
    inline_function(cat, sp, dt, None, funcid, rettype, (0, 0), args, true)
}

fn inline_expr(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    user: Option<Oid>,
    e: &mut Expr,
    active: &mut Vec<Oid>,
) -> Result<()> {
    if let Expr::SubLink(s) = e {
        inline_query(cat, sp, dt, user, &mut s.subselect)?;
        s.volatile_test |= (s.testexpr.as_ref()).is_some_and(|t| volatility(cat, t) == b'v');
    }
    for c in e.children_mut() {
        inline_expr(cat, sp, dt, user, c, active)?;
    }
    let call = match e {
        Expr::Func(f) if !f.funcretset => Some((
            f.funcid,
            f.funcresulttype,
            f.funccollid,
            f.inputcollid,
            f.args.clone(),
            Some(&*f),
        )),
        Expr::Op(o) if o.kind == OpKind::Op => Some((
            o.opfuncid,
            o.opresulttype,
            o.opcollid,
            o.inputcollid,
            o.args.clone(),
            None,
        )),
        _ => None,
    };
    let Some((funcid, rettype, collid, inputcollid, args, fe)) = call else {
        return Ok(());
    };
    let args = match fe {
        Some(f) => crate::exec::expr::expand_function_arguments(cat, f)?,
        None => args,
    };
    if active.contains(&funcid) {
        return Ok(());
    }
    // simplify_function tries evaluate_function before inline_function:
    // an immutable call with constant arguments is run (as a SQL function,
    // with its CONTEXT line) when constants are folded.
    if !args.is_empty()
        && args.iter().all(|a| matches!(a, Expr::Const(_)))
        && cat
            .proc(funcid)
            .is_some_and(|p| p.provolatile == b'i' && p.prorettype != catalog::pseudo::RECORD)
    {
        return Ok(());
    }
    if let Some(mut new) = inline_function(
        cat,
        sp,
        dt,
        user,
        funcid,
        rettype,
        (collid, inputcollid),
        &args,
        false,
    )? {
        active.push(funcid);
        let r = inline_expr(cat, sp, dt, user, &mut new, active);
        active.pop();
        r?;
        *e = new;
    }
    Ok(())
}

/// `provolatile` of the functions an expression calls, at most.
pub(crate) fn volatility(cat: &CatalogSnapshot, e: &Expr) -> u8 {
    let rank = |v: u8| match v {
        b'i' => 0,
        b's' => 1,
        _ => 2,
    };
    let mut worst = b'i';
    let mut see = |v: u8| {
        if rank(v) > rank(worst) {
            worst = v;
        }
    };
    let pv = |f: Oid| cat.proc(f).map_or(b'v', |p| p.provolatile);
    walk_expr(e, 0, &mut |e, _| {
        match e {
            Expr::Func(f) => see(pv(f.funcid)),
            Expr::Op(o) => see(pv(o.opfuncid)),
            Expr::ScalarArrayOp(o) => see(pv(o.opfuncid)),
            Expr::CoerceViaIO(c) => {
                for t in [c.arg.typ(), c.resulttype] {
                    if let Some(ty) = cat.typ(t) {
                        see(pv(ty.typinput));
                        see(pv(ty.typoutput));
                    }
                }
            }
            Expr::SqlValueFunction(_) => see(b's'),
            // matches clauses.c contain_mutable_functions_walker on JsonExpr
            Expr::JsonExpr(j) => {
                let mutable = match &j.path_spec {
                    Expr::Const(c) => c.value.as_ref().is_some_and(|d| {
                        use types::typoid::{DATE, TIME, TIMESTAMP, TIMESTAMPTZ, TIMETZ};
                        let vars: Vec<_> = (j.passing_names.iter().cloned())
                            .zip(j.passing_values.iter().map(|v| match v.typ() {
                                DATE | TIME | TIMESTAMP => Some(false),
                                TIMETZ | TIMESTAMPTZ => Some(true),
                                _ => None,
                            }))
                            .collect();
                        types::jsonpath::decode(d.as_bytes())
                            .is_ok_and(|p| types::jsonpath::jsp_is_mutable(&p, &vars))
                    }),
                    _ => true,
                };
                if mutable {
                    see(b's');
                }
            }
            Expr::NextValue(_) => see(b'v'),
            Expr::SubLink(_) | Expr::SubPlan(_) => {}
            _ => {}
        }
        true
    });
    worst
}

/// `contain_context_dependent_node` (clauses.c): a CaseTestExpr outside the
/// CASE (or ArrayCoerceExpr element expression) it belongs to.
fn context_dependent(e: &Expr, ok: bool) -> bool {
    match e {
        Expr::CaseTest(_) => !ok,
        Expr::Case(c) if c.arg.is_some() => {
            e.children().into_iter().any(|c| context_dependent(c, true))
        }
        Expr::ArrayCoerce(a) => {
            context_dependent(&a.arg, ok) || context_dependent(&a.elemexpr, true)
        }
        Expr::JsonConstructor(j) => {
            j.args.iter().any(|a| context_dependent(a, ok))
                || j.func.as_ref().is_some_and(|f| context_dependent(f, ok))
                || j.coercion
                    .as_ref()
                    .is_some_and(|c| context_dependent(c, true))
        }
        _ => e.children().into_iter().any(|c| context_dependent(c, ok)),
    }
}

/// `contain_nonstrict_functions`.
pub(crate) fn has_nonstrict(cat: &CatalogSnapshot, e: &Expr) -> bool {
    let strict = |f: Oid| cat.proc(f).is_some_and(|p| p.proisstrict);
    let mut found = false;
    walk_expr(e, 0, &mut |e, _| {
        found |= match e {
            Expr::Func(f) => !strict(f.funcid),
            Expr::Op(o) => o.kind != OpKind::Op || !strict(o.opfuncid),
            Expr::ScalarArrayOp(_)
            | Expr::Bool(_)
            | Expr::Case(_)
            | Expr::CaseTest(_)
            | Expr::Coalesce(_)
            | Expr::MinMax(_)
            | Expr::Array(_)
            | Expr::SubscriptingRef(_)
            | Expr::NullTest(_)
            | Expr::BooleanTest(_)
            | Expr::CoerceToDomain(_)
            | Expr::Aggref(_)
            | Expr::WindowFunc(_)
            | Expr::SubLink(_)
            | Expr::SubPlan(_) => true,
            _ => false,
        };
        // ArrayCoerceExpr is strict at the array level.
        !matches!(e, Expr::ArrayCoerce(_))
    });
    found
}

/// `inline_function`: the inlined expression, or `None` to keep the call.
#[allow(clippy::too_many_arguments)]
fn inline_function(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    user: Option<Oid>,
    funcid: Oid,
    rettype: Oid,
    (collid, inputcollid): (Oid, Oid),
    args: &[Expr],
    lax: bool,
) -> Result<Option<Expr>> {
    let Some(p) = cat.proc(funcid) else {
        return Ok(None);
    };
    if p.prolang != catalog::SQL_LANGUAGE_ID
        || p.prosecdef
        || p.proconfig.is_some()
        || p.proretset
        || p.prokind != b'f'
        || p.prorettype == catalog::pseudo::RECORD
        || cat.typ(rettype).is_none()
        || args.len() != p.pronargs as usize
    {
        return Ok(None);
    }
    // matches optimizer/util/clauses.c inline_function: no EXECUTE, no
    // inlining (the call then fails at run time)
    if let Some(u) = user
        && !cat.is_superuser(u)
        && !cat.object_aclcheck(1255, funcid, u, catalog::ACL_EXECUTE)
    {
        return Ok(None);
    }
    let during = |e: errors::PgError| {
        add_context(
            e,
            Msg {
                id: "SQL function \"%s\" during inlining",
                args: vec![Arg::from(&p.proname)],
            },
        )
    };
    let mut argtypes = p.proargtypes.clone();
    for (t, a) in argtypes.iter_mut().zip(args) {
        if crate::analyze::is_polymorphic(*t) {
            *t = a.typ();
        }
    }
    let params = FnParams {
        fname: p.proname.clone(),
        argtypes,
        argnames: crate::exec::sqlfunc::input_arg_names(p),
        collation: inputcollid,
    };
    let query = match cat.proc_sqlbody(funcid) {
        Some(Some(b)) => {
            let mut qs = crate::nodes::read::string_to_body(b).map_err(during)?;
            if qs.len() != 1 {
                return Ok(None);
            }
            qs.pop().unwrap()
        }
        Some(None) => return Ok(None),
        None => {
            let raws = parser::raw_parser(&p.prosrc, Default::default(), &mut Vec::new()).map_err(
                |mut e| {
                    internal_pos(&mut e, &p.prosrc);
                    during(e)
                },
            )?;
            if raws.len() != 1 || !crate::handles(&raws[0].stmt) {
                return Ok(None);
            }
            let cx = Cx {
                cat,
                sp,
                dt,
                sql: &p.prosrc,
                params: Some(&params),
                warnings: Default::default(),
                opened: Default::default(),
            };
            crate::analyze::analyze(&cx, &raws[0].stmt).map_err(|mut e| {
                internal_pos(&mut e, &p.prosrc);
                during(e)
            })?
        }
    };
    let mut srf = false;
    for t in &query.target_list {
        walk_expr(&t.expr, 0, &mut |e, _| {
            srf |= matches!(e, Expr::Func(f) if f.funcretset);
            true
        });
    }
    let mut sublinks = false;
    walk_query(&query, 0, &mut |e, _| {
        sublinks |= matches!(e, Expr::SubLink(_));
        true
    });
    let simple = query.command_type == CmdType::Select
        && !query.has_aggs
        && !query.has_window_funcs
        && !srf
        && !sublinks
        && query.cte_list.is_empty()
        && query.rtable.is_empty()
        && query.jointree.fromlist.is_empty()
        && query.jointree.quals.is_none()
        && query.group_clause.is_empty()
        && query.having_qual.is_none()
        && query.window_clause.is_empty()
        && query.distinct_clause.is_empty()
        && query.sort_clause.is_empty()
        && query.limit_offset.is_none()
        && query.limit_count.is_none()
        && query.set_operations.is_none()
        && query.target_list.len() == 1;
    if !simple {
        return Ok(None);
    }
    // check_sql_fn_retval: coerce to the result type.
    let cx = Cx {
        cat,
        sp,
        dt,
        sql: "",
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    if cat.typ(rettype).is_some_and(|t| t.typtype == b'p')
        && rettype != crate::exec::typeio::oid::VOID
        && rettype != catalog::pseudo::RECORD
    {
        return Err(during(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "return type %s is not supported for SQL functions",
            cx.format_type(rettype)
        )));
    }
    let body = query.target_list[0].expr.clone();
    let bt = body.typ();
    // A VOID function inlines only as a redirection to another VOID
    // expression; a composite one only as an expression of its type (not
    // a row of columns).
    if (rettype == crate::exec::typeio::oid::VOID
        || cat.typ(rettype).is_some_and(|t| t.typrelid != 0))
        && bt != rettype
    {
        return Ok(None);
    }
    let Some(mut new) = cx.coerce_to_target_type(
        body,
        bt,
        rettype,
        -1,
        CoercionContext::Assignment,
        CoercionForm::ImplicitCast,
        -1,
    )?
    else {
        return Err(during(
            error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "return type mismatch in function declared to return %s",
                cx.format_type(rettype)
            )
            .detail(
                "Actual return type is %s.",
                vec![Arg::from(cx.format_type(bt))],
            ),
        ));
    };
    crate::analyze::collate::assign_expr_collations(cat, &mut new);
    if new.typ() != rettype {
        return Ok(None);
    }
    let v = volatility(cat, &new);
    if (p.provolatile == b'i' && v != b'i') || (p.provolatile == b's' && v == b'v') {
        return Ok(None);
    }
    if p.proisstrict && !lax && has_nonstrict(cat, &new) {
        return Ok(None);
    }
    // a bare CaseTestExpr in an argument would end up in the wrong CASE
    if args.iter().any(|a| context_dependent(a, false)) {
        return Ok(None);
    }
    // Each parameter's uses.
    let mut uses = vec![0usize; args.len()];
    walk_expr(&new, 0, &mut |e, _| {
        if let Expr::Param(pm) = e
            && pm.paramkind == ParamKind::Extern
            && let Some(u) = uses.get_mut(pm.paramid.wrapping_sub(1))
        {
            *u += 1;
        }
        true
    });
    for (i, &n) in uses.iter().enumerate() {
        if n == 0 && p.proisstrict && !lax {
            return Ok(None);
        }
        if n > 1 {
            // cost_qual_eval > 10 * cpu_operator_cost, subplans, volatility.
            let mut cost = 0.0f32;
            let mut sub = false;
            walk_expr(&args[i], 0, &mut |e, _| {
                match e {
                    Expr::Func(f) => cost += cat.proc(f.funcid).map_or(1.0, |p| p.procost),
                    Expr::Op(o) => cost += cat.proc(o.opfuncid).map_or(1.0, |p| p.procost),
                    Expr::SubLink(_) | Expr::SubPlan(_) => sub = true,
                    _ => {}
                }
                true
            });
            if sub || cost > 10.0 || volatility(cat, &args[i]) == b'v' {
                return Ok(None);
            }
        }
    }
    let ecoll = new.collation();
    if collid != 0 && ecoll != 0 && ecoll != collid {
        return Ok(None);
    }
    substitute(&mut new, args);
    Ok(Some(new))
}

/// `substitute_actual_parameters`.
fn substitute(e: &mut Expr, args: &[Expr]) {
    if let Expr::Param(p) = e
        && p.paramkind == ParamKind::Extern
        && let Some(a) = args.get(p.paramid.wrapping_sub(1))
    {
        *e = a.clone();
        return;
    }
    for c in e.children_mut() {
        substitute(c, args);
    }
}

/// `preprocess_function_rtes` / `inline_function_in_from` (clauses.c):
/// each FROM function of `q` (and of the queries nested in it) that can be
/// inlined becomes its body as a subquery, which the planner then pulls
/// up. `rir` finishes rewriting a body (views, row security). `user`: who
/// must have EXECUTE (stock doesn't inline otherwise; `None`: no check).
/// Stock does this at plan time; we do it at the end of rewriting, after
/// views are expanded, so the functions views call are inlined too.
pub(crate) fn inline_srfs(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    user: Option<Oid>,
    q: &mut Query,
    rir: &mut dyn FnMut(&mut Query) -> Result<()>,
) -> Result<()> {
    inline_srfs_in(cat, sp, dt, user, q, rir, &mut Vec::new())
}

fn inline_srfs_in(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    user: Option<Oid>,
    q: &mut Query,
    rir: &mut dyn FnMut(&mut Query) -> Result<()>,
    active: &mut Vec<Oid>,
) -> Result<()> {
    errors::check_stack_depth()?;
    for rte in &mut q.rtable {
        if let Some((funcid, mut sub)) = inline_in_from(cat, sp, dt, user, &rte.kind, active)? {
            rir(&mut sub)?;
            // ponytail: a function met again inside its own body stays a
            // call (stock inlines until the stack depth check fails)
            active.push(funcid);
            let r = inline_srfs_in(cat, sp, dt, user, &mut sub, rir, active);
            active.pop();
            r?;
            rte.kind = RteKind::Subquery(Box::new(sub));
            rte.security_barrier = false;
        } else if let RteKind::Subquery(sq) = &mut rte.kind {
            inline_srfs_in(cat, sp, dt, user, sq, rir, active)?;
        }
    }
    for c in &mut q.cte_list {
        inline_srfs_in(cat, sp, dt, user, &mut c.query, rir, active)?;
    }
    let mut res = Ok(());
    for e in q.exprs_mut() {
        crate::rewrite::sublinks_mut(e, &mut |s| {
            if res.is_ok() {
                res = inline_srfs_in(cat, sp, dt, user, s, rir, active);
            }
        });
    }
    res
}

/// `inline_function_in_from` for one range table entry: the function and
/// the query replacing it (parameters substituted), if it can be inlined.
fn inline_in_from(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    user: Option<Oid>,
    kind: &RteKind,
    active: &[Oid],
) -> Result<Option<(Oid, Query)>> {
    let RteKind::Function {
        functions,
        ordinality: false,
    } = kind
    else {
        return Ok(None);
    };
    let [rtfunc] = &functions[..] else {
        return Ok(None);
    };
    let Expr::Func(fexpr) = &rtfunc.funcexpr else {
        return Ok(None);
    };
    let funcid = fexpr.funcid;
    if active.contains(&funcid) {
        return Ok(None);
    }
    let args = crate::exec::expr::expand_function_arguments(cat, fexpr)?;
    // volatile arguments could run more than once; sub-selects would move
    // down a level
    let mut sublinks = false;
    for a in &args {
        walk_expr(a, 0, &mut |e, _| {
            sublinks |= matches!(e, Expr::SubLink(_) | Expr::SubPlan(_));
            true
        });
    }
    if sublinks || args.iter().any(|a| volatility(cat, a) == b'v') {
        return Ok(None);
    }
    // (the call then fails at run time)
    if let Some(u) = user
        && !cat.is_superuser(u)
        && !cat.object_aclcheck(1255, funcid, u, catalog::ACL_EXECUTE)
    {
        return Ok(None);
    }
    let Some(p) = cat.proc(funcid) else {
        return Ok(None);
    };
    if p.proconfig.is_some() {
        return Ok(None);
    }
    let during = |e: errors::PgError| {
        add_context(
            e,
            Msg {
                id: "SQL function \"%s\" during inlining",
                args: vec![Arg::from(&p.proname)],
            },
        )
    };
    let mut argtypes = p.proargtypes.clone();
    for (t, a) in argtypes.iter_mut().zip(&args) {
        if crate::analyze::is_polymorphic(*t) {
            *t = a.typ();
        }
    }
    let params = FnParams {
        fname: p.proname.clone(),
        argtypes,
        argnames: crate::exec::sqlfunc::input_arg_names(p),
        collation: fexpr.inputcollid,
    };
    let analyze_src = |src: &str| -> Result<Option<Query>> {
        let raws =
            parser::raw_parser(src, Default::default(), &mut Vec::new()).map_err(|mut e| {
                internal_pos(&mut e, src);
                during(e)
            })?;
        if raws.len() != 1 || !crate::handles(&raws[0].stmt) {
            return Ok(None);
        }
        let cx = Cx {
            cat,
            sp,
            dt,
            sql: src,
            params: Some(&params),
            warnings: Default::default(),
            opened: Default::default(),
        };
        let q = crate::analyze::analyze(&cx, &raws[0].stmt).map_err(|mut e| {
            internal_pos(&mut e, src);
            during(e)
        })?;
        Ok(Some(q))
    };
    // SupportRequestInlineInFrom: only regress.c's
    // test_inline_in_from_support_func (written for foo_from_bar)
    let support = cat.proc(p.prosupport).is_some_and(|s| {
        s.prolang == catalog::C_LANGUAGE_ID
            && s.prosrc == "test_inline_in_from_support_func"
            && (s.probin.as_deref()).is_some_and(crate::funccmds::is_regress_library)
    });
    let mut query = if support {
        // ponytail: stock's WARNINGs for unexpected arguments left out
        let text = |e: &Expr| match e {
            Expr::Const(c) if c.consttype == types::typoid::TEXT => c
                .value
                .as_ref()
                .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned()),
            _ => None,
        };
        let (Some(col), Some(tab), Some(filter)) = (
            args.first().and_then(text),
            args.get(1).and_then(text),
            args.get(2),
        ) else {
            return Ok(None);
        };
        let qi = |s: &str| guc::quote_identifier(s, false);
        let mut sql = format!("SELECT {}::text FROM {}", qi(&col), qi(&tab));
        if !matches!(filter, Expr::Const(c) if c.value.is_none()) {
            sql.push_str(&format!(" WHERE {}::text = $3", qi(&col)));
        }
        match analyze_src(&sql)? {
            Some(q) => q,
            None => return Ok(None),
        }
    } else {
        // inline_sql_function_in_from
        if !fexpr.funcretset
            || p.prolang != catalog::SQL_LANGUAGE_ID
            || p.prokind != b'f'
            || p.proisstrict
            || p.provolatile == b'v'
            || p.prorettype == crate::exec::typeio::oid::VOID
            || p.prosecdef
            || !p.proretset
            || args.len() != p.pronargs as usize
        {
            return Ok(None);
        }
        match cat.proc_sqlbody(funcid) {
            Some(Some(b)) => {
                let mut qs = crate::nodes::read::string_to_body(b).map_err(during)?;
                if qs.len() != 1 {
                    return Ok(None);
                }
                let mut q = qs.pop().unwrap();
                crate::rewrite::complete(cat, sp, &mut q)?;
                q
            }
            Some(None) => return Ok(None),
            None => match analyze_src(&p.prosrc)? {
                Some(q) => q,
                None => return Ok(None),
            },
        }
    };
    if query.command_type != CmdType::Select || query.utility.is_some() {
        return Ok(None);
    }
    crate::analyze::collate::assign_query_collations(cat, &mut query);
    crate::aclchk::mark(cat, &mut query, None);
    if !support
        && !fit_result(cat, sp, dt, p, fexpr.funcresulttype, rtfunc, &mut query).map_err(during)?
    {
        return Ok(None);
    }
    substitute_query(&mut query, &args, 1);
    Ok(Some((funcid, query)))
}

/// `check_sql_fn_retval` for an inlined body: its columns coerced to the
/// function's result columns (NULLs for dropped ones). False when it
/// returns one composite value rather than the row's columns.
fn fit_result(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    dt: &types::DateTimeConfig,
    p: &catalog::PgProc,
    rettype: Oid,
    rtfunc: &RangeTblFunction,
    q: &mut Query,
) -> Result<bool> {
    let cx = Cx {
        cat,
        sp,
        dt,
        sql: "",
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let cols: Option<Vec<Option<(Oid, i32)>>> = if rtfunc.coldefs.is_empty() {
        crate::exec::sqlfunc::result_columns(cat, p, rettype)
    } else {
        Some(rtfunc.coldefs.iter().map(|c| Some((c.1, c.2))).collect())
    };
    if (cols.iter().flatten().flatten()).any(|c| crate::analyze::is_polymorphic(c.0)) {
        return Ok(false);
    }
    let setops = q.set_operations.is_some();
    let Some(pr) =
        crate::exec::sqlfunc::check_retval(&cx, Some(q), rettype, cols.as_deref(), p.prokind)?
    else {
        return Ok(false);
    };
    if (rettype == catalog::pseudo::RECORD || cx.is_complex(rettype)) && !pr.tuple {
        return Ok(false);
    }
    let slots: Vec<bool> = match (&cols, pr.tuple) {
        (Some(c), true) => c.iter().map(Option::is_none).collect(),
        _ => vec![false; pr.exprs.len()],
    };
    // coerce_fn_result_column: a column is coerced in place when the tlist
    // may change, else (set operation, sort/group column) in an upper
    // projection query reading the body as `unnamed_subquery`, as are
    // dropped columns' NULLs (check_sql_stmt_retval tlist_coercion_finished)
    let orig: Vec<Expr> = (q.target_list.iter())
        .filter(|t| !t.resjunk)
        .map(|t| t.expr.clone())
        .collect();
    let mut exprs = pr.exprs.into_iter();
    let mut src = q.target_list.iter_mut().filter(|t| !t.resjunk).enumerate();
    let mut upper = Vec::new();
    let mut nontrivial = false;
    for dropped in slots {
        let resno = upper.len() as i16 + 1;
        let (expr, resname) = if dropped {
            nontrivial = true;
            (crate::analyze::null_const(types::typoid::INT4), None)
        } else {
            let (Some(mut e), Some((i, t))) = (exprs.next(), src.next()) else {
                return Ok(false);
            };
            let bare = matches!(&e, Expr::Var(v) if v.varattno as usize == i + 1);
            if !setops && t.ressortgroupref == 0 {
                if !bare {
                    // the coercion reads the body's column i as Var (1, i)
                    put_columns(&mut e, &orig);
                    t.expr = e;
                }
                let x = &t.expr;
                e = crate::analyze::var(1, t.resno, x.typ(), x.typmod(), x.collation());
            } else if !bare {
                nontrivial = true;
            }
            (e, t.resname.clone())
        };
        upper.push(TargetEntry {
            expr,
            resno,
            resname,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: false,
        });
    }
    if nontrivial {
        let colnames = (q.target_list.iter())
            .filter(|t| !t.resjunk)
            .map(|t| t.resname.clone().unwrap_or_default())
            .collect();
        let has_row_security = q.has_row_security;
        let body = std::mem::replace(q, crate::analyze::empty_query(CmdType::Select));
        q.rtable.push(RangeTblEntry::new(
            RteKind::Subquery(Box::new(body)),
            None,
            Alias {
                aliasname: "unnamed_subquery".into(),
                colnames,
            },
        ));
        q.jointree.fromlist.push(JoinNode::Rel(1));
        q.target_list = upper;
        q.has_row_security = has_row_security;
    }
    Ok(true)
}

/// Replace the Vars `(1, i)` of a result coercion by column i's expression.
fn put_columns(e: &mut Expr, cols: &[Expr]) {
    if let Expr::Var(v) = e
        && let Some(c) = cols.get((v.varattno as usize).wrapping_sub(1))
    {
        *e = c.clone();
        return;
    }
    for c in e.children_mut() {
        put_columns(c, cols);
    }
}

/// `substitute_actual_parameters_in_from`: the parameters of a body
/// inlined `up` levels below the call become the call's arguments.
fn substitute_query(q: &mut Query, args: &[Expr], up: u32) {
    for e in q.exprs_mut() {
        substitute_up(e, args, up);
    }
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            substitute_query(sq, args, up + 1);
        }
    }
    for c in &mut q.cte_list {
        substitute_query(&mut c.query, args, up + 1);
    }
}

fn substitute_up(e: &mut Expr, args: &[Expr], up: u32) {
    if let Expr::Param(p) = e
        && p.paramkind == ParamKind::Extern
        && let Some(a) = args.get(p.paramid.wrapping_sub(1))
    {
        *e = a.clone();
        adjust_levels(e, up as i32, 0);
        return;
    }
    if let Expr::SubLink(s) = e {
        substitute_query(&mut s.subselect, args, up + 1);
    }
    for c in e.children_mut() {
        substitute_up(c, args, up);
    }
}

/// sql_inline_error_callback: a cursor position inside the function body
/// becomes an internal position in its source text.
fn internal_pos(e: &mut errors::PgError, prosrc: &str) {
    if let Some(p) = e.position.take().filter(|&p| p > 0) {
        e.internal_position = Some(p);
        e.internal_query = Some(prosrc.to_string());
    }
}
