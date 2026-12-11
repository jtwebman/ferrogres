//! Compiling a function (pl_comp.c `plpgsql_compile_callback`,
//! `plpgsql_compile_inline`) and the validator (pl_handler.c
//! `plpgsql_validator`).

use crate::gram::{BOOL, Compiler, FnProps, RECORD};
use crate::nodes::*;
use crate::{VOID, add_context};
use errors::{Arg, Msg, PgError, Result, error, sqlstate};
use ext::Cx;
use ext::lang::{ArgMode, Proc};
use types::Oid;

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
    /// The settings as `cx` has them.
    pub fn from_cx(cx: &dyn Cx) -> Options {
        let g = |n: &str| cx.guc(n).ok().flatten();
        Options {
            resolve: match g("plpgsql.variable_conflict").as_deref() {
                Some("use_variable") => Resolve::Variable,
                Some("use_column") => Resolve::Column,
                _ => Resolve::Error,
            },
            print_strict_params: matches!(
                g("plpgsql.print_strict_params").as_deref(),
                Some("on" | "true")
            ),
            extra_warnings: extra_checks(g("plpgsql.extra_warnings").as_deref()),
            extra_errors: extra_checks(g("plpgsql.extra_errors").as_deref()),
        }
    }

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
    cx: &dyn Cx,
    types: &mut [Oid],
    modes: &[ArgMode],
    call: bool,
    fname: &str,
) -> Result<()> {
    if !call {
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
    }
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
        let m = modes.get(i).copied().unwrap_or(ArgMode::In);
        let out = matches!(m, ArgMode::Out | ArgMode::Table);
        if let Some((f, k)) = slot(*t) {
            if out {
                want[f][k] = true;
            } else {
                if actual[f][k] == 0 {
                    actual[f][k] = cx.arg_type(inargno);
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
                    cx.format_type_be(t)
                )
            };
            let info = |t: Oid| cx.type_info(t).map_err(crate::pg);
            if a[1] != 0 {
                let base = info(a[1])?.base;
                a[0] = info(base)?.element;
                if a[0] == 0 {
                    return Err(not_a("an array", "anyarray", base));
                }
            } else if a[2] != 0 {
                let base = info(a[2])?.base;
                a[0] = info(base)?.range_subtype;
                if a[0] == 0 {
                    return Err(not_a("a range type", "anyrange", base));
                }
            } else if a[3] != 0 {
                let base = info(a[3])?.base;
                let range = info(base)?.multirange_range;
                if range == 0 {
                    return Err(not_a("a multirange type", "anymultirange", base));
                }
                a[0] = info(range)?.range_subtype;
            } else {
                return Err(undetermined());
            }
        }
        // resolve_anyarray_from_others
        if want[f][1] && a[1] == 0 {
            a[1] = cx.type_info(a[0]).map_or(0, |e| e.array);
            if a[1] == 0 {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "could not find array type for data type %s",
                    cx.format_type_be(a[0])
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
fn compile_error(
    cx: &dyn Cx,
    e: PgError,
    transpose: bool,
    src: &str,
    fname: &str,
    line: i32,
) -> PgError {
    let has_pos = |p: Option<u32>| p.is_some_and(|p| p > 0);
    if transpose && (has_pos(e.position) || has_pos(e.internal_position)) {
        return crate::pg(cx.parse_error_transpose(ext::host::error(e), src));
    }
    add_context(
        e,
        Msg {
            id: "compilation of PL/pgSQL function \"%s\" near line %d",
            args: vec![Arg::from(fname), Arg::from(line)],
        },
    )
}

/// `plpgsql_compile` for function `p`: for a call (`call`: its types are
/// `cx`'s), a trigger, or the validator (`validator`: errors get positions
/// in the CREATE statement).
pub fn compile(
    cx: &dyn Cx,
    p: &Proc,
    call: bool,
    validator: bool,
    opts: &Options,
) -> Result<Function> {
    let src = p.source.as_str();
    let is_trigger = p.rettype == TRIGGER && !call;
    let is_event_trigger = p.rettype == EVENT_TRIGGER && !call;
    let collation = if call { cx.input_collation() } else { 0 };
    let props = FnProps {
        name: p.name.clone(),
        retset: p.retset,
        rettype: 0,
        prokind: prokind(p),
        out_param_varno: None,
        input_collation: collation,
        resolve_option: opts.resolve,
        print_strict_params: opts.print_strict_params,
        extra_warnings: opts.extra_warnings,
        extra_errors: opts.extra_errors,
    };
    let mut c = Compiler::new(cx, src, props);
    c.check_syntax = validator;
    let mut r = compile_body(&mut c, p, call, validator, is_trigger, is_event_trigger);
    // The validator's compile is cached under the hash key of a plain call
    // without collation (funccache.c compute_function_hashkey), so such a
    // call keeps the signature format_procedure gave under CREATE's
    // search_path (an index build's restricted one would qualify it).
    if let Ok(f) = &mut r {
        let st = crate::state(cx)?;
        let mut st = st.borrow_mut();
        if validator {
            st.sigs.insert(p.oid, (p.clone(), f.fn_signature.clone()));
        } else if call
            && collation == 0
            && p.inputs()
                .enumerate()
                .all(|(i, a)| cx.arg_type(i) == a.typid)
            && let Some((q, sig)) = st.sigs.get(&p.oid)
            && q == p
        {
            f.fn_signature = sig.clone();
        }
    }
    let line = c.sc.latest_lineno.get();
    // Stock's validator compile fills the function cache, so a call
    // after CREATE doesn't compile (or warn) again.
    if validator {
        for n in std::mem::take(&mut c.sc.notices) {
            let n = compile_error(cx, n, true, src, &p.name, line);
            cx.notice(ext::host::error(n));
        }
    }
    r.map_err(|e| compile_error(cx, e, validator, src, &p.name, line))
}

/// `prokind` of a PL/pgSQL function or procedure.
fn prokind(p: &Proc) -> u8 {
    if p.procedure { b'p' } else { b'f' }
}

fn compile_body(
    c: &mut Compiler,
    p: &Proc,
    call: bool,
    for_validator: bool,
    is_trigger: bool,
    is_event_trigger: bool,
) -> Result<Function> {
    let cx = c.cx;
    let signature = cx.format_procedure(p.oid);
    c.ns_push(Some(&p.name), LabelType::Block);
    let mut argvarnos = Vec::new();
    let mut out_vars = Vec::new();
    let rettype;
    let mut retistuple = false;
    let mut trig_varnos = Vec::new();
    if is_trigger || is_event_trigger {
        if p.inputs().next().is_some() {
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
        let mut types: Vec<Oid> = p.args.iter().map(|a| a.typid).collect();
        let modes: Vec<ArgMode> = p.args.iter().map(|a| a.mode).collect();
        resolve_polymorphic(cx, &mut types, &modes, call, &p.name)?;
        for (i, &t) in types.iter().enumerate() {
            let buf = format!("${}", i + 1);
            let mode = modes[i];
            let dt = c.build_datatype(t, -1, c.f.input_collation)?;
            if dt.ttype == TType::Pseudo {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "PL/pgSQL functions cannot accept type %s",
                    c.format_type(t)
                ));
            }
            let name = p.args[i].name.clone();
            let dno = c.build_variable(name.as_deref().unwrap_or(&buf), 0, dt, false)?;
            let kind = if matches!(c.datums[dno], Datum::Var(_)) {
                NsKind::Var
            } else {
                NsKind::Rec
            };
            if mode.is_input() {
                argvarnos.push(dno);
            }
            if mode.is_output() {
                out_vars.push(dno);
            }
            add_parameter_name(c, kind, dno, &buf)?;
            if let Some(n) = &name {
                add_parameter_name(c, kind, dno, n)?;
            }
        }
        if out_vars.len() > 1 || (out_vars.len() == 1 && p.procedure) {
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
        let mut rt = p.rettype;
        if is_polymorphic(rt) {
            rt = if for_validator {
                match rt {
                    2277 | 5078 => 1007,
                    3831 | 5080 => 3904,
                    4537 | 4538 => 4451,
                    _ => 23,
                }
            } else {
                match call.then(|| cx.result_type()) {
                    Some(t) if t != 0 && !is_polymorphic(t) => t,
                    _ => {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "could not determine actual return type for polymorphic function \"%s\"",
                            &p.name
                        ));
                    }
                }
            };
        }
        rettype = rt;
        let typ = cx.type_info(rt).ok();
        if typ.as_ref().is_some_and(|t| t.typtype == b'p') && rt != VOID && rt != RECORD {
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
        retistuple =
            rt == RECORD || typ.is_some_and(|t| cx.type_info(t.base).is_ok_and(|b| b.relid != 0));
        if is_polymorphic(p.rettype) && out_vars.is_empty() {
            let dt = c.build_datatype(rt, -1, c.f.input_collation)?;
            c.build_variable("$0", 0, dt, true)?;
        }
    }
    c.f.rettype = rettype;
    let dt = c.build_datatype(BOOL, -1, 0)?;
    let found_varno = c.build_variable("found", 0, dt, true)?;
    let mut action = c.pl_function()?;
    if !out_vars.is_empty() || rettype == VOID || p.retset {
        add_dummy_return(&mut action, c.f.out_param_varno);
    }
    let StmtKind::Block(block) = action.kind else {
        unreachable!()
    };
    Ok(Function {
        fn_signature: signature,
        fn_oid: p.oid,
        fn_prokind: prokind(p),
        fn_rettype: rettype,
        fn_retset: p.retset,
        fn_retistuple: retistuple,
        fn_readonly: p.read_only(),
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
    cx: &dyn Cx,
    src: &str,
    check_syntax: bool,
    opts: &Options,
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
    let mut c = Compiler::new(cx, src, props);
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
        let n = compile_error(cx, n, true, src, fname, line);
        cx.notice(ext::host::error(n));
    }
    r.map_err(|e| compile_error(cx, e, true, src, fname, line))
}

/// `plpgsql_validator` for the new function `p`.
pub fn validate(cx: &dyn Cx, p: &Proc) -> Result<()> {
    let is_pseudo = |t: Oid| cx.type_info(t).is_ok_and(|t| t.typtype == b'p');
    if is_pseudo(p.rettype)
        && !matches!(p.rettype, TRIGGER | EVENT_TRIGGER | RECORD | VOID)
        && !is_polymorphic(p.rettype)
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "PL/pgSQL functions cannot return type %s",
            cx.format_type_be(p.rettype)
        ));
    }
    for a in &p.args {
        if is_pseudo(a.typid) && a.typid != RECORD && !is_polymorphic(a.typid) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "PL/pgSQL functions cannot accept type %s",
                cx.format_type_be(a.typid)
            ));
        }
    }
    if !crate::guc_bool(cx, "check_function_bodies", true) {
        return Ok(());
    }
    compile(cx, p, false, true, &Options::from_cx(cx))?;
    Ok(())
}
