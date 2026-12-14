//! Hooks: what a library adds to the server besides SQL-callable symbols
//! (its `_PG_init`): parameters ([`GucDef`]), EXPLAIN options, the
//! executor, EXPLAIN and planner hooks, and transaction callbacks
//! ([`XactHook`]). Registered on the [`Registry`] like
//! symbols; active in a session once the library is loaded (`LOAD`,
//! `*_preload_libraries`, or the first call of one of its functions or
//! a DO block of its language), in
//! load order (upstream's hook chain). Hooks and parameters must not
//! depend on [`Registry::database`]: they are read without one.
//!
//! The plan an EXPLAIN hook sees is a view ([`PlanNode`], [`PlannedStmt`])
//! with upstream's field names, computed by the server on demand; output
//! goes through an [`ExplainState`], which formats properties and groups
//! as stock does in text, XML, JSON and YAML.
//!
//! Planner hooks ([`PlannerHook`], PG19's `planner_setup_hook` & co.) see
//! the planner's state as views ([`QueryLevel`], a finished [`PlanTree`])
//! and restrict it by clearing [`pgs`] strategy bits; what they keep for
//! EXPLAIN is the [`Planning`] state, kept with the plan
//! ([`PlannedStmt::extension_state`]).

use crate::{Arg, Cx, Msg, Oid, Registry, Result};
use std::any::Any;
use std::time::Duration;

// --- registration ---

/// What a library registers besides its symbols.
#[derive(Clone, Default)]
pub struct Hooks {
    /// Its parameters (`DefineCustom*Variable`), in definition order.
    pub gucs: Vec<&'static GucDef>,
    /// `MarkGUCPrefixReserved`, applied after the parameters are defined.
    pub reserved_prefixes: Vec<&'static str>,
    pub executor: Vec<&'static dyn ExecutorHook>,
    pub explain: Vec<&'static dyn ExplainHook>,
    /// Boolean EXPLAIN options (`RegisterExtensionExplainOption` with
    /// `GUCCheckBooleanExplainOption`).
    pub explain_options: Vec<&'static str>,
    pub planner: Vec<&'static dyn PlannerHook>,
    pub xact: Vec<&'static dyn XactHook>,
    pub password_check: Vec<&'static dyn PasswordCheckHook>,
    /// `register_label_provider`: (provider name, provider).
    pub label_providers: Vec<(&'static str, &'static dyn LabelProvider)>,
    /// `ClientAuthentication_hook`.
    pub client_auth: Vec<&'static dyn ClientAuthHook>,
    /// `_PG_archive_module_init` (`archive_library`).
    pub archive_module: Option<&'static dyn ArchiveModule>,
    /// `post_parse_analyze_hook`, `planner_hook` timing and
    /// `ProcessUtility_hook`.
    pub statement: Vec<&'static dyn StatementHook>,
    /// `shmem_startup_hook` / `on_shmem_exit` of a preloaded library.
    pub server: Vec<&'static dyn ServerHook>,
    /// `EnableQueryId`: query identifiers are computed under
    /// `compute_query_id = auto` while the library is loaded.
    pub query_id: bool,
    /// Its OAuth validator (`_PG_oauth_validator_module_init`).
    pub oauth_validator: Option<&'static dyn OAuthValidator>,
    /// Libraries loaded first (`_PG_init`'s `load_external_function`).
    pub requires: Vec<&'static str>,
    /// Its type input functions raise ordinary errors (they don't use
    /// `errsave`): `pg_input_is_valid`, COPY ON_ERROR and the like fail
    /// instead of treating a bad value as soft.
    pub hard_input_errors: bool,
}

impl Registry {
    /// Define parameter `def` (`DefineCustom*Variable`): a placeholder of
    /// the same name set before the library was loaded gives it its value.
    pub fn guc(&mut self, def: &'static GucDef) {
        self.hooks.gucs.push(def);
    }

    /// `MarkGUCPrefixReserved`: drop placeholders under `prefix` that are
    /// not parameters of the library, and refuse new ones.
    pub fn reserve_guc_prefix(&mut self, prefix: &'static str) {
        self.hooks.reserved_prefixes.push(prefix);
    }

    pub fn executor_hook(&mut self, h: &'static dyn ExecutorHook) {
        self.hooks.executor.push(h);
    }

    pub fn explain_hook(&mut self, h: &'static dyn ExplainHook) {
        self.hooks.explain.push(h);
    }

    /// `planner_setup_hook` and the planner hooks of the [`Planning`] it
    /// starts.
    pub fn planner_hook(&mut self, h: &'static dyn PlannerHook) {
        self.hooks.planner.push(h);
    }

    /// `RegisterXactCallback` + `RegisterSubXactCallback`.
    pub fn xact_hook(&mut self, h: &'static dyn XactHook) {
        self.hooks.xact.push(h);
    }

    /// `post_parse_analyze_hook`, planning and `ProcessUtility_hook`.
    pub fn statement_hook(&mut self, h: &'static dyn StatementHook) {
        self.hooks.statement.push(h);
    }

    /// Server start and clean shutdown ([`ServerHook`]).
    pub fn server_hook(&mut self, h: &'static dyn ServerHook) {
        self.hooks.server.push(h);
    }

    /// `EnableQueryId`.
    pub fn enable_query_id(&mut self) {
        self.hooks.query_id = true;
    }

    /// `check_password_hook`.
    /// `register_label_provider`.
    pub fn label_provider(&mut self, name: &'static str, p: &'static dyn LabelProvider) {
        self.hooks.label_providers.push((name, p));
    }

    pub fn password_check_hook(&mut self, h: &'static dyn PasswordCheckHook) {
        self.hooks.password_check.push(h);
    }

    /// The library is an archive module (`archive_library`).
    pub fn archive_module(&mut self, m: &'static dyn ArchiveModule) {
        self.hooks.archive_module = Some(m);
    }

    /// `ClientAuthentication_hook`.
    pub fn client_auth_hook(&mut self, h: &'static dyn ClientAuthHook) {
        self.hooks.client_auth.push(h);
    }

