//! Foreign-data wrappers: upstream's `FdwRoutine` (fdwapi.h) as the
//! [`Fdw`] trait. A wrapper registers its handler symbol
//! (`file_fdw_handler`) as [`Function::Fdw`](crate::Function::Fdw);
//! `CREATE FOREIGN DATA WRAPPER ... HANDLER` binds it and the server
//! reaches the wrapper only through it (`GetFdwRoutine`). The validator
//! (`VALIDATOR file_fdw_validator`) is a plain [`Function::WithCx`](crate::Function::WithCx)
//! of `(text[], oid)`: the options as `name=value` items and the catalog
//! they are for ([`catalog`]), as upstream calls it; [`parse_options`]
//! splits them.
//!
//! **What a wrapper sees.** A foreign table is a [`ForeignTable`]: its
//! columns, its options and its server's and wrapper's ([`Server`],
//! [`Wrapper`]). Column options (`attfdwoptions`) and the current user's
//! [`UserMapping`] are read through the [`Cx`] ([`Cx::fdw_column_options`],
//! [`Cx::user_mapping`]). Quals and sort keys are [`Expr`] views of the
//! planner's expressions: a `#[non_exhaustive]` enum that grows node by
//! node (a node it doesn't model yet is [`Expr::Other`], with its type
//! and the columns it reads, so a wrapper can always keep it local).
//! Values are [`Datum`]s; rows are one value per column of the table, by
//! attnum - 1 (`None`: NULL, also for the columns the scan doesn't
//! fetch). `fdw_private` is a list of strings, copied with the plan.
//!
//! **Scans** (the planner, then the executor):
//! [`Fdw::get_rel_size`] (`GetForeignRelSize`: the rows before the quals,
//! whose selectivity the server applies), [`Fdw::get_paths`]
//! (`GetForeignPaths`: [`ForeignPath`]s with costs, pathkeys and
//! parameterization), [`Fdw::get_plan`] (`GetForeignPlan`: which quals the
//! executor still checks, `fdw_private`), [`Fdw::begin_scan`] to a
//! [`ForeignScan`] (`IterateForeignScan`, `ReScanForeignScan`,
//! `EndForeignScan`), [`Fdw::explain_scan`] (`ExplainForeignScan`, on the
//! EXPLAIN hooks' [`ExplainState`]), [`Fdw::analyze`] and
//! [`Fdw::acquire_sample_rows`] (`AnalyzeForeignTable` and its
//! `AcquireSampleRowsFunc`), [`Fdw::import_foreign_schema`],
//! [`Fdw::is_scan_parallel_safe`]. Modify: [`Fdw::add_update_targets`],
//! [`Fdw::plan_modify`], [`Fdw::begin_modify`] to a [`ForeignModify`]
//! (insert/update/delete, batches, `EndForeignModify`),
//! [`Fdw::plan_direct_modify`]/[`Fdw::begin_direct_modify`] (the remote
//! side does the whole UPDATE/DELETE), [`Fdw::exec_truncate`]. Pushdown:
//! [`Fdw::get_join_paths`] and [`Fdw::get_upper_paths`].
//!
//! **COPY machinery.** [`Cx::copy_from`] opens a COPY FROM reader over a
//! file or a program's output with COPY's options ([`CopyOption`]; plus
//! `convert_selectively`, the columns to convert), as file_fdw reads its
//! files: [`Cx::copy_from_next`] (a row, a row `ON_ERROR ignore` skipped,
//! or the end; errors carry COPY's line context),
//! [`Cx::copy_from_check_reject_limit`], [`Cx::copy_from_end`] (the
//! skipped-rows NOTICE, a failed program's error).
//! [`Cx::check_copy_options`] is `ProcessCopyOptions` for a validator, and
//! [`Cx::has_privs_of_role`] the role check around file and program
//! options.
//!
//! **What this server does with it now**: the planner builds the plan
//! before costing it, so [`Fdw::get_plan`] comes first (without a path),
//! then [`Fdw::get_rel_size`] and [`Fdw::get_paths`], whose first path
//! costs the scan; a sorted path the planner picks is planned again with
//! it. Planning calls get the session's [`Cx`] when there is one (GUCs,
//! session state; none for a bare estimate: a wrapper costs without remote
//! calls then). [`ForeignPlan::exprs`] come back to the scan as its
//! parameters' values, at the start and on each rescan
//! ([`ForeignScan::rescan`]). With [`Fdw::param_paths`], the planner also
//! asks [`Fdw::get_paths`] for a parameterized path per set of outer
//! relations whose join clauses could go into the scan
//! ([`PathCx::param_clauses`]); a nested loop over such a scan sets the
//! clauses' [`Expr::Param`]s per outer row and rescans it. Modify (with INSERT batches), direct modify,
//! truncate, join and upper (grouping, ORDER BY, LIMIT) pushdown and async
//! capability are all called; postgres_fdw (contrib) uses every one.

use crate::hooks::{ExplainState, JoinType};
use crate::{Cx, Datum, Oid, Result};
use std::any::Any;
use std::rc::Rc;

/// Options as `(name, value)`, in catalog order (`untransformRelOptions`).
pub type Options = Vec<(String, String)>;

/// The catalogs a validator is called for (`pg_class` OIDs of the catalog
/// the options are stored in; columns' options: `pg_attribute`).
pub mod catalog {
    use crate::Oid;
    pub const FOREIGN_DATA_WRAPPER: Oid = 2328;
    pub const FOREIGN_SERVER: Oid = 1417;
    pub const USER_MAPPING: Oid = 1418;
    pub const FOREIGN_TABLE: Oid = 3118;
    pub const ATTRIBUTE: Oid = 1249;
}

