//! Loadable modules with hooks (dfmgr.c `load_file` + each module's
//! `_PG_init`): LOAD and `*_preload_libraries` mark a library loaded in
//! the session's [`Guc`] and define its parameters. A library on the
//! extension API registers its parameters, EXPLAIN options and hooks
//! ([`ext::hooks`]); the server calls the hooks of the loaded ones (no
//! global hook variables), in load order.

use ext::hooks::{self as eh, GucContext, GucKind, GucUnit};
use guc::{CheckHook, Context, CustomDef, Def, EnumOpt, Guc, HookErr, Kind, Val};
use std::borrow::Cow;
use std::rc::Rc;
use std::sync::Arc;

/// What the loaded libraries on the extension API register, in load order.
fn loaded<'a>(
    libs: &'a ext::Libraries,
    g: &Guc,
) -> impl Iterator<Item = (&'static str, &'a eh::Hooks)> {
    (g.loaded_libraries().iter())
        .filter_map(|l| libs.hooks(l))
        .map(|(l, h)| (l.name, h))
        .collect::<Vec<_>>()
        .into_iter()
}

/// The `check_password_hook`s of the loaded libraries.
pub(crate) fn password_check_hooks(
    libs: &ext::Libraries,
    g: &Guc,
) -> Vec<&'static dyn eh::PasswordCheckHook> {
    (loaded(libs, g))
        .flat_map(|(_, h)| h.password_check.iter().copied())
        .collect()
}

/// The security label providers of the loaded libraries.
pub(crate) fn label_providers(
    libs: &ext::Libraries,
    g: &Guc,
) -> Vec<(&'static str, &'static dyn eh::LabelProvider)> {
    (loaded(libs, g))
        .flat_map(|(_, h)| h.label_providers.iter().copied())
        .collect()
}

/// The `ClientAuthentication_hook`s of the loaded libraries.
pub fn client_auth_hooks(libs: &ext::Libraries, g: &Guc) -> Vec<&'static dyn eh::ClientAuthHook> {
    (loaded(libs, g))
        .flat_map(|(_, h)| h.client_auth.iter().copied())
        .collect()
}

/// The archive module of library `lib` (`archive_library`), once loaded
/// into `g` (its parameters defined).
pub fn archive_module(
    libs: &Arc<ext::Libraries>,
    g: &mut Guc,
    lib: &str,
) -> Option<&'static dyn eh::ArchiveModule> {
    load(libs, g, lib);
    libs.hooks(ext::library_stem(lib))?.1.archive_module
}

/// The EXPLAIN options of the loaded libraries.
fn loaded_explain_options(libs: &ext::Libraries, g: &Guc) -> Vec<&'static str> {
    (loaded(libs, g))
        .flat_map(|(_, h)| h.explain_options.iter().copied())
        .collect()
}

/// Whether `name` is an EXPLAIN option of a loaded library.
pub fn explain_option(libs: &ext::Libraries, g: &Guc, name: &str) -> bool {
    loaded_explain_options(libs, g).contains(&name)
}

/// The EXPLAIN hooks of the loaded libraries.
pub(crate) fn explain_hooks(libs: &ext::Libraries, g: &Guc) -> Vec<&'static dyn eh::ExplainHook> {
    (loaded(libs, g))
        .flat_map(|(_, h)| h.explain.iter().copied())
        .collect()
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

/// Load library `file` of `libs` into the session: `_PG_init` of the
/// modules that have one.
pub fn load(libs: &Arc<ext::Libraries>, g: &mut Guc, file: &str) {
    let lib = ext::library_stem(file);
    if let Some((_, h)) = libs.hooks(lib) {
        for r in &h.requires {
            load(libs, g, r);
        }
        if !g.mark_loaded(lib) {
            return;
        }
        for d in &h.gucs {
            g.define_custom(custom_def(libs, d));
        }
        for p in &h.reserved_prefixes {
            g.mark_prefix_reserved(p);
        }
    }
}

/// First use of a C function: load its library (`load_external_function`
/// -> `internal_load_library` -> `_PG_init`), once per session.
pub(crate) fn load_for_func(
    cat: &catalog::CatalogSnapshot,
    g: &dyn crate::GucCell,
    funcid: types::Oid,
) {
    let Some(p) = cat.proc(funcid) else { return };
    if p.prolang != catalog::C_LANGUAGE_ID {
        return;
    }
    if let Some(l) = p.probin.as_deref() {
        let libs = &cat.rows.libraries;
        let lib = ext::library_stem(l);
        if libs.hooks(lib).is_some() && !g.guc().is_loaded(lib) {
            load(libs, &mut g.guc(), lib);
        }
    }
}

