//! The foreign-data wrapper API (src/include/foreign/fdwapi.h,
//! foreign/foreign.c `GetFdwRoutine*`): what the planner, the executor,
//! EXPLAIN and ANALYZE call to scan a foreign table.
//!
//! A wrapper's handler function (`LANGUAGE C`, bound by its contrib
//! module's script) maps to a static [`FdwRoutine`] ([`routine`]). A scan
//! of a foreign table is a [`Plan::SeqScan`](crate::nodes::Plan::SeqScan)
//! with [`ForeignScan`] set: the Estimator costs it with
//! [`FdwRoutine::get_rel_size`] and [`FdwRoutine::get_paths`], the planner
//! makes it with [`FdwRoutine::get_plan`], the executor reads its rows
//! from [`FdwRoutine::begin_scan`]'s state.
//!
//! The scan subset only: the update, join and upper-relation pushdown
//! callbacks (postgres_fdw's) are methods to add with default bodies;
//! without them a foreign table can't be a result relation
//! ([`check_valid_result_rel`]). `ReScanForeignScan`: the executor
//! re-initializes a rescanned node, so a rescan is a new `begin_scan`.

pub(crate) mod file_fdw;
pub(crate) mod postgres_fdw;

use crate::exec::ExecCx;
use crate::exec::expr::Row;
use crate::nodes::{CmdType, Expr, ForeignScan, Plan};
use crate::plan::cost::{Params, QualCost};
use catalog::CatalogSnapshot;
use errors::{PgError, Result, error, sqlstate};
use storage::Oid;

/// What the planner knows of a foreign table scan (a `RelOptInfo` of it).
pub(crate) struct ForeignRel<'a> {
    pub cat: &'a CatalogSnapshot,
    pub relid: Oid,
    /// The columns the scan returns ([`crate::nodes::Plan::SeqScan`]'s
    /// `cols`: those used above it and by its quals).
    pub cols: &'a [i16],
    /// `reltarget->width`.
    pub width: i32,
    /// The locking clause of the remote query: `" FOR UPDATE"` for the
    /// target of an UPDATE/DELETE (`deparseLockingClause`), or empty.
    pub lock: &'static str,
}

/// What the planner knows of a foreign result relation
/// (`PlanForeignModify`'s arguments).
pub(crate) struct ModifyRel<'a> {
    pub cat: &'a CatalogSnapshot,
    pub relid: Oid,
    pub operation: CmdType,
    /// UPDATE: the columns SET, as this table's attnums.
    pub updated: Vec<i16>,
    /// The columns RETURNING and the check options read (0: the whole
    /// row), as this table's attnums.
    pub returning: Vec<i16>,
    /// INSERT ... ON CONFLICT DO NOTHING.
    pub do_nothing: bool,
    /// No RETURNING and no check options (a batch of rows may go at once).
    pub plain: bool,
    /// UPDATE: the executor has the old row whole (`wholerow`), so the
    /// new row's other columns are the old values. ponytail: not for an
    /// inheritance member (no per-member `wholerow` row identity yet).
    pub old_row: bool,
}

/// What `PlanDirectModify` is given: an UPDATE or DELETE of one foreign
/// table whose rows come from one scan of it.
pub(crate) struct DirectRel<'a> {
    pub cat: &'a CatalogSnapshot,
    pub relid: Oid,
    pub operation: CmdType,
    /// UPDATE: the columns SET and their new values.
    pub set: Vec<(i16, &'a Expr)>,
    /// The columns RETURNING reads (0: the whole row).
    pub returning: Vec<i16>,
    /// The scan's `fdw_private` (from [`FdwRoutine::get_plan`]).
    pub scan: &'a [String],
}

/// `ForeignModifyState`: a foreign result relation's wrapper state
/// (`ri_FdwState`).
pub(crate) trait ForeignModifyState {
    /// `ExecForeignInsert`/`Update`/`Delete`: `ctid` is the old row's
    /// (UPDATE, DELETE), `row` the new one (INSERT, UPDATE: every column
    /// by attnum - 1, the ones not SET may be NULL). `None`: no row was
    /// changed; else the row RETURNING reads (the remote's, or `row`).
    fn exec(
        &mut self,
        cx: &ExecCx,
        op: CmdType,
        ctid: Option<&types::Datum>,
        row: &Row,
    ) -> Result<Option<Row>>;
    /// `EndForeignModify`.
    fn end(&mut self, cx: &ExecCx) -> Result<()>;
}