/// `name=value` option items (a validator's `text[]` elements) as
/// [`Options`] (`untransformRelOptions`: no `=` is an empty value).
pub fn parse_options<'a>(items: impl IntoIterator<Item = &'a str>) -> Options {
    items
        .into_iter()
        .map(|s| match s.split_once('=') {
            Some((n, v)) => (n.to_string(), v.to_string()),
            None => (s.to_string(), String::new()),
        })
        .collect()
}

/// The first value of option `name`.
pub fn option<'a>(options: &'a Options, name: &str) -> Option<&'a str> {
    options
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

// --- catalog views ---

/// `ForeignDataWrapper`.
#[derive(Clone, Debug)]
pub struct Wrapper {
    pub oid: Oid,
    pub name: String,
    pub options: Options,
}

/// `ForeignServer`.
#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub oid: Oid,
    pub name: String,
    pub server_type: Option<String>,
    pub version: Option<String>,
    pub options: Options,
}

/// `UserMapping`: a user's (or PUBLIC's) options on a server.
#[derive(Clone, Debug, PartialEq)]
pub struct UserMapping {
    pub umid: Oid,
    pub server: Oid,
    /// The user it is for (0: PUBLIC).
    pub user: Oid,
    pub options: Options,
}

/// A column of a foreign table.
#[derive(Clone, Debug)]
pub struct Attr {
    pub attnum: i16,
    pub name: String,
    pub typid: Oid,
    pub typmod: i32,
    pub collation: Oid,
    pub not_null: bool,
    pub dropped: bool,
    /// `attgenerated` is set (a generated column).
    pub generated: bool,
    /// Its options (`attfdwoptions`).
    pub options: Options,
}

/// `ForeignTable` with its relation's facts.
#[derive(Clone, Debug)]
pub struct ForeignTable {
    pub relid: Oid,
    pub name: String,
    pub schema: String,
    /// Every column by attnum (dropped ones included).
    pub columns: Vec<Attr>,
    /// The table's own options.
    pub options: Options,
    pub server: Server,
    pub wrapper: Wrapper,
    /// `pg_class.relpages`/`reltuples` (-1: never analyzed).
    pub relpages: u32,
    pub reltuples: f64,
    /// `pg_trigger.tgtype` of each of its triggers (`trigdesc`).
    pub triggers: Vec<i16>,
}

impl ForeignTable {
    /// The wrapper's, the server's and the table's options, in that order
    /// (later ones win when a wrapper looks up the last).
    pub fn all_options(&self) -> impl Iterator<Item = &(String, String)> {
        (self.wrapper.options.iter())
            .chain(&self.server.options)
            .chain(&self.options)
    }
}

/// `pg_proc` as deparsing needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub name: String,
    pub namespace: Oid,
    pub schema: String,
    /// `provolatile`: `i`, `s` or `v`.
    pub volatility: u8,
}

/// `pg_operator` as deparsing needs it.
#[derive(Clone, Debug, PartialEq)]
pub struct Operator {
    pub name: String,
    pub namespace: Oid,
    pub schema: String,
    /// `oprcode`.
    pub code: Oid,
}

// --- expressions ---

/// A column reference (`Var`): range table index `rti` of query level
/// `levelsup` up, column `attno` (0: the whole row, negative: a system
/// column).
#[derive(Clone, Debug, PartialEq)]
pub struct Var {
    pub rti: usize,
    pub attno: i16,
    pub typid: Oid,
    pub typmod: i32,
    pub collation: Oid,
    pub levelsup: u32,
}

/// `ParamKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    /// `$n` of the statement (`PARAM_EXTERN`).
    Extern,
    /// A value computed while the plan runs (`PARAM_EXEC`: a nested
    /// loop's outer column, a subplan's output).
    Exec,
}

/// `BoolExprType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoolOp {
    And,
    Or,
    Not,
}

/// `CoercionForm`: how a function call or cast was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoercionForm {
    /// `f(x)`.
    Call,
    /// `x::t`, `CAST(x AS t)`.
    ExplicitCast,
    /// Added by the parser (not written).
    ImplicitCast,
}

/// An aggregate's `ORDER BY` item (`SortGroupClause`): the argument it
/// sorts by (an index into [`Aggref::args`]), the sort operator, NULLS
/// FIRST.
#[derive(Clone, Debug, PartialEq)]
pub struct AggSort {
    pub arg: usize,
    pub sortop: Oid,
    pub nulls_first: bool,
}

/// `Aggref`: an aggregate call.
#[derive(Clone, Debug, PartialEq)]
pub struct Aggref {
    pub aggfnoid: Oid,
    pub result: Oid,
    pub collation: Oid,
    pub input_collation: Oid,
    /// Query levels up the aggregate belongs to (`agglevelsup`).
    pub levelsup: u32,
    /// `aggkind`: `n` normal, `o` ordered-set, `h` hypothetical-set.
    pub kind: u8,
    /// `count(*)`.
    pub star: bool,
    /// The last argument is `VARIADIC`.
    pub variadic: bool,
    /// `agg(DISTINCT ...)`.
    pub distinct: bool,
    /// An ordered-set aggregate's direct arguments.
    pub direct_args: Vec<Expr>,
    /// The arguments, each with whether it is only an ORDER BY key
    /// (`resjunk`).
    pub args: Vec<(Expr, bool)>,
    pub order: Vec<AggSort>,
    pub filter: Option<Expr>,
}