/// First use of a procedural language: its call handler's library.
pub(crate) fn load_for_lang(
    cat: &catalog::CatalogSnapshot,
    g: &dyn crate::GucCell,
    prolang: types::Oid,
) {
    if let Some(l) = cat.language(prolang) {
        load_for_func(cat, g, l.lanplcallfoid);
    }
}

/// An extension's parameter as the server's.
fn custom_def(libs: &Arc<ext::Libraries>, d: &'static eh::GucDef) -> CustomDef {
    let context = match d.context {
        GucContext::Internal => Context::Internal,
        GucContext::Postmaster => Context::Postmaster,
        GucContext::Sighup => Context::Sighup,
        GucContext::SuBackend => Context::SuBackend,
        GucContext::Backend => Context::Backend,
        GucContext::Suset => Context::Suset,
        GucContext::Userset => Context::Userset,
    };
    let flags = d.flags
        | match d.unit {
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
            let check = check.map(|f| -> CheckHook {
                let libs = libs.clone();
                Arc::new(move |g, v| str_check(&libs, f, g, v))
            });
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
fn str_check(
    libs: &ext::Libraries,
    f: eh::GucStrCheck,
    g: &Guc,
    v: &mut Val,
) -> Result<(), HookErr> {
    let Val::Str(Some(s)) = v else {
        return Ok(());
    };
    let opts = loaded_explain_options(libs, g);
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
    usage: Usage,
}

/// The session's buffer and WAL usage and parallel workers so far.
#[derive(Clone, Copy, Default)]
struct Usage {
    buf: storage::bufmgr::BufferUsage,
    wal: storage::xlog::WalUsage,
    workers: (i64, i64),
}

impl Usage {
    fn now(ctx: &crate::QueryCtx) -> Usage {
        let io = &ctx.xact.cluster().io;
        Usage {
            buf: io.buffer_usage(),
            wal: io.wal_usage(),
            workers: ctx.session.parallel_workers.get(),
        }
    }

    /// `BufferUsageAccumDiff`, `WalUsageAccumDiff`: what `self` added to
    /// `start`.
    fn since(&self, start: &Usage) -> (eh::BufferUsage, eh::WalUsage, (i64, i64)) {
        let d = |a: u64, b: u64| a.saturating_sub(b) as i64;
        let (b, s) = (&self.buf, &start.buf);
        let buf = eh::BufferUsage {
            shared_blks_hit: d(b.hits, s.hits),
            shared_blks_read: d(b.reads, s.reads),
            shared_blks_dirtied: d(b.dirtied, s.dirtied),
            shared_blks_written: d(b.written, s.written),
            local_blks_hit: d(b.local_hits, s.local_hits),
            local_blks_read: d(b.local_reads, s.local_reads),
            local_blks_dirtied: d(b.local_dirtied, s.local_dirtied),
            local_blks_written: d(b.local_written, s.local_written),
            ..Default::default()
        };
        let (w, s) = (&self.wal, &start.wal);
        let wal = eh::WalUsage {
            wal_records: d(w.records, s.records),
            wal_fpi: d(w.fpi, s.fpi),
            wal_bytes: w.bytes.saturating_sub(s.bytes),
            wal_buffers_full: 0,
        };
        let workers = (
            self.workers.0 - start.workers.0,
            self.workers.1 - start.workers.1,
        );
        (buf, wal, workers)
    }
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
    rows: u64,
    usage: (eh::BufferUsage, eh::WalUsage, (i64, i64)),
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
            source: p.source.clone(),
            instrument: Default::default(),
            total: Default::default(),
            stats: None,
            rows: 0,
            usage: Default::default(),
        }
    }
}

