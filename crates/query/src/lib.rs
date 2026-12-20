//! Queries: parse analysis ([`analyze`]), planning ([`plan`]) and execution
//! ([`exec`]) of SELECT, VALUES and INSERT, over a data folder's catalogs
//! and heap files. Types are named after upstream's `primnodes.h`,
//! `parsenodes.h` and `plannodes.h` ([`nodes`]).
//!
//! # Entry point
//!
//! ```no_run
//! use std::sync::{Arc, atomic::AtomicBool};
//! # fn demo(cluster: &Arc<storage::Cluster>, cat: &catalog::CatalogSnapshot, guc: &guc::Guc) -> errors::Result<()> {
//! let role = cat.authid_by_name("postgres").unwrap().oid;
//! let sp = cat.search_path(guc.str("search_path"), role, None)?;
//! let cancel = AtomicBool::new(false);
//! let output = query::output_config(guc);
//! let mut gucs = guc.clone();
//! let gucs = std::cell::RefCell::new(&mut gucs);
//! let session = query::Session::new(1);
//! let xact = storage::Transaction::start(cluster);
//! let snapshot = xact.snapshot();
//! let ctx = query::QueryCtx {
//!     xact: &xact,
//!     snapshot: &snapshot,
//!     xact_snapshot: false,
//!     read_only: false,
//!     role,
//!     superuser: true,
//!     catalog: cat,
//!     search_path: &sp,
//!     output,
//!     cancel: &cancel,
//!     guc: &gucs,
//!     session: &session,
//!     dt: query::exec::typeio::default_dt(),
//! };
//! let sql = "select relname from pg_class order by 1";
//! let mut notices = Vec::new();
//! for stmt in parser::raw_parser(sql, Default::default(), &mut notices)? {
//!     if !query::handles(&stmt.stmt) {
//!         continue; // BEGIN, SET, SHOW, ...: the session's job
//!     }
//!     let r = query::run(sql, &stmt, &ctx)?;
//!     // RowDescription from r.columns (None: no rows to describe, e.g.
//!     // INSERT), one DataRow per r.rows entry (text format), then
//!     // CommandComplete(r.tag).
//!     xact.command_counter_increment()?;
//! }
//! xact.commit()?;
//! # Ok(()) }
//! ```
//!
//! CREATE TABLE and DROP TABLE go through [`utility::utility`], which
//! returns the changed catalog snapshot (see [`utility`]).
//!
//! For the extended protocol, [`prepare`] analyzes and plans once
//! (Parse; [`Prepared::columns`] answers Describe) and [`execute`] runs it
//! (Execute). An Execute with a row limit runs a
//! [`portalcmds::Portal`], which keeps its executor between calls (SQL
//! cursors are portals too).
//!
//! Errors carry upstream's message, detail, hint and cursor position
//! (1-based characters into `sql`, which must be the whole query string the
//! statement came from). A cancel is the `cancel` flag going true; the
//! query then fails with `canceling statement due to user request`
//! (57014). Resetting the flag is the caller's job.
//!
//! # Not here yet
//!
//! See [`analyze`] for unsupported SQL. Execution: only functions with a
//! Rust implementation (`types::builtin`, or [`exec::funcs`] for the
//! non-strict, variadic `"any"`, set-returning and session ones; see the
//! catalog's `unimplemented_builtins`). Set-returning functions run in
//! FROM (`Plan::FunctionScan`) and in the target list (`Plan::ProjectSet`),
//! not ones returning records in the target list. Aggregates: those whose transition and final
//! functions are built-ins or done natively in [`exec::agg`] (count, sum,
//! avg, min, max, stddev/variance, bool_and/or, string_agg, array_agg); no
//! hashed grouping. Window functions: windowfuncs.c's built-ins and the
//! aggregates above with OVER, any frame ([`exec::window`]). Arrays: `types::array` plus [`exec::arrayfuncs`];
//! element comparisons only for the built-in types `types::array::elem_ops`
//! knows. Writes: see [`exec::modify`] for what is refused.

pub mod aclchk;
mod amvalidate;
pub mod analyze;
mod analyzestats;
mod basetype;
mod castagg;
mod cluster;
mod collationcmds;
mod comment;
mod constraints;
mod conversioncmds;
mod crypt;
mod repack;
pub use crypt::{PasswordType, get_password_type, verifies};
mod extstats_build;
pub mod hba;
mod locmds;
pub mod modules;
mod notify;
pub use notify::{NotifyHub, NotifyState};
mod brinmulti;
mod brinutil;
pub mod copy;
pub mod domaincmds;
mod evtrig;
pub use evtrig::on_login as on_login_event_triggers;
mod evtrig_tags;
pub mod exec;
pub mod explain;
mod extam;
mod extension;
pub mod extlang;
pub(crate) mod fdw;
mod fkeys;
mod foreigncmds;
pub mod funccmds;
mod generated;
mod ginutil;
mod gistutil;
mod grantcmds;
mod hashutil;
mod indexcmds;
mod inherit;
mod inline;
mod jsondeparse;
mod likeclause;
mod lockcmds;
mod matview;
mod misccmds;
pub mod nodes;
mod objaddr;
mod objaddr_sql;
pub mod opcmds;
pub(crate) mod partcmds;
pub(crate) mod partition;
mod partsupport;
pub mod pgstat;
mod pgstat_file;
pub mod plan;
mod policycmds;
pub mod portalcmds;
pub mod preparecmds;
mod publicationcmds;
pub mod queryjumble;
pub(crate) mod rewrite;
mod ri_triggers;
mod rolecmds;
pub mod rowsecurity;
mod rulecmds;
pub mod ruleutils;
mod schemacmds;
mod searchcycle;
mod seqcmds;
mod sessioncmds;
pub mod settingcmds;
pub mod slotsync;
pub mod snapmgr;
mod spgistutil;
pub mod spi;
mod statscmds;
mod statsext;
mod statsext_import;
mod statsimport;
mod subscriptioncmds;
pub use subscriptioncmds::subscription_conninfo;
pub use vacuum::checkpoint_complete;
mod tablecmds;
pub(crate) mod trigger;
pub mod tsearchcmds;
mod typealter;
pub mod typecmds;
pub mod utility;
mod vacuum;
pub mod varcmds;
mod view;
pub mod waitcmd;
pub mod walrcv;

use catalog::{CatalogSnapshot, SearchPath};
use errors::{PgError, Result};
use exec::typeio::{self, Env, IoCx};
use nodes::{CmdType, Query};
use parser::ast::{RawStmt, Stmt};
use std::cell::{Cell, RefCell, RefMut};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use storage::{Oid, Snapshot, Transaction};
use types::OutputConfig;

/// What running a query needs from the session.
#[derive(Clone, Copy)]
pub struct QueryCtx<'a> {
    /// The session's transaction: writes go to it, scans read through it.
    pub xact: &'a Transaction,
    /// The statement's snapshot (`GetTransactionSnapshot`).
    pub snapshot: &'a Snapshot,
    /// REPEATABLE READ or SERIALIZABLE: concurrent updates are
    /// serialization failures.
    pub xact_snapshot: bool,
    /// `transaction_read_only`.
    pub read_only: bool,
    /// The current user (owner of new tables) and whether it's a superuser.
    pub role: Oid,
    pub superuser: bool,
    pub catalog: &'a CatalogSnapshot,
    pub search_path: &'a SearchPath,
    /// Output settings (`extra_float_digits`); see [`output_config`].
    pub output: OutputConfig,
    /// Set by a cancel request; checked between rows.
    pub cancel: &'a AtomicBool,
    /// The session's settings (`current_setting`, `set_config`), e.g. a
    /// `&RefCell<&mut guc::Guc>`.
    pub guc: &'a dyn GucCell,
    pub session: &'a Session,
    /// DateStyle, IntervalStyle, TimeZone and the transaction/statement
    /// start times for this statement.
    pub dt: &'a types::DateTimeConfig,
}

/// Mutable access to the session's settings while a query runs. (A trait
/// object, so a borrowed `RefCell<&mut Guc>` doesn't make [`QueryCtx`]
/// invariant in its lifetime.)
pub trait GucCell {
    fn guc(&self) -> RefMut<'_, guc::Guc>;
    /// The settings, `None` while the caller's caller has them borrowed.
    fn try_guc(&self) -> Option<RefMut<'_, guc::Guc>>;
}

impl GucCell for RefCell<&mut guc::Guc> {
    fn guc(&self) -> RefMut<'_, guc::Guc> {
        RefMut::map(self.borrow_mut(), |g| &mut **g)
    }
    fn try_guc(&self) -> Option<RefMut<'_, guc::Guc>> {
        Some(RefMut::map(self.try_borrow_mut().ok()?, |g| &mut **g))
    }
}

impl Session {
    /// The check long builtins (the regex engine) poll: true once the
    /// statement is canceled (`CHECK_FOR_INTERRUPTS`).
    pub fn set_cancel_check(&self, f: std::sync::Arc<dyn Fn() -> bool + Send + Sync>) {
        self.regex.borrow_mut().cancel = Some(f);
    }

    fn enum_state(&self) -> std::cell::RefMut<'_, (u64, Vec<Oid>, Vec<Oid>)> {
        let mut st = self.enum_new.borrow_mut();
        if st.0 != self.xact_gen.get() {
            *st = (self.xact_gen.get(), Vec::new(), Vec::new());
        }
        st
    }

    /// CREATE TYPE ... AS ENUM: its values are safe to use right away.
    pub(crate) fn enum_type_created(&self, typ: Oid) {
        self.enum_state().1.push(typ);
    }

    /// ALTER TYPE ... ADD VALUE: the new value can't be used until commit,
    /// unless the type is itself new (`EnumValuesCreate`, `AddEnumLabel`).
    pub(crate) fn enum_value_added(&self, typ: Oid, value: Oid) {
        let mut st = self.enum_state();
        if !st.1.contains(&typ) {
            st.2.push(value);
        }
    }

    /// `check_safe_enum_use`.
    pub(crate) fn check_safe_enum_use(
        &self,
        cat: &CatalogSnapshot,
        sp: &catalog::SearchPath,
        value: Oid,
    ) -> errors::Result<()> {
        if !self.enum_state().2.contains(&value) {
            return Ok(());
        }
        let e = cat.enum_by_oid(value);
        Err(errors::error!(
            errors::sqlstate::UNSAFE_NEW_ENUM_VALUE_USAGE,
            "unsafe use of new value \"%s\" of enum type %s",
            e.map_or("", |e| e.enumlabel.as_str()),
            e.map_or(String::new(), |e| analyze::format_type_be(
                cat,
                sp,
                e.enumtypid
            ))
        )
        .hint(
            "New enum values must be committed before they can be used.",
            vec![],
        ))
    }
}

