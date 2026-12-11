//! PL/pgSQL (src/pl/plpgsql): the scanner ([`scanner`], pl_scanner.c),
//! grammar ([`gram`], pl_gram.y), compiler ([`comp`], pl_comp.c) and
//! executor ([`exec`], pl_exec.c): a language on the extension API
//! ([`ext::lang::Language`], [`HANDLER`], pl_handler.c), like any other.
//!
//! Compiled functions are cached per session (keyed by the call's types
//! and checked against the current pg_proc row), and so are their plans.
//! Trigger functions ([`exec::exec_trigger`]) are compiled once per
//! function and table.
//!
//! Not here yet: nested record field assignment, procedures with SET
//! clauses staying atomic.

pub mod comp;
pub mod exec;
pub mod gram;
pub mod nodes;
pub mod scanner;

use errors::{Arg, Msg, PgError, Result};
use ext::Oid;
use ext::lang::{EventTriggerData, Proc, Return};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub const VOID: Oid = 2278;

/// Add a CONTEXT line (errcontext stacks them, innermost first).
pub fn add_context(mut e: PgError, m: Msg) -> PgError {
    e.context = Some(match e.context.take() {
        None => m,
        Some(old) => Msg {
            id: "%s\n%s",
            args: vec![Arg::Msg(old), Arg::Msg(m)],
        },
    });
    e
}

/// The handler the server installs.
pub static HANDLER: Plpgsql = Plpgsql;

#[derive(Debug)]
pub struct Plpgsql;

/// A compiled function's cache key: function, argument types, result
/// type, input collation (funccache.c `compute_function_hashkey`).
type FnKey = (Oid, Vec<Oid>, Oid, Oid);

/// A compiled function and what it was compiled from.
struct Cached {
    proc: ext::lang::Proc,
    func: Rc<nodes::Function>,
}

/// Per-session state: compiled functions and the running calls.
#[derive(Default)]
pub struct State {
    funcs: HashMap<FnKey, Cached>,
    /// The signatures the validator gave (`comp::compile`), per function.
    sigs: HashMap<Oid, (ext::lang::Proc, String)>,
    /// The PL/pgSQL calls up the stack, outermost first (their part of
    /// `error_context_stack`, for GET DIAGNOSTICS PG_CONTEXT).
    pub ctx_stack: Vec<Rc<exec::Frame>>,
}

/// The library (`$libdir/plpgsql`): its parameters and handler symbols
/// (pl_handler.c `_PG_init`).
pub const LIBRARY: ext::Library = ext::Library {
    name: "plpgsql",
    register,
};

fn register(r: &mut ext::Registry) {
    r.guc(&guc::VARIABLE_CONFLICT);
    r.guc(&guc::PRINT_STRICT_PARAMS);
    r.guc(&guc::CHECK_ASSERTS);
    r.guc(&guc::EXTRA_WARNINGS);
    r.guc(&guc::EXTRA_ERRORS);
    r.reserve_guc_prefix(LIBRARY.name);
    for s in [
        "plpgsql_call_handler",
        "plpgsql_inline_handler",
        "plpgsql_validator",
    ] {
        r.add(s, ext::Function::Language(&HANDLER));
    }
}

impl ext::lang::Language for Plpgsql {
    /// `plpgsql_call_handler`.
    fn call(&self, cx: &dyn ext::Cx, p: &Proc, args: &[Option<ext::Datum>]) -> ext::Result<Return> {
        let argtypes = (0..args.len()).map(|i| cx.arg_type(i)).collect();
        let key = (p.oid, argtypes, cx.result_type(), cx.input_collation());
        (|| {
            let func = compiled(cx, p, key, true)?;
            exec::exec_function(&func, cx, args.to_vec())
        })()
        .map_err(ext::host::error)
    }

    /// `plpgsql_call_handler` for a trigger function. Stock keys trigger
    /// functions by table too (NEW/OLD's row type).
    fn trigger(
        &self,
        cx: &dyn ext::Cx,
        p: &Proc,
        t: &ext::TriggerData,
    ) -> ext::Result<Option<Vec<Option<ext::Datum>>>> {
        let key = (p.oid, vec![t.relid], comp::TRIGGER, 0);
        (|| {
            let func = compiled(cx, p, key, false)?;
            exec::exec_trigger(&func, cx, t)
        })()
        .map_err(ext::host::error)
    }

    /// `plpgsql_call_handler` for an event trigger function.
    fn event_trigger(&self, cx: &dyn ext::Cx, p: &Proc, e: &EventTriggerData) -> ext::Result<()> {
        let key = (p.oid, Vec::new(), comp::EVENT_TRIGGER, 0);
        (|| {
            let func = compiled(cx, p, key, false)?;
            exec::exec_event_trigger(&func, cx, e.event, e.tag)
        })()
        .map_err(ext::host::error)
    }

    /// `plpgsql_inline_handler`.
    fn inline(&self, cx: &dyn ext::Cx, source: &str) -> ext::Result<()> {
        (|| {
            let check = guc_bool(cx, "check_function_bodies", true);
            let opts = comp::Options::from_cx(cx);
            let func = Rc::new(comp::compile_inline(cx, source, check, &opts)?);
            exec::exec_function(&func, cx, Vec::new()).map(drop)
        })()
        .map_err(ext::host::error)
    }

    /// `plpgsql_validator`.
    fn validate(&self, cx: &dyn ext::Cx, p: &Proc) -> ext::Result<()> {
        comp::validate(cx, p).map_err(ext::host::error)
    }
}

