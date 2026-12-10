//! Loadable modules with hooks (dfmgr.c `load_file` + each module's
//! `_PG_init`): LOAD and `*_preload_libraries` mark a library loaded in
//! the session's [`Guc`] and define its parameters. A library on the
//! extension API registers its parameters, EXPLAIN options and hooks
//! ([`ext::hooks`]); the server calls the hooks of the loaded ones (no
//! global hook variables). pg_plan_advice and pg_stash_advice are still
//! built in here.

use ext::hooks::{self as eh, GucContext, GucKind, GucUnit};
use guc::{CheckHook, Context, CustomDef, Def, EnumOpt, Guc, HookErr, Kind, Val};
use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

/// `RegisterExtensionExplainOption` of the built-in modules: (library,
/// option), all Boolean (`GUCCheckBooleanExplainOption`).
const EXPLAIN_OPTIONS: &[(&str, &str)] = &[("pg_plan_advice", "plan_advice")];

/// What the loaded libraries on the extension API register, in load order.
// ponytail: registers each library per call (a few entries); keep them in
// the session if it shows in profiles.
fn loaded(g: &Guc) -> Vec<eh::Hooks> {
    (g.loaded_libraries().iter())
        .filter_map(|l| ext::library(contrib::LIBRARIES, l))
        .map(eh::hooks)
        .collect()
}

/// The EXPLAIN options of the loaded libraries.
fn loaded_explain_options(g: &Guc) -> Vec<&'static str> {
    let builtin = (EXPLAIN_OPTIONS.iter()).filter(|(lib, _)| g.is_loaded(lib));
    builtin
        .map(|(_, o)| *o)
        .chain(loaded(g).into_iter().flat_map(|h| h.explain_options))
        .collect()
}

/// Whether `name` is an EXPLAIN option of a loaded library.
pub fn explain_option(g: &Guc, name: &str) -> bool {
    loaded_explain_options(g).contains(&name)
}

/// The EXPLAIN hooks of the loaded libraries.
pub(crate) fn explain_hooks(g: &Guc) -> Vec<&'static dyn eh::ExplainHook> {
    if g.loaded_libraries().is_empty() {
        return Vec::new();
    }
    loaded(g).into_iter().flat_map(|h| h.explain).collect()
}

const fn def(
    name: &'static str,
    short_desc: &'static str,
    context: Context,
    flags: u32,
    kind: Kind,
) -> Def {
    Def {
        name,
        context,
        flags,
        short_desc,
        long_desc: None,
        group: "Customized Options",
        kind,
    }
}

const fn custom(def: Def) -> CustomDef {
    CustomDef { def, check: None }
}

const fn boolean(
    name: &'static str,
    desc: &'static str,
    boot: bool,
    context: Context,
) -> CustomDef {
    custom(def(name, desc, context, 0, Kind::Bool { boot }))
}

// matches contrib/pg_plan_advice/pg_plan_advice.c _PG_init
fn plan_advice() -> Vec<CustomDef> {
    vec![
        CustomDef {
            def: def(
                "pg_plan_advice.advice",
                "advice to apply during query planning",
                Context::Userset,
                0,
                Kind::Str { boot: None },
            ),
            check: Some(Arc::new(crate::plan_advice::check_advice)),
        },
        boolean(
            "pg_plan_advice.always_explain_supplied_advice",
            "EXPLAIN output includes supplied advice even without EXPLAIN (PLAN_ADVICE)",
            true,
            Context::Userset,
        ),
        custom(Def {
            long_desc: Some("Use this option to see generated advice for prepared queries."),
            ..def(
                "pg_plan_advice.always_store_advice_details",
                "Generate advice strings even when seemingly not required",
                Context::Userset,
                0,
                Kind::Bool { boot: false },
            )
        }),
        boolean(
            "pg_plan_advice.feedback_warnings",
            "Warn when supplied advice does not apply cleanly",
            false,
            Context::Userset,
        ),
        boolean(
            "pg_plan_advice.trace_mask",
            "Emit debugging messages showing the computed strategy mask for each relation",
            false,
            Context::Userset,
        ),
    ]
}