/// The planner's expression, as a wrapper sees it (quals, sort keys,
/// targets). Grows with the nodes wrappers need (postgres_fdw's deparser);
/// match with a `_` arm. [`Expr::typ`] and [`Expr::typmod`] are
/// `exprType`/`exprTypmod`.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Var(Var),
    Const {
        typid: Oid,
        typmod: i32,
        collation: Oid,
        value: Option<Datum>,
    },
    Param {
        kind: ParamKind,
        id: i32,
        typid: Oid,
        typmod: i32,
        collation: Oid,
    },
    /// An uncorrelated scalar subquery run once before the plan (an
    /// initplan's output): to a wrapper a value like a [`Expr::Param`].
    InitPlan {
        id: i32,
        typid: Oid,
        typmod: i32,
        collation: Oid,
    },
    /// `OpExpr`.
    Op {
        opno: Oid,
        funcid: Oid,
        result: Oid,
        collation: Oid,
        input_collation: Oid,
        args: Vec<Expr>,
    },
    /// `a IS DISTINCT FROM b` (`DistinctExpr`, over the `=` operator).
    Distinct {
        opno: Oid,
        funcid: Oid,
        input_collation: Oid,
        args: Vec<Expr>,
    },
    Func {
        funcid: Oid,
        result: Oid,
        typmod: i32,
        collation: Oid,
        input_collation: Oid,
        variadic: bool,
        format: CoercionForm,
        args: Vec<Expr>,
    },
    Bool {
        op: BoolOp,
        args: Vec<Expr>,
    },
    /// `x IS [NOT] NULL` (`arg_is_row`: the row test of a row value).
    NullTest {
        arg: Box<Expr>,
        is_null: bool,
        arg_is_row: bool,
    },
    /// `x op ANY/ALL (array)`.
    ScalarArrayOp {
        opno: Oid,
        funcid: Oid,
        use_or: bool,
        input_collation: Oid,
        args: Vec<Expr>,
    },
    /// A binary-compatible cast (`RelabelType`).
    Relabel {
        arg: Box<Expr>,
        result: Oid,
        typmod: i32,
        collation: Oid,
        implicit: bool,
    },
    /// An array cast applying `elem` to each element (`ArrayCoerceExpr`;
    /// its input element is [`Expr::CaseTest`]).
    ArrayCoerce {
        arg: Box<Expr>,
        elem: Box<Expr>,
        result: Oid,
        typmod: i32,
        collation: Oid,
        implicit: bool,
    },
    /// `CASE [arg] WHEN .. THEN .. ELSE .. END` (with `arg`, each WHEN is
    /// `CaseTest = value`).
    Case {
        result: Oid,
        typmod: i32,
        collation: Oid,
        arg: Option<Box<Expr>>,
        whens: Vec<(Expr, Expr)>,
        default: Box<Expr>,
    },
    /// The value a [`Expr::Case`]'s WHENs or an [`Expr::ArrayCoerce`]'s
    /// element cast test (`CaseTestExpr`).
    CaseTest {
        typid: Oid,
        typmod: i32,
        collation: Oid,
    },
    /// `ARRAY[...]`.
    Array {
        typid: Oid,
        element: Oid,
        typmod: i32,
        collation: Oid,
        elements: Vec<Expr>,
        multidims: bool,
    },
    /// `container[upper]` / `container[lower:upper]` (`SubscriptingRef`;
    /// `assign`: an assignment's).
    Subscript {
        result: Oid,
        typmod: i32,
        collation: Oid,
        container: Box<Expr>,
        upper: Vec<Option<Expr>>,
        lower: Vec<Option<Expr>>,
        assign: bool,
    },
    Aggref(Box<Aggref>),
    /// `GROUPING(...)`.
    Grouping,
    /// A node not modelled yet: its type and its input expressions.
    Other {
        typid: Oid,
        typmod: i32,
        collation: Oid,
        args: Vec<Expr>,
    },
}

impl Expr {
    /// `exprType`.
    pub fn typ(&self) -> Oid {
        match self {
            Expr::Var(v) => v.typid,
            Expr::Const { typid, .. }
            | Expr::Param { typid, .. }
            | Expr::InitPlan { typid, .. }
            | Expr::CaseTest { typid, .. }
            | Expr::Array { typid, .. }
            | Expr::Other { typid, .. } => *typid,
            Expr::Op { result, .. }
            | Expr::Func { result, .. }
            | Expr::Relabel { result, .. }
            | Expr::ArrayCoerce { result, .. }
            | Expr::Case { result, .. }
            | Expr::Subscript { result, .. } => *result,
            Expr::Aggref(a) => a.result,
            Expr::Distinct { .. }
            | Expr::Bool { .. }
            | Expr::NullTest { .. }
            | Expr::ScalarArrayOp { .. } => crate::typoid::BOOL,
            Expr::Grouping => crate::typoid::INT4,
        }
    }

    /// `exprTypmod`.
    pub fn typmod(&self) -> i32 {
        match self {
            Expr::Var(v) => v.typmod,
            Expr::Const { typmod, .. }
            | Expr::Param { typmod, .. }
            | Expr::InitPlan { typmod, .. }
            | Expr::Func { typmod, .. }
            | Expr::Relabel { typmod, .. }
            | Expr::ArrayCoerce { typmod, .. }
            | Expr::Case { typmod, .. }
            | Expr::CaseTest { typmod, .. }
            | Expr::Array { typmod, .. }
            | Expr::Subscript { typmod, .. }
            | Expr::Other { typmod, .. } => *typmod,
            _ => -1,
        }
    }

    /// The direct inputs (`expression_tree_walker`'s children).
    pub fn children(&self) -> Vec<&Expr> {
        match self {
            Expr::Var(_)
            | Expr::Const { .. }
            | Expr::Param { .. }
            | Expr::InitPlan { .. }
            | Expr::CaseTest { .. }
            | Expr::Grouping => Vec::new(),
            Expr::Op { args, .. }
            | Expr::Distinct { args, .. }
            | Expr::Func { args, .. }
            | Expr::Bool { args, .. }
            | Expr::ScalarArrayOp { args, .. }
            | Expr::Other { args, .. }
            | Expr::Array { elements: args, .. } => args.iter().collect(),
            Expr::NullTest { arg, .. } | Expr::Relabel { arg, .. } => vec![arg],
            Expr::ArrayCoerce { arg, elem, .. } => vec![arg, elem],
            Expr::Case {
                arg,
                whens,
                default,
                ..
            } => (arg.iter().map(|a| &**a))
                .chain(whens.iter().flat_map(|(w, t)| [w, t]))
                .chain([&**default])
                .collect(),
            Expr::Subscript {
                container,
                upper,
                lower,
                ..
            } => (upper.iter().flatten())
                .chain(lower.iter().flatten())
                .chain([&**container])
                .collect(),
            Expr::Aggref(a) => (a.direct_args.iter())
                .chain(a.args.iter().map(|(e, _)| e))
                .chain(&a.filter)
                .collect(),
        }
    }

