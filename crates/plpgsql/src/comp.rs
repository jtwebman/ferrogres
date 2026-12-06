//! Compiling a function (pl_comp.c `plpgsql_compile_callback`,
//! `plpgsql_compile_inline`) and the validator (pl_handler.c
//! `plpgsql_validator`).

use crate::gram::{BOOL, Compiler, FnProps, RECORD};
use crate::nodes::*;
use crate::{VOID, add_context};
use catalog::{CatalogSnapshot, PgProc, SearchPath};
use errors::{Arg, Msg, PgError, Result, error, sqlstate};
use query::QueryCtx;
use query::spi::FnCall;
use storage::Oid;

pub const TRIGGER: Oid = 2279;
pub(crate) const EVENT_TRIGGER: Oid = 3838;
const NAME: Oid = 19;
const OID: Oid = 26;
const TEXTARRAY: Oid = 1009;

/// The `plpgsql.*` settings.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub resolve: Resolve,
    pub print_strict_params: bool,
    /// `plpgsql.extra_warnings` / `plpgsql.extra_errors` (XCHECK_ bits).
    pub extra_warnings: u8,
    pub extra_errors: u8,
}

pub const XCHECK_SHADOWVAR: u8 = 1 << 1;
pub const XCHECK_TOOMANYROWS: u8 = 1 << 2;
pub const XCHECK_STRICTMULTIASSIGNMENT: u8 = 1 << 3;

/// `plpgsql_extra_checks_check_hook`'s parse of a check list.
// matches src/pl/plpgsql/src/pl_handler.c plpgsql_extra_checks_check_hook
fn extra_checks(v: Option<&str>) -> u8 {
    let v = v.unwrap_or("none").trim();
    if v.eq_ignore_ascii_case("all") {
        return !0;
    }
    v.split(',')
        .map(|t| match t.trim().to_ascii_lowercase().as_str() {
            "shadowed_variables" => XCHECK_SHADOWVAR,
            "too_many_rows" => XCHECK_TOOMANYROWS,
            "strict_multi_assignment" => XCHECK_STRICTMULTIASSIGNMENT,
            _ => 0,
        })
        .fold(0, |a, b| a | b)
}

impl Options {
    pub fn from_guc(g: &dyn query::GucCell) -> Options {
        let g = g.guc();
        Options {
            resolve: match g.get("plpgsql.variable_conflict").as_deref() {
                Some("use_variable") => Resolve::Variable,
                Some("use_column") => Resolve::Column,
                _ => Resolve::Error,
            },
            print_strict_params: matches!(
                g.get("plpgsql.print_strict_params").as_deref(),
                Some("on" | "true")
            ),
            extra_warnings: extra_checks(g.get("plpgsql.extra_warnings").as_deref()),
            extra_errors: extra_checks(g.get("plpgsql.extra_errors").as_deref()),
        }
    }
}

pub fn is_polymorphic(t: Oid) -> bool {
    matches!(
        t,
        2283 | 2277 | 2776 | 3500 | 3831 | 4537 | 5077 | 5078 | 5079 | 5080 | 4538
    )
}

