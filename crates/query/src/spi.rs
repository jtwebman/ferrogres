//! A server programming interface for procedural languages
//! (src/backend/executor/spi.c): prepare a statement or expression with
//! the language's name-resolution hooks ([`ParamHooks`]), run it with
//! parameter values, cast values between types the way PL/pgSQL does
//! (`exec_cast_value`).
//!
//! Statements run in the caller's transaction. A volatile caller gets a
//! CommandCounterIncrement and (READ COMMITTED) a new snapshot before each
//! statement, like SQL functions. Utility statements the query crate runs
//! ([`crate::utility::utility`]) may change the catalogs: the new snapshot
//! goes to [`crate::Session::catalog`] (the server picks it up after the
//! statement).

use crate::analyze::{CoercionContext, Cx, ParamHooks, format_type_be};
use crate::exec::expr::{ExprState, Layout, Row, compile};
use crate::exec::typeio::{self, Env, IoCx};
use crate::exec::{self, ExecCx};
use crate::nodes::*;
use crate::plan::Planned;
use crate::{QueryCtx, Session};
use catalog::{CatalogSnapshot, SearchPath};
use errors::{PgError, Result, error, sqlstate};
use parser::RawParseMode;
use parser::ast::{CoercionForm, RawStmt, Stmt};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use storage::{Oid, Snapshot, Transaction};
use types::{Datum, OutputConfig};

/// The call handler of language `prolang`, if the session has one: an
/// extension's [`ext::lang::Language`] ([`crate::extlang`]).
pub(crate) fn language_handler(
    cat: &CatalogSnapshot,
    session: Option<&Session>,
    prolang: Oid,
) -> Option<crate::extlang::ExtLanguage> {
    session?;
    crate::extlang::ExtLanguage::of(cat, cat.language(prolang)?)
}

/// Whether functions in `prolang` run through a call handler
/// (`fmgr_info_other_lang`: every language but internal, C and SQL).
pub(crate) fn is_proc_language(cat: &CatalogSnapshot, prolang: Oid) -> bool {
    cat.language(prolang).is_some_and(|l| l.lanplcallfoid != 0)
}

/// One output column of a statement.
#[derive(Clone, Debug)]
pub struct SpiColumn {
    pub name: String,
    pub typ: Oid,
    pub typmod: i32,
}

/// What kind of statement ran (`SPI_OK_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpiKind {
    Select,
    Insert,
    Update,
    Delete,
    Merge,
    Utility,
}

/// A prepared statement (`SPIPlanPtr` with one statement).
pub enum SpiStmt {
    Planned {
        query: Box<Query>,
        planned: Box<Planned>,
        columns: Option<Vec<SpiColumn>>,
        /// Checked at each run (`ExecCheckPermissions`).
        perms: crate::aclchk::Perms,
        /// `queryId` (0: not computed) and the statement's place in the
        /// source text (`stmt_location`, `stmt_len`).
        query_id: i64,
        span: (i32, i32),
    },
    Utility(RawStmt),
    /// CALL, analyzed with the caller's parameters (`CallStmt`).
    Call {
        func: Box<FuncExpr>,
        /// The OUT values' columns, if the procedure has any.
        columns: Option<Vec<SpiColumn>>,
        /// The arguments in OUT/INOUT positions (`CallStmt.outargs`).
        outargs: Vec<Expr>,
    },
}

/// The result columns of `q` (its target list or RETURNING list), if
/// it returns rows.
pub(crate) fn columns_of(q: &Query) -> Option<Vec<SpiColumn>> {
    let tl = match q.command_type {
        CmdType::Select => &q.target_list,
        _ if !q.returning_list.is_empty() => &q.returning_list,
        _ => return None,
    };
    Some(
        tl.iter()
            .filter(|t| !t.resjunk)
            .map(|t| SpiColumn {
                name: t.resname.clone().unwrap_or_else(|| "?column?".into()),
                typ: t.expr.typ(),
                typmod: t.expr.typmod(),
            })
            .collect(),
    )
}

/// The statement of a plan a cursor can run (`SPI_is_cursor_plan`).
fn cursor_stmt(plan: &SpiPlan) -> Result<(&Query, &Planned, &crate::aclchk::Perms)> {
    // matches src/backend/executor/spi.c SPI_cursor_open_internal
    match &plan.stmts[..] {
        [
            SpiStmt::Planned {
                query,
                planned,
                perms,
                columns: Some(_),
                ..
            },
        ] => Ok((query, planned, perms)),
        [s] => {
            let tag = match s {
                SpiStmt::Planned { query, .. } => match query.command_type {
                    CmdType::Insert => "INSERT",
                    CmdType::Update => "UPDATE",
                    CmdType::Delete => "DELETE",
                    CmdType::Merge => "MERGE",
                    CmdType::Select => "SELECT INTO",
                },
                SpiStmt::Utility(raw) => match &raw.stmt {
                    Stmt::CreateTableAs(c) if c.is_select_into => "SELECT INTO",
                    st => crate::funccmds::tag(st),
                },
                SpiStmt::Call { .. } => "CALL",
            };
            Err(error!(
                sqlstate::INVALID_CURSOR_DEFINITION,
                "cannot open %s query as cursor", tag
            ))
        }
        _ => Err(error!(
            sqlstate::INVALID_CURSOR_DEFINITION,
            "cannot open multi-query plan as cursor"
        )),
    }
}

/// A prepared query string.
pub struct SpiPlan {
    /// The catalogs it was analyzed against (re-prepare if they changed).
    pub catalog: Arc<CatalogSnapshot>,
    pub sql: String,
    pub stmts: Vec<SpiStmt>,
}

impl SpiPlan {
    /// Still good with catalogs `now` after it was found good with `then`
    /// (first its own): see [`crate::Prepared::catalog_valid`]. Utility
    /// statements and CALLs replan at any change.
    pub fn catalog_valid(&self, then: &Arc<CatalogSnapshot>, now: &Arc<CatalogSnapshot>) -> bool {
        if Arc::ptr_eq(then, now) {
            return true;
        }
        let mut rels = Vec::new();
        for s in &self.stmts {
            match s {
                SpiStmt::Planned { perms, .. } => rels.extend(perms.relids()),
                _ => return false,
            }
        }
        then.plan_still_valid(now, &rels)
    }

    /// The result columns of the last statement, if it returns rows.
    pub fn columns(&self) -> Option<&[SpiColumn]> {
        match self.stmts.last()? {
            SpiStmt::Planned { columns, .. } => columns.as_deref(),
            SpiStmt::Utility(_) => None,
            SpiStmt::Call { columns, .. } => columns.as_deref(),
        }
    }

    /// Whether the last statement returns rows (`SPI_is_cursor_plan`'s
    /// result descriptor): [`Self::columns`], or EXPLAIN / SHOW / FETCH.
    pub fn returns_tuples(&self) -> bool {
        match self.stmts.last() {
            Some(SpiStmt::Utility(raw)) => matches!(
                raw.stmt,
                Stmt::Explain(_) | Stmt::VariableShow(_) | Stmt::Fetch(_)
            ),
            _ => self.columns().is_some(),
        }
    }

    /// `CreateCommandTag` of the last statement.
    pub fn tag(&self) -> String {
        let st = match self.stmts.last() {
            Some(SpiStmt::Planned { query, .. }) => match query.command_type {
                CmdType::Select => "SELECT",
                CmdType::Insert => "INSERT",
                CmdType::Update => "UPDATE",
                CmdType::Delete => "DELETE",
                CmdType::Merge => "MERGE",
            },
            Some(SpiStmt::Utility(raw)) => match &raw.stmt {
                Stmt::Transaction(t) => transaction_tag(t.kind),
                Stmt::Explain(_) => "EXPLAIN",
                Stmt::VariableShow(_) => "SHOW",
                Stmt::Fetch(f) if f.ismove => "MOVE",
                Stmt::Fetch(_) => "FETCH",
                Stmt::Select(s) if s.into_clause.is_some() => "SELECT INTO",
                // ponytail: DDL (the event trigger tags) and function
                // commands only; others are "???" until one
                // CreateCommandTag covers every statement
                st => {
                    return crate::evtrig::create_command_tag(st)
                        .unwrap_or_else(|| crate::funccmds::tag(st).into());
                }
            },
            Some(SpiStmt::Call { .. }) => "CALL",
            None => "",
        };
        st.into()
    }