// matches contrib/pg_stash_advice/pg_stash_advice.c _PG_init
// (pg_stash_advice.persist exists only when preloaded; not here)
fn stash_advice() -> Vec<CustomDef> {
    vec![
        custom(def(
            "pg_stash_advice.persist_interval",
            "Interval between advice stash saves, in seconds.",
            Context::Sighup,
            guc::GUC_UNIT_S,
            Kind::Int {
                boot: 30,
                min: 0,
                max: 3600,
            },
        )),
        CustomDef {
            def: def(
                "pg_stash_advice.stash_name",
                "Name of the advice stash to be used in this session.",
                Context::Userset,
                0,
                Kind::Str { boot: Some("") },
            ),
            check: Some(Arc::new(crate::stash_advice::check_name_guc)),
        },
    ]
}

/// Load library `file` into the session: `_PG_init` of the modules that
/// have one.
pub fn load(g: &mut Guc, file: &str) {
    let lib = contrib::library_stem(file);
    if !g.mark_loaded(lib) {
        return;
    }
    if let Some(l) = ext::library(contrib::LIBRARIES, lib) {
        let h = eh::hooks(l);
        for d in h.gucs {
            g.define_custom(custom_def(d));
        }
        for p in h.reserved_prefixes {
            g.mark_prefix_reserved(p);
        }
        return;
    }
    let (defs, prefix) = match lib {
        "pg_plan_advice" => (plan_advice(), lib),
        "pg_stash_advice" => {
            // _PG_init's load_external_function("pg_plan_advice", ...)
            load(g, "pg_plan_advice");
            (stash_advice(), lib)
        }
        "plpgsql" => (Vec::new(), lib),
        _ => return,
    };
    for d in defs {
        g.define_custom(d);
    }
    g.mark_prefix_reserved(prefix);
}

/// An extension's parameter as the server's.
fn custom_def(d: &'static eh::GucDef) -> CustomDef {
    let context = match d.context {
        GucContext::Internal => Context::Internal,
        GucContext::Postmaster => Context::Postmaster,
        GucContext::Sighup => Context::Sighup,
        GucContext::SuBackend => Context::SuBackend,
        GucContext::Backend => Context::Backend,
        GucContext::Suset => Context::Suset,
        GucContext::Userset => Context::Userset,
    };
    let flags = match d.unit {
        GucUnit::None => 0,
        GucUnit::Byte => guc::GUC_UNIT_BYTE,
        GucUnit::Kb => guc::GUC_UNIT_KB,
        GucUnit::Mb => guc::GUC_UNIT_MB,
        GucUnit::Blocks => guc::GUC_UNIT_BLOCKS,
        GucUnit::Ms => guc::GUC_UNIT_MS,
        GucUnit::S => guc::GUC_UNIT_S,
        GucUnit::Min => guc::GUC_UNIT_MIN,
    };
    let (kind, check) = match d.kind {
        GucKind::Bool { boot } => (Kind::Bool { boot }, None),
        GucKind::Int { boot, min, max } => (Kind::Int { boot, min, max }, None),
        GucKind::Real { boot, min, max } => (Kind::Real { boot, min, max }, None),
        GucKind::Str { boot, check } => {
            let check = check.map(|f| -> CheckHook { Arc::new(move |g, v| str_check(f, g, v)) });
            (Kind::Str { boot }, check)
        }
        GucKind::Enum { boot, options } => {
            // EnumOpt::val: the index of the first option with the value
            let idx = |v: i32| options.iter().position(|o| o.val == v).unwrap_or(0) as u16;
            let opts = (options.iter())
                .map(|o| EnumOpt {
                    name: o.name,
                    val: idx(o.val),
                    hidden: o.hidden,
                })
                .collect();
            let kind = Kind::Enum {
                boot: idx(boot),
                options: Cow::Owned(opts),
            };
            (kind, None)
        }
    };
    CustomDef {
        def: Def {
            long_desc: d.long_desc,
            ..def(d.name, d.short_desc, context, flags, kind)
        },
        check,
    }
}

/// An extension's string check hook, with the loaded libraries' EXPLAIN
/// options.
fn str_check(f: eh::GucStrCheck, g: &Guc, v: &mut Val) -> Result<(), HookErr> {
    let Val::Str(Some(s)) = v else {
        return Ok(());
    };
    let opts = loaded_explain_options(g);
    f(&eh::GucCheck::new(&opts), s).map_err(|e| HookErr {
        code: errors::sqlstate::INVALID_PARAMETER_VALUE,
        msg: e.message.map(ext::host::host_msg),
        detail: e.detail.map(ext::host::host_msg),
        hint: e.hint.map(ext::host::host_msg),
    })
}

