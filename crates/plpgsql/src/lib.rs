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
pub mod nodes;
pub mod scanner;

use catalog::CatalogSnapshot;
use errors::{Arg, Msg, PgError, Result, error, sqlstate};
use query::QueryCtx;
use query::exec::ExecCx;
use query::exec::expr::Row;
use query::spi::{FnCall, ProcLanguage, Spi, TriggerCall};
use std::collections::HashMap;
use std::rc::Rc;
use storage::Oid;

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

/// A compiled function and what it was compiled from.
struct Cached {
    proc: catalog::PgProc,
    func: Rc<nodes::Function>,
}

/// Per-session state: compiled functions and open cursors.
#[derive(Default)]
pub struct State {
    funcs: HashMap<(Oid, Vec<Oid>, Oid, Oid), Cached>,
    /// The signatures the validator gave (`comp::compile`), per function.
    sigs: HashMap<Oid, (catalog::PgProc, String)>,
    /// `unnamed_portal_count` (portalmem.c).
    pub unnamed_portals: u32,
    /// The cursors FOR loops run over (`portalPinned`), innermost last.
    pub pinned: Vec<String>,
    /// CONTEXT lines of the PL/pgSQL frames up the stack, outermost
    /// first (`error_context_stack`, for GET DIAGNOSTICS PG_CONTEXT).
    pub ctx_stack: Vec<Msg>,
}

/// The session's PL/pgSQL state, created on first use.
pub fn with_state<R>(session: &query::Session, f: impl FnOnce(&mut State) -> R) -> R {
    let mut st = session.pl_state.borrow_mut();
    let any = st.get_or_insert_with(|| Box::new(State::default()));
    let s = any.downcast_mut::<State>().expect("PL/pgSQL session state");
    f(s)
}

/// `plpgsql_check_function_bodies` and friends, from the session GUCs.
fn guc_bool(spi_guc: &dyn query::GucCell, name: &str, default: bool) -> bool {
    match spi_guc.guc().get(name).as_deref() {
        Some("on" | "true") => true,
        Some("off" | "false") => false,
        _ => default,
    }
}

impl ProcLanguage for Plpgsql {
    fn library(&self) -> &'static str {
        "plpgsql"
    }

    fn call(&self, cx: &ExecCx, f: &FnCall, args: Row, set: bool) -> Result<(Vec<Row>, bool)> {
        let cat = cx.io.cat;
        let p = cat.proc(f.funcid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", f.funcid
            )
        })?;
        let Some(spi) = Spi::from_exec(cx, p.provolatile != b'v') else {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "PL/pgSQL functions need a session"
            ));
        };
        let func = compiled(&spi, cat, p, f, false)?;
        spi.nonatomic.set(f.nonatomic);
        exec::exec_function(&func, spi, args, set)
    }

    fn validate(
        &self,
        ctx: &QueryCtx,
        cat: &CatalogSnapshot,
        sql: &str,
        funcid: Oid,
    ) -> Result<()> {
        let p = cat.proc(funcid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", funcid
            )
        })?;
        comp::validate(ctx, cat, sql, p)
    }

    fn inline(&self, ctx: &QueryCtx, sql: &str, source: &str) -> Result<()> {
        let spi = Spi::from_ctx(ctx);
        spi.nonatomic.set(ctx.session.nonatomic.get());
        let check = guc_bool(ctx.guc, "check_function_bodies", true);
        let opts = comp::Options::from_guc(ctx.guc);
        let func = comp::compile_inline(
            ctx.catalog,
            ctx.search_path,
            source,
            sql,
            check,
            &opts,
            ctx.session,
        )?;
        exec::exec_function(&func, spi, Vec::new(), false)?;
        Ok(())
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
        let p = cat.proc(funcid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", funcid
            )
        })?;
        let call = FnCall {
            funcid,
            rettype: comp::EVENT_TRIGGER,
            inputcollid: 0,
            argtypes: &[],
            nonatomic: false,
        };
        let func = compiled(&spi, &cat, p, &call, true)?;
        exec::exec_event_trigger(&func, spi, event, tag)
    }

    fn call_trigger(&self, cx: &ExecCx, t: &TriggerCall) -> Result<Option<Row>> {
        let cat = cx.io.cat;
        let funcid = t.trigger.tgfoid;
        let p = cat.proc(funcid).ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "cache lookup failed for function %u", funcid
            )
        })?;
        let Some(spi) = Spi::from_exec(cx, p.provolatile != b'v') else {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "PL/pgSQL functions need a session"
            ));
        };
        // Stock keys trigger functions by table too (NEW/OLD's row type).
        let call = FnCall {
            funcid,
            rettype: comp::TRIGGER,
            inputcollid: 0,
            argtypes: &[t.rel.oid],
            nonatomic: false,
        };
        let func = compiled(&spi, cat, p, &call, true)?;
        exec::exec_trigger(&func, spi, t)
    }
}

/// The compiled function for this call (`plpgsql_compile`), from the
/// session cache when its pg_proc row hasn't changed.
fn compiled(
    spi: &Spi,
    cat: &CatalogSnapshot,
    p: &catalog::PgProc,
    f: &FnCall,
    trigger: bool,
) -> Result<Rc<nodes::Function>> {
    let key = (f.funcid, f.argtypes.to_vec(), f.rettype, f.inputcollid);
    let hit = with_state(spi.session(), |st| {
        st.funcs
            .get(&key)
            .filter(|c| c.proc == *p)
            .map(|c| c.func.clone())
    });
    if let Some(func) = hit {
        return Ok(func);
    }
    let opts = comp::Options::from_guc(spi.env.guc);
    let func = Rc::new(comp::compile(
        cat,
        spi.sp(),
        p,
        (!trigger).then_some(f),
        None,
        &opts,
        spi.session(),
    )?);
    with_state(spi.session(), |st| {
        st.funcs.insert(
            key,
            Cached {
                proc: p.clone(),
                func: func.clone(),
            },
        )
    });
    Ok(func)
}