    /// `exec_simple_check_plan`: a single-row, single-column SELECT of
    /// one expression with no table, subquery, aggregate or set-returning
    /// function (PL/pgSQL evaluates these outside SPI).
    pub fn is_simple(&self) -> bool {
        let [SpiStmt::Planned { query: q, .. }] = &self.stmts[..] else {
            return false;
        };
        if q.command_type != CmdType::Select
            || !q.rtable.is_empty()
            || q.has_aggs
            || q.has_window_funcs
            || !q.cte_list.is_empty()
            || !q.sort_clause.is_empty()
            || !q.group_clause.is_empty()
            || q.having_qual.is_some()
            || q.limit_count.is_some()
            || q.limit_offset.is_some()
            || !q.distinct_clause.is_empty()
            || q.set_operations.is_some()
            || q.jointree.quals.is_some()
            || q.target_list.len() != 1
        {
            return false;
        }
        let mut simple = true;
        walk_expr(&q.target_list[0].expr, 0, &mut |e, _| {
            if matches!(e, Expr::SubLink(_)) || matches!(e, Expr::Func(f) if f.funcretset) {
                simple = false;
            }
            simple
        });
        simple
    }
}

/// A finished statement (`SPI_tuptable`, `SPI_processed`).
#[derive(Debug)]
pub struct SpiResult {
    pub kind: SpiKind,
    pub columns: Vec<SpiColumn>,
    pub rows: Vec<Row>,
    /// Rows returned or affected.
    pub processed: u64,
    /// With [`Spi::partial`]: the error that stopped the query after
    /// `rows` (a cursor would have returned those first).
    pub error: Option<PgError>,
}

/// An open internal subtransaction ([`Spi::begin_subxact`]).
#[must_use]
pub struct SubXact {
    guc_level: u32,
    catalog: Option<Arc<CatalogSnapshot>>,
    catalog_changed: bool,
    /// `prevXactReadOnly`: `transaction_read_only` when it started.
    read_only: String,
}

/// `_SPI_error_callback`: a syntax error position becomes one in `sql` as
/// the internal query, else `SQL statement "..."` context.
pub(crate) fn sql_statement_context(e: PgError, sql: &str) -> PgError {
    spi_error_context(e, RawParseMode::Default, sql)
}

/// [`sql_statement_context`] for `sql` parsed in `mode`.
pub(crate) fn spi_error_context(mut e: PgError, mode: RawParseMode, sql: &str) -> PgError {
    // matches src/backend/executor/spi.c _SPI_error_callback
    if let Some(p) = e.position.filter(|&p| p > 0) {
        e.position = None;
        e.internal_position = Some(p);
        e.internal_query = Some(sql.to_string());
        return e;
    }
    let id = match mode {
        RawParseMode::PlpgsqlExpr => "PL/pgSQL expression \"%s\"",
        RawParseMode::PlpgsqlAssign1
        | RawParseMode::PlpgsqlAssign2
        | RawParseMode::PlpgsqlAssign3 => "PL/pgSQL assignment \"%s\"",
        _ => "SQL statement \"%s\"",
    };
    exec::sqlfunc::add_context(
        e,
        errors::Msg {
            id,
            args: vec![errors::Arg::from(sql)],
        },
    )
}

/// `CreateCommandTag` of a transaction statement.
pub(crate) fn transaction_tag(kind: parser::ast::TransactionStmtKind) -> &'static str {
    use parser::ast::TransactionStmtKind as T;
    match kind {
        T::Begin => "BEGIN",
        T::Start => "START TRANSACTION",
        T::Commit => "COMMIT",
        T::Rollback | T::RollbackTo => "ROLLBACK",
        T::Savepoint => "SAVEPOINT",
        T::Release => "RELEASE",
        T::Prepare => "PREPARE TRANSACTION",
        T::CommitPrepared => "COMMIT PREPARED",
        T::RollbackPrepared => "ROLLBACK PREPARED",
    }
}

/// The date/time configs a [`Spi`] runs statements with: the caller's,
/// then one per combination of DateStyle, IntervalStyle and TimeZone that
/// procedural code SET since (kept until the call ends, so references
/// handed out stay good; a loop switching between zones makes one each).
struct DtConfigs<'a> {
    base: &'a types::DateTimeConfig,
    /// The settings `base` goes with (as the GUCs were at connect).
    base_key: u64,
    more: std::cell::OnceCell<Box<DtNode>>,
    /// 0: `base`, n: the nth of `more`.
    cur: Cell<usize>,
}

struct DtNode {
    key: u64,
    dt: types::DateTimeConfig,
    next: std::cell::OnceCell<Box<DtNode>>,
}

impl<'a> DtConfigs<'a> {
    fn new(base: &'a types::DateTimeConfig, g: &guc::Guc) -> DtConfigs<'a> {
        DtConfigs {
            base,
            base_key: dt_key(g),
            more: Default::default(),
            cur: Cell::new(0),
        }
    }

    fn current(&self) -> &types::DateTimeConfig {
        let mut node = &self.more;
        let mut dt = self.base;
        for _ in 0..self.cur.get() {
            let n = node.get().expect("config made");
            (dt, node) = (&n.dt, &n.next);
        }
        dt
    }

    /// Switch to the config for the settings in `g`, made if new.
    fn refresh(&self, g: &guc::Guc, xact: &Transaction) {
        let key = dt_key(g);
        if key == self.base_key {
            self.cur.set(0);
            return;
        }
        let mut slot = &self.more;
        let mut i = 1;
        while let Some(n) = slot.get() {
            if n.key == key {
                break;
            }
            (slot, i) = (&n.next, i + 1);
        }
        let n = slot.get_or_init(|| {
            Box::new(DtNode {
                key,
                dt: crate::datetime_config(self.base, g),
                next: Default::default(),
            })
        });
        // a COMMIT may have happened since it was made
        n.dt.xact_start.set(xact.start_timestamp());
        self.cur.set(i);
    }
}

/// What a date/time config is built from (see [`crate::datetime_config`]).
fn dt_key(g: &guc::Guc) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        g.str("DateStyle"),
        g.enum_str("IntervalStyle"),
        g.str("TimeZone"),
    )
        .hash(&mut h);
    h.finish()
}

fn role_names(g: &guc::Guc) -> (String, String) {
    (
        g.str("role").to_string(),
        g.str("session_authorization").to_string(),
    )
}

/// A connection to the executor for procedural code (`SPI_connect`).
pub struct Spi<'a> {
    pub xact: &'a Transaction,
    pub xact_snapshot: Cell<bool>,
    /// `transaction_read_only`.
    pub read_only: bool,
    /// The caller isn't volatile: no CommandCounterIncrement or new
    /// snapshots, and no writes.
    pub readonly_func: Cell<bool>,
    sp: Cell<&'a SearchPath>,
    cfg: Cell<OutputConfig>,
    /// The caller's date/time config, and the ones SET made since ([`Self::dt`]).
    dt: DtConfigs<'a>,
    /// [`guc::Guc::changes`] when the settings were last read.
    seen: Cell<u64>,
    env: Cell<Env<'a>>,
    /// `role` and `session_authorization` as of the last [`Self::refresh_settings`].
    roles: RefCell<(String, String)>,
    pub cancel: &'a AtomicBool,
    snapshot: RefCell<Snapshot>,
    fresh: Cell<bool>,
    /// The caller may end transactions (`_SPI_current->atomic` is false):
    /// a CALL or DO it runs may too.
    pub nonatomic: Cell<bool>,
    /// A snapshot was taken in this transaction (`FirstSnapshotSet`);
    /// false after a procedure's COMMIT until its next query.
    snapshot_set: Cell<bool>,
    /// A query that fails midway gives the rows before the error and
    /// the error (for a FOR loop over a cursor).
    pub partial: Cell<bool>,
    /// The search_path setting `sp` was computed from (set_config() can change it).
    sp_setting: RefCell<String>,
    /// Plan for `cursor_tuple_fraction` of the rows (a cursor's query,
    /// `CURSOR_OPT_FAST_PLAN`).
    pub fast_plan: Cell<bool>,
}