impl eh::QueryDesc for Desc<'_> {
    fn source_text(&self) -> &str {
        &self.source
    }
    fn nesting_level(&self) -> u32 {
        self.ctx.session.nest_level.get()
    }
    fn instrument_options(&self) -> eh::InstrumentOptions {
        self.instrument
    }
    fn total_time(&self) -> std::time::Duration {
        self.total
    }
    fn query_id(&self) -> i64 {
        self.p.query_id
    }
    fn stmt_location(&self) -> (i32, i32) {
        self.p.stmt_span
    }
    fn rows_processed(&self) -> u64 {
        self.rows
    }
    fn cached_plan(&self) -> Option<bool> {
        self.p.generic.get()
    }
    fn buffer_usage(&self) -> eh::BufferUsage {
        self.usage.0
    }
    fn wal_usage(&self) -> eh::WalUsage {
        self.usage.1
    }
    fn parallel_workers(&self) -> (i64, i64) {
        self.usage.2
    }
    fn explain(&self, opts: &eh::ExplainOptions) -> Box<dyn eh::ExplainPrint + '_> {
        crate::explain::query_explain(self.ctx, self.p, self.ext, self.stats.clone(), opts)
    }
}

/// Loaded libraries have executor hooks (a statement planned elsewhere
/// needs a [`crate::Prepared`] for them).
pub(crate) fn has_executor_hooks(io: &crate::exec::typeio::IoCx) -> bool {
    io.env.is_some_and(|e| {
        let g = e.guc.guc();
        !g.loaded_libraries().is_empty()
            && loaded(&io.cat.rows.libraries, &g).any(|(_, h)| !h.executor.is_empty())
    })
}