/// `GetForeignRelSize`'s estimates: the rows the scan reads before its
/// quals (the planner applies their selectivity) and what the wrapper
/// keeps for costing its paths.
pub(crate) struct RelSize {
    pub tuples: f64,
    pub pages: f64,
}

/// The session a statement is planned in, for wrappers that ask the
/// remote server for estimates while planning (postgres_fdw's
/// `use_remote_estimate`): its connections, and the estimates got so far
/// by remote query (`None`: the query failed).
pub struct PlanCx<'a> {
    pub cat: &'a CatalogSnapshot,
    pub env: crate::exec::typeio::Env<'a>,
    pub cache: std::cell::RefCell<std::collections::HashMap<String, Option<RemoteEst>>>,
    /// The first error asking failed with (the planner raises it).
    pub error: std::cell::RefCell<Option<PgError>>,
}

/// A remote server's estimates of a query: rows, width, startup and
/// total cost.
#[derive(Clone, Copy)]
pub struct RemoteEst {
    pub rows: f64,
    pub width: i32,
    pub startup: f64,
    pub total: f64,
}

impl<'a> PlanCx<'a> {
    pub(crate) fn new(cat: &'a CatalogSnapshot, env: crate::exec::typeio::Env<'a>) -> Self {
        PlanCx {
            cat,
            env,
            cache: Default::default(),
            error: Default::default(),
        }
    }

    /// The error a remote estimate failed with, if any.
    pub(crate) fn take_error(&self) -> Result<()> {
        self.error.borrow_mut().take().map_or(Ok(()), Err)
    }
}

/// A `ForeignPath`'s costs.
pub(crate) struct ForeignPath {
    pub startup: f64,
    pub total: f64,
    /// The rows and width it returns where the wrapper knows them (the
    /// remote server's estimates); else the planner's.
    pub rows: Option<(f64, i32)>,
}

/// `ForeignScanState`'s wrapper part (`fdw_state`).
pub(crate) trait ForeignScanState {
    /// `IterateForeignScan`: the next row, every column of the table by
    /// attnum - 1; `None` at the end.
    fn iterate(&mut self, cx: &ExecCx) -> Result<Option<Row>>;
    /// The `ctid` of the row [`Self::iterate`] returned last, if the
    /// wrapper fetches it (`ForeignScan`'s `ctid` junk column).
    fn ctid(&self) -> Option<types::Datum> {
        None
    }
    /// `EndForeignScan`, after the last row.
    fn end(&mut self, cx: &ExecCx) -> Result<()>;
}

/// A relation's `fdw_private` for join and upper relation pushdown: the
/// wrapper's state of a base or join relation it may push down.
pub(crate) type RelPrivate = std::rc::Rc<dyn std::any::Any>;

/// A base relation's scan as join pushdown sees it (`GetForeignRelSize`'s
/// `fdw_private`).
pub(crate) struct BaseRel<'a> {
    pub rel: ForeignRel<'a>,
    pub rti: usize,
    /// The scan's quals the wrapper checks, and the ones left to the
    /// executor (`remote_conds`, `local_conds`).
    pub remote: &'a [Expr],
    pub local: &'a [Expr],
    /// The scan's plan node part.
    pub scan: &'a ForeignScan,
    /// The scan's rows (after all its quals), and its quals' cost.
    pub rows: f64,
    pub restrict: QualCost,
    pub cp: &'a Params,
}

/// What `GetForeignJoinPaths` is given: one join relation, from its first
/// pair of input relations.
pub(crate) struct JoinRel<'a> {
    pub cat: &'a CatalogSnapshot,
    pub est: &'a crate::explain::Estimator<'a>,
    pub cp: &'a Params,
    pub jointype: parser::ast::JoinType,
    pub outer: &'a RelPrivate,
    pub inner: &'a RelPrivate,
    /// The join's restriction clauses, each with whether it is pushed
    /// down to the join (`RINFO_IS_PUSHED_DOWN`: not an outer join's ON
    /// clause).
    pub restrict: Vec<(&'a Expr, bool)>,
    /// The join relation's rows.
    pub rows: f64,
    /// A PlaceHolderVar is evaluated inside the join (not at its top).
    pub phv_inside: bool,
    /// `relation_index` (subquery aliases).
    pub index: usize,
    /// The columns a relation (by its base relations) returns, as for
    /// [`FdwRoutine::get_join_plan`].
    pub target: &'a dyn Fn(&std::collections::BTreeSet<usize>) -> Vec<Expr>,
    /// The query level for `est`.
    pub lvl: usize,
}