/// The executor hooks watching a statement (`ExecutorStart` ..
/// `ExecutorEnd`).
pub(crate) struct Watch {
    hooks: Vec<&'static dyn eh::ExecutorHook>,
    /// What to measure: every hook's request.
    pub instrument: eh::InstrumentOptions,
    start: std::time::Instant,
}

/// A statement as the executor hooks see it.
struct Desc<'a> {
    ctx: &'a crate::QueryCtx<'a>,
    p: &'a crate::Prepared,
    ext: &'a [Option<types::Datum>],
    source: Rc<str>,
    instrument: eh::InstrumentOptions,
    total: std::time::Duration,
    stats: Option<Rc<crate::exec::instr::Instrumentation>>,
}

impl<'a> Desc<'a> {
    fn new(
        ctx: &'a crate::QueryCtx<'a>,
        p: &'a crate::Prepared,
        ext: &'a [Option<types::Datum>],
    ) -> Self {
        Desc {
            ctx,
            p,
            ext,
            source: ctx.session.debug_query_string.borrow().clone(),
            instrument: Default::default(),
            total: Default::default(),
            stats: None,
        }
    }
}

impl eh::QueryDesc for Desc<'_> {
    fn source_text(&self) -> &str {
        &self.source
    }
    fn nesting_level(&self) -> u32 {
        0
    }
    fn instrument_options(&self) -> eh::InstrumentOptions {
        self.instrument
    }
    fn total_time(&self) -> std::time::Duration {
        self.total
    }
    fn explain(&self, opts: &eh::ExplainOptions) -> Box<dyn eh::ExplainPrint + '_> {
        crate::explain::query_explain(self.ctx, self.p, self.ext, self.stats.clone(), opts)
    }
}

/// `ExecutorStart_hook` of the loaded libraries for top-level statement
/// `p`: the hooks that watch it.
pub(crate) fn executor_start<'a>(
    ctx: &'a crate::QueryCtx<'a>,
    p: &'a crate::Prepared,
    ext: &'a [Option<types::Datum>],
) -> errors::Result<Option<Watch>> {
    let hooks: Vec<_> = {
        let g = ctx.guc.guc();
        if g.loaded_libraries().is_empty() {
            return Ok(None);
        }
        loaded(&g).into_iter().flat_map(|h| h.executor).collect()
    };
    if hooks.is_empty() {
        return Ok(None);
    }
    let q = Desc::new(ctx, p, ext);
    let io = crate::io_cx(ctx);
    let cx = crate::funccmds::ExtCx::new(Some(&io));
    let mut w = Watch {
        hooks: Vec::new(),
        instrument: Default::default(),
        start: std::time::Instant::now(),
    };
    for h in hooks {
        if let Some(i) = ext::host::host_result(h.start(&cx, &q))? {
            let m = &mut w.instrument;
            m.timer |= i.timer;
            m.rows |= i.rows;
            m.buffers |= i.buffers;
            m.io |= i.io;
            m.wal |= i.wal;
            w.hooks.push(h);
        }
    }
    Ok((!w.hooks.is_empty()).then_some(w))
}

/// `ExecutorEnd_hook` of the hooks watching `p`, with the executor's
/// numbers.
pub(crate) fn executor_end<'a>(
    ctx: &'a crate::QueryCtx<'a>,
    p: &'a crate::Prepared,
    ext: &'a [Option<types::Datum>],
    w: Watch,
    stats: Option<crate::exec::instr::Instrumentation>,
) -> errors::Result<()> {
    let q = Desc {
        instrument: w.instrument,
        total: w.start.elapsed(),
        stats: stats.map(Rc::new),
        ..Desc::new(ctx, p, ext)
    };
    let io = crate::io_cx(ctx);
    let cx = crate::funccmds::ExtCx::new(Some(&io));
    for h in w.hooks {
        ext::host::host_result(h.end(&cx, &q))?;
    }
    Ok(())
}
