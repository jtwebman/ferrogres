//! Configuration parameters (GUCs), matching
//! `src/backend/utils/misc/guc.c`, `guc_funcs.c` and `guc-file.l`.
//!
//! [`DEFS`] is the built-in parameter table, generated at build time from
//! `guc_parameters.dat`; it is immutable and shared by everyone. All mutable
//! state lives in a [`Guc`]: the postmaster builds one at startup (boot
//! values, command line, config files), puts it behind an `Arc`, and each
//! session starts from a clone of it — the same thing `fork` gives upstream.
//!
//! Errors use upstream's exact msgids and SQLSTATEs. Reports below ERROR
//! (config-file problems are LOG, per-database settings WARNING, NOTICEs from
//! name truncation) go to [`Guc::take_messages`].

mod file;
mod hooks;
pub mod syncrep;
mod value;

pub use file::{
    ConfigItem, FileSetting, absolute_location, deescape_quoted_string, parse_config_file,
};
pub use hooks::{HookErr, parse_strtou64, split_guc_list, split_identifier_string};
pub use value::{parse_int, parse_real, unit_name};

use errors::{Msg, PgError, Severity, args, error, sqlstate};
use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::path::PathBuf;
use std::sync::Arc;

pub const GUC_LIST_INPUT: u32 = 0x000001;
pub const GUC_LIST_QUOTE: u32 = 0x000002;
pub const GUC_NO_SHOW_ALL: u32 = 0x000004;
pub const GUC_NO_RESET: u32 = 0x000008;
pub const GUC_NO_RESET_ALL: u32 = 0x000010;
pub const GUC_EXPLAIN: u32 = 0x000020;
pub const GUC_REPORT: u32 = 0x000040;
pub const GUC_NOT_IN_SAMPLE: u32 = 0x000080;
pub const GUC_DISALLOW_IN_FILE: u32 = 0x000100;
pub const GUC_CUSTOM_PLACEHOLDER: u32 = 0x000200;
pub const GUC_SUPERUSER_ONLY: u32 = 0x000400;
pub const GUC_IS_NAME: u32 = 0x000800;
pub const GUC_NOT_WHILE_SEC_REST: u32 = 0x001000;
pub const GUC_DISALLOW_IN_AUTO_FILE: u32 = 0x002000;
pub const GUC_RUNTIME_COMPUTED: u32 = 0x004000;
pub const GUC_ALLOW_IN_PARALLEL: u32 = 0x008000;
pub const GUC_UNIT_KB: u32 = 0x01000000;
pub const GUC_UNIT_BLOCKS: u32 = 0x02000000;
pub const GUC_UNIT_XBLOCKS: u32 = 0x03000000;
pub const GUC_UNIT_MB: u32 = 0x04000000;
pub const GUC_UNIT_BYTE: u32 = 0x05000000;
pub const GUC_UNIT_MEMORY: u32 = 0x0F000000;
pub const GUC_UNIT_MS: u32 = 0x10000000;
pub const GUC_UNIT_S: u32 = 0x20000000;
pub const GUC_UNIT_MIN: u32 = 0x30000000;
pub const GUC_UNIT_TIME: u32 = 0x70000000;
pub const GUC_UNIT: u32 = GUC_UNIT_MEMORY | GUC_UNIT_TIME;

/// `GucContext`: when a parameter may be set. Ordered like upstream.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Context {
    Internal,
    Postmaster,
    Sighup,
    SuBackend,
    Backend,
    Suset,
    Userset,
}

impl Context {
    /// `GucContext_Names` (pg_settings.context).
    pub fn name(self) -> &'static str {
        [
            "internal",
            "postmaster",
            "sighup",
            "superuser-backend",
            "backend",
            "superuser",
            "user",
        ][self as usize]
    }
}

/// `GucSource`: where the current value came from; a value only replaces
/// one from the same or a lower source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Default,
    DynamicDefault,
    EnvVar,
    File,
    Argv,
    Global,
    Database,
    User,
    DatabaseUser,
    Client,
    Override,
    Interactive,
    Test,
    Session,
}

impl Source {
    /// `GucSource_Names` (pg_settings.source).
    pub fn name(self) -> &'static str {
        [
            "default",
            "default",
            "environment variable",
            "configuration file",
            "command line",
            "global",
            "database",
            "user",
            "database user",
            "client",
            "override",
            "interactive",
            "test",
            "session",
        ][self as usize]
    }
}

/// `GucAction`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Regular SET.
    Set,
    /// SET LOCAL.
    Local,
    /// Function SET clause, or a temporary assignment.
    Save,
}

/// One enum option (`config_enum_entry`). `val` is the index of the first
/// option with the same C value, so aliases share it.
#[derive(Clone, Debug)]
pub struct EnumOpt {
    pub name: &'static str,
    pub val: u16,
    pub hidden: bool,
}

#[derive(Debug)]
pub enum Kind {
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
    Str {
        boot: Option<&'static str>,
    },
    Enum {
        boot: u16,
        /// Borrowed for built-ins, owned for an extension's.
        options: Cow<'static, [EnumOpt]>,
    },
}

/// A parameter definition (`config_generic`'s static part).
#[derive(Debug)]
pub struct Def {
    pub name: &'static str,
    pub context: Context,
    pub flags: u32,
    pub short_desc: &'static str,
    pub long_desc: Option<&'static str>,
    /// The `config_group_names` entry (`pg_settings.category`).
    pub group: &'static str,
    pub kind: Kind,
}

include!(concat!(env!("OUT_DIR"), "/tables.rs"));

/// The definition used for custom `prefix.name` placeholders.
static PLACEHOLDER: Def = Def {
    name: "",
    context: Context::Userset,
    flags: GUC_NO_SHOW_ALL | GUC_NOT_IN_SAMPLE | GUC_CUSTOM_PLACEHOLDER,
    short_desc: "GUC placeholder variable",
    long_desc: None,
    group: "Customized Options",
    kind: Kind::Str { boot: None },
};

/// A loadable module's parameter (`DefineCustom*Variable`): its
/// definition and check hook.
pub struct CustomDef {
    pub def: Def,
    pub check: Option<CheckHook>,
}

impl std::fmt::Debug for CustomDef {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.def.fmt(f)
    }
}

/// A module parameter's check hook; may canonicalize the value.
pub type CheckHook = Arc<dyn Fn(&Guc, &mut Val) -> Result<(), HookErr> + Send + Sync>;

/// A parameter's definition: a built-in's, or a loaded module's.
#[derive(Clone, Debug)]
pub enum DefRef {
    Static(&'static Def),
    Custom(Arc<CustomDef>),
}

impl std::ops::Deref for DefRef {
    type Target = Def;
    fn deref(&self) -> &Def {
        match self {
            DefRef::Static(d) => d,
            DefRef::Custom(c) => &c.def,
        }
    }
}

/// Obsolete names mapped to current ones (`map_old_guc_names`).
const OLD_NAMES: &[(&str, &str)] = &[
    ("sort_mem", "work_mem"),
    ("vacuum_mem", "maintenance_work_mem"),
    ("ssl_ecdh_curve", "ssl_groups"),
];

/// `convert_GUC_name_for_parameter_acl`: the `pg_parameter_acl.parname`
/// spelling (obsolete names mapped, ASCII lower-cased).
pub fn name_for_parameter_acl(name: &str) -> String {
    let name = OLD_NAMES
        .iter()
        .find(|(old, _)| old.eq_ignore_ascii_case(name))
        .map_or(name, |(_, new)| new);
    name.to_ascii_lowercase()
}

/// A parameter value.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Bool(bool),
    Int(i32),
    Real(f64),
    /// `None` is C's NULL (placeholders and a few boot values).
    Str(Option<String>),
    /// Index into the definition's options (see [`EnumOpt::val`]).
    Enum(u16),
}

/// What `set_config_option` did (upstream's +1 / -1 / 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetResult {
    Applied,
    /// Valid, but not applied (lower-priority source, or a check only).
    NotApplied,
    /// Invalid, reported below ERROR (see [`Guc::take_messages`]).
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum StackState {
    Save,
    Set,
    Local,
    SetLocal,
}