/// `ExecutorStart_hook` of the loaded libraries for statement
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
        (loaded(&ctx.catalog.rows.libraries, &g))
            .flat_map(|(_, h)| h.executor.iter().copied())
            .collect()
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
        usage: Usage::now(ctx),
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
    rows: u64,
) -> errors::Result<()> {
    let q = Desc {
        rows,
        instrument: w.instrument,
        total: w.start.elapsed(),
        usage: Usage::now(ctx).since(&w.usage),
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

// --- planner hooks ---

/// The planner hooks' states of one planning, by library
/// ([`eh::Planning`]; kept with the plan, `pstmt->extension_state`).
#[derive(Clone, Default)]
pub struct PlannerState(Vec<(&'static str, Rc<dyn eh::Planning>)>);

impl std::ops::Deref for PlannerState {
    type Target = [(&'static str, Rc<dyn eh::Planning>)];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::fmt::Debug for PlannerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(l, _)| l))
            .finish()
    }
}

/// `planner_setup_hook` of the loaded libraries, for the statement the
/// session runs.
pub(crate) fn planner_setup(ctx: &crate::QueryCtx, query_id: i64) -> errors::Result<PlannerState> {
    let mut st = planner_setup_libs(ctx, query_id)?;
    if let Some(p) = ctx.session.server_planning.borrow().clone() {
        st.0.push(("", p));
    }
    Ok(st)
}

fn planner_setup_libs(ctx: &crate::QueryCtx, query_id: i64) -> errors::Result<PlannerState> {
    let hooks = {
        let g = ctx.guc.guc();
        if g.loaded_libraries().is_empty() {
            return Ok(PlannerState::default());
        }
        (loaded(&ctx.catalog.rows.libraries, &g))
            .flat_map(|(lib, h)| h.planner.iter().map(move |p| (lib, *p)))
            .collect::<Vec<_>>()
    };
    if hooks.is_empty() {
        return Ok(PlannerState::default());
    }
    let sql = ctx.session.debug_query_string.borrow().clone();
    let s = eh::PlannerSetup {
        query_string: &sql,
        query_id,
        explain: ctx.session.planning_explain.get(),
    };
    let io = crate::io_cx(ctx);
    let cx = crate::funccmds::ExtCx::new(Some(&io));
    let mut out = Vec::new();
    for (lib, h) in hooks {
        if let Some(p) = ext::host::host_result(h.setup(&cx, &s))? {
            out.push((lib, Rc::from(p)));
        }
    }
    Ok(PlannerState(out))
}

/// The join type as planner hooks see it.
pub(crate) fn ext_jointype(jt: parser::ast::JoinType) -> eh::JoinType {
    use parser::ast::JoinType as J;
    match jt {
        J::Inner => eh::JoinType::Inner,
        J::Left => eh::JoinType::Left,
        J::Full => eh::JoinType::Full,
        J::Right => eh::JoinType::Right,
        J::Semi => eh::JoinType::Semi,
        J::Anti => eh::JoinType::Anti,
        J::RightSemi => eh::JoinType::RightSemi,
        J::RightAnti => eh::JoinType::RightAnti,
        J::UniqueOuter => eh::JoinType::UniqueOuter,
        J::UniqueInner | J::UniqueInnerPartial => eh::JoinType::UniqueInner,
    }
}

/// Table `relid`'s indexes as planner hooks see them.
fn rel_indexes(cat: &catalog::CatalogSnapshot, relid: storage::Oid) -> Vec<eh::RelIndex> {
    if relid == 0 {
        return Vec::new();
    }
    (cat.indexes_of(relid))
        .filter_map(|i| rel_index(cat, i.indexrelid))
        .collect()
}

/// Index `oid`'s names.
pub(crate) fn rel_index(cat: &catalog::CatalogSnapshot, oid: storage::Oid) -> Option<eh::RelIndex> {
    let c = cat.rel(oid)?;
    Some(eh::RelIndex {
        oid,
        nspname: nspname(cat, c.relnamespace),
        relname: c.relname.clone(),
    })
}

fn nspname(cat: &catalog::CatalogSnapshot, nsp: storage::Oid) -> String {
    cat.namespace(nsp)
        .map_or(String::new(), |n| n.nspname.clone())
}

/// A range table entry of table `relid` (0: none) as planner hooks see
/// it, without kind, name and family.
pub(crate) fn level_rte(
    cat: &catalog::CatalogSnapshot,
    kind: eh::RteKind,
    name: Option<String>,
    relid: storage::Oid,
) -> eh::LevelRte {
    let rel = (relid != 0).then(|| cat.rel(relid)).flatten();
    let mut ancestors = Vec::new();
    let mut r = relid;
    while let Some(up) = cat.partition_parent(r) {
        ancestors.push(up);
        r = up;
    }
    eh::LevelRte {
        kind,
        name,
        relid,
        relname: rel.map_or(String::new(), |c| c.relname.clone()),
        nspname: rel.map_or(String::new(), |c| nspname(cat, c.relnamespace)),
        inh: false,
        parent: None,
        mid: false,
        ancestors,
        indexes: rel_indexes(cat, relid),
    }
}

/// Query level `q`, planned as `plan_name`, as planner hooks see it
/// (`inh`: the inheritance children expanded, by parent).
pub(crate) fn planning_level(
    cat: &catalog::CatalogSnapshot,
    q: &crate::nodes::Query,
    plan_name: Option<&str>,
    inh: &crate::plan::HashMap<usize, Vec<crate::nodes::InhChild>>,
) -> eh::QueryLevel {
    use crate::nodes::RteKind as K;
    let mut rtable: Vec<eh::LevelRte> = (q.rtable.iter())
        .map(|rte| {
            let kind = match &rte.kind {
                K::Relation { .. } => eh::RteKind::Relation,
                K::Subquery(_) => eh::RteKind::Subquery,
                K::Join { .. } => eh::RteKind::Join,
                K::Function { .. } | K::Enr { .. } => eh::RteKind::Function,
                K::TableFunc(_) => eh::RteKind::TableFunc,
                K::Values { .. } => eh::RteKind::Values,
                K::Cte { .. } => eh::RteKind::Cte,
                K::Group { .. } => eh::RteKind::Group,
            };
            let relid = match rte.kind {
                K::Relation { relid, .. } => relid,
                _ => 0,
            };
            let mut r = level_rte(cat, kind, Some(rte.eref.aliasname.clone()), relid);
            r.inh = matches!(rte.kind, K::Relation { inh: true, .. })
                && cat.rel(relid).is_some_and(|c| c.relhassubclass);
            r
        })
        .collect();
    for (&parent, kids) in inh {
        for c in kids {
            if let Some(r) = rtable.get_mut(c.rti.wrapping_sub(1)) {
                r.parent = Some(parent);
            }
        }
    }
    eh::QueryLevel {
        plan_name: plan_name.map(str::to_string),
        alternative: None,
        rtable,
    }
}

/// What the planner hooks leave base relation `rti` of `level` (`inh`:
/// whether it is expanded as an inheritance parent, if known).
pub(crate) fn rel_strategy(
    hooks: &PlannerState,
    level: &mut eh::QueryLevel,
    rti: usize,
    inh: Option<bool>,
) -> eh::RelStrategy {
    if let (Some(inh), Some(r)) = (inh, level.rtable.get_mut(rti.wrapping_sub(1))) {
        r.inh = inh;
    }
    let mut st = eh::RelStrategy::default();
    for (_, h) in hooks.iter() {
        let s = h.base_rel(level, rti);
        st.pgs_mask &= s.pgs_mask;
        st.disabled_indexes.extend(s.disabled_indexes);
        st.discard_partial_paths |= s.discard_partial_paths;
    }
    st
}

/// The `pgs_mask` the planner hooks leave the join relation of `relids`.
pub(crate) fn join_rel_mask(hooks: &PlannerState, level: &eh::QueryLevel, relids: &[usize]) -> u64 {
    (hooks.iter()).fold(eh::pgs::ALL, |m, (_, h)| m & h.join_rel(level, relids))
}

/// The join strategies the planner hooks leave paths joining `outer` and
/// `inner`.
pub(crate) fn join_path_mask(
    hooks: &PlannerState,
    level: &eh::QueryLevel,
    outer: &[usize],
    inner: &[usize],
    jt: parser::ast::JoinType,
) -> u64 {
    let jt = ext_jointype(jt);
    (hooks.iter()).fold(eh::pgs::ALL, |m, (_, h)| {
        m & h.join_path(level, outer, inner, jt)
    })
}

/// The nodes of `tree` the planner hooks disabled (`ptrs`: the plan
/// nodes by id).
pub(crate) fn disabled_nodes(
    hooks: &PlannerState,
    tree: &eh::PlanTree,
    ptrs: &[*const crate::nodes::Plan],
) -> crate::plan::HashSet<*const crate::nodes::Plan> {
    (hooks.iter())
        .flat_map(|(_, h)| h.disabled_nodes(tree))
        .filter_map(|id| ptrs.get(id).copied())
        .collect()
}

// --- transaction callbacks ---

pub use eh::{SubXactEvent, XactEvent};

/// Extensions' per-session state ([`ext::Cx::session_state`]), shared
/// with the session's transaction state for its callbacks.
pub type ExtState =
    Rc<std::cell::RefCell<std::collections::HashMap<String, Rc<dyn std::any::Any>>>>;

/// A transaction event for [`xact_event`].
#[derive(Clone, Copy, Debug)]
pub enum XactEv {
    Top(eh::XactEvent),
    /// A subtransaction event and its nesting level.
    Sub(eh::SubXactEvent, u32),
}

/// The session as a transaction callback sees it: GUCs, its extension
/// state, notices to log.
struct XactCx<'a> {
    guc: &'a Guc,
    state: &'a ExtState,
    notices: std::cell::RefCell<Vec<errors::PgError>>,
}

fn no_session() -> ext::Error {
    ext::error!(
        ext::sqlstate::INTERNAL_ERROR,
        "function needs a session but has none"
    )
}

impl ext::Cx for XactCx<'_> {
    fn guc(&self, name: &str) -> ext::Result<Option<String>> {
        Ok(self.guc.get(name))
    }
    fn set_guc(&self, _name: &str, _value: &str) -> ext::Result<()> {
        Err(no_session())
    }
    fn notice(&self, notice: ext::Error) {
        (self.notices.borrow_mut()).push(ext::host::host_error(notice));
    }
    /// `XactReadOnly` as the transaction ends (it may have become
    /// read-only since its last statement).
    fn xact_read_only(&self) -> bool {
        self.guc.get("transaction_read_only").as_deref() == Some("on")
    }
    fn session_state(
        &self,
        key: &str,
        init: &mut dyn FnMut() -> Rc<dyn std::any::Any>,
    ) -> ext::Result<Rc<dyn std::any::Any>> {
        let mut m = self.state.borrow_mut();
        Ok(m.entry(key.to_string()).or_insert_with(init).clone())
    }
    fn library_loaded(&self, name: &str) -> bool {
        self.guc.is_loaded(name)
    }
}

/// `CallXactCallbacks` / `CallSubXactCallbacks` of the loaded libraries,
/// in load order. An error before a commit or prepare is returned (the
/// transaction aborts); later ones, and notices, go to `log` as WARNINGs.
pub fn xact_event(
    libs: &ext::Libraries,
    g: &Guc,
    state: &ExtState,
    ev: XactEv,
    log: &mut Vec<errors::PgError>,
) -> errors::Result<()> {
    if g.loaded_libraries().is_empty() {
        return Ok(());
    }
    let cx = XactCx {
        guc: g,
        state,
        notices: Default::default(),
    };
    let fatal = matches!(
        ev,
        XactEv::Top(eh::XactEvent::PreCommit | eh::XactEvent::PrePrepare)
    );
    let mut first = Ok(());
    for h in loaded(libs, g).flat_map(|(_, h)| h.xact.iter().copied()) {
        let r = match ev {
            XactEv::Top(e) => h.xact(&cx, e),
            XactEv::Sub(e, level) => h.subxact(&cx, e, level),
        };
        if let Err(mut e) = ext::host::host_result(r) {
            if fatal {
                first = Err(e);
                break;
            }
            e.severity = errors::Severity::Warning;
            log.push(e);
        }
    }
    log.append(&mut cx.notices.borrow_mut());
    first
}

// --- statement hooks (post_parse_analyze, planner timing, ProcessUtility) ---

/// The statement hooks of the loaded libraries.
pub fn statement_hooks(libs: &ext::Libraries, g: &Guc) -> Vec<&'static dyn eh::StatementHook> {
    if g.loaded_libraries().is_empty() {
        return Vec::new();
    }
    (loaded(libs, g))
        .flat_map(|(_, h)| h.statement.iter().copied())
        .collect()
}

/// The server hooks of the loaded libraries.
pub fn server_hooks(libs: &ext::Libraries, g: &Guc) -> Vec<&'static dyn eh::ServerHook> {
    (loaded(libs, g))
        .flat_map(|(_, h)| h.server.iter().copied())
        .collect()
}

/// `IsQueryIdEnabled`: `compute_query_id` is on or regress, or auto and a
/// loaded library asked for query identifiers (`EnableQueryId`).
pub fn query_id_enabled(libs: &ext::Libraries, g: &Guc) -> bool {
    // (by value: SHOW's string would be made per statement)
    match g.enum_str("compute_query_id") {
        "off" => false,
        "auto" => !g.loaded_libraries().is_empty() && loaded(libs, g).any(|(_, h)| h.query_id),
        _ => true,
    }
}

/// [`crate::queryjumble::JumbleState`] as hooks see it, with the
/// constants' lengths in `sql` (statement at `stmt_location`).
pub(crate) fn ext_jumble(
    j: &crate::queryjumble::JumbleState,
    sql: &str,
    stmt_location: i32,
) -> eh::JumbleState {
    let mut locs = j.clocations.clone();
    crate::queryjumble::compute_constant_lengths(sql, stmt_location.max(0), &mut locs);
    eh::JumbleState {
        clocations: locs
            .into_iter()
            .map(|l| eh::LocationLen {
                location: l.location,
                length: l.length,
                squashed: l.squashed,
                extern_param: l.extern_param,
            })
            .collect(),
        highest_extern_param_id: j.highest_extern_param_id,
        has_squashed_lists: j.has_squashed_lists,
    }
}

/// The statement hooks of the loaded libraries, for a statement running
/// with `io`.
pub(crate) fn io_statement_hooks(
    io: &crate::exec::typeio::IoCx,
) -> Vec<&'static dyn eh::StatementHook> {
    io.env.map_or_else(Vec::new, |e| {
        statement_hooks(&io.cat.rows.libraries, &e.guc.guc())
    })
}