    /// The columns the expression reads (`pull_varattnos` & co).
    pub fn vars(&self) -> Vec<&Var> {
        let mut out = Vec::new();
        self.walk_vars(&mut out);
        out
    }

    fn walk_vars<'a>(&'a self, out: &mut Vec<&'a Var>) {
        match self {
            Expr::Var(v) => out.push(v),
            e => e.children().into_iter().for_each(|c| c.walk_vars(out)),
        }
    }
}

// --- planning ---

/// `QualCost`: the cost of evaluating expressions once (startup) and per
/// row.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QualCost {
    pub startup: f64,
    pub per_tuple: f64,
}

/// The planner's cost settings (`seq_page_cost` & co).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CostParams {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub parallel_setup_cost: f64,
    pub parallel_tuple_cost: f64,
}

/// The planner as a wrapper's planning calls see it: the estimates
/// upstream wrappers compute from `PlannerInfo` (`clauselist_selectivity`,
/// `cost_qual_eval`, a relation's `reltarget`, `cost_sort`), on the
/// expressions the call was given.
pub trait Planner {
    /// `clauselist_selectivity` of ANDed quals.
    fn selectivity(&self, quals: &[Expr]) -> f64;
    /// `cost_qual_eval`.
    fn qual_cost(&self, quals: &[Expr]) -> QualCost;
    /// The columns the relation of base relations `rels` (range table
    /// indexes) returns (`reltarget`): what a join scan must fetch.
    fn target(&self, rels: &[usize]) -> Vec<Expr>;
    /// `cost_sort` of `rows` rows of `width` bytes whose input costs
    /// `input_cost` (`limit`: a bounded sort's rows): startup and total.
    fn sort_cost(&self, input_cost: f64, rows: f64, width: i32, limit: Option<f64>) -> (f64, f64);
    /// State kept while one statement is planned (made by `init` on first
    /// use): what a wrapper caches across its planning calls (remote
    /// estimates).
    fn state(&self, key: &str, init: &mut dyn FnMut() -> Rc<dyn Any>) -> Rc<dyn Any>;
}

/// A scan of a foreign table as the planner has it (its `RelOptInfo`).
pub struct ForeignRel<'a> {
    pub table: &'a ForeignTable,
    /// Its range table index.
    pub rti: usize,
    /// The columns the scan returns (`attrs_used` of the reltarget).
    pub attrs: &'a [i16],
    /// The scan's quals (`baserestrictinfo`).
    pub quals: &'a [Expr],
    /// `reltarget->width` (0 while the plan is built).
    pub width: i32,
    /// How it locks the rows it reads.
    pub lock: RowLock,
    /// The user it reads the table as (`RelOptInfo.userid`: a view's
    /// owner when read through a view; 0: the current user).
    pub user: Oid,
}

/// A scan's row locking (`FOR SHARE`/`FOR UPDATE`; the target of an
/// UPDATE/DELETE: [`RowLock::Update`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowLock {
    #[default]
    None,
    Share,
    Update,
}

/// `GetForeignRelSize`'s estimate: the rows the scan reads before its
/// quals (`baserel->tuples`; the server multiplies by the quals'
/// selectivity for `baserel->rows`) and its pages.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RelSize {
    pub tuples: f64,
    pub pages: f64,
}

/// What [`Fdw::get_paths`] gets besides the relation.
pub struct PathCx<'a> {
    pub size: &'a RelSize,
    /// The scan's rows after all its quals (`baserel->rows`).
    pub rows: f64,
    /// The cost of the quals (`baserel->baserestrictcost`).
    pub restrict_cost: QualCost,
    pub costs: CostParams,
    pub planner: &'a dyn Planner,
    /// The orders worth a sorted path (`get_useful_pathkeys_for_rel`: the
    /// query's ORDER BY, merge-join keys): a wrapper that can sort
    /// remotely adds a path for each it can do, with these pathkeys.
    pub useful_pathkeys: &'a [Vec<PathKey>],
    /// Asking for a parameterized path (`get_baserel_parampathinfo`, with
    /// [`Fdw::param_paths`]): the join clauses it enforces besides
    /// [`ForeignRel::quals`] (`ppi_clauses`; the other relations' columns
    /// in them are [`Expr::Param`]s a nested loop sets per outer row).
    /// A wrapper returns the unsorted path doing them (some remotely)
    /// with [`Self::required_outer`], or none; they go to
    /// [`Fdw::get_plan`] after the scan's quals. Empty: the plain paths.
    pub param_clauses: &'a [Expr],
    /// The outer relations (range table indexes) such a path needs
    /// (`ppi_req_outer`).
    pub required_outer: &'a [usize],
}

/// A sort key of a path (a `PathKey`): an equivalence class's members
/// that this relation can compute (any of them sorts the same), its sort
/// operator, NULLS FIRST.
#[derive(Clone, Debug, PartialEq)]
pub struct PathKey {
    pub members: Vec<Expr>,
    pub sortop: Oid,
    pub nulls_first: bool,
}

/// A wrapper's own planning state of a path (upstream's `fdw_private` of
/// the `RelOptInfo`): handed back with the path to the stages above it
/// ([`JoinRel`]) and to [`Fdw::get_rel_plan`]. Downcast with
/// `downcast_ref`.
#[derive(Clone)]
pub struct PathState(pub Rc<dyn Any>);

impl std::fmt::Debug for PathState {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("PathState")
    }
}