/// Extensions' state shared by all sessions, by key.
pub type ExtShared = std::sync::Arc<
    std::sync::Mutex<
        std::collections::HashMap<String, std::sync::Arc<dyn std::any::Any + Send + Sync>>,
    >,
>;

/// One interned search path in [`Session`]'s append-only list.
struct SpNode {
    sp: SearchPath,
    next: std::cell::OnceCell<Box<SpNode>>,
}

/// What this crate keeps per session between statements; the session
/// owns one and lends it to every [`QueryCtx`].
#[derive(Default)]
pub struct Session {
    /// `pg_backend_pid()`.
    pub backend_pid: i32,
    /// `MyStartTimestamp` (its pg_stat_activity `backend_start`).
    pub start_time: i64,
    /// Nesting of security-restricted operations (`SecurityRestrictionContext`
    /// & SECURITY_RESTRICTED_OPERATION): see [`Session::restricted`].
    pub(crate) sec_restricted: Cell<u32>,
    /// Nesting of SECURITY DEFINER calls (`SECURITY_LOCAL_USERID_CHANGE`).
    pub(crate) local_userid_change: Cell<u32>,
    /// The role the session logged in as (`GetAuthenticatedUserId`).
    pub auth_role: Cell<Oid>,
    /// `random()`'s xoroshiro128** state, seeded on first use or by
    /// `setseed` (pseudorandomfuncs.c).
    pub(crate) prng: Cell<Option<[u64; 2]>>,
    /// `uuidv7()`'s previous timestamp (uuid.c `previous_ns`).
    pub(crate) uuid_clock: RefCell<types::uuid::UuidV7Clock>,
    /// Compiled regular expressions (`RE_compile_and_cache`).
    pub(crate) regex: RefCell<types::regexp::RegexCache>,
    /// `currval`/`lastval` state (sequence.c `seqhashtab`, `last_used_seq`).
    pub(crate) seqs: RefCell<exec::seqfuncs::SeqState>,
    /// The running low-level backup (`pg_backup_start`), if any.
    pub backup: RefCell<exec::backupfuncs::SessionBackup>,
    /// The large-object descriptors of the running transaction (be-fsstubs.c
    /// `cookies`).
    pub(crate) lo: RefCell<exec::lofuncs::LoState>,
    /// The other sessions' listeners; set by the server.
    pub hub: Option<std::sync::Arc<NotifyHub>>,
    /// NOTIFYs, LISTENs and UNLISTENs of the running transaction
    /// (`pendingNotifies`, `pendingActions`); shared with the server's
    /// transaction state for subtransaction ends.
    pub notify: std::rc::Rc<RefCell<notify::NotifyState>>,
    /// How deeply SQL-language function calls are nested right now.
    pub(crate) sql_depth: Cell<u32>,
    /// SQL function bodies and their plans, reused across calls.
    pub(crate) sql_fns: RefCell<exec::sqlfunc::FnCache>,
    /// How many trigger functions are running (`pg_trigger_depth()`).
    pub(crate) trigger_depth: Cell<u32>,
    /// The text of the statement the client sent (`debug_query_string`).
    pub debug_query_string: RefCell<std::rc::Rc<str>>,
    /// Extensions' state shared by all sessions ([`ext::Cx::shared_state`]);
    /// the server hands each session the cluster's.
    pub ext_shared: ExtShared,
    /// Planning a statement for EXPLAIN (the planner hooks' `es`).
    pub(crate) planning_explain: Cell<bool>,
    /// A planner hook of the server's own, after the libraries' (a logical
    /// replication apply worker's choice of index per target table).
    pub server_planning: RefCell<Option<std::rc::Rc<dyn ext::hooks::Planning>>>,
    /// Planning a cursor's query (`CURSOR_OPT_FAST_PLAN`: for
    /// `cursor_tuple_fraction` of its rows).
    pub(crate) planning_cursor: Cell<bool>,
    /// The top-level statement's query identifier (0: none;
    /// `pgstat_report_query_id`, pg_stat_activity.query_id).
    pub query_id: Cell<i64>,
    /// How deep statements run inside utility statements (the statement
    /// hooks' `nesting_level`, pg_stat_statements' `nesting_level`).
    pub nest_level: Cell<u32>,
    /// The running utility statement's `stmt_location` and `stmt_len` in
    /// the query string (PREPARE keeps them for its statement).
    pub stmt_span: Cell<(i32, i32)>,
    /// The rows the running utility statement processed when its command
    /// tag has no count (REFRESH MATERIALIZED VIEW: `qc->nprocessed`).
    pub utility_rows: Cell<Option<u64>>,
    /// The parameter types and values of a CALL run as a protocol portal
    /// (taken by the CALL).
    pub call_params: RefCell<Option<CallParams>>,
    /// Parallel workers planned and launched by this session so far (for
    /// the executor hooks' per-statement counts).
    pub parallel_workers: Cell<(i64, i64)>,
    /// `MyProcNumber`: the session's temp namespace is `pg_temp_N`.
    pub proc_number: u32,
    /// `myTempNamespace`/`myTempToastNamespace`, once made or claimed,
    /// with the transaction that did it (forgotten if that aborts).
    pub(crate) temp: Cell<Option<TempNamespace>>,
    /// vacuum.c `in_vacuum`: inside VACUUM or ANALYZE (no recursive calls).
    pub(crate) in_vacuum: Cell<bool>,
    /// `AmAutoVacuumWorkerProcess()`: VACUUM and ANALYZE count as
    /// autovacuum's in the statistics.
    pub autovacuum: bool,
    /// The autovacuum worker's VACUUM is for wraparound
    /// (`PROC_VACUUM_FOR_WRAPAROUND`): lock waiters don't cancel it.
    pub wraparound: Cell<bool>,
    /// The autovacuum worker's `log_autovacuum_min_duration` and
    /// `log_autoanalyze_min_duration` for the running table (ms; -1: no
    /// report).
    pub autovacuum_log_ms: Cell<(i32, i32)>,
    /// `on_commits`: ON COMMIT DELETE ROWS / DROP tables, each with the
    /// transaction that created it.
    pub(crate) on_commit: RefCell<Vec<OnCommit>>,
    /// Relations whose files this transaction made (`rd_createSubid`,
    /// `rd_newRelfilelocatorSubid`): TRUNCATE empties those in place.
    pub(crate) new_files: RefCell<Vec<(Oid, storage::TransactionId)>>,
    /// Relations held open by running queries, REINDEX CONCURRENTLY and
    /// statistics imports (`rd_refcnt` > 1): DDL on them fails like
    /// stock's `CheckTableNotInUse`. See [`Session::hold_rels`].
    pub(crate) rels_open: RefCell<Vec<Oid>>,
    /// Extensions' per-session state by key (`ext::Cx::session_state`:
    /// procedural languages, wrappers' connections), shared with the
    /// transaction callbacks ([`modules::xact_event`]).
    pub ext_state: modules::ExtState,
    /// `unnamed_portal_count` for cursors opened through the extension API.
    // ponytail: PL/pgSQL counts its own in its state; one counter once it uses this.
    pub(crate) unnamed_portals: Cell<u32>,
    /// Notices raised by procedural code (RAISE), to send to the client
    /// when the statement ends, also if it fails.
    pub notices: std::rc::Rc<RefCell<Vec<PgError>>>,
    /// The session's catalogs: set by the server before each statement;
    /// DDL run by procedural code replaces them (and sets
    /// `catalog_changed`). Shared with the relation lock hook
    /// ([`Session::accept_invalidations`]).
    pub catalog: std::rc::Rc<RefCell<Option<Arc<CatalogSnapshot>>>>,
    pub catalog_changed: std::rc::Rc<Cell<bool>>,
    /// Event trigger states (`currentEventTriggerState`).
    pub(crate) evt: RefCell<evtrig::State>,
    /// Deferred trigger events and SET CONSTRAINTS state.
    pub(crate) deferred: RefCell<trigger::Deferred>,
    /// The transition tables of the trigger calls running (`QueryEnv`),
    /// innermost last.
    pub(crate) enrs: RefCell<Vec<Enr>>,
    /// `CurrentExtensionObject`: the extension whose script is running
    /// (0 if none; `creating_extension`).
    pub(crate) creating_extension: Cell<Oid>,
    /// The named prepared statements (prepare.c `prepared_queries`), those
    /// of SQL PREPARE and of the extended protocol's Parse alike.
    pub prepared: RefCell<std::collections::BTreeMap<String, preparecmds::PreparedStmt>>,
    /// The SQL cursors (portalmem.c `PortalHashTable`'s visible ones).
    pub(crate) cursors: RefCell<std::collections::BTreeMap<String, portalcmds::Cursor>>,
    /// Names of PL/pgSQL cursors being opened (portals in `PORTAL_NEW` /
    /// `PORTAL_DEFINED`): visible in pg_cursors, not droppable.
    pub setting_up: RefCell<Vec<String>>,
    /// The running transaction's exported snapshot files
    /// (`exportedSnapshots`); shared with the server's transaction state,
    /// which removes them when the transaction ends.
    pub exported_snapshots: std::rc::Rc<RefCell<Vec<String>>>,
    /// Which top-level transaction this is (the server bumps it at each
    /// transaction end): cursors from an ended one are gone.
    pub xact_gen: Cell<u64>,
    /// The session's advisory locks (`pg_advisory_lock`), made on first use.
    pub(crate) advisory: std::cell::OnceCell<storage::lmgr::SessionLocks>,
    /// Enum types created, and enum values added to older types, in the
    /// current transaction (`xact_gen` of the transaction they belong to;
    /// pg_enum.c `uncommitted_enum_types` / `uncommitted_enum_values`).
    pub(crate) enum_new: RefCell<(u64, Vec<Oid>, Vec<Oid>)>,
    /// The running CALL/DO may end transactions (`!atomic`): set by the
    /// server for a top-level CALL or DO outside a transaction block, and
    /// by procedural code for the CALL/DO it runs when it is not atomic.
    pub nonatomic: Cell<bool>,
    /// The top-level utility statement's transaction block state, for
    /// checks that come late (`PreventInTransactionBlock` in
    /// ReindexPartitions): 0 none, 1 in a block, 2 in a subtransaction, 3
    /// in procedural code.
    pub block_state: Cell<u8>,
    /// How many times procedural code ended and restarted the transaction
    /// during the running statement (the server catches up afterwards).
    pub xact_restarts: Cell<u32>,
    /// The committed catalogs the current transaction's started from:
    /// what its catalog changes are made on (no newer, or committing them
    /// loses others' commits, `Catalogs::commit_with`).
    pub catalog_base: std::rc::Rc<RefCell<Option<Arc<CatalogSnapshot>>>>,
    /// Newer committed catalogs the relation lock hook made `catalog`
    /// ([`Session::accept_invalidations`]); `catalog_base` stays.
    accepted: std::rc::Rc<RefCell<Option<Arc<CatalogSnapshot>>>>,
    /// Ends the transaction on behalf of procedural COMMIT/ROLLBACK.
    pub xact_end: Option<std::rc::Rc<dyn XactEnd>>,
    /// Search paths procedural code switched to (`SET search_path`),
    /// kept for the session's life so statements can borrow them (freed
    /// with the session). An append-only list, so `&self` can hand out
    /// references.
    sp_intern: std::cell::OnceCell<Box<SpNode>>,
    /// Pending statistics and the stats snapshot; shared with the
    /// server's transaction state, which reports (sub)transaction ends.
    pub stats: std::rc::Rc<RefCell<pgstat::Local>>,
    /// The shared statistics; set by the server.
    pub stats_hub: Option<Arc<pgstat::StatsHub>>,
    /// Signals another session (`kill`): set by the server.
    pub signal: Option<SignalHook>,
    /// `pg_stat_get_autovacuum_scores`'s rows for a database's catalogs: set by the server.
    pub av_scores: Option<AvScoresHook>,
    /// `GetSystemUser`: `method:identity` the client authenticated as (None: trust).
    pub system_user: Option<String>,
    /// The temporary files sorts and hash joins spill to, made on first
    /// use ([`exec::spill`]).
    pub(crate) temp_files: RefCell<Option<std::rc::Rc<storage::buffile::TempFiles>>>,
    /// A parallel worker's session (`IsParallelWorker`): it starts no
    /// workers of its own.
    pub(crate) parallel_worker: bool,
    /// Environment variables the session set (`ext::Cx::set_env_var`):
    /// what its libpq connections see.
    pub(crate) env_vars: RefCell<std::collections::HashMap<String, String>>,
    /// Foreign INSERT batches holding rows (`es_insert_pending_result_relations`).
    pub(crate) fdw_pending: RefCell<Vec<std::rc::Weak<RefCell<fdw::api::Batch>>>>,
}

