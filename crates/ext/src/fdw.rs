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
//! **What this server does with it now** (P8-3c1): the planner builds the
//! plan before costing it, so [`Fdw::get_plan`] comes first (without a
//! path), then [`Fdw::get_rel_size`] and [`Fdw::get_paths`], whose first
//! path costs the scan; planning calls get a [`Cx`] without a session (GUCs
//! read as unset). A rescan begins a new scan. `fdw_exprs`
//! ([`ForeignPlan::exprs`]) must be empty. The modify, direct-modify,
//! truncate, join and upper entry points are defined but not called yet
//! for wrappers on this API: a foreign table of such a wrapper is not a
//! result relation (`cannot insert into foreign table`), and its joins and
//! aggregates run locally. postgres_fdw moves onto them next (P8-3c2).

use crate::hooks::{ExplainState, JoinType};
use crate::{Cx, Datum, Oid, Result};
use std::any::Any;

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
#[derive(Clone, Debug)]
pub struct Server {
    pub oid: Oid,
    pub name: String,
    pub server_type: Option<String>,
    pub version: Option<String>,
    pub options: Options,
}

/// `UserMapping`: the options for the current user (or PUBLIC) on a server.
#[derive(Clone, Debug)]
pub struct UserMapping {
    pub umid: Oid,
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

/// The planner's expression, as a wrapper sees it (quals, sort keys,
/// targets). Grows with the nodes wrappers need (postgres_fdw's deparser);
/// match with a `_` arm.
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
    /// `OpExpr` (and `DistinctExpr`/`NullIfExpr` are `Other` for now).
    Op {
        opno: Oid,
        funcid: Oid,
        result: Oid,
        collation: Oid,
        input_collation: Oid,
        args: Vec<Expr>,
    },
    Func {
        funcid: Oid,
        result: Oid,
        collation: Oid,
        input_collation: Oid,
        variadic: bool,
        args: Vec<Expr>,
    },
    Bool {
        op: BoolOp,
        args: Vec<Expr>,
    },
    /// `x IS [NOT] NULL`.
    NullTest {
        arg: Box<Expr>,
        is_null: bool,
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
    },
    /// A node not modelled yet: its result type and the columns it reads.
    Other {
        typid: Oid,
        vars: Vec<Var>,
    },
}

impl Expr {
    /// The columns the expression reads (`pull_varattnos` & co).
    pub fn vars(&self) -> Vec<&Var> {
        let mut out = Vec::new();
        self.walk_vars(&mut out);
        out
    }

    fn walk_vars<'a>(&'a self, out: &mut Vec<&'a Var>) {
        match self {
            Expr::Var(v) => out.push(v),
            Expr::Const { .. } | Expr::Param { .. } => {}
            Expr::Op { args, .. }
            | Expr::Func { args, .. }
            | Expr::Bool { args, .. }
            | Expr::ScalarArrayOp { args, .. } => args.iter().for_each(|a| a.walk_vars(out)),
            Expr::NullTest { arg, .. } | Expr::Relabel { arg, .. } => arg.walk_vars(out),
            Expr::Other { vars, .. } => out.extend(vars),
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

/// A scan of a foreign table as the planner has it (its `RelOptInfo`).
pub struct ForeignRel<'a> {
    pub table: &'a ForeignTable,
    /// The columns the scan returns (`attrs_used` of the reltarget; the
    /// quals' columns are in [`Fdw::get_plan`]'s quals).
    pub attrs: &'a [i16],
    /// `reltarget->width` (0 while the plan is built).
    pub width: i32,
    /// The table is the target of UPDATE/DELETE: rows are read FOR UPDATE.
    pub for_update: bool,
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
}

/// A sort key of a path (a `PathKey`): an expression, its sort operator,
/// NULLS FIRST.
#[derive(Clone, Debug, PartialEq)]
pub struct PathKey {
    pub expr: Expr,
    pub sortop: Oid,
    pub nulls_first: bool,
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
    /// The order its rows come in (empty: none).
    pub pathkeys: Vec<PathKey>,
    /// The range table indexes whose columns it needs as parameters
    /// (`required_outer`; empty: unparameterized).
    pub required_outer: Vec<usize>,
    /// `fdw_private` of the path, for [`Fdw::get_plan`].
    pub private: Vec<String>,
}

/// `GetForeignPlan`'s result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForeignPlan {
    /// The indexes of the quals the executor checks on the wrapper's rows
    /// (the others are the wrapper's: `fdw_recheck_quals`).
    pub local_quals: Vec<usize>,
    /// `fdw_private`, given back at execution ([`ScanDesc::private`]).
    pub private: Vec<String>,
    /// `fdw_exprs`: expressions evaluated when the scan begins, their
    /// values in [`ScanDesc::params`].
    pub exprs: Vec<Expr>,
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
/// wrapper's paths exist for (their [`ForeignPath::private`]).
pub struct JoinRel<'a> {
    pub jointype: JoinType,
    /// The base relations (range table index, table) on each side.
    pub outer: &'a [(usize, &'a ForeignTable)],
    pub inner: &'a [(usize, &'a ForeignTable)],
    pub outer_private: &'a [String],
    pub inner_private: &'a [String],
    /// The join's clauses, each with whether it is pushed down to the
    /// join (not an outer join's ON clause).
    pub clauses: &'a [(Expr, bool)],
    pub rows: f64,
    pub costs: CostParams,
}