impl PartialEq for PathState {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// `ForeignPath`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForeignPath {
    pub startup_cost: f64,
    pub total_cost: f64,
    /// Its rows and width where the wrapper knows better than the planner
    /// (a remote server's estimate).
    pub rows: Option<f64>,
    pub width: Option<i32>,
    /// The order its rows come in (empty: none): one of
    /// [`PathCx::useful_pathkeys`] (or [`JoinRel::useful_pathkeys`]).
    pub pathkeys: Vec<PathKey>,
    /// The range table indexes whose columns it needs as parameters
    /// (`required_outer`; empty: unparameterized).
    pub required_outer: Vec<usize>,
    /// `fdw_private` of the path, for [`Fdw::get_plan`].
    pub private: Vec<String>,
    pub state: Option<PathState>,
}

/// `GetForeignPlan`'s result for a scan of a table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForeignPlan {
    /// The indexes of the quals the executor checks on the wrapper's rows
    /// (the others are the wrapper's: `fdw_recheck_quals`).
    pub local_quals: Vec<usize>,
    /// `fdw_private`, given back at execution ([`ScanDesc::private`]).
    pub private: Vec<String>,
    /// `fdw_exprs`: expressions evaluated when the scan begins, their
    /// values in [`ScanDesc::params`]. Only expressions the wrapper was
    /// given (or parts of them, or [`Expr::Var`]s/[`Expr::Param`]s).
    pub exprs: Vec<Expr>,
}

/// `GetForeignPlan`'s result for a join or upper relation
/// ([`Fdw::get_rel_plan`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RelPlan {
    /// The quals the executor checks on its rows (from the ones the
    /// wrapper was given).
    pub local_quals: Vec<Expr>,
    pub private: Vec<String>,
    pub exprs: Vec<Expr>,
    /// `fdw_scan_tlist`: what each column of its rows is (a join's:
    /// [`Expr::Var`]s of its tables; empty: the relation's
    /// [`Planner::target`]).
    pub tlist: Vec<Expr>,
}

/// `UpperRelationKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpperStage {
    Setop,
    PartialGroupAgg,
    GroupAgg,
    Window,
    PartialDistinct,
    Distinct,
    Ordered,
    Final,
}

/// What `GetForeignJoinPaths` is given: the join of two relations the
/// wrapper has paths for.
pub struct JoinRel<'a> {
    pub jointype: JoinType,
    /// The wrapper's paths of the two sides (their [`ForeignPath::state`]).
    pub outer: &'a ForeignPath,
    pub inner: &'a ForeignPath,
    /// The join's clauses, each with whether it is pushed down to the
    /// join (`RINFO_IS_PUSHED_DOWN`: not an outer join's ON clause).
    pub clauses: &'a [(Expr, bool)],
    pub rows: f64,
    pub width: i32,
    /// A placeholder (`PlaceHolderVar`) is evaluated inside the join, not
    /// at its top.
    pub phv_inside: bool,
    /// A number for the join's subquery alias (`relation_index`).
    pub alias_index: usize,
    pub useful_pathkeys: &'a [Vec<PathKey>],
    pub costs: CostParams,
    pub planner: &'a dyn Planner,
}

/// A grouping's estimates (`GetForeignUpperPaths(UPPERREL_GROUP_AGG)`'s
/// `GroupPathExtraData` and what postgres_fdw computes from it).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GroupEst {
    /// `estimate_num_groups` of the GROUP BY keys, and how many keys.
    pub groups: f64,
    pub keys: usize,
    /// The aggregates' transition and final costs (`get_agg_clause_costs`).
    pub trans: QualCost,
    pub fin: QualCost,
    /// The costs of the GROUP BY expressions and of the grouping's target.
    pub input_target: QualCost,
    pub target: QualCost,
}

/// What `GetForeignUpperPaths` is given: the stage and the relation below
/// it (a scan or join the wrapper does). This server plans the relation
/// below before the stages above it, so `input` is that plan: its
/// estimates (startup, total, rows, width) and its `fdw_private`, with
/// `input_exprs` (`fdw_exprs`).
pub struct UpperRel<'a> {
    pub stage: UpperStage,
    pub input: &'a ForeignPath,
    pub input_exprs: &'a [Expr],
    /// The tables below (range table index, table); a join's base
    /// relations, or one.
    pub relations: &'a [(usize, &'a ForeignTable)],
    /// The relation below has quals the executor checks.
    pub input_local_quals: bool,
    /// The output target (`reltarget`), each with its GROUP BY item's
    /// `ressortgroupref` (0: not one).
    pub target: &'a [(Expr, u32)],
    pub having: &'a [Expr],
    /// The GROUP BY items as written, by `ressortgroupref`.
    pub group: &'a [u32],
    pub group_est: GroupEst,
    pub sort: &'a [PathKey],
    /// OFFSET and LIMIT, and their estimates (`offset_est`, `count_est`:
    /// 0 none, -1 unknown).
    pub limit: Option<(Option<&'a Expr>, Option<&'a Expr>)>,
    pub limit_est: (f64, f64),
    /// ORDER BY/LIMIT over a grouping: whether the grouping is sortable on
    /// GROUP BY with the ORDER BY a prefix of it (`None`: not over a
    /// grouping).
    pub group_sorted: Option<bool>,
    pub costs: CostParams,
    pub planner: &'a dyn Planner,
}

// --- execution ---

/// A foreign scan as the executor starts it.
pub struct ScanDesc<'a> {
    /// The table (a join's or upper relation's: its first).
    pub table: &'a ForeignTable,
    /// The columns it returns (the others may be NULL).
    pub attrs: &'a [i16],
    /// [`ForeignPlan::private`].
    pub private: &'a [String],
    /// The values of [`ForeignPlan::exprs`], with their types.
    pub params: &'a [(Oid, Option<Datum>)],
    /// The user it reads as (`checkAsUser`; 0: the current user).
    pub user: Oid,
    /// What each column of its rows is, as the query names it (stock's
    /// wrappers read the range table: `conversion_error_callback`): a
    /// scan of a table has one per table column, then one for `ctid`; a
    /// join or upper relation one per [`RelPlan::tlist`] entry (`None`:
    /// an expression). Empty where unknown (EXPLAIN, direct modify).
    pub columns: &'a [Option<ColumnName>],
}