/// `GucStack`.
#[derive(Clone, Debug)]
struct Stack {
    nest_level: u32,
    state: StackState,
    prior: Val,
    source: Source,
    scontext: Context,
    masked: Val,
    masked_scontext: Context,
}

/// Per-variable state.
#[derive(Clone, Debug)]
struct Var {
    val: Val,
    reset: Val,
    source: Source,
    reset_source: Source,
    scontext: Context,
    reset_scontext: Context,
    stack: Vec<Stack>,
    sourcefile: Option<(String, u32)>,
    pending_restart: bool,
    needs_report: bool,
    last_reported: Option<String>,
    /// Position in upstream's `guc_nondef_list` (0: source is default).
    nondef: u64,
}

/// One session's (or the postmaster's) parameter state.
#[derive(Clone, Debug)]
pub struct Guc {
    vars: Vec<Var>,
    /// Placeholders and module parameters (with their definition),
    /// indexed after `vars`.
    custom: Vec<(String, Var, Option<Arc<CustomDef>>)>,
    /// The libraries loaded into the session (`LOAD`,
    /// `*_preload_libraries`; dfmgr.c's `file_list`): their hooks and
    /// EXPLAIN options are active.
    libraries: Vec<String>,
    nest_level: u32,
    /// Some variable may have a stack entry (stock's `guc_stack_list`
    /// not empty): else ending a level scans nothing.
    stacked: bool,
    reserved_prefixes: Vec<String>,
    /// Variables to report, pushed in order; reported newest first.
    report_list: Vec<usize>,
    reporting: bool,
    messages: Vec<PgError>,
    pub(crate) data_dir: Option<PathBuf>,
    /// A backend (set by [`Guc::start_backend`]), not the postmaster.
    backend: bool,
    /// Last [`Var::nondef`] handed out.
    nondef_seq: u64,
    /// The `share/postgresql` directory (`timezone/`, `timezonesets/`),
    /// once the server has found it; TimeZone and timezone_abbreviations
    /// are only validated against it when set.
    share_dir: Option<PathBuf>,
    tzdb: Option<std::sync::Arc<types::datetime::TzDb>>,
    /// The session's `NLocBuffer` (0 until its local buffers are made),
    /// kept current by the server for temp_buffers' check hook.
    pub nloc_buffer: i32,
    /// What the client socket really has for `tcp_keepalives_idle`, `_interval`,
    /// `_count` and `tcp_user_timeout` (0 on a Unix socket): what SHOW reports
    /// (pqcomm.c pq_getkeepalives*); kept current by the server.
    pub ka_shown: [i32; 4],
    /// `effective_wal_level` is logical (rather than replica) as of the
    /// statement's start, kept current by the server (None: as `wal_level`).
    pub effective_wal_logical: Option<bool>,
    /// Values derived from settings (see [`Guc::memo`]), dropped whenever
    /// a value changes.
    memo: Memo,
}

/// [`Guc::memo`]'s cache; a clone starts empty. Also names the values
/// ([`Guc::changes`]): an id no other values of any `Guc` get (a clone
/// shares it until one of them changes).
struct Memo(
    std::sync::Mutex<Vec<(std::any::TypeId, Box<dyn std::any::Any + Send>)>>,
    u64,
);

fn next_values_id() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Default for Memo {
    fn default() -> Memo {
        Memo(Default::default(), next_values_id())
    }
}

impl Memo {
    fn clear(&mut self) {
        self.0.get_mut().unwrap().clear();
        self.1 = next_values_id();
    }
}

impl Clone for Memo {
    fn clone(&self) -> Memo {
        Memo(Default::default(), self.1)
    }
}

impl std::fmt::Debug for Memo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Memo")
    }
}

/// `guc_name_compare`: ASCII-only case folding.
fn name_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

fn boot_val(def: &Def) -> Val {
    match def.kind {
        Kind::Bool { boot } => Val::Bool(boot),
        Kind::Int { boot, .. } => Val::Int(boot),
        Kind::Real { boot, .. } => Val::Real(boot),
        Kind::Str { boot } => Val::Str(boot.map(str::to_string)),
        Kind::Enum { boot, .. } => Val::Enum(boot),
    }
}

/// Stock's defaults of the two TLS settings whose boot values Ferrogres
/// changes (plan.md "Post-quantum only"); they apply with
/// `ferrogres.allow_classical_crypto`.
fn stock_tls_boot(name: &str, def: &Def) -> Option<Val> {
    match (name, &def.kind) {
        ("ssl_groups", _) => Some(Val::Str(Some("X25519:prime256v1".into()))),
        ("ssl_min_protocol_version", Kind::Enum { options, .. }) => options
            .iter()
            .find(|o| o.name == "TLSv1.2")
            .map(|o| Val::Enum(o.val)),
        _ => None,
    }
}

fn new_var(val: Val) -> Var {
    Var {
        reset: val.clone(),
        val,
        source: Source::Default,
        reset_source: Source::Default,
        scontext: Context::Internal,
        reset_scontext: Context::Internal,
        stack: Vec::new(),
        sourcefile: None,
        pending_restart: false,
        needs_report: false,
        last_reported: None,
        nondef: 0,
    }
}

/// `valid_custom_variable_name`: two or more identifiers separated by dots.
pub fn valid_custom_name(name: &str) -> bool {
    let mut saw_sep = false;
    let mut start = true;
    for c in name.bytes() {
        if c == b'.' {
            if start {
                return false;
            }
            saw_sep = true;
            start = true;
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            start = false;
        } else if !start && (c.is_ascii_digit() || c == b'$') {
        } else {
            return false;
        }
    }
    !start && saw_sep
}

fn enum_name(def: &Def, v: u16) -> &'static str {
    match &def.kind {
        Kind::Enum { options, .. } => options[v as usize].name,
        _ => unreachable!(),
    }
}

/// `config_enum_get_options` as the HINT for a bad enum value.
fn enum_hint(options: &[EnumOpt]) -> String {
    let names: Vec<&str> = options
        .iter()
        .filter(|o| !o.hidden)
        .map(|o| o.name)
        .collect();
    format!("Available values: {}.", names.join(", "))
}

/// `truncate_identifier`: at most NAMEDATALEN-1 bytes of database encoding `enc`.
pub(crate) fn truncate_identifier(s: &mut String, enc: &str) -> bool {
    let n = types::mb::clip_stored(s, 63, enc).0.len();
    if n == s.len() {
        return false;
    }
    s.truncate(n);
    true
}

impl Default for Guc {
    fn default() -> Self {
        Self::new()
    }
}

impl Guc {
    /// The boot value of parameter `id`: with `ferrogres.allow_classical_crypto`
    /// the TLS settings' stock defaults, else ours (DEVIATIONS.md).
    fn boot_of(&self, id: usize, def: &Def) -> Val {
        if id < DEFS.len()
            && matches!(def.name, "ssl_groups" | "ssl_min_protocol_version")
            && self.bool("ferrogres.allow_classical_crypto")
            && let Some(v) = stock_tls_boot(def.name, def)
        {
            return v;
        }
        boot_val(def)
    }

    /// `InitializeGUCOptions`: every parameter at its boot value, plus the
    /// transaction-mode overrides.
    pub fn new() -> Guc {
        let mut g = Guc {
            vars: DEFS.iter().map(|d| new_var(boot_val(d))).collect(),
            custom: Vec::new(),
            libraries: Vec::new(),
            nest_level: 0,
            stacked: false,
            reserved_prefixes: Vec::new(),
            report_list: Vec::new(),
            reporting: false,
            messages: Vec::new(),
            data_dir: None,
            backend: false,
            nondef_seq: 0,
            share_dir: None,
            tzdb: None,
            nloc_buffer: 0,
            ka_shown: [0; 4],
            effective_wal_logical: None,
            memo: Memo::default(),
        };
        for (n, v) in [
            ("transaction_isolation", "read committed"),
            ("transaction_read_only", "no"),
            ("transaction_deferrable", "no"),
        ] {
            g.set_internal(n, v, Context::Postmaster, Source::Override);
        }
        // ponytail: upstream derives this from the stack rlimit
        // (InitializeGUCOptionsFromEnvironment); 2MB is what an 8MB main
        // thread stack gives. Connection threads need >= 2MB + slop stacks.
        g.set_internal(
            "max_stack_depth",
            "2048",
            Context::Postmaster,
            Source::DynamicDefault,
        );
        g
    }