/// An ORDER BY key of the query (a `PathKey` of `sort_pathkeys`).
pub(crate) struct SortSpec<'a> {
    pub expr: &'a Expr,
    pub sortop: Oid,
    pub nulls_first: bool,
}

/// What `GetForeignUpperPaths` (`UPPERREL_ORDERED`, `UPPERREL_FINAL`) is
/// given: a scan or join doing the whole query level, and the ORDER BY and
/// LIMIT above it.
pub(crate) struct FinalRel<'a> {
    pub cat: &'a CatalogSnapshot,
    pub cp: &'a Params,
    /// One of its foreign tables, and a join's base relations (empty: a
    /// scan of `relid`).
    pub relid: Oid,
    pub rels: &'a [(usize, Oid)],
    pub scan: &'a ForeignScan,
    /// Its estimates: startup and total cost, rows; its width.
    pub cost: (f64, f64, f64),
    pub width: i32,
    /// A grouping's ([`FdwRoutine::push_group`]'s scan): whether it is
    /// sortable by GROUP BY with the ORDER BY a prefix of its keys.
    pub group_sorted: Option<bool>,
    /// It has quals the executor checks (`local_conds`).
    pub local: bool,
    pub sort: Vec<SortSpec<'a>>,
    /// OFFSET and LIMIT, and their estimates (`offset_est`, `count_est`).
    pub limit: Option<(Option<&'a Expr>, Option<&'a Expr>)>,
    pub limit_est: (f64, f64),
    /// FETCH FIRST ... WITH TIES.
    pub ties: bool,
}

/// What `GetForeignUpperPaths` (`UPPERREL_GROUP_AGG`) is given: a scan or
/// join doing the whole FROM list, and the grouping above it.
pub(crate) struct GroupRel<'a> {
    pub cat: &'a CatalogSnapshot,
    pub est: &'a crate::explain::Estimator<'a>,
    pub cp: &'a Params,
    /// The query level for `est`.
    pub lvl: usize,
    /// One of its foreign tables, and a join's base relations (empty: a
    /// scan of `relid`).
    pub relid: Oid,
    pub rels: &'a [(usize, Oid)],
    pub scan: &'a ForeignScan,
    /// Its estimates: startup and total cost, rows.
    pub cost: (f64, f64, f64),
    /// It has quals the executor checks (`local_conds`).
    pub local: bool,
    /// The grouping target's expressions, each with its GROUP BY item's
    /// `ressortgroupref` (0: not one).
    pub target: Vec<(&'a Expr, u32)>,
    /// HAVING, as a list of conditions.
    pub having: Vec<Expr>,
    /// The GROUP BY items as written (`groupClause`), by ref.
    pub group: Vec<u32>,
    /// The groups estimated (`estimate_num_groups` of the processed GROUP
    /// BY), how many keys that is, and the aggregates' transition and
    /// final costs (`get_agg_clause_costs`).
    pub groups: f64,
    pub ngroup_cols: usize,
    pub trans: QualCost,
    pub fin: QualCost,
    /// The eval costs of the grouping's input target (its GROUP BY
    /// expressions) and of its own target (`reltarget->cost`).
    pub input_target: QualCost,
    pub target_cost: QualCost,
}

/// The wrapper's scan of a grouping ([`FdwRoutine::push_group`]).
pub(crate) struct GroupPlan {
    pub scan: ForeignScan,
    /// `fdw_scan_tlist`: what each output column is.
    pub tlist: Vec<Expr>,
    /// The HAVING conditions the executor checks.
    pub local: Vec<Expr>,
    /// Startup and total cost, rows.
    pub cost: (f64, f64, f64),
}

/// `FdwRoutine`: a wrapper's callbacks.
pub(crate) trait FdwRoutine: Sync {
    /// `GetForeignRelSize`.
    fn get_rel_size(&self, rel: &ForeignRel) -> RelSize;