/// What `pg_signal_backend` sends.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sig {
    /// `kill(pid, 0)`: does the backend exist?
    Exists,
    /// SIGINT.
    Cancel,
    /// SIGTERM.
    Terminate,
    /// SIGHUP to the postmaster (`pg_reload_conf`; the pid is ignored).
    Reload,
    /// `PMSIGNAL_ROTATE_LOGFILE` (`pg_rotate_logfile`; the pid is ignored).
    RotateLog,
    /// Tests: the backend dies of this signal (SIGQUIT/SIGKILL), so the
    /// server restarts into crash recovery ([`ext::Cx::kill_backend`]).
    Kill(i32),
}

/// One row of `pg_stat_get_autovacuum_scores` (`AutoVacuumScores` + the decisions).
pub struct AvScores {
    pub relid: Oid,
    pub score: f64,
    pub xid: f64,
    pub mxid: f64,
    pub vac: f64,
    pub vac_ins: f64,
    pub anl: f64,
    pub do_vacuum: bool,
    pub do_analyze: bool,
    pub wraparound: bool,
}

/// The scores of every table in the database (its oid) with these catalogs.
pub type AvScoresHook = Arc<dyn Fn(Oid, &CatalogSnapshot) -> Vec<AvScores> + Send + Sync>;

/// `kill(pid, sig)` on a client backend: false if there is none.
pub type SignalHook = Arc<dyn Fn(i32, Sig) -> bool + Send + Sync>;

/// Relations [`Session::hold_rels`] holds open (`relation_close` on drop).
pub(crate) struct RelsHeld<'a>(&'a Session, Vec<Oid>);

impl Drop for RelsHeld<'_> {
    fn drop(&mut self) {
        let mut v = self.0.rels_open.borrow_mut();
        for r in &self.1 {
            if let Some(i) = v.iter().rposition(|x| x == r) {
                v.remove(i);
            }
        }
    }
}

/// What the server does to end a transaction from inside a statement
/// (`CommitTransaction`/`AbortTransaction` and publishing catalog changes).
pub trait XactEnd {
    /// End `x` (commit or abort) and start the next transaction in it at
    /// `start_time`. `ddl`: the catalogs changed from the first to the
    /// second; the committed catalogs are what the session sees after.
    fn end(
        &self,
        x: &Transaction,
        commit: bool,
        ddl: Option<(Arc<CatalogSnapshot>, Arc<CatalogSnapshot>)>,
        start_time: i64,
    ) -> Result<Arc<CatalogSnapshot>>;

    /// The latest committed catalogs.
    fn committed(&self) -> Result<Arc<CatalogSnapshot>>;

    /// A language caught a query cancel in an exception block: consume it
    /// (the cancel flag) so the handler can run; true if it was the
    /// statement timeout. Not for what ends the session.
    fn cancel_caught(&self) -> bool {
        false
    }

    /// A wait calls this before `CHECK_FOR_INTERRUPTS`: if the statement
    /// timeout is due but its timer thread hasn't run yet, fire it now.
    fn poll_timeout(&self) {}

    /// A new transaction started inside the statement with this
    /// `transaction_timeout` (ms): restart its timer.
    fn started(&self, _timeout_ms: i32) {}
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TempNamespace {
    pub nsp: Oid,
    pub toast: Oid,
    pub xid: storage::TransactionId,
    pub committed: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct OnCommit {
    pub relid: Oid,
    pub drop: bool,
    pub xid: storage::TransactionId,
}

/// Whether work of transaction `xid` stands: ours, or committed.
pub(crate) fn xid_stands(x: &Transaction, xid: storage::TransactionId) -> bool {
    x.is_current(xid) || x.cluster().xid_did_commit(xid).unwrap_or(false)
}

/// A registered transition table (`EphemeralNamedRelation`): its name,
/// rows, and columns.
pub(crate) type Enr = (
    String,
    std::rc::Rc<Vec<exec::expr::Row>>,
    Vec<(String, Oid, i32)>,
);

/// Name resolution that knows only the session's transition tables, for
/// statements analyzed without a function's own hooks (EXPLAIN in
/// procedural code).
pub(crate) struct EnrHooks<'a>(pub &'a Session);

impl analyze::ParamHooks for EnrHooks<'_> {
    fn post_column_ref(
        &self,
        _cx: &analyze::Cx,
        _cref: &parser::ast::ColumnRef,
        _found: Option<&nodes::Expr>,
    ) -> Result<Option<nodes::Expr>> {
        Ok(None)
    }
    fn param_ref(&self, _cx: &analyze::Cx, _n: i32, _loc: i32) -> Result<Option<nodes::Expr>> {
        Ok(None)
    }
    fn enr(&self, name: &str) -> Option<Vec<(String, Oid, i32)>> {
        self.0.enr_cols(name)
    }
}

/// Guard of [`Session::restricted`] and [`QueryCtx::restricted_as`].
pub struct SecRestricted<'a> {
    session: &'a Session,
    /// The GUC nest level `RestrictSearchPath` opened.
    guc: Option<(&'a dyn GucCell, u32)>,
}

impl Drop for SecRestricted<'_> {
    fn drop(&mut self) {
        self.session
            .sec_restricted
            .set(self.session.sec_restricted.get() - 1);
        if let Some((g, level)) = self.guc {
            g.guc().end_nest_level(false, level);
        }
    }
}

impl<'a> QueryCtx<'a> {
    /// `SetUserIdAndSecContext(owner, SECURITY_RESTRICTED_OPERATION)` and
    /// `RestrictSearchPath()`: a context running as `owner`; hold the guard
    /// while it is in use.
    // matches src/backend/utils/init/usercontext.c, namespace.c RestrictSearchPath
    pub(crate) fn restricted_as(&self, owner: Oid) -> (QueryCtx<'a>, SecRestricted<'a>) {
        let mut guard = self.session.restricted();
        let mut ctx = QueryCtx {
            role: owner,
            superuser: self.catalog.is_superuser(owner),
            ..*self
        };
        let level = {
            let mut g = self.guc.guc();
            let level = g.new_nest_level();
            let set = g.set(
                "search_path",
                Some("pg_catalog, pg_temp"),
                guc::Context::Userset,
                guc::Source::Session,
                guc::Action::Save,
            );
            set.ok().map(|_| level).ok_or(level)
        };
        match level {
            Ok(level) => {
                guard.guc = Some((self.guc, level));
                let temp = self.session.temp_namespace(self.xact);
                if let Ok(sp) = self.catalog.search_path("pg_catalog, pg_temp", owner, temp) {
                    ctx.search_path = self.session.intern_search_path(sp);
                }
            }
            Err(level) => self.guc.guc().end_nest_level(false, level),
        }
        (ctx, guard)
    }
}

