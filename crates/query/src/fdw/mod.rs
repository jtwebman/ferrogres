//! The foreign-data wrapper API (src/include/foreign/fdwapi.h,
//! foreign/foreign.c `GetFdwRoutine*`): what the planner, the executor,
//! EXPLAIN and ANALYZE call to scan and modify a foreign table.
//!
//! A wrapper's handler function (`LANGUAGE C`, bound by its contrib
//! module's script) is an extension's [`ext::fdw::Fdw`]; [`routine`]
//! finds it, and [`api::Routine`]'s methods call it. A scan of a foreign
//! table is a [`Plan::SeqScan`](crate::nodes::Plan::SeqScan) with
//! [`ForeignScan`] set (a join or upper relation done by the wrapper: a
//! [`Plan::ForeignRel`](crate::nodes::Plan::ForeignRel)): the planner
//! makes it with [`api::Routine::get_plan`], the Estimator costs it with
//! [`api::Routine::get_rel_size`] and [`api::Routine::scan_path`], the
//! executor reads its rows from [`api::Routine::begin_scan`]'s state.
//! `ReScanForeignScan`: the executor re-initializes a rescanned node, so a
//! rescan is a new `begin_scan`.

pub(crate) mod api;
pub(crate) use api::{Routine, flush_pending};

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
    /// Its range table index.
    pub rti: usize,
    /// `reltarget->width`.
    pub width: i32,
    /// The locking clause of its rows (`" FOR UPDATE"`, `" FOR SHARE"` or
    /// empty; an UPDATE/DELETE target: FOR UPDATE).
    pub lock: &'static str,
    /// `RelOptInfo.userid`: the user it reads the table as (0: the
    /// current user).
    pub user: Oid,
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
}

/// What `PlanDirectModify` is given: an UPDATE or DELETE of one foreign
/// table whose rows come from one scan of it.
pub(crate) struct DirectRel<'a> {
    pub cat: &'a CatalogSnapshot,
    pub relid: Oid,
    pub rti: usize,
    pub operation: CmdType,
    /// UPDATE: the columns SET and their new values.
    pub set: Vec<(i16, &'a Expr)>,
    /// The columns RETURNING reads (0: the whole row).
    pub returning: Vec<i16>,
    /// The scan's `fdw_private` (from [`api::Routine::get_plan`]) and
    /// the quals it does.
    pub scan: &'a [String],
    pub quals: &'a [Expr],
    /// The rows come from a join of the wrapper's.
    pub join: Option<DirectJoin>,
}

/// A direct modify's join: its base relations (range table index, table),
/// and the other relations' Vars RETURNING reads (column 0: a whole row).
pub(crate) type DirectJoin = (Vec<(usize, Oid)>, Vec<Expr>);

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
    /// The ctid of the row [`Self::exec`] returned last, if the wrapper
    /// fetched it.
    fn ctid(&self) -> Option<types::Datum> {
        None
    }
    /// `EndForeignModify`.
    fn end(&mut self, cx: &ExecCx) -> Result<()>;
    /// INSERTs go in batches (`ri_BatchSize` > 1).
    fn batched(&self) -> bool {
        false
    }
}

/// `GetForeignRelSize`'s estimates: the rows the scan reads before its
/// quals (the planner applies their selectivity) and what the wrapper
/// keeps for costing its paths.
#[derive(Clone, Copy, Default)]
pub(crate) struct RelSize {
    pub tuples: f64,
    pub pages: f64,
}

/// The session a statement is planned in, for wrappers that ask the
/// remote server for estimates while planning (postgres_fdw's
/// `use_remote_estimate`): the wrappers' state for the planning
/// ([`ext::fdw::Planner::state`]) and the first error a planning call
/// failed with (the planner raises it).
pub struct PlanCx<'a> {
    pub cat: &'a CatalogSnapshot,
    pub env: crate::exec::typeio::Env<'a>,
    pub memo: std::cell::RefCell<std::collections::HashMap<String, std::rc::Rc<dyn std::any::Any>>>,
    pub error: std::cell::RefCell<Option<PgError>>,
}

impl<'a> PlanCx<'a> {
    pub(crate) fn new(cat: &'a CatalogSnapshot, env: crate::exec::typeio::Env<'a>) -> Self {
        PlanCx {
            cat,
            env,
            memo: Default::default(),
            error: Default::default(),
        }
    }