    /// `GetForeignPaths`: the scan's paths, `rows` its rows after the
    /// quals, `restrict` their cost. ponytail: the planner takes the
    /// first (the wrappers have one, unparameterized and unsorted).
    /// `retrieved`: the rows it fetches (before the local quals); `scan`:
    /// the path's plan (sorted: one of [`Self::sorted_scan`]'s).
    fn get_paths(
        &self,
        rel: &ForeignRel,
        size: &RelSize,
        restrict: QualCost,
        retrieved: f64,
        cp: &Params,
        scan: &ForeignScan,
    ) -> Vec<ForeignPath>;

    /// `GetForeignPaths`' paths with pathkeys: `scan` returning its rows
    /// sorted on `keys`, if the wrapper can (costed by [`Self::get_paths`]
    /// or [`Self::remote_paths`]).
    fn sorted_scan(
        &self,
        _cat: &CatalogSnapshot,
        _relid: Oid,
        _scan: &ForeignScan,
        _local: bool,
        _keys: &[SortSpec],
    ) -> Option<ForeignScan> {
        None
    }

    /// `GetForeignRelSize` and `GetForeignPaths` from the remote server's
    /// estimates of `scan` (postgres_fdw's `use_remote_estimate`): the
    /// rows, width and path; `local`: the selectivity and cost of the
    /// quals the executor checks. `None`: use [`Self::get_paths`].
    fn remote_paths(
        &self,
        _pcx: &PlanCx,
        _rel: &ForeignRel,
        _scan: &ForeignScan,
        _local: (f64, QualCost),
        _cp: &Params,
    ) -> Option<(f64, i32, ForeignPath)> {
        None
    }

    /// `GetForeignPlan`: the quals the executor checks on the wrapper's
    /// rows (the rest are the wrapper's), its `fdw_private` and `fdw_exprs`.
    #[allow(clippy::type_complexity)]
    fn get_plan(
        &self,
        rel: &ForeignRel,
        quals: Vec<Expr>,
    ) -> Result<(Vec<Expr>, Vec<String>, Vec<Expr>)>;

    /// `BeginForeignScan` (never for EXPLAIN without ANALYZE).
    fn begin_scan(
        &self,
        cx: &ExecCx,
        relid: Oid,
        cols: &[i16],
        scan: &ForeignScan,
        args: &[(Oid, Option<types::Datum>)],
    ) -> Result<Box<dyn ForeignScanState>>;

    /// `ExplainForeignScan`: its extra lines; `names` gives a range table
    /// index's table and EXPLAIN's name for it (a join's `Relations`).
    #[allow(clippy::too_many_arguments)]
    fn explain_scan(
        &self,
        cat: &CatalogSnapshot,
        relid: Oid,
        scan: &ForeignScan,
        costs: bool,
        verbose: bool,
        names: &dyn Fn(usize) -> (Oid, String),
        out: &mut crate::explain::format::Out,
    );

    /// The `fdw_private` of a base relation's scan for join pushdown
    /// (`None`: it can't be joined remotely).
    fn base_private(&self, _b: &BaseRel) -> Option<RelPrivate> {
        None
    }

    /// `GetForeignUpperPaths` of the ORDER BY and LIMIT stages: the scan
    /// doing them too, and its estimates (startup and total cost, rows).
    fn push_final(&self, _f: &FinalRel) -> Option<(ForeignScan, (f64, f64, f64))> {
        None
    }

    /// `GetForeignUpperPaths` of the grouping stage: the scan doing the
    /// grouping and aggregation too.
    fn push_group(&self, _g: &GroupRel) -> Option<GroupPlan> {
        None
    }

    /// `GetForeignJoinPaths`: the join relation's `fdw_private` and its
    /// path, if the wrapper can do the join.
    fn get_join_paths(&self, _j: &JoinRel) -> Option<(RelPrivate, ForeignPath)> {
        None
    }

    /// `GetForeignJoinPaths`' paths with pathkeys: the join relation's
    /// (`private`, from [`Self::get_join_paths`]) sorted on `keys` (each
    /// key: its equivalence class's members there, sort operator, NULLS
    /// FIRST).
    fn sorted_join(
        &self,
        _j: &JoinRel,
        _private: &RelPrivate,
        _keys: &[(Vec<&Expr>, Oid, bool)],
    ) -> Option<(RelPrivate, ForeignPath)> {
        None
    }