/// The `plpgsql.*` parameters (pl_handler.c `_PG_init`).
mod guc {
    use ext::hooks::{
        GucCheck, GucCheckError, GucContext, GucDef, GucEnumOption, GucKind, GucUnit,
    };

    pub static VARIABLE_CONFLICT: GucDef = GucDef {
        name: "plpgsql.variable_conflict",
        short_desc: "Sets handling of conflicts between PL/pgSQL variable names and table column names.",
        long_desc: None,
        context: GucContext::Suset,
        unit: GucUnit::None,
        flags: 0,
        kind: GucKind::Enum {
            boot: 0,
            options: &[
                GucEnumOption {
                    name: "error",
                    val: 0,
                    hidden: false,
                },
                GucEnumOption {
                    name: "use_variable",
                    val: 1,
                    hidden: false,
                },
                GucEnumOption {
                    name: "use_column",
                    val: 2,
                    hidden: false,
                },
            ],
        },
    };

    pub static PRINT_STRICT_PARAMS: GucDef = GucDef {
        name: "plpgsql.print_strict_params",
        short_desc: "Print information about parameters in the DETAIL part of the error messages generated on INTO ... STRICT failures.",
        long_desc: None,
        context: GucContext::Userset,
        unit: GucUnit::None,
        flags: 0,
        kind: GucKind::Bool { boot: false },
    };

    pub static CHECK_ASSERTS: GucDef = GucDef {
        name: "plpgsql.check_asserts",
        short_desc: "Perform checks given in ASSERT statements.",
        long_desc: None,
        context: GucContext::Userset,
        unit: GucUnit::None,
        flags: 0,
        kind: GucKind::Bool { boot: true },
    };

    pub static EXTRA_WARNINGS: GucDef = GucDef {
        name: "plpgsql.extra_warnings",
        short_desc: "List of programming constructs that should produce a warning.",
        long_desc: None,
        context: GucContext::Userset,
        unit: GucUnit::None,
        flags: ext::hooks::GUC_LIST_INPUT,
        kind: GucKind::Str {
            boot: Some("none"),
            check: Some(extra_checks),
        },
    };

    pub static EXTRA_ERRORS: GucDef = GucDef {
        name: "plpgsql.extra_errors",
        short_desc: "List of programming constructs that should produce an error.",
        long_desc: None,
        ..EXTRA_WARNINGS
    };

    // matches src/pl/plpgsql/src/pl_handler.c plpgsql_extra_checks_check_hook
    fn extra_checks(_: &GucCheck, v: &str) -> Result<(), GucCheckError> {
        if v.eq_ignore_ascii_case("all") || v.eq_ignore_ascii_case("none") {
            return Ok(());
        }
        let Some(toks) = ext::hooks::split_identifier_string(v, b',', "UTF8") else {
            return Err(GucCheckError::detail("List syntax is invalid.", vec![]));
        };
        for tok in toks.iter().map(String::as_str) {
            let known = [
                "shadowed_variables",
                "too_many_rows",
                "strict_multi_assignment",
            ];
            if tok.is_empty() {
                return Err(GucCheckError::detail("List syntax is invalid.", vec![]));
            } else if tok.eq_ignore_ascii_case("all") || tok.eq_ignore_ascii_case("none") {
                return Err(GucCheckError::detail(
                    "Key word \"%s\" cannot be combined with other key words.",
                    ext::args![tok],
                ));
            } else if !known.iter().any(|k| tok.eq_ignore_ascii_case(k)) {
                return Err(GucCheckError::detail(
                    "Unrecognized key word: \"%s\".",
                    ext::args![tok],
                ));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn extra_checks_hook() {
        let g = GucCheck::new(&[]);
        assert!(extra_checks(&g, "ALL").is_ok());
        assert!(extra_checks(&g, "shadowed_variables, Too_Many_Rows").is_ok());
        assert!(extra_checks(&g, "a,,b").is_err());
        assert!(extra_checks(&g, "all, too_many_rows").is_err());
        assert!(extra_checks(&g, "bogus").is_err());
    }
}

/// A boolean GUC (`check_function_bodies`) as `cx` has it.
fn guc_bool(cx: &dyn ext::Cx, name: &str, default: bool) -> bool {
    match cx.guc(name).ok().flatten().as_deref() {
        Some("on" | "true") => true,
        Some("off" | "false") => false,
        _ => default,
    }
}

/// An error from the extension API as plpgsql's (the server's own comes
/// back unchanged).
pub(crate) fn pg(e: ext::Error) -> PgError {
    ext::host::host_error(e)
}

/// The session's PL/pgSQL state.
pub(crate) fn state(cx: &dyn ext::Cx) -> Result<Rc<RefCell<State>>> {
    ext::lang::session_state(cx, LIBRARY.name).map_err(pg)
}

/// The compiled function for this call (`plpgsql_compile`), from the
/// session cache when its pg_proc row hasn't changed. `call`: a plain
/// call (not a trigger).
fn compiled(
    cx: &dyn ext::Cx,
    p: &ext::lang::Proc,
    key: FnKey,
    call: bool,
) -> Result<Rc<nodes::Function>> {
    let st = state(cx)?;
    let hit = (st.borrow().funcs.get(&key))
        .filter(|c| c.proc == *p)
        .map(|c| c.func.clone());
    if let Some(func) = hit {
        return Ok(func);
    }
    let opts = comp::Options::from_cx(cx);
    let func = Rc::new(comp::compile(cx, p, call, false, &opts)?);
    st.borrow_mut().funcs.insert(
        key,
        Cached {
            proc: p.clone(),
            func: func.clone(),
        },
    );
    Ok(func)
}