    /// The library is an OAuth validator module (`oauth_validator_libraries`).
    pub fn oauth_validator(&mut self, v: &'static dyn OAuthValidator) {
        self.hooks.oauth_validator = Some(v);
    }

    /// This library's input functions can't report soft errors
    /// ([`Hooks::hard_input_errors`]).
    pub fn hard_input_errors(&mut self) {
        self.hooks.hard_input_errors = true;
    }

    /// Load library `lib` before this one (`_PG_init` calling
    /// `load_external_function`: a library relying on another's hooks).
    pub fn requires(&mut self, lib: &'static str) {
        self.hooks.requires.push(lib);
    }

    /// A Boolean EXPLAIN option (`EXPLAIN (name [value])`, `defGetBoolean`
    /// rules); its value is [`ExplainState::option`].
    pub fn explain_option(&mut self, name: &'static str) {
        self.hooks.explain_options.push(name);
    }
}

// --- statements ---

/// A constant the query identifier ignored (`LocationLen`): its byte
/// offset in the query string and length (-1: a duplicate or unknown); a
/// squashed list of constants (`squashed`) spans the list's inside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocationLen {
    pub location: i32,
    pub length: i32,
    pub squashed: bool,
    /// A `$n` parameter of the statement (`PARAM_EXTERN`).
    pub extern_param: bool,
}

/// What query jumbling found (`JumbleState`): the ignored constants, in
/// location order with their lengths (`ComputeConstantLengths` done).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JumbleState {
    pub clocations: Vec<LocationLen>,
    pub highest_extern_param_id: i32,
    /// A list of constants was squashed (`$n` parameters are then
    /// renumbered too).
    pub has_squashed_lists: bool,
}

/// The kind of a utility statement, for hooks that treat some apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UtilityKind {
    Execute,
    Prepare,
    /// COPY, FETCH, CREATE TABLE AS, REFRESH MATERIALIZED VIEW, SELECT
    /// INTO: its row count is the rows processed.
    Rows,
    Other,
}

/// A statement as the statement hooks see it (`Query`/`PlannedStmt`'s
/// `queryId`, `stmt_location`, `stmt_len` with the source text).
#[derive(Clone, Copy, Debug)]
pub struct Statement<'a> {
    pub query_string: &'a str,
    /// -1: unknown (the whole string).
    pub stmt_location: i32,
    /// 0: to the end of the string.
    pub stmt_len: i32,
    /// 0: not computed.
    pub query_id: i64,
    /// 0 for a top-level statement; statements run inside a utility
    /// statement or a function nest deeper.
    pub nesting_level: u32,
    /// `None`: an optimizable statement.
    pub utility: Option<UtilityKind>,
}

/// Statement hooks; each defaults to doing nothing.
pub trait StatementHook: Send + Sync {
    /// `post_parse_analyze_hook`: after parse analysis (`jumble`: when
    /// query identifiers are computed).
    fn post_parse_analyze(
        &self,
        _cx: &dyn Cx,
        _s: &Statement,
        _jumble: Option<&JumbleState>,
    ) -> Result<()> {
        Ok(())
    }
    /// `planner_hook` around `standard_planner`: it took `elapsed`.
    fn planned(&self, _cx: &dyn Cx, _s: &Statement, _elapsed: Duration) -> Result<()> {
        Ok(())
    }
    /// `ProcessUtility_hook` before `standard_ProcessUtility`: whether to
    /// watch utility statement `s` ([`StatementHook::utility`] after it).
    fn utility_start(&self, _cx: &dyn Cx, _s: &Statement) -> Result<bool> {
        Ok(false)
    }
    /// `ProcessUtility_hook` after `standard_ProcessUtility`: utility
    /// statement `s`, which `utility_start` watched, ran in `elapsed`,
    /// processing `rows` (see [`UtilityKind::Rows`]). Not called when it
    /// failed.
    fn utility(&self, _cx: &dyn Cx, _s: &Statement, _elapsed: Duration, _rows: u64) -> Result<()> {
        Ok(())
    }
}

// --- server lifecycle ---

/// What a library in `shared_preload_libraries` does when the server
/// starts and stops (`shmem_startup_hook`, `on_shmem_exit`). `cx` has the
/// server's settings and the shared state ([`Cx::shared_state`]), no
/// session, user or database; `data_dir` is the data directory (for a
/// file the library keeps across restarts, as pg_stat_statements.stat).
/// Errors are logged.
pub trait ServerHook: Send + Sync {
    /// Startup, after recovery and before connections are accepted.
    fn startup(&self, _cx: &dyn Cx, _data_dir: &std::path::Path) -> Result<()> {
        Ok(())
    }
    /// A clean shutdown, after the shutdown checkpoint (not after a
    /// crash).
    fn shutdown(&self, _cx: &dyn Cx, _data_dir: &std::path::Path) -> Result<()> {
        Ok(())
    }
}

// --- passwords ---

/// `PasswordType` (libpq/crypt.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PasswordType {
    Plaintext,
    Md5,
    Scram,
}

/// `check_password_hook` (commands/user.h): called by CREATE/ALTER ROLE
/// ... PASSWORD with the password as given (`shadow_pass`, possibly
/// already hashed: see `password_type`) and the new expiry (a
/// timestamptz, `None` for NULL); an error rejects it. Called in load
/// order.
pub trait PasswordCheckHook: Sync {
    fn check_password(
        &self,
        cx: &dyn Cx,
        username: &str,
        shadow_pass: &str,
        password_type: PasswordType,
        valid_until: Option<i64>,
    ) -> Result<()>;
}

/// A security label provider (`check_object_relabel_type`): SECURITY LABEL
/// has checked ownership of the object `(classoid, objoid, objsubid)`;
/// an error rejects `label` (`None` drops the label).
pub trait LabelProvider: Sync {
    fn relabel(
        &self,
        cx: &dyn Cx,
        classoid: Oid,
        objoid: Oid,
        objsubid: i32,
        label: Option<&str>,
    ) -> Result<()>;
}