impl<'a> Spi<'a> {
    /// For a function called by the executor (`None` without a session).
    pub fn from_exec(cx: &ExecCx<'a>, readonly_func: bool) -> Option<Spi<'a>> {
        let g = cx.io.env?.guc.guc();
        let (dt, seen, sp) = (
            DtConfigs::new(cx.io.dt, &g),
            g.changes(),
            g.str("search_path").to_string(),
        );
        drop(g);
        Some(Spi {
            xact: cx.xact,
            xact_snapshot: Cell::new(cx.xact_snapshot),
            read_only: cx.read_only,
            readonly_func: Cell::new(readonly_func),
            sp: Cell::new(cx.io.sp),
            cfg: Cell::new(cx.io.cfg),
            dt,
            seen: Cell::new(seen),
            env: Cell::new(cx.io.env?),
            roles: RefCell::new(role_names(&cx.io.env?.guc.guc())),
            cancel: cx.cancel,
            snapshot: RefCell::new(cx.snapshot.clone()),
            fresh: Cell::new(false),
            nonatomic: Cell::new(false),
            snapshot_set: Cell::new(true),
            partial: Cell::new(false),
            sp_setting: RefCell::new(sp),
            fast_plan: Cell::new(false),
        })
    }

    /// For a built-in that runs a query (`ts_stat`): read-only, with a
    /// fresh snapshot (`None` without a session).
    pub fn from_io(io: &IoCx<'a>) -> Option<Spi<'a>> {
        let env = io.env?;
        let mut snap = env.xact.snapshot();
        snap.curcid = env.xact.command_id(false);
        let g = env.guc.guc();
        let (dt, seen, sp) = (
            DtConfigs::new(io.dt, &g),
            g.changes(),
            g.str("search_path").to_string(),
        );
        drop(g);
        Some(Spi {
            xact: env.xact,
            xact_snapshot: Cell::new(false),
            read_only: env.read_only,
            readonly_func: Cell::new(true),
            sp: Cell::new(io.sp),
            cfg: Cell::new(io.cfg),
            dt,
            seen: Cell::new(seen),
            env: Cell::new(env),
            roles: RefCell::new(role_names(&env.guc.guc())),
            cancel: env.cancel,
            snapshot: RefCell::new(snap),
            fresh: Cell::new(false),
            nonatomic: Cell::new(false),
            snapshot_set: Cell::new(true),
            partial: Cell::new(false),
            sp_setting: RefCell::new(sp),
            fast_plan: Cell::new(false),
        })
    }

    /// For a statement of the session (DO, CALL).
    pub fn from_ctx(ctx: &QueryCtx<'a>) -> Spi<'a> {
        let g = ctx.guc.guc();
        let (dt, seen, sp) = (
            DtConfigs::new(ctx.dt, &g),
            g.changes(),
            g.str("search_path").to_string(),
        );
        drop(g);
        Spi {
            xact: ctx.xact,
            xact_snapshot: Cell::new(ctx.xact_snapshot),
            read_only: ctx.read_only,
            readonly_func: Cell::new(false),
            sp: Cell::new(ctx.search_path),
            cfg: Cell::new(ctx.output),
            dt,
            seen: Cell::new(seen),
            roles: RefCell::new(role_names(&ctx.guc.guc())),
            env: Cell::new(Env {
                guc: ctx.guc,
                session: ctx.session,
                role: ctx.role,
                superuser: ctx.superuser,
                xact: ctx.xact,
                read_only: ctx.read_only,
                cancel: ctx.cancel,
                snapshot: None,
            }),
            cancel: ctx.cancel,
            snapshot: RefCell::new(ctx.snapshot.clone()),
            fresh: Cell::new(false),
            nonatomic: Cell::new(false),
            snapshot_set: Cell::new(true),
            partial: Cell::new(false),
            sp_setting: RefCell::new(sp),
            fast_plan: Cell::new(false),
        }
    }

    /// The search path now in force.
    pub fn sp(&self) -> &'a SearchPath {
        self.sp.get()
    }

    /// Pick up settings procedural code may have changed (SET,
    /// set_config(), a function's SET items ending, a transaction or
    /// subtransaction rolling back): the search path, the isolation level,
    /// the output settings and the date/time config.
    ///
    /// Upstream's GUC assign hooks set globals (`session_timezone`,
    /// `DateStyle`, ...) that the next statement reads. Here statements
    /// get these from the config they run with, built per top-level
    /// statement, so procedural code checks [`guc::Guc::changes`] before
    /// each statement, expression or I/O call ([`Self::io`], [`Self::dt`])
    /// and, when settings moved, rebuilds its own config ([`DtConfigs`]).
    /// The top-level statement's own executor keeps its config: a value it
    /// computes after a function call in the same statement that SETs the
    /// zone still uses the old one (stock: the new one).
    ///
    /// Readers call this implicitly, some while a caller holds the
    /// settings borrowed (a hook reading them around SPI): then nothing
    /// is read, and the next call picks the change up.
    pub fn refresh_settings(&self) {
        let Some(g) = self.env().guc.try_guc() else {
            return;
        };
        let changes = g.changes();
        if self.seen.replace(changes) == changes {
            return;
        }
        let names = role_names(&g);
        if *self.roles.borrow() != names {
            // SetCurrentRoleId / SetSessionAuthorization: the code now runs as
            // that user (a role the catalogs don't know leaves it as it was).
            let name = match names.0.as_str() {
                "" | "none" => names.1.as_str(),
                r => r,
            };
            if let Some((oid, rolsuper)) = self
                .catalog()
                .ok()
                .and_then(|c| c.authid_by_name(name).map(|a| (a.oid, a.rolsuper)))
            {
                let mut env = self.env.get();
                (env.role, env.superuser) = (oid, rolsuper);
                self.env.set(env);
            }
            *self.roles.borrow_mut() = names;
        }
        self.cfg.set(crate::output_config(&g));
        self.dt.refresh(&g, self.xact);
        let setting = g.get("search_path").unwrap_or_default();
        let iso = g.get("transaction_isolation");
        drop(g);
        let s = self.session();
        self.xact_snapshot.set(matches!(
            iso.as_deref(),
            Some("repeatable read" | "serializable")
        ));
        if *self.sp_setting.borrow() == setting {
            return;
        }
        *self.sp_setting.borrow_mut() = setting.clone();
        let Ok(cat) = self.catalog() else { return };
        let temp = s.temp_namespace(self.xact);
        let Ok(sp) = cat.search_path(&setting, self.env().role, temp) else {
            return;
        };
        if sp == *self.sp.get() {
            return;
        }
        let r = s.intern_search_path(sp);
        self.sp.set(r);
    }

    /// The running environment: its user follows SET ROLE / SET SESSION
    /// AUTHORIZATION run by the code ([`Self::refresh_settings`]).
    pub fn env(&self) -> Env<'a> {
        self.env.get()
    }

    pub fn session(&self) -> &'a Session {
        self.env().session
    }