/// `cfunc_resolve_polymorphic_argtypes`: polymorphic argument types for
/// the validator (`call` = `None`: stand-ins) or from the call's actual
/// input types.
fn resolve_polymorphic(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    types: &mut [Oid],
    modes: &[u8],
    call: Option<&FnCall>,
    fname: &str,
) -> Result<()> {
    let Some(call) = call else {
        for t in types.iter_mut() {
            *t = match *t {
                2283 | 2776 | 3500 | 5077 | 5079 => 23,
                2277 | 5078 => 1007,
                3831 | 5080 => 3904,
                4537 | 4538 => 4451,
                t => t,
            };
        }
        return Ok(());
    };
    // matches src/backend/utils/fmgr/funcapi.c resolve_polymorphic_argtypes:
    // inputs take the call's argument types; outputs are deduced from
    // them, per family (anyelement & co., anycompatible & co.).
    // Slots: element, array, range, multirange.
    fn slot(t: Oid) -> Option<(usize, usize)> {
        Some(match t {
            2283 | 2776 | 3500 => (0, 0),
            2277 => (0, 1),
            3831 => (0, 2),
            4537 => (0, 3),
            5077 | 5079 => (1, 0),
            5078 => (1, 1),
            5080 => (1, 2),
            4538 => (1, 3),
            _ => return None,
        })
    }
    let mut actual = [[0 as Oid; 4]; 2];
    let mut want = [[false; 4]; 2];
    let mut inargno = 0;
    for (i, t) in types.iter_mut().enumerate() {
        let m = modes.get(i).copied().unwrap_or(b'i');
        let out = matches!(m, b'o' | b't');
        if let Some((f, k)) = slot(*t) {
            if out {
                want[f][k] = true;
            } else {
                if actual[f][k] == 0 {
                    actual[f][k] = call.argtypes.get(inargno).copied().unwrap_or(0);
                    if actual[f][k] == 0 {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "could not determine actual argument type for polymorphic function \"%s\"",
                            fname
                        ));
                    }
                }
                *t = actual[f][k];
            }
        }
        if !out {
            inargno += 1;
        }
    }
    let undetermined = || {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not determine polymorphic type"
        )
    };
    for f in 0..2 {
        let a = &mut actual[f];
        // resolve_anyelement_from_others (from the array; ranges: no
        // catalog support yet)
        if (want[f][0] || want[f][1]) && a[0] == 0 {
            // matches funcapi.c resolve_anyelement_from_others: array,
            // then range, then multirange
            let not_a = |what: &'static str, declared: &'static str, t: Oid| {
                error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "argument declared %s is not %s but type %s",
                    declared,
                    what,
                    query::analyze::format_type_be(cat, sp, t)
                )
            };
            if a[1] != 0 {
                let base = cat.base_type(a[1]);
                a[0] = cat.element_type(base);
                if a[0] == 0 {
                    return Err(not_a("an array", "anyarray", base));
                }
            } else if a[2] != 0 {
                let base = cat.base_type(a[2]);
                a[0] = cat.get_range_subtype(base);
                if a[0] == 0 {
                    return Err(not_a("a range type", "anyrange", base));
                }
            } else if a[3] != 0 {
                let base = cat.base_type(a[3]);
                let range = cat.get_multirange_range(base);
                if range == 0 {
                    return Err(not_a("a multirange type", "anymultirange", base));
                }
                a[0] = cat.get_range_subtype(range);
            } else {
                return Err(undetermined());
            }
        }
        // resolve_anyarray_from_others
        if want[f][1] && a[1] == 0 {
            a[1] = cat.typ(a[0]).map_or(0, |e| e.typarray);
            if a[1] == 0 {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not find array type for data type %s",
                    query::analyze::format_type_be(cat, sp, a[0])
                ));
            }
        }
        if (want[f][2] && a[2] == 0) || (want[f][3] && a[3] == 0) {
            return Err(undetermined());
        }
    }
    for t in types.iter_mut() {
        if let Some((f, k)) = slot(*t) {
            *t = actual[f][k];
        }
    }
    Ok(())
}

/// The compile error callback (`plpgsql_compile_error_callback`): move a
/// position into the statement `sql` the body came from, or say where we
/// were.
fn compile_error(mut e: PgError, sql: Option<&str>, src: &str, fname: &str, line: i32) -> PgError {
    if let Some(sql) = sql {
        let orig = e
            .position
            .filter(|&p| p > 0)
            .or(e.internal_position.filter(|&p| p > 0));
        if let Some(orig) = orig {
            match query::funccmds::transpose(sql, src, orig) {
                Some(p) => {
                    e.position = Some(p);
                    e.internal_position = None;
                    e.internal_query = None;
                }
                None => {
                    e.position = None;
                    e.internal_position = Some(orig);
                    e.internal_query = Some(src.to_string());
                }
            }
            return e;
        }
    }
    add_context(
        e,
        Msg {
            id: "compilation of PL/pgSQL function \"%s\" near line %d",
            args: vec![Arg::from(fname), Arg::from(line)],
        },
    )
}