/// `ClientAuthentication_hook`: called once authentication has finished,
/// `ok` false when it failed (before the error reaches the client). `guc`
/// reads a parameter of the server's configuration. Called in load order.
pub trait ClientAuthHook: Sync {
    fn client_authentication(&self, user: &str, ok: bool, guc: &dyn Fn(&str) -> Option<String>);
}

/// An archive module's callbacks (`ArchiveModuleCallbacks`). `guc` reads a
/// parameter of the server's configuration; relative paths are relative to
/// the data directory `datadir` (the archiver's working directory in stock).
pub trait ArchiveModule: Sync {
    /// `check_configured_cb`: `Err(detail)` when archiving isn't set up
    /// (`arch_module_check_errdetail`).
    fn check_configured(
        &self,
        guc: &dyn Fn(&str) -> Option<String>,
    ) -> core::result::Result<(), String>;
    /// `archive_file_cb`: archive WAL file `file`, found at `path`; an
    /// error fails the attempt (it is logged and retried).
    fn archive_file(
        &self,
        guc: &dyn Fn(&str) -> Option<String>,
        datadir: &std::path::Path,
        file: &str,
        path: &str,
    ) -> Result<()>;
}

// --- OAuth validators ---

/// `PG_OAUTH_VALIDATOR_MAGIC`.
pub const PG_OAUTH_VALIDATOR_MAGIC: u32 = 0x2025_0220;

/// `ValidatorModuleResult`.
#[derive(Clone, Debug, Default)]
pub struct OAuthValidatorResult {
    /// The token carries enough rights for the bearer to connect.
    pub authorized: bool,
    /// The identity (SYSTEM_USER) for the usermap; set it even when not
    /// authorized, for the log.
    pub authn_id: Option<String>,
    /// Why validation failed, for the server log only.
    pub error_detail: Option<String>,
}

/// What a validator sees of the connection being authenticated
/// (`ValidatorModuleState` and the server calls around it).
pub trait OAuthValidatorState {
    /// `sversion`: the server's `PG_VERSION_NUM`.
    fn sversion(&self) -> i32;
    /// `RegisterOAuthHBAOptions` (during [`OAuthValidator::startup`]): the
    /// `validator.NAME` options of pg_hba.conf this module understands.
    fn register_hba_options(&mut self, names: &[&str]);
    /// `GetOAuthHBAOption`: the line's `validator.NAME` (the last one);
    /// `None` during startup.
    fn hba_option(&self, name: &str) -> Option<String>;
    /// The line's `issuer` and `scope`.
    fn issuer(&self) -> &str;
    fn scope(&self) -> &str;
    /// The current value of a parameter (the module's own, defined with
    /// [`Registry::guc`], read as set in the configuration files).
    fn guc(&self, name: &str) -> Option<String>;
    /// `elog(LOG, "%s", msg)`.
    fn log(&self, msg: &str);
}

/// `OAuthValidatorCallbacks`: an OAuth validator module, loaded when an
/// `oauth` pg_hba.conf line names it (or it is the only library in
/// `oauth_validator_libraries`). An error fails the connection (FATAL).
pub trait OAuthValidator: Sync {
    /// `magic`: [`PG_OAUTH_VALIDATOR_MAGIC`] (the ABI the module expects).
    fn magic(&self) -> u32 {
        PG_OAUTH_VALIDATOR_MAGIC
    }
    /// `startup_cb`, once per connection before validating.
    fn startup(&self, _state: &mut dyn OAuthValidatorState) -> Result<()> {
        Ok(())
    }
    /// `shutdown_cb`, when the connection's authentication is over.
    fn shutdown(&self, _state: &dyn OAuthValidatorState) {}
    /// `validate_cb` for bearer `token` and `role`: fill `res`; `Ok(false)`
    /// is an internal error of the module.
    fn validate(
        &self,
        state: &dyn OAuthValidatorState,
        token: &str,
        role: &str,
        res: &mut OAuthValidatorResult,
    ) -> Result<bool>;
}

// --- transaction events ---

/// `XactEvent`: where the top-level transaction is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XactEvent {
    /// Before the commit (an error here aborts the transaction instead).
    PreCommit,
    /// After the commit.
    Commit,
    Abort,
    /// Before `PREPARE TRANSACTION` (an error refuses it).
    PrePrepare,
    Prepare,
    /// The same in a parallel worker (not sent yet: no extension code runs
    /// in parallel workers here).
    ParallelPreCommit,
    ParallelCommit,
    ParallelAbort,
}

/// `SubXactEvent`: where a subtransaction (savepoint) is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubXactEvent {
    Start,
    PreCommit,
    Commit,
    Abort,
}

/// Transaction callbacks (`XactCallback`, `SubXactCallback`), called in
/// load order. `level` is the subtransaction's nesting level (2: the
/// first savepoint), whose parent is `level - 1`.
pub trait XactHook: Sync {
    fn xact(&self, _cx: &dyn Cx, _event: XactEvent) -> Result<()> {
        Ok(())
    }
    fn subxact(&self, _cx: &dyn Cx, _event: SubXactEvent, _level: u32) -> Result<()> {
        Ok(())
    }
}

// --- parameters ---

/// `GucContext`: when a parameter may be set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GucContext {
    Internal,
    Postmaster,
    Sighup,
    SuBackend,
    Backend,
    Suset,
    Userset,
}

/// The unit of an integer parameter (`GUC_UNIT_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GucUnit {
    None,
    Byte,
    Kb,
    Mb,
    Blocks,
    Ms,
    S,
    Min,
}

/// One value of an enum parameter (`config_enum_entry`): aliases share
/// `val`.
#[derive(Clone, Copy, Debug)]
pub struct GucEnumOption {
    pub name: &'static str,
    pub val: i32,
    pub hidden: bool,
}