/// A column as the query names it: its range table entry's alias
/// (`eref->aliasname`) and its own (`eref->colnames`; `None`: the whole
/// row).
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnName {
    pub relation: String,
    pub column: Option<String>,
}

/// `ForeignScanState`'s wrapper part (`fdw_state`).
pub trait ForeignScan {
    /// `IterateForeignScan`: the next row (one value per column of the
    /// table; a join's or upper relation's: per [`RelPlan::tlist`]
    /// entry), `None` at the end.
    fn iterate(&mut self, cx: &dyn Cx) -> Result<Option<Vec<Option<Datum>>>>;
    /// The `ctid` of the row [`Self::iterate`] returned last (`tts_tid`),
    /// if the wrapper fetches it: the row identity of an UPDATE/DELETE.
    fn ctid(&self) -> Option<Datum> {
        None
    }
    /// `ReScanForeignScan`, with new parameter values.
    fn rescan(&mut self, cx: &dyn Cx, params: &[(Oid, Option<Datum>)]) -> Result<()>;
    /// `EndForeignScan`.
    fn end(&mut self, cx: &dyn Cx) -> Result<()>;
}

/// `ANALYZE`'s sample of a foreign table: up to `targrows` rows chosen at
/// random, and the rows the table has.
pub struct Sample {
    pub rows: Vec<Vec<Option<Datum>>>,
    pub total_rows: f64,
}

/// `CmdType` of a modify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Insert,
    Update,
    Delete,
}

/// A foreign result relation as the planner has it (`PlanForeignModify`).
pub struct ModifyRel<'a> {
    pub table: &'a ForeignTable,
    pub operation: Operation,
    /// UPDATE: the columns SET.
    pub updated: &'a [i16],
    /// The columns RETURNING and check options read (0: the whole row).
    pub returning: &'a [i16],
    /// INSERT ... ON CONFLICT DO NOTHING.
    pub do_nothing: bool,
    /// No RETURNING and no check options (rows may go in batches).
    pub plain: bool,
}

/// An UPDATE or DELETE the wrapper may do itself (`PlanDirectModify`):
/// one foreign table, its rows from one scan of it, or from one join the
/// wrapper does ([`DirectRel::join`]: `UPDATE .. FROM`, `DELETE ..
/// USING`).
pub struct DirectRel<'a> {
    pub table: &'a ForeignTable,
    /// The table's range table index (its [`Var::rti`]).
    pub rti: usize,
    pub operation: Operation,
    /// UPDATE: the columns SET and their new values (of a join: they may
    /// read the other relations' columns).
    pub set: &'a [(i16, Expr)],
    /// The table's columns RETURNING reads (0: the whole row).
    pub returning: &'a [i16],
    /// The scan's [`ForeignPlan::private`] (a join's: its
    /// [`RelPlan::private`]).
    pub scan_private: &'a [String],
    /// The scan's quals the wrapper checks (a join's conditions are the
    /// wrapper's own, kept in its [`RelPlan::private`]).
    pub quals: &'a [Expr],
    /// The rows come from a join of the wrapper's (`scanrelid == 0`).
    pub join: Option<DirectJoin<'a>>,
}

/// The join a [`DirectRel`]'s rows come from.
pub struct DirectJoin<'a> {
    /// Its base relations (range table index, table), the target's
    /// included.
    pub relations: &'a [(usize, &'a ForeignTable)],
    /// The other relations' columns RETURNING reads ([`Expr::Var`]s;
    /// column 0: the whole row, a record). The rows
    /// [`Fdw::begin_direct_modify`] returns have the table's columns, then
    /// one value per entry of this (`fdw_scan_tlist`).
    pub others: &'a [Expr],
}

/// `ForeignModifyState` (`ri_FdwState`). With a [`Self::batch_size`]
/// above 1, the server collects plain INSERT rows and sends them with
/// [`Self::insert_batch`] (`ExecForeignBatchInsert`): when the batch is
/// full, at the end, and before a row trigger fires (`ExecPendingInserts`).
pub trait ForeignModify {
    /// `GetForeignModifyBatchSize`: rows per [`Self::insert_batch`].
    fn batch_size(&self) -> usize {
        1
    }
    /// `ExecForeignInsert`: the row as inserted (for RETURNING), `None` if
    /// none was.
    fn insert(&mut self, cx: &dyn Cx, row: &[Option<Datum>]) -> Result<Option<Vec<Option<Datum>>>>;
    /// `ExecForeignBatchInsert`.
    fn insert_batch(&mut self, cx: &dyn Cx, rows: &[Vec<Option<Datum>>]) -> Result<()> {
        rows.iter().try_for_each(|r| self.insert(cx, r).map(|_| ()))
    }
    /// `ExecForeignUpdate`: `junk` is the row identity (the scan's
    /// [`ForeignScan::ctid`]), `row` the new row (its columns not SET are
    /// the old row's: the executor reads it whole).
    fn update(
        &mut self,
        cx: &dyn Cx,
        junk: &[Option<Datum>],
        row: &[Option<Datum>],
    ) -> Result<Option<Vec<Option<Datum>>>>;
    /// `ExecForeignDelete`: the row as deleted (for RETURNING), `None` if
    /// none was; an empty row: deleted, the scan's row stands for it.
    fn delete(&mut self, cx: &dyn Cx, junk: &[Option<Datum>])
    -> Result<Option<Vec<Option<Datum>>>>;
    /// The `ctid` of the row the last insert, update or delete returned
    /// (`tts_tid`), if the wrapper fetches it (RETURNING ctid).
    fn ctid(&self) -> Option<Datum> {
        None
    }
    /// `EndForeignModify` / `EndForeignInsert`.
    fn end(&mut self, cx: &dyn Cx) -> Result<()>;
}