    /// Where the time zone files are (`PGSHAREDIR`); clones of this
    /// `Guc` share the zone cache.
    pub fn set_share_dir(&mut self, dir: PathBuf) {
        self.memo.clear();
        self.tzdb = Some(std::sync::Arc::new(types::datetime::TzDb::new(
            dir.join("timezone"),
        )));
        self.share_dir = Some(dir);
    }

    pub fn tzdb(&self) -> Option<&std::sync::Arc<types::datetime::TzDb>> {
        self.tzdb.as_ref()
    }

    pub fn share_dir(&self) -> Option<&std::path::Path> {
        self.share_dir.as_deref()
    }

    /// The environment part of `InitializeGUCOptionsFromEnvironment`
    /// (`PGPORT`, `PGDATESTYLE`, `PGCLIENTENCODING`).
    pub fn apply_environment(&mut self, getenv: impl Fn(&str) -> Option<String>) {
        for (var, guc) in [
            ("PGPORT", "port"),
            ("PGDATESTYLE", "datestyle"),
            ("PGCLIENTENCODING", "client_encoding"),
        ] {
            if let Some(v) = getenv(var) {
                self.set_internal(guc, &v, Context::Postmaster, Source::EnvVar);
            }
        }
    }

    /// `SetConfigOption`: errors below ERROR go to the messages.
    pub(crate) fn set_internal(&mut self, name: &str, value: &str, ctx: Context, src: Source) {
        if let Err(e) = self.set(name, Some(value), ctx, src, Action::Set) {
            self.messages.push(e);
        }
    }

    fn def(&self, id: usize) -> DefRef {
        match DEFS.get(id) {
            Some(d) => DefRef::Static(d),
            None => match &self.custom[id - DEFS.len()].2 {
                Some(c) => DefRef::Custom(c.clone()),
                None => DefRef::Static(&PLACEHOLDER),
            },
        }
    }

    fn name(&self, id: usize) -> &str {
        match DEFS.get(id) {
            Some(d) => d.name,
            None => &self.custom[id - DEFS.len()].0,
        }
    }

    fn var(&self, id: usize) -> &Var {
        match self.vars.get(id) {
            Some(v) => v,
            None => &self.custom[id - DEFS.len()].1,
        }
    }

    fn var_mut(&mut self, id: usize) -> &mut Var {
        let n = self.vars.len();
        match self.vars.get_mut(id) {
            Some(v) => v,
            None => &mut self.custom[id - n].1,
        }
    }

    /// Index of a built-in or placeholder parameter, by case-insensitive
    /// name or obsolete alias.
    fn lookup(&self, name: &str) -> Option<usize> {
        // exact spelling first, hashed (sessions look up dozens of names
        // per statement); DEFS is sorted case-folded, so a miss here
        // proves nothing
        if let Some(&i) = exact_names().get(name) {
            return Some(i);
        }
        if let Ok(i) = DEFS.binary_search_by(|d| name_cmp(d.name, name)) {
            return Some(i);
        }
        if let Some(i) = self
            .custom
            .iter()
            .position(|(n, ..)| n.eq_ignore_ascii_case(name))
        {
            return Some(DEFS.len() + i);
        }
        OLD_NAMES
            .iter()
            .find(|(old, _)| old.eq_ignore_ascii_case(name))
            .and_then(|(_, new)| self.lookup(new))
    }

    /// Report `e` at `elevel`: ERROR and up are returned, lower levels
    /// are queued as messages.
    fn ereport(&mut self, elevel: Severity, mut e: PgError) -> Result<(), PgError> {
        e.severity = elevel;
        if elevel >= Severity::Error {
            Err(e)
        } else {
            self.messages.push(e);
            Ok(())
        }
    }