/// A parameter's type, boot value and limits.
#[derive(Clone, Copy, Debug)]
pub enum GucKind {
    Bool {
        boot: bool,
    },
    Int {
        boot: i32,
        min: i32,
        max: i32,
    },
    Real {
        boot: f64,
        min: f64,
        max: f64,
    },
    /// With a check hook (`check_hook`; run on every new value).
    Str {
        boot: Option<&'static str>,
        check: Option<GucStrCheck>,
    },
    /// `boot` is the `val` of one of `options`.
    Enum {
        boot: i32,
        options: &'static [GucEnumOption],
    },
}

/// A parameter of the library, `prefix.name` (`DefineCustom*Variable`).
/// [`Cx::guc`] reads its value as text without units (`on`/`off`, `-1`,
/// `0.5`, an enum's name).
#[derive(Clone, Copy, Debug)]
pub struct GucDef {
    pub name: &'static str,
    pub short_desc: &'static str,
    pub long_desc: Option<&'static str>,
    pub context: GucContext,
    pub unit: GucUnit,
    /// `GUC_LIST_INPUT` / `GUC_LIST_QUOTE` or'ed (0: none).
    pub flags: u32,
    pub kind: GucKind,
}

/// `GUC_LIST_INPUT`: the value is a comma separated list (`SET x TO a, b`).
pub const GUC_LIST_INPUT: u32 = 0x1;
/// `GUC_LIST_QUOTE`: list elements are quoted when shown / dumped.
pub const GUC_LIST_QUOTE: u32 = 0x2;

/// `SplitIdentifierString`: split a list value (for a `GUC_LIST_INPUT`
/// check hook) on `sep`, honouring double quotes and downcasing unquoted
/// names; `None` on invalid syntax.
pub fn split_identifier_string(s: &str, sep: u8, enc: &str) -> Option<Vec<String>> {
    guc::split_identifier_string(s, sep, enc)
}

/// A string parameter's check hook: `Err` rejects the value.
pub type GucStrCheck = fn(&GucCheck, &str) -> std::result::Result<(), GucCheckError>;

/// Why a check hook rejected a value: `GUC_check_errmsg` (replacing
/// `invalid value for parameter "%s": "%s"`), `GUC_check_errdetail`,
/// `GUC_check_errhint`; upstream msgids.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GucCheckError {
    pub message: Option<Msg>,
    pub detail: Option<Msg>,
    pub hint: Option<Msg>,
}

impl GucCheckError {
    /// `GUC_check_errmsg`.
    pub fn message(id: &'static str, args: Vec<Arg>) -> Self {
        GucCheckError {
            message: Some(Msg { id, args }),
            ..Default::default()
        }
    }
    /// `GUC_check_errdetail`.
    pub fn detail(id: &'static str, args: Vec<Arg>) -> Self {
        GucCheckError {
            detail: Some(Msg { id, args }),
            ..Default::default()
        }
    }
}

/// What a check hook may consult.
pub struct GucCheck<'a> {
    explain_options: &'a [&'a str],
}

impl<'a> GucCheck<'a> {
    /// With the EXPLAIN options of the libraries loaded in the session.
    pub fn new(explain_options: &'a [&'a str]) -> Self {
        GucCheck { explain_options }
    }

    /// Whether `EXPLAIN (name value)` would be accepted.
    // matches src/backend/commands/explain_state.c GUCCheckExplainExtensionOption
    pub fn check_explain_option(
        &self,
        name: &str,
        value: Option<&OptionValue>,
    ) -> std::result::Result<(), GucCheckError> {
        if !self.explain_options.contains(&name) {
            return Err(GucCheckError::message(
                "unrecognized %s option \"%s\"",
                crate::args!["EXPLAIN", name],
            ));
        }
        // GUCCheckBooleanExplainOption
        match def_get_boolean(value) {
            Some(_) => Ok(()),
            None => Err(GucCheckError::message(
                "%s option \"%s\" requires a Boolean value",
                crate::args!["EXPLAIN", name],
            )),
        }
    }
}

// --- EXPLAIN ---

/// `ExplainFormat`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplainFormat {
    Text,
    Xml,
    Json,
    Yaml,
}

/// The argument of an EXPLAIN option (a `DefElem`'s `T_String`,
/// `T_Integer` or `T_Float`; a float keeps its spelling).
#[derive(Clone, Debug, PartialEq)]
pub enum OptionValue {
    Str(String),
    Int(i64),
    Float(String),
}

