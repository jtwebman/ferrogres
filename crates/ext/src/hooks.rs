//! Hooks: what a library adds to the server besides SQL-callable symbols
//! (its `_PG_init`): parameters ([`GucDef`]), EXPLAIN options, and the
//! executor and EXPLAIN hooks. Registered on the [`Registry`] like
//! symbols; active in a session once the library is loaded (`LOAD`,
//! `*_preload_libraries`, or the first call of one of its functions), in
//! load order (upstream's hook chain). Hooks and parameters must not
//! depend on [`Registry::database`]: they are read without one.
//!
//! The plan an EXPLAIN hook sees is a view ([`PlanNode`], [`PlannedStmt`])
//! with upstream's field names, computed by the server on demand; output
//! goes through an [`ExplainState`], which formats properties and groups
//! as stock does in text, XML, JSON and YAML.

use crate::{Arg, Cx, Database, Library, Msg, Oid, Registry, Result};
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

    /// A Boolean EXPLAIN option (`EXPLAIN (name [value])`, `defGetBoolean`
    /// rules); its value is [`ExplainState::option`].
    pub fn explain_option(&mut self, name: &'static str) {
        self.hooks.explain_options.push(name);
    }
}

/// What library `lib` registers besides its symbols.
pub fn hooks(lib: &Library) -> Hooks {
    let mut r = Registry {
        db: Database::default(),
        funcs: Vec::new(),
        hooks: Hooks::default(),
    };
    (lib.register)(&mut r);
    r.hooks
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
    pub kind: GucKind,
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
    /// An extension option's value (`GetExplainExtensionState`): false
    /// when not given.
    fn option(&self, name: &str) -> bool;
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
        kind: GucKind::Bool { boot: false },
    };

    #[test]
    fn hooks_of_a_library() {
        let lib = Library {
            name: "demo",
            register: |r| {
                r.guc(&G);
                r.reserve_guc_prefix("demo");
                r.explain_hook(&NOP);
                r.explain_option("opt");
            },
        };
        let h = hooks(&lib);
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