    /// `GetForeignPlan` of a join relation: its quals the executor checks,
    /// `fdw_private` and `fdw_exprs`; `target` gives the columns a
    /// relation (by its base relations) returns, the join's first.
    #[allow(clippy::type_complexity)]
    fn get_join_plan(
        &self,
        _cat: &CatalogSnapshot,
        _private: &RelPrivate,
        _target: &dyn Fn(&std::collections::BTreeSet<usize>) -> Vec<Expr>,
    ) -> (Vec<Expr>, Vec<String>, Vec<Expr>) {
        unreachable!("get_join_paths returned no path")
    }

    /// Whether `GetForeignPaths` of `relid` builds parameterized paths
    /// (making its class-made join clauses, its member first:
    /// `generate_implied_equalities_for_column`).
    fn param_paths(&self, _cat: &CatalogSnapshot, _relid: Oid) -> bool {
        false
    }

    /// `IsForeignPathAsyncCapable` of a scan of `relid` (or a join or
    /// upper relation over it).
    fn is_async_capable(&self, _cat: &CatalogSnapshot, _relid: Oid) -> bool {
        false
    }

    /// `ImportForeignSchema`: the CREATE FOREIGN TABLE commands for the
    /// remote schema; `None` where the wrapper can't.
    fn import_schema(
        &self,
        _cx: &ExecCx,
        _stmt: &parser::ast::ImportForeignSchemaStmt,
        _serverid: Oid,
    ) -> Option<Result<Vec<String>>> {
        None
    }

    /// Whether the wrapper has `ExecForeignTruncate`.
    fn can_truncate(&self) -> bool {
        false
    }

    /// `ExecForeignTruncate`: truncate `relids`, all of one server.
    fn exec_truncate(
        &self,
        _cx: &ExecCx,
        _relids: &[Oid],
        _cascade: bool,
        _restart_seqs: bool,
    ) -> Result<()> {
        unreachable!("can_truncate returned false")
    }

    /// `PlanForeignModify`: the `fdw_private` of a result relation of the
    /// statement; `None` where the wrapper can't write (`CheckValidResultRel`
    /// then refuses the statement).
    fn plan_modify(&self, _m: &ModifyRel) -> Result<Option<Vec<String>>> {
        Ok(None)
    }

    /// Whether the wrapper has `ExecForeignInsert`/`Update`/`Delete`.
    fn can_modify(&self) -> bool {
        false
    }

    /// `PlanDirectModify`: the `fdw_private` of a scan that does the
    /// UPDATE or DELETE itself, or `None` if the wrapper can't.
    fn plan_direct(&self, _d: &DirectRel) -> Option<Vec<String>> {
        None
    }

    /// `BeginDirectModify`, `IterateDirectModify`: run the statement; the
    /// rows changed and the rows RETURNING reads (every column by
    /// attnum - 1; the ones not returned NULL).
    fn exec_direct(
        &self,
        _cx: &ExecCx,
        _relid: Oid,
        _private: &[String],
        _args: &[(Oid, Option<types::Datum>)],
    ) -> Result<(u64, Vec<Row>)> {
        unreachable!("plan_direct returned no plan")
    }

    /// `BeginForeignModify` (never for EXPLAIN without ANALYZE).
    fn begin_modify(
        &self,
        _cx: &ExecCx,
        _relid: Oid,
        _op: CmdType,
        _private: &[String],
    ) -> Result<Box<dyn ForeignModifyState>> {
        unreachable!("plan_modify returned no plan")
    }

    /// `ExplainForeignModify`.
    fn explain_modify(
        &self,
        _private: &[String],
        _verbose: bool,
        _out: &mut crate::explain::format::Out,
    ) {
    }

    /// `AnalyzeForeignTable`: the table's pages if it can be analyzed.
    fn analyze_table(&self, _cat: &CatalogSnapshot, _relid: Oid) -> Result<Option<u32>> {
        Ok(None)
    }

    /// The table's pages where [`FdwRoutine::analyze_table`] can't tell
    /// without a session (postgres_fdw asks the remote server).
    fn analyze_pages(&self, _cx: &ExecCx, _relid: Oid) -> Result<Option<u32>> {
        Ok(None)
    }