/// `defGetBoolean`: no argument is true; `None` when the value is no
/// Boolean.
pub fn def_get_boolean(v: Option<&OptionValue>) -> Option<bool> {
    match v {
        None => Some(true),
        Some(OptionValue::Int(0)) => Some(false),
        Some(OptionValue::Int(1)) => Some(true),
        Some(OptionValue::Str(s)) => match s.to_ascii_lowercase().as_str() {
            "true" | "on" => Some(true),
            "false" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// The EXPLAIN options of a new `ExplainState` ([`QueryDesc::explain`]).
#[derive(Clone, Debug)]
pub struct ExplainOptions {
    pub analyze: bool,
    pub verbose: bool,
    pub costs: bool,
    pub buffers: bool,
    pub io: bool,
    pub wal: bool,
    pub timing: bool,
    pub summary: bool,
    pub settings: bool,
    pub format: ExplainFormat,
    /// Extension options (`ApplyExtensionExplainOption`), validated (an
    /// unknown name is ignored).
    pub extension: Vec<(String, Option<OptionValue>)>,
}

impl Default for ExplainOptions {
    /// `NewExplainState`'s.
    fn default() -> Self {
        ExplainOptions {
            analyze: false,
            verbose: false,
            costs: true,
            buffers: false,
            io: false,
            wal: false,
            timing: false,
            summary: false,
            settings: false,
            format: ExplainFormat::Text,
            extension: Vec::new(),
        }
    }
}

/// An EXPLAIN in progress (`ExplainState`): its options and output, which
/// the server formats as stock does (`explain_format.c`).
pub trait ExplainState {
    fn format(&self) -> ExplainFormat;
    fn verbose(&self) -> bool;
    /// `es->costs`.
    fn costs(&self) -> bool;
    /// An extension option's value (`GetExplainExtensionState`): false
    /// when not given.
    fn option(&self, name: &str) -> bool;
    /// Range table entry `rti` of the plan shown: its relation and the
    /// name EXPLAIN gives it (`es->rtable`, `es->rtable_names`).
    fn rte(&self, _rti: usize) -> Option<(crate::Oid, String)> {
        None
    }
    /// `ExplainPropertyText`.
    fn property_text(&mut self, label: &str, value: &str);
    /// `ExplainPropertyInteger`.
    fn property_integer(&mut self, label: &str, unit: Option<&str>, value: i64);
    /// `ExplainPropertyUInteger`.
    fn property_uinteger(&mut self, label: &str, unit: Option<&str>, value: u64);
    /// `ExplainPropertyFloat`.
    fn property_float(&mut self, label: &str, unit: Option<&str>, value: f64, ndigits: usize);
    /// `ExplainPropertyBool`.
    fn property_bool(&mut self, label: &str, value: bool);
    /// `ExplainOpenGroup`.
    fn open_group(&mut self, objtype: &str, labelname: Option<&str>, labeled: bool);
    /// `ExplainCloseGroup`.
    fn close_group(&mut self, objtype: &str, labelname: Option<&str>, labeled: bool);
    /// `ExplainIndentText`: the current indentation, at a line start.
    fn indent_text(&mut self);
    /// `appendStringInfoString(es->str, s)`: raw output (text format).
    fn append(&mut self, s: &str);
    /// `es->indent`.
    fn indent(&self) -> usize;
    fn set_indent(&mut self, indent: usize);
}

/// An `ExplainState` of an executed statement ([`QueryDesc::explain`]),
/// for printing it as auto_explain does.
pub trait ExplainPrint: ExplainState {
    /// `ExplainBeginOutput`.
    fn begin_output(&mut self);
    /// `ExplainEndOutput`.
    fn end_output(&mut self);
    /// `ExplainPrintPlan`: the plan tree (with the per-node hooks) and
    /// SETTINGS.
    fn print_plan(&mut self) -> Result<()>;
    /// `ExplainPrintTriggers` (ANALYZE).
    fn print_triggers(&mut self);
    /// The loaded libraries' per-plan hooks (`explain_per_plan_hook`).
    fn per_plan_hooks(&mut self) -> Result<()>;
    /// The output (`es->str`).
    fn into_string(self: Box<Self>) -> String;
}

/// `NodeTag` of a plan node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeTag {
    Result,
    ProjectSet,
    ModifyTable,
    Append,
    MergeAppend,
    RecursiveUnion,
    BitmapAnd,
    BitmapOr,
    SeqScan,
    SampleScan,
    IndexScan,
    IndexOnlyScan,
    BitmapIndexScan,
    BitmapHeapScan,
    TidScan,
    SubqueryScan,
    FunctionScan,
    ValuesScan,
    TableFuncScan,
    CteScan,
    NamedTuplestoreScan,
    WorkTableScan,
    ForeignScan,
    NestLoop,
    MergeJoin,
    HashJoin,
    Material,
    Memoize,
    Sort,
    IncrementalSort,
    Agg,
    WindowAgg,
    Unique,
    Gather,
    GatherMerge,
    Hash,
    SetOp,
    LockRows,
    Limit,
}

/// A node setrefs.c removed (`ElidedNode`).
#[derive(Clone, Debug, PartialEq)]
pub struct ElidedNode {
    pub elided_type: NodeTag,
    pub relids: Vec<usize>,
    pub child_append_relid_sets: Vec<Vec<usize>>,
}

/// A plan node as EXPLAIN shows it (`Plan` and its node's fields). Range
/// table indexes are into [`PlannedStmt::rtable`].
pub trait PlanNode {
    fn tag(&self) -> NodeTag;
    fn plan_node_id(&self) -> i32;
    fn disabled_nodes(&self) -> i32;
    fn parallel_safe(&self) -> bool;
    fn ext_param(&self) -> Vec<usize>;
    fn all_param(&self) -> Vec<usize>;
    /// A scan's `scanrelid` (`None`: no scan, or not known).
    fn scanrelid(&self) -> Option<usize>;
    /// A ModifyTable's `nominalRelation` and `exclRelRTI`.
    fn nominal_relation(&self) -> usize;
    fn excl_rel_rti(&self) -> usize;
    /// An Append's or MergeAppend's `apprelids` and
    /// `child_append_relid_sets`.
    fn apprelids(&self) -> Vec<usize>;
    fn child_append_relid_sets(&self) -> Vec<Vec<usize>>;
    /// A Result's `relids`, where meaningful (no outer plan).
    fn result_relids(&self) -> Option<Vec<usize>>;
    /// The `PlannedStmt.elidedNodes` with this node's `plan_node_id`.
    fn elided_nodes(&self) -> Vec<ElidedNode>;
}

/// `CmdType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdType {
    Select,
    Insert,
    Update,
    Delete,
    Merge,
    Utility,
    Nothing,
}

/// `RTEKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RteKind {
    Relation,
    Subquery,
    Join,
    Function,
    TableFunc,
    Values,
    Cte,
    NamedTuplestore,
    Result,
    Group,
}

/// `JoinType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinType {
    Inner,
    Left,
    Full,
    Right,
    Semi,
    Anti,
    RightSemi,
    RightAnti,
    /// Planner-only (join paths): an inner join whose outer (inner) side
    /// is a semi join's inner side made unique (`JOIN_UNIQUE_OUTER`,
    /// `JOIN_UNIQUE_INNER`).
    UniqueOuter,
    UniqueInner,
}

/// `Alias`.
#[derive(Clone, Debug, PartialEq)]
pub struct Alias {
    pub aliasname: String,
    pub colnames: Vec<String>,
}