/// `plpgsql_compile` for function `p`: for a call (`call`), or for the
/// validator (`validator_sql`: the CREATE statement, for error positions).
pub fn compile(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    p: &PgProc,
    call: Option<&FnCall>,
    validator_sql: Option<&str>,
    opts: &Options,
    session: &query::Session,
) -> Result<Function> {
    let for_validator = validator_sql.is_some();
    let src = p.prosrc.as_str();
    let is_trigger = p.prorettype == TRIGGER && call.is_none();
    let is_event_trigger = p.prorettype == EVENT_TRIGGER && call.is_none();
    let props = FnProps {
        name: p.proname.clone(),
        retset: p.proretset,
        rettype: 0,
        prokind: p.prokind,
        out_param_varno: None,
        input_collation: call.map_or(0, |c| c.inputcollid),
        resolve_option: opts.resolve,
        print_strict_params: opts.print_strict_params,
        extra_warnings: opts.extra_warnings,
        extra_errors: opts.extra_errors,
    };
    let mut c = Compiler::new(cat, sp, src, props);
    c.check_syntax = for_validator;
    let mut r = compile_body(&mut c, p, call, for_validator, is_trigger, is_event_trigger);
    // The validator's compile is cached under the hash key of a plain call
    // without collation (funccache.c compute_function_hashkey), so such a
    // call keeps the signature format_procedure gave under CREATE's
    // search_path (an index build's restricted one would qualify it).
    if let Ok(f) = &mut r {
        crate::with_state(session, |st| {
            if for_validator {
                st.sigs.insert(p.oid, (p.clone(), f.fn_signature.clone()));
            } else if let Some(call) = call
                && call.inputcollid == 0
                && call.argtypes == p.proargtypes.as_slice()
                && let Some((q, sig)) = st.sigs.get(&p.oid)
                && q == p
            {
                f.fn_signature = sig.clone();
            }
        });
    }
    let line = c.sc.latest_lineno.get();
    // Stock's validator compile fills the function cache, so a call
    // after CREATE doesn't compile (or warn) again.
    if for_validator {
        for n in std::mem::take(&mut c.sc.notices) {
            let n = compile_error(n, validator_sql, src, &p.proname, line);
            session.notices.borrow_mut().push(n);
        }
    }
    r.map_err(|e| compile_error(e, validator_sql, src, &p.proname, line))
}