    /// `assignable_custom_variable_name`, reporting at `elevel`.
    fn assignable_custom_name(
        &mut self,
        name: &str,
        skip_errors: bool,
        elevel: Severity,
    ) -> Result<bool, PgError> {
        let Some(dot) = name.find('.') else {
            if !skip_errors {
                let e = error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "unrecognized configuration parameter \"%s\"", name
                );
                self.ereport(elevel, e)?;
            }
            return Ok(false);
        };
        if !valid_custom_name(name) {
            if !skip_errors {
                let e = error!(
                    sqlstate::INVALID_NAME,
                    "invalid configuration parameter name \"%s\"", name
                )
                .detail(
                    "Custom parameter names must be two or more simple identifiers separated by dots.",
                    vec![],
                );
                self.ereport(elevel, e)?;
            }
            return Ok(false);
        }
        if let Some(p) = self.reserved_prefixes.iter().find(|p| **p == name[..dot]) {
            if !skip_errors {
                let e = error!(
                    sqlstate::INVALID_NAME,
                    "invalid configuration parameter name \"%s\"", name
                )
                .detail("\"%s\" is a reserved prefix.", args![p]);
                self.ereport(elevel, e)?;
            }
            return Ok(false);
        }
        Ok(true)
    }

    /// `check_GUC_name_for_parameter_acl`: a known parameter or a valid
    /// custom name.
    pub fn check_name_for_parameter_acl(&mut self, name: &str) -> Result<(), PgError> {
        if self.lookup(name).is_none() {
            self.assignable_custom_name(name, false, Severity::Error)?;
        }
        Ok(())
    }

    /// `find_option`.
    fn find_option(
        &mut self,
        name: &str,
        create_placeholders: bool,
        skip_errors: bool,
        elevel: Severity,
    ) -> Result<Option<usize>, PgError> {
        if let Some(id) = self.lookup(name) {
            return Ok(Some(id));
        }
        if create_placeholders {
            if self.assignable_custom_name(name, skip_errors, elevel)? {
                self.custom
                    .push((name.to_string(), new_var(Val::Str(None)), None));
                return Ok(Some(DEFS.len() + self.custom.len() - 1));
            }
            return Ok(None);
        }
        if !skip_errors {
            let e = error!(
                sqlstate::UNDEFINED_OBJECT,
                "unrecognized configuration parameter \"%s\"", name
            );
            self.ereport(elevel, e)?;
        }
        Ok(None)
    }

    /// `MarkGUCPrefixReserved`: drop placeholders under `prefix` (with a
    /// WARNING each) and refuse new ones.
    pub fn mark_prefix_reserved(&mut self, prefix: &str) {
        let mut kept = Vec::new();
        for (n, v, d) in std::mem::take(&mut self.custom) {
            if d.is_none()
                && n.len() > prefix.len()
                && n.starts_with(prefix)
                && n.as_bytes()[prefix.len()] == b'.'
            {
                self.messages.push(
                    errors::report!(
                        Warning,
                        sqlstate::INVALID_NAME,
                        "invalid configuration parameter name \"%s\", removing it",
                        n.as_str()
                    )
                    .detail("\"%s\" is now a reserved prefix.", args![prefix]),
                );
            } else {
                kept.push((n, v, d));
            }
        }
        // Placeholder ids shift; nothing may hold one across this call.
        self.report_list.retain(|&i| i < DEFS.len());
        self.custom = kept;
        self.reserved_prefixes.push(prefix.to_string());
    }

    /// `DefineCustom*Variable` (`define_custom_variable`): a placeholder
    /// of the same name gives the parameter its value, if valid (else a
    /// WARNING and the boot value).
    // ponytail: only the placeholder's current value is reapplied, not its
    // reset value or SET LOCAL stack.
    pub fn define_custom(&mut self, cd: CustomDef) {
        let cd = Arc::new(cd);
        let name = cd.def.name;
        let var = new_var(boot_val(&cd.def));
        let Some(i) = self
            .custom
            .iter()
            .position(|(n, ..)| n.eq_ignore_ascii_case(name))
        else {
            self.custom.push((name.to_string(), var, Some(cd)));
            return;
        };
        if self.custom[i].2.is_some() {
            return;
        }
        let postmaster = cd.def.context == Context::Postmaster;
        let (_, old, _) = std::mem::replace(&mut self.custom[i], (name.to_string(), var, Some(cd)));
        if let (Val::Str(Some(v)), true) = (&old.val, old.source != Source::Default) {
            // A session inherits the postmaster's values (stock: fork, or
            // read_nondefault_variables at PGC_POSTMASTER): a placeholder a
            // reload touched (PGC_SIGHUP) still sets a postmaster parameter.
            let ctx = match (postmaster, old.scontext) {
                (true, Context::Sighup) => Context::Postmaster,
                (_, c) => c,
            };
            let r = self.set_ext(
                name,
                Some(v),
                ctx,
                old.source,
                Action::Set,
                true,
                Some(Severity::Warning),
                false,
            );
            if let Err(e) = r {
                self.messages.push(e);
            }
        }
    }

    /// Record `lib` as loaded (dfmgr.c `internal_load_library`); false if
    /// it already was.
    pub fn mark_loaded(&mut self, lib: &str) -> bool {
        if self.is_loaded(lib) {
            return false;
        }
        self.libraries.push(lib.to_string());
        true
    }

    /// The libraries loaded into the session, in load order.
    pub fn loaded_libraries(&self) -> &[String] {
        &self.libraries
    }

    /// Whether `lib` is loaded into the session.
    pub fn is_loaded(&self, lib: &str) -> bool {
        self.libraries.iter().any(|l| l == lib)
    }

    /// `parse_and_validate_value`, including the check hook. `Ok(None)` means
    /// the error was reported below ERROR.
    fn parse_and_validate(
        &mut self,
        id: usize,
        value: &str,
        source: Source,
        elevel: Severity,
    ) -> Result<Option<Val>, PgError> {
        let def = self.def(id);
        let name = self.name(id).to_string();
        let invalid = |hint: Option<&'static str>| {
            let e = error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid value for parameter \"%s\": \"%s\"",
                name.as_str(),
                value
            );
            match hint {
                Some(h) => e.hint(h, vec![]),
                None => e,
            }
        };
        let unit = value::unit_name(def.flags);
        let (unitspace, unit) = match unit {
            Some(u) => (" ", u),
            None => ("", ""),
        };
        let mut v = match &def.kind {
            Kind::Bool { .. } => match types::parse_bool(value) {
                Some(b) => Val::Bool(b),
                None => {
                    let e = error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "parameter \"%s\" requires a Boolean value",
                        name.as_str()
                    );
                    self.ereport(elevel, e)?;
                    return Ok(None);
                }
            },
            &Kind::Int { min, max, .. } => match value::parse_int(value, def.flags) {
                Err(h) => {
                    self.ereport(elevel, invalid(h))?;
                    return Ok(None);
                }
                Ok(n) if n < min || n > max => {
                    let e = error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "%d%s%s is outside the valid range for parameter \"%s\" (%d%s%s .. %d%s%s)",
                        n,
                        unitspace,
                        unit,
                        name.as_str(),
                        min,
                        unitspace,
                        unit,
                        max,
                        unitspace,
                        unit
                    );
                    self.ereport(elevel, e)?;
                    return Ok(None);
                }
                Ok(n) => Val::Int(n),
            },
            &Kind::Real { min, max, .. } => match value::parse_real(value, def.flags) {
                Err(h) => {
                    self.ereport(elevel, invalid(h))?;
                    return Ok(None);
                }
                Ok(n) if n < min || n > max => {
                    let e = error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "%g%s%s is outside the valid range for parameter \"%s\" (%g%s%s .. %g%s%s)",
                        n,
                        unitspace,
                        unit,
                        name.as_str(),
                        min,
                        unitspace,
                        unit,
                        max,
                        unitspace,
                        unit
                    );
                    self.ereport(elevel, e)?;
                    return Ok(None);
                }
                Ok(n) => Val::Real(n),
            },
            Kind::Str { .. } => {
                let mut s = value.to_string();
                if def.flags & GUC_IS_NAME != 0
                    && truncate_identifier(&mut s, self.str("server_encoding"))
                {
                    self.messages.push(errors::report!(
                        Notice,
                        sqlstate::NAME_TOO_LONG,
                        "identifier \"%s\" will be truncated to \"%s\"",
                        value,
                        s.as_str()
                    ));
                }
                Val::Str(Some(s))
            }
            Kind::Enum { options, .. } => {
                match options.iter().find(|o| o.name.eq_ignore_ascii_case(value)) {
                    Some(o) => Val::Enum(o.val),
                    None => {
                        let e = invalid(None).hint("%s", args![enum_hint(options)]);
                        self.ereport(elevel, e)?;
                        return Ok(None);
                    }
                }
            }
        };
        if !self.call_check_hook(id, &mut v, source, elevel)? {
            return Ok(None);
        }
        Ok(Some(v))
    }

    /// `call_*_check_hook`: run the hook and report its failure.
    fn call_check_hook(
        &mut self,
        id: usize,
        v: &mut Val,
        source: Source,
        elevel: Severity,
    ) -> Result<bool, PgError> {
        let name = self.name(id).to_string();
        let r = match self.custom.get(id.wrapping_sub(DEFS.len())) {
            Some((_, _, Some(cd))) if cd.check.is_some() => (cd.check.as_ref().unwrap())(self, v),
            _ => hooks::check(self, &name, v, source),
        };
        let Err(h) = r else {
            return Ok(true);
        };
        let mut e = match h.msg {
            Some(m) => PgError::new(Severity::Error, h.code, m.id, m.args),
            None => {
                let n = name.as_str();
                match v {
                    Val::Bool(b) => error!(
                        h.code,
                        "invalid value for parameter \"%s\": %d", n, *b as i32
                    ),
                    Val::Int(i) => error!(h.code, "invalid value for parameter \"%s\": %d", n, *i),
                    Val::Real(r) => error!(h.code, "invalid value for parameter \"%s\": %g", n, *r),
                    Val::Str(s) => error!(
                        h.code,
                        "invalid value for parameter \"%s\": \"%s\"",
                        n,
                        s.as_deref().unwrap_or("")
                    ),
                    Val::Enum(x) => error!(
                        h.code,
                        "invalid value for parameter \"%s\": \"%s\"",
                        n,
                        enum_name(&self.def(id), *x)
                    ),
                }
            }
        };
        e.detail = h.detail;
        e.hint = h.hint;
        self.ereport(elevel, e)?;
        Ok(false)
    }

    /// `set_config_option` with `changeVal = true` and the default error
    /// level for `source`: ERROR for interactive sources (returned as `Err`),
    /// WARNING for per-database/user settings and LOG for files and defaults
    /// (queued as messages, with [`SetResult::Failed`]). `value: None` resets
    /// (to the boot value when `source` is [`Source::Default`]).
    pub fn set(
        &mut self,
        name: &str,
        value: Option<&str>,
        context: Context,
        source: Source,
        action: Action,
    ) -> Result<SetResult, PgError> {
        self.set_ext(name, value, context, source, action, true, None, false)
    }

    /// Full `set_config_option`: `change_val = false` only checks;
    /// `elevel` overrides the error level; `is_reload` is for restoring
    /// another process's state.
    #[allow(clippy::too_many_arguments)]
    pub fn set_ext(
        &mut self,
        name: &str,
        value: Option<&str>,
        mut context: Context,
        mut source: Source,
        action: Action,
        mut change_val: bool,
        elevel: Option<Severity>,
        is_reload: bool,
    ) -> Result<SetResult, PgError> {
        let elevel = elevel.unwrap_or(match source {
            Source::Default | Source::File => Severity::Log,
            Source::Global | Source::Database | Source::User | Source::DatabaseUser => {
                Severity::Warning
            }
            _ => Severity::Error,
        });
        let Some(id) = self.find_option(name, true, false, elevel)? else {
            return Ok(SetResult::Failed);
        };
        let def = self.def(id);
        let rname = self.name(id).to_string();
        let cant = |msg: &'static str| {
            PgError::new(
                Severity::Error,
                sqlstate::CANT_CHANGE_RUNTIME_PARAM,
                msg,
                args![rname.as_str()],
            )
        };
        let mut prohibit_value_change = false;
        let denied = || {
            error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to set parameter \"%s\"",
                rname.as_str()
            )
        };
        match def.context {
            Context::Internal if context != Context::Internal => {
                self.ereport(elevel, cant("parameter \"%s\" cannot be changed"))?;
                return Ok(SetResult::Failed);
            }
            Context::Postmaster if context == Context::Sighup => prohibit_value_change = true,
            Context::Postmaster if context != Context::Postmaster => {
                self.ereport(
                    elevel,
                    cant("parameter \"%s\" cannot be changed without restarting the server"),
                )?;
                return Ok(SetResult::Failed);
            }
            Context::Sighup if context != Context::Sighup && context != Context::Postmaster => {
                self.ereport(elevel, cant("parameter \"%s\" cannot be changed now"))?;
                return Ok(SetResult::Failed);
            }
            Context::SuBackend | Context::Backend => {
                // ponytail: pg_parameter_aclcheck needs the catalog, so
                // GRANT SET ON PARAMETER (pg_parameter_acl) isn't consulted
                // and non-superusers are denied.
                if def.context == Context::SuBackend && context == Context::Backend {
                    self.ereport(elevel, denied())?;
                    return Ok(SetResult::Failed);
                }
                if context == Context::Sighup {
                    // A running backend ignores config-file changes to these.
                    if change_val && !is_reload && self.backend {
                        return Ok(SetResult::NotApplied);
                    }
                } else if context != Context::Postmaster
                    && context != Context::Backend
                    && context != Context::SuBackend
                    && source != Source::Client
                {
                    self.ereport(
                        elevel,
                        cant("parameter \"%s\" cannot be set after connection start"),
                    )?;
                    return Ok(SetResult::Failed);
                }
            }
            Context::Suset if context == Context::Userset || context == Context::Backend => {
                self.ereport(elevel, denied())?;
                return Ok(SetResult::Failed);
            }
            _ => {}
        }
        // ponytail: GUC_NOT_WHILE_SEC_REST and parallel-mode checks need the
        // executor's security context; add them with SECURITY DEFINER.
        if def.flags & GUC_NO_RESET != 0 {
            if value.is_none() {
                let e = error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "parameter \"%s\" cannot be reset",
                    rname.as_str()
                );
                self.ereport(elevel, e)?;
                return Ok(SetResult::Failed);
            }
            if action == Action::Save {
                let e = error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "parameter \"%s\" cannot be set locally in functions",
                    rname.as_str()
                );
                self.ereport(elevel, e)?;
                return Ok(SetResult::Failed);
            }
        }

        let make_default = change_val
            && source <= Source::Override
            && (value.is_some() || source == Source::Default);
        if self.var(id).source > source {
            if change_val && !make_default {
                return Ok(SetResult::NotApplied);
            }
            change_val = false;
        }

        let (orig_context, orig_source) = (context, source);
        let newval = if let Some(v) = value {
            match self.parse_and_validate(id, v, source, elevel)? {
                Some(v) => v,
                None => return Ok(SetResult::Failed),
            }
        } else if source == Source::Default {
            let mut v = self.boot_of(id, &def);
            if !self.call_check_hook(id, &mut v, source, elevel)? {
                return Ok(SetResult::Failed);
            }
            v
        } else {
            let var = self.var(id);
            source = var.reset_source;
            context = var.reset_scontext;
            var.reset.clone()
        };

        if prohibit_value_change {
            let var = self.var_mut(id);
            let different = match (&var.val, &newval) {
                (Val::Str(a), Val::Str(b)) => a.is_none() || b.is_none() || a != b,
                (a, b) => a != b,
            };
            if different {
                var.pending_restart = true;
                self.ereport(
                    elevel,
                    cant("parameter \"%s\" cannot be changed without restarting the server"),
                )?;
                return Ok(SetResult::Failed);
            }
            var.pending_restart = false;
            return Ok(SetResult::NotApplied);
        }

        if change_val {
            if !make_default {
                self.push_old_value(id, action);
            }
            let old = self.var(id).source;
            if self.var(id).val != newval {
                self.memo.clear();
            }
            let var = self.var_mut(id);
            var.val = newval.clone();
            var.source = source;
            var.scontext = context;
            self.track_nondef(id, old);
            // SET SESSION AUTHORIZATION also does SET ROLE NONE (RESET ROLE
            // for a reset), with the same lifespan.
            if !is_reload && rname == "session_authorization" {
                self.set_ext(
                    "role",
                    value.map(|_| "none"),
                    orig_context,
                    if orig_source == Source::Override {
                        Source::DynamicDefault
                    } else {
                        orig_source
                    },
                    action,
                    true,
                    Some(elevel),
                    is_reload,
                )?;
            }
        }
        if make_default {
            let var = self.var_mut(id);
            if var.reset_source <= source {
                var.reset = newval.clone();
                var.reset_source = source;
                var.reset_scontext = context;
            }
            for st in var.stack.iter_mut() {
                if st.source <= source {
                    st.prior = newval.clone();
                    st.source = source;
                    st.scontext = context;
                }
            }
        }
        if change_val {
            self.mark_report(id);
            Ok(SetResult::Applied)
        } else {
            Ok(SetResult::NotApplied)
        }
    }

    fn mark_report(&mut self, id: usize) {
        if self.def(id).flags & GUC_REPORT != 0 && !self.var(id).needs_report {
            self.var_mut(id).needs_report = true;
            self.report_list.push(id);
        }
    }

    /// `push_old_value`.
    fn push_old_value(&mut self, id: usize, action: Action) {
        let level = self.nest_level;
        if level == 0 {
            return;
        }
        let var = self.var_mut(id);
        if let Some(st) = var.stack.last_mut().filter(|s| s.nest_level >= level) {
            match action {
                Action::Set => st.state = StackState::Set,
                Action::Local => {
                    if st.state == StackState::Set {
                        st.masked_scontext = var.scontext;
                        st.masked = var.val.clone();
                        st.state = StackState::SetLocal;
                    }
                }
                Action::Save => {}
            }
            return;
        }
        self.stacked = true;
        let var = self.var_mut(id);
        var.stack.push(Stack {
            nest_level: level,
            state: match action {
                Action::Set => StackState::Set,
                Action::Local => StackState::Local,
                Action::Save => StackState::Save,
            },
            prior: var.val.clone(),
            source: var.source,
            scontext: var.scontext,
            masked: var.val.clone(),
            masked_scontext: var.scontext,
        });
    }

    /// `AtStart_GUC`: called at main-transaction start.
    pub fn start_transaction(&mut self) {
        if self.nest_level != 0 {
            self.messages.push(errors::report!(
                Warning,
                sqlstate::INTERNAL_ERROR,
                "GUC nest level = %d at transaction start",
                self.nest_level
            ));
        }
        self.nest_level = 1;
    }

    /// `NewGUCNestLevel`: at subtransaction start, function entry with SET
    /// clauses, etc. Returns the new level for [`Guc::end_nest_level`].
    pub fn new_nest_level(&mut self) -> u32 {
        self.nest_level += 1;
        self.nest_level
    }

    /// Current nest level (1 inside a main transaction).
    pub fn nest_level(&self) -> u32 {
        self.nest_level
    }

    /// `AtEOXact_GUC`: leave nest levels `>= level` (1 = the main
    /// transaction), keeping or undoing their settings.
    pub fn end_nest_level(&mut self, commit: bool, level: u32) {
        if !self.stacked {
            self.nest_level = level.saturating_sub(1);
            return;
        }
        let mut val_changed = false;
        for id in 0..self.vars.len() + self.custom.len() {
            let mut changed = false;
            loop {
                let old = self.var(id).source;
                let var = self.var_mut(id);
                let Some(st) = var.stack.last().cloned() else {
                    break;
                };
                if st.nest_level < level {
                    break;
                }
                let n = var.stack.len();
                let prev_level = (n >= 2).then(|| var.stack[n - 2].nest_level);
                let (mut restore_prior, mut restore_masked) = (false, false);
                if !commit || st.state == StackState::Save {
                    restore_prior = true;
                } else if st.nest_level == 1 {
                    match st.state {
                        StackState::SetLocal => restore_masked = true,
                        StackState::Set => {}
                        _ => restore_prior = true,
                    }
                } else if prev_level.is_none_or(|p| p < st.nest_level - 1) {
                    // Just move this entry down a level.
                    var.stack[n - 1].nest_level -= 1;
                    continue;
                } else {
                    // Merge into the previous entry (see guc README).
                    let prev = &mut var.stack[n - 2];
                    match st.state {
                        StackState::Save => unreachable!(),
                        StackState::Set => prev.state = StackState::Set,
                        StackState::Local => {
                            if prev.state == StackState::Set {
                                prev.masked_scontext = st.scontext;
                                prev.masked = st.prior.clone();
                                prev.state = StackState::SetLocal;
                            }
                        }
                        StackState::SetLocal => {
                            prev.masked_scontext = st.masked_scontext;
                            prev.masked = st.masked.clone();
                            prev.state = StackState::SetLocal;
                        }
                    }
                }
                if restore_prior || restore_masked {
                    let (v, src, ctx) = if restore_masked {
                        (st.masked, Source::Session, st.masked_scontext)
                    } else {
                        (st.prior, st.source, st.scontext)
                    };
                    if var.val != v {
                        var.val = v;
                        val_changed = true;
                        changed = true;
                    }
                    var.source = src;
                    var.scontext = ctx;
                }
                var.stack.pop();
                self.track_nondef(id, old);
            }
            if changed {
                self.mark_report(id);
            }
        }
        if val_changed {
            self.memo.clear();
        }
        self.nest_level = level.saturating_sub(1);
        self.stacked =
            (0..self.vars.len() + self.custom.len()).any(|id| !self.var(id).stack.is_empty());
    }

    /// `set_guc_source`'s list upkeep: remember when a variable leaves its
    /// default source, so RESET ALL can follow upstream's `guc_nondef_list`
    /// order (which decides the order of the ParameterStatus it causes).
    fn track_nondef(&mut self, id: usize, old: Source) {
        let new = self.var(id).source;
        if old == Source::Default && new != Source::Default {
            self.nondef_seq += 1;
            let seq = self.nondef_seq;
            self.var_mut(id).nondef = seq;
        } else if new == Source::Default {
            self.var_mut(id).nondef = 0;
        }
    }

    /// `ResetAllOptions` (RESET ALL), in `guc_nondef_list` order.
    pub fn reset_all(&mut self) {
        let mut ids: Vec<usize> = (0..self.vars.len() + self.custom.len())
            .filter(|&id| self.var(id).nondef != 0)
            .collect();
        ids.sort_by_key(|&id| self.var(id).nondef);
        for id in ids {
            let def = self.def(id);
            if !matches!(def.context, Context::Suset | Context::Userset)
                || def.flags & GUC_NO_RESET_ALL != 0
                || self.var(id).source <= Source::Override
            {
                continue;
            }
            self.push_old_value(id, Action::Set);
            let old = self.var(id).source;
            if self.var(id).val != self.var(id).reset {
                self.memo.clear();
            }
            let var = self.var_mut(id);
            var.val = var.reset.clone();
            var.source = var.reset_source;
            var.scontext = var.reset_scontext;
            self.track_nondef(id, old);
            self.mark_report(id);
        }
    }

    /// `ShowGUCOption`: the value as SHOW prints it (`use_units`), or as
    /// `pg_settings.setting` prints it (raw numbers).
    fn show_option(&self, id: usize, use_units: bool) -> String {
        let def = self.def(id);
        if let Some(s) = hooks::show(self, def.name) {
            return s;
        }
        match &self.var(id).val {
            Val::Int(i) => value::show_int(*i, def.flags, use_units),
            Val::Real(r) => value::show_real(*r, def.flags, use_units),
            v => raw_string(&def, v),
        }
    }

    /// `show_all_settings` (the `pg_settings` view): per parameter, sorted
    /// by name and without GUC_NO_SHOW_ALL ones, the 17 columns of
    /// `GetConfigOptionValues` as text (`None` = NULL). `read_all`: the
    /// caller has the privileges of `pg_read_all_settings` (sees
    /// GUC_SUPERUSER_ONLY parameters and `sourcefile`/`sourceline`).
    pub fn settings(&self, read_all: bool) -> Vec<Vec<Option<String>>> {
        let file_location = read_all;
        let mut ids: Vec<usize> = (0..self.vars.len() + self.custom.len())
            .filter(|&i| self.def(i).flags & GUC_NO_SHOW_ALL == 0 && self.visible(i, read_all))
            .collect();
        ids.sort_by(|&a, &b| name_cmp(self.name(a), self.name(b)));
        let g = |r: f64| errors::fmt_g(r, 6);
        ids.into_iter()
            .map(|i| {
                let def = self.def(i);
                let var = self.var(i);
                let s = |v: &str| Some(v.to_string());
                let (min, max, enumvals) = match &def.kind {
                    Kind::Int { min, max, .. } => (s(&min.to_string()), s(&max.to_string()), None),
                    Kind::Real { min, max, .. } => (s(&g(*min)), s(&g(*max)), None),
                    Kind::Enum { options, .. } => {
                        let names: Vec<&str> = (options.iter())
                            .filter(|o| !o.hidden)
                            .map(|o| o.name)
                            .collect();
                        (None, None, Some(format!("{{\"{}\"}}", names.join("\",\""))))
                    }
                    _ => (None, None, None),
                };
                let boot = self.boot_of(i, &def);
                let raw = |v: &Val| match v {
                    Val::Str(None) => None,
                    v => Some(raw_string(&def, v)),
                };
                let (file, line) = match (&var.sourcefile, var.source) {
                    (Some((f, l)), Source::File) if file_location => (s(f), s(&l.to_string())),
                    _ => (None, None),
                };
                let vartype = match def.kind {
                    Kind::Bool { .. } => "bool",
                    Kind::Int { .. } => "integer",
                    Kind::Real { .. } => "real",
                    Kind::Str { .. } => "string",
                    Kind::Enum { .. } => "enum",
                };
                vec![
                    s(self.name(i)),
                    s(&self.show_option(i, false)),
                    value::unit_name(def.flags).map(str::to_string),
                    s(def.group),
                    s(def.short_desc),
                    def.long_desc.map(str::to_string),
                    s(def.context.name()),
                    s(vartype),
                    s(var.source.name()),
                    min,
                    max,
                    enumvals,
                    raw(&boot),
                    raw(&var.reset),
                    file,
                    line,
                    s(if var.pending_restart { "t" } else { "f" }),
                ]
            })
            .collect()
    }

    /// `ConfigOptionIsVisible` (guc_funcs.c): GUC_SUPERUSER_ONLY parameters
    /// need `pg_read_all_settings` (`read_all`).
    fn visible(&self, id: usize, read_all: bool) -> bool {
        read_all || self.def(id).flags & GUC_SUPERUSER_ONLY == 0
    }

    /// The "permission denied to examine" ERROR of `GetConfigOptionByName`
    /// for a parameter the caller may not see; unknown names pass.
    pub fn check_visible(&self, name: &str, read_all: bool) -> Result<(), PgError> {
        match self.lookup(name) {
            Some(id) if !self.visible(id, read_all) => Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied to examine \"%s\"", name
            )
            .detail(
                "Only roles with privileges of the \"%s\" role may examine this parameter.",
                args!["pg_read_all_settings"],
            )),
            _ => Ok(()),
        }
    }

    /// `GetConfigOptionByName`: SHOW's value and the canonical spelling of
    /// the name. Unknown names are an ERROR. Callers showing it to a user
    /// check [`Guc::check_visible`] first.
    pub fn show(&mut self, name: &str) -> Result<(String, String), PgError> {
        let id = self
            .find_option(name, false, false, Severity::Error)?
            .unwrap();
        Ok((self.name(id).to_string(), self.show_option(id, true)))
    }

    /// Like [`Guc::show`] but `None` for unknown names
    /// (`current_setting(name, true)`).
    pub fn show_opt(&self, name: &str) -> Option<String> {
        self.lookup(name).map(|id| self.show_option(id, true))
    }

    /// SHOW ALL: (name, setting, description), sorted by name, without
    /// GUC_NO_SHOW_ALL parameters and, unless `read_all`, GUC_SUPERUSER_ONLY
    /// ones.
    pub fn show_all(&self, read_all: bool) -> Vec<(&str, String, &'static str)> {
        let mut ids: Vec<usize> = (0..self.vars.len() + self.custom.len())
            .filter(|&i| self.def(i).flags & GUC_NO_SHOW_ALL == 0 && self.visible(i, read_all))
            .collect();
        ids.sort_by(|&a, &b| name_cmp(self.name(a), self.name(b)));
        ids.into_iter()
            .map(|i| {
                (
                    self.name(i),
                    self.show_option(i, true),
                    self.def(i).short_desc,
                )
            })
            .collect()
    }

    /// `get_explain_guc_options`: the GUC_EXPLAIN parameters whose value
    /// differs from the boot value, as (name, SHOW value), by name.
    // ponytail: by name, not stock's most-recently-changed-first order
    pub fn explain_options(&self) -> Vec<(String, String)> {
        let mut ids: Vec<usize> = (0..self.vars.len() + self.custom.len())
            .filter(|&i| {
                let (def, var) = (self.def(i), self.var(i));
                let boot = self.boot_of(i, &def);
                def.flags & GUC_EXPLAIN != 0 && var.source != Source::Default && var.val != boot
            })
            .collect();
        ids.sort_by(|&a, &b| name_cmp(self.name(a), self.name(b)));
        ids.into_iter()
            .map(|i| (self.name(i).to_string(), self.show_option(i, false)))
            .collect()
    }

    /// `GetConfigOption`: the raw value, no units or show hook (`None` if
    /// unknown).
    pub fn get(&self, name: &str) -> Option<String> {
        let id = self.lookup(name)?;
        Some(raw_string(&self.def(id), &self.var(id).val))
    }

    /// Current values of the custom (`prefix.name`) parameters, placeholders
    /// included: what an extension reads while a statement is analyzed.
    pub fn custom_values(&self) -> Vec<(String, String)> {
        (0..self.custom.len())
            .filter_map(|i| {
                let id = DEFS.len() + i;
                Some((self.name(id).to_string(), self.get(self.name(id))?))
            })
            .collect()
    }

    /// `GetConfigOptionResetString`.
    pub fn reset_string(&self, name: &str) -> Option<String> {
        let id = self.lookup(name)?;
        Some(raw_string(&self.def(id), &self.var(id).reset))
    }

    /// The definition of a parameter (`None` for unknown names and
    /// placeholders, whose definition is generic).
    pub fn definition(name: &str) -> Option<&'static Def> {
        DEFS.binary_search_by(|d| name_cmp(d.name, name))
            .ok()
            .map(|i| &DEFS[i])
    }

    /// Like [`Guc::definition`], also for the parameters loaded modules
    /// defined.
    pub fn def_of(&self, name: &str) -> Option<DefRef> {
        Guc::definition(name).map(DefRef::Static).or_else(|| {
            let id = self.lookup(name)?;
            (self.custom[id - DEFS.len()].2.clone()).map(DefRef::Custom)
        })
    }

    /// Current value's source.
    pub fn source(&self, name: &str) -> Option<Source> {
        self.lookup(name).map(|id| self.var(id).source)
    }

    /// File and line the current value came from.
    pub fn sourcefile(&self, name: &str) -> Option<(&str, u32)> {
        let (f, l) = self.var(self.lookup(name)?).sourcefile.as_ref()?;
        Some((f, *l))
    }

    pub(crate) fn set_sourcefile(&mut self, name: &str, file: &str, line: u32) {
        if let Some(id) = self.lookup(name) {
            self.var_mut(id).sourcefile = Some((file.to_string(), line));
        }
    }

    /// The raw value of a built-in parameter. Panics on an unknown name:
    /// that is a bug in the caller.
    pub fn value(&self, name: &str) -> &Val {
        &self.var(self.lookup(name).expect("unknown GUC")).val
    }

    /// An id of the current values, new whenever a value changes (and
    /// never seen on another `Guc` with other values): code that keeps
    /// settings derived from values (the date/time config procedural code
    /// runs with, the session's per-statement settings) rereads them when
    /// this moves (upstream's GUC assign hooks).
    pub fn changes(&self) -> u64 {
        self.memo.1
    }

    /// `f(self)`, computed once and kept until some value changes: for
    /// settings structs the per-statement code would otherwise rebuild
    /// from many by-name lookups.
    pub fn memo<T: Clone + Send + 'static>(&self, f: impl FnOnce(&Guc) -> T) -> T {
        let id = std::any::TypeId::of::<T>();
        let m = self.memo.0.lock().unwrap();
        if let Some((_, v)) = m.iter().find(|(t, _)| *t == id) {
            return v.downcast_ref::<T>().unwrap().clone();
        }
        drop(m);
        let v = f(self);
        self.memo.0.lock().unwrap().push((id, Box::new(v.clone())));
        v
    }

    /// A built-in bool parameter's value.
    pub fn bool(&self, name: &str) -> bool {
        match self.value(name) {
            Val::Bool(b) => *b,
            v => panic!("{name} is not bool: {v:?}"),
        }
    }

    /// A built-in int parameter's value, in its base unit.
    pub fn int(&self, name: &str) -> i32 {
        match self.value(name) {
            Val::Int(i) => *i,
            v => panic!("{name} is not int: {v:?}"),
        }
    }

    /// A built-in real parameter's value, in its base unit.
    pub fn real(&self, name: &str) -> f64 {
        match self.value(name) {
            Val::Real(r) => *r,
            v => panic!("{name} is not real: {v:?}"),
        }
    }

    /// A string parameter's value ("" for NULL).
    pub fn str(&self, name: &str) -> &str {
        match self.value(name) {
            Val::Str(s) => s.as_deref().unwrap_or(""),
            v => panic!("{name} is not a string: {v:?}"),
        }
    }

    /// An enum parameter's canonical option name.
    pub fn enum_str(&self, name: &str) -> &'static str {
        let id = self.lookup(name).expect("unknown GUC");
        match self.var(id).val {
            Val::Enum(e) => enum_name(&self.def(id), e),
            ref v => panic!("{name} is not an enum: {v:?}"),
        }
    }

    /// `BeginReportingGUCOptions`: start reporting, and return every
    /// GUC_REPORT parameter as (name, value) in upstream's order (its GUC
    /// hash table's iteration order).
    pub fn begin_reporting(&mut self) -> Vec<(String, String)> {
        self.reporting = true;
        let mut ids: Vec<usize> = (0..DEFS.len())
            .filter(|&i| DEFS[i].flags & GUC_REPORT != 0)
            .collect();
        // dynahash: bucket = guc_name_hash & (nbuckets - 1), chained in
        // insertion (= table) order; nbuckets = next power of 2 >= n * 5/4.
        let nbuckets = (DEFS.len() + DEFS.len() / 4).next_power_of_two() as u32;
        ids.sort_by_key(|&i| (name_hash(DEFS[i].name) & (nbuckets - 1), i));
        for &i in &ids {
            self.vars[i].needs_report = false;
        }
        self.report_list.retain(|i| !ids.contains(i));
        ids.into_iter().filter_map(|i| self.report(i)).collect()
    }

    /// `ReportChangedGUCOptions`: changed GUC_REPORT parameters to send as
    /// ParameterStatus before the next ReadyForQuery.
    pub fn take_reports(&mut self) -> Vec<(String, String)> {
        if !self.reporting {
            return Vec::new();
        }
        let list = std::mem::take(&mut self.report_list);
        let mut out = Vec::new();
        for id in list.into_iter().rev() {
            self.var_mut(id).needs_report = false;
            out.extend(self.report(id));
        }
        out
    }

    /// `ReportGUCOption`: Some if the value differs from the last report.
    fn report(&mut self, id: usize) -> Option<(String, String)> {
        let val = self.show_option(id, false);
        let var = self.var_mut(id);
        if var.last_reported.as_deref() == Some(&val) {
            return None;
        }
        var.last_reported = Some(val.clone());
        Some((self.name(id).to_string(), val))
    }

    /// Reports below ERROR queued since the last call.
    pub fn take_messages(&mut self) -> Vec<PgError> {
        std::mem::take(&mut self.messages)
    }

    /// Whether [`Self::take_messages`] has anything.
    pub fn has_messages(&self) -> bool {
        !self.messages.is_empty()
    }

    /// The backend-start part of `InitPostgres` (InitializeSessionUserId,
    /// process_startup_options, CheckMyDatabase): the startup packet's
    /// options, the database encoding, then who we are. Errors should be
    /// reported to the client as FATAL.
    ///
    /// ponytail: pg_db_role_setting (ALTER ROLE/DATABASE SET) needs the
    /// catalog; apply it between the options and the encoding when it lands.
    pub fn start_backend(
        &mut self,
        user: &str,
        superuser: bool,
        options: &[(String, String)],
        db_encoding: &str,
    ) -> Result<(), PgError> {
        self.backend = true;
        let ctx = if superuser {
            Context::SuBackend
        } else {
            Context::Backend
        };
        for (k, v) in options {
            self.set(k, Some(v), ctx, Source::Client, Action::Set)?;
        }
        self.set(
            "server_encoding",
            Some(db_encoding),
            Context::Internal,
            Source::DynamicDefault,
            Action::Set,
        )?;
        // after the encoding (P9-45: GUC_IS_NAME values are truncated at 63
        // bytes of it) and the options (whose client_encoding is checked
        // below, once the encoding is known); Override wins over them
        self.set(
            "session_authorization",
            Some(user),
            Context::Backend,
            Source::Override,
            Action::Set,
        )?;
        let su = if superuser { "on" } else { "off" };
        self.set(
            "is_superuser",
            Some(su),
            Context::Internal,
            Source::DynamicDefault,
            Action::Set,
        )?;
        self.set(
            "client_encoding",
            Some(db_encoding),
            Context::Backend,
            Source::DynamicDefault,
            Action::Set,
        )?;
        // mbutils.c InitializeClientEncoding: the startup packet's
        // client_encoding was checked before the database encoding was known
        if let Err(Some(c)) = hooks::client_encoding(self.str("client_encoding"), db_encoding) {
            return Err(errors::error!(
                errors::sqlstate::FEATURE_NOT_SUPPORTED,
                "conversion between %s and %s is not supported",
                c,
                db_encoding
            ));
        }
        Ok(())
    }

    /// `flatten_set_variable_args`: the value string for
    /// `SET name TO args` (`None` for an empty list, i.e. `TO DEFAULT`).
    pub fn flatten_set_args(&self, name: &str, args: &[SetArg]) -> Result<Option<String>, PgError> {
        if args.is_empty() {
            return Ok(None);
        }
        let flags = self.lookup(name).map_or(0, |id| self.def(id).flags);
        if flags & GUC_LIST_INPUT != 0 {
            if let [SetArg::Null] = args {
                return Ok(Some(String::new()));
            }
        } else if args.len() != 1 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "SET %s takes only one argument", name
            ));
        }
        let mut out = String::new();
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                out += ", ";
            }
            match a {
                SetArg::Null => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "NULL is an invalid value for %s", name
                    ));
                }
                SetArg::Int(n) => out += &n.to_string(),
                SetArg::Float(s) => out += s,
                SetArg::Str(s) if flags & GUC_LIST_QUOTE != 0 => {
                    out += &quote_identifier(s, self.bool("quote_all_identifiers"))
                }
                SetArg::Str(s) => out += s,
                SetArg::Interval(s) => out += &format!("INTERVAL '{s}'"),
            }
        }
        Ok(Some(out))
    }
}