    /// The error a planning call failed with, if any.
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
    /// The scan's quals the wrapper checks, and the ones left to the
    /// executor (`remote_conds`, `local_conds`).
    pub remote: &'a [Expr],
    pub local: &'a [Expr],
    /// The scan's rows (after all its quals), and its quals' cost.
    pub rows: f64,
    pub restrict: QualCost,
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
    /// The join relation's rows and width.
    pub rows: f64,
    pub width: i32,
    /// A PlaceHolderVar is evaluated inside the join (not at its top).
    pub phv_inside: bool,
    /// `relation_index` (subquery aliases).
    pub index: usize,
    /// The columns a relation (by its base relations) returns, as for
    /// [`api::Routine::get_join_plan`].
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
    pub pcx: Option<&'a PlanCx<'a>>,
    /// One of its foreign tables, and a join's base relations (empty: a
    /// scan of `relid`).
    pub relid: Oid,
    pub rels: &'a [(usize, Oid)],
    pub scan: &'a ForeignScan,
    /// Its estimates: startup and total cost, rows; its width.
    pub cost: (f64, f64, f64),
    pub width: i32,
    /// A grouping's ([`api::Routine::push_group`]'s scan): whether it is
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

/// The wrapper's scan of a grouping ([`api::Routine::push_group`]).
pub(crate) struct GroupPlan {
    pub scan: ForeignScan,
    /// `fdw_scan_tlist`: what each output column is.
    pub tlist: Vec<Expr>,
    /// The HAVING conditions the executor checks.
    pub local: Vec<Expr>,
    /// Startup and total cost, rows.
    pub cost: (f64, f64, f64),
}

/// `GetFdwRoutine`: the routine of handler function `handler`.
pub(crate) fn routine(cat: &CatalogSnapshot, handler: Oid) -> Result<Routine> {
    let Some(p) = cat
        .proc(handler)
        .filter(|p| p.prolang == catalog::C_LANGUAGE_ID)
    else {
        return Err(crate::foreigncmds::call_handler(cat, handler));
    };
    let probin = p.probin.as_deref().unwrap_or_default();
    if let Some(ext::Function::Fdw(f)) = crate::funccmds::ext_function(cat, probin, &p.prosrc) {
        return Ok(Routine(f));
    }
    Err(crate::foreigncmds::call_handler(cat, handler))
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

/// The range table names of the columns of each foreign scan of a query
/// level's plan `p` ([`ForeignScan::names`]: what the wrapper's error
/// context reads, postgres_fdw.c conversion_error_callback's
/// `exec_rt_fetch`).
pub(crate) fn name_columns(rtable: &[crate::nodes::RangeTblEntry], p: &mut Plan) {
    use ext::fdw::ColumnName;
    let name = |rti: usize, attno: i16| {
        let rte = rtable.get(rti.checked_sub(1)?)?;
        let column = match attno {
            0 => None,
            a if a > 0 => Some(rte.eref.colnames.get(a as usize - 1)?.clone()),
            _ => return None,
        };
        Some(ColumnName {
            relation: rte.eref.aliasname.clone(),
            column,
        })
    };
    match p {
        Plan::SeqScan {
            scanrelid,
            fdw: Some(f),
            ..
        } => {
            if let Some(rte) = rtable.get(scanrelid.wrapping_sub(1)) {
                let n = rte.eref.colnames.len() as i16;
                f.names = (1..=n).map(|a| name(*scanrelid, a)).collect();
                f.names.push(Some(ColumnName {
                    relation: rte.eref.aliasname.clone(),
                    column: Some("ctid".into()),
                }));
            }
        }
        Plan::ForeignRel {
            layout, tlist, fdw, ..
        } => {
            fdw.names = (layout.iter().enumerate())
                .map(|(i, &(rti, attno))| match rti {
                    // an upper relation's: its tlist entry, if a Var
                    crate::nodes::FDW_VARNO => match tlist.get(i) {
                        Some(Expr::Var(v)) if v.varlevelsup == 0 => name(v.varno, v.varattno),
                        _ => None,
                    },
                    _ => name(rti, attno),
                })
                .collect();
        }
        _ => {}
    }
    for c in same_level_children_mut(p) {
        name_columns(rtable, c);
    }
}

/// [`crate::explain::same_level_children`], mutably.
fn same_level_children_mut(p: &mut Plan) -> impl Iterator<Item = &mut Plan> {
    let (one, two, many): (Option<&mut Plan>, Option<&mut Plan>, &mut [Plan]) = match p {
        Plan::Result { child, .. }
        | Plan::ProjectSet { child, .. }
        | Plan::FunctionScan { child, .. }
        | Plan::TableFuncScan { child, .. } => (child.as_deref_mut(), None, &mut []),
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
        }
        | Plan::BitmapHeapScan { bitmap: child, .. } => (Some(&mut **child), None, &mut []),
        Plan::NestLoop { outer, inner, .. }
        | Plan::HashJoin { outer, inner, .. }
        | Plan::MergeJoin { outer, inner, .. }
        | Plan::SetOp {
            left: outer,
            right: inner,
            ..
        }
        | Plan::RecursiveUnion {
            nonrec: outer,
            rec: inner,
            ..
        } => (Some(&mut **outer), Some(&mut **inner), &mut []),
        Plan::Append { children, .. }
        | Plan::BitmapAnd { children, .. }
        | Plan::BitmapOr { children, .. } => (None, None, children),
        _ => (None, None, &mut []),
    };
    one.into_iter().chain(two).chain(many)
}

/// [`FdwRoutine::param_paths`] of foreign table `relid` (false: not one).
pub(crate) fn param_paths(cat: &CatalogSnapshot, relid: Oid) -> bool {
    cat.rel(relid).is_some_and(|r| r.relkind == b'f')
        && routine_by_relid(cat, relid).is_ok_and(|r| r.param_paths(cat, relid))
}

/// `GetFdwRoutineByRelId`.
pub(crate) fn routine_by_relid(cat: &CatalogSnapshot, relid: Oid) -> Result<Routine> {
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

/// A scan of `relid` with quals `qual`: for a foreign table, its plan
/// node's quals and [`ForeignScan`] (`create_foreignscan_plan`).
pub(crate) fn scan_node(
    cat: &CatalogSnapshot,
    pcx: Option<&PlanCx>,
    (rti, relid): (usize, Oid),
    cols: &[i16],
    qual: Vec<Expr>,
    lock: &'static str,
    user: Oid,
) -> Result<(Vec<Expr>, Option<Box<ForeignScan>>)> {
    if cat.rel(relid).is_none_or(|r| r.relkind != b'f') {
        return Ok((qual, None));
    }
    let r = routine_by_relid(cat, relid)?;
    let rel = ForeignRel {
        cat,
        relid,
        rti,
        cols,
        width: 0,
        lock,
        user,
    };
    let (local, private, exprs) = r.get_plan(&rel, qual.clone(), pcx)?;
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
            keys: Vec::new(),
            lock,
            async_capable: false,
            attrs: cols.to_vec(),
            user,
            names: Vec::new(),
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

/// Is `p` (under a projection) one foreign scan or join, the scan/join
/// relation of the whole query level?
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
        || matches!(p, Plan::ForeignRel { tlist, .. } if tlist.is_empty())
}

/// [`scans_all`]'s foreign join without its local join plan (an upper
/// relation's path has none).
pub(crate) fn drop_outer(p: &mut crate::nodes::Plan) {
    use crate::nodes::Plan;
    match p {
        Plan::Result { child: Some(c), .. } => drop_outer(c),
        Plan::ForeignRel { outer, .. } => *outer = None,
        _ => {}
    }
}

/// The result relations a ModifyTable's input `p` modifies directly
/// (`fdwDirectModifyPlans`): its direct modify scan, or its Append's.
pub(crate) fn direct_members(p: &crate::nodes::Plan, out: &mut Vec<Oid>) {
    use crate::nodes::Plan;
    match p {
        Plan::SeqScan {
            relid,
            fdw: Some(f),
            ..
        }
        | Plan::ForeignRel { relid, fdw: f, .. }
            if f.operation.is_some() =>
        {
            out.push(*relid)
        }
        Plan::Result { child: Some(c), .. } | Plan::Project { child: c, .. } => {
            direct_members(c, out)
        }
        Plan::Append { children, .. } => children.iter().for_each(|c| direct_members(c, out)),
        _ => {}
    }
}

/// The other relations' Vars the RETURNING list of a direct modify of a
/// join reads, as the wrapper fetches them (postgres_fdw.c
/// `build_remote_returning`): in order of appearance, a whole row as its
/// column 0 (a record of the table's row type).
/// `reltype`: the row type of a range table entry.
pub(crate) fn direct_others(
    reltype: &dyn Fn(usize) -> Oid,
    rti: usize,
    returning: &[Expr],
) -> Vec<Expr> {
    let mut out: Vec<Expr> = Vec::new();
    let mut keys: Vec<(usize, i16)> = Vec::new();
    for e in returning {
        crate::nodes::walk_expr(e, 0, &mut |e, depth| {
            let (v, whole) = match e {
                Expr::Row(r)
                    if depth == 0
                        && r.wholerow.0 != 0
                        && r.wholerow.0 != rti
                        && r.wholerow.2 == 0 =>
                {
                    let r = r.wholerow.0;
                    (crate::analyze::var(r, 0, reltype(r), -1, 0), true)
                }
                Expr::Var(v) if depth == 0 && v.varno != rti && v.varlevelsup == 0 => {
                    (e.clone(), false)
                }
                _ => return true,
            };
            let Expr::Var(var) = &v else { return true };
            let k = (var.varno, var.varattno);
            if !keys.contains(&k) {
                keys.push(k);
                out.push(v);
            }
            !whole
        });
    }
    out
}

/// `BeginForeignInsert` (COPY and tuple routing): the wrapper's state for
/// inserting into foreign table `relid`; with `returning`, the wrapper
/// sends the inserted row back (`ri_returningList`).
pub(crate) fn begin_insert(
    cx: &ExecCx,
    relid: Oid,
    returning: bool,
) -> Result<Box<dyn ForeignModifyState>> {
    let cat = cx.io.cat;
    let r = routine_by_relid(cat, relid)?;
    let m = ModifyRel {
        cat,
        relid,
        operation: CmdType::Insert,
        updated: Vec::new(),
        returning: if returning { vec![0] } else { Vec::new() },
        do_nothing: false,
        plain: !returning,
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