fn compile_body(
    c: &mut Compiler,
    p: &PgProc,
    call: Option<&FnCall>,
    for_validator: bool,
    is_trigger: bool,
    is_event_trigger: bool,
) -> Result<Function> {
    let cat = c.cat;
    let cx = query::analyze::Cx {
        cat,
        sp: c.sp,
        dt: query::exec::typeio::default_dt(),
        sql: "",
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let signature = query::funccmds::format_procedure(&cx, p.oid);
    c.ns_push(Some(&p.proname), LabelType::Block);
    let mut argvarnos = Vec::new();
    let mut out_vars = Vec::new();
    let rettype;
    let mut retistuple = false;
    let mut trig_varnos = Vec::new();
    if is_trigger || is_event_trigger {
        if !p.proargtypes.is_empty() {
            return Err(if is_trigger {
                error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "trigger functions cannot have declared arguments"
                )
                .hint(
                    "The arguments of the trigger can be accessed through TG_NARGS and TG_ARGV instead.",
                    vec![],
                )
            } else {
                error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "event trigger functions cannot have declared arguments"
                )
            });
        }
        let coll = c.f.input_collation;
        if is_trigger {
            rettype = 0;
            retistuple = true;
            trig_varnos.push(c.build_record("new", 0, None, RECORD, true));
            trig_varnos.push(c.build_record("old", 0, None, RECORD, true));
            for (n, t) in [
                ("tg_name", NAME),
                ("tg_when", crate::gram::TEXT),
                ("tg_level", crate::gram::TEXT),
                ("tg_op", crate::gram::TEXT),
                ("tg_relid", OID),
                ("tg_relname", NAME),
                ("tg_table_name", NAME),
                ("tg_table_schema", NAME),
                ("tg_nargs", crate::gram::INT4),
                ("tg_argv", TEXTARRAY),
            ] {
                let dt = c.build_datatype(t, -1, if t == OID || t == 23 { 0 } else { coll })?;
                trig_varnos.push(c.build_variable(n, 0, dt, true)?);
            }
        } else {
            rettype = VOID;
            for n in ["tg_event", "tg_tag"] {
                let dt = c.build_datatype(crate::gram::TEXT, -1, coll)?;
                trig_varnos.push(c.build_variable(n, 0, dt, true)?);
            }
        }
    } else {
        let mut types = p
            .proallargtypes
            .clone()
            .unwrap_or_else(|| p.proargtypes.clone());
        let modes = p.proargmodes.clone().unwrap_or_default();
        resolve_polymorphic(cat, c.sp, &mut types, &modes, call, &p.proname)?;
        for (i, &t) in types.iter().enumerate() {
            let buf = format!("${}", i + 1);
            let mode = modes.get(i).copied().unwrap_or(b'i');
            let dt = c.build_datatype(t, -1, c.f.input_collation)?;
            if dt.ttype == TType::Pseudo {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "PL/pgSQL functions cannot accept type %s",
                    c.format_type(t)
                ));
            }
            let name = p
                .proargnames
                .as_ref()
                .and_then(|n| n.get(i))
                .filter(|n| !n.is_empty())
                .cloned();
            let dno = c.build_variable(name.as_deref().unwrap_or(&buf), 0, dt, false)?;
            let kind = if matches!(c.datums[dno], Datum::Var(_)) {
                NsKind::Var
            } else {
                NsKind::Rec
            };
            if matches!(mode, b'i' | b'b' | b'v') {
                argvarnos.push(dno);
            }
            if matches!(mode, b'o' | b'b' | b't') {
                out_vars.push(dno);
            }
            add_parameter_name(c, kind, dno, &buf)?;
            if let Some(n) = &name {
                add_parameter_name(c, kind, dno, n)?;
            }
        }
        if out_vars.len() > 1 || (out_vars.len() == 1 && p.prokind == b'p') {
            let row = Row {
                refname: "(unnamed row)".into(),
                lineno: -1,
                fieldnames: out_vars
                    .iter()
                    .map(|&d| c.datums[d].refname().to_string())
                    .collect(),
                varnos: out_vars.clone(),
            };
            c.f.out_param_varno = Some(c.adddatum(Datum::Row(row)));
        } else if out_vars.len() == 1 {
            c.f.out_param_varno = Some(out_vars[0]);
        }
        let mut rt = p.prorettype;
        if is_polymorphic(rt) {
            rt = if for_validator {
                match rt {
                    2277 | 5078 => 1007,
                    3831 | 5080 => 3904,
                    4537 | 4538 => 4451,
                    _ => 23,
                }
            } else {
                match call.map(|c| c.rettype) {
                    Some(t) if t != 0 && !is_polymorphic(t) => t,
                    _ => {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "could not determine actual return type for polymorphic function \"%s\"",
                            &p.proname
                        ));
                    }
                }
            };
        }
        rettype = rt;
        let typ = cat.typ(rt);
        if typ.is_some_and(|t| t.typtype == b'p') && rt != VOID && rt != RECORD {
            return Err(if rt == TRIGGER || rt == EVENT_TRIGGER {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "trigger functions can only be called as triggers"
                )
            } else {
                error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "PL/pgSQL functions cannot return type %s",
                    c.format_type(rt)
                )
            });
        }
        retistuple = rt == RECORD || cat.typ(cat.base_type(rt)).is_some_and(|t| t.typrelid != 0);
        if is_polymorphic(p.prorettype) && out_vars.is_empty() {
            let dt = c.build_datatype(rt, -1, c.f.input_collation)?;
            c.build_variable("$0", 0, dt, true)?;
        }
    }
    c.f.rettype = rettype;
    let dt = c.build_datatype(BOOL, -1, 0)?;
    let found_varno = c.build_variable("found", 0, dt, true)?;
    let mut action = c.pl_function()?;
    if !out_vars.is_empty() || rettype == VOID || p.proretset {
        add_dummy_return(&mut action, c.f.out_param_varno);
    }
    let StmtKind::Block(block) = action.kind else {
        unreachable!()
    };
    Ok(Function {
        fn_signature: signature,
        fn_oid: p.oid,
        fn_prokind: p.prokind,
        fn_rettype: rettype,
        fn_retset: p.proretset,
        fn_retistuple: retistuple,
        fn_readonly: p.provolatile != b'v',
        fn_input_collation: c.f.input_collation,
        fn_argvarnos: argvarnos,
        out_param_varno: c.f.out_param_varno,
        found_varno,
        trig_varnos,
        resolve_option: c.f.resolve_option,
        print_strict_params: c.f.print_strict_params,
        datums: std::mem::take(&mut c.datums),
        exprs: std::mem::take(&mut c.exprs),
        ns: std::mem::take(&mut c.ns),
        action: block,
        action_lineno: action.lineno,
    })
}

/// `add_parameter_name`.
fn add_parameter_name(c: &mut Compiler, kind: NsKind, dno: Dno, name: &str) -> Result<()> {
    if ns_lookup(&c.ns, c.ns_top, true, name, None, None).is_some() {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "parameter name \"%s\" used more than once", name
        ));
    }
    c.ns_additem(kind, dno, name);
    Ok(())
}