/// An entry of the finished plan's flat range table (what
/// `add_rte_to_flat_rtable` keeps of a `RangeTblEntry`).
#[derive(Clone, Debug, PartialEq)]
pub struct RangeTblEntry {
    pub rtekind: RteKind,
    pub inh: bool,
    pub in_from_cl: bool,
    /// The subplan it came from (`SubPlanRTInfo`): plan name, dummy.
    pub subplan: Option<(String, bool)>,
    pub alias: Option<Alias>,
    pub eref: Alias,
    /// A relation's OID, else 0; with its name and schema
    /// (`get_namespace_name_or_temp`).
    pub relid: Oid,
    pub relname: String,
    pub nspname: String,
    /// `relkind` (0: none).
    pub relkind: u8,
    /// The lock mode number (`AccessShareLock` = 1; 0: none).
    pub rellockmode: i32,
    pub perminfoindex: u32,
    pub security_barrier: bool,
    /// A join's type.
    pub jointype: Option<JoinType>,
    pub funcordinality: bool,
    /// A CTE reference: `ctename`, `ctelevelsup`, `self_reference`.
    pub cte: Option<(String, u32, bool)>,
    pub lateral: bool,
}

/// The planned statement EXPLAIN shows (`PlannedStmt`).
pub trait PlannedStmt {
    fn command_type(&self) -> CmdType;
    fn has_returning(&self) -> bool;
    fn has_modifying_cte(&self) -> bool;
    fn can_set_tag(&self) -> bool;
    fn transient_plan(&self) -> bool;
    fn depends_on_role(&self) -> bool;
    fn parallel_mode_needed(&self) -> bool;
    fn rewind_plan_ids(&self) -> Vec<usize>;
    fn relation_oids(&self) -> Vec<Oid>;
    fn param_exec_types(&self) -> Vec<Oid>;
    /// `stmt_location` (-1: unknown) and `stmt_len` (0: to the end).
    fn stmt_location(&self) -> (i32, i32);
    /// The flat range table (index `i` is RTI `i + 1`).
    fn rtable(&self) -> Vec<RangeTblEntry>;
    fn unprunable_relids(&self) -> Vec<usize>;
    fn result_relation_relids(&self) -> Vec<usize>;
    /// The [`Planning`] library `lib`'s planner hook kept for this plan
    /// (`pstmt->extension_state`); downcast it to the library's type.
    fn extension_state(&self, _lib: &str) -> Option<&dyn Planning> {
        None
    }
    /// The plan as planner hooks see it.
    fn plan_tree(&self) -> Option<PlanTree> {
        None
    }
}

/// EXPLAIN hooks; each defaults to doing nothing.
pub trait ExplainHook: Send + Sync {
    /// `explain_per_node_hook`: after a node's own properties.
    fn per_node(
        &self,
        _cx: &dyn Cx,
        _es: &mut dyn ExplainState,
        _node: &dyn PlanNode,
    ) -> Result<()> {
        Ok(())
    }
    /// `explain_per_plan_hook`: after the plan, triggers and
    /// serialization, before the execution time.
    fn per_plan(
        &self,
        _cx: &dyn Cx,
        _es: &mut dyn ExplainState,
        _stmt: &dyn PlannedStmt,
    ) -> Result<()> {
        Ok(())
    }
}

// --- executor ---

/// What to measure while a statement runs (`INSTRUMENT_*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstrumentOptions {
    pub timer: bool,
    pub rows: bool,
    pub buffers: bool,
    pub io: bool,
    pub wal: bool,
}

/// Blocks a statement used (`BufferUsage`, executor/instrument.h): shared
/// and local buffer hits, reads, buffers dirtied and written, temporary
/// file blocks, and the I/O times (`track_io_timing`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BufferUsage {
    pub shared_blks_hit: i64,
    pub shared_blks_read: i64,
    pub shared_blks_dirtied: i64,
    pub shared_blks_written: i64,
    pub local_blks_hit: i64,
    pub local_blks_read: i64,
    pub local_blks_dirtied: i64,
    pub local_blks_written: i64,
    pub temp_blks_read: i64,
    pub temp_blks_written: i64,
    pub shared_blk_read_time: Duration,
    pub shared_blk_write_time: Duration,
    pub local_blk_read_time: Duration,
    pub local_blk_write_time: Duration,
    pub temp_blk_read_time: Duration,
    pub temp_blk_write_time: Duration,
}

/// WAL a statement wrote (`WalUsage`): records, full page images, bytes,
/// and times the WAL buffers were full.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalUsage {
    pub wal_records: i64,
    pub wal_fpi: i64,
    pub wal_bytes: u64,
    pub wal_buffers_full: i64,
}

/// A statement the executor runs (`QueryDesc`).
pub trait QueryDesc {
    /// `sourceText`.
    fn source_text(&self) -> &str;
    /// 0 for a top-level statement.
    fn nesting_level(&self) -> u32;
    /// What the executor measured: every hook's request.
    fn instrument_options(&self) -> InstrumentOptions;
    /// Time from `ExecutorStart` to `ExecutorEnd` (`query_instr->total`;
    /// zero before the end).
    fn total_time(&self) -> Duration;
    /// `plannedstmt->queryId` (0: not computed).
    fn query_id(&self) -> i64 {
        0
    }
    /// `plannedstmt->stmt_location`, `stmt_len` in [`QueryDesc::source_text`].
    fn stmt_location(&self) -> (i32, i32) {
        (-1, 0)
    }
    /// `es_total_processed` (after the end).
    fn rows_processed(&self) -> u64 {
        0
    }
    /// The blocks it used from `ExecutorStart` to `ExecutorEnd`
    /// (`query_instr->bufusage`; after the end).
    fn buffer_usage(&self) -> BufferUsage {
        BufferUsage::default()
    }
    /// The WAL it wrote (`query_instr->walusage`; after the end).
    fn wal_usage(&self) -> WalUsage {
        WalUsage::default()
    }
    /// Parallel workers it planned and launched
    /// (`es_parallel_workers_to_launch`, `es_parallel_workers_launched`).
    fn parallel_workers(&self) -> (i64, i64) {
        (0, 0)
    }
    /// The plan came from a prepared statement's cache
    /// (`PlannedStmtOrigin`): `Some(true)` generic, `Some(false)` custom.
    fn cached_plan(&self) -> Option<bool> {
        None
    }
    /// A new `ExplainState` for the statement's plan with `opts`.
    fn explain(&self, opts: &ExplainOptions) -> Box<dyn ExplainPrint + '_>;
}