/// `parse_analyze`'s end for query `q` of statement `span` in `sql`:
/// `JumbleQuery` when query identifiers are computed, then
/// `post_parse_analyze_hook`. Returns the query identifier (0: none).
pub(crate) fn analyzed(
    io: &crate::exec::typeio::IoCx,
    sql: &str,
    span: (i32, i32),
    q: &crate::nodes::Query,
) -> errors::Result<i64> {
    let Some(env) = io.env else {
        return Ok(0);
    };
    let (query_id, jumble) = {
        let g = env.guc.guc();
        match query_id_enabled(&io.cat.rows.libraries, &g) {
            true => {
                let (id, j) = crate::queryjumble::jumble_query(q);
                (id, Some(j))
            }
            false => (0, None),
        }
    };
    let nest = env.session.nest_level.get();
    if nest == 0 {
        env.session.query_id.set(query_id);
    }
    let s = eh::Statement {
        query_string: sql,
        stmt_location: span.0,
        stmt_len: span.1,
        query_id,
        nesting_level: nest,
        utility: None,
    };
    post_parse_analyze(io, &s, jumble.as_ref())?;
    Ok(query_id)
}

/// `post_parse_analyze_hook` of the loaded libraries.
pub(crate) fn post_parse_analyze(
    io: &crate::exec::typeio::IoCx,
    s: &eh::Statement,
    j: Option<&crate::queryjumble::JumbleState>,
) -> errors::Result<()> {
    let hooks = io_statement_hooks(io);
    if hooks.is_empty() {
        return Ok(());
    }
    let j = j.map(|j| ext_jumble(j, s.query_string, s.stmt_location));
    let cx = crate::funccmds::ExtCx::new(Some(io));
    for h in hooks {
        ext::host::host_result(h.post_parse_analyze(&cx, s, j.as_ref()))?;
    }
    Ok(())
}