/// `add_dummy_return`: a final RETURN for functions that may fall off
/// the end.
fn add_dummy_return(action: &mut Stmt, out: Option<Dno>) {
    let StmtKind::Block(b) = &mut action.kind else {
        return;
    };
    if b.exceptions.is_some() || b.label.is_some() {
        let inner = std::mem::replace(
            b,
            Block {
                label: None,
                initvarnos: Vec::new(),
                body: Vec::new(),
                exceptions: None,
            },
        );
        b.body.push(Stmt {
            lineno: action.lineno,
            kind: StmtKind::Block(inner),
        });
        action.lineno = 0;
    }
    if !matches!(
        b.body.last(),
        Some(Stmt {
            kind: StmtKind::Return { .. },
            ..
        })
    ) {
        b.body.push(Stmt {
            lineno: 0,
            kind: StmtKind::Return {
                expr: None,
                retvarno: out,
            },
        });
    }
}

/// `plpgsql_compile_inline`: a DO block.
pub fn compile_inline(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    src: &str,
    sql: &str,
    check_syntax: bool,
    opts: &Options,
    session: &query::Session,
) -> Result<Function> {
    let fname = "inline_code_block";
    let props = FnProps {
        name: fname.into(),
        retset: false,
        rettype: VOID,
        prokind: b'f',
        out_param_varno: None,
        input_collation: 0,
        resolve_option: opts.resolve,
        print_strict_params: opts.print_strict_params,
        extra_warnings: opts.extra_warnings,
        extra_errors: opts.extra_errors,
    };
    let mut c = Compiler::new(cat, sp, src, props);
    c.check_syntax = check_syntax;
    let r = (|| {
        c.ns_push(Some(fname), LabelType::Block);
        let dt = c.build_datatype(BOOL, -1, 0)?;
        let found_varno = c.build_variable("found", 0, dt, true)?;
        let mut action = c.pl_function()?;
        add_dummy_return(&mut action, None);
        let StmtKind::Block(block) = action.kind else {
            unreachable!()
        };
        Ok(Function {
            fn_signature: fname.into(),
            fn_oid: 0,
            fn_prokind: b'f',
            fn_rettype: VOID,
            fn_retset: false,
            fn_retistuple: false,
            fn_readonly: false,
            fn_input_collation: 0,
            fn_argvarnos: Vec::new(),
            out_param_varno: None,
            found_varno,
            trig_varnos: Vec::new(),
            resolve_option: c.f.resolve_option,
            print_strict_params: c.f.print_strict_params,
            datums: std::mem::take(&mut c.datums),
            exprs: std::mem::take(&mut c.exprs),
            ns: std::mem::take(&mut c.ns),
            action: block,
            action_lineno: action.lineno,
        })
    })();
    let line = c.sc.latest_lineno.get();
    for n in std::mem::take(&mut c.sc.notices) {
        let n = compile_error(n, Some(sql), src, fname, line);
        session.notices.borrow_mut().push(n);
    }
    r.map_err(|e| compile_error(e, Some(sql), src, fname, line))
}

/// `plpgsql_validator` for the new function `p` (statement `sql`).
pub fn validate(ctx: &QueryCtx, cat: &CatalogSnapshot, sql: &str, p: &PgProc) -> Result<()> {
    let sp = ctx.search_path;
    let cx = query::analyze::Cx {
        cat,
        sp,
        dt: ctx.dt,
        sql: "",
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let is_pseudo = |t: Oid| cat.typ(t).is_some_and(|t| t.typtype == b'p');
    if is_pseudo(p.prorettype)
        && !matches!(p.prorettype, TRIGGER | EVENT_TRIGGER | RECORD | VOID)
        && !is_polymorphic(p.prorettype)
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "PL/pgSQL functions cannot return type %s",
            cx.format_type(p.prorettype)
        ));
    }
    let all = p.proallargtypes.as_ref().unwrap_or(&p.proargtypes);
    for &t in all {
        if is_pseudo(t) && t != RECORD && !is_polymorphic(t) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "PL/pgSQL functions cannot accept type %s",
                cx.format_type(t)
            ));
        }
    }
    if !ctx.guc.guc().bool("check_function_bodies") {
        return Ok(());
    }
    let opts = Options::from_guc(ctx.guc);
    compile(cat, sp, p, None, Some(sql), &opts, ctx.session)?;
    Ok(())
}