impl<'a> QueryCtx<'a> {
    /// `SwitchToUntrustedUser`: a context running as `userid`, which the
    /// current user must be able to SET ROLE to; when `userid` can't SET
    /// ROLE back, it is a security-restricted operation with a GUC nest
    /// level of its own until the guard drops.
    // matches src/backend/utils/init/usercontext.c SwitchToUntrustedUser
    pub fn switch_to_untrusted_user(
        &self,
        userid: Oid,
    ) -> Result<(QueryCtx<'a>, Option<SecRestricted<'a>>)> {
        let cat = self.catalog;
        if !cat.member_can_set_role(self.role, userid) {
            let name = |r| cat.authid(r).map_or(String::new(), |a| a.rolname.clone());
            return Err(errors::error!(
                errors::sqlstate::INSUFFICIENT_PRIVILEGE,
                "role \"%s\" cannot SET ROLE to \"%s\"",
                name(self.role),
                name(userid)
            ));
        }
        let ctx = QueryCtx {
            role: userid,
            superuser: cat.is_superuser(userid),
            ..*self
        };
        if cat.member_can_set_role(userid, self.role) {
            return Ok((ctx, None));
        }
        let mut guard = self.session.restricted();
        guard.guc = Some((self.guc, self.guc.guc().new_nest_level()));
        Ok((ctx, Some(guard)))
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("backend_pid", &self.backend_pid)
            .finish_non_exhaustive()
    }
}

/// A protocol CALL's parameter types and values.
pub type CallParams = (Vec<Oid>, Vec<Option<types::Datum>>);

/// Restores the nesting level [`Session::nest`] raised.
pub struct NestGuard<'a>(&'a Session, u32);

impl Drop for NestGuard<'_> {
    fn drop(&mut self) {
        self.0.nest_level.set(self.1);
    }
}

impl Session {
    pub fn new(backend_pid: i32) -> Session {
        Session {
            backend_pid,
            ..Default::default()
        }
    }

    /// Statements run until the guard drops nest one level deeper
    /// (pg_stat_statements' `nesting_level++` around the planner, the
    /// executor and utility statements).
    pub fn nest(&self) -> NestGuard<'_> {
        let level = self.nest_level.get();
        self.nest_level.set(level + 1);
        NestGuard(self, level)
    }

    /// `InSecurityRestrictedOperation`.
    pub(crate) fn in_security_restricted(&self) -> bool {
        self.sec_restricted.get() > 0
    }

    /// guc.c `set_config_option`'s check of the GUC_NOT_WHILE_SEC_REST
    /// parameters (`role`, `session_authorization`).
    pub(crate) fn check_sec_rest(&self, name: &str) -> Result<()> {
        let Some(d) =
            guc::Guc::definition(name).filter(|d| d.flags & guc::GUC_NOT_WHILE_SEC_REST != 0)
        else {
            return Ok(());
        };
        if self.local_userid_change.get() > 0 {
            return Err(errors::error!(
                errors::sqlstate::INSUFFICIENT_PRIVILEGE,
                "cannot set parameter \"%s\" within security-definer function",
                d.name
            ));
        }
        if self.in_security_restricted() {
            return Err(errors::error!(
                errors::sqlstate::INSUFFICIENT_PRIVILEGE,
                "cannot set parameter \"%s\" within security-restricted operation",
                d.name
            ));
        }
        Ok(())
    }

    /// Enter a security-restricted operation until the guard drops.
    pub(crate) fn restricted(&self) -> SecRestricted<'_> {
        self.sec_restricted.set(self.sec_restricted.get() + 1);
        SecRestricted {
            session: self,
            guc: None,
        }
    }

    /// A search path kept for the life of the session (equal ones shared).
    // ponytail: linear scan; sessions see a handful of distinct paths.
    pub(crate) fn intern_search_path(&self, mut sp: SearchPath) -> &SearchPath {
        sp.backend = Some(self.proc_number);
        let mut slot = &self.sp_intern;
        loop {
            match slot.get() {
                Some(n) if n.sp == sp => return &n.sp,
                Some(n) => slot = &n.next,
                None => {
                    let next = std::cell::OnceCell::new();
                    return &slot.get_or_init(|| Box::new(SpNode { sp, next })).sp;
                }
            }
        }
    }

    /// The columns (name, type, typmod) of the registered transition table
    /// `name` (`get_visible_ENR`).
    pub(crate) fn enr_cols(&self, name: &str) -> Option<Vec<(String, Oid, i32)>> {
        let e = self.enrs.borrow();
        e.iter().rev().find(|e| e.0 == name).map(|e| e.2.clone())
    }

    /// The registered transition table `name` (the innermost call's).
    pub(crate) fn enr(&self, name: &str) -> Option<std::rc::Rc<Vec<exec::expr::Row>>> {
        let e = self.enrs.borrow();
        e.iter().rev().find(|e| e.0 == name).map(|e| e.1.clone())
    }

    /// The session's temp namespace, if it has one that stands (the
    /// transaction that made it is `x` or committed).
    pub fn temp_namespace(&self, x: &Transaction) -> Option<Oid> {
        let mut t = self.temp.get()?;
        if !t.committed {
            if x.is_current(t.xid) {
                return Some(t.nsp);
            }
            if !xid_stands(x, t.xid) {
                self.temp.set(None);
                return None;
            }
            t.committed = true;
            self.temp.set(Some(t));
        }
        Some(t.nsp)
    }

    /// Whether the session may own temp tables to drop at its end.
    pub fn may_have_temp(&self) -> bool {
        self.temp.get().is_some()
    }

    /// Whether COMMIT has ON COMMIT work to do ([`utility::pre_commit`]).
    pub fn has_on_commit(&self) -> bool {
        !self.on_commit.borrow().is_empty()
            || trigger::has_deferred(self)
            || portalcmds::has_unheld(self)
    }

    /// Hold `rels` open (`relation_open`) until the guard drops.
    pub(crate) fn hold_rels(&self, rels: Vec<Oid>) -> RelsHeld<'_> {
        self.rels_open.borrow_mut().extend(&rels);
        RelsHeld(self, rels)
    }

    /// Procedural code changed the catalogs to `c`.
    pub fn set_catalog(&self, c: Arc<CatalogSnapshot>) {
        *self.catalog.borrow_mut() = Some(c);
        self.catalog_changed.set(true);
    }

    /// The relation lock hook ([`storage::lmgr::LockWait`]) of a statement
    /// that read catalogs `stmt`: `AcceptInvalidationMessages` after a
    /// lock is granted. Unless the transaction changed the catalogs
    /// itself, the session takes up the ones committed meanwhile
    /// (typcache lookups, procedural code's next statements); it tells
    /// whether the locked relation changed since `stmt`, so that a
    /// statement that wrote nothing yet starts over (stock rebuilds the
    /// relcache entry in place; our running plan keeps `stmt`).
    // matches src/backend/storage/lmgr/lmgr.c LockRelationOid,
    // src/backend/utils/cache/inval.c AcceptInvalidationMessages
    // ponytail: a shared-catalog mutex per new relation lock; a catalog
    // version counter if that ever shows up in profiles.
    pub fn accept_invalidations(
        &self,
        stmt: Arc<CatalogSnapshot>,
    ) -> Option<storage::lmgr::AcceptInvalidations> {
        let end = self.xact_end.clone()?;
        let (cat, base) = (self.catalog.clone(), self.catalog_base.clone());
        let (changed, accepted) = (self.catalog_changed.clone(), self.accepted.clone());
        *accepted.borrow_mut() = None;
        Some(std::rc::Rc::new(move |relid, _waited| {
            if !committed(&cat, &base, &accepted, &changed) {
                return Ok(false);
            }
            let latest = end.committed()?;
            if !cat
                .borrow()
                .as_ref()
                .is_some_and(|c| Arc::ptr_eq(c, &latest))
            {
                // (not catalog_base: the statement's own catalog changes
                // build on what it read, which may be older)
                *cat.borrow_mut() = Some(latest.clone());
                *accepted.borrow_mut() = Some(latest.clone());
            }
            Ok(!Arc::ptr_eq(&stmt, &latest) && rel_changed(&stmt, &latest, relid))
        }))
    }

    /// The committed catalogs the session took up during the statement
    /// that runs on `cat` ([`Session::accept_invalidations`]), if newer.
    pub(crate) fn accepted_catalog(&self, cat: &CatalogSnapshot) -> Option<Arc<CatalogSnapshot>> {
        let c = self.catalog.borrow().clone()?;
        (self.catalog_committed() && !std::ptr::eq(&*c, cat)).then_some(c)
    }

    /// Whether the session's catalogs have no changes of its transaction.
    pub(crate) fn catalog_committed(&self) -> bool {
        committed(
            &self.catalog,
            &self.catalog_base,
            &self.accepted,
            &self.catalog_changed,
        )
    }

    /// The catalogs procedural code changed to during the last statement.
    pub fn take_changed_catalog(&self) -> Option<Arc<CatalogSnapshot>> {
        if !self.catalog_changed.replace(false) {
            return None;
        }
        self.catalog.borrow().clone()
    }
}

/// Whether the session's catalogs `cat` are committed ones, without
/// changes of its transaction: its base or ones the lock hook took up.
fn committed(
    cat: &RefCell<Option<Arc<CatalogSnapshot>>>,
    base: &RefCell<Option<Arc<CatalogSnapshot>>>,
    accepted: &RefCell<Option<Arc<CatalogSnapshot>>>,
    changed: &Cell<bool>,
) -> bool {
    let Some(c) = &*cat.borrow() else {
        return false;
    };
    let is = |o: &RefCell<Option<Arc<CatalogSnapshot>>>| {
        o.borrow().as_ref().is_some_and(|o| Arc::ptr_eq(o, c))
    };
    !changed.get() && (is(base) || is(accepted))
}

/// Whether what a statement writing relation `relid` uses of it (its
/// file, columns, indexes, constraints, triggers) differs between `a`
/// and `b` (the relcache entry `RelationClearRelation` would rebuild).
pub(crate) fn rel_changed(a: &CatalogSnapshot, b: &CatalogSnapshot, relid: Oid) -> bool {
    a.rel(relid) != b.rel(relid)
        || a.columns(relid) != b.columns(relid)
        || a.indexes_of(relid).ne(b.indexes_of(relid))
        || a.constraints_of(relid).ne(b.constraints_of(relid))
        || a.triggers(relid) != b.triggers(relid)
}