/// `IMPORT FOREIGN SCHEMA`'s statement.
pub struct ImportSchema<'a> {
    pub server: &'a Server,
    pub remote_schema: &'a str,
    pub local_schema: &'a str,
    /// `LIMIT TO` (`Some(true)`), `EXCEPT` (`Some(false)`) these tables.
    pub list: Option<(bool, &'a [String])>,
    pub options: &'a Options,
}

/// `FdwRoutine`. Only the scan's planning and execution are required;
/// what a wrapper doesn't implement is refused as upstream refuses a
/// missing callback.
pub trait Fdw: Sync {
    // scan planning

    /// `GetForeignRelSize`.
    fn get_rel_size(&self, cx: &dyn Cx, rel: &ForeignRel) -> Result<RelSize>;
    /// `GetForeignPaths`: the scan's paths (the cheapest unsorted one
    /// first).
    fn get_paths(&self, cx: &dyn Cx, rel: &ForeignRel, p: &PathCx) -> Result<Vec<ForeignPath>>;
    /// `GetForeignPlan` of `path` (`None`: the unsorted, unparameterized
    /// one, which this server plans before costing it) with the scan's
    /// quals.
    fn get_plan(
        &self,
        cx: &dyn Cx,
        rel: &ForeignRel,
        path: Option<&ForeignPath>,
        quals: &[Expr],
    ) -> Result<ForeignPlan>;
    /// `IsForeignScanParallelSafe`.
    fn is_scan_parallel_safe(&self, _cx: &dyn Cx, _table: &ForeignTable) -> bool {
        false
    }

    // scan execution

    /// `BeginForeignScan` (never for EXPLAIN without ANALYZE).
    fn begin_scan(&self, cx: &dyn Cx, scan: &ScanDesc) -> Result<Box<dyn ForeignScan>>;
    /// `ExplainForeignScan`: the scan's extra properties.
    fn explain_scan(
        &self,
        _cx: &dyn Cx,
        _scan: &ScanDesc,
        _es: &mut dyn ExplainState,
    ) -> Result<()> {
        Ok(())
    }

    // ANALYZE, IMPORT FOREIGN SCHEMA

    /// `AnalyzeForeignTable`: the table's pages if it can be analyzed
    /// (`None`: ANALYZE skips it with a WARNING).
    fn analyze(&self, _cx: &dyn Cx, _table: &ForeignTable) -> Result<Option<u32>> {
        Ok(None)
    }
    /// `ImportForeignStatistics`: import the statistics of the table's
    /// columns `va_cols` (all if empty) instead of sampling, run as the
    /// table's owner; `Some(reltuples)` if it did (ANALYZE stops there),
    /// `None` to sample. Its messages go at INFO with `verbose`.
    fn import_statistics(
        &self,
        _cx: &dyn Cx,
        _table: &ForeignTable,
        _va_cols: &[String],
        _verbose: bool,
    ) -> Result<Option<f64>> {
        Ok(None)
    }
    /// The `AcquireSampleRowsFunc` [`Self::analyze`] stands for.
    fn acquire_sample_rows(
        &self,
        _cx: &dyn Cx,
        _table: &ForeignTable,
        _targrows: usize,
    ) -> Result<Sample> {
        Ok(Sample {
            rows: Vec::new(),
            total_rows: 0.0,
        })
    }
    /// `ImportForeignSchema`: the `CREATE FOREIGN TABLE` commands;
    /// `None` where the wrapper can't import.
    fn import_foreign_schema(
        &self,
        _cx: &dyn Cx,
        _stmt: &ImportSchema,
    ) -> Option<Result<Vec<String>>> {
        None
    }

    // modify

    /// The wrapper has `ExecForeignInsert`/`Update`/`Delete` (a foreign
    /// table of a wrapper without is not a result relation).
    fn can_modify(&self) -> bool {
        false
    }
    /// `AddForeignUpdateTargets`: the junk columns that identify a row to
    /// update or delete (postgres_fdw: `ctid`), as (name, column).
    fn add_update_targets(&self, _table: &ForeignTable, _op: Operation) -> Vec<(String, i16)> {
        Vec::new()
    }
    /// `PlanForeignModify`: the modify's `fdw_private`; `None` if the
    /// wrapper can't write (the statement is refused).
    fn plan_modify(&self, _cx: &dyn Cx, _m: &ModifyRel) -> Result<Option<Vec<String>>> {
        Ok(None)
    }
    /// `BeginForeignModify` / `BeginForeignInsert`.
    fn begin_modify(
        &self,
        _cx: &dyn Cx,
        table: &ForeignTable,
        _op: Operation,
        _private: &[String],
    ) -> Result<Box<dyn ForeignModify>> {
        Err(crate::error!(
            crate::sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot insert into foreign table \"%s\"",
            table.name.as_str()
        ))
    }
    /// `ExplainForeignModify`.
    fn explain_modify(
        &self,
        _cx: &dyn Cx,
        _private: &[String],
        _es: &mut dyn ExplainState,
    ) -> Result<()> {
        Ok(())
    }
    /// `PlanDirectModify`: the scan's new `fdw_private` if the wrapper does
    /// the statement itself.
    fn plan_direct_modify(&self, _cx: &dyn Cx, _d: &DirectRel) -> Result<Option<Vec<String>>> {
        Ok(None)
    }
    /// `BeginDirectModify` + `IterateDirectModify`: run it; the rows
    /// changed and the rows RETURNING reads (the table's columns; of a
    /// join, then [`DirectJoin::others`]' values). No rows: none were
    /// fetched, each row changed reads as all NULL.
    fn begin_direct_modify(
        &self,
        _cx: &dyn Cx,
        _scan: &ScanDesc,
    ) -> Result<(u64, Vec<Vec<Option<Datum>>>)> {
        Err(crate::error!(
            crate::sqlstate::FEATURE_NOT_SUPPORTED,
            "direct modification is not supported by this foreign-data wrapper"
        ))
    }
    /// The wrapper has `ExecForeignTruncate`.
    fn can_truncate(&self) -> bool {
        false
    }
    /// `ExecForeignTruncate` of tables of one server.
    fn exec_truncate(
        &self,
        _cx: &dyn Cx,
        _tables: &[&ForeignTable],
        _cascade: bool,
        _restart_seqs: bool,
    ) -> Result<()> {
        Ok(())
    }