/// The planner hooks' timing of the statement with query identifier
/// `query_id` (0: no call), `span` in `sql`.
pub(crate) fn planned(
    io: &crate::exec::typeio::IoCx,
    sql: &str,
    span: (i32, i32),
    query_id: i64,
    elapsed: std::time::Duration,
) -> errors::Result<()> {
    let hooks = io_statement_hooks(io);
    if hooks.is_empty() || query_id == 0 {
        return Ok(());
    }
    let s = eh::Statement {
        query_string: sql,
        stmt_location: span.0,
        stmt_len: span.1,
        query_id,
        nesting_level: io.env.map_or(0, |e| e.session.nest_level.get()),
        utility: None,
    };
    let cx = crate::funccmds::ExtCx::new(Some(io));
    for h in hooks {
        ext::host::host_result(h.planned(&cx, &s, elapsed))?;
    }
    Ok(())
}

/// The kind of utility statement `stmt` for the hooks.
pub fn utility_kind(stmt: &parser::ast::Stmt) -> eh::UtilityKind {
    use parser::ast::Stmt;
    match stmt {
        Stmt::Execute(_) => eh::UtilityKind::Execute,
        Stmt::Prepare(_) => eh::UtilityKind::Prepare,
        // (a Select here is SELECT INTO)
        Stmt::Copy(_)
        | Stmt::Fetch(_)
        | Stmt::CreateTableAs(_)
        | Stmt::RefreshMatView(_)
        | Stmt::Select(_) => eh::UtilityKind::Rows,
        _ => eh::UtilityKind::Other,
    }
}