/// `base` with the DateStyle, IntervalStyle and TimeZone set in `guc`
/// (their assign hooks; what is not valid keeps `base`'s).
pub(crate) fn datetime_config(
    base: &types::DateTimeConfig,
    guc: &guc::Guc,
) -> types::DateTimeConfig {
    let mut dt = base.clone();
    let (style, order) = (dt.date_style, dt.date_order);
    if let Ok((s, o, _)) =
        types::datetime::check_datestyle(guc.str("DateStyle"), (style, order), "ISO, MDY")
    {
        (dt.date_style, dt.date_order) = (s, o);
    }
    if let Some(i) = types::datetime::interval_style(guc.enum_str("IntervalStyle")) {
        dt.interval_style = i;
    }
    if let Ok(tz) = types::datetime::check_timezone(guc.str("TimeZone"), &dt.tzdb) {
        dt.timezone = tz;
    }
    dt
}

/// The output settings from a session's GUCs.
pub fn output_config(guc: &guc::Guc) -> OutputConfig {
    guc.memo(read_output_config)
}

fn read_output_config(guc: &guc::Guc) -> OutputConfig {
    OutputConfig {
        extra_float_digits: guc.int("extra_float_digits"),
        bytea_output: match guc.get("bytea_output").as_deref() {
            Some("escape") => types::ByteaOutput::Escape,
            _ => types::ByteaOutput::Hex,
        },
    }
}

/// One RowDescription field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// The table and column a plain column reference comes from, else 0.
    pub table_oid: Oid,
    pub column: i16,
    pub type_oid: Oid,
    /// `pg_type.typlen`.
    pub type_size: i16,
    pub type_modifier: i32,
}

/// A finished statement.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryResult {
    /// `None` when the statement returns no rows (send NoData on Describe).
    pub columns: Option<Vec<Column>>,
    /// Text-format values, `None` = NULL.
    pub rows: Vec<Vec<Option<String>>>,
    /// The CommandComplete tag, e.g. `SELECT 2`.
    pub tag: String,
    /// WARNINGs raised along the way, to send before the result.
    pub notices: Vec<PgError>,
}

/// An analyzed and planned statement.
#[derive(Clone, Debug)]
pub struct Prepared {
    /// (boxed: analysis and rewrite pass it on in its box; without its
    /// target list and WHERE for a plain statement from [`prepare`]: the
    /// planner took them)
    pub query: Box<Query>,
    pub plan: plan::Planned,
    /// What the statement needs permission for (checked at execution).
    perms: aclchk::Perms,
    columns: Option<Vec<Column>>,
    /// WARNINGs from analysis, reported by the first execution.
    notices: RefCell<Vec<PgError>>,
    /// The error constant folding raised, for [`prepare_for_bind`]'s
    /// caller to report at Bind (`plan` is then of the unfolded query).
    plan_error: Option<PgError>,
    /// The other statements rules made of this one.
    rules: RuleStmts,
    /// Row-level security was considered for this user and setting: the
    /// plan is only good for them (`hasRowSecurity`, `planUserId`).
    rls_env: Option<rowsecurity::RlsEnv>,
    /// The planner hooks' states (`pstmt->extension_state`).
    pub(crate) planner_state: modules::PlannerState,
    /// `queryId` (0: not computed), the source text and the statement's
    /// place in it (`stmt_location`, `stmt_len`).
    pub query_id: i64,
    pub(crate) source: std::rc::Rc<str>,
    pub(crate) stmt_span: (i32, i32),
    /// A prepared statement's plan: generic (true) or custom (false)
    /// (`queryDesc->cplan->is_generic`).
    pub(crate) generic: std::cell::Cell<Option<bool>>,
}

/// What rules made of a statement besides `query` (`QueryRewrite`'s
/// list): the statements to run before and after it, and whether it runs
/// at all (no: no statement sets the tag, which is then the original
/// command's with no rows).
#[derive(Clone, Debug, Default)]
pub(crate) struct RuleStmts {
    before: Vec<(Query, plan::Planned)>,
    after: Vec<(Query, plan::Planned)>,
    skip_main: Option<CmdType>,
}

impl Prepared {
    /// Query `query` planned as `plan` outside [`prepare`] (procedural
    /// code, utility statements), its statement at `span` in `source`.
    pub(crate) fn bare(
        query: Query,
        plan: plan::Planned,
        source: std::rc::Rc<str>,
        span: (i32, i32),
        query_id: i64,
    ) -> Prepared {
        Prepared {
            perms: aclchk::perms_of(&query),
            query: Box::new(query),
            plan,
            columns: None,
            notices: Default::default(),
            plan_error: None,
            rules: Default::default(),
            rls_env: None,
            planner_state: Default::default(),
            query_id,
            source,
            stmt_span: span,
            generic: Default::default(),
        }
    }

    /// Still good with catalogs `now`, planned with `then`: unchanged, or
    /// only changed for relations it doesn't use (`PlanCacheRelCallback`).
    pub fn catalog_valid(&self, then: &Arc<CatalogSnapshot>, now: &Arc<CatalogSnapshot>) -> bool {
        Arc::ptr_eq(then, now) || then.plan_still_valid(now, &self.perms.relids())
    }

    /// `AcquireExecutorLocks`: lock the relations it uses (a lock wait
    /// that took up committed DDL restarts the statement, P2-42).
    pub(crate) fn lock(&self, ctx: &QueryCtx) -> Result<()> {
        let rules = self.rules.before.iter().chain(&self.rules.after);
        for q in std::iter::once(&*self.query).chain(rules.map(|r| &r.0)) {
            lockcmds::lock_query(ctx, q, None)?;
        }
        Ok(())
    }

    /// Still good for the current user and `row_security` setting.
    pub(crate) fn rls_valid(&self, ctx: &QueryCtx) -> bool {
        self.rls_env
            .is_none_or(|e| e == rowsecurity::RlsEnv::of(ctx.guc, ctx.role))
    }

    /// The analysis WARNINGs not yet reported (stock raises them in Parse).
    pub fn take_notices(&self) -> Vec<PgError> {
        self.notices.take()
    }

    /// Planning's error, which stock raises at Bind (planning happens
    /// there in the extended protocol).
    pub fn check_planned(&self) -> Result<()> {
        self.plan_error.clone().map_or(Ok(()), Err)
    }

    /// A lone SELECT (`PORTAL_ONE_SELECT`), whose executor PortalStart
    /// starts at Bind; other statements start at Execute.
    pub fn starts_at_bind(&self) -> bool {
        self.query.command_type == CmdType::Select
            && !self.modifies()
            && self.rules.skip_main.is_none()
            && self.rules.before.is_empty()
            && self.rules.after.is_empty()
    }

    /// The RowDescription fields, `None` if it returns no rows.
    pub fn columns(&self) -> Option<&[Column]> {
        self.columns.as_deref()
    }

    /// No statement of the rules sets the tag, but one has RETURNING rows:
    /// stock sends them (with a row description) only to a simple Query;
    /// Describe says NoData and Execute sends no rows (PORTAL_MULTI_QUERY).
    pub fn rows_simple_only(&self) -> bool {
        self.rules.skip_main.is_some() && self.columns.is_some()
    }

    /// INSERT, UPDATE or DELETE: stock runs these to completion before
    /// sending any RETURNING rows (`PORTAL_ONE_RETURNING`), so a failure
    /// comes before the row description.
    pub fn modifies(&self) -> bool {
        matches!(self.plan.plan, nodes::Plan::ModifyTable { .. })
            // (PORTAL_ONE_MOD_WITH: a SELECT with data-modifying WITH items)
            || (self.plan.ctes.iter()).any(|p| matches!(p, nodes::Plan::ModifyTable { .. }))
    }
}

/// Whether this crate runs `stmt` through [`prepare`]/[`execute`] (SELECT,
/// VALUES, INSERT, UPDATE, DELETE).
pub fn handles(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Select(_) | Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) | Stmt::Merge(_)
    ) && tablecmds::select_into(stmt).is_none()
}

/// Analyze and plan `stmt`, which came from the query string `sql`, to
/// run it once (not kept: [`Prepared::query`] of a plain statement then
/// lacks its target list and WHERE).
pub fn prepare(sql: &str, stmt: &RawStmt, ctx: &QueryCtx) -> Result<Prepared> {
    prepare_once(sql, stmt, ctx, false, None, None, None, true)
}

/// [`prepare_for_bind`] for a statement with `$n` parameters: `given` are
/// the types the client declared (0 = unspecified); the types they ended
/// up with come back (`exec_parse_message`, `parse_analyze_varparams`).
pub fn prepare_for_bind_params(
    sql: &str,
    stmt: &RawStmt,
    ctx: &QueryCtx,
    given: &[Oid],
) -> Result<(Prepared, Vec<Oid>)> {
    let unknown = exec::typeio::oid::UNKNOWN;
    let pp = analyze::ParseParams {
        types: RefCell::new(
            given
                .iter()
                .map(|&t| if t == 0 { unknown } else { t })
                .collect(),
        ),
        variable: true,
    };
    let p = prepare_full(sql, stmt, ctx, true, Some(&pp), None, None)?;
    let types = pp.types.into_inner();
    // matches src/backend/tcop/postgres.c exec_parse_message
    if let Some(i) = types.iter().position(|&t| t == 0 || t == unknown) {
        return Err(errors::error!(
            errors::sqlstate::INDETERMINATE_DATATYPE,
            "could not determine data type of parameter $%d",
            i + 1
        ));
    }
    Ok((p, types))
}

/// A row version [`recently_deleted`] found: its deleter, the deleter's
/// commit time (as text) and origin, and its column values as text
/// (dropped columns left out).
pub struct DeletedRow {
    pub xmax: u32,
    pub ts: String,
    pub origin: u16,
    pub row: Vec<Option<String>>,
}