    /// The `AcquireSampleRowsFunc` [`FdwRoutine::analyze_table`] stands
    /// for: up to `targrows` rows at random, and the table's rows.
    fn acquire_sample_rows(
        &self,
        _cx: &ExecCx,
        _relid: Oid,
        _targrows: usize,
    ) -> Result<(Vec<Row>, f64)> {
        Ok((Vec::new(), 0.0))
    }
}

/// `GetFdwRoutine`: the routine of handler function `handler`.
pub(crate) fn routine(cat: &CatalogSnapshot, handler: Oid) -> Result<&'static dyn FdwRoutine> {
    match cat.proc(handler) {
        Some(p)
            if p.prolang == 13
                && p.probin
                    .as_deref()
                    .is_some_and(|l| contrib::library_stem(l) == "file_fdw")
                && p.prosrc == "file_fdw_handler" =>
        {
            Ok(&file_fdw::FileFdw)
        }
        Some(p)
            if p.prolang == 13
                && p.probin
                    .as_deref()
                    .is_some_and(|l| contrib::library_stem(l) == "postgres_fdw")
                && p.prosrc == "postgres_fdw_handler" =>
        {
            Ok(&postgres_fdw::PostgresFdw)
        }
        _ => Err(crate::foreigncmds::call_handler(cat, handler)),
    }
}

/// createplan.c create_append_plan's async part, over the plan of one
/// query level: each child of a plain Append (no pathkeys, more than one
/// child) that is a foreign scan its wrapper can run asynchronously is
/// marked async-capable (`mark_async_capable_plan`; a gating Result or a
/// projection Result over the scan stops it, a trivial subquery scan
/// doesn't). Stock also requires the Append not parallel-safe: a wrapper
/// with async scans (postgres_fdw) has no parallel-safe ones, so an
/// Append over one never is.
pub(crate) fn mark_async_append(cat: &CatalogSnapshot, p: &mut Plan) {
    if let Plan::Append {
        children,
        merge,
        ordered: false,
        ..
    } = p
        && merge.is_empty()
        && children.len() > 1
    {
        for c in children.iter_mut() {
            let (relid, f) = match crate::explain::shown_mut(c) {
                Plan::SeqScan {
                    relid,
                    fdw: Some(f),
                    ..
                } => (*relid, f),
                Plan::ForeignRel { relid, fdw, .. } => (*relid, fdw),
                _ => continue,
            };
            // postgresPlanDirectModify unsets it for a direct modify
            f.async_capable = f.operation.is_none()
                && routine_by_relid(cat, relid).is_ok_and(|r| r.is_async_capable(cat, relid));
        }
    }
    for c in same_level_children_mut(p) {
        mark_async_append(cat, c);
    }
}

/// [`crate::explain::same_level_children`], mutably.
fn same_level_children_mut(p: &mut Plan) -> Vec<&mut Plan> {
    match p {
        Plan::Result { child, .. }
        | Plan::ProjectSet { child, .. }
        | Plan::FunctionScan { child, .. }
        | Plan::TableFuncScan { child, .. } => child.iter_mut().map(|c| &mut **c).collect(),
        Plan::Project { child, .. }
        | Plan::Hash { child, .. }
        | Plan::Material { child, .. }
        | Plan::Memoize { child, .. }
        | Plan::Gather { child, .. }
        | Plan::Unique { child, .. }
        | Plan::Sort { child, .. }
        | Plan::Limit { child, .. }
        | Plan::LockRows { child, .. }
        | Plan::Agg { child, .. }
        | Plan::WindowAgg { child, .. }
        | Plan::ModifyTable { child, .. }
        | Plan::SubqueryScan {
            child, level: None, ..
        } => vec![&mut **child],
        Plan::NestLoop { outer, inner, .. }
        | Plan::HashJoin { outer, inner, .. }
        | Plan::MergeJoin { outer, inner, .. } => vec![&mut **outer, &mut **inner],
        Plan::Append { children, .. }
        | Plan::BitmapAnd { children, .. }
        | Plan::BitmapOr { children, .. } => children.iter_mut().collect(),
        Plan::BitmapHeapScan { bitmap, .. } => vec![&mut **bitmap],
        Plan::SetOp { left, right, .. } => vec![&mut **left, &mut **right],
        Plan::RecursiveUnion { nonrec, rec, .. } => vec![&mut **nonrec, &mut **rec],
        _ => Vec::new(),
    }
}