/// `ExecutorStart_hook` and `ExecutorEnd_hook`.
pub trait ExecutorHook: Send + Sync {
    /// Before the statement runs: `Some` to watch it (`end` is called),
    /// with what to measure.
    fn start(&self, cx: &dyn Cx, q: &dyn QueryDesc) -> Result<Option<InstrumentOptions>>;
    /// After it ran (only if `start` watched it).
    fn end(&self, cx: &dyn Cx, q: &dyn QueryDesc) -> Result<()>;
}

// --- planner ---

/// `PGS_*` (pathnodes.h): a relation's path-generation strategies
/// (`pgs_mask`). A planner hook clears bits; paths of a cleared strategy
/// count a disabled node (as with `enable_*`), so the planner avoids them
/// when it can. `CONSIDER_NONPARTIAL` cleared: only partial paths (below
/// a Gather) are enabled.
pub mod pgs {
    pub const SEQSCAN: u64 = 0x1;
    pub const INDEXSCAN: u64 = 0x2;
    pub const INDEXONLYSCAN: u64 = 0x4;
    pub const BITMAPSCAN: u64 = 0x8;
    pub const TIDSCAN: u64 = 0x10;
    pub const FOREIGNJOIN: u64 = 0x20;
    pub const MERGEJOIN_PLAIN: u64 = 0x40;
    pub const MERGEJOIN_MATERIALIZE: u64 = 0x80;
    pub const NESTLOOP_PLAIN: u64 = 0x100;
    pub const NESTLOOP_MATERIALIZE: u64 = 0x200;
    pub const NESTLOOP_MEMOIZE: u64 = 0x400;
    pub const HASHJOIN: u64 = 0x800;
    pub const APPEND: u64 = 0x1000;
    pub const MERGE_APPEND: u64 = 0x2000;
    pub const GATHER: u64 = 0x4000;
    pub const GATHER_MERGE: u64 = 0x8000;
    pub const CONSIDER_INDEXONLY: u64 = 0x10000;
    pub const CONSIDER_PARTITIONWISE: u64 = 0x20000;
    pub const CONSIDER_NONPARTIAL: u64 = 0x40000;
    pub const SCAN_ANY: u64 = SEQSCAN | INDEXSCAN | INDEXONLYSCAN | BITMAPSCAN | TIDSCAN;
    pub const MERGEJOIN_ANY: u64 = MERGEJOIN_PLAIN | MERGEJOIN_MATERIALIZE;
    pub const NESTLOOP_ANY: u64 = NESTLOOP_PLAIN | NESTLOOP_MATERIALIZE | NESTLOOP_MEMOIZE;
    pub const JOIN_ANY: u64 = FOREIGNJOIN | MERGEJOIN_ANY | NESTLOOP_ANY | HASHJOIN;
    /// Every strategy (no restriction).
    pub const ALL: u64 = 0x7ffff;
}

/// An index of a table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelIndex {
    pub oid: Oid,
    pub nspname: String,
    pub relname: String,
}

/// A range table entry of a query level as planner hooks see it.
#[derive(Clone, Debug, PartialEq)]
pub struct LevelRte {
    pub kind: RteKind,
    /// The alias, else `eref`'s name (`None`: an unnamed join).
    pub name: Option<String>,
    /// A relation's table (0: none), its name and schema
    /// (`get_namespace_name_or_temp`).
    pub relid: Oid,
    pub relname: String,
    pub nspname: String,
    /// An inheritance parent the planner expands (`inh`, with children).
    pub inh: bool,
    /// An inheritance child or partition (`AppendRelInfo`): its parent's
    /// range table index.
    pub parent: Option<usize>,
    /// A partitioned table that is itself a partition, expanded.
    pub mid: bool,
    /// The table's ancestors by partitioning, nearest first
    /// (`get_partition_ancestors`).
    pub ancestors: Vec<Oid>,
    /// The table's indexes (`RelOptInfo.indexlist`).
    pub indexes: Vec<RelIndex>,
}

/// A query level (`PlannerInfo`) as planner hooks see it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueryLevel {
    /// `plan_name` (`None`: the statement's own level).
    pub plan_name: Option<String>,
    /// `alternative_plan_name`: levels sharing one are alternatives for
    /// the same work (an EXISTS and its hashed form, MIN/MAX InitPlans);
    /// its own plan name otherwise.
    pub alternative: Option<String>,
    /// The range table (index `i` is RTI `i + 1`).
    pub rtable: Vec<LevelRte>,
}

impl QueryLevel {
    /// Entry `rti` (1-based).
    pub fn rte(&self, rti: usize) -> Option<&LevelRte> {
        self.rtable.get(rti.checked_sub(1)?)
    }
}

/// A node of a finished plan as planner hooks see it, with the children
/// at its query level (a join's: outer, inner).
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// Set by the server; what [`Planning::disabled_nodes`] reports.
    pub id: usize,
    pub tag: NodeTag,
    /// A scan's range table index in its level (0: none).
    pub scanrelid: usize,
    /// The table a scan reads (0: none).
    pub relid: Oid,
    /// An index scan's index.
    pub index: Option<RelIndex>,
    pub parallel_aware: bool,
    pub jointype: Option<JoinType>,
    /// A Gather's `single_copy` (`debug_parallel_query`'s).
    pub single_copy: bool,
    /// A Result replacing a scan or join proven empty (a dummy path): the
    /// relations it replaces (`RESULT_TYPE_SCAN`/`_JOIN`).
    pub dummy: Option<Vec<usize>>,
    /// A Result replacing an empty set operation (`RESULT_TYPE_UPPER`).
    pub upper: bool,
    /// An Append's (MergeAppend's) appendrel parent (0: none).
    pub apprelid: usize,
    /// A partitionwise join's Append: the relations it joins.
    pub joinrelids: Vec<usize>,
    /// A Parallel Append's `first_partial_plan`.
    pub first_partial_plan: Option<usize>,
    /// An Agg's split is `AGGSPLIT_SIMPLE`.
    pub simple_agg: bool,
    /// A SubqueryScan's subquery level (`None`: a set operation's input,
    /// this level).
    pub subquery_level: Option<usize>,
    pub children: Vec<Plan>,
}