/// The tuples of `relid` a scan with `SnapshotAny` finds `RECENTLY_DEAD`
/// to `oldest_xmin` and whose deleter has a commit timestamp, the most
/// recent deletion first: the candidates of execReplication.c
/// RelationFindDeletedTupleInfoSeq (the caller compares them).
// matches src/backend/executor/execReplication.c update_most_recent_deletion_info
pub fn recently_deleted(ctx: &QueryCtx, relid: Oid, oldest_xmin: u32) -> Result<Vec<DeletedRow>> {
    use storage::heap::{self, VacStatus};
    let (x, cat) = (ctx.xact, ctx.catalog);
    let c = x.cluster();
    let cx = copy::bare_cx(ctx);
    let desc = cat.tuple_desc(relid);
    let cols = cat.columns(relid);
    let mut out = Vec::new();
    for t in storage::HeapScan::shared(c.clone(), cat.locator(c, relid)?)? {
        let t = t?;
        if heap::satisfies_vacuum(&t, c, oldest_xmin)? != VacStatus::RecentlyDead {
            continue;
        }
        let xmax = heap::update_xid(&t, c)?;
        if xmax == 0 {
            continue;
        }
        let Some((ts, origin)) = c.commit_ts.get(&c.smgr, xmax)? else {
            continue;
        };
        let vals = t.deform(c, cat, &desc)?;
        let mut row = Vec::new();
        for (i, v) in vals.into_iter().enumerate() {
            let a = &cols[i];
            if a.attisdropped {
                continue;
            }
            let v = match v {
                None if i >= t.natts() => a.missing_value(),
                v => v,
            };
            row.push(match v {
                Some(d) => Some(typeio::output(&cx.io, a.atttypid, &d)?),
                None => None,
            });
        }
        out.push((ts, xmax, origin, row));
    }
    out.sort_by_key(|d| std::cmp::Reverse(d.0));
    out.into_iter()
        .map(|(ts, xmax, origin, row)| {
            let ts = typeio::output(
                &cx.io,
                types::typoid::TIMESTAMPTZ,
                &types::Datum::from_i64(ts),
            )?;
            Ok(DeletedRow {
                xmax,
                ts,
                origin,
                row,
            })
        })
        .collect()
}

/// `ExecFindPartition` from the partitioned table `root`: the leaf a row
/// routes to, given as text values by column name (missing ones NULL).
pub fn find_partition(ctx: &QueryCtx, root: Oid, row: &[(&str, &str)]) -> Result<Oid> {
    let cx = copy::bare_cx(ctx);
    let row = (ctx.catalog.columns(root).iter())
        .map(
            |a| match row.iter().find(|c| !a.attisdropped && c.0 == a.attname) {
                Some(c) => typeio::input(&cx.io, a.atttypid, c.1, a.atttypmod).map(Some),
                None => Ok(None),
            },
        )
        .collect::<Result<Vec<_>>>()?;
    let r = partition::Router::new(ctx.catalog, root)?;
    Ok(r.route(&cx, &row)?.0)
}

/// The input of a Bind parameter in text format.
pub fn bind_param(ctx: &QueryCtx, typ: Oid, text: &str) -> Result<types::Datum> {
    let cx = copy::bare_cx(ctx);
    typeio::input(&cx.io, typ, text, -1)
}

/// [`bind_param`] for a binary-format value.
pub fn bind_param_binary(ctx: &QueryCtx, typ: Oid, data: &[u8], n: i32) -> Result<types::Datum> {
    let cx = copy::bare_cx(ctx);
    copy::bind_recv(&cx.io, typ, data, n)
}

/// Logical replication column `col`'s binary value as text: the type's
/// receive function (worker.c slot_store_data), then its output.
pub fn binary_to_text(ctx: &QueryCtx, typ: Oid, data: &[u8], col: i32) -> Result<String> {
    let cx = copy::bare_cx(ctx);
    let mut buf = data;
    let d = copy::bin_recv(&cx.io, typ, -1, &mut buf)?;
    if !buf.is_empty() {
        return Err(errors::error!(
            errors::sqlstate::INVALID_BINARY_REPRESENTATION,
            "incorrect binary data format in logical replication column %d",
            col
        ));
    }
    typeio::output(&cx.io, typ, &d)
}

/// A text-format result value in binary format, for types without a
/// built-in `type_io` (ranges, multiranges, arrays of them): `typinput`,
/// then `typsend`.
pub fn text_to_binary(ctx: &QueryCtx, typ: Oid, text: &str) -> Result<Vec<u8>> {
    let cx = copy::bare_cx(ctx);
    let d = typeio::input(&cx.io, typ, text, -1)?;
    copy::bin_send(&cx.io, typ, &d)
}

/// [`prepare`] for the extended protocol's Parse: analysis errors are
/// raised, planning's are kept for Bind ([`Prepared::check_planned`]).
pub fn prepare_for_bind(sql: &str, stmt: &RawStmt, ctx: &QueryCtx) -> Result<Prepared> {
    prepare_with(sql, stmt, ctx, true)
}

fn prepare_with(sql: &str, stmt: &RawStmt, ctx: &QueryCtx, defer: bool) -> Result<Prepared> {
    prepare_full(sql, stmt, ctx, defer, None, None, None)
}

/// [`prepare_with`] for a statement with `$n` parameters (`pp`) and, for a
/// custom plan, their values (`bound`).
pub(crate) fn prepare_full(
    sql: &str,
    stmt: &RawStmt,
    ctx: &QueryCtx,
    defer: bool,
    pp: Option<&analyze::ParseParams>,
    bound: Option<&[Option<types::Datum>]>,
    hooks: Option<&dyn analyze::ParamHooks>,
) -> Result<Prepared> {
    prepare_once(sql, stmt, ctx, defer, pp, bound, hooks, false)
}

