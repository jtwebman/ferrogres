//! PL/pgSQL (src/pl/plpgsql): the scanner ([`scanner`], pl_scanner.c),
//! grammar ([`gram`], pl_gram.y), compiler ([`comp`], pl_comp.c) and
//! executor ([`exec`], pl_exec.c), behind the query crate's
//! [`query::spi::ProcLanguage`] hooks ([`HANDLER`], pl_handler.c).
//!
//! The server sets `query::Session::pl` to [`HANDLER`]. Compiled
//! functions are cached per session (keyed by the call's types and
//! checked against the current pg_proc row), and so are their plans.
//!
//! Trigger functions run through [`ProcLanguage::call_trigger`]
//! ([`exec::exec_trigger`]), compiled once per function and table.
//!
//! COMMIT and ROLLBACK work in procedures and DO blocks called from the top
//! level outside a transaction block ([`query::spi::Spi::end_transaction`]).
//! Exception blocks run in a subtransaction
//! ([`query::spi::Spi::begin_subxact`]).
//!
//! Not here yet: transition tables (REFERENCING), event triggers, nested
//! record field assignment, procedures with SET clauses staying atomic.

pub mod comp;
pub mod exec;
pub mod gram;
pub(crate) mod host;
pub mod nodes;
pub mod scanner;

use catalog::CatalogSnapshot;
use errors::{Arg, Msg, PgError, Result, error, sqlstate};
use query::QueryCtx;
use query::exec::ExecCx;
use query::exec::expr::Row;
use query::spi::{FnCall, ProcLanguage, Spi, TriggerCall};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use types::Oid;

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

/// Per-session state: compiled functions and open cursors.
#[derive(Default)]
pub struct State {
    funcs: HashMap<FnKey, Cached>,
    /// The signatures the validator gave (`comp::compile`), per function.
    sigs: HashMap<Oid, (ext::lang::Proc, String)>,
    /// `unnamed_portal_count` (portalmem.c).
    pub unnamed_portals: u32,
    /// The cursors FOR loops run over (`portalPinned`), innermost last.
    pub pinned: Vec<String>,
    /// CONTEXT lines of the PL/pgSQL frames up the stack, outermost
    /// first (`error_context_stack`, for GET DIAGNOSTICS PG_CONTEXT).
    pub ctx_stack: Vec<Msg>,
}

/// The session's PL/pgSQL state, created on first use (the extensions'
/// per-session state, as `ext::lang::session_state` keeps it).
pub fn with_state<R>(session: &query::Session, f: impl FnOnce(&mut State) -> R) -> R {
    let any = (session.ext_state.borrow_mut().entry(LIBRARY.name.into()))
        .or_insert_with(|| Rc::new(RefCell::new(State::default())))
        .clone();
    let st = any
        .downcast::<RefCell<State>>()
        .expect("PL/pgSQL session state");
    f(&mut st.borrow_mut())
}

/// The library (`$libdir/plpgsql`): its parameters and handler symbols
/// (pl_handler.c `_PG_init`). Calls don't go through the symbols yet: the
/// server dispatches a language whose handler is in this library to
/// [`HANDLER`] (`query::Session::pl`) until PL/pgSQL is on `ext::lang`.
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

/// Only reached by a host that doesn't dispatch this library's languages
/// to [`HANDLER`] (a `query::Session` without `pl`).
// ponytail: stubs until P8-11h moves PL/pgSQL onto ext::lang (then ProcLanguage goes).
impl ext::lang::Language for Plpgsql {
    fn call(
        &self,
        _: &dyn ext::Cx,
        _: &ext::lang::Proc,
        _: &[Option<ext::Datum>],
    ) -> ext::Result<ext::lang::Return> {
        Err(no_session())
    }
    fn trigger(
        &self,
        _: &dyn ext::Cx,
        _: &ext::lang::Proc,
        _: &ext::TriggerData,
    ) -> ext::Result<Option<Vec<Option<ext::Datum>>>> {
        Err(no_session())
    }
    fn event_trigger(
        &self,
        _: &dyn ext::Cx,
        _: &ext::lang::Proc,
        _: &ext::lang::EventTriggerData,
    ) -> ext::Result<()> {
        Err(no_session())
    }
    fn inline(&self, _: &dyn ext::Cx, _: &str) -> ext::Result<()> {
        Err(no_session())
    }
}