impl Plan {
    /// A node with no details.
    pub fn new(tag: NodeTag) -> Plan {
        Plan {
            id: 0,
            tag,
            scanrelid: 0,
            relid: 0,
            index: None,
            parallel_aware: false,
            jointype: None,
            single_copy: false,
            dummy: None,
            upper: false,
            apprelid: 0,
            joinrelids: Vec::new(),
            first_partial_plan: None,
            simple_agg: false,
            subquery_level: None,
            children: Vec::new(),
        }
    }
}

/// A finished plan with the query levels its relations belong to.
#[derive(Clone, Debug, PartialEq)]
pub struct PlanTree {
    pub levels: Vec<QueryLevel>,
    /// The statement's own level (`None`: still being planned; the tree
    /// is a finished subquery's).
    pub top: Option<usize>,
    pub plan: Plan,
    /// `plan`'s level.
    pub level: usize,
    /// The SubPlans' plans and levels, by plan id.
    pub subplans: Vec<(Plan, usize)>,
}

/// What a planner hook leaves a base relation (`build_simple_rel_hook`,
/// `set_rel_pathlist_hook`).
#[derive(Clone, Debug, PartialEq)]
pub struct RelStrategy {
    /// Its `pgs_mask` (scan, Gather and Append strategies).
    pub pgs_mask: u64,
    /// Indexes whose paths are disabled (`IndexOptInfo.disabled`).
    pub disabled_indexes: Vec<Oid>,
    /// Drop its partial paths.
    pub discard_partial_paths: bool,
}

impl Default for RelStrategy {
    fn default() -> Self {
        RelStrategy {
            pgs_mask: pgs::ALL,
            disabled_indexes: Vec::new(),
            discard_partial_paths: false,
        }
    }
}

/// The statement a planning is for (`planner_setup_hook`'s arguments).
#[derive(Clone, Debug)]
pub struct PlannerSetup<'a> {
    /// The client's statement text.
    pub query_string: &'a str,
    /// `Query.queryId` (0: not computed, `compute_query_id = off`).
    pub query_id: i64,
    /// Planned for an EXPLAIN (`es` is set): not for a prepared statement
    /// EXPLAIN EXECUTE runs.
    pub explain: bool,
}

/// `planner_setup_hook`: starts a [`Planning`] per statement planned.
pub trait PlannerHook: Send + Sync {
    /// `None`: nothing to do for this statement.
    fn setup(&self, cx: &dyn Cx, s: &PlannerSetup) -> Result<Option<Box<dyn Planning>>>;
}

/// A planner hook's state for one planning (`PlannerGlobal`'s extension
/// state), called back as the planner builds relations and paths, and
/// kept with the plan ([`PlannedStmt::extension_state`]). Range table
/// indexes are into `level`. Each callback defaults to restricting
/// nothing; the server ANDs the masks of all hooks.
pub trait Planning: Any {
    /// `build_simple_rel_hook`: base relation `rti`.
    fn base_rel(&self, _level: &QueryLevel, _rti: usize) -> RelStrategy {
        RelStrategy::default()
    }
    /// `joinrel_setup_hook`: the join relation of `relids` (an
    /// inheritance child join's: the children's); its `pgs_mask` (Gather,
    /// Append and join strategies: [`pgs::JOIN_ANY`] cleared forces a
    /// partitionwise join, `APPEND`/`MERGE_APPEND` cleared forbids it).
    fn join_rel(&self, _level: &QueryLevel, _relids: &[usize]) -> u64 {
        pgs::ALL
    }
    /// `join_path_setup_hook`: paths joining `outer` and `inner` with
    /// `jointype`; the join strategies left.
    fn join_path(
        &self,
        _level: &QueryLevel,
        _outer: &[usize],
        _inner: &[usize],
        _jointype: JoinType,
    ) -> u64 {
        pgs::ALL
    }
    /// The nodes of `tree.plan` (ids) whose paths this planning disabled:
    /// the server's plans don't carry `disabled_nodes`, so EXPLAIN's
    /// `Disabled: true` and the choice between alternative SubPlans ask.
    fn disabled_nodes(&self, _tree: &PlanTree) -> Vec<usize> {
        Vec::new()
    }
}

// --- helpers ---

/// `quote_identifier` (ruleutils.c).
pub fn quote_identifier(s: &str) -> String {
    String::from_utf8_lossy(&types::quote_identifier(s.as_bytes())).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nop;
    impl ExplainHook for Nop {}
    static NOP: Nop = Nop;
    static G: GucDef = GucDef {
        name: "demo.x",
        short_desc: "x",
        long_desc: None,
        context: GucContext::Userset,
        unit: GucUnit::None,
        flags: 0,
        kind: GucKind::Bool { boot: false },
    };

    #[test]
    fn hooks_of_a_library() {
        let lib = crate::Library {
            name: "demo",
            register: |r| {
                r.guc(&G);
                r.reserve_guc_prefix("demo");
                r.explain_hook(&NOP);
                r.explain_option("opt");
            },
        };
        let libs = crate::Libraries::new([lib]);
        let (_, h) = libs.hooks("demo").unwrap();
        assert_eq!(h.gucs[0].name, "demo.x");
        assert_eq!(h.reserved_prefixes, ["demo"]);
        assert_eq!(h.explain.len(), 1);
        let c = GucCheck::new(&h.explain_options);
        assert!(c.check_explain_option("opt", None).is_ok());
        let s = |v: &str| OptionValue::Str(v.into());
        assert!(c.check_explain_option("opt", Some(&s("ON"))).is_ok());
        assert!(
            c.check_explain_option("opt", Some(&OptionValue::Int(2)))
                .is_err()
        );
        assert!(c.check_explain_option("other", None).is_err());
    }
}