    /// The session's current catalogs.
    pub fn catalog(&self) -> Result<Arc<CatalogSnapshot>> {
        self.session().catalog.borrow().clone().ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "SPI used without session catalogs"
            )
        })
    }

    /// The date/time config now in force.
    pub fn dt(&self) -> &types::DateTimeConfig {
        self.refresh_settings();
        self.dt.current()
    }

    pub fn io<'c>(&'c self, cat: &'c CatalogSnapshot) -> IoCx<'c> {
        IoCx {
            cat,
            sp: self.sp(),
            dt: self.dt(),
            cfg: self.cfg.get(),
            env: Some(self.env()),
        }
    }

    /// `BeginInternalSubTransaction` (a PL/pgSQL exception block): a
    /// storage subtransaction and a GUC nest level; the session's catalogs
    /// as they are now come back if it rolls back.
    pub fn begin_subxact(&self) -> SubXact {
        let s = self.session();
        self.xact.begin_sub();
        let mut g = self.env().guc.guc();
        SubXact {
            guc_level: g.new_nest_level(),
            read_only: g.get("transaction_read_only").unwrap_or_default(),
            catalog: s.catalog.borrow().clone(),
            catalog_changed: s.catalog_changed.get(),
        }
    }

    /// `ReleaseCurrentSubTransaction`.
    pub fn release_subxact(&self, sub: SubXact) {
        let mut g = self.env().guc.guc();
        g.end_nest_level(true, sub.guc_level);
        // matches xact.c CommitSubTransaction: `XactReadOnly =
        // s->prevXactReadOnly`
        if g.get("transaction_read_only")
            .is_some_and(|v| v != sub.read_only)
        {
            let _ = g.set(
                "transaction_read_only",
                Some(&sub.read_only),
                guc::Context::Suset,
                guc::Source::Session,
                guc::Action::Local,
            );
        }
        drop(g);
        let nest = self.xact.nest_level() + 1;
        (self.session().stats.borrow_mut()).at_eosubxact(true, nest);
        self.xact.commit_sub();
    }

    /// `RollbackAndReleaseCurrentSubTransaction`: its writes, settings and
    /// catalog changes are undone (deferred trigger events it queued go
    /// lazily, see `trigger::deferred_state`).
    pub fn rollback_subxact(&self, sub: SubXact) -> Result<()> {
        let s = self.session();
        self.env().guc.guc().end_nest_level(false, sub.guc_level);
        *s.catalog.borrow_mut() = sub.catalog;
        s.catalog_changed.set(sub.catalog_changed);
        let nest = self.xact.nest_level() + 1;
        s.stats.borrow_mut().at_eosubxact(false, nest);
        let r = self.xact.abort_sub();
        self.refresh_settings();
        r
    }

    /// `SPI_commit`/`SPI_rollback` (and the `_and_chain` forms): end the
    /// transaction and start the next one. The caller has checked that
    /// this is allowed (non-atomic, no subtransaction open).
    pub fn end_transaction(&self, commit: bool, chain: bool) -> Result<()> {
        let s = self.session();
        let Some(end) = &s.xact_end else {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "transaction control needs a server"
            ));
        };
        self.with_ctx_nosnap(crate::portalcmds::hold_pinned)?;
        if commit && s.has_on_commit() {
            // PreCommit: deferred triggers, holdable cursors, ON COMMIT.
            if let Some(c) = self.with_ctx(crate::utility::pre_commit)? {
                s.set_catalog(Arc::new(c));
            }
        }
        const CHARS: [&str; 3] = [
            "transaction_isolation",
            "transaction_read_only",
            "transaction_deferrable",
        ];
        let gc = self.env().guc;
        let saved = CHARS.map(|n| gc.guc().get(n).unwrap_or_default());
        gc.guc().end_nest_level(commit, 1);
        let ours = s.catalog.borrow().clone();
        let base = s.catalog_base.borrow().clone();
        let ddl = match (base, ours) {
            (Some(b), Some(o)) if commit && !s.catalog_committed() => Some((b, o)),
            _ => None,
        };
        let latest = end.end(self.xact, commit, ddl, types::datetime::current_timestamp());
        crate::snapmgr::at_eoxact(&self.xact.cluster().smgr, &s.exported_snapshots);
        let ok = commit && latest.is_ok();
        s.stats.borrow_mut().at_eoxact(ok);
        // The next transaction: AND CHAIN keeps the characteristics.
        {
            let mut g = gc.guc();
            g.start_transaction();
            for (n, v) in CHARS.iter().zip(saved) {
                let v = if chain {
                    Some(v)
                } else {
                    g.get(&format!("default_{n}"))
                };
                let _ = g.set(
                    n,
                    v.as_deref(),
                    guc::Context::Suset,
                    guc::Source::Session,
                    guc::Action::Set,
                );
            }
            let lz4 = g
                .get("default_toast_compression")
                .is_none_or(|v| v != "pglz");
            self.xact
                .set_default_toast_compression(if lz4 { b'l' } else { b'p' });
        }
        let latest = latest?;
        s.catalog_changed.set(false);
        *s.catalog.borrow_mut() = Some(latest.clone());
        *s.catalog_base.borrow_mut() = Some(latest);
        end.started(gc.guc().int("transaction_timeout"));
        s.xact_gen.set(s.xact_gen.get() + 1);
        s.xact_restarts.set(s.xact_restarts.get() + 1);
        // StartTransaction inside a non-atomic context: the new start time
        // (the caller's config too: it is the one a CALL's caller reads)
        let start = self.xact.start_timestamp();
        self.dt.base.xact_start.set(start);
        self.dt().xact_start.set(start);
        self.fresh.set(false);
        self.snapshot_set.set(false);
        self.refresh_settings();
        *self.snapshot.borrow_mut() = self.xact.snapshot();
        Ok(())
    }

    /// Queue a notice (RAISE) to go to the client.
    pub fn notice(&self, n: PgError) {
        self.session().notices.borrow_mut().push(n);
    }

    pub fn format_type(&self, cat: &CatalogSnapshot, t: Oid) -> String {
        format_type_be(cat, self.sp(), t)
    }

    /// `CheckCachedPlan` for `plan`, made or last found good with catalogs
    /// `then`: if it looks good with the session's catalogs, lock the
    /// relations it uses (a lock not held yet takes up the catalogs
    /// committed meanwhile, [`crate::Session::accept_invalidations`]) and
    /// look again. The catalogs it is good with, or `None`: plan it again.
    // matches src/backend/utils/cache/plancache.c CheckCachedPlan
    pub fn recheck(
        &self,
        plan: &SpiPlan,
        then: &Arc<CatalogSnapshot>,
    ) -> Result<Option<Arc<CatalogSnapshot>>> {
        let now = self.catalog()?;
        if !plan.catalog_valid(then, &now) {
            return Ok(None);
        }
        for s in &plan.stmts {
            // (none to lock: a simple expression's plan)
            if let SpiStmt::Planned { query, perms, .. } = s
                && !perms.relids().is_empty()
            {
                self.lock_query(query)?;
            }
        }
        let after = self.catalog()?;
        Ok(plan.catalog_valid(&now, &after).then_some(after))
    }

    /// `AcquireExecutorLocks` for one query: its relations, in the modes
    /// parse analysis takes.
    pub(crate) fn lock_query(&self, query: &Query) -> Result<()> {
        self.with_ctx_nosnap(|ctx| crate::lockcmds::lock_query(ctx, query, None))
    }

    /// `SPI_prepare_extended`: parse `sql` in `mode` and analyze and plan
    /// it with `hooks` resolving names. Error positions are within `sql`.
    pub fn prepare(
        &self,
        sql: &str,
        mode: RawParseMode,
        hooks: Option<&dyn ParamHooks>,
    ) -> Result<SpiPlan> {
        let mut notices = Vec::new();
        let raws = parser::raw_parser_mode(sql, mode, Default::default(), &mut notices);
        self.session().notices.borrow_mut().extend(notices);
        self.prepare_raws(sql, raws?, hooks)
    }

    /// Analyze and plan `raws` on the session's catalogs. Analysis locks
    /// the relations a statement uses; a lock that took up committed
    /// catalog changes ([`crate::Session::accept_invalidations`]) has them
    /// all analyzed again on those (stock's relcache is current at once).
    fn prepare_raws(
        &self,
        sql: &str,
        raws: Vec<RawStmt>,
        hooks: Option<&dyn ParamHooks>,
    ) -> Result<SpiPlan> {
        loop {
            let cat = self.catalog()?;
            let stmts = (raws.iter())
                .map(|raw| self.prepare_one(&cat, sql, raw, hooks))
                .collect::<Result<Vec<_>>>()?;
            if self.session().accepted_catalog(&cat).is_none() {
                // (moved, not cloned: a derived Clone of a deeply nested
                // parse tree has no stack depth check)
                let stmts = (stmts.into_iter().zip(raws))
                    .map(|(st, raw)| st.unwrap_or(SpiStmt::Utility(raw)))
                    .collect();
                return Ok(SpiPlan {
                    catalog: cat,
                    sql: sql.into(),
                    stmts,
                });
            }
        }
    }

    /// `_SPI_prepare_oneshot_plan` + `_SPI_execute_plan` over the raw parse
    /// list: each statement is analyzed right before it runs, so later ones
    /// see the effects of earlier ones. `check(plan, is_last)` vets each
    /// one-statement plan before it runs. Returns the last result.
    pub fn execute_oneshot(
        &self,
        sql: &str,
        mode: RawParseMode,
        hooks: Option<&dyn ParamHooks>,
        params: &[Option<Datum>],
        limit: u64,
        check: &mut dyn FnMut(&SpiPlan, bool) -> Result<()>,
    ) -> Result<SpiResult> {
        let mut notices = Vec::new();
        let raws = parser::raw_parser_mode(sql, mode, Default::default(), &mut notices);
        self.session().notices.borrow_mut().extend(notices);
        let raws = raws?;
        let n = raws.len();
        let mut last = None;
        for (i, raw) in raws.into_iter().enumerate() {
            let plan = self.prepare_raws(sql, vec![raw], hooks)?;
            check(&plan, i + 1 == n)?;
            last = Some(self.execute(&plan, params, limit)?);
        }
        Ok(last.unwrap_or(SpiResult {
            kind: SpiKind::Utility,
            columns: Vec::new(),
            rows: Vec::new(),
            processed: 0,
            error: None,
        }))
    }

    fn prepare_one(
        &self,
        cat: &CatalogSnapshot,
        sql: &str,
        raw: &RawStmt,
        hooks: Option<&dyn ParamHooks>,
    ) -> Result<Option<SpiStmt>> {
        self.refresh_settings();
        let cx = Cx {
            cat,
            sp: self.sp(),
            dt: self.dt(),
            sql,
            params: hooks,
            warnings: Default::default(),
            opened: Default::default(),
        };
        if let Stmt::Call(c) = &raw.stmt {
            let (func, p, outargs) = crate::funccmds::analyze_call_out(&cx, &c.funccall)?;
            let columns = crate::funccmds::out_columns(cat, &p, &func)?.map(|cols| {
                cols.into_iter()
                    .map(|c| SpiColumn {
                        name: c.name,
                        typ: c.type_oid,
                        typmod: c.type_modifier,
                    })
                    .collect()
            });
            return Ok(Some(SpiStmt::Call {
                func: Box::new(func),
                columns,
                outargs,
            }));
        }
        if !crate::handles(&raw.stmt) && !matches!(raw.stmt, Stmt::PLAssign(_)) {
            // (the caller moves `raw` in)
            return Ok(None);
        }
        let analyzed = crate::analyze::analyze(&cx, &raw.stmt);
        self.session()
            .notices
            .borrow_mut()
            .extend(cx.take_warnings());
        let mut query = analyzed?;
        crate::analyze::collate::assign_query_collations(cat, &mut query);
        crate::aclchk::mark(cat, &mut query, Some(&raw.stmt));
        let span = (raw.stmt_location, raw.stmt_len);
        let query_id = crate::modules::analyzed(&self.io(cat), sql, span, &query)?;
        let rls = crate::rowsecurity::RlsEnv::of(self.env().guc, self.env().role);
        crate::rewrite::rewrite(cat, self.sp(), self.dt(), Some(rls), &mut query)?;
        // parserOpenTable, AcquireRewriteLocks
        self.lock_query(&query)?;
        let perms = crate::aclchk::perms_of(&query);
        // pg_plan_queries: costed with the session's planner settings
        let mut env =
            crate::plan::indxpath::Env::from_guc(self.xact.cluster(), &self.env().guc.guc());
        (env.role, env.superuser) = (self.env().role, self.env().superuser);
        if self.fast_plan.get() {
            env.fast_plan(&self.env().guc.guc());
        }
        env.temp_nsp = self.session().temp_namespace(self.xact);
        env.spc_costs = cat.tablespace_page_costs(self.xact)?;
        let pcx = std::rc::Rc::new(crate::fdw::PlanCx::new(cat, self.env()));
        env.fdw = Some(pcx.clone());
        let start = std::time::Instant::now();
        let planned = {
            let _nest = self.session().nest();
            crate::plan::plan_with(cat, &query, Some(&env))?
        };
        pcx.take_error()?;
        crate::modules::planned(&self.io(cat), sql, span, query_id, start.elapsed())?;
        let columns = columns_of(&query);
        Ok(Some(SpiStmt::Planned {
            perms,
            query: Box::new(query),
            planned: Box::new(planned),
            columns,
            query_id,
            span,
        }))
    }

    /// The snapshot for the next statement: CommandCounterIncrement, then
    /// a new snapshot (READ COMMITTED) or the old one with the new command
    /// id, unless the caller is read-only.
    fn next_snapshot(&self) -> Result<Snapshot> {
        if !self.readonly_func.get() {
            self.xact.command_counter_increment()?;
            let mut snap = self.snapshot.borrow_mut();
            if !self.snapshot_set.get() {
                // the first of a transaction COMMIT/ROLLBACK started: a
                // SERIALIZABLE one takes part in SSI from here
                let g = self.env().guc.guc();
                *snap = if g.get("transaction_isolation").as_deref() == Some("serializable") {
                    let ro = g.get("transaction_read_only").as_deref() == Some("on");
                    let deferrable = g.get("transaction_deferrable").as_deref() == Some("on");
                    self.xact.serializable_snapshot(ro, deferrable)?
                } else {
                    self.xact.snapshot()
                };
            } else if !self.fresh.get() && !self.xact_snapshot.get() {
                *snap = self.xact.snapshot();
            }
            self.fresh.set(true);
            self.snapshot_set.set(true);
            snap.curcid = self.xact.command_id(false);
        }
        Ok(self.snapshot.borrow().clone())
    }

    /// `SPI_execute_with_args`: prepare `sql` with parameters of `types`
    /// and run it with `params`; errors get the `SQL statement "..."`
    /// context (`_SPI_error_callback`).
    pub fn execute_with_args(
        &self,
        sql: &str,
        types: &[Oid],
        params: &[Option<Datum>],
        limit: u64,
    ) -> Result<SpiResult> {
        let plan = self.prepare_with_args(sql, types)?;
        self.execute(&plan, params, limit)
            .map_err(|e| sql_statement_context(e, sql))
    }

    /// `SPI_prepare(sql, nargs, types)`, errors with the `SQL statement`
    /// context.
    pub fn prepare_with_args(&self, sql: &str, types: &[Oid]) -> Result<SpiPlan> {
        let pp = crate::analyze::ParseParams {
            types: RefCell::new(types.to_vec()),
            variable: false,
        };
        let hooks = crate::funccmds::EnrParams(&pp, self.session());
        self.prepare(sql, RawParseMode::Default, Some(&hooks))
            .map_err(|e| sql_statement_context(e, sql))
    }

    /// `SPI_execute_plan_with_paramlist`: run every statement of `plan`
    /// with `params` as the `PARAM_EXTERN` values (`$1` first); the last
    /// one's result. `limit` > 0 stops a SELECT after that many rows.
    pub fn execute(
        &self,
        plan: &SpiPlan,
        params: &[Option<Datum>],
        limit: u64,
    ) -> Result<SpiResult> {
        let cat = &plan.catalog;
        let mut last = None;
        for s in &plan.stmts {
            last = Some(self.execute_one(cat, &plan.sql, s, params, limit)?);
        }
        Ok(last.unwrap_or(SpiResult {
            kind: SpiKind::Utility,
            columns: Vec::new(),
            rows: Vec::new(),
            processed: 0,
            error: None,
        }))
    }

    pub(crate) fn execute_one(
        &self,
        cat: &CatalogSnapshot,
        sql: &str,
        s: &SpiStmt,
        params: &[Option<Datum>],
        limit: u64,
    ) -> Result<SpiResult> {
        let (query, planned, columns, perms, query_id, span) = match s {
            SpiStmt::Planned {
                query,
                planned,
                columns,
                perms,
                query_id,
                span,
            } => (query, planned, columns, perms, *query_id, *span),
            SpiStmt::Utility(raw) => return self.utility(cat, sql, raw),
            SpiStmt::Call { func, columns, .. } => {
                let nonatomic = self.session().nonatomic.replace(self.nonatomic.get());
                let r = self.with_ctx(|ctx| crate::funccmds::run_call(ctx, func, params));
                self.session().nonatomic.set(nonatomic);
                let (row, notices) = r?;
                self.session().notices.borrow_mut().extend(notices);
                let columns = columns.clone().unwrap_or_default();
                let rows: Vec<Row> = if columns.is_empty() {
                    Vec::new()
                } else {
                    vec![row.unwrap_or_else(|| vec![None; columns.len()])]
                };
                return Ok(SpiResult {
                    kind: SpiKind::Utility,
                    processed: rows.len() as u64,
                    columns,
                    rows,
                    error: None,
                });
            }
        };
        if self.readonly_func.get()
            && let Some(what) = query.not_read_only()
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "%s is not allowed in a non-volatile function", what
            ));
        }
        crate::aclchk::check_as(cat, self.env().role, self.env().superuser, perms)?;
        // AcquireExecutorLocks: the plan's relations, at each run; a lock
        // not held yet takes up committed catalog changes
        // (matches src/backend/utils/cache/plancache.c AcquireExecutorLocks)
        self.lock_query(query)?;
        let snap = self.next_snapshot()?;
        let mut cx = ExecCx::new(
            self.xact.cluster(),
            self.xact,
            &snap,
            self.io(cat),
            self.cancel,
            planned,
        );
        cx.xact_snapshot = self.xact_snapshot.get();
        cx.read_only = self.read_only;
        cx.ext_params = params.to_vec();
        // ExecutorStart_hook .. ExecutorEnd_hook
        // ponytail: the hooks see a copy of the plan; borrow it if that shows
        let hooked = crate::modules::has_executor_hooks(&cx.io).then(|| {
            crate::Prepared::bare(
                (**query).clone(),
                (**planned).clone(),
                sql.into(),
                span,
                query_id,
            )
        });
        let watch = match &hooked {
            Some(p) => {
                self.ctx_with(&snap, |ctx| crate::modules::executor_start(ctx, p, params))?
            }
            None => None,
        };
        if let Some(i) = watch.as_ref().map(|w| w.instrument)
            && (i.rows || i.timer)
        {
            let mut ins = crate::exec::instr::Instrumentation::new(i.timer);
            ins.buffers = i.buffers;
            cx.instr = Some(ins);
            cx.instrument_ctes()?;
        }
        let nest = self.session().nest();
        let kind = match query.command_type {
            CmdType::Select => SpiKind::Select,
            CmdType::Insert => SpiKind::Insert,
            CmdType::Update => SpiKind::Update,
            CmdType::Delete => SpiKind::Delete,
            CmdType::Merge => SpiKind::Merge,
        };
        let mut error = None;
        let (processed, rows) = if let Plan::ModifyTable { .. } = planned.plan {
            exec::modify::run(&cx, &planned.plan)?
        } else {
            let mut node = exec::init(&cx, &planned.plan)?;
            let mut rows = Vec::new();
            loop {
                match node.next(&cx) {
                    Ok(Some(r)) => {
                        cx.check_cancel()?;
                        rows.push(r);
                        if limit > 0 && rows.len() as u64 >= limit {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) if self.partial.get() => {
                        error = Some(e);
                        break;
                    }
                    Err(e) => return Err(e),
                }
            }
            // ExecutorFinish (a row limit may have stopped it early)
            if error.is_none() {
                cx.finish()?;
            }
            (rows.len() as u64, rows)
        };
        drop(nest);
        if let (Some(w), Some(p)) = (watch, &hooked) {
            let stats = cx.instr.take();
            self.ctx_with(&snap, |ctx| {
                crate::modules::executor_end(ctx, p, params, w, stats, processed)
            })?;
        }
        self.session()
            .notices
            .borrow_mut()
            .extend(cx.notices.take());
        let columns = columns.clone().unwrap_or_default();
        // Junk columns (ORDER BY keys) aren't part of the result.
        let rows = rows
            .into_iter()
            .map(|mut r| {
                if !columns.is_empty() {
                    r.truncate(columns.len());
                }
                r
            })
            .collect();
        Ok(SpiResult {
            kind,
            columns,
            rows,
            processed,
            error,
        })
    }

    /// A utility statement (`ProcessUtility` for those the query crate
    /// runs).
    /// Run `f` as a top-level statement of the session (next snapshot).
    fn with_ctx<R>(&self, f: impl FnOnce(&QueryCtx) -> Result<R>) -> Result<R> {
        let snap = self.next_snapshot()?;
        self.ctx_with(&snap, f)
    }

    /// Like [`Self::with_ctx`] for statements that need no snapshot
    /// (SET, SHOW).
    fn with_ctx_nosnap<R>(&self, f: impl FnOnce(&QueryCtx) -> Result<R>) -> Result<R> {
        let snap = self.snapshot.borrow().clone();
        self.ctx_with(&snap, f)
    }

    pub(crate) fn ctx_with<R>(
        &self,
        snap: &Snapshot,
        f: impl FnOnce(&QueryCtx) -> Result<R>,
    ) -> Result<R> {
        let cat = self.catalog()?;
        let ctx = QueryCtx {
            xact: self.xact,
            snapshot: snap,
            xact_snapshot: self.xact_snapshot.get(),
            read_only: self.read_only,
            role: self.env().role,
            superuser: self.env().superuser,
            catalog: &cat,
            search_path: self.sp(),
            output: self.cfg.get(),
            cancel: self.cancel,
            guc: self.env().guc,
            session: self.env().session,
            dt: self.dt(),
        };
        f(&ctx)
    }

    /// `SPI_is_cursor_plan`, with `SPI_cursor_open`'s errors when not.
    pub fn check_cursor_plan(plan: &SpiPlan) -> Result<()> {
        cursor_stmt(plan).map(drop)
    }

    /// `SPI_cursor_open`: open `plan` with `params` as SQL cursor `name`,
    /// which the caller checked is free.
    pub fn cursor_open(
        &self,
        name: &str,
        plan: &SpiPlan,
        params: &[Option<Datum>],
        options: i32,
    ) -> Result<()> {
        let (query, planned, perms) = cursor_stmt(plan)?;
        if self.readonly_func.get()
            && let Some(what) = query.not_read_only()
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "%s is not allowed in a non-volatile function", what
            ));
        }
        // SPI_cursor_open's GetCachedPlan: AcquireExecutorLocks
        self.lock_query(query)?;
        let cat = &plan.catalog;
        let tl = match query.command_type {
            CmdType::Select => &query.target_list,
            _ => &query.returning_list,
        };
        let columns = tl
            .iter()
            .filter(|t| !t.resjunk)
            .map(|t| {
                let (typ, typmod) = cat.base_type_and_typmod(t.expr.typ(), t.expr.typmod());
                crate::Column {
                    name: t.resname.clone().unwrap_or_else(|| "?column?".into()),
                    table_oid: t.resorigtbl,
                    column: t.resorigcol,
                    type_oid: typ,
                    type_size: cat.typ(typ).map_or(-1, |t| t.typlen),
                    type_modifier: typmod,
                }
            })
            .collect();
        let p = crate::Prepared {
            query: Box::new(query.clone()),
            plan: planned.clone(),
            perms: perms.clone(),
            columns: Some(columns),
            notices: RefCell::new(Vec::new()),
            plan_error: None,
            rules: Default::default(),
            rls_env: None,
            planner_state: Default::default(),
            query_id: 0,
            source: "".into(),
            stmt_span: (-1, 0),
            generic: Default::default(),
        };
        self.with_ctx(|ctx| {
            crate::portalcmds::spi_open(ctx, name, p, params.to_vec(), options, &plan.sql)
        })
    }

    /// `SPI_scroll_cursor_fetch` / `SPI_scroll_cursor_move` on cursor
    /// `name`: its columns, the rows (none for MOVE) and how many passed.
    pub fn cursor_fetch(
        &self,
        name: &str,
        dir: parser::ast::FetchDirection,
        count: i64,
        is_move: bool,
    ) -> Result<(Vec<SpiColumn>, Vec<Row>, u64)> {
        self.with_ctx_nosnap(|ctx| crate::portalcmds::spi_fetch(ctx, name, dir, count, is_move))
    }

    /// `SPI_cursor_find`.
    pub fn cursor_exists(&self, name: &str) -> Result<bool> {
        self.with_ctx_nosnap(|ctx| Ok(crate::portalcmds::cursor_exists(ctx, name)))
    }

    /// `SPI_cursor_close` (cursor "does not exist" if it doesn't).
    pub fn cursor_close(&self, name: &str) -> Result<()> {
        let c = parser::ast::ClosePortalStmt {
            portalname: Some(name.into()),
        };
        self.with_ctx_nosnap(|ctx| crate::portalcmds::close(&c, ctx).map(drop))
    }

    /// `PinPortal` / `UnpinPortal` of cursor `name` ([`Spi::end_transaction`]
    /// holds it).
    pub fn cursor_pin(&self, name: &str, pin: bool) -> Result<()> {
        self.with_ctx_nosnap(|ctx| crate::portalcmds::pin(ctx, name, pin))
    }

    /// A statement of the caller's starts: its first query takes a new
    /// snapshot (READ COMMITTED), as a new `Spi` would.
    pub(crate) fn next_statement(&self) {
        self.fresh.set(false);
    }

    /// Go on in a transaction another `Spi` started (a procedure the caller
    /// ran ended the last): its snapshot state `st`.
    pub(crate) fn resume(&self, st: &(Snapshot, bool, bool)) {
        *self.snapshot.borrow_mut() = st.0.clone();
        self.snapshot_set.set(st.1);
        self.xact_snapshot.set(st.2);
        self.fresh.set(false);
    }

    /// `HoldPinnedPortals` for a cursor loop's cursor before COMMIT or
    /// ROLLBACK: it runs to its end and outlives the transaction.
    pub fn cursor_hold(&self, name: &str) -> Result<()> {
        self.with_ctx_nosnap(|ctx| crate::portalcmds::hold(ctx, name))
    }

    /// DECLARE CURSOR in a SQL function: `$n` come from `hooks` and `params`.
    pub(crate) fn declare_cursor(
        &self,
        sql: &str,
        d: &parser::ast::DeclareCursorStmt,
        hooks: &dyn ParamHooks,
        params: &[Option<Datum>],
    ) -> Result<()> {
        let r = self.with_ctx(|ctx| {
            crate::portalcmds::declare_with(sql, d, ctx, Some(hooks), params.to_vec())
        })?;
        self.session().notices.borrow_mut().extend(r.notices);
        Ok(())
    }

    fn utility(&self, cat: &CatalogSnapshot, sql: &str, raw: &RawStmt) -> Result<SpiResult> {
        let io = self.io(cat);
        let hooks = crate::modules::io_statement_hooks(&io);
        let mut tag = String::new();
        if hooks.is_empty() {
            return self.utility_inner(cat, sql, raw, &mut tag);
        }
        // (not in the match: its borrow would last through the arms)
        let enabled = crate::modules::query_id_enabled(&cat.rows.libraries, &self.env().guc.guc());
        let jumble = match enabled {
            true => Some(self.with_ctx_nosnap(|ctx| {
                Ok(crate::modules::utility_jumble(
                    Some(ctx),
                    sql,
                    &raw.stmt,
                    raw.stmt_location,
                ))
            })?),
            false => None,
        };
        let cx = crate::funccmds::ExtCx::new(Some(&io));
        let w = crate::modules::utility_begin(self.session(), hooks, &cx, sql, raw, jumble)?;
        let r = self.utility_inner(cat, sql, raw, &mut tag);
        let done = r.as_ref().ok().map(|_| tag.as_str());
        crate::modules::utility_end(self.session(), w, &cx, sql, done)?;
        r
    }

    fn utility_inner(
        &self,
        cat: &CatalogSnapshot,
        sql: &str,
        raw: &RawStmt,
        tag: &mut String,
    ) -> Result<SpiResult> {
        match &raw.stmt {
            Stmt::VariableSet(v) => {
                self.with_ctx_nosnap(|ctx| crate::varcmds::set(ctx, v, self.snapshot_set.get()))?;
                self.refresh_settings();
                return Ok(SpiResult {
                    kind: SpiKind::Utility,
                    columns: Vec::new(),
                    rows: Vec::new(),
                    processed: 0,
                    error: None,
                });
            }
            Stmt::VariableShow(v) => {
                let (cols, rows) =
                    self.with_ctx_nosnap(|ctx| crate::varcmds::show(ctx, &v.name))?;
                let columns: Vec<SpiColumn> = cols
                    .into_iter()
                    .map(|name| SpiColumn {
                        name,
                        typ: 25,
                        typmod: -1,
                    })
                    .collect();
                let rows = rows
                    .into_iter()
                    .map(|r| {
                        r.into_iter()
                            .map(|t| Some(Datum::from_bytes(types::textin(&t))))
                            .collect()
                    })
                    .collect::<Vec<Row>>();
                return Ok(SpiResult {
                    kind: SpiKind::Utility,
                    processed: rows.len() as u64,
                    columns,
                    rows,
                    error: None,
                });
            }
            _ => {}
        }
        if matches!(raw.stmt, Stmt::Wait(_)) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "%s can only be executed as a top-level statement", "WAIT"
            )
            .detail(
                "WAIT cannot be used within a function, procedure, or DO block.",
                vec![],
            ));
        }
        if !crate::utility::handles_utility(&raw.stmt) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "this statement is not supported in procedural code yet"
            ));
        }
        // PreventInTransactionBlock(isTopLevel = false)
        if let Some(n) = crate::utility::top_level_only(&raw.stmt, cat) {
            return Err(error!(
                sqlstate::ACTIVE_SQL_TRANSACTION,
                "%s cannot be executed from a function or procedure", n
            ));
        }
        if self.readonly_func.get() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "%s is not allowed in a non-volatile function",
                crate::evtrig::create_command_tag(&raw.stmt)
                    .unwrap_or_else(|| crate::funccmds::tag(&raw.stmt).to_string())
            ));
        }
        let nonatomic = self.session().nonatomic.replace(self.nonatomic.get());
        // not top level (IsInTransactionBlock(false))
        let block = self.session().block_state.replace(3);
        let r = self.with_ctx(|ctx| crate::utility::utility(sql, &raw.stmt, ctx));
        self.session().nonatomic.set(nonatomic);
        self.session().block_state.set(block);
        // A transition table named in a persistent object: statements
        // analyzed here can't see it, which stock reports specially.
        // (find_expr_references_walker: only objects that store the query)
        // (stock sees the table in a materialized view's query, then fails
        // recording its dependencies; a view's query doesn't see it at all)
        let persistent = matches!(&raw.stmt,
            Stmt::CreateTableAs(c) if c.objtype == parser::ast::ObjectType::Matview);
        let r = r.map_err(|e| {
            if !persistent {
                return e;
            }
            let name = match &e.message.args[..] {
                [errors::Arg::Str(n)]
                    if e.code == sqlstate::UNDEFINED_TABLE
                        && e.message.id == "relation \"%s\" does not exist"
                        && self.session().enr(n).is_some() =>
                {
                    n.clone()
                }
                _ => return e,
            };
            error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "transition table \"%s\" cannot be referenced in a persistent object", name
            )
        });
        let r = r?;
        *tag = r.tag;
        self.session().notices.borrow_mut().extend(r.notices);
        if let Some(c) = r.catalog {
            self.session().set_catalog(Arc::new(c));
        }
        // EXPLAIN and friends return rows (as text).
        if let Some((cols, rows)) = r.rows {
            let columns: Vec<SpiColumn> = cols
                .iter()
                .map(|c| SpiColumn {
                    name: c.name.clone(),
                    typ: c.type_oid,
                    typmod: -1,
                })
                .collect();
            let rows = rows
                .into_iter()
                .map(|r| {
                    r.into_iter()
                        .zip(&columns)
                        .map(|(v, c)| {
                            v.map(|t| {
                                // EXPLAIN (FORMAT XML): the text is stored as is
                                // (ExplainQuery makes the datum without xml_in).
                                if c.typ == 142 {
                                    Ok(Datum::from_bytes(t.as_bytes()))
                                } else {
                                    self.input(cat, c.typ, &t, -1)
                                }
                            })
                            .transpose()
                        })
                        .collect::<Result<Row>>()
                })
                .collect::<Result<Vec<_>>>()?;
            return Ok(SpiResult {
                kind: SpiKind::Select,
                processed: rows.len() as u64,
                columns,
                rows,
                error: None,
            });
        }
        Ok(SpiResult {
            kind: SpiKind::Utility,
            columns: Vec::new(),
            rows: Vec::new(),
            processed: 0,
            error: None,
        })
    }

    /// `get_cast_hashentry`: an expression casting `$1` of type `from` to
    /// `to(typmod)` (assignment rules plus I/O conversion), `None` if no
    /// work is needed.
    pub fn compile_cast(
        &self,
        cat: &CatalogSnapshot,
        from: Oid,
        to: Oid,
        typmod: i32,
    ) -> Result<Option<ExprState>> {
        let cx = Cx {
            cat,
            sp: self.sp(),
            dt: self.dt(),
            sql: "",
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
        };
        let p = Expr::Param(Param {
            paramkind: ParamKind::Extern,
            paramid: 1,
            paramtype: from,
            paramtypmod: -1,
            paramcollid: 0,
            location: Loc(-1),
        });
        let e = match cx.coerce_to_target_type(
            p.clone(),
            from,
            to,
            typmod,
            CoercionContext::Plpgsql,
            CoercionForm::ImplicitCast,
            -1,
        )? {
            Some(e) => e,
            None => Expr::CoerceViaIO(CoerceViaIO {
                arg: Box::new(p),
                resulttype: to,
                resultcollid: 0,
                coerceformat: CoercionForm::ImplicitCast,
                location: Loc(-1),
            }),
        };
        if matches!(&e, Expr::Param(_)) {
            return Ok(None);
        }
        Ok(Some(compile(cat, &e, &Layout::new())?))
    }

    /// Evaluate a compiled expression with `params` as `$1`, `$2`, ...
    pub fn eval(
        &self,
        cat: &CatalogSnapshot,
        e: &ExprState,
        params: Vec<Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let planned = Planned {
            plan: Plan::Result {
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
        let snap = self.snapshot.borrow().clone();
        let mut cx = ExecCx::new(
            self.xact.cluster(),
            self.xact,
            &snap,
            self.io(cat),
            self.cancel,
            &planned,
        );
        cx.ext_params = params;
        let v = e.eval(&[], &cx, None)?;
        self.session()
            .notices
            .borrow_mut()
            .extend(cx.notices.take());
        Ok(v)
    }

    /// A simple plan's ([`SpiPlan::is_simple`]) expression compiled
    /// (pl_exec.c `exec_prepare_plan`'s `expr_simple_expr`), `None` if
    /// its plan is not a bare Result (under Gather or Material:
    /// debug_parallel_query, a scrollable cursor).
    // matches src/pl/plpgsql/src/pl_exec.c exec_save_simple_expr
    pub fn simple_expr(plan: &SpiPlan) -> Result<Option<ExprState>> {
        let [SpiStmt::Planned { planned, .. }] = &plan.stmts[..] else {
            return Ok(None);
        };
        let mut top = &planned.plan;
        while let Plan::Gather { child, .. } | Plan::Material { child, .. } = top {
            top = child;
        }
        match top {
            Plan::Result {
                tlist,
                qual,
                child: None,
            } if qual.is_empty() && !tlist.is_empty() => {
                compile(&plan.catalog, &tlist[0], &Layout::new()).map(Some)
            }
            _ => Ok(None),
        }
    }

    /// `exec_eval_simple_expr`: `e` (`plan`'s [`Self::simple_expr`]) with
    /// `params`, after the CommandCounterIncrement and new snapshot of a
    /// statement unless the caller is read-only.
    pub fn eval_simple(
        &self,
        plan: &SpiPlan,
        e: &ExprState,
        params: Vec<Option<Datum>>,
    ) -> Result<Option<Datum>> {
        let [SpiStmt::Planned { planned, perms, .. }] = &plan.stmts[..] else {
            return Err(error!(sqlstate::INTERNAL_ERROR, "plan is not simple"));
        };
        // ExecInitExpr's EXECUTE checks, as the current user
        crate::aclchk::check_as(&plan.catalog, self.env().role, self.env().superuser, perms)?;
        let snap = self.next_snapshot()?;
        let mut cx = ExecCx::new(
            self.xact.cluster(),
            self.xact,
            &snap,
            self.io(&plan.catalog),
            self.cancel,
            planned,
        );
        cx.xact_snapshot = self.xact_snapshot.get();
        cx.read_only = self.read_only;
        cx.ext_params = params;
        let v = e.eval(&[], &cx, None);
        self.session()
            .notices
            .borrow_mut()
            .extend(cx.notices.take());
        v
    }

    /// The text form of a value (`OidOutputFunctionCall`).
    pub fn output(&self, cat: &CatalogSnapshot, typ: Oid, d: &Datum) -> Result<String> {
        typeio::output(&self.io(cat), typ, d)
    }

    /// A value from its text form (`OidInputFunctionCall`).
    pub fn input(&self, cat: &CatalogSnapshot, typ: Oid, s: &str, typmod: i32) -> Result<Datum> {
        typeio::input(&self.io(cat), typ, s, typmod)
    }
}