    // pushdown

    /// `GetForeignJoinPaths`: paths doing the join remotely (sorted ones
    /// for [`JoinRel::useful_pathkeys`]).
    fn get_join_paths(&self, _cx: &dyn Cx, _j: &JoinRel) -> Result<Vec<ForeignPath>> {
        Ok(Vec::new())
    }
    /// `GetForeignUpperPaths`: paths doing the stage remotely too.
    fn get_upper_paths(&self, _cx: &dyn Cx, _u: &UpperRel) -> Result<Vec<ForeignPath>> {
        Ok(Vec::new())
    }
    /// `GetForeignPlan` of a join's or upper relation's path (one of
    /// [`Self::get_join_paths`]' or [`Self::get_upper_paths`]').
    fn get_rel_plan(
        &self,
        _cx: &dyn Cx,
        _path: &ForeignPath,
        _planner: &dyn Planner,
    ) -> Result<RelPlan> {
        Err(crate::error!(
            crate::sqlstate::INTERNAL_ERROR,
            "foreign-data wrapper has no join or upper relation plans"
        ))
    }
    /// The wrapper makes parameterized paths of `table` (a nested loop
    /// passing join columns as parameters; postgres_fdw: with
    /// `use_remote_estimate`): the planner asks [`Self::get_paths`] for
    /// them ([`PathCx::param_clauses`]) and considers merge-join orders
    /// for its sorted paths.
    fn param_paths(&self, _cx: &dyn Cx, _table: &ForeignTable) -> bool {
        false
    }
    /// `IsForeignPathAsyncCapable` of a scan of `table` (or a join or upper
    /// relation over it): an Append runs it asynchronously.
    fn is_async_capable(&self, _cx: &dyn Cx, _table: &ForeignTable) -> bool {
        false
    }
}

// --- the COPY FROM reader ---

/// Where [`Cx::copy_from`] reads.
#[derive(Clone, Debug)]
pub enum CopySource {
    File(String),
    /// A shell command's standard output.
    Program(String),
}

/// A COPY option (a `DefElem`): a string value, or a list of column names
/// (`force_not_null`, `force_null`, `convert_selectively`).
#[derive(Clone, Debug)]
pub enum CopyOption {
    Value(String, String),
    List(String, Vec<String>),
}

/// An open COPY FROM reader ([`Cx::copy_from`]).
pub struct CopyFrom {
    host: Box<dyn Any>,
}

impl CopyFrom {
    #[doc(hidden)]
    pub fn new(host: Box<dyn Any>) -> CopyFrom {
        CopyFrom { host }
    }
    #[doc(hidden)]
    pub fn host(&mut self) -> &mut dyn Any {
        &mut *self.host
    }
}

/// What [`Cx::copy_from_next`] read.
pub enum CopyNext {
    /// One value per column of the table (by attnum - 1).
    Row(Vec<Option<Datum>>),
    /// A row `ON_ERROR ignore` skipped.
    Skipped,
    Eof,
}

// --- helpers ---

/// `clamp_row_est`: a row estimate rounded, at least 1.
pub fn clamp_row_est(n: f64) -> f64 {
    if n.is_nan() || n > 1e100 {
        1e100
    } else if n <= 1.0 {
        1.0
    } else {
        n.round_ties_even()
    }
}

fn levenshtein(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, &cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// A validator's `invalid option "name"` error, with the hint of the
/// closest of the `valid` options (`initClosestMatch(.., 4)`,
/// `updateClosestMatch`, `getClosestMatch`).
pub fn invalid_option(name: &str, valid: &[&str]) -> crate::Error {
    let mut best: Option<(usize, &str)> = None;
    for &cand in valid {
        if name.is_empty() || name.len() > 255 {
            continue;
        }
        let d = levenshtein(name, cand);
        if d <= 4 && d <= name.len() / 2 && best.is_none_or(|b| d < b.0) {
            best = Some((d, cand));
        }
    }
    let e = crate::error!(
        crate::sqlstate::FDW_INVALID_OPTION_NAME,
        "invalid option \"%s\"",
        name
    );
    match (valid.is_empty(), best) {
        (false, Some((_, m))) => e.hint("Perhaps you meant the option \"%s\".", crate::args![m]),
        (false, None) => e,
        (true, _) => e.hint("There are no valid options in this context.", vec![]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closest_option_and_vars() {
        let e = invalid_option("filenam", &["filename", "program"]);
        assert!(format!("{e:?}").contains("filename"));
        let v = |attno| {
            Expr::Var(Var {
                rti: 1,
                attno,
                typid: 23,
                typmod: -1,
                collation: 0,
                levelsup: 0,
            })
        };
        let other = Expr::Other {
            typid: 16,
            typmod: -1,
            collation: 0,
            args: vec![v(2)],
        };
        let q = Expr::Bool {
            op: BoolOp::And,
            args: vec![v(1), other, v(3)],
        };
        let attnos: Vec<i16> = q.vars().iter().map(|v| v.attno).collect();
        assert_eq!(attnos, [1, 2, 3]);
        assert_eq!(clamp_row_est(2.5), 2.0);
    }
}