/// What `GetForeignUpperPaths` is given: the stage, the path of the
/// relation below it (the wrapper's scan or join), and the stage's
/// expressions (grouping keys, aggregates, HAVING, sort keys, LIMIT).
pub struct UpperRel<'a> {
    pub stage: UpperStage,
    pub input: &'a ForeignPath,
    /// The output target (`reltarget`), each with its `ressortgroupref`.
    pub target: &'a [(Expr, u32)],
    pub having: &'a [Expr],
    pub sort: &'a [PathKey],
    /// OFFSET and LIMIT.
    pub limit: Option<(Option<&'a Expr>, Option<&'a Expr>)>,
    pub rows: f64,
    pub costs: CostParams,
}

// --- execution ---

/// A foreign scan as the executor starts it.
pub struct ScanDesc<'a> {
    pub table: &'a ForeignTable,
    /// The columns it returns (the others may be NULL).
    pub attrs: &'a [i16],
    /// [`ForeignPlan::private`].
    pub private: &'a [String],
    /// The values of [`ForeignPlan::exprs`], with their types.
    pub params: &'a [(Oid, Option<Datum>)],
}

/// `ForeignScanState`'s wrapper part (`fdw_state`).
pub trait ForeignScan {
    /// `IterateForeignScan`: the next row (one value per column of the
    /// table), `None` at the end.
    fn iterate(&mut self, cx: &dyn Cx) -> Result<Option<Vec<Option<Datum>>>>;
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
}

/// An UPDATE or DELETE the wrapper may do itself (`PlanDirectModify`):
/// one foreign table, its rows from one scan of it.
pub struct DirectRel<'a> {
    pub table: &'a ForeignTable,
    pub operation: Operation,
    /// UPDATE: the columns SET and their new values.
    pub set: &'a [(i16, Expr)],
    pub returning: &'a [i16],
    /// The scan's [`ForeignPlan::private`].
    pub scan_private: &'a [String],
    pub quals: &'a [Expr],
}

/// `ForeignModifyState` (`ri_FdwState`).
pub trait ForeignModify {
    /// `GetForeignModifyBatchSize`: rows per [`Self::insert_batch`].
    fn batch_size(&self) -> usize {
        1
    }
    /// `ExecForeignInsert`: the row as inserted (for RETURNING), `None` if
    /// none was.
    fn insert(&mut self, cx: &dyn Cx, row: &[Option<Datum>]) -> Result<Option<Vec<Option<Datum>>>>;
    /// `ExecForeignBatchInsert`.
    fn insert_batch(
        &mut self,
        cx: &dyn Cx,
        rows: &[Vec<Option<Datum>>],
    ) -> Result<Vec<Option<Vec<Option<Datum>>>>> {
        rows.iter().map(|r| self.insert(cx, r)).collect()
    }
    /// `ExecForeignUpdate`: `junk` is the row identity
    /// [`Fdw::add_update_targets`] asked for.
    fn update(
        &mut self,
        cx: &dyn Cx,
        junk: &[Option<Datum>],
        row: &[Option<Datum>],
    ) -> Result<Option<Vec<Option<Datum>>>>;
    /// `ExecForeignDelete`.
    fn delete(&mut self, cx: &dyn Cx, junk: &[Option<Datum>])
    -> Result<Option<Vec<Option<Datum>>>>;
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
    /// `GetForeignPaths`: the scan's paths (the cheapest first).
    fn get_paths(&self, cx: &dyn Cx, rel: &ForeignRel, p: &PathCx) -> Result<Vec<ForeignPath>>;
    /// `GetForeignPlan` of `path` with the scan's quals.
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
    /// changed and the rows RETURNING reads.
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
    /// `ExecForeignTruncate` of tables of one server; `None`: not
    /// supported (`cannot truncate foreign table`).
    fn exec_truncate(
        &self,
        _cx: &dyn Cx,
        _tables: &[&ForeignTable],
        _cascade: bool,
        _restart_seqs: bool,
    ) -> Option<Result<()>> {
        None
    }

    // pushdown

    /// `GetForeignJoinPaths`: a path doing the join remotely.
    fn get_join_paths(&self, _cx: &dyn Cx, _j: &JoinRel) -> Result<Option<ForeignPath>> {
        Ok(None)
    }
    /// `GetForeignUpperPaths`: a path doing the stage remotely too.
    fn get_upper_paths(&self, _cx: &dyn Cx, _u: &UpperRel) -> Result<Option<ForeignPath>> {
        Ok(None)
    }
    /// `IsForeignPathAsyncCapable`.
    fn is_async_capable(&self, _path: &ForeignPath) -> bool {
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
            vars: vec![Var {
                rti: 1,
                attno: 2,
                typid: 23,
                typmod: -1,
                collation: 0,
                levelsup: 0,
            }],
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