/// The query identifier of utility statement `stmt` with the constants it
/// ignored. Those holding an optimizable statement have it analyzed (with
/// `ctx`).
pub fn utility_jumble(
    ctx: Option<&crate::QueryCtx>,
    sql: &str,
    stmt: &parser::ast::Stmt,
    stmt_location: i32,
) -> (i64, eh::JumbleState) {
    use parser::ast::Stmt;
    let inner = match stmt {
        Stmt::Explain(e) => match &*e.query {
            Stmt::DeclareCursor(d) => Some(&*d.query),
            Stmt::CreateTableAs(c) => Some(&*c.query),
            q => Some(q),
        },
        Stmt::DeclareCursor(d) => Some(&*d.query),
        Stmt::CreateTableAs(c) => Some(&*c.query),
        _ => None,
    };
    // SELECT INTO: its query (transformOptionalSelectInto makes it a CTAS)
    let select_into = match stmt {
        Stmt::Select(s) if s.into_clause.is_some() => {
            let mut s = s.clone();
            s.into_clause = None;
            Some(Stmt::Select(s))
        }
        _ => None,
    };
    let inner = inner.or(select_into.as_ref()).filter(|q| crate::handles(q));
    let analyzed = inner.zip(ctx).and_then(|(q, ctx)| {
        let cx = crate::analyze::Cx {
            cat: ctx.catalog,
            sp: ctx.search_path,
            dt: ctx.dt,
            sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        };
        crate::analyze::analyze(&cx, q).ok()
    });
    let (id, j) = crate::queryjumble::jumble_utility(stmt, analyzed.as_ref());
    (id, ext_jumble(&j, sql, stmt_location))
}

/// A context for hooks outside a statement's transaction (after COMMIT):
/// settings, shared state, the user and database.
pub struct SessionCx<'a> {
    pub session: &'a crate::Session,
    pub guc: &'a Guc,
    pub role: storage::Oid,
    pub database: storage::Oid,
}