/// [`prepare_full`]; `one_shot`: see [`prepare`].
#[allow(clippy::too_many_arguments)]
fn prepare_once(
    sql: &str,
    stmt: &RawStmt,
    ctx: &QueryCtx,
    defer: bool,
    pp: Option<&analyze::ParseParams>,
    bound: Option<&[Option<types::Datum>]>,
    hooks: Option<&dyn analyze::ParamHooks>,
    one_shot: bool,
) -> Result<Prepared> {
    let cx = analyze::Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: pp.map(|p| p as &dyn analyze::ParamHooks).or(hooks),
        warnings: Default::default(),
        opened: Default::default(),
    };
    // (boxed: the rewriter and planner pass it on by value)
    let mut perms = aclchk::Perms::default();
    // (the functions before inlining hides some calls)
    let query = Box::new(analyze::analyze_stmt(&cx, &stmt.stmt, &mut perms)?);
    // parse_analyze: JumbleQuery, then post_parse_analyze_hook
    let span = (stmt.stmt_location, stmt.stmt_len);
    let query_id = modules::analyzed(&io_cx(ctx), sql, span, &query)?;
    // enum_in runs at parse time upstream, so an unsafe new value in a
    // literal is reported with a cursor position.
    if !ctx.session.enum_state().2.is_empty() {
        let mut bad = None;
        nodes::walk_query(&query, 0, &mut |e, _| {
            if let nodes::Expr::Const(c) = e
                && let Some(d) = &c.value
                && bad.is_none()
                && cx.cat.typ(c.consttype).is_some_and(|t| t.typtype == b'e')
                && ctx
                    .session
                    .check_safe_enum_use(cx.cat, cx.sp, d.as_oid())
                    .is_err()
            {
                bad = Some((d.as_oid(), c.location.0));
            }
            true
        });
        if let Some((v, loc)) = bad {
            let e = ctx
                .session
                .check_safe_enum_use(cx.cat, cx.sp, v)
                .unwrap_err();
            return Err(cx.pos(e, loc));
        }
    }
    if let Some(pp) = pp {
        pp.check(&cx, &query)?;
    }
    let warnings = cx.take_warnings();
    lockcmds::lock_query(ctx, &query, Some(&cx))?;
    let orig_cmd = query.command_type;
    let rls = rowsecurity::RlsEnv::of(ctx.guc, ctx.role);
    let (queries, tag, plain) = rewrite::query_rewrite_plain(
        ctx.catalog,
        ctx.search_path,
        ctx.dt,
        Some(rls),
        query,
        cx.opened.sublinks.get(),
    )?;
    // AcquireRewriteLocks: what views and rules brought in
    if !plain {
        for q in &queries {
            lockcmds::lock_query(ctx, q, None)?;
        }
    }
    let mut env = plan::indxpath::Env::from_guc(ctx.xact.cluster(), &ctx.guc.guc());
    // (taken: statements planned while this one is, by functions it
    // calls, are not cursors)
    if ctx.session.planning_cursor.take() {
        env.fast_plan(&ctx.guc.guc());
    }
    (env.role, env.superuser) = (ctx.role, ctx.superuser);
    env.temp_nsp = ctx.session.temp_namespace(ctx.xact);
    env.spc_costs = ctx.catalog.tablespace_page_costs(ctx.xact)?;
    env.inh_pins = ctx.xact.inh_pins();
    env.planner_hooks = modules::planner_setup(ctx, query_id)?;
    // (timed only for the statement hooks, which need a query id)
    let plan_start = (query_id != 0).then(std::time::Instant::now);
    let fold_cx = copy::bare_cx(ctx);
    let refold = |q: &mut Query| plan::clauses::refold_query(&fold_cx, q, bound);
    env.fold = Some(&refold);
    let pcx = fold_cx
        .io
        .env
        .map(|e| std::rc::Rc::new(fdw::PlanCx::new(ctx.catalog, e)));
    env.fdw = pcx.clone();
    let mut plan_error = None;
    let mut rls_used = false;
    // (`one_shot`: made from the plain query before planning)
    let mut early_columns = None;
    // (one plain query: no rules, set operations or subqueries)
    let one_shot = one_shot && plain && !defer;
    // the RowDescription of target list `tl`; `setop_tms`: a set
    // operation's planned typmods; `none`: no statement sets the tag
    let columns_of = |tl: &[nodes::TargetEntry], setop_tms: &[i32], none: bool| -> Vec<Column> {
        tl.iter()
            .filter(|t| !t.resjunk)
            .enumerate()
            .map(|(i, t)| {
                // RowDescription gives a domain's base type and typmod
                let (typ, typmod) = ctx.catalog.base_type_and_typmod(
                    t.expr.typ(),
                    setop_tms.get(i).copied().unwrap_or_else(|| t.expr.typmod()),
                );
                Column {
                    name: t.resname.clone().unwrap_or_default(),
                    // (a rule's rows have no column origins)
                    table_oid: if none { 0 } else { t.resorigtbl },
                    column: if none { 0 } else { t.resorigcol },
                    type_oid: typ,
                    type_size: ctx.catalog.typ(typ).map_or(-1, |t| t.typlen),
                    type_modifier: typmod,
                }
            })
            .collect()
    };
    let make_columns = |tl: &[nodes::TargetEntry]| columns_of(tl, &[], false);
    // (query_rewrite inlined the SQL functions)
    let mut plan_one = |mut query: Box<Query>| -> Result<(Box<Query>, plan::Planned)> {
        // (stock plans at Bind: [`check_view_permissions`] there)
        let check_views = (!defer).then_some((ctx.role, ctx.superuser));
        plan::flatten_perms(ctx.catalog, &mut query, &mut perms, check_views)?;
        rls_used |= query.has_row_security;
        // (a deferred error plans the unfolded query: fold a copy then)
        let mut spare = defer.then(|| query.clone());
        let folded = spare.as_mut().unwrap_or(&mut query);
        // (plain: one level, nothing nested; see `rewrite::plain`)
        let folded_ok = plan::preprocess_query(ctx.catalog, &fold_cx, folded, bound, !plain);
        // (the unfolded query of a deferred error wasn't nulled)
        let nulled = folded_ok.is_ok();
        match (folded_ok, spare) {
            (Ok(()), Some(c)) => query = c,
            (Ok(()), None) => {}
            (Err(e), _) if defer => plan_error = plan_error.take().or(Some(e)),
            (Err(e), _) => return Err(e),
        }
        env.rows_nulled.set(nulled);
        let planned = if one_shot {
            // (run once: the planner takes the target list and WHERE, the
            // bulk of the query, instead of a copy; nothing that runs a
            // plain statement reads them later, the columns are made here)
            early_columns = Some(match query.command_type {
                CmdType::Select => Some(make_columns(&query.target_list)),
                _ if !query.returning_list.is_empty() => {
                    Some(make_columns(&query.returning_list))
                }
                _ => None,
            });
            let tl = std::mem::take(&mut query.target_list);
            let quals = query.jointree.quals.take();
            let mut owned = (*query).clone();
            (owned.target_list, owned.jointree.quals) = (tl, quals);
            plan::plan_owned(ctx.catalog, owned, Some(&env))
        } else {
            plan::plan_with(ctx.catalog, &query, Some(&env))
        };
        env.rows_nulled.set(false);
        // (a remote estimate's error: stock raises it while planning)
        let planned = planned.and_then(|p| {
            pcx.as_ref().map_or(Ok(()), |c| c.take_error())?;
            Ok(p)
        });
        let plan = match planned {
            Ok(p) => p,
            // stock plans at Bind: the error comes from there (a stand-in
            // plan is never run)
            Err(e) if defer => {
                plan_error = plan_error.take().or(Some(e));
                let dummy = analyze::empty_query(CmdType::Select);
                plan::plan_with(ctx.catalog, &dummy, Some(&env))?
            }
            Err(e) => return Err(e),
        };
        Ok((query, plan))
    };
    let mut rules = RuleStmts::default();
    let mut main = None;
    // (functions the planner runs nest deeper)
    let nest = ctx.session.nest();
    for (i, q) in queries.into_iter().enumerate() {
        let planned = plan_one(q)?;
        match tag {
            Some(t) if t == i => main = Some(planned),
            _ if main.is_none() => rules.before.push((*planned.0, planned.1)),
            _ => rules.after.push((*planned.0, planned.1)),
        }
    }
    let (query, plan) = match main {
        Some(m) => m,
        None => {
            rules.skip_main = Some(orig_cmd);
            plan_one(Box::new(analyze::empty_query(CmdType::Select)))?
        }
    };
    drop(nest);
    let elapsed = plan_start.map_or(Default::default(), |t| t.elapsed());
    modules::planned(&io_cx(ctx), sql, span, query_id, elapsed)?;
    let none = rules.skip_main.is_some();
    // the rows of a rule's SELECT (or RETURNING) go to the client too
    let rule_tl = || {
        (rules.before.iter().chain(&rules.after))
            .map(|r| &r.0)
            .find_map(|q| match q.command_type {
                CmdType::Select if q.utility.is_none() => {
                    (!q.target_list.is_empty()).then_some(&q.target_list)
                }
                _ => (!q.returning_list.is_empty()).then_some(&q.returning_list),
            })
    };
    let tl = match query.command_type {
        // no statement sets the tag, but a rule's rows still go to the
        // client (PortalRunMulti sends every statement's rows)
        _ if none => rule_tl(),
        CmdType::Select => Some(&query.target_list),
        _ if !query.returning_list.is_empty() => Some(&query.returning_list),
        _ => rule_tl(),
    };
    let columns = early_columns.unwrap_or_else(|| {
        // A set operation's columns have the planner's typmods, not the parser's.
        let setop_tms = if none {
            Vec::new()
        } else {
            plan::query_plan_typmods(&query)
        };
        tl.map(|tl| columns_of(tl, &setop_tms, none))
    });
    Ok(Prepared {
        query,
        plan,
        perms,
        columns,
        notices: RefCell::new(warnings),
        plan_error,
        rules,
        rls_env: rls_used.then_some(rls),
        planner_state: env.planner_hooks.clone(),
        query_id,
        source: sql.into(),
        stmt_span: (stmt.stmt_location, stmt.stmt_len),
        generic: Default::default(),
    })
}

/// The executor state for running `p` in `ctx`.
fn exec_cx<'a>(p: &'a Prepared, ctx: &'a QueryCtx) -> exec::ExecCx<'a> {
    let mut cx = exec::ExecCx::new(
        ctx.xact.cluster(),
        ctx.xact,
        ctx.snapshot,
        io_cx(ctx),
        ctx.cancel,
        &p.plan,
    );
    cx.xact_snapshot = ctx.xact_snapshot;
    cx.read_only = ctx.read_only;
    // the columns the statement names (perminfo's insertedCols, updatedCols):
    // error details show them to a user who can't SELECT them
    if p.query.command_type == CmdType::Insert {
        let mut cols: Vec<i16> = (p.perms.rels.iter())
            .flat_map(|r| r.inserted.iter().chain(r.updated.iter()))
            .collect();
        cols.sort_unstable();
        cols.dedup();
        cx.modified_cols.replace(cols);
    }
    cx
}

pub fn io_cx<'a>(ctx: &'a QueryCtx) -> IoCx<'a> {
    IoCx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        cfg: ctx.output,
        dt: ctx.dt,
        env: Some(Env {
            guc: ctx.guc,
            session: ctx.session,
            role: ctx.role,
            superuser: ctx.superuser,
            xact: ctx.xact,
            read_only: ctx.read_only,
            cancel: ctx.cancel,
            snapshot: Some(ctx.snapshot),
        }),
    }
}

/// Run `p` to completion: the row count and the rows as datums.
fn run_datums(
    cx: &exec::ExecCx,
    p: &Prepared,
    early: bool,
    sink: &mut dyn FnMut(exec::expr::Row) -> Result<()>,
) -> Result<u64> {
    exec::record::check_function_vars(&cx.io, &p.query)?;
    // (ExecutorRun/ExecutorFinish: what it runs nests deeper)
    let _nest = cx.io.env.map(|e| e.session.nest());
    if let nodes::Plan::ModifyTable { .. } = p.plan.plan {
        // early: COPY's receiver gets RETURNING rows before the AFTER
        // triggers fire; a portal stores them and sends them at the end
        if early {
            let (count, _) = exec::modify::run_with(cx, &p.plan.plan, &mut |rows| {
                rows.iter().try_for_each(|r| sink(r.clone()))
            })?;
            return Ok(count);
        }
        let (count, rows) = exec::modify::run(cx, &p.plan.plan)?;
        for r in rows {
            sink(r)?;
        }
        return Ok(count);
    }
    let mut node = exec::init(cx, &p.plan.plan)?;
    // PORTAL_ONE_MOD_WITH: the rows are sent once the statement is done
    // (FillPortalStore), so its AFTER triggers' notices come first
    let mut held = (!early && p.modifies()).then(Vec::new);
    let mut n = 0;
    while let Some(r) = node.next(cx)? {
        cx.check_cancel()?;
        n += 1;
        match &mut held {
            Some(v) => v.push(r),
            None => sink(r)?,
        }
    }
    held.into_iter().flatten().try_for_each(sink)?;
    Ok(n)
}

/// `ExecCheckPermissions`: fails if the current user may not run `p`
/// (also checked by [`execute`]; the simple query protocol checks before
/// sending the row description, as `ExecutorStart` does).
pub fn check_permissions(p: &Prepared, ctx: &QueryCtx) -> Result<()> {
    // ExecOpenScanRelation: RelationIsScannable
    if ctx.catalog.has_unpopulated_matview()
        && let Some(m) = view::find_relation(ctx.catalog, &p.query, &|r| {
            r.relkind == b'm' && !r.relispopulated
        })
    {
        return Err(matview::not_populated(ctx.catalog, m));
    }
    aclchk::check(ctx, &p.perms)
}

/// The planner's check of the views a statement reads
/// (`subquery_planner`: selectivity estimation reads the tables under them
/// as their owner), which stock does at Bind for every statement.
pub fn check_view_permissions(p: &Prepared, ctx: &QueryCtx) -> Result<()> {
    aclchk::check(ctx, &views_of(ctx.catalog, &p.perms.rels))
}

/// The view entries of `p` (not ON CONFLICT's EXCLUDED, a composite type
/// entry in stock).
pub(crate) fn views_of(cat: &catalog::CatalogSnapshot, rels: &[aclchk::RelPerm]) -> aclchk::Perms {
    aclchk::Perms {
        rels: (rels.iter())
            .filter(|r| !r.excluded && cat.rel(r.relid).is_some_and(|c| c.relkind == b'v'))
            .cloned()
            .collect(),
        ..Default::default()
    }
}

/// Run a prepared statement.
pub fn execute(p: &Prepared, ctx: &QueryCtx) -> Result<QueryResult> {
    execute_ext(p, ctx, &[])
}