/// One argument of `SET name TO ...` (an `A_Const`).
#[derive(Clone, Debug, PartialEq)]
pub enum SetArg {
    Null,
    Int(i32),
    /// A numeric literal, as written.
    Float(String),
    /// A string literal or identifier.
    Str(String),
    /// `INTERVAL '...'` (SET TIME ZONE), already through interval_in/out.
    Interval(String),
}

/// `quote_identifier` (ruleutils.c).
pub fn quote_identifier(s: &str, quote_all: bool) -> String {
    let b = s.as_bytes();
    let safe = !quote_all
        && b.first()
            .is_some_and(|c| c.is_ascii_lowercase() || *c == b'_')
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
        && parser::Keyword::lookup(s)
            .is_none_or(|k| k.category() == parser::KeywordCategory::Unreserved);
    if safe {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
}

fn raw_string(def: &Def, v: &Val) -> String {
    match v {
        Val::Bool(b) => (if *b { "on" } else { "off" }).into(),
        Val::Int(i) => i.to_string(),
        Val::Real(r) => errors::fmt_g(*r, 6),
        Val::Str(s) => s.clone().unwrap_or_default(),
        Val::Enum(e) => enum_name(def, *e).into(),
    }
}

/// [`DEFS`]' positions by exact name.
fn exact_names() -> &'static HashMap<&'static str, usize, BuildHasherDefault<NameHasher>> {
    static M: std::sync::OnceLock<HashMap<&str, usize, BuildHasherDefault<NameHasher>>> =
        std::sync::OnceLock::new();
    M.get_or_init(|| DEFS.iter().enumerate().map(|(i, d)| (d.name, i)).collect())
}

/// FxHash a word at a time: GUC names are short and trusted.
#[derive(Default)]
struct NameHasher(u64);

impl std::hash::Hasher for NameHasher {
    fn write(&mut self, b: &[u8]) {
        let (words, rest) = b.as_chunks::<8>();
        let mut last = [0u8; 8];
        last[..rest.len()].copy_from_slice(rest);
        for w in words.iter().chain([&last]) {
            self.0 = (self.0.rotate_left(5) ^ u64::from_le_bytes(*w))
                .wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// `guc_name_hash`.
fn name_hash(name: &str) -> u32 {
    name.bytes().fold(0u32, |h, c| {
        h.rotate_left(5) ^ c.to_ascii_lowercase() as u32
    })
}

/// Make an error message from a msgid with arguments (for hooks).
pub(crate) fn msg(id: &'static str, args: Vec<errors::Arg>) -> Msg {
    Msg { id, args }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_and_complete() {
        assert!(
            DEFS.windows(2)
                .all(|w| name_cmp(w[0].name, w[1].name).is_lt())
        );
        assert!(Guc::definition("WORK_MEM").is_some());
        assert_eq!(
            DEFS.iter().filter(|d| d.flags & GUC_REPORT != 0).count(),
            15
        );
    }

    #[test]
    fn report_order_matches_stock() {
        // The order stock 19.0 sends ParameterStatus at startup.
        let mut g = Guc::new();
        let names: Vec<String> = g.begin_reporting().into_iter().map(|(n, _)| n).collect();
        assert_eq!(
            names,
            [
                "IntervalStyle",
                "search_path",
                "is_superuser",
                "standard_conforming_strings",
                "session_authorization",
                "client_encoding",
                "server_version",
                "server_encoding",
                "in_hot_standby",
                "integer_datetimes",
                "TimeZone",
                "application_name",
                "default_transaction_read_only",
                "scram_iterations",
                "DateStyle",
            ]
        );
    }
}