impl ext::Cx for SessionCx<'_> {
    fn guc(&self, name: &str) -> ext::Result<Option<String>> {
        Ok(self.guc.get(name))
    }
    fn set_guc(&self, _name: &str, _value: &str) -> ext::Result<()> {
        Err(no_session())
    }
    fn notice(&self, _notice: ext::Error) {}
    fn shared_state(
        &self,
        key: &str,
        init: &mut dyn FnMut() -> Arc<dyn std::any::Any + Send + Sync>,
    ) -> ext::Result<Arc<dyn std::any::Any + Send + Sync>> {
        let mut m = self.session.ext_shared.lock().unwrap();
        Ok(m.entry(key.to_string()).or_insert_with(init).clone())
    }
    fn current_user(&self) -> storage::Oid {
        self.role
    }
    fn database_oid(&self) -> storage::Oid {
        self.database
    }
    fn backend_pid(&self) -> i32 {
        self.session.backend_pid
    }
    fn session_start(&self) -> i64 {
        self.session.start_time
    }
}

/// A utility statement the statement hooks watch ([`utility_begin`]).
pub struct UtilityWatch {
    kind: eh::UtilityKind,
    query_id: i64,
    span: (i32, i32),
    level: u32,
    prev_span: (i32, i32),
    watching: Vec<&'static dyn eh::StatementHook>,
    /// (only with hooks watching: the clock read costs per statement)
    start: Option<std::time::Instant>,
}

/// `ProcessUtility_hook` of the loaded libraries before utility statement
/// `raw` of `sql` runs (`jumble`: its query identifier, when computed):
/// `post_parse_analyze` and `utility_start`; then the nesting level is
/// raised for what it runs (not for EXECUTE and PREPARE, as
/// pg_stat_statements counts their statements as top level).
/// [`utility_end`] after it.
pub fn utility_begin(
    session: &crate::Session,
    hooks: Vec<&'static dyn eh::StatementHook>,
    cx: &dyn ext::Cx,
    sql: &str,
    raw: &parser::ast::RawStmt,
    jumble: Option<(i64, eh::JumbleState)>,
) -> errors::Result<UtilityWatch> {
    let kind = utility_kind(&raw.stmt);
    let level = session.nest_level.get();
    let query_id = jumble.as_ref().map_or(0, |(id, _)| *id);
    if level == 0 {
        session.query_id.set(query_id);
    }
    let info = eh::Statement {
        query_string: sql,
        stmt_location: raw.stmt_location,
        stmt_len: raw.stmt_len,
        query_id,
        nesting_level: level,
        utility: Some(kind),
    };
    let mut watching = Vec::new();
    for h in hooks {
        let j = jumble.as_ref().map(|(_, j)| j);
        ext::host::host_result(h.post_parse_analyze(cx, &info, j))?;
        if ext::host::host_result(h.utility_start(cx, &info))? {
            watching.push(h);
        }
    }
    let span = (raw.stmt_location, raw.stmt_len);
    let prev_span = session.stmt_span.replace(span);
    session.utility_rows.set(None);
    if !matches!(kind, eh::UtilityKind::Execute | eh::UtilityKind::Prepare) {
        session.nest_level.set(level + 1);
    }
    Ok(UtilityWatch {
        kind,
        query_id,
        span,
        level,
        prev_span,
        start: (!watching.is_empty()).then(std::time::Instant::now),
        watching,
    })
}

/// After the utility statement [`utility_begin`] watched ran: the
/// nesting level back, and when it succeeded with command tag `tag`, the
/// hooks' `utility` with its rows.
pub fn utility_end(
    session: &crate::Session,
    w: UtilityWatch,
    cx: &dyn ext::Cx,
    sql: &str,
    tag: Option<&str>,
) -> errors::Result<()> {
    session.nest_level.set(w.level);
    session.stmt_span.set(w.prev_span);
    let Some(tag) = tag.filter(|_| !w.watching.is_empty()) else {
        return Ok(());
    };
    let rows = match w.kind {
        eh::UtilityKind::Rows => (tag.rsplit(' ').next())
            .and_then(|n| n.parse().ok())
            .or(session.utility_rows.get())
            .unwrap_or(0),
        _ => 0,
    };
    let info = eh::Statement {
        query_string: sql,
        stmt_location: w.span.0,
        stmt_len: w.span.1,
        query_id: w.query_id,
        nesting_level: w.level,
        utility: Some(w.kind),
    };
    let elapsed = w.start.map(|s| s.elapsed()).unwrap_or_default();
    for h in w.watching {
        ext::host::host_result(h.utility(cx, &info, elapsed, rows))?;
    }
    Ok(())
}