fn no_session() -> ext::Error {
    ext::error!(
        ext::sqlstate::FEATURE_NOT_SUPPORTED,
        "PL/pgSQL functions need a session"
    )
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

fn cache_lookup(funcid: Oid) -> PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "cache lookup failed for function %u", funcid
    )
}

impl ProcLanguage for Plpgsql {
    fn library(&self) -> &'static str {
        LIBRARY.name
    }

    fn call(&self, cx: &ExecCx, f: &FnCall, args: Row, set: bool) -> Result<(Vec<Row>, bool)> {
        let cat = cx.io.cat;
        let p = cat.proc(f.funcid).ok_or_else(|| cache_lookup(f.funcid))?;
        let Some(spi) = Spi::from_exec(cx, p.provolatile != b'v') else {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "PL/pgSQL functions need a session"
            ));
        };
        let view = query::extlang::proc_view(cat, p);
        let key = (f.funcid, f.argtypes.to_vec(), f.rettype, f.inputcollid);
        spi.nonatomic.set(f.nonatomic);
        let (rows, more) = query::extlang::with_call_cx(cx, f, |ecx| {
            (|| {
                let func = compiled(ecx, &view, key, true)?;
                exec::exec_function(&func, spi, ecx, host::from_host_row(&args), set)
            })()
            .map_err(ext::host::error)
        })?;
        Ok((rows.iter().map(|r| host::to_host_row(r)).collect(), more))
    }

    fn validate(
        &self,
        ctx: &QueryCtx,
        cat: &CatalogSnapshot,
        sql: &str,
        funcid: Oid,
    ) -> Result<()> {
        let p = cat.proc(funcid).ok_or_else(|| cache_lookup(funcid))?;
        let view = query::extlang::proc_view(cat, p);
        query::extlang::with_statement_cx(ctx, cat, funcid, Some(sql), |ecx| {
            comp::validate(ecx, &view).map_err(ext::host::error)
        })
    }

    fn inline(&self, ctx: &QueryCtx, sql: &str, source: &str) -> Result<()> {
        let spi = Spi::from_ctx(ctx);
        spi.nonatomic.set(ctx.session.nonatomic.get());
        query::extlang::with_statement_cx(ctx, ctx.catalog, 0, Some(sql), |ecx| {
            (|| {
                let check = guc_bool(ecx, "check_function_bodies", true);
                let opts = comp::Options::from_cx(ecx);
                let func = comp::compile_inline(ecx, source, check, &opts)?;
                exec::exec_function(&func, spi, ecx, Vec::new(), false).map(drop)
            })()
            .map_err(ext::host::error)
        })
    }

    fn call_event_trigger(
        &self,
        ctx: &QueryCtx,
        funcid: Oid,
        event: &str,
        tag: &str,
    ) -> Result<()> {
        let spi = Spi::from_ctx(ctx);
        let cat = spi.catalog()?;
        let p = cat.proc(funcid).ok_or_else(|| cache_lookup(funcid))?;
        let view = query::extlang::proc_view(&cat, p);
        let key = (funcid, Vec::new(), comp::EVENT_TRIGGER, 0);
        query::extlang::with_statement_cx(ctx, &cat, funcid, None, |ecx| {
            (|| {
                let func = compiled(ecx, &view, key, false)?;
                exec::exec_event_trigger(&func, spi, ecx, event, tag)
            })()
            .map_err(ext::host::error)
        })
    }

    fn call_trigger(&self, cx: &ExecCx, t: &TriggerCall) -> Result<Option<Row>> {
        let cat = cx.io.cat;
        let funcid = t.trigger.tgfoid;
        let p = cat.proc(funcid).ok_or_else(|| cache_lookup(funcid))?;
        let Some(spi) = Spi::from_exec(cx, p.provolatile != b'v') else {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "PL/pgSQL functions need a session"
            ));
        };
        let view = query::extlang::proc_view(cat, p);
        // Stock keys trigger functions by table too (NEW/OLD's row type).
        let call = FnCall {
            funcid,
            rettype: comp::TRIGGER,
            inputcollid: 0,
            argtypes: &[t.rel.oid],
            nonatomic: false,
        };
        let key = (funcid, vec![t.rel.oid], comp::TRIGGER, 0);
        let r = query::extlang::with_call_cx(cx, &call, |ecx| {
            (|| {
                let func = compiled(ecx, &view, key, false)?;
                exec::exec_trigger(&func, spi, ecx, t)
            })()
            .map_err(ext::host::error)
        })?;
        Ok(r.map(|r| host::to_host_row(&r)))
    }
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