/// [`FdwRoutine::param_paths`] of foreign table `relid` (false: not one).
pub(crate) fn param_paths(cat: &CatalogSnapshot, relid: Oid) -> bool {
    cat.rel(relid).is_some_and(|r| r.relkind == b'f')
        && routine_by_relid(cat, relid).is_ok_and(|r| r.param_paths(cat, relid))
}

/// `GetFdwRoutineByRelId`.
pub(crate) fn routine_by_relid(
    cat: &CatalogSnapshot,
    relid: Oid,
) -> Result<&'static dyn FdwRoutine> {
    let fdw = cat
        .foreign_table(relid)
        .and_then(|f| cat.server_by_oid(f.ftserver))
        .and_then(|s| cat.fdw_by_oid(s.srvfdw));
    match fdw {
        Some(f) if f.fdwhandler == 0 => Err(crate::foreigncmds::no_handler_error(&f.fdwname)),
        Some(f) => routine(cat, f.fdwhandler),
        None => Err(error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for foreign table %u", relid
        )),
    }
}

/// A validator: (catalogs, user, session (for WARNINGs), options, the
/// catalog they are for).
pub(crate) type Validator =
    fn(&CatalogSnapshot, Oid, &crate::Session, &[String], Oid) -> Result<()>;

/// The validator function `prosrc` of a wrapper we implement, if it is one.
pub(crate) fn validator(prosrc: &str) -> Option<Validator> {
    match prosrc {
        "file_fdw_validator" => Some(file_fdw::validator as _),
        "postgres_fdw_validator" => Some(postgres_fdw::option::validator as _),
        "dblink_fdw_validator" => Some(crate::dblink::fdw_validator as _),
        _ => None,
    }
}

/// A scan of `relid` with quals `qual`: for a foreign table, its plan
/// node's quals and [`ForeignScan`] (`create_foreignscan_plan`).
pub(crate) fn scan_node(
    cat: &CatalogSnapshot,
    relid: Oid,
    cols: &[i16],
    qual: Vec<Expr>,
    lock: &'static str,
) -> Result<(Vec<Expr>, Option<Box<ForeignScan>>)> {
    if cat.rel(relid).is_none_or(|r| r.relkind != b'f') {
        return Ok((qual, None));
    }
    let r = routine_by_relid(cat, relid)?;
    let rel = ForeignRel {
        cat,
        relid,
        cols,
        width: 0,
        lock,
    };
    let (local, private, exprs) = r.get_plan(&rel, qual.clone())?;
    let remote = qual.into_iter().filter(|q| !local.contains(q)).collect();
    Ok((
        local,
        Some(Box::new(ForeignScan {
            private,
            exprs,
            operation: None,
            remote,
            cost: None,
            sorted: false,
            async_capable: false,
        })),
    ))
}

/// plancat.c `get_relation_info`: access to non-system foreign tables is
/// restricted by `restrict_nonsystem_relation_kind` (checked when the
/// statement starts running, ponytail: not when it is planned).
pub(crate) fn check_restricted(cx: &ExecCx, relid: Oid) -> Result<()> {
    let restricted = cx.io.env.is_some_and(|e| {
        e.guc
            .guc()
            .str("restrict_nonsystem_relation_kind")
            .split(',')
            .any(|t| t.trim().eq_ignore_ascii_case("foreign-table"))
    });
    if restricted && relid >= storage::xact::FIRST_NORMAL_OBJECT_ID {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "access to non-system foreign table is restricted"
        ));
    }
    Ok(())
}

/// Is `p` (under a projection) one foreign scan, the scan/join relation of
/// the whole query level?
pub(crate) fn scans_all(mut p: &crate::nodes::Plan) -> bool {
    use crate::nodes::Plan;
    if let Plan::Result {
        qual,
        child: Some(c),
        ..
    } = p
        && qual.is_empty()
    {
        p = c;
    }
    matches!(p, Plan::SeqScan { fdw: Some(f), .. } if f.operation.is_none())
}

/// Is `child`, the input of a ModifyTable, a direct modify scan?
pub(crate) fn is_direct(child: &crate::nodes::Plan) -> bool {
    matches!(child, crate::nodes::Plan::SeqScan { fdw: Some(f), .. } if f.operation.is_some())
}