/// [`execute`] of a plan with external Params, whose values are `ext`.
pub fn execute_ext(
    p: &Prepared,
    ctx: &QueryCtx,
    ext: &[Option<types::Datum>],
) -> Result<QueryResult> {
    let mut rows = Vec::new();
    let mut notices = Vec::new();
    let tag = execute_params(p, ctx, ext, &mut |r, n| {
        rows.push(r);
        notices.extend(n);
        Ok(())
    })?;
    notices.extend(tag.1);
    Ok(QueryResult {
        columns: p.columns.clone(),
        rows,
        tag: tag.0,
        notices,
    })
}

/// Run a prepared statement, handing each row (text format) to `sink` as
/// the executor produces it, with the WARNINGs raised since the last row.
/// An error from `sink` (the client went away) stops the statement.
/// Returns the command tag and the WARNINGs not yet passed to `sink`.
#[allow(clippy::type_complexity)]
pub fn execute_with(
    p: &Prepared,
    ctx: &QueryCtx,
    sink: &mut dyn FnMut(Vec<Option<String>>, Vec<PgError>) -> Result<()>,
) -> Result<(String, Vec<PgError>)> {
    execute_params(p, ctx, &[], sink)
}

/// [`execute_with`] of a plan with external Params, whose values are `ext`.
#[allow(clippy::type_complexity)]
pub fn execute_params(
    p: &Prepared,
    ctx: &QueryCtx,
    ext: &[Option<types::Datum>],
    sink: &mut dyn FnMut(Vec<Option<String>>, Vec<PgError>) -> Result<()>,
) -> Result<(String, Vec<PgError>)> {
    execute_params_ex(p, ctx, ext, false, sink)
}

/// [`execute_with`] for COPY (DML RETURNING) TO: the rows go to `sink` before
/// the statement's AFTER triggers fire.
pub fn execute_copy(
    p: &Prepared,
    ctx: &QueryCtx,
    sink: &mut dyn FnMut(Vec<Option<String>>, Vec<PgError>) -> Result<()>,
) -> Result<(String, Vec<PgError>)> {
    execute_params_ex(p, ctx, &[], true, sink)
}

#[allow(clippy::type_complexity)]
fn execute_params_ex(
    p: &Prepared,
    ctx: &QueryCtx,
    ext: &[Option<types::Datum>],
    early_rows: bool,
    sink: &mut dyn FnMut(Vec<Option<String>>, Vec<PgError>) -> Result<()>,
) -> Result<(String, Vec<PgError>)> {
    aclchk::check(ctx, &p.perms)?;
    // PortalRunMulti: the rules' statements around the main one, each
    // after a CommandCounterIncrement.
    let mut snap = ctx.snapshot.clone();
    let mut started = false;
    let mut pending = Vec::new();
    let mut rule_rows = Vec::new();
    for (q, planned) in &p.rules.before {
        pending.extend(run_rule_stmt(
            ctx,
            ext,
            &mut snap,
            &mut started,
            q,
            planned,
            &mut rule_rows,
        )?);
    }
    if let Some(cmd) = p.rules.skip_main {
        for (q, planned) in &p.rules.after {
            pending.extend(run_rule_stmt(
                ctx,
                ext,
                &mut snap,
                &mut started,
                q,
                planned,
                &mut rule_rows,
            )?);
        }
        let cols = p.columns.as_deref().unwrap_or_default();
        let io = io_cx(ctx);
        for r in rule_rows {
            sink(output_row(&io, cols, r)?, p.notices.take())?;
        }
        let tag = match cmd {
            CmdType::Insert => "INSERT 0 0".to_string(),
            CmdType::Update => "UPDATE 0".into(),
            CmdType::Delete => "DELETE 0".into(),
            CmdType::Merge => "MERGE 0".into(),
            CmdType::Select => "SELECT 0".into(),
        };
        let mut n = p.notices.take();
        n.extend(pending);
        return Ok((tag, n));
    }
    if started {
        ctx.xact.command_counter_increment()?;
        snap.curcid = ctx.xact.command_id(false);
    }
    let cols = p.columns.as_deref().unwrap_or_default();
    let mut first = true;
    let count;
    if !p.rules.after.is_empty() {
        // the main statement's rows wait for the statements after it
        let mut rows = Vec::new();
        {
            let mut cx = exec_cx(p, ctx);
            cx.snapshot = &snap;
            cx.ext_params = ext.to_vec();
            count = run_datums(&cx, p, false, &mut |r| {
                rows.push(r);
                Ok(())
            })?;
            pending.extend(cx.notices.take());
        }
        let mut started = true;
        for (q, planned) in &p.rules.after {
            pending.extend(run_rule_stmt(
                ctx,
                ext,
                &mut snap,
                &mut started,
                q,
                planned,
                &mut rule_rows,
            )?);
        }
        let io = io_cx(ctx);
        for r in rows {
            let out = output_row(&io, cols, r)?;
            let mut n = Vec::new();
            if first {
                n = p.notices.take();
                n.append(&mut pending);
                first = false;
            }
            sink(out, n)?;
        }
    } else {
        let watch = modules::executor_start(ctx, p, ext)?;
        let mut cx = exec_cx(p, ctx);
        cx.snapshot = &snap;
        cx.ext_params = ext.to_vec();
        if let Some(i) = watch.as_ref().map(|w| w.instrument)
            && (i.rows || i.timer)
        {
            let mut ins = exec::instr::Instrumentation::new(i.timer);
            ins.buffers = i.buffers;
            cx.instr = Some(ins);
            cx.instrument_ctes()?;
        }
        count = run_datums(&cx, p, early_rows, &mut |r| {
            let out = output_row(&cx.io, cols, r)?;
            let mut n = Vec::new();
            if first {
                n = p.notices.take();
                n.append(&mut pending);
                first = false;
            }
            n.extend(cx.notices.take());
            sink(out, n)
        })?;
        pending.extend(cx.notices.take());
        if let Some(w) = watch {
            modules::executor_end(ctx, p, ext, w, cx.instr.take(), count)?;
        }
    }
    if p.query.command_type != CmdType::Select && p.query.returning_list.is_empty() {
        let io = io_cx(ctx);
        for r in rule_rows {
            sink(output_row(&io, cols, r)?, Vec::new())?;
        }
    }
    // (no format!: its machinery costs more than the rest of a tag)
    let mut tag = match p.query.command_type {
        CmdType::Select => "SELECT ",
        CmdType::Insert => "INSERT 0 ",
        CmdType::Update => "UPDATE ",
        CmdType::Delete => "DELETE ",
        CmdType::Merge => "MERGE ",
    }
    .to_string();
    tag += &count.to_string();
    let mut n = p.notices.take();
    n.append(&mut pending);
    Ok((tag, n))
}

/// Run one of the statements rules added (`ProcessQuery`), after a
/// CommandCounterIncrement unless it is the first; its WARNINGs.
fn run_rule_stmt(
    ctx: &QueryCtx,
    ext: &[Option<types::Datum>],
    snap: &mut storage::Snapshot,
    started: &mut bool,
    q: &Query,
    planned: &plan::Planned,
    rows: &mut Vec<exec::expr::Row>,
) -> Result<Vec<PgError>> {
    if std::mem::replace(started, true) {
        ctx.xact.command_counter_increment()?;
        snap.curcid = ctx.xact.command_id(false);
    }
    if let Some(n) = &q.utility {
        sessioncmds::notify(ctx, n)?;
        return Ok(Vec::new());
    }
    let mut cx = exec::ExecCx::new(
        ctx.xact.cluster(),
        ctx.xact,
        snap,
        io_cx(ctx),
        ctx.cancel,
        planned,
    );
    cx.xact_snapshot = ctx.xact_snapshot;
    cx.read_only = ctx.read_only;
    cx.ext_params = ext.to_vec();
    if let nodes::Plan::ModifyTable { .. } = planned.plan {
        rows.extend(exec::modify::run(&cx, &planned.plan)?.1);
    } else if q.command_type == CmdType::Select {
        let mut node = exec::init(&cx, &planned.plan)?;
        while let Some(r) = node.next(&cx)? {
            cx.check_cancel()?;
            rows.push(r);
        }
    }
    Ok(cx.notices.take())
}

/// A row in text format (printtup.c), the columns `cols`; trailing
/// values beyond them (junk) are dropped.
fn output_row(io: &IoCx, cols: &[Column], r: exec::expr::Row) -> Result<Vec<Option<String>>> {
    let mut out = Vec::with_capacity(cols.len());
    for (c, v) in cols.iter().zip(r) {
        out.push(match v {
            None => None,
            Some(d) => Some(typeio::output(io, c.type_oid, &d)?),
        });
    }
    Ok(out)
}

/// Binary send (`oidsend`) of the OID alias types, which have no
/// `type_io` since their text form needs the catalogs; `None` for others.
// ponytail: text round trip like the server's to_binary; once rows carry
// Datums this goes away.
pub fn alias_send(ctx: &QueryCtx, typ: Oid, text: &str) -> Result<Option<Vec<u8>>> {
    use exec::typeio::oid::*;
    if !matches!(
        typ,
        REGPROC
            | REGPROCEDURE
            | REGOPER
            | REGOPERATOR
            | REGCOLLATION
            | REGDATABASE
            | REGCLASS
            | REGROLE
            | REGNAMESPACE
            | REGTYPE
            | REGCONFIG
            | REGDICTIONARY
    ) {
        return Ok(None);
    }
    let d = typeio::input(&io_cx(ctx), typ, text, -1)?;
    Ok(Some(d.as_oid().to_be_bytes().to_vec()))
}

/// Whether [`alias_send`] handles `typ`.
pub fn is_alias_type(typ: Oid) -> bool {
    use exec::typeio::oid::*;
    matches!(
        typ,
        REGPROC
            | REGPROCEDURE
            | REGOPER
            | REGOPERATOR
            | REGCOLLATION
            | REGDATABASE
            | REGCLASS
            | REGROLE
            | REGNAMESPACE
            | REGTYPE
            | REGCONFIG
            | REGDICTIONARY
    )
}

/// Analyze, plan and run `stmt` (which came from the query string `sql`).
pub fn run(sql: &str, stmt: &RawStmt, ctx: &QueryCtx) -> Result<QueryResult> {
    execute(&prepare(sql, stmt, ctx)?, ctx)
}