/// `BeginForeignInsert` (COPY and tuple routing): the wrapper's state for
/// inserting into foreign table `relid`.
pub(crate) fn begin_insert(cx: &ExecCx, relid: Oid) -> Result<Box<dyn ForeignModifyState>> {
    let cat = cx.io.cat;
    let r = routine_by_relid(cat, relid)?;
    let m = ModifyRel {
        cat,
        relid,
        operation: CmdType::Insert,
        updated: Vec::new(),
        returning: Vec::new(),
        do_nothing: false,
        plain: true,
        old_row: true,
    };
    match r.plan_modify(&m)? {
        Some(private) => r.begin_modify(cx, relid, CmdType::Insert, &private),
        None => Err(result_rel_error(cat, relid, CmdType::Insert)),
    }
}

/// `CheckValidResultRel` of foreign table `relid`: its error (no wrapper
/// here has `ExecForeignInsert`/`Update`/`Delete`).
pub(crate) fn result_rel_error(cat: &CatalogSnapshot, relid: Oid, op: CmdType) -> PgError {
    if let Err(e) = routine_by_relid(cat, relid) {
        return e;
    }
    let name = cat.rel(relid).map_or("", |r| r.relname.as_str());
    match op {
        CmdType::Insert => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot insert into foreign table \"%s\"", name
        ),
        CmdType::Update => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot update foreign table \"%s\"", name
        ),
        _ => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot delete from foreign table \"%s\"", name
        ),
    }
}

/// `CheckValidResultRel` of a ModifyTable's foreign result relations, at
/// executor start (`ExecInitModifyTable`; the planner already looked up
/// their routines, so a missing handler fails at plan time as in stock).
// matches src/backend/executor/execMain.c CheckValidResultRel
pub(crate) fn check_result_rels(cat: &CatalogSnapshot, plan: &crate::nodes::Plan) -> Result<()> {
    let crate::nodes::Plan::ModifyTable {
        operation,
        relid,
        children,
        fdw_modify,
        ..
    } = plan
    else {
        return Ok(());
    };
    let relids = std::iter::once(*relid).chain(children.iter().map(|c| c.relid));
    match relids.into_iter().find(|r| {
        cat.rel(*r).is_some_and(|c| c.relkind == b'f') && !fdw_modify.iter().any(|f| f.0 == *r)
    }) {
        Some(r) => Err(result_rel_error(cat, r, *operation)),
        None => Ok(()),
    }
}

/// `truncate_check_rel` of a foreign table: its wrapper has
/// `ExecForeignTruncate`.
pub(crate) fn truncate_check(cat: &CatalogSnapshot, relid: Oid) -> Result<()> {
    match routine_by_relid(cat, relid) {
        Ok(r) if r.can_truncate() => Ok(()),
        _ => Err(truncate_error(cat, relid)),
    }
}

/// `ExecuteTruncateGuts`' check of a foreign table: no `ExecForeignTruncate`.
pub(crate) fn truncate_error(cat: &CatalogSnapshot, relid: Oid) -> PgError {
    match routine_by_relid(cat, relid) {
        Err(e) => e,
        Ok(_) => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot truncate foreign table \"%s\"",
            cat.rel(relid).map_or("", |r| r.relname.as_str())
        ),
    }
}

/// The options of foreign table `relid`, its server's and its wrapper's
/// (`GetForeignTable`, `GetForeignServer`, `GetForeignDataWrapper`),
/// wrapper's first, as (name, value).
pub(crate) fn table_options(cat: &CatalogSnapshot, relid: Oid) -> Vec<(String, String)> {
    let ft = cat.foreign_table(relid);
    let srv = ft.and_then(|f| cat.server_by_oid(f.ftserver));
    let fdw = srv.and_then(|s| cat.fdw_by_oid(s.srvfdw));
    let items = (fdw
        .and_then(|f| f.fdwoptions.as_deref())
        .into_iter()
        .flatten())
    .chain(
        srv.and_then(|s| s.srvoptions.as_deref())
            .into_iter()
            .flatten(),
    )
    .chain(
        ft.and_then(|f| f.ftoptions.as_deref())
            .into_iter()
            .flatten(),
    );
    items.map(|s| untransform(s)).collect()
}

/// One `name=value` option item (`untransformRelOptions`).
pub(crate) fn untransform(s: &str) -> (String, String) {
    match s.split_once('=') {
        Some((n, v)) => (n.to_string(), v.to_string()),
        None => (s.to_string(), String::new()),
    }
}
