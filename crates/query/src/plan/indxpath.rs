//! Access paths for a plain table: a sequential scan and the btree index
//! scans, index-only scans and bitmap scans its restriction clauses allow,
//! costed like stock and chosen the way `add_path` and
//! `create_ordered_paths` choose. Matches src/backend/optimizer:
//! path/indxpath.c (clause matching, `build_index_paths`,
//! `generate_bitmap_or_paths`, `choose_bitmap_and`, `check_index_only`),
//! util/plancat.c `get_relation_info`, path/costsize.c `cost_index`,
//! `cost_bitmap_*`, `index_pages_fetched`, utils/adt/selfuncs.c
//! `btcostestimate` / `genericcostestimate` / `gincostestimate`,
//! path/pathkeys.c,
//! util/pathnode.c `add_path`, util/predtest.c (a subset) and
//! plan/createplan.c `create_indexscan_plan` / `create_bitmap_scan_plan`.
//!
//! ponytail: no parameterized (nested loop inner) index paths, no
//! incremental sort, no index support functions (LIKE prefixes), no
//! skip-scan descents beyond what default
//! statistics give, and predicate proofs only for the btree operator,
//! IS NOT NULL and AND/OR shapes.

use super::cost::{self, ColStat, Params, QualCost, clamp_row_est, strip};
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::Result;
use parser::ast::{BoolExprType, BoolTestType, NullTestType};
use std::collections::BTreeSet;
use std::rc::Rc;
use storage::Oid;

const BTREE_AM_OID: Oid = 403;
/// `BOOL_BTREE_FAM_OID`, `BOOL_HASH_FAM_OID`.
const BOOL_FAMILIES: [Oid; 2] = [424, 2222];
/// `BooleanEqualOperator`.
const BOOLEAN_EQUAL_OPERATOR: Oid = 91;
const BT_LT: i16 = 1;
const BT_LE: i16 = 2;
const BT_EQ: i16 = 3;
const BT_GE: i16 = 4;
pub(crate) const BT_GT: i16 = 5;
/// `indoption` bits.
const INDOPTION_DESC: i16 = 1;
const INDOPTION_NULLS_FIRST: i16 = 2;
/// `STD_FUZZ_FACTOR`.
const FUZZ: f64 = 1.01;
/// `DEFAULT_PAGE_CPU_MULTIPLIER`.
const PAGE_CPU_MULTIPLIER: f64 = 50.0;

/// The `enable_*` settings the planner obeys.
#[derive(Clone, Copy, Debug)]
pub struct Enable {
    pub seqscan: bool,
    pub indexscan: bool,
    pub indexonlyscan: bool,
    pub bitmapscan: bool,
    pub tidscan: bool,
    pub sort: bool,
    pub nestloop: bool,
    pub hashjoin: bool,
    pub mergejoin: bool,
    pub hashagg: bool,
    pub presorted_aggregate: bool,
    pub incremental_sort: bool,
    pub distinct_reordering: bool,
    /// `enable_self_join_elimination`.
    pub self_join_elimination: bool,
    pub group_by_reordering: bool,
    pub material: bool,
    pub memoize: bool,
    pub gathermerge: bool,
    pub partition_pruning: bool,
    /// `enable_partitionwise_join`.
    pub partitionwise_join: bool,
    /// `enable_async_append`.
    pub async_append: bool,
    /// `enable_partitionwise_aggregate`.
    pub partitionwise_aggregate: bool,
    /// `enable_eager_aggregate`, `min_eager_agg_group_size`.
    pub eager_aggregate: bool,
    pub min_eager_agg_group_size: f64,
    pub constraint_exclusion: ConstraintExclusion,
    /// `ignore_system_indexes` (`IgnoreSystemIndexes`).
    pub ignore_system_indexes: bool,
    /// `join_collapse_limit`, `from_collapse_limit`.
    pub join_collapse_limit: usize,
    pub from_collapse_limit: usize,
    /// `geqo_threshold` when `geqo` is on (else 0).
    pub geqo_threshold: usize,
}

/// `constraint_exclusion`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstraintExclusion {
    Off,
    /// Inheritance members only (the default).
    Partition,
    On,
}

impl Default for Enable {
    fn default() -> Enable {
        Enable {
            seqscan: true,
            indexscan: true,
            indexonlyscan: true,
            bitmapscan: true,
            tidscan: true,
            sort: true,
            nestloop: true,
            hashjoin: true,
            mergejoin: true,
            hashagg: true,
            presorted_aggregate: true,
            incremental_sort: true,
            distinct_reordering: true,
            self_join_elimination: true,
            group_by_reordering: true,
            material: true,
            memoize: true,
            gathermerge: true,
            partition_pruning: true,
            partitionwise_join: false,
            async_append: true,
            partitionwise_aggregate: false,
            eager_aggregate: true,
            min_eager_agg_group_size: 8.0,
            constraint_exclusion: ConstraintExclusion::Partition,
            ignore_system_indexes: false,
            join_collapse_limit: 8,
            from_collapse_limit: 8,
            geqo_threshold: 12,
        }
    }
}

/// [`Env::fold`].
pub type Refold<'a> = dyn Fn(&mut Query) -> Result<()> + 'a;

/// What cost-based planning needs besides the catalog.
#[derive(Clone)]
pub struct Env<'a> {
    pub cluster: &'a storage::Cluster,
    pub cp: Params,
    /// Tablespaces with their own `seq_page_cost` / `random_page_cost`.
    pub spc_costs: Vec<catalog::SpcCosts>,
    pub enable: Enable,
    pub par: Parallel,
    /// The user planning (0: none, no privilege checks) and whether a
    /// superuser.
    pub role: Oid,
    pub superuser: bool,
    /// Tables whose expression index statistics the query's user may not
    /// see (no table-wide SELECT: `all_rows_selectable`); set by
    /// `plan_with`.
    pub expr_stats_denied: Vec<Oid>,
    /// `eval_const_expressions` of a query level, rerun after its
    /// subqueries are pulled up (`preprocess_expression` follows
    /// `pull_up_subqueries` in subquery_planner).
    pub fold: Option<&'a Refold<'a>>,
    /// The session's temp namespace (`isTempNamespace`), to skip other
    /// sessions' temp inheritance children.
    pub temp_nsp: Option<Oid>,
    /// Inheritance children lists kept from before a lock wait
    /// (`lockcmds::inh_members`).
    pub inh_pins: std::collections::HashMap<Oid, Vec<Oid>>,
    /// The planner hooks of this planning (`planner_setup_hook`'s).
    pub planner_hooks: crate::modules::PlannerState,
    /// The session, for foreign tables' remote estimates
    /// (postgres_fdw's `use_remote_estimate`).
    pub fdw: Option<std::rc::Rc<crate::fdw::PlanCx<'a>>>,
    /// The statement's `tuple_fraction` (standard_planner): 0 plans for
    /// all rows; a cursor's (`CURSOR_OPT_FAST_PLAN`) is set with
    /// [`Env::fast_plan`].
    pub tuple_fraction: f64,
    /// The query given to `plan_with` went through `null_whole_rows`
    /// already (prepare does it before folding): its level skips it.
    pub rows_nulled: std::cell::Cell<bool>,
}

/// The scan strategies planner hooks leave a table (`pgs_mask`'s scan
/// bits, `IndexOptInfo.disabled`): other paths get a disabled node.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanAdvice {
    pub mask: u64,
    pub disabled_indexes: Vec<Oid>,
}

/// The parallel query GUCs the planner reads.
#[derive(Clone, Copy, Debug)]
pub struct Parallel {
    pub max_workers_per_gather: u32,
    /// `min_parallel_table_scan_size` / `min_parallel_index_scan_size`
    /// in pages.
    pub min_table_pages: f64,
    pub min_index_pages: f64,
    /// `debug_parallel_query`: 0 off, 1 on, 2 regress.
    pub debug: u8,
    pub append: bool,
    pub hash: bool,
}

impl<'a> Env<'a> {
    pub fn from_guc(cluster: &'a storage::Cluster, g: &guc::Guc) -> Env<'a> {
        let (cp, enable, par) =
            g.memo(|g| (Params::from_guc(g), Self::enable_guc(g), Self::par_guc(g)));
        Env {
            cluster,
            cp,
            spc_costs: Vec::new(),
            enable,
            par,
            role: 0,
            superuser: true,
            expr_stats_denied: Vec::new(),
            fold: None,
            temp_nsp: None,
            inh_pins: Default::default(),
            planner_hooks: Default::default(),
            fdw: None,
            tuple_fraction: 0.0,
            rows_nulled: Default::default(),
        }
    }

    fn enable_guc(g: &guc::Guc) -> Enable {
        {
            Enable {
                seqscan: g.bool("enable_seqscan"),
                indexscan: g.bool("enable_indexscan"),
                indexonlyscan: g.bool("enable_indexonlyscan"),
                bitmapscan: g.bool("enable_bitmapscan"),
                tidscan: g.bool("enable_tidscan"),
                sort: g.bool("enable_sort"),
                nestloop: g.bool("enable_nestloop"),
                hashjoin: g.bool("enable_hashjoin"),
                mergejoin: g.bool("enable_mergejoin"),
                hashagg: g.bool("enable_hashagg"),
                presorted_aggregate: g.bool("enable_presorted_aggregate"),
                incremental_sort: g.bool("enable_incremental_sort"),
                distinct_reordering: g.bool("enable_distinct_reordering"),
                self_join_elimination: g.bool("enable_self_join_elimination"),
                group_by_reordering: g.bool("enable_group_by_reordering"),
                material: g.bool("enable_material"),
                memoize: g.bool("enable_memoize"),
                gathermerge: g.bool("enable_gathermerge"),
                partition_pruning: g.bool("enable_partition_pruning"),
                partitionwise_join: g.bool("enable_partitionwise_join"),
                async_append: g.bool("enable_async_append"),
                partitionwise_aggregate: g.bool("enable_partitionwise_aggregate"),
                eager_aggregate: g.bool("enable_eager_aggregate"),
                min_eager_agg_group_size: g.real("min_eager_agg_group_size"),
                constraint_exclusion: match g.get("constraint_exclusion").as_deref() {
                    Some("on") => ConstraintExclusion::On,
                    Some("off") => ConstraintExclusion::Off,
                    _ => ConstraintExclusion::Partition,
                },
                ignore_system_indexes: g.bool("ignore_system_indexes"),
                join_collapse_limit: g.int("join_collapse_limit").max(1) as usize,
                from_collapse_limit: g.int("from_collapse_limit").max(1) as usize,
                geqo_threshold: match g.bool("geqo") {
                    true => g.int("geqo_threshold").max(2) as usize,
                    false => 0,
                },
            }
        }
    }

    fn par_guc(g: &guc::Guc) -> Parallel {
        {
            Parallel {
                max_workers_per_gather: g.int("max_parallel_workers_per_gather").max(0) as u32,
                min_table_pages: g.int("min_parallel_table_scan_size") as f64,
                min_index_pages: g.int("min_parallel_index_scan_size") as f64,
                debug: match g.get("debug_parallel_query").as_deref() {
                    Some("on") => 1,
                    Some("regress") => 2,
                    _ => 0,
                },
                append: g.bool("enable_parallel_append"),
                hash: g.bool("enable_parallel_hash"),
            }
        }
    }

    /// Plan for `cursor_tuple_fraction` of the rows (standard_planner's
    /// `CURSOR_OPT_FAST_PLAN`): 1 means all of them, 0 a tiny fraction.
    // matches src/backend/optimizer/plan/planner.c standard_planner
    pub fn fast_plan(&mut self, g: &guc::Guc) {
        self.tuple_fraction = match g.real("cursor_tuple_fraction") {
            f if f >= 1.0 => 0.0,
            f if f <= 0.0 => 1e-10,
            f => f,
        };
    }
}

/// A sort order (`PathKey`): an expression, the btree opfamily and
/// collation it is sorted by, the direction.
#[derive(Clone, Debug)]
pub(crate) struct PathKey {
    pub expr: Expr,
    pub opfamily: Oid,
    pub collation: Oid,
    pub reverse: bool,
    pub nulls_first: bool,
}

/// `equal()` for the planner's purposes: Vars by their column.
fn same_expr(a: &Expr, b: &Expr) -> bool {
    match (strip(a), strip(b)) {
        (Expr::Var(x), Expr::Var(y)) => {
            x.varno == y.varno && x.varattno == y.varattno && x.varlevelsup == y.varlevelsup
        }
        (x, y) => x == y,
    }
}

impl PartialEq for PathKey {
    fn eq(&self, o: &PathKey) -> bool {
        same_expr(&self.expr, &o.expr)
            && self.opfamily == o.opfamily
            && self.collation == o.collation
            && self.reverse == o.reverse
            && self.nulls_first == o.nulls_first
    }
}

/// What the query above a lone table scan wants of it: ORDER BY's
/// pathkeys (`query_pathkeys`), LIMIT/OFFSET (as `Params::limit` takes
/// them) and the width of the rows a Sort would sort.
#[derive(Clone, Debug, Default)]
pub(crate) struct Want {
    pub pathkeys: Vec<PathKey>,
    /// The final ORDER BY's when `pathkeys` are the first window's
    /// (`sort_pathkeys` beside `query_pathkeys`).
    pub order: Vec<PathKey>,
    /// Orders on these expressions (by these btree opfamilies; descending
    /// if the flag, `right_merge_direction`) could feed a merge join
    /// (`pathkeys_useful_for_merging`).
    pub merge: Vec<(Expr, Oid, bool)>,
    /// GROUP BY's and DISTINCT's pathkeys: a path sorted on any of
    /// them, in any order, can feed the grouping (`group_pathkeys`,
    /// `distinct_pathkeys`).
    pub unordered: Vec<Vec<PathKey>>,
    pub limit: Option<cost::LimitArgs>,
    pub width: i32,
    /// The workers of a partial (parallel) seq scan path to Gather
    /// (`create_plain_partial_paths` + `generate_gather_paths`); 0: none.
    pub partial_workers: u32,
    /// The relation's `consider_parallel` (partial index and bitmap paths
    /// too), and whether it's an inheritance member (no minimum size in
    /// `compute_parallel_worker`).
    pub parallel: bool,
    pub member: bool,
    /// A join member's `get_useful_pathkeys_for_relation`: the leading
    /// query pathkeys it can sort on, as its own equivalence class
    /// members (`generate_useful_gather_paths`); `None`: `pathkeys`.
    pub gather: Option<Vec<PathKey>>,
    /// The Gather bits planner hooks clear from the relation's
    /// `pgs_mask` (`pgs::GATHER` ...).
    pub advice_deny: u64,
}

/// The table to scan (a `RelOptInfo`'s inputs).
pub(crate) struct ScanRel<'q> {
    pub rti: usize,
    pub relid: Oid,
    /// The columns the scan returns (as `Plan::SeqScan`'s).
    pub cols: Vec<i16>,
    /// How many of `cols`, at the end, only the scan's quals read
    /// (`Plan::SeqScan::qual_only`).
    pub qual_only: usize,
    /// `baserestrictinfo`, in stock's order.
    pub quals: Vec<Expr>,
    /// The columns needed above the scan (`reltarget`).
    pub reltarget: &'q super::AttSet,
    /// `root->total_table_pages`.
    pub total_table_pages: f64,
    /// UPDATE/DELETE target: quals implied by an index predicate stay.
    pub is_target: bool,
    /// The relation's `securityQuals` (see `order_qual_clauses`), and
    /// the security level of the query's own quals.
    pub security: &'q [Expr],
    pub qual_level: usize,
    /// The scan strategies planner hooks leave it.
    pub advice: Option<ScanAdvice>,
    /// The quals that compute this relation's PlaceHolderVars (see
    /// `Planner::phv_quals`): no index or TID conditions.
    pub phv_quals: Vec<Expr>,
}

/// The part of an `IndexOptInfo` the quals don't change, kept per catalog
/// snapshot ([`CatalogSnapshot::rel_derived`]; stock's relcache entry:
/// `rd_indexlist`, `rd_opfamily`, `rd_indoption`, `rd_indexprs`, ...).
struct IndexDesc {
    oid: Oid,
    ncolumns: usize,
    nkeycolumns: usize,
    /// `indexkeys`: the table column per index column, 0 for expressions.
    keys: Vec<i16>,
    /// `indexprs` / `indpred` folded, over range table entry 1.
    exprs1: Vec<Expr>,
    pred1: Vec<Expr>,
    opfamily: Vec<Oid>,
    collation: Vec<Oid>,
    reverse: Vec<bool>,
    nulls_first: Vec<bool>,
    unique: bool,
    is_btree: bool,
    is_gin: bool,
    is_brin: bool,
    /// A GiST index (unordered, `amcanorderbyop`, NULL tests).
    gist: bool,
    /// An SP-GiST index (`gist` is set too).
    spgist: bool,
    /// A hash index (`=` only, unordered, no `amoptionalkey`).
    hash: bool,
    /// A contrib/bloom index (bitmap scans only, unordered, `=` only).
    bloom: bool,
    /// Per column: `amcanreturn`.
    canreturn: Vec<bool>,
}

/// `IndexOptInfo`.
struct IndexOpt {
    d: std::sync::Arc<IndexDesc>,
    /// The expression of each 0 in `keys`, over the scanned table.
    exprs: Vec<Expr>,
    /// `indpred`, implicit AND.
    pred: Vec<Expr>,
    pred_ok: bool,
    pages: f64,
    tuples: f64,
    tree_height: f64,
    /// `indrestrictinfo` (None: all of the relation's quals).
    restrict: Option<Vec<Expr>>,
    /// A GIN index (bitmap scans only): its metapage counters and each
    /// column's opclass support (for extractQuery).
    gin: Option<GinPlan>,
    /// A BRIN index (bitmap scans only, unordered): its pages per range
    /// and revmap pages (`brinGetStats`).
    brin: Option<(f64, f64)>,
}

impl std::ops::Deref for IndexOpt {
    type Target = IndexDesc;
    fn deref(&self) -> &IndexDesc {
        &self.d
    }
}

struct GinPlan {
    stats: storage::gin::Meta,
    ops: Vec<Option<Box<dyn types::gin::GinOpclass>>>,
}

impl IndexOpt {
    /// The indexed expression of column `col` (0-based).
    fn col_expr(&self, rti: usize, cat: &CatalogSnapshot, relid: Oid, col: usize) -> Expr {
        if self.keys[col] != 0 {
            let a = self.keys[col];
            let at = cat.columns(relid).get(a as usize - 1);
            return crate::analyze::var(
                rti,
                a,
                at.map_or(0, |a| a.atttypid),
                at.map_or(-1, |a| a.atttypmod),
                at.map_or(0, |a| a.attcollation),
            );
        }
        let k = self.keys[..col].iter().filter(|&&a| a == 0).count();
        self.exprs[k].clone()
    }
}

/// An `IndexClause`: a restriction clause (`rinfo`), the index
/// conditions derived from it (`indexquals`: the clause itself, commuted,
/// or `b = true` for a boolean column) and the 0-based column.
#[derive(Clone, Debug)]
struct IClauseData {
    rinfo: Expr,
    /// The clause matched (identity, like stock's RestrictInfo pointers).
    id: *const Expr,
    /// (empty: the clause itself, [`IClauseData::quals`])
    conds: Vec<Expr>,
    col: usize,
    /// The quals find more rows than the clause: it stays a filter.
    lossy: bool,
}

impl IClauseData {
    /// The clause is `q` (by identity first: `q` is one of the
    /// relation's quals, alive while the clause is).
    fn quals(&self) -> &[Expr] {
        match self.conds.is_empty() {
            true => std::slice::from_ref(&self.rinfo),
            false => &self.conds,
        }
    }

    fn is(&self, q: &Expr) -> bool {
        std::ptr::eq(self.id, q) || self.rinfo == *q
    }
}

/// (shared: index paths copy their clause lists)
type IClause = Rc<IClauseData>;

/// `IndexPath`.
#[derive(Clone, Debug)]
struct IndexPath {
    index: usize,
    clauses: Vec<IClause>,
    pathkeys: Vec<PathKey>,
    /// `indexorderbys` with their 0-based columns.
    orderbys: Vec<(usize, Expr)>,
    backward: bool,
    only: bool,
    indextotalcost: f64,
    indexselectivity: f64,
    startup: f64,
    total: f64,
    rows: f64,
    disabled: u32,
    /// cost_index's parts for a partial path: the CPU run cost (divided
    /// among the workers), the heap pages fetched (`rand_heap_pages`) and
    /// the index pages read (amcostestimate's `indexPages`).
    cpu: f64,
    heap_pages: f64,
    index_pages: f64,
}

/// A bitmap tree path (`IndexPath` / `BitmapAndPath` / `BitmapOrPath`).
#[derive(Clone, Debug)]
enum Bitmap {
    Index(Rc<IndexPath>),
    And(Vec<Bitmap>, f64, f64),
    Or(Vec<Bitmap>, f64, f64),
}

#[derive(Clone, Debug)]
enum Kind {
    Seq,
    Index(Rc<IndexPath>),
    Bitmap(Bitmap),
    /// A TID scan: its quals (OR'ed, or AND'ed with `range`).
    Tid(Vec<Expr>, bool),
    /// A Gather over a partial path.
    Gather(Box<Path>),
    /// A Gather Merge over a partial path (sorted on the path's pathkeys
    /// first if it isn't).
    GatherMerge(Box<Path>),
}

#[derive(Clone, Debug)]
struct Path {
    kind: Kind,
    startup: f64,
    total: f64,
    rows: f64,
    disabled: u32,
    pathkeys: Vec<PathKey>,
    /// For the final relation's paths: which scan path it ends in.
    tag: usize,
    /// A partial path's workers (0: not partial).
    workers: u32,
}

/// Planning state for one table.
struct Rel<'a, 'q> {
    cat: &'a CatalogSnapshot,
    cluster: &'a storage::Cluster,
    cp: Params,
    en: Enable,
    r: &'a ScanRel<'q>,
    want: &'a Want,
    pages: f64,
    tuples: f64,
    allvisfrac: f64,
    rows: f64,
    indexes: Vec<IndexOpt>,
    /// Expressions some qual equates to a constant, with the btree
    /// opfamilies of the equality (EquivalenceClasses with constants).
    /// (made when an index's pathkeys are first asked for)
    consts: std::cell::OnceCell<Vec<(Expr, Vec<Oid>, Oid)>>,
    consider_startup: bool,
    /// A parameterized path's `get_loop_count` (1: not parameterized),
    /// and the rows of the relation's plain scan (`rows` are the
    /// parameterized scan's).
    loop_count: f64,
    base_rows: f64,
    /// The last `nppi` of `r.quals` are join clauses moved into the scan
    /// (`ppi_clauses`): only index paths using one of them are made.
    nppi: usize,
    /// The equivalence-class join clauses an index can use, with their
    /// classes (`match_eclass_clauses_to_index`; those not among the
    /// `ppi_clauses` are index conditions only).
    ec_clauses: Vec<(Expr, usize)>,
    par: Parallel,
    /// The scan strategies planner hooks leave the table.
    advice: Option<ScanAdvice>,
    /// Its expression index statistics are usable (`Env::expr_stats_denied`).
    expr_stats: bool,
    /// The partial index and bitmap heap paths `index_paths` made.
    partial_ix: std::cell::RefCell<Vec<Path>>,
    /// [`Rel::selectivity`]'s results by qual list.
    sel_memo: std::cell::RefCell<Vec<(Vec<Expr>, f64)>>,
    /// [`Rel::bt_correlation`]'s results by index.
    corr_memo: std::cell::RefCell<Vec<(Oid, f64)>>,
}

/// The cheapest scan of `r` for `want`, and whether it returns the rows
/// in `want.pathkeys` order.
pub(crate) fn best_scan(
    cat: &CatalogSnapshot,
    env: &Env,
    want: &Want,
    r: &ScanRel,
) -> Result<(Plan, bool, Vec<PathKey>)> {
    rel_paths(cat, env, want, r, |rel, paths| {
        let (best, sorted) = rel.choose(&paths);
        (rel.create_plan(&best), sorted, best.pathkeys)
    })
}

/// [`best_scan`] and, with `partial`, [`cheapest_partial`] from one pass
/// over the relation (its index list and paths made once).
pub(crate) fn best_scan_and_partial(
    cat: &CatalogSnapshot,
    env: &Env,
    want: &Want,
    r: &ScanRel,
    partial: bool,
) -> Result<(Plan, bool, Vec<PathKey>, Option<Plan>)> {
    rel_paths(cat, env, want, r, |rel, paths| {
        let part = if partial {
            rel.partial_paths().first().map(|p| rel.create_plan(p))
        } else {
            None
        };
        let (best, sorted) = rel.choose(&paths);
        (rel.create_plan(&best), sorted, best.pathkeys, part)
    })
}

/// The cheapest partial path of `r` (`want.partial_workers` > 0), for
/// partial aggregation.
pub(crate) fn cheapest_partial(
    cat: &CatalogSnapshot,
    env: &Env,
    want: &Want,
    r: &ScanRel,
) -> Result<Option<Plan>> {
    rel_paths(cat, env, want, r, |rel, _| {
        rel.partial_paths().first().map(|p| rel.create_plan(p))
    })
}

/// A (with `workers`, parallel) seq scan of `r`.
pub(crate) fn partial_seqscan(cat: &CatalogSnapshot, r: &ScanRel, workers: u32) -> Plan {
    Plan::SeqScan {
        parallel: workers,
        scanrelid: r.rti,
        relid: r.relid,
        cols: r.cols.clone(),
        qual_only: r.qual_only,
        qual: super::order_qual_clauses(cat, r.quals.clone(), r.security, r.qual_level),
        sample: None,
        fdw: None,
    }
}

/// `plan_cluster_use_sort`: whether CLUSTER/REPACK of `relid` on the
/// btree `index` should seq scan and sort (with `maintenance_work_mem`
/// kB) rather than scan the index. An index the planner can't use: sort.
// matches src/backend/optimizer/plan/planner.c plan_cluster_use_sort
pub(crate) fn cluster_use_sort(
    cat: &CatalogSnapshot,
    env: &Env,
    relid: Oid,
    index: Oid,
    maintenance_work_mem: f64,
) -> Result<bool> {
    if !env.enable.indexscan {
        return Ok(true);
    }
    let cur = cat
        .locator(env.cluster, relid)
        .and_then(|l| env.cluster.nblocks(l))
        .unwrap_or(0);
    let reltarget = super::AttSet::default();
    let r = ScanRel {
        rti: 1,
        relid,
        cols: Vec::new(),
        qual_only: 0,
        quals: Vec::new(),
        reltarget: &reltarget,
        total_table_pages: cost::rel_size(cat, relid, cur).0,
        is_target: false,
        security: &[],
        qual_level: 0,
        advice: None,
        phv_quals: Vec::new(),
    };
    rel_paths(cat, env, &Want::default(), &r, |rel, _| {
        let Some(ixno) = rel.indexes.iter().position(|i| i.oid == index) else {
            return true;
        };
        // get_relation_data_width
        let width = (cat.columns(relid).iter())
            .filter(|a| a.attnum > 0 && !a.attisdropped)
            .map(|a| cost::attavgwidth(cat, relid, a.attnum, a.atttypid, a.atttypmod) as i64)
            .sum::<i64>()
            .min(i32::MAX as i64) as i32;
        // tuplesort re-evaluates the index expressions per comparison
        let ec = rel.qual_cost(&rel.indexes[ixno].exprs);
        let seq = rel.seqscan();
        let mut cp = rel.cp;
        cp.work_mem = maintenance_work_mem;
        let input = cost::Est {
            startup: seq.startup,
            total: seq.total,
            rows: rel.tuples,
            width,
        };
        let sorted = cp.sort_cmp(input, None, 2.0 * (ec.startup + ec.per_tuple));
        let ip = rel.cost_index(ixno, Vec::new(), Vec::new(), Vec::new(), false, false);
        sorted.total < ip.total
    })
}

/// Scan plans with their pathkeys and disabled nodes.
pub(crate) type ScanPaths = Vec<(Plan, Vec<PathKey>, u32)>;

/// The paths `add_path` keeps for `r` (`want`: the useful orders, no LIMIT),
/// cheapest total first, as plans with their pathkeys and disabled
/// nodes: what a join search starts from.
pub(crate) fn scan_paths(
    cat: &CatalogSnapshot,
    env: &Env,
    want: &Want,
    r: &ScanRel,
) -> Result<ScanPaths> {
    rel_paths(cat, env, want, r, |rel, mut paths| {
        let best = paths.remove(cheapest(&paths));
        // then the partial paths (the join search tells them apart)
        std::iter::once(best)
            .chain(paths)
            .chain(rel.partial_paths())
            .map(|p| (rel.create_plan(&p), p.pathkeys.clone(), p.disabled))
            .collect()
    })
}

fn rel_paths<T>(
    cat: &CatalogSnapshot,
    env: &Env,
    want: &Want,
    r: &ScanRel,
    f: impl FnOnce(&Rel, Vec<Path>) -> T,
) -> Result<T> {
    rel_paths_ex(cat, env, want, r, None, f)
}

/// A parameterized scan's number of join clauses (at the end of its
/// quals), loop count and class-made join clauses.
type PpiInfo<'e> = (usize, f64, &'e [(Expr, usize)]);

/// `rel_paths`; `param`: the number of join clauses at the end of
/// `r.quals` and the loop count of a parameterized scan.
fn rel_paths_ex<T>(
    cat: &CatalogSnapshot,
    env: &Env,
    want: &Want,
    r: &ScanRel,
    param: Option<PpiInfo>,
    f: impl FnOnce(&Rel, Vec<Path>) -> T,
) -> Result<T> {
    let cur = cat
        .locator(env.cluster, r.relid)
        .and_then(|l| env.cluster.nblocks(l))
        .unwrap_or(0);
    let (pages, tuples) = cost::rel_size(cat, r.relid, cur);
    let relallvisible = cat.rel(r.relid).map_or(0, |c| c.relallvisible) as f64;
    let allvisfrac = if relallvisible == 0.0 || pages <= 0.0 {
        0.0
    } else if relallvisible >= pages {
        1.0
    } else {
        relallvisible / pages
    };
    // get_tablespace_page_costs of the heap's tablespace
    // ponytail: the index's own tablespace costs aren't used for index pages
    let mut cp = env.cp;
    if !env.spc_costs.is_empty() {
        let spc = match cat.rel(r.relid).map_or(0, |c| c.reltablespace) {
            0 => cat.db.tablespace,
            s => s,
        };
        if let Some(&(_, seq, rnd)) = env.spc_costs.iter().find(|c| c.0 == spc) {
            cp.seq_page_cost = seq.unwrap_or(cp.seq_page_cost);
            cp.random_page_cost = rnd.unwrap_or(cp.random_page_cost);
        }
    }
    let mut rel = Rel {
        cat,
        cluster: env.cluster,
        cp,
        en: env.enable,
        r,
        want,
        pages,
        tuples,
        allvisfrac,
        rows: 0.0,
        indexes: Vec::new(),
        consts: Default::default(),
        consider_startup: want.limit.is_some(),
        loop_count: param.map_or(1.0, |p| p.1),
        base_rows: 0.0,
        nppi: param.map_or(0, |p| p.0),
        ec_clauses: param.map_or(Vec::new(), |p| p.2.to_vec()),
        par: env.par,
        advice: r.advice.clone(),
        expr_stats: !env.expr_stats_denied.contains(&r.relid),
        partial_ix: Default::default(),
        sel_memo: Default::default(),
        corr_memo: Default::default(),
    };
    rel.indexes = rel.relation_info(env)?;
    rel.rows = clamp_row_est(tuples * rel.selectivity(&r.quals.iter().collect::<Vec<_>>()));
    rel.base_rows = rel.rows;
    let mut paths: Vec<Path> = Vec::new();
    if rel.nppi > 0 {
        // get_parameterized_baserel_size: never more than the plain scan's
        let base: Vec<&Expr> = r.quals[..r.quals.len() - rel.nppi].iter().collect();
        rel.base_rows = clamp_row_est(tuples * rel.selectivity(&base));
        rel.rows = rel.rows.min(rel.base_rows);
        rel.index_paths(&mut paths);
        rel.param_tid_paths(&mut paths);
        return Ok(f(&rel, paths));
    }
    let seq = rel.seqscan();
    rel.add_path(&mut paths, seq);
    rel.index_paths(&mut paths);
    rel.tid_paths(&mut paths);
    // set_rel_pathlist: generate_useful_gather_paths after the scans
    let partial = rel.partial_paths();
    rel.gather_paths(&mut paths, &partial);
    Ok(f(&rel, paths))
}

/// The cheapest parameterized index scan of `r` (`get_join_index_paths`
/// with `get_baserel_parampathinfo`'s clauses): `ppi` are the join
/// clauses moved into the scan, their other relations' Vars already
/// Params; only index paths with one of them (or of `ecs`, the
/// equivalence-class join clauses with their classes) as an index
/// condition count, costed for `loop_count` scans. The plan (with its
/// costs) and its disabled nodes.
/// ponytail: btree and hash indexes only (bitmap scans over any).
pub(crate) fn param_path(
    cat: &CatalogSnapshot,
    env: &Env,
    r: &ScanRel,
    ppi: &[Expr],
    ecs: &[(Expr, usize)],
    loop_count: f64,
) -> Result<Option<(Plan, u32)>> {
    let pr = ScanRel {
        rti: r.rti,
        relid: r.relid,
        cols: r.cols.clone(),
        qual_only: r.qual_only,
        quals: r.quals.iter().chain(ppi).cloned().collect(),
        reltarget: r.reltarget,
        total_table_pages: r.total_table_pages,
        is_target: r.is_target,
        security: r.security,
        qual_level: r.qual_level,
        phv_quals: r.phv_quals.clone(),
        advice: r.advice.clone(),
    };
    let want = Want::default();
    rel_paths_ex(
        cat,
        env,
        &want,
        &pr,
        Some((ppi.len(), loop_count, ecs)),
        |rel, paths| {
            if paths.is_empty() {
                return None;
            }
            let best = &paths[cheapest(&paths)];
            Some((rel.create_plan(best), best.disabled))
        },
    )
}

/// An inheritance member's scan for a parameterized Append
/// (`get_cheapest_parameterized_child_path`): the cheapest of its
/// parameterized index scans ([`param_path`]) and its seq scan
/// reparameterized (`reparameterize_path`: the join clauses as filters),
/// by total cost: the plan, its startup and total costs and rows, its
/// disabled nodes, and whether it has a parameterized path of its own
/// (add_paths_to_append_rel's `all_child_outers`). ponytail:
/// unparameterized index scans aren't reparameterized.
pub(crate) fn child_param_path(
    cat: &CatalogSnapshot,
    env: &Env,
    r: &ScanRel,
    ppi: &[Expr],
    ecs: &[(Expr, usize)],
    loop_count: f64,
) -> Result<(Plan, [f64; 3], u32, bool)> {
    let pr = ScanRel {
        rti: r.rti,
        relid: r.relid,
        cols: r.cols.clone(),
        qual_only: r.qual_only,
        quals: r.quals.iter().chain(ppi).cloned().collect(),
        reltarget: r.reltarget,
        total_table_pages: r.total_table_pages,
        is_target: r.is_target,
        security: r.security,
        qual_level: r.qual_level,
        phv_quals: r.phv_quals.clone(),
        advice: r.advice.clone(),
    };
    let want = Want::default();
    rel_paths_ex(
        cat,
        env,
        &want,
        &pr,
        Some((ppi.len(), loop_count, ecs)),
        |rel, mut paths| {
            let own = !paths.is_empty();
            paths.push(rel.seqscan());
            let best = &paths[cheapest(&paths)];
            (
                rel.create_plan(best),
                [best.startup, best.total, best.rows],
                best.disabled,
                own,
            )
        },
    )
}

/// `has_indexed_join_quals`' test of a parameterized scan [`param_path`]
/// made: an index scan, or a bitmap scan of one index, whose filter reads
/// no parameter (all the join clauses it took are index conditions).
pub(crate) fn is_simple_index_scan(p: &Plan) -> bool {
    fn has_param(e: &Expr) -> bool {
        matches!(e, Expr::Param(_)) || e.children().into_iter().any(has_param)
    }
    match p {
        Plan::IndexScan { qual, .. } => !qual.iter().any(has_param),
        Plan::BitmapHeapScan { qual, bitmap, .. } => {
            matches!(**bitmap, Plan::BitmapIndexScan { .. }) && !qual.iter().any(has_param)
        }
        _ => false,
    }
}

/// Restriction clauses `expr = constant` by a btree equality: the
/// expression and the opfamilies (`process_equivalence` with a constant).
fn const_exprs(cat: &CatalogSnapshot, quals: &[Expr]) -> Vec<(Expr, Vec<Oid>, Oid)> {
    let mut out = Vec::new();
    for q in quals {
        let Expr::Op(o) = q else { continue };
        if o.kind != OpKind::Op || o.args.len() != 2 {
            continue;
        }
        // (an outer query's Var, in a query not planned yet, is a Param)
        let pseudo = |e: &Expr| {
            e.vars().iter().all(|v| v.varlevelsup > 0) && !cost::func_volatility(cat, e, b'v')
        };
        let side = if pseudo(&o.args[1]) {
            &o.args[0]
        } else if pseudo(&o.args[0]) {
            &o.args[1]
        } else {
            continue;
        };
        if pseudo(side) || cost::func_volatility(cat, side, b'v') {
            continue;
        }
        let fams: Vec<Oid> = cat
            .amops_of(o.opno)
            .filter(|a| a.amopmethod == BTREE_AM_OID && a.amopstrategy == BT_EQ)
            .map(|a| a.amopfamily)
            .collect();
        if !fams.is_empty() {
            // (the class's collation is the operator's input collation)
            out.push((strip(side).clone(), fams, o.inputcollid));
        }
    }
    out
}

/// `make_pathkeys_for_sortclauses`: ORDER BY as pathkeys, without the
/// redundant ones (repeated, or equated to a constant by `quals`).
pub(crate) fn sort_pathkeys(
    cat: &CatalogSnapshot,
    tlist: &[TargetEntry],
    clauses: &[SortGroupClause],
    quals: &[Expr],
) -> Option<Vec<PathKey>> {
    if clauses.is_empty() {
        return Some(Vec::new());
    }
    let consts = const_exprs(cat, quals);
    let mut out: Vec<PathKey> = Vec::new();
    for sc in clauses {
        let (family, _, strategy) = crate::analyze::ordering_op_properties(cat, sc.sortop)?;
        let e = &tlist[super::sort_group_col(tlist, sc)].expr;
        let pk = PathKey {
            expr: strip(e).clone(),
            opfamily: family,
            collation: e.collation(),
            reverse: strategy == BT_GT,
            nulls_first: sc.nulls_first,
        };
        if redundant(&consts, &out, &pk) {
            continue;
        }
        out.push(pk);
    }
    Some(out)
}

/// A qual equates `pk`'s expression to a constant (its pathkey is
/// redundant).
pub(crate) fn const_pathkey(cat: &CatalogSnapshot, quals: &[Expr], pk: &PathKey) -> bool {
    redundant(&const_exprs(cat, quals), &[], pk)
}

/// `pathkey_is_redundant`: an earlier key on the same expression, or one
/// a qual makes constant.
fn redundant(consts: &[(Expr, Vec<Oid>, Oid)], so_far: &[PathKey], pk: &PathKey) -> bool {
    consts.iter().any(|(e, fams, coll)| {
        same_expr(e, &pk.expr) && fams.contains(&pk.opfamily) && *coll == pk.collation
    }) || so_far
        .iter()
        .any(|k| same_expr(&k.expr, &pk.expr) && k.opfamily == pk.opfamily)
}

/// `compare_pathkeys`.
#[derive(PartialEq)]
pub(crate) enum KeysCmp {
    Equal,
    Better1,
    Better2,
    Different,
}

pub(crate) fn compare_pathkeys(a: &[PathKey], b: &[PathKey]) -> KeysCmp {
    let n = a.len().min(b.len());
    if a[..n] != b[..n] {
        return KeysCmp::Different;
    }
    match a.len().cmp(&b.len()) {
        std::cmp::Ordering::Equal => KeysCmp::Equal,
        std::cmp::Ordering::Greater => KeysCmp::Better1,
        std::cmp::Ordering::Less => KeysCmp::Better2,
    }
}

/// `pathkeys_contained_in(want, have)`.
fn contained_in(want: &[PathKey], have: &[PathKey]) -> bool {
    want.len() <= have.len() && want == &have[..want.len()]
}

/// `compare_path_costs_fuzzily`.
#[derive(PartialEq, Clone, Copy)]
enum CostCmp {
    Equal,
    Better1,
    Better2,
    Different,
}

fn compare_costs(a: &Path, b: &Path, fuzz: f64, startup: bool) -> CostCmp {
    if a.disabled != b.disabled {
        return if a.disabled < b.disabled {
            CostCmp::Better1
        } else {
            CostCmp::Better2
        };
    }
    if a.total > b.total * fuzz {
        if startup && b.startup > a.startup * fuzz {
            return CostCmp::Different;
        }
        return CostCmp::Better2;
    }
    if b.total > a.total * fuzz {
        if startup && a.startup > b.startup * fuzz {
            return CostCmp::Different;
        }
        return CostCmp::Better1;
    }
    if a.startup > b.startup * fuzz {
        return CostCmp::Better2;
    }
    if b.startup > a.startup * fuzz {
        return CostCmp::Better1;
    }
    CostCmp::Equal
}

/// `add_path` (no parameterization, no parallelism).
fn add_path(list: &mut Vec<Path>, new: Path, consider_startup: bool) {
    // a Gather isn't parallel safe: it never beats a parallel-safe path on
    // that
    let gather = |p: &Path| matches!(p.kind, Kind::Gather(_) | Kind::GatherMerge(_));
    let mut accept = true;
    let mut insert_at = 0;
    let mut i = 0;
    while i < list.len() {
        let old = &list[i];
        let mut remove_old = false;
        let (ng, og) = (gather(&new), gather(old));
        let costcmp = compare_costs(&new, old, FUZZ, consider_startup);
        if costcmp != CostCmp::Different {
            let keyscmp = compare_pathkeys(&new.pathkeys, &old.pathkeys);
            if keyscmp != KeysCmp::Different {
                match costcmp {
                    CostCmp::Equal => match keyscmp {
                        KeysCmp::Better1 => remove_old = new.rows <= old.rows && ng <= og,
                        KeysCmp::Better2 => {
                            if new.rows >= old.rows && ng >= og {
                                accept = false;
                            }
                        }
                        _ => {
                            if ng != og {
                                remove_old = !ng;
                                accept = !ng;
                            } else if new.rows < old.rows {
                                remove_old = true;
                            } else if new.rows > old.rows {
                                accept = false;
                            } else if compare_costs(&new, old, 1.0000000001, consider_startup)
                                == CostCmp::Better1
                            {
                                remove_old = true;
                            } else {
                                accept = false;
                            }
                        }
                    },
                    CostCmp::Better1 => {
                        if keyscmp != KeysCmp::Better2 {
                            remove_old = new.rows <= old.rows && ng <= og;
                        }
                    }
                    CostCmp::Better2 => {
                        if keyscmp != KeysCmp::Better1 && new.rows >= old.rows && ng >= og {
                            accept = false;
                        }
                    }
                    CostCmp::Different => {}
                }
            }
        }
        if remove_old {
            list.remove(i);
        } else {
            if new.disabled > old.disabled
                || (new.disabled == old.disabled && new.total >= old.total)
            {
                insert_at = i + 1;
            }
            i += 1;
        }
        if !accept {
            break;
        }
    }
    if accept {
        list.insert(insert_at, new);
    }
}

/// pathnode.c `add_partial_path`: no row count or startup cost
/// comparison, the cheapest total first.
fn add_partial_path(list: &mut Vec<Path>, new: Path) {
    let mut accept = true;
    let mut insert_at = 0;
    let mut i = 0;
    while i < list.len() {
        let old = &list[i];
        let mut remove_old = false;
        let keyscmp = compare_pathkeys(&new.pathkeys, &old.pathkeys);
        if keyscmp != KeysCmp::Different {
            match compare_costs(&new, old, FUZZ, false) {
                CostCmp::Better1 => remove_old = keyscmp != KeysCmp::Better2,
                CostCmp::Better2 => accept = keyscmp == KeysCmp::Better1,
                _ => match keyscmp {
                    KeysCmp::Better1 => remove_old = true,
                    KeysCmp::Better2 => accept = false,
                    _ => {
                        remove_old =
                            compare_costs(&new, old, 1.0000000001, false) == CostCmp::Better1;
                        accept = remove_old;
                    }
                },
            }
        }
        if remove_old {
            list.remove(i);
        } else {
            if new.disabled > old.disabled
                || (new.disabled == old.disabled && new.total >= old.total)
            {
                insert_at = i + 1;
            }
            i += 1;
        }
        if !accept {
            break;
        }
    }
    if accept {
        list.insert(insert_at, new);
    }
}

/// `compare_path_costs(..., TOTAL_COST)` < 0.
fn cheaper_total(a: &Path, b: &Path) -> bool {
    if a.disabled != b.disabled {
        return a.disabled < b.disabled;
    }
    a.total < b.total || (a.total == b.total && a.startup < b.startup)
}

/// `set_cheapest`'s cheapest total path.
fn cheapest(list: &[Path]) -> usize {
    let mut best = 0;
    for (i, p) in list.iter().enumerate().skip(1) {
        if cheaper_total(p, &list[best]) {
            best = i;
        }
    }
    best
}

/// `make_ands_implicit` of an index predicate.
fn ands(e: Expr) -> Vec<Expr> {
    match e {
        Expr::Bool(b) if b.boolop == BoolExprType::And => b.args,
        e => vec![e],
    }
}

/// `ChangeVarNodes(e, 1, rti, 0)`.
/// The indexes of table `relid` the planner can use, in
/// `get_relation_info`'s order (`RelationGetIndexList`'s OID order,
/// reversed by its lcons), with what the catalogs say of each.
fn index_descs(
    cat: &CatalogSnapshot,
    cluster: &storage::Cluster,
    relid: Oid,
) -> Result<Vec<std::sync::Arc<IndexDesc>>> {
    let mut ids: Vec<Oid> = cat.indexes_of(relid).map(|i| i.indexrelid).collect();
    ids.sort_unstable_by(|a, b| b.cmp(a));
    let mut out = Vec::new();
    for id in ids {
        let Some(ind) = cat.index(id) else { continue };
        let am = cat.rel_am(id);
        let is_gin = am == crate::ginutil::GIN_AM_OID;
        let is_spgist = am == storage::spgist::SPGIST_AM_OID;
        // SP-GiST takes GiST's paths (unordered, amcanorderbyop, NULL
        // tests); only its cost estimate differs
        let is_gist = is_spgist || am == crate::gistutil::GIST_AM_OID;
        let is_hash = am == storage::hash::HASH_AM_OID;
        let is_brin = am == crate::brinutil::BRIN_AM_OID;
        let is_bloom = am == catalog::EXT_AM_KIND;
        if !ind.indisvalid
            || cat.rel(id).is_none_or(|_| {
                am != BTREE_AM_OID && !is_gin && !is_gist && !is_hash && !is_brin && !is_bloom
            })
        {
            continue;
        }
        // Opclasses the storage layer can't handle yet.
        if is_spgist {
            if crate::spgistutil::spgist_index(cat, cluster, id).is_err() {
                continue;
            }
        } else if is_gist && crate::gistutil::gist_index(cat, cluster, id).is_err() {
            continue;
        }
        let nkey = ind.indnkeyatts as usize;
        let mut opfamily = Vec::with_capacity(nkey);
        let mut collation = Vec::with_capacity(nkey);
        for i in 0..nkey {
            let Some(opc) = cat.opclass(ind.indclass[i]) else {
                continue;
            };
            opfamily.push(opc.opcfamily);
            collation.push(ind.indcollation.get(i).copied().unwrap_or(0));
        }
        if opfamily.len() != nkey {
            continue;
        }
        let opt = |i: usize| ind.indoption.get(i).copied().unwrap_or(0);
        let mut exprs = match &ind.indexprs {
            Some(s) => crate::nodes::read::string_to_list(s)?,
            None => Vec::new(),
        };
        // RelationGetIndexExpressions: eval_const_expressions
        for e in &mut exprs {
            super::fold_consts(cat, e);
            set_varno(e, 1);
            super::reduce_nulltests(cat, relid, 1, e);
        }
        let mut pred = match &ind.indpred {
            Some(s) => ands(crate::nodes::read::string_to_node(s)?),
            None => Vec::new(),
        };
        for e in &mut pred {
            set_varno(e, 1);
            super::reduce_nulltests(cat, relid, 1, e);
        }
        // make_ands_implicit: a predicate reduced to true is none
        pred.retain(
            |e| !matches!(e, Expr::Const(k) if k.value.as_ref().is_some_and(|d| d.as_bool())),
        );
        out.push(std::sync::Arc::new(IndexDesc {
            oid: id,
            ncolumns: ind.indnatts as usize,
            nkeycolumns: nkey,
            keys: ind.indkey.clone(),
            exprs1: exprs,
            pred1: pred,
            opfamily,
            collation,
            reverse: (0..nkey).map(|i| opt(i) & INDOPTION_DESC != 0).collect(),
            nulls_first: (0..nkey)
                .map(|i| opt(i) & INDOPTION_NULLS_FIRST != 0)
                .collect(),
            unique: ind.indisunique,
            is_btree: !(is_gin || is_gist || is_hash || is_brin || is_bloom),
            is_gin,
            is_brin,
            gist: is_gist,
            spgist: is_spgist,
            hash: is_hash,
            bloom: is_bloom,
            canreturn: (0..ind.indnatts as usize)
                .map(|i| {
                    if is_spgist {
                        crate::spgistutil::can_return(cat, cluster, id, i)
                    } else {
                        !is_hash
                            && !is_brin
                            && !is_bloom
                            && (!is_gist || crate::gistutil::can_return(cat, id, i))
                    }
                })
                .collect(),
        }));
    }
    Ok(out)
}

pub(super) fn set_varno(e: &mut Expr, rti: usize) {
    if let Expr::Var(v) = e
        && v.varlevelsup == 0
        && v.varno == 1
    {
        v.varno = rti;
    }
    for c in e.children_mut() {
        set_varno(c, rti);
    }
}

fn and_of(mut v: Vec<Expr>) -> Expr {
    if v.len() == 1 {
        return v.pop().unwrap();
    }
    Expr::Bool(BoolExpr {
        boolop: BoolExprType::And,
        args: v,
        location: Loc(-1),
    })
}

fn or_of(mut v: Vec<Expr>) -> Expr {
    if v.len() == 1 {
        return v.pop().unwrap();
    }
    Expr::Bool(BoolExpr {
        boolop: BoolExprType::Or,
        args: v,
        location: Loc(-1),
    })
}

fn bool_const(b: bool) -> Expr {
    Expr::Const(Const {
        consttype: types::typoid::BOOL,
        consttypmod: -1,
        constcollid: 0,
        constlen: 1,
        value: Some(types::Datum::from_bool(b)),
        location: Loc(-1),
    })
}

impl<'a> Rel<'a, '_> {
    fn col_stat(&self, v: &Var) -> Option<ColStat<'a>> {
        (v.varno == self.r.rti && v.varlevelsup == 0).then(|| {
            let unique = self.indexes.iter().any(|i| {
                i.unique
                    && i.nkeycolumns == 1
                    && i.keys[0] == v.varattno
                    && (i.pred.is_empty() || i.pred_ok)
            });
            ColStat {
                pages: self.pages,
                cluster: Some(self.cluster),
                ..ColStat::of(self.cat, self.r.relid, v.varattno, self.tuples, unique)
            }
        })
    }

    fn selectivity(&self, quals: &[&Expr]) -> f64 {
        // (each path's costing asks again for the same quals: stock keeps
        // a clause's selectivity in its RestrictInfo)
        if let Some(&(_, s)) = (self.sel_memo.borrow().iter())
            .find(|(k, _)| k.len() == quals.len() && k.iter().zip(quals).all(|(a, b)| a == *b))
        {
            return s;
        }
        let s = self.selectivity_uncached(quals);
        (self.sel_memo.borrow_mut()).push((quals.iter().map(|&e| e.clone()).collect(), s));
        s
    }

    fn selectivity_uncached(&self, quals: &[&Expr]) -> f64 {
        let (rti, rel) = (self.r.rti, (self.r.relid, self.tuples, !self.expr_stats));
        if self.r.phv_quals.is_empty() {
            return cost::selectivity_with_index_exprs(
                self.cat,
                quals,
                &|varno| (varno == rti).then_some(rel),
                &|v| self.col_stat(v),
            );
        }
        // a qual computing a lateral PlaceHolderVar (its outer Vars nested
        // loop parameters by now) reads the PlaceHolderVar, a variable of
        // this relation without statistics (examine_variable)
        let phv: Vec<Expr> = (quals.iter())
            .filter(|q| self.r.phv_quals.contains(q))
            .map(|q| {
                let mut q = (*q).clone();
                super::phv_params_as_rel_vars(&mut q, rti);
                q
            })
            .collect();
        let quals: Vec<&Expr> = (quals.iter().copied())
            .filter(|q| !self.r.phv_quals.contains(q))
            .chain(&phv)
            .collect();
        let quals = &quals[..];
        cost::selectivity_with_index_exprs(
            self.cat,
            quals,
            &|varno| (varno == rti).then_some(rel),
            &|v| self.col_stat(v),
        )
    }

    fn qual_cost<'e>(&self, es: impl IntoIterator<Item = &'e Expr>) -> QualCost {
        self.cp.qual_cost(self.cat, es, &|sp| sp.cost)
    }

    /// `get_relation_info`'s index list.
    fn relation_info(&self, env: &Env) -> Result<Vec<IndexOpt>> {
        let cat = self.cat;
        // matches src/backend/optimizer/util/plancat.c get_relation_info
        // (IgnoreSystemIndexes && IsSystemRelation: hasindex = false)
        if env.enable.ignore_system_indexes && self.r.relid < storage::xact::FIRST_NORMAL_OBJECT_ID
        {
            return Ok(Vec::new());
        }
        let descs =
            cat.rel_derived(self.r.relid, || index_descs(cat, env.cluster, self.r.relid))?;
        let rti = self.r.rti;
        let at_rti = |v: &Vec<Expr>| {
            let mut v = v.clone();
            if rti != 1 {
                v.iter_mut().for_each(|e| set_varno(e, rti));
            }
            v
        };
        let mut out = Vec::with_capacity(descs.len());
        for d in descs.iter() {
            let id = d.oid;
            let brin = if d.is_brin {
                match crate::brinutil::plan_stats(cat, env.cluster, id) {
                    Some(s) => Some(s),
                    None => continue,
                }
            } else {
                None
            };
            let bt = if d.is_btree {
                let Ok(bt) = crate::partsupport::btree_shared(cat, env.cluster, id) else {
                    continue;
                };
                Some(bt)
            } else {
                None
            };
            let pred = at_rti(&d.pred1);
            let ipages = cat
                .locator(env.cluster, id)
                .and_then(|l| env.cluster.nblocks(l))
                .unwrap_or(0) as f64;
            let (pages, tuples) = if pred.is_empty() {
                (ipages, self.tuples)
            } else {
                (
                    ipages,
                    self.partial_index_tuples(id, ipages).min(self.tuples),
                )
            };
            let tree_height = match &bt {
                Some(bt) => {
                    storage::nbtree::scan::tree_height(env.cluster, bt, ipages as u32)? as f64
                }
                // gistcostestimate
                None if d.gist && pages > 1.0 => (pages.ln() / 100f64.ln()).trunc(),
                None => 0.0,
            };
            let gin = if d.is_gin {
                let Some(ind) = cat.index(id) else { continue };
                let gix = storage::gin::GinIndex {
                    loc: cat.locator(env.cluster, id)?,
                    name: cat.rel(id).map_or(String::new(), |r| r.relname.clone()),
                    keys: Vec::new(),
                    cmp: Vec::new(),
                    enc: "UTF8",
                };
                let cols = cat.columns(id);
                Some(GinPlan {
                    stats: storage::gin::stats(env.cluster, &gix)?,
                    ops: (0..d.nkeycolumns)
                        .map(|i| {
                            let kt = cols.get(i).map_or(0, |a| a.atttypid);
                            crate::ginutil::column_opclass(
                                cat,
                                ind.indclass[i],
                                kt,
                                &crate::funccmds::ExtCx::new(None),
                            )
                            .ok()
                            .map(|x| x.0)
                        })
                        .collect(),
                })
            } else {
                None
            };
            let pred_ok = !pred.is_empty() && implied_by_list(cat, &pred, &self.r.quals);
            // a !amoptionalkey index keeps the implied quals
            let restrict = if pred.is_empty() || self.r.is_target || d.hash {
                None
            } else {
                Some(
                    (self.r.quals.iter())
                        .filter(|q| !implied_by(cat, q, &pred))
                        .cloned()
                        .collect(),
                )
            };
            out.push(IndexOpt {
                d: d.clone(),
                exprs: at_rti(&d.exprs1),
                pred,
                pred_ok,
                pages,
                tuples,
                tree_height,
                restrict,
                gin,
                brin,
            });
        }
        Ok(out)
    }

    /// `estimate_rel_size` for an index: tuples from pg_class density.
    fn partial_index_tuples(&self, id: Oid, curpages: f64) -> f64 {
        let cat = self.cat;
        if curpages == 0.0 {
            return 0.0;
        }
        let (mut relpages, reltuples) = cat
            .rel(id)
            .map_or((0.0, -1.0), |c| (c.relpages as f64, c.reltuples as f64));
        let mut cur = curpages;
        if relpages > 0.0 {
            cur -= 1.0;
            relpages -= 1.0;
        }
        let density = if reltuples >= 0.0 && relpages > 0.0 {
            reltuples / relpages
        } else {
            let width: i32 = cat
                .columns(id)
                .iter()
                .map(|a| cost::typavgwidth(cat, a.atttypid, a.atttypmod))
                .sum::<i32>()
                + 28;
            ((storage::BLCKSZ as i32 - 24) / width) as f64
        };
        (density * cur).round_ties_even()
    }

    /// `cost_seqscan`.
    fn seqscan(&self) -> Path {
        let qc = self.qual_cost(&self.r.quals);
        let startup = qc.startup;
        let total = startup
            + (self.cp.cpu_tuple_cost + qc.per_tuple) * self.tuples
            + self.cp.seq_page_cost * self.pages;
        Path {
            kind: Kind::Seq,
            startup,
            total,
            rows: self.rows,
            disabled: !self.en.seqscan as u32,
            pathkeys: Vec::new(),
            tag: 0,
            workers: 0,
        }
    }

    /// `cost_seqscan` of a parallel seq scan with `workers`: per worker.
    fn partial_seqscan(&self, workers: u32) -> Path {
        let qc = self.qual_cost(&self.r.quals);
        let div = self.cp.parallel_divisor(workers);
        let startup = qc.startup;
        Path {
            kind: Kind::Seq,
            startup,
            total: startup
                + (self.cp.cpu_tuple_cost + qc.per_tuple) * self.tuples / div
                + self.cp.seq_page_cost * self.pages,
            rows: clamp_row_est(self.rows / div),
            disabled: !self.en.seqscan as u32,
            pathkeys: Vec::new(),
            tag: 0,
            workers,
        }
    }

    /// The relation's `partial_pathlist` (`create_plain_partial_paths`,
    /// the parallel TID range scan of `create_tidscan_paths`), cheapest
    /// first.
    fn partial_paths(&self) -> Vec<Path> {
        let w = self.want.partial_workers;
        let mut list = Vec::new();
        if !self.want.parallel {
            return list;
        }
        if w > 0 {
            add_partial_path(&mut list, self.partial_seqscan(w));
        }
        for p in self.partial_ix.borrow().iter() {
            add_partial_path(&mut list, p.clone());
        }
        if w > 0
            && self.en.tidscan
            && let Some(p) = self.tidrange_path(w)
        {
            add_partial_path(&mut list, p);
        }
        list
    }

    /// A sorted Gather Merge's rows: the relation's
    /// (generate_useful_gather_paths), or create_ordered_paths'
    /// (`compute_gather_rows`) when fewer and this table is the query's
    /// only one, with no grouping above.
    fn gather_merge_rows(&self, sub: &Path) -> f64 {
        match self.want.gather.is_none() && self.want.unordered.is_empty() {
            true => (self.cp).sorted_gather_rows(sub.rows, sub.workers, self.rows),
            false => self.rows,
        }
    }

    /// `generate_useful_gather_paths`: a Gather over the cheapest partial
    /// path, Gather Merges over the sorted ones and the cheapest one sorted
    /// on `query_pathkeys` (when they're over this table and parallel
    /// safe).
    fn gather_paths(&self, paths: &mut Vec<Path>, partial: &[Path]) {
        let Some(cheapest) = partial.first() else {
            return;
        };
        // `sort`: sorted first, incrementally with that many presorted keys
        let gather = |sub: &Path, keys: Vec<PathKey>, sort: Option<usize>| {
            let est = |p: &Path| cost::Est {
                startup: p.startup,
                total: p.total,
                rows: p.rows,
                width: self.want.width,
            };
            let (g, disabled) = if keys.is_empty() {
                (
                    self.cp.gather(est(sub), sub.workers, Some(self.rows)),
                    sub.disabled,
                )
            } else if let Some(n) = sort {
                let sorted = if n > 0 {
                    let exprs: Vec<&Expr> = keys[..n].iter().map(|k| &k.expr).collect();
                    let groups = self.num_groups(&exprs, sub.rows.max(2.0));
                    self.cp.incremental_sort(est(sub), Some(groups), None)
                } else {
                    self.cp.sort(est(sub), None)
                };
                (
                    self.cp
                        .gather_merge(sorted, sub.workers, Some(self.gather_merge_rows(sub))),
                    sub.disabled + !self.en.sort as u32,
                )
            } else {
                (
                    self.cp.gather_merge(est(sub), sub.workers, Some(self.rows)),
                    sub.disabled,
                )
            };
            Path {
                kind: if keys.is_empty() {
                    Kind::Gather(Box::new(sub.clone()))
                } else {
                    Kind::GatherMerge(Box::new(sub.clone()))
                },
                startup: g.startup,
                total: g.total,
                rows: g.rows,
                disabled,
                pathkeys: keys,
                tag: 0,
                workers: 0,
            }
        };
        self.add_path(paths, gather(cheapest, Vec::new(), None));
        // generate_gather_paths: the sorted partial paths
        for p in partial.iter().filter(|p| !p.pathkeys.is_empty()) {
            self.add_path(paths, gather(p, p.pathkeys.clone(), None));
        }
        let keys = self.want.gather.as_ref().unwrap_or(&self.want.pathkeys);
        let rti = self.r.rti;
        let ok = keys.iter().all(|k| {
            let vs = k.expr.vars();
            vs.iter().all(|v| v.varno == rti && v.varlevelsup == 0)
                && super::parallel::sortable_early(self.cat, &k.expr)
        });
        if keys.is_empty() || !ok {
            return;
        }
        // the cheapest partial path sorted, and any partially sorted one
        // incrementally sorted
        for (i, p) in partial.iter().enumerate() {
            if contained_in(keys, &p.pathkeys) {
                continue;
            }
            let n = self.presorted(keys, &p.pathkeys);
            if i == 0 || n > 0 {
                self.add_path(paths, gather(p, keys.clone(), Some(n)));
            }
        }
    }

    /// The leading `keys` that `have` already gives, when an incremental
    /// sort is allowed.
    fn presorted(&self, keys: &[PathKey], have: &[PathKey]) -> usize {
        match self.en.incremental_sort {
            true => keys.iter().zip(have).take_while(|(a, b)| a == b).count(),
            false => 0,
        }
    }

    /// A Sort of `child` (this table's scan) on `keys`.
    fn sort_on(&self, child: Plan, keys: &[PathKey]) -> Plan {
        let layout = child.layout();
        let mut exprs: Vec<Expr> = Vec::new();
        let mut sk = Vec::new();
        for k in keys {
            let col = match &k.expr {
                Expr::Var(v) if layout.contains(&(v.varno, v.varattno)) => {
                    layout.iter().position(|l| *l == (v.varno, v.varattno))
                }
                e => {
                    exprs.push(e.clone());
                    Some(layout.len() + exprs.len() - 1)
                }
            };
            let t = super::joinpath::family_type(self.cat, k.opfamily, k.expr.typ());
            sk.push(SortKey {
                col: col.unwrap_or(0),
                cmp_proc: self.cat.amproc(k.opfamily, t, t, 1).map_or(0, |p| p.amproc),
                opfamily: Some((k.opfamily, t)),
                reverse: k.reverse,
                nulls_first: k.nulls_first,
                collation: Some(k.collation),
            });
        }
        Plan::Sort {
            keys: sk,
            exprs,
            presorted: 0,
            child: Box::new(child),
        }
    }

    fn add_path(&self, list: &mut Vec<Path>, mut p: Path) {
        use ext::hooks::pgs::{CONSIDER_NONPARTIAL as PGS_NONPARTIAL, GATHER, GATHER_MERGE};
        let deny = self.want.advice_deny;
        let gather_off = match &p.kind {
            Kind::Gather(_) => deny & GATHER != 0,
            Kind::GatherMerge(_) => deny & GATHER_MERGE != 0 || !self.en.gathermerge,
            _ => p.workers == 0 && deny & PGS_NONPARTIAL != 0,
        };
        // (a Gather's own bit, plus its partial scan's)
        let scan_off = (self.advice.as_ref()).is_some_and(|a| !self.follows(&p.kind, a));
        p.disabled += match p.kind {
            Kind::Gather(_) | Kind::GatherMerge(_) => gather_off as u32 + scan_off as u32,
            _ => (gather_off || scan_off) as u32,
        };
        add_path(list, p, self.consider_startup);
    }

    /// The path is of a strategy `a` leaves.
    fn follows(&self, k: &Kind, a: &ScanAdvice) -> bool {
        use ext::hooks::pgs;
        let on = |bit: u64| a.mask & bit != 0;
        match k {
            Kind::Gather(p) | Kind::GatherMerge(p) => self.follows(&p.kind, a),
            Kind::Seq => on(pgs::SEQSCAN),
            Kind::Bitmap(_) => on(pgs::BITMAPSCAN),
            Kind::Tid(..) => on(pgs::TIDSCAN),
            Kind::Index(ip) => {
                on(if ip.only {
                    pgs::INDEXONLYSCAN
                } else {
                    pgs::INDEXSCAN
                }) && !a.disabled_indexes.contains(&self.indexes[ip.index].oid)
            }
        }
    }

    /// A join clause (a parameterized path's index condition).
    fn is_join(&self, c: &IClause) -> bool {
        let join = &self.r.quals[self.r.quals.len() - self.nppi..];
        self.ec_class(&c.rinfo).is_some()
            || join.contains(&c.rinfo)
            // (an arm of a join clause's OR: build_paths_for_OR's
            // outer_relids are its clauses' own)
            || (join.iter().any(|j| is_or(j).is_some()) && {
                fn ids(e: &Expr, out: &mut Vec<usize>) {
                    if let Expr::Param(p) = e {
                        out.push(p.paramid);
                    }
                    e.children().for_each(|c| ids(c, out));
                }
                let (mut own, mut base) = (Vec::new(), Vec::new());
                ids(&c.rinfo, &mut own);
                join.iter().for_each(|j| ids(j, &mut base));
                let mut plain = Vec::new();
                (self.r.quals[..self.r.quals.len() - self.nppi].iter())
                    .for_each(|q| ids(q, &mut plain));
                own.iter().any(|i| base.contains(i) && !plain.contains(i))
            })
    }

    /// The loop count and rows of an index path on `clauses`:
    /// parameterized if a join clause is among them.
    fn param_of(&self, clauses: &[IClause]) -> (f64, f64) {
        if clauses.iter().any(|c| self.is_join(c)) {
            (self.loop_count, self.rows)
        } else {
            (1.0, self.base_rows)
        }
    }

    fn tree_is_join(&self, b: &Bitmap) -> bool {
        match b {
            Bitmap::Index(ip) => ip.clauses.iter().any(|c| self.is_join(c)),
            Bitmap::And(cs, ..) | Bitmap::Or(cs, ..) => cs.iter().any(|c| self.tree_is_join(c)),
        }
    }

    /// `get_indexpath_pages`.
    fn tree_pages(&self, b: &Bitmap) -> f64 {
        match b {
            Bitmap::Index(ip) => self.indexes[ip.index].pages,
            Bitmap::And(cs, ..) | Bitmap::Or(cs, ..) => cs.iter().map(|c| self.tree_pages(c)).sum(),
        }
    }

    /// The equivalence class of a class-made join clause.
    fn ec_class(&self, e: &Expr) -> Option<usize> {
        self.ec_clauses.iter().find(|(c, _)| c == e).map(|c| c.1)
    }

    /// `is_redundant_with_indexclauses`: a class-made join clause whose
    /// class an index clause enforces.
    fn redundant_with(&self, q: &Expr, clauses: &[IClause]) -> bool {
        self.ec_class(q)
            .is_some_and(|k| clauses.iter().any(|c| self.ec_class(&c.rinfo) == Some(k)))
    }

    // --- TID scans (tidpath.c) ---

    fn is_ctid(&self, e: &Expr) -> bool {
        matches!(e, Expr::Var(v) if v.varno == self.r.rti && v.varattno == -1
            && v.varlevelsup == 0 && v.vartype == types::typoid::TID)
    }

    /// `IsBinaryTidClause`: the operator, if `ctid op pseudoconstant` (or
    /// the commuted form).
    fn binary_tid_clause(&self, q: &Expr) -> Option<Oid> {
        let Expr::Op(o) = q else { return None };
        if o.kind != OpKind::Op || o.args.len() != 2 {
            return None;
        }
        let (l, r) = (&o.args[0], &o.args[1]);
        ((self.is_ctid(l) && self.other_ok(r)) || (self.is_ctid(r) && self.other_ok(l)))
            .then_some(o.opno)
    }

    /// `IsTidEqualClause` or `IsTidEqualAnyClause`.
    fn tid_equal_or_any(&self, q: &Expr) -> bool {
        match q {
            Expr::ScalarArrayOp(s) => {
                s.opno == crate::exec::tidscan::TID_EQ
                    && s.use_or
                    && self.is_ctid(&s.args[0])
                    && self.other_ok(&s.args[1])
            }
            _ => self.binary_tid_clause(q) == Some(crate::exec::tidscan::TID_EQ),
        }
    }

    /// `TidQualFromRestrictInfoList`.
    fn tid_quals_from(&self, rlist: &[&Expr]) -> Vec<Expr> {
        let mut tidclause: Option<&Expr> = None;
        let mut orlist: Vec<Expr> = Vec::new();
        for &q in rlist {
            if let Expr::Bool(b) = q
                && b.boolop == BoolExprType::Or
            {
                let mut rlst: Vec<Expr> = Vec::new();
                for arm in &b.args {
                    let sub: Vec<Expr> = match arm {
                        Expr::Bool(a) if a.boolop == BoolExprType::And => {
                            self.tid_quals_from(&a.args.iter().collect::<Vec<_>>())
                        }
                        _ if self.tid_equal_or_any(arm) && self.promotable(arm) => {
                            vec![arm.clone()]
                        }
                        _ => Vec::new(),
                    };
                    if sub.is_empty() {
                        rlst.clear();
                        break;
                    }
                    rlst.extend(sub);
                }
                if !rlst.is_empty() && (orlist.is_empty() || rlst.len() < orlist.len()) {
                    orlist = rlst;
                }
            } else if tidclause.is_none() && self.tid_equal_or_any(q) && self.promotable(q) {
                tidclause = Some(q);
            }
        }
        match tidclause {
            Some(q) => vec![q.clone()],
            None => orlist,
        }
    }

    /// `BuildParameterizedTidPaths` (tidpath.c): one TID scan per
    /// `ctid = outer` join clause moved into the scan or made from an
    /// equivalence class (`ec_member_matches_ctid`).
    fn param_tid_paths(&self, paths: &mut Vec<Path>) {
        if !self.en.tidscan {
            return;
        }
        let ppi = &self.r.quals[self.r.quals.len() - self.nppi..];
        let mut seen: Vec<&Expr> = Vec::new();
        for c in ppi.iter().chain(self.ec_clauses.iter().map(|(e, _)| e)) {
            if seen.contains(&c)
                || !self.promotable(c)
                || self.binary_tid_clause(c) != Some(crate::exec::tidscan::TID_EQ)
            {
                continue;
            }
            seen.push(c);
            // cost_tidscan with param_info: one tuple, all quals but the
            // TID one (ppi_clauses included) per tuple
            let all = self.qual_cost(&self.r.quals);
            let tc = self.qual_cost(std::slice::from_ref(c));
            let startup = all.startup + tc.per_tuple;
            let cpu_per_tuple = self.cp.cpu_tuple_cost + all.per_tuple - tc.per_tuple;
            let total = startup + self.cp.random_page_cost + cpu_per_tuple;
            self.add_path(
                paths,
                Path {
                    kind: Kind::Tid(vec![c.clone()], false),
                    startup,
                    total,
                    rows: self.rows,
                    disabled: 0,
                    pathkeys: Vec::new(),
                    tag: 0,
                    workers: 0,
                },
            );
        }
    }

    /// `create_tidscan_paths`; a `WHERE CURRENT OF` TID scan replaces the
    /// other paths.
    fn tid_paths(&self, paths: &mut Vec<Path>) {
        let quals: Vec<&Expr> = self.r.quals.iter().collect();
        let cur = quals.iter().find(|q| {
            matches!(q, Expr::CurrentOf(c) if c.args.first().is_some_and(|a| self.is_ctid(a)))
                && self.promotable(q)
        });
        if !self.en.tidscan && cur.is_none() {
            return;
        }
        // WHERE CURRENT OF: the TID scan is the only path that works
        if cur.is_some() {
            paths.clear();
        }
        let tidquals = match cur {
            Some(q) => vec![(*q).clone()],
            None => self.tid_quals_from(&quals),
        };
        let (cp, rows) = (&self.cp, self.rows);
        if !tidquals.is_empty() {
            let all = self.qual_cost(&self.r.quals);
            // cost_tidscan
            let ntuples: f64 = tidquals
                .iter()
                .map(|q| match q {
                    Expr::ScalarArrayOp(s) => cost::estimate_array_length(&s.args[1]),
                    _ => 1.0,
                })
                .sum();
            let tc = self.qual_cost(&tidquals);
            let startup = all.startup + tc.per_tuple;
            let cpu_per_tuple = cp.cpu_tuple_cost + all.per_tuple - tc.per_tuple;
            let total = startup + cp.random_page_cost * ntuples + cpu_per_tuple * ntuples;
            self.add_path(
                paths,
                Path {
                    kind: Kind::Tid(tidquals, false),
                    startup,
                    total,
                    rows,
                    disabled: 0,
                    pathkeys: Vec::new(),
                    tag: 0,
                    workers: 0,
                },
            );
            if cur.is_some() {
                return;
            }
        }
        if let Some(p) = self.tidrange_path(0) {
            self.add_path(paths, p);
        }
    }

    /// `create_tidrangescan_path` (`TidRangeQualFromRestrictInfoList`)
    /// with `workers` (0: not partial).
    fn tidrange_path(&self, workers: u32) -> Option<Path> {
        use crate::exec::tidscan::{TID_GE, TID_GT, TID_LE, TID_LT};
        let rangequals: Vec<Expr> = (self.r.quals.iter())
            .filter(|q| {
                matches!(
                    self.binary_tid_clause(q),
                    Some(TID_LT | TID_LE | TID_GT | TID_GE)
                )
            })
            .cloned()
            .collect();
        if rangequals.is_empty() {
            return None;
        }
        // cost_tidrangescan
        let cp = &self.cp;
        let all = self.qual_cost(&self.r.quals);
        let sel = self.selectivity(&rangequals.iter().collect::<Vec<_>>());
        let pages = (sel * self.pages).ceil().max(1.0);
        let ntuples = sel * self.tuples;
        let tc = self.qual_cost(&rangequals);
        let startup = all.startup + tc.per_tuple;
        let cpu_per_tuple = cp.cpu_tuple_cost + all.per_tuple - tc.per_tuple;
        let mut cpu_run = cpu_per_tuple * ntuples;
        let mut rows = self.rows;
        if workers > 0 {
            let div = cp.parallel_divisor(workers);
            cpu_run /= div;
            rows = clamp_row_est(rows / div);
        }
        Some(Path {
            kind: Kind::Tid(rangequals, true),
            startup,
            total: startup + cpu_run + cp.random_page_cost + cp.seq_page_cost * (pages - 1.0),
            rows,
            disabled: 0,
            pathkeys: Vec::new(),
            tag: 0,
            workers,
        })
    }

    // --- clause matching ---

    /// `match_index_to_operand`.
    fn matches_col(&self, ix: &IndexOpt, col: usize, operand: &Expr) -> bool {
        let operand = strip(operand);
        if ix.keys[col] != 0 {
            return matches!(operand, Expr::Var(v) if v.varno == self.r.rti
                && v.varlevelsup == 0 && v.varattno == ix.keys[col]);
        }
        let e = ix.col_expr(self.r.rti, self.cat, self.r.relid, col);
        same_expr(strip(&e), operand)
    }

    /// The other operand of an index clause: no Vars of this table, no
    /// volatile functions.
    fn other_ok(&self, e: &Expr) -> bool {
        !e.vars()
            .iter()
            .any(|v| v.varno == self.r.rti && v.varlevelsup == 0)
            && !cost::func_volatility(self.cat, e, b'v')
    }

    fn op_in_family(&self, opno: Oid, fam: Oid) -> bool {
        self.cat
            .amops_of(opno)
            .any(|a| a.amopfamily == fam && a.amoppurpose == b's')
    }

    fn coll_ok(ix: &IndexOpt, col: usize, coll: Oid) -> bool {
        ix.collation[col] == 0 || ix.collation[col] == coll
    }

    /// A qual that may be an index condition: one that needn't wait for
    /// a lower-security-level qual (`restriction_is_securely_promotable`).
    fn promotable(&self, q: &Expr) -> bool {
        !self.r.phv_quals.contains(q)
            && super::securely_promotable(self.cat, self.r.security, self.r.qual_level, q)
    }

    /// `match_clause_to_index`: the first key column the clause matches.
    fn match_clause(&self, ix: &IndexOpt, clause: &Expr) -> Option<IClause> {
        (0..ix.nkeycolumns).find_map(|col| self.match_clause_to_col(ix, col, clause))
    }

    /// `match_clause_to_indexcol`.
    fn match_clause_to_col(&self, ix: &IndexOpt, col: usize, clause: &Expr) -> Option<IClause> {
        let fam = ix.opfamily[col];
        if (BOOL_FAMILIES.contains(&fam) || self.op_in_family(BOOLEAN_EQUAL_OPERATOR, fam))
            && let Some(c) = self.match_boolean(ix, col, clause)
        {
            return Some(c);
        }
        // (function calls: their support functions' index conditions)
        // GIN: operator clauses only (no amsearcharray, amsearchnulls)
        let gin = ix.gin.is_some();
        if gin && !matches!(clause, Expr::Op(_) | Expr::Func(_)) {
            return None;
        }
        // GiST: operators and NULL tests (no amsearcharray)
        if ix.gist && !matches!(clause, Expr::Op(_) | Expr::NullTest(_) | Expr::Func(_)) {
            return None;
        }
        // bloom: operators only (no amsearcharray, amsearchnulls)
        if ix.bloom && !matches!(clause, Expr::Op(_)) {
            return None;
        }
        // BRIN: operators and NULL tests only
        if ix.brin.is_some() && !matches!(clause, Expr::Op(_) | Expr::NullTest(_)) {
            return None;
        }
        // hash: operators, and = ANY for bitmap scans only (no
        // amsearcharray, amsearchnulls)
        if ix.hash && !matches!(clause, Expr::Op(_) | Expr::ScalarArrayOp(_) | Expr::Func(_)) {
            return None;
        }
        let one = |q: Option<Expr>| {
            Some(Rc::new(IClauseData {
                rinfo: clause.clone(),
                id: clause,
                conds: q.into_iter().collect(),
                col,
                lossy: false,
            }))
        };
        // get_index_clause_from_support
        let support = |funcid: Oid, indexarg: usize| {
            let (quals, lossy) = super::likesupport::index_condition(
                self.cat,
                clause,
                funcid,
                indexarg,
                fam,
                ix.collation[col],
            )?;
            // (get_index_clause_from_support: no conditions, no clause)
            if quals.is_empty() {
                return None;
            }
            Some(Rc::new(IClauseData {
                rinfo: clause.clone(),
                id: clause,
                conds: quals,
                col,
                lossy,
            }))
        };
        match clause {
            Expr::Op(o) if o.kind == OpKind::Op && o.args.len() == 2 => {
                let (l, r) = (&o.args[0], &o.args[1]);
                if self.matches_col(ix, col, l) && self.other_ok(r) {
                    if Self::coll_ok(ix, col, o.inputcollid) && self.op_in_family(o.opno, fam) {
                        return one(None);
                    }
                    return support(o.opfuncid, 0);
                }
                if self.matches_col(ix, col, r) && self.other_ok(l) {
                    let com = self.cat.oper(o.opno).map_or(0, |op| op.oprcom);
                    if Self::coll_ok(ix, col, o.inputcollid)
                        && com != 0
                        && self.op_in_family(com, fam)
                    {
                        let mut c = o.clone();
                        c.opno = com;
                        c.opfuncid = self.cat.oper(com).map_or(0, |op| op.oprcode);
                        c.args = vec![r.clone(), l.clone()];
                        return one(Some(Expr::Op(c)));
                    }
                    return support(o.opfuncid, 1);
                }
                None
            }
            // match_funcclause_to_indexcol
            Expr::Func(f) => {
                let i = f.args.iter().position(|a| self.matches_col(ix, col, a))?;
                support(f.funcid, i)
            }
            Expr::ScalarArrayOp(s) => {
                if s.use_or
                    && self.matches_col(ix, col, &s.args[0])
                    && self.other_ok(&s.args[1])
                    && Self::coll_ok(ix, col, s.inputcollid)
                    && self.op_in_family(s.opno, fam)
                {
                    return one(None);
                }
                None
            }
            Expr::NullTest(n) if !n.argisrow && self.matches_col(ix, col, &n.arg) => one(None),
            Expr::Bool(b) if b.boolop == BoolExprType::Or => self
                .match_orclause(ix, col, &b.args)
                .and_then(|q| one(Some(q))),
            Expr::RowCompare(rc) if !gin && !ix.gist && ix.brin.is_none() && !ix.hash => {
                self.match_rowcompare(ix, col, clause, rc)
            }
            _ => None,
        }
    }

    /// `match_rowcompare_to_indexcol` + `expand_indexqual_rowcompare`
    /// (indxpath.c): the row's first column matches `col`; later columns
    /// join in while they match some key column the same way (same side,
    /// same strategy). A truncated row is lossy and its `<` / `>` become
    /// `<=` / `>=`.
    fn match_rowcompare(
        &self,
        ix: &IndexOpt,
        col: usize,
        clause: &Expr,
        rc: &RowCompareExpr,
    ) -> Option<IClause> {
        if !Self::coll_ok(ix, col, rc.inputcollids[0]) {
            return None;
        }
        let var_on_left = if self.matches_col(ix, col, &rc.largs[0]) && self.other_ok(&rc.rargs[0])
        {
            true
        } else if self.matches_col(ix, col, &rc.rargs[0]) && self.other_ok(&rc.largs[0]) {
            false
        } else {
            return None;
        };
        let (vargs, cargs) = if var_on_left {
            (&rc.largs, &rc.rargs)
        } else {
            (&rc.rargs, &rc.largs)
        };
        let commute = |op: Oid| {
            if var_on_left {
                Some(op)
            } else {
                self.cat.oper(op).map(|o| o.oprcom).filter(|&c| c != 0)
            }
        };
        let props = |op: Oid, fam: Oid| {
            self.cat
                .amops_of(op)
                .find(|a| a.amopfamily == fam && a.amoppurpose == b's')
                .map(|a| (a.amopstrategy, a.amoplefttype, a.amoprighttype))
        };
        let op = commute(rc.opnos[0])?;
        let (mut strategy, lt, rt) = props(op, ix.opfamily[col])?;
        if !matches!(strategy, BT_LT | BT_LE | BT_GE | BT_GT) {
            return None;
        }
        let mut ops = vec![op];
        let mut members = vec![(ix.opfamily[col], lt, rt)];
        while ops.len() < vargs.len() {
            let n = ops.len();
            let Some(op) = commute(rc.opnos[n]) else {
                break;
            };
            if !self.other_ok(&cargs[n]) {
                break;
            }
            // the Var side can match any key column of the index
            let Some((fam, lt, rt)) = (0..ix.nkeycolumns).find_map(|i| {
                let p = props(op, ix.opfamily[i])?;
                (self.matches_col(ix, i, &vargs[n])
                    && p.0 == strategy
                    && Self::coll_ok(ix, i, rc.inputcollids[n]))
                .then_some((ix.opfamily[i], p.1, p.2))
            }) else {
                break;
            };
            ops.push(op);
            members.push((fam, lt, rt));
        }
        let n = ops.len();
        let lossy = n != rc.opnos.len();
        let qual = if var_on_left && !lossy {
            clause.clone()
        } else {
            if lossy && (strategy == BT_LT || strategy == BT_GT) {
                strategy = if strategy == BT_LT { BT_LE } else { BT_GE };
                ops = members
                    .iter()
                    .map(|&(fam, lt, rt)| self.cat.amop(fam, lt, rt, strategy).map(|a| a.amopopr))
                    .collect::<Option<_>>()?;
            }
            if n > 1 {
                Expr::RowCompare(Box::new(RowCompareExpr {
                    rctype: strategy,
                    opnos: ops,
                    opfamilies: rc.opfamilies[..n].to_vec(),
                    inputcollids: rc.inputcollids[..n].to_vec(),
                    largs: vargs[..n].to_vec(),
                    rargs: cargs[..n].to_vec(),
                }))
            } else {
                Expr::Op(OpExpr {
                    kind: OpKind::Op,
                    opno: ops[0],
                    opfuncid: self.cat.oper(ops[0]).map_or(0, |o| o.oprcode),
                    opresulttype: types::typoid::BOOL,
                    opretset: false,
                    opcollid: 0,
                    inputcollid: rc.inputcollids[0],
                    args: vec![vargs[0].clone(), cargs[0].clone()],
                    location: Loc(-1),
                })
            }
        };
        Some(Rc::new(IClauseData {
            rinfo: clause.clone(),
            id: clause,
            conds: vec![qual],
            col,
            lossy,
        }))
    }

    /// `match_orclause_to_indexcol`: `col op c1 OR col op c2 ...` (same
    /// operator, constant type and collation) as `col op ANY (...)`.
    fn match_orclause(&self, ix: &IndexOpt, col: usize, args: &[Expr]) -> Option<Expr> {
        let mut first: Option<(Oid, Oid, Oid)> = None;
        let mut ixe: Option<&Expr> = None;
        let mut consts: Vec<Expr> = Vec::new();
        for arg in args {
            let Expr::Op(o) = arg else { return None };
            if o.kind != OpKind::Op || o.args.len() != 2 {
                return None;
            }
            let (l, r) = (&o.args[0], &o.args[1]);
            let (ie, ce, opno) = if self.matches_col(ix, col, l) && self.other_ok(r) {
                (l, r, o.opno)
            } else if self.matches_col(ix, col, r) && self.other_ok(l) {
                let com = self.cat.oper(o.opno).map_or(0, |op| op.oprcom);
                if com == 0 {
                    return None;
                }
                (r, l, com)
            } else {
                return None;
            };
            match first {
                None => {
                    let ct = ce.typ();
                    let at = self.cat.typ(ct).map_or(0, |t| t.typarray);
                    if !Self::coll_ok(ix, col, o.inputcollid)
                        || !self.op_in_family(opno, ix.opfamily[col])
                        || at == 0
                        || ct == catalog::pseudo::RECORD
                        || ie.typ() == catalog::pseudo::RECORD
                    {
                        return None;
                    }
                    first = Some((opno, ct, o.inputcollid));
                }
                Some((op, ct, coll)) => {
                    if op != opno || coll != o.inputcollid || ct != ce.typ() {
                        return None;
                    }
                }
            }
            ixe = Some(ie);
            consts.push(ce.clone());
        }
        let (opno, ct, coll) = first?;
        let at = self.cat.typ(ct).map_or(0, |t| t.typarray);
        // make_SAOP_expr: an array constant if every element is one
        let mut arr = Expr::Array(ArrayExpr {
            array_typeid: at,
            array_collid: coll,
            element_typeid: ct,
            elements: consts,
            multidims: false,
            location: Loc(-1),
            list_start: Loc(-1),
            list_end: Loc(-1),
        });
        super::fold_consts(self.cat, &mut arr);
        Some(Expr::ScalarArrayOp(ScalarArrayOpExpr {
            opno,
            opfuncid: self.cat.oper(opno).map_or(0, |o| o.oprcode),
            use_or: true,
            inputcollid: coll,
            args: vec![ixe?.clone(), arr],
            location: Loc(-1),
        }))
    }

    /// `match_boolean_index_clause`: `b`, `NOT b`, `b IS [NOT] TRUE` as
    /// `b = true/false`.
    fn match_boolean(&self, ix: &IndexOpt, col: usize, clause: &Expr) -> Option<IClause> {
        let (arg, val) = match clause {
            Expr::Bool(b) if b.boolop == BoolExprType::Not => (&b.args[0], false),
            Expr::BooleanTest(t) if t.booltesttype == BoolTestType::IsTrue => (&*t.arg, true),
            Expr::BooleanTest(t) if t.booltesttype == BoolTestType::IsFalse => (&*t.arg, false),
            e => (e, true),
        };
        if !self.matches_col(ix, col, arg) {
            return None;
        }
        let eq = Expr::Op(OpExpr {
            kind: OpKind::Op,
            opno: BOOLEAN_EQUAL_OPERATOR,
            opfuncid: self
                .cat
                .oper(BOOLEAN_EQUAL_OPERATOR)
                .map_or(0, |o| o.oprcode),
            opresulttype: types::typoid::BOOL,
            opretset: false,
            opcollid: 0,
            inputcollid: 0,
            args: vec![arg.clone(), bool_const(val)],
            location: Loc(-1),
        });
        Some(Rc::new(IClauseData {
            rinfo: clause.clone(),
            id: clause,
            conds: vec![eq],
            col,
            lossy: false,
        }))
    }

    /// `match_clauses_to_index` into per-column clause lists (a clause
    /// already matched, by identity, is skipped).
    fn match_clauses(&self, ix: &IndexOpt, clauses: &[&Expr], set: &mut [Vec<IClause>]) {
        for &c in clauses {
            if cost::is_pseudo_constant(self.cat, c) {
                continue;
            }
            if set.iter().flatten().any(|ic| std::ptr::eq(ic.id, c)) {
                continue;
            }
            if let Some(ic) = self.match_clause(ix, c) {
                set[ic.col].push(ic);
            }
        }
    }

    // --- index paths ---

    /// `build_index_pathkeys`.
    fn index_pathkeys(&self, ix: &IndexOpt, backward: bool) -> Vec<PathKey> {
        let mut out: Vec<PathKey> = Vec::new();
        if ix.gin.is_some() || ix.gist || ix.hash || ix.bloom || ix.brin.is_some() {
            return out;
        }
        for col in 0..ix.nkeycolumns {
            let pk = PathKey {
                expr: strip(&ix.col_expr(self.r.rti, self.cat, self.r.relid, col)).clone(),
                opfamily: ix.opfamily[col],
                collation: ix.collation[col],
                reverse: ix.reverse[col] != backward,
                nulls_first: ix.nulls_first[col] != backward,
            };
            // indexcol_is_bool_constant_for_query: only for a key in no
            // EquivalenceClass (one the query doesn't sort, group or merge on)
            let w = self.want;
            let in_ec = (w
                .pathkeys
                .iter()
                .chain(&w.order)
                .chain(w.unordered.iter().flatten()))
            .any(|k| same_expr(&k.expr, &pk.expr))
                || w.merge.iter().any(|(e, _, _)| same_expr(e, &pk.expr));
            let fam = ix.opfamily[col];
            let bool_const = !in_ec
                && (BOOL_FAMILIES.contains(&fam) || self.op_in_family(BOOLEAN_EQUAL_OPERATOR, fam))
                && self
                    .r
                    .quals
                    .iter()
                    .any(|q| self.match_boolean(ix, col, q).is_some());
            let consts = self
                .consts
                .get_or_init(|| const_exprs(self.cat, &self.r.quals));
            if !bool_const && !redundant(consts, &out, &pk) {
                out.push(pk);
            }
        }
        out
    }

    /// `truncate_useless_pathkeys` for ordering (`pathkeys_useful_for_ordering`
    /// with incremental sort: the common prefix with ORDER BY).
    fn useful_pathkeys(&self, keys: Vec<PathKey>) -> Vec<PathKey> {
        let common = |want: &[PathKey]| {
            if contained_in(want, &keys) {
                want.len()
            } else {
                keys.iter().zip(want).take_while(|(a, b)| a == b).count()
            }
        };
        let mut n = common(&self.want.pathkeys).max(common(&self.want.order));
        // count_common_leading_pathkeys_unordered
        for set in &self.want.unordered {
            n = n.max(keys.iter().take_while(|k| set.contains(k)).count());
        }
        // pathkeys_useful_for_merging (right_merge_direction)
        let merge = keys
            .iter()
            .take_while(|k| {
                (self.want.merge.iter())
                    .any(|(e, f, r)| *f == k.opfamily && *r == k.reverse && same_expr(e, &k.expr))
            })
            .count();
        keys.into_iter().take(n.max(merge)).collect()
    }

    /// An index's `indrestrictinfo`.
    fn restrict<'s>(&'s self, ix: &'s IndexOpt) -> &'s [Expr] {
        ix.restrict.as_deref().unwrap_or(&self.r.quals)
    }

    /// `check_index_only`.
    fn check_index_only(&self, ix: &IndexOpt) -> bool {
        if !self.en.indexonlyscan || ix.gin.is_some() || ix.bloom || ix.brin.is_some() {
            return false;
        }
        // (a PlaceHolderVar the scan computes: the columns it reads, among
        // the scan's)
        // (every column used is one the index returns)
        let have = |a: i16| {
            (ix.keys[..ix.ncolumns].iter().zip(&ix.canreturn))
                .any(|(&k, &ok)| k == a && k != 0 && ok)
        };
        let phv = self.r.reltarget.iter().any(|&a| a >= PHV_ATTNO);
        let phv_cols = self.r.cols.iter().filter(|_| phv);
        (self.r.reltarget.iter().chain(phv_cols)).all(|&a| a >= PHV_ATTNO || have(a))
            && (self.restrict(ix).iter().flat_map(|q| q.vars()))
                .all(|v| v.varno != self.r.rti || v.varlevelsup != 0 || have(v.varattno))
    }

    /// `build_index_paths`; `bitmap` is ST_BITMAPSCAN.
    fn build_index_paths(
        &self,
        ixno: usize,
        set: &[Vec<IClause>],
        useful_predicate: bool,
        bitmap: bool,
    ) -> Vec<IndexPath> {
        let ix = &self.indexes[ixno];
        let mut clauses: Vec<IClause> = set.iter().flatten().cloned().collect();
        // !amoptionalkey
        if ix.hash && clauses.is_empty() {
            return Vec::new();
        }
        let useful_possible = !bitmap
            && !(self.want.pathkeys.is_empty()
                && self.want.merge.is_empty()
                && self.want.unordered.is_empty());
        let mut orderbys = Vec::new();
        let fwd_keys = if useful_possible && ix.gist {
            orderbys = self.match_pathkeys_to_index(ix);
            self.want.pathkeys[..orderbys.len()].to_vec()
        } else if useful_possible {
            self.useful_pathkeys(self.index_pathkeys(ix, false))
        } else {
            Vec::new()
        };
        let only = !bitmap && self.check_index_only(ix);
        let mut out = Vec::new();
        // a partial path too (amcanparallel, consider_parallel, not
        // parameterized, not for a bitmap scan)
        let partial = !bitmap && self.want.parallel && self.nppi == 0;
        let mut add = |ip: IndexPath| {
            if partial && let Some(p) = self.partial_index(&Rc::new(ip.clone())) {
                self.partial_ix.borrow_mut().push(p);
            }
            out.push(ip);
        };
        let back = match useful_possible && !ix.gist {
            true => self.useful_pathkeys(self.index_pathkeys(ix, true)),
            false => Vec::new(),
        };
        if !clauses.is_empty() || !fwd_keys.is_empty() || useful_predicate || only {
            let cs = match back.is_empty() {
                true => std::mem::take(&mut clauses),
                false => clauses.clone(),
            };
            add(self.cost_index(ixno, cs, fwd_keys, orderbys, false, only));
        }
        if !back.is_empty() {
            add(self.cost_index(ixno, clauses, back, Vec::new(), true, only));
        }
        out
    }

    /// `create_index_paths` for the restriction clauses: plain index
    /// paths into `paths`, then the best bitmap heap path.
    fn index_paths(&self, paths: &mut Vec<Path>) {
        let mut bitindexpaths: Vec<Bitmap> = Vec::new();
        for (i, ix) in self.indexes.iter().enumerate() {
            if !ix.pred.is_empty() && !ix.pred_ok {
                continue;
            }
            let plain_ok = !(ix.gin.is_some() || ix.brin.is_some() || ix.gist || ix.bloom);
            let mut set = vec![Vec::new(); ix.nkeycolumns];
            let mut restrict: Vec<&Expr> = self
                .restrict(ix)
                .iter()
                .filter(|q| self.promotable(q))
                .collect();
            // the class-made join clauses: one per column
            for (e, _) in &self.ec_clauses {
                if !restrict.contains(&e) {
                    restrict.push(e);
                }
            }
            self.match_clauses(ix, &restrict, &mut set);
            let mut seen: Vec<(usize, usize)> = Vec::new();
            for (col, cs) in set.iter_mut().enumerate() {
                cs.retain(|c| match self.ec_class(&c.rinfo) {
                    Some(k) if seen.contains(&(col, k)) => false,
                    Some(k) => {
                        seen.push((col, k));
                        true
                    }
                    None => true,
                });
            }
            // skip_nonnative_saop: `= ANY` only in bitmap scans of a hash index
            let mut nonnative = Vec::new();
            let plain = if ix.hash {
                let saop = |c: &IClause| matches!(c.rinfo, Expr::ScalarArrayOp(_));
                let s: Vec<Vec<IClause>> = (set.iter())
                    .map(|cs| cs.iter().filter(|c| !saop(c)).cloned().collect())
                    .collect();
                if set.iter().flatten().any(saop) {
                    nonnative = self.build_index_paths(i, &set, false, true);
                }
                s
            } else {
                set
            };
            if self.nppi > 0 {
                // get_join_index_paths: a column's join clauses before its
                // restriction clauses
                let mut plain = plain;
                for cs in &mut plain {
                    cs.sort_by_key(|c| !self.is_join(c));
                }
                // get_index_paths of the restriction clauses alone (plain
                // paths for the bitmap scans), then with the join clauses
                let rset: Vec<Vec<IClause>> = (plain.iter())
                    .map(|cs| cs.iter().filter(|c| !self.is_join(c)).cloned().collect())
                    .collect();
                for ip in self.build_index_paths(i, &rset, ix.pred_ok, false) {
                    if ip.pathkeys.is_empty() || ip.indexselectivity < 1.0 {
                        bitindexpaths.push(Bitmap::Index(Rc::new(ip)));
                    }
                }
                if plain.iter().flatten().any(|c| self.is_join(c)) {
                    for ip in self.build_index_paths(i, &plain, ix.pred_ok, false) {
                        let ip = Rc::new(ip);
                        if ip.pathkeys.is_empty() || ip.indexselectivity < 1.0 {
                            bitindexpaths.push(Bitmap::Index(ip.clone()));
                        }
                        if !plain_ok {
                            continue;
                        }
                        let p = Path {
                            startup: ip.startup,
                            total: ip.total,
                            rows: ip.rows,
                            disabled: ip.disabled,
                            pathkeys: ip.pathkeys.clone(),
                            tag: 0,
                            workers: 0,
                            kind: Kind::Index(ip),
                        };
                        self.add_path(paths, p);
                    }
                }
                continue;
            }
            for ip in self.build_index_paths(i, &plain, ix.pred_ok, false) {
                let ip = Rc::new(ip);
                if ip.pathkeys.is_empty() || ip.indexselectivity < 1.0 {
                    bitindexpaths.push(Bitmap::Index(ip.clone()));
                }
                // amhasgettuple
                if ix.gin.is_some() || ix.brin.is_some() || ix.bloom {
                    continue;
                }
                self.add_path(
                    paths,
                    Path {
                        kind: Kind::Index(ip.clone()),
                        startup: ip.startup,
                        total: ip.total,
                        rows: ip.rows,
                        disabled: ip.disabled,
                        pathkeys: ip.pathkeys.clone(),
                        tag: 0,
                        workers: 0,
                    },
                );
            }
            bitindexpaths.extend(nonnative.into_iter().map(|p| Bitmap::Index(Rc::new(p))));
        }
        let quals: Vec<&Expr> = self.r.quals.iter().filter(|q| self.promotable(q)).collect();
        bitindexpaths.extend(self.bitmap_or_paths(&quals, &[]));
        if self.nppi > 0 {
            // the parameterized bitmap scan: some index condition is a
            // join clause
            if !bitindexpaths.iter().any(|b| self.tree_is_join(b)) {
                return;
            }
            let bq = self.choose_bitmap_and(bitindexpaths);
            if self.tree_is_join(&bq) {
                let p = self.bitmap_heap_path(bq);
                self.add_path(paths, p);
            }
            return;
        }
        if !bitindexpaths.is_empty() {
            let bq = self.choose_bitmap_and(bitindexpaths);
            let p = self.bitmap_heap_path(bq.clone());
            self.add_path(paths, p);
            if self.want.parallel
                && let Some(p) = self.bitmap_heap_path_ex(bq, true)
            {
                self.partial_ix.borrow_mut().push(p);
            }
        }
    }

    /// `build_paths_for_OR`: bitmap-capable index paths for one OR arm
    /// (`clauses`), with `other` usable too.
    fn paths_for_or(&self, clauses: &[&Expr], other: &[&Expr]) -> Vec<Bitmap> {
        let all: Vec<Expr> = clauses.iter().chain(other).map(|e| (*e).clone()).collect();
        let others: Vec<Expr> = other.iter().map(|e| (*e).clone()).collect();
        let mut out = Vec::new();
        for (i, ix) in self.indexes.iter().enumerate() {
            let mut useful_predicate = false;
            if !ix.pred.is_empty() && !ix.pred_ok {
                if !implied_by_list(self.cat, &ix.pred, &all) {
                    continue;
                }
                if !implied_by_list(self.cat, &ix.pred, &others) {
                    useful_predicate = true;
                }
            }
            let mut set = vec![Vec::new(); ix.nkeycolumns];
            self.match_clauses(ix, clauses, &mut set);
            if set.iter().all(|c| c.is_empty()) && !useful_predicate {
                continue;
            }
            self.match_clauses(ix, other, &mut set);
            for ip in self.build_index_paths(i, &set, useful_predicate, true) {
                out.push(Bitmap::Index(Rc::new(ip)));
            }
        }
        out
    }

    /// `generate_bitmap_or_paths`.
    fn bitmap_or_paths(&self, clauses: &[&Expr], other: &[&Expr]) -> Vec<Bitmap> {
        if !clauses.iter().any(|c| is_or(c).is_some()) {
            return Vec::new();
        }
        let all: Vec<&Expr> = clauses.iter().chain(other).copied().collect();
        let mut out = Vec::new();
        for &c in clauses {
            let Some(args) = is_or(c) else { continue };
            let grouped = self.group_similar_or_args(args);
            let inner_other: Vec<&Expr> = match &grouped {
                Some(_) => all
                    .iter()
                    .copied()
                    .filter(|x| !std::ptr::eq(*x, c))
                    .collect(),
                None => Vec::new(),
            };
            let arms: Vec<&Expr> = match &grouped {
                Some(g) => g.iter().collect(),
                None => args.iter().collect(),
            };
            let mut list = Vec::new();
            let mut ok = true;
            for arm in arms {
                let ind = if let Some(and) = is_and(arm) {
                    let and: Vec<&Expr> = and.iter().collect();
                    let mut v = self.paths_for_or(&and, &all);
                    v.extend(self.bitmap_or_paths(&and, &all));
                    v
                } else if is_or(arm).is_some() {
                    let v = self.bitmap_paths_for_or_group(arm, &inner_other);
                    if v.is_empty() {
                        ok = false;
                        break;
                    }
                    list.extend(v);
                    continue;
                } else {
                    self.paths_for_or(&[arm], &all)
                };
                if ind.is_empty() {
                    ok = false;
                    break;
                }
                list.push(self.choose_bitmap_and(ind));
            }
            if ok && !list.is_empty() {
                out.push(self.bitmap_or(list));
            }
        }
        out
    }

    /// `make_bitmap_paths_for_or_group`: a group of similar OR arms as one
    /// `= ANY` scan, or arm by arm, whichever is cheaper.
    fn bitmap_paths_for_or_group(&self, ri: &Expr, other: &[&Expr]) -> Vec<Bitmap> {
        let mut joint = Vec::new();
        let mut jointcost = 0.0;
        let ind = self.paths_for_or(&[ri], other);
        if !ind.is_empty() {
            let b = self.choose_bitmap_and(ind);
            jointcost = self.path_total(&b);
            joint.push(b);
        }
        if !joint.is_empty() && other.is_empty() {
            return joint;
        }
        let mut split = Vec::new();
        let mut splitcost = 0.0;
        for arg in is_or(ri).unwrap_or(&[]) {
            let ind = self.paths_for_or(&[arg], other);
            if ind.is_empty() {
                split.clear();
                break;
            }
            let b = self.choose_bitmap_and(ind);
            splitcost += self.path_total(&b);
            split.push(b);
        }
        if split.is_empty() {
            joint
        } else if joint.is_empty() || jointcost >= splitcost {
            split
        } else {
            joint
        }
    }

    /// A bitmap tree path's `total_cost`.
    fn path_total(&self, b: &Bitmap) -> f64 {
        match b {
            Bitmap::Index(ip) => ip.total,
            Bitmap::And(_, c, _) | Bitmap::Or(_, c, _) => *c,
        }
    }

    /// `group_similar_or_args`: OR arms `indexed_expr op constant` on the
    /// same index column and operator become one OR (matchable as `= ANY`);
    /// `None` if nothing groups.
    fn group_similar_or_args(&self, args: &[Expr]) -> Option<Vec<Expr>> {
        // (indexnum, colnum, opno, inputcollid, argindex, groupindex);
        // -1: matches no index
        type M = (i64, i64, Oid, Oid, usize, usize);
        let mut m: Vec<M> = Vec::new();
        let mut matched = false;
        let mine = |x: &Expr| {
            x.vars()
                .iter()
                .any(|v| v.varno == self.r.rti && v.varlevelsup == 0)
        };
        for (i, arg) in args.iter().enumerate() {
            let mut e: M = (-1, -1, 0, 0, i, i);
            if let Expr::Op(o) = arg
                && o.kind == OpKind::Op
                && o.args.len() == 2
            {
                let (l, r) = (strip(&o.args[0]), strip(&o.args[1]));
                let side = if mine(r) && !mine(l) && !cost::func_volatility(self.cat, l, b'v') {
                    let com = self.cat.oper(o.opno).map_or(0, |op| op.oprcom);
                    (com != 0).then_some((r, com))
                } else if mine(l) && !mine(r) && !cost::func_volatility(self.cat, r, b'v') {
                    Some((l, o.opno))
                } else {
                    None
                };
                if let Some((nonconst, opno)) = side {
                    'ix: for (n, ix) in self.indexes.iter().enumerate() {
                        // !amsearcharray
                        if ix.hash {
                            continue;
                        }
                        for col in 0..ix.nkeycolumns {
                            if self.matches_col(ix, col, nonconst) {
                                e = (n as i64, col as i64, opno, o.inputcollid, i, i);
                                matched = true;
                                break 'ix;
                            }
                        }
                    }
                }
            }
            m.push(e);
        }
        if !matched {
            return None;
        }
        let key = |x: &M| (x.0, x.1, x.2, x.3);
        m.sort_by_key(|x| (x.0, x.1, x.2, x.3, x.4));
        for i in 1..m.len() {
            if key(&m[i]) == key(&m[i - 1]) && m[i].0 != -1 {
                m[i].5 = m[i - 1].5;
            }
        }
        m.sort_by_key(|x| (x.5, x.4));
        let mut out = Vec::new();
        let mut start = 0;
        for i in 1..=m.len() {
            if i == m.len() || key(&m[i]) != key(&m[start]) || m[i].0 == -1 {
                if i - start == 1 {
                    out.push(args[m[start].4].clone());
                } else {
                    out.push(or_of(
                        m[start..i].iter().map(|x| args[x.4].clone()).collect(),
                    ));
                }
                start = i;
            }
        }
        Some(out)
    }

    /// `cost_index` with `btcostestimate`.
    fn cost_index(
        &self,
        ixno: usize,
        clauses: Vec<IClause>,
        pathkeys: Vec<PathKey>,
        orderbys: Vec<(usize, Expr)>,
        backward: bool,
        only: bool,
    ) -> IndexPath {
        let ix = &self.indexes[ixno];
        let cp = &self.cp;
        // (only btree indexes can be scanned in parallel: their index
        // pages)
        let mut index_pages = -1.0;
        let (istartup, itotal, isel) = if ix.gin.is_some() {
            self.gincostestimate(ix, &clauses)
        } else if let Some(st) = ix.brin {
            self.brincostestimate(ix, &clauses, st)
        } else if ix.gist {
            self.gistcostestimate(ix, &clauses, &orderbys)
        } else if ix.hash {
            self.hashcostestimate(ix, &clauses)
        } else if ix.bloom {
            let generic = |n| self.genericcostestimate(ix, &clauses, n);
            crate::extam::cost_estimate(self.cat, ix.oid, ix.pages, ix.tuples, &generic)
        } else {
            let (s, t, sel, pages) = self.btcostestimate(ix, &clauses);
            index_pages = pages;
            (s, t, sel)
        };
        let tuples_fetched = clamp_row_est(isel * self.tuples);
        let (lc, rows) = self.param_of(&clauses);
        let fetched = |n: f64| {
            let p = index_pages_fetched(
                n,
                self.pages,
                ix.pages,
                self.r.total_table_pages,
                cp.effective_cache_size,
            );
            if only {
                (p * (1.0 - self.allvisfrac)).ceil()
            } else {
                p
            }
        };
        // the perfectly correlated case: selectivity * table pages, read
        // in order
        let heap_pages = fetched(if lc > 1.0 {
            tuples_fetched * lc
        } else {
            tuples_fetched
        });
        let (max_io, min_io) = if lc > 1.0 {
            // repeated scans: cache effects over all of them, pro-rated
            let max_io = fetched(tuples_fetched * lc) * cp.random_page_cost / lc;
            let min_io = fetched((isel * self.pages).ceil() * lc) * cp.random_page_cost / lc;
            (max_io, min_io)
        } else {
            let max_io = fetched(tuples_fetched) * cp.random_page_cost;
            let mut pages_fetched = (isel * self.pages).ceil();
            if only {
                pages_fetched = (pages_fetched * (1.0 - self.allvisfrac)).ceil();
            }
            let min_io = if pages_fetched > 0.0 {
                cp.random_page_cost + (pages_fetched - 1.0).max(0.0) * cp.seq_page_cost
            } else {
                0.0
            };
            (max_io, min_io)
        };
        let is_btree = ix.gin.is_none() && ix.brin.is_none() && !ix.gist && !ix.hash && !ix.bloom;
        let corr = if is_btree {
            self.bt_correlation(ix)
        } else {
            0.0
        };
        let max_io = max_io + corr * corr * (min_io - max_io);
        let qpquals: Vec<&Expr> = (self.restrict(ix).iter())
            .filter(|q| {
                !clauses.iter().any(|c| !c.lossy && c.is(q)) && !self.redundant_with(q, &clauses)
            })
            .collect();
        let qc = self.qual_cost(qpquals);
        let startup = istartup + qc.startup;
        let cpu = (cp.cpu_tuple_cost + qc.per_tuple) * tuples_fetched;
        let run = (itotal - istartup) + max_io + cpu;
        // enable_indexscan disables index-only scans too
        let en = self.en.indexscan;
        IndexPath {
            index: ixno,
            clauses,
            pathkeys,
            orderbys,
            backward,
            only,
            indextotalcost: itotal,
            indexselectivity: isel,
            startup,
            total: startup + run,
            rows,
            disabled: !en as u32,
            cpu,
            heap_pages,
            index_pages,
        }
    }

    /// cost_index's partial path of `ip` (`amcanparallel`: btree), with
    /// `compute_parallel_worker` on its heap pages (none for an index-only
    /// scan) and index pages; None without workers.
    fn partial_index(&self, ip: &Rc<IndexPath>) -> Option<Path> {
        if ip.index_pages < 0.0 {
            return None;
        }
        let heap = if ip.only { -1.0 } else { ip.heap_pages };
        let w = super::parallel::compute_parallel_worker(
            self.cat,
            self.par,
            self.r.relid,
            heap,
            ip.index_pages,
            self.want.member,
        );
        if w == 0 {
            return None;
        }
        let div = self.cp.parallel_divisor(w);
        Some(Path {
            kind: Kind::Index(ip.clone()),
            startup: ip.startup,
            total: ip.total - ip.cpu + ip.cpu / div,
            rows: clamp_row_est(ip.rows / div),
            disabled: ip.disabled,
            pathkeys: ip.pathkeys.clone(),
            tag: 0,
            workers: w,
        })
    }

    /// `btcostestimate` + `genericcostestimate`: (startup, total,
    /// selectivity) of reading the index.
    fn btcostestimate(&self, ix: &IndexOpt, clauses: &[IClause]) -> (f64, f64, f64, f64) {
        let cp = &self.cp;
        let mut indexcol = 0;
        let mut eq_here = false;
        let mut found_array = false;
        let mut found_is_null = false;
        let mut found_row_compare = false;
        let mut num_sa_scans: f64 = 1.0;
        let mut bound: Vec<&Expr> = Vec::new();
        let mut skip_quals: Vec<&Expr> = Vec::new();
        for ic in clauses {
            if indexcol < ic.col {
                // skip arrays for the columns without an = qual
                let prev = num_sa_scans;
                // no skip arrays after a RowCompare (nbtree limitation)
                if found_row_compare {
                    break;
                }
                if eq_here {
                    indexcol += 1;
                    skip_quals.clear();
                }
                eq_here = false;
                while indexcol < ic.col {
                    found_array = true;
                    let (mut nd, isdefault) = self.indexcol_numdistinct(ix, indexcol);
                    if isdefault {
                        num_sa_scans = prev;
                        break;
                    }
                    if !skip_quals.is_empty() {
                        let mut q = self.pred_extra(ix, &skip_quals);
                        q.extend(skip_quals.iter().copied());
                        let frac = self.selectivity(&q);
                        if frac < cost::DEFAULT_RANGE_INEQ_SEL {
                            num_sa_scans = prev;
                            break;
                        }
                        nd = (nd * frac).round_ties_even().max(1.0);
                    } else {
                        nd += 1.0;
                    }
                    num_sa_scans *= nd;
                    if ix.pages < num_sa_scans {
                        num_sa_scans = prev;
                        break;
                    }
                    indexcol += 1;
                    skip_quals.clear();
                }
                if indexcol != ic.col {
                    break;
                }
            }
            for q in ic.quals() {
                let op = match q {
                    Expr::Op(o) => o.opno,
                    // only the first column, as rowcomparesel does
                    Expr::RowCompare(rc) => {
                        found_row_compare = true;
                        rc.opnos[0]
                    }
                    Expr::ScalarArrayOp(s) => {
                        found_array = true;
                        let n = cost::estimate_array_length(&s.args[1]);
                        if n > 1.0 {
                            num_sa_scans *= n;
                        }
                        s.opno
                    }
                    Expr::NullTest(n) => {
                        if n.nulltesttype == NullTestType::IsNull {
                            found_is_null = true;
                            eq_here = true;
                        }
                        0
                    }
                    _ => 0,
                };
                if op != 0
                    && self
                        .cat
                        .amops_of(op)
                        .any(|a| a.amopfamily == ix.opfamily[indexcol] && a.amopstrategy == BT_EQ)
                {
                    eq_here = true;
                }
                bound.push(q);
                if !eq_here && indexcol + 1 < ix.nkeycolumns {
                    skip_quals.push(q);
                }
            }
        }
        let num_index_tuples = if ix.unique
            && indexcol + 1 == ix.nkeycolumns
            && eq_here
            && !found_array
            && !found_is_null
        {
            1.0
        } else {
            let mut q = self.pred_extra(ix, &bound);
            q.extend(bound.iter().copied());
            let sel = self.selectivity(&q);
            let n = sel * self.tuples;
            num_sa_scans = num_sa_scans.min((ix.pages * 0.3333333).ceil()).max(1.0);
            (n / num_sa_scans).round_ties_even()
        };
        // genericcostestimate
        let quals: Vec<&Expr> = clauses.iter().flat_map(|c| c.quals()).collect();
        let mut sel_quals = self.pred_extra(ix, &quals);
        sel_quals.extend(quals.iter().copied());
        let isel = self.selectivity(&sel_quals);
        let mut nit = num_index_tuples;
        if nit <= 0.0 {
            nit = (isel * self.tuples / num_sa_scans).round_ties_even();
        }
        nit = nit.min(ix.tuples).max(1.0);
        let num_pages = if ix.pages > 1.0 && ix.tuples > 1.0 {
            (nit * (ix.pages - 1.0) / ix.tuples).ceil()
        } else {
            1.0
        };
        // genericcostestimate: page fetches of all scans (array keys and
        // outer rows), pro-rated per outer scan
        let lc = self.param_of(clauses).0;
        let num_scans = num_sa_scans * lc;
        let mut total = if num_scans > 1.0 {
            let pf = index_pages_fetched(
                num_pages * num_scans,
                ix.pages,
                ix.pages,
                self.r.total_table_pages,
                cp.effective_cache_size,
            );
            pf * cp.random_page_cost / lc
        } else {
            num_pages * cp.random_page_cost
        };
        // index_other_operands_eval_cost
        let mut arg_cost = 0.0;
        for q in &quals {
            let other: &[Expr] = match q {
                Expr::Op(o) => &o.args[1..],
                Expr::ScalarArrayOp(s) => &s.args[1..],
                Expr::RowCompare(rc) => &rc.rargs,
                _ => &[],
            };
            if !other.is_empty() {
                let c = self.qual_cost(other);
                arg_cost += c.startup + c.per_tuple;
            }
        }
        let op_cost = cp.cpu_operator_cost * quals.len() as f64;
        let mut startup = arg_cost;
        total += arg_cost + nit * num_sa_scans * (cp.cpu_index_tuple_cost + op_cost);
        if ix.tuples > 1.0 {
            let d = ix.tuples.log2().ceil() * cp.cpu_operator_cost;
            startup += d;
            total += num_sa_scans * d;
        }
        let d = (ix.tree_height + 1.0) * PAGE_CPU_MULTIPLIER * cp.cpu_operator_cost;
        startup += d;
        total += num_sa_scans * d;
        (startup, total, isel, num_pages)
    }

    /// `gistcostestimate` (`genericcostestimate` with no non-leaf pages,
    /// and a descent cost by the natural log): (startup, total,
    /// selectivity).
    fn gistcostestimate(
        &self,
        ix: &IndexOpt,
        clauses: &[IClause],
        orderbys: &[(usize, Expr)],
    ) -> (f64, f64, f64) {
        let cp = &self.cp;
        let quals: Vec<&Expr> = clauses.iter().flat_map(|c| c.quals()).collect();
        let mut sel_quals = self.pred_extra(ix, &quals);
        sel_quals.extend(quals.iter().copied());
        let isel = self.selectivity(&sel_quals);
        let nit = (isel * self.tuples)
            .round_ties_even()
            .min(ix.tuples)
            .max(1.0);
        // spgcostestimate: the root as the one non-leaf page
        let nonleaf = if ix.spgist { 1.0 } else { 0.0 };
        let num_pages = if ix.pages > nonleaf && ix.tuples > 1.0 {
            (nit * (ix.pages - nonleaf) / ix.tuples).ceil()
        } else {
            1.0
        };
        let mut total = num_pages * cp.random_page_cost;
        // index_other_operands_eval_cost of the quals and ORDER BYs
        let mut arg_cost = 0.0;
        for q in quals.iter().copied().chain(orderbys.iter().map(|o| &o.1)) {
            if let Expr::Op(o) = q {
                let c = self.qual_cost([&o.args[1]]);
                arg_cost += c.startup + c.per_tuple;
            }
        }
        let op_cost = cp.cpu_operator_cost * (quals.len() + orderbys.len()) as f64;
        let mut startup = arg_cost;
        total += arg_cost + nit * (cp.cpu_index_tuple_cost + op_cost);
        if ix.tuples > 1.0 {
            let d = ix.tuples.ln().ceil() * cp.cpu_operator_cost;
            startup += d;
            total += d;
        }
        let d = (ix.tree_height + 1.0) * PAGE_CPU_MULTIPLIER * cp.cpu_operator_cost;
        startup += d;
        total += d;
        (startup, total, isel)
    }

    /// `btcost_correlation`: the first column's correlation, if analyzed
    /// with the index's `<` (an expression column from the index's statistics).
    fn bt_correlation(&self, ix: &IndexOpt) -> f64 {
        if let Some(&(_, c)) = self.corr_memo.borrow().iter().find(|m| m.0 == ix.oid) {
            return c;
        }
        let c = self.bt_correlation_uncached(ix);
        self.corr_memo.borrow_mut().push((ix.oid, c));
        c
    }

    fn bt_correlation_uncached(&self, ix: &IndexOpt) -> f64 {
        let Some(&key) = ix.keys.first() else {
            return 0.0;
        };
        let opcintype = (self.cat.index(ix.oid))
            .and_then(|i| self.cat.opclass(*i.indclass.first()?))
            .map_or(0, |o| o.opcintype);
        let sortop =
            (self.cat.amop(ix.opfamily[0], opcintype, opcintype, 1)).map_or(0, |a| a.amopopr);
        // an expression column's statistics are the index's own
        let (rel, attno) = if key > 0 {
            (self.r.relid, key)
        } else {
            (ix.oid, 1)
        };
        let Some((op, c)) = super::selfuncs::correlation(self.cat, rel, attno) else {
            return 0.0;
        };
        if sortop == 0 || op != sortop {
            return 0.0;
        }
        let c = if ix.reverse[0] { -c } else { c };
        if ix.nkeycolumns > 1 { c * 0.75 } else { c }
    }

    /// `brincostestimate` (selfuncs.c): (startup, total, selectivity).
    fn brincostestimate(
        &self,
        ix: &IndexOpt,
        clauses: &[IClause],
        (ppr, revmap_pages): (f64, f64),
    ) -> (f64, f64, f64) {
        let cp = &self.cp;
        let quals: Vec<&Expr> = clauses.iter().flat_map(|c| c.quals()).collect();
        let index_ranges = (self.pages / ppr).ceil().max(1.0);
        let correlation = (clauses.iter())
            .filter_map(|c| ix.keys.get(c.col).filter(|&&k| k > 0))
            .filter_map(|&k| super::selfuncs::correlation(self.cat, self.r.relid, k))
            .map(|(_, c)| c.abs())
            .fold(0.0, f64::max);
        let minimal = (index_ranges * self.selectivity(&quals)).ceil();
        let estimated = if correlation < 1.0e-10 {
            index_ranges
        } else {
            (minimal / correlation).min(index_ranges)
        };
        let isel = (estimated / index_ranges).clamp(0.0, 1.0);
        let mut arg_cost = 0.0;
        for q in &quals {
            if let Expr::Op(o) = q {
                let c = self.qual_cost([&o.args[1]]);
                arg_cost += c.startup + c.per_tuple;
            }
        }
        let startup = cp.seq_page_cost * revmap_pages + arg_cost;
        let total = startup
            + cp.random_page_cost * (ix.pages - revmap_pages)
            + 0.1 * cp.cpu_operator_cost * estimated * ppr;
        (startup, total, isel)
    }

    /// `hashcostestimate`: `genericcostestimate` with the metapage as the
    /// one non-leaf page.
    fn hashcostestimate(&self, ix: &IndexOpt, clauses: &[IClause]) -> (f64, f64, f64) {
        let cp = &self.cp;
        let quals: Vec<&Expr> = clauses.iter().flat_map(|c| c.quals()).collect();
        let mut sel_quals = self.pred_extra(ix, &quals);
        sel_quals.extend(quals.iter().copied());
        let isel = self.selectivity(&sel_quals);
        let mut num_sa_scans = 1.0;
        for q in &quals {
            if let Expr::ScalarArrayOp(s) = q {
                let n = cost::estimate_array_length(&s.args[1]);
                if n > 1.0 {
                    num_sa_scans *= n;
                }
            }
        }
        let nit = (isel * self.tuples / num_sa_scans)
            .round_ties_even()
            .min(ix.tuples)
            .max(1.0);
        let num_pages = if ix.pages > 1.0 && ix.tuples > 1.0 {
            (nit * (ix.pages - 1.0) / ix.tuples).ceil()
        } else {
            1.0
        };
        let lc = self.param_of(clauses).0;
        let num_scans = num_sa_scans * lc;
        let io = if num_scans > 1.0 {
            let fetched = index_pages_fetched(
                num_pages * num_scans,
                ix.pages,
                ix.pages,
                self.r.total_table_pages,
                cp.effective_cache_size,
            );
            fetched * cp.random_page_cost / lc
        } else {
            num_pages * cp.random_page_cost
        };
        // index_other_operands_eval_cost
        let mut arg_cost = 0.0;
        for q in &quals {
            let other = match q {
                Expr::Op(o) => &o.args[1],
                Expr::ScalarArrayOp(s) => &s.args[1],
                _ => continue,
            };
            let c = self.qual_cost([other]);
            arg_cost += c.startup + c.per_tuple;
        }
        let op_cost = cp.cpu_operator_cost * quals.len() as f64;
        let total = io + arg_cost + nit * num_sa_scans * (cp.cpu_index_tuple_cost + op_cost);
        (arg_cost, total, isel)
    }

    /// `genericcostestimate` with `numIndexTuples` preset, for an
    /// extension's `amcostestimate`.
    fn genericcostestimate(&self, ix: &IndexOpt, clauses: &[IClause], nit: f64) -> (f64, f64, f64) {
        let cp = &self.cp;
        let quals: Vec<&Expr> = clauses.iter().flat_map(|c| c.quals()).collect();
        let mut sel_quals = self.pred_extra(ix, &quals);
        sel_quals.extend(quals.iter().copied());
        let isel = self.selectivity(&sel_quals);
        let num_pages = if ix.pages > 1.0 && ix.tuples > 0.0 {
            (nit * ix.pages / ix.tuples).ceil()
        } else {
            1.0
        };
        let lc = self.param_of(clauses).0;
        let io = if lc > 1.0 {
            let fetched = index_pages_fetched(
                num_pages * lc,
                ix.pages,
                ix.pages,
                self.r.total_table_pages,
                cp.effective_cache_size,
            );
            fetched * cp.random_page_cost / lc
        } else {
            num_pages * cp.random_page_cost
        };
        let mut arg_cost = 0.0;
        for q in &quals {
            if let Expr::Op(o) = q {
                let c = self.qual_cost([&o.args[1]]);
                arg_cost += c.startup + c.per_tuple;
            }
        }
        let op_cost = cp.cpu_operator_cost * quals.len() as f64;
        let total = io + arg_cost + nit * (cp.cpu_index_tuple_cost + op_cost);
        (arg_cost, total, isel)
    }

    /// `match_pathkeys_to_index`: the leading ORDER BY keys the index can
    /// produce by its ordering operators, as `indexorderbys`.
    fn match_pathkeys_to_index(&self, ix: &IndexOpt) -> Vec<(usize, Expr)> {
        let mut out = Vec::new();
        for pk in &self.want.pathkeys {
            if pk.reverse || pk.nulls_first || cost::func_volatility(self.cat, &pk.expr, b'v') {
                break;
            }
            let Some(m) = (0..ix.nkeycolumns)
                .find_map(|col| self.match_ordering_op(ix, col, &pk.expr, pk.opfamily))
            else {
                break;
            };
            out.push(m);
        }
        out
    }

    /// `match_clause_to_ordering_op`.
    fn match_ordering_op(
        &self,
        ix: &IndexOpt,
        col: usize,
        e: &Expr,
        pk_family: Oid,
    ) -> Option<(usize, Expr)> {
        let Expr::Op(o) = strip(e) else { return None };
        if o.kind != OpKind::Op || o.args.len() != 2 || !Self::coll_ok(ix, col, o.inputcollid) {
            return None;
        }
        let (l, r) = (&o.args[0], &o.args[1]);
        let novars = |x: &Expr| !x.has_vars() && !cost::func_volatility(self.cat, x, b'v');
        let (opno, commuted) = if self.matches_col(ix, col, l) && novars(r) {
            (o.opno, false)
        } else if self.matches_col(ix, col, r) && novars(l) {
            (self.cat.oper(o.opno).map_or(0, |op| op.oprcom), true)
        } else {
            return None;
        };
        let sortfamily = self
            .cat
            .amops_of(opno)
            .find(|a| a.amopfamily == ix.opfamily[col] && a.amoppurpose == b'o')
            .map(|a| a.amopsortfamily)?;
        if sortfamily != pk_family {
            return None;
        }
        let mut c = o.clone();
        if commuted {
            c.opno = opno;
            c.opfuncid = self.cat.oper(opno).map_or(0, |op| op.oprcode);
            c.args = vec![r.clone(), l.clone()];
        }
        Some((col, Expr::Op(c)))
    }

    /// `gincostestimate`: (startup, total, selectivity) of a GIN bitmap
    /// index scan.
    fn gincostestimate(&self, ix: &IndexOpt, clauses: &[IClause]) -> (f64, f64, f64) {
        let cp = &self.cp;
        let g = ix.gin.as_ref().unwrap();
        let st = &g.stats;
        let mut num_pages = ix.pages;
        let num_tuples = ix.tuples;
        let pending = if (st.n_pending_pages as f64) < num_pages {
            st.n_pending_pages as f64
        } else {
            0.0
        };
        let (entry_pages, data_pages, mut num_entries);
        if num_pages > 0.0
            && st.n_total_pages as f64 <= num_pages
            && st.n_total_pages as f64 > num_pages / 4.0
            && st.n_entry_pages > 0
            && st.n_entries > 0
        {
            let scale = num_pages / st.n_total_pages as f64;
            let e = (st.n_entry_pages as f64 * scale).ceil();
            let d = (st.n_data_pages as f64 * scale).ceil();
            num_entries = (st.n_entries as f64 * scale).ceil();
            entry_pages = e.min(num_pages - pending);
            data_pages = d.min(num_pages - pending - entry_pages);
        } else {
            num_pages = num_pages.max(10.0);
            entry_pages = ((num_pages - pending) * 0.90).floor();
            data_pages = num_pages - pending - entry_pages;
            num_entries = (entry_pages * 100.0).floor();
        }
        if num_entries < 1.0 {
            num_entries = 1.0;
        }
        let quals: Vec<&Expr> = clauses.iter().flat_map(|c| c.quals()).collect();
        let mut sel_quals = self.pred_extra(ix, &quals);
        sel_quals.extend(quals.iter().copied());
        let isel = self.selectivity(&sel_quals);
        // GinQualCounts
        let n = ix.nkeycolumns;
        let (mut full, mut normal) = (vec![false; n], vec![false; n]);
        let (mut partial, mut exact, mut search) = (0.0f64, 0.0f64, 0.0f64);
        for c in clauses {
            for q in c.quals() {
                let Expr::Op(o) = q else { continue };
                let operand = strip(&o.args[1]);
                let Expr::Const(k) = operand else {
                    exact += 1.0;
                    search += 1.0;
                    continue;
                };
                let Some(v) = &k.value else {
                    return (0.0, 0.0, 0.0);
                };
                let strategy = self
                    .cat
                    .amops_of(o.opno)
                    .find(|a| a.amopfamily == ix.opfamily[c.col])
                    .map_or(0, |a| a.amopstrategy as u16);
                let Some(Ok(gq)) = g.ops[c.col]
                    .as_ref()
                    .map(|op| op.extract_query(v, strategy))
                else {
                    exact += 1.0;
                    search += 1.0;
                    continue;
                };
                if gq.entries.is_empty() && gq.search_mode == types::gin::SEARCH_MODE_DEFAULT {
                    return (0.0, 0.0, 0.0);
                }
                for i in 0..gq.entries.len() {
                    if gq.partial.get(i).copied().unwrap_or(false) {
                        partial += 100.0;
                    } else {
                        exact += 1.0;
                    }
                    search += 1.0;
                }
                match gq.search_mode {
                    types::gin::SEARCH_MODE_DEFAULT => normal[c.col] = true,
                    types::gin::SEARCH_MODE_INCLUDE_EMPTY => {
                        normal[c.col] = true;
                        exact += 1.0;
                        search += 1.0;
                    }
                    _ => full[c.col] = true,
                }
            }
        }
        let full_scan = (0..n).any(|i| full[i] && !normal[i]);
        if full_scan || quals.is_empty() {
            partial = 0.0;
            exact = num_entries;
            search = num_entries;
        }
        let pcm = PAGE_CPU_MULTIPLIER * cp.cpu_operator_cost;
        let mut entry_fetched = pending;
        entry_fetched += (search * entry_pages.powf(0.15).round_ties_even()).ceil();
        let partial_scale = (partial / num_entries).min(1.0);
        entry_fetched += (entry_pages * partial_scale).ceil();
        let mut data_fetched = (data_pages * partial_scale).ceil();
        let (mut startup, mut total) = (0.0, 0.0);
        if num_entries > 1.0 {
            let descent = (num_entries.ln() / 2f64.ln()).ceil() * cp.cpu_operator_cost;
            startup += descent * search;
            total += descent * search;
        }
        startup += entry_fetched * pcm;
        total += entry_fetched * pcm;
        startup += pcm * data_fetched;
        startup += (entry_fetched + data_fetched) * cp.random_page_cost;
        data_fetched = (data_pages * exact / num_entries).ceil();
        let by_sel = (isel * (num_tuples / (storage::BLCKSZ / 3) as f64)).ceil();
        if by_sel > data_fetched {
            data_fetched = by_sel;
        }
        startup += pcm * search;
        total += data_fetched * pcm;
        total += startup + data_fetched * cp.random_page_cost;
        // index_other_operands_eval_cost
        let mut arg_cost = 0.0;
        for q in &quals {
            if let Expr::Op(o) = q {
                let c = self.qual_cost([&o.args[1]]);
                arg_cost += c.startup + c.per_tuple;
            }
        }
        let op_cost = cp.cpu_operator_cost * quals.len() as f64;
        startup += arg_cost;
        total += arg_cost;
        total += search * op_cost;
        total += num_tuples * isel * cp.cpu_index_tuple_cost;
        (startup, total, isel)
    }

    /// `get_variable_numdistinct` of an index column: (estimate, is it
    /// the default).
    fn indexcol_numdistinct(&self, ix: &IndexOpt, col: usize) -> (f64, bool) {
        // examine_indexcol_variable: the table column's statistics for a
        // plain key column, the index's own for an expression; it fills
        // in neither the type nor uniqueness (selfuncs.c
        // get_variable_numdistinct)
        let stats = if ix.keys[col] != 0 {
            super::selfuncs::col_stats(self.cat, self.r.relid, ix.keys[col], false)
        } else {
            super::selfuncs::col_stats(self.cat, ix.oid, col as i16 + 1, false)
        };
        let stadistinct = stats.map_or(0.0, |s| s.1);
        if stadistinct > 0.0 {
            (clamp_row_est(stadistinct), false)
        } else if self.tuples <= 0.0 {
            (cost::DEFAULT_NUM_DISTINCT, true)
        } else if stadistinct < 0.0 {
            (clamp_row_est(-stadistinct * self.tuples), false)
        } else if self.tuples < cost::DEFAULT_NUM_DISTINCT {
            (clamp_row_est(self.tuples), false)
        } else {
            (cost::DEFAULT_NUM_DISTINCT, true)
        }
    }

    /// `add_predicate_to_index_quals`' extra clauses: the predicate's
    /// parts `quals` don't imply.
    fn pred_extra<'e>(&'e self, ix: &'e IndexOpt, quals: &[&Expr]) -> Vec<&'e Expr> {
        if ix.pred.is_empty() {
            return Vec::new();
        }
        let owned: Vec<Expr> = quals.iter().map(|q| (*q).clone()).collect();
        ix.pred
            .iter()
            .filter(|p| !implied_by(self.cat, p, &owned))
            .collect()
    }

    // --- bitmap paths ---

    /// `cost_bitmap_tree_node`: (cost, selectivity).
    fn tree_cost(&self, b: &Bitmap) -> (f64, f64) {
        match b {
            Bitmap::Index(ip) => (
                ip.indextotalcost + 0.1 * self.cp.cpu_operator_cost * ip.rows,
                ip.indexselectivity,
            ),
            Bitmap::And(_, c, s) | Bitmap::Or(_, c, s) => (*c, *s),
        }
    }

    /// `create_bitmap_and_path` / `cost_bitmap_and_node`.
    fn bitmap_and(&self, children: Vec<Bitmap>) -> Bitmap {
        let mut total = 0.0;
        let mut sel = 1.0;
        for (i, c) in children.iter().enumerate() {
            let (cost, s) = self.tree_cost(c);
            sel *= s;
            total += cost;
            if i > 0 {
                total += 100.0 * self.cp.cpu_operator_cost;
            }
        }
        Bitmap::And(children, total, sel)
    }

    /// `create_bitmap_or_path` / `cost_bitmap_or_node`.
    fn bitmap_or(&self, children: Vec<Bitmap>) -> Bitmap {
        let mut total = 0.0;
        let mut sel = 0.0;
        for (i, c) in children.iter().enumerate() {
            let (cost, s) = self.tree_cost(c);
            sel += s;
            total += cost;
            if i > 0 && !matches!(c, Bitmap::Index(_)) {
                total += 100.0 * self.cp.cpu_operator_cost;
            }
        }
        Bitmap::Or(children, total, f64::min(sel, 1.0))
    }

    /// `cost_bitmap_heap_scan` (with `compute_bitmap_pages`).
    fn bitmap_heap_path(&self, bq: Bitmap) -> Path {
        self.bitmap_heap_path_ex(bq, false).unwrap()
    }

    /// `cost_bitmap_heap_scan`; `partial`: create_partial_bitmap_paths'
    /// path (workers by the heap pages fetched; None without).
    fn bitmap_heap_path_ex(&self, bq: Bitmap, partial: bool) -> Option<Path> {
        let cp = &self.cp;
        let (icost, isel) = self.tree_cost(&bq);
        let mut tuples_fetched = clamp_row_est(isel * self.tuples);
        let t = if self.pages > 1.0 { self.pages } else { 1.0 };
        let mut pages_fetched = (2.0 * t * tuples_fetched) / (2.0 * t + tuples_fetched);
        let heap_pages = pages_fetched.min(self.pages);
        // tbm_calculate_entries: 64-byte entries
        let maxentries = ((cp.work_mem * 1024.0 / 64.0).floor()).max(16.0);
        let join = self.tree_is_join(&bq);
        if join && self.loop_count > 1.0 {
            pages_fetched = index_pages_fetched(
                tuples_fetched * self.loop_count,
                self.pages,
                self.tree_pages(&bq),
                self.r.total_table_pages,
                cp.effective_cache_size,
            ) / self.loop_count;
        }
        pages_fetched = if pages_fetched >= t {
            t
        } else {
            pages_fetched.ceil()
        };
        let workers = match partial {
            true => super::parallel::compute_parallel_worker(
                self.cat,
                self.par,
                self.r.relid,
                pages_fetched,
                -1.0,
                self.want.member,
            ),
            false => 0,
        };
        if partial && workers == 0 {
            return None;
        }
        let div = match workers {
            0 => 1.0,
            w => cp.parallel_divisor(w),
        };
        if maxentries < heap_pages {
            let lossy = (heap_pages - maxentries / 2.0).max(0.0);
            let exact = heap_pages - lossy;
            if lossy > 0.0 {
                tuples_fetched = clamp_row_est(
                    isel * (exact / heap_pages) * self.tuples + (lossy / heap_pages) * self.tuples,
                );
            }
        }
        let cost_per_page = if pages_fetched >= 2.0 {
            cp.random_page_cost
                - (cp.random_page_cost - cp.seq_page_cost) * (pages_fetched / t).sqrt()
        } else {
            cp.random_page_cost
        };
        let qc = self.qual_cost(&self.r.quals);
        let startup = icost + qc.startup;
        let run = pages_fetched * cost_per_page
            + (cp.cpu_tuple_cost + qc.per_tuple) * tuples_fetched / div;
        let rows = if join { self.rows } else { self.base_rows };
        Some(Path {
            kind: Kind::Bitmap(bq),
            startup,
            total: startup + run,
            rows: if workers > 0 {
                clamp_row_est(rows / div)
            } else {
                rows
            },
            disabled: !self.en.bitmapscan as u32,
            pathkeys: Vec::new(),
            tag: 0,
            workers,
        })
    }

    /// `find_indexpath_quals`: the clauses and predicates a bitmap tree uses.
    fn tree_quals<'b>(
        &'b self,
        b: &'b Bitmap,
        quals: &mut Vec<&'b Expr>,
        preds: &mut Vec<&'b Expr>,
    ) {
        match b {
            Bitmap::And(cs, ..) | Bitmap::Or(cs, ..) => {
                for c in cs {
                    self.tree_quals(c, quals, preds);
                }
            }
            Bitmap::Index(ip) => {
                quals.extend(ip.clauses.iter().map(|c| &c.rinfo));
                preds.extend(self.indexes[ip.index].pred.iter());
            }
        }
    }

    /// `choose_bitmap_and`.
    fn choose_bitmap_and(&self, paths: Vec<Bitmap>) -> Bitmap {
        if paths.len() == 1 {
            return paths.into_iter().next().unwrap();
        }
        // classify_index_clause_usage
        let mut clauselist: Vec<Expr> = Vec::new();
        struct Usage {
            path: Bitmap,
            quals: Vec<Expr>,
            preds: Vec<Expr>,
            ids: BTreeSet<usize>,
        }
        let mut infos: Vec<Usage> = Vec::new();
        for p in paths {
            let (mut q, mut pr) = (Vec::new(), Vec::new());
            self.tree_quals(&p, &mut q, &mut pr);
            let quals: Vec<Expr> = q.into_iter().cloned().collect();
            let preds: Vec<Expr> = pr.into_iter().cloned().collect();
            let mut ids = BTreeSet::new();
            for n in quals.iter().chain(&preds) {
                let pos = match clauselist.iter().position(|c| c == n) {
                    Some(i) => i,
                    None => {
                        clauselist.push(n.clone());
                        clauselist.len() - 1
                    }
                };
                ids.insert(pos);
            }
            match infos.iter().position(|u| u.ids == ids) {
                Some(i) => {
                    if self.tree_cost(&p).0 < self.tree_cost(&infos[i].path).0 {
                        infos[i] = Usage {
                            path: p,
                            quals,
                            preds,
                            ids,
                        };
                    }
                }
                None => infos.push(Usage {
                    path: p,
                    quals,
                    preds,
                    ids,
                }),
            }
        }
        if infos.len() == 1 {
            return infos.pop().unwrap().path;
        }
        // path_usage_comparator (pg_qsort is an insertion sort for so few)
        infos.sort_by(|a, b| {
            let (ac, asel) = self.tree_cost(&a.path);
            let (bc, bsel) = self.tree_cost(&b.path);
            ac.partial_cmp(&bc)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(asel.partial_cmp(&bsel).unwrap_or(std::cmp::Ordering::Equal))
        });
        let mut best: Vec<Bitmap> = Vec::new();
        let mut bestcost = 0.0;
        for i in 0..infos.len() {
            let mut paths = vec![infos[i].path.clone()];
            let mut costsofar = self.bitmap_heap_path(infos[i].path.clone()).total;
            let mut qualsofar: Vec<Expr> = infos[i].quals.clone();
            qualsofar.extend(infos[i].preds.iter().cloned());
            let mut idsofar = infos[i].ids.clone();
            for u in &infos[i + 1..] {
                if !u.ids.is_disjoint(&idsofar) {
                    continue;
                }
                if u.preds.iter().any(|p| implied_by(self.cat, p, &qualsofar)) {
                    continue;
                }
                paths.push(u.path.clone());
                let newcost = self.bitmap_heap_path(self.bitmap_and(paths.clone())).total;
                if newcost < costsofar {
                    costsofar = newcost;
                    qualsofar.extend(u.quals.iter().cloned());
                    qualsofar.extend(u.preds.iter().cloned());
                    idsofar.extend(u.ids.iter().copied());
                } else {
                    paths.pop();
                }
            }
            if i == 0 || costsofar < bestcost {
                best = paths;
                bestcost = costsofar;
            }
        }
        if best.len() == 1 {
            return best.pop().unwrap();
        }
        self.bitmap_and(best)
    }

    // --- choosing ---

    /// `create_ordered_paths` + the LIMIT + `add_path` into the final
    /// relation, then its cheapest path; and whether it is sorted.
    fn choose(&self, paths: &[Path]) -> (Path, bool) {
        let want = &self.want;
        if want.pathkeys.is_empty() && want.limit.is_none() {
            return (paths[cheapest(paths)].clone(), true);
        }
        let cheapest_i = cheapest(paths);
        let limit_tuples = match want.limit {
            Some((off, Some(Some(n)))) if n >= 1.0 && !matches!(off, Some(None)) => {
                Some(n + off.flatten().unwrap_or(0.0))
            }
            _ => None,
        };
        // (final path, the scan path, sorted)
        let mut fl: Vec<Path> = Vec::new();
        let mut base: Vec<(Path, bool)> = Vec::new();
        for (i, p) in paths.iter().enumerate() {
            let mut cand = p.clone();
            let mut sorted = true;
            if !want.pathkeys.is_empty() && !contained_in(&want.pathkeys, &p.pathkeys) {
                // create_ordered_paths: sort the cheapest path, and
                // incrementally sort any path with presorted keys
                let n = (want.pathkeys.iter().zip(&p.pathkeys))
                    .take_while(|(a, b)| a == b)
                    .count();
                let incremental = n > 0 && self.en.incremental_sort;
                if i != cheapest_i && !incremental {
                    continue;
                }
                let input = cost::Est {
                    startup: p.startup,
                    total: p.total,
                    rows: p.rows,
                    width: want.width,
                };
                let e = if incremental {
                    let exprs: Vec<&Expr> = want.pathkeys[..n].iter().map(|k| &k.expr).collect();
                    let groups = self.num_groups(&exprs, p.rows.max(2.0));
                    self.cp.incremental_sort(input, Some(groups), limit_tuples)
                } else {
                    cand.disabled += !self.en.sort as u32;
                    self.cp.sort(input, limit_tuples)
                };
                cand.startup = e.startup;
                cand.total = e.total;
                cand.pathkeys = want.pathkeys.clone();
                sorted = false;
            }
            if let Some((off, cnt)) = want.limit {
                let e = self.cp.limit(
                    cost::Est {
                        startup: cand.startup,
                        total: cand.total,
                        rows: cand.rows,
                        width: 0,
                    },
                    off,
                    cnt,
                );
                cand.startup = e.startup;
                cand.total = e.total;
                cand.rows = e.rows;
            }
            // The final path names its scan path by position.
            cand.tag = base.len();
            base.push((p.clone(), sorted));
            add_path(&mut fl, cand, self.consider_startup);
        }
        let tag = fl[cheapest(&fl)].tag;
        base.swap_remove(tag)
    }

    /// `estimate_num_groups` of expressions over this relation.
    fn num_groups(&self, exprs: &[&Expr], rows: f64) -> f64 {
        let (rti, relid) = (self.r.rti, self.r.relid);
        cost::num_groups(self.cat, exprs, rows, &|v| {
            (v.varno == rti && v.varlevelsup == 0).then(|| {
                let unique = cost::has_unique_index(self.cat, relid, v.varattno);
                let st = cost::ColStat::of(self.cat, relid, v.varattno, self.tuples, unique);
                (rti, self.tuples, self.base_rows, st, relid)
            })
        })
    }

    // --- plans ---

    fn cost_of(&self, p: &Path) -> ScanCost {
        ScanCost {
            startup: p.startup,
            total: p.total,
            rows: p.rows,
            tuples: self.tuples,
            rel_rows: self.base_rows,
            workers: p.workers,
        }
    }

    /// `create_scan_plan` for the chosen path.
    fn create_plan(&self, p: &Path) -> Plan {
        let r = self.r;
        match &p.kind {
            Kind::Seq => partial_seqscan(self.cat, r, p.workers),
            Kind::Gather(sub) => Plan::Gather {
                child: Box::new(self.create_plan(sub)),
                workers: sub.workers,
                single_copy: false,
                invisible: false,
                merge: Vec::new(),
                exprs: Vec::new(),
                rows: None,
            },
            Kind::GatherMerge(sub) => {
                let mut child = self.create_plan(sub);
                if !contained_in(&p.pathkeys, &sub.pathkeys) {
                    child = match self.sort_on(child, &p.pathkeys) {
                        Plan::Sort {
                            keys, exprs, child, ..
                        } => Plan::Sort {
                            keys,
                            exprs,
                            presorted: self.presorted(&p.pathkeys, &sub.pathkeys),
                            child,
                        },
                        c => c,
                    };
                }
                // (a sorted partial path, a parallel index scan: its
                // pathkeys as sort keys over its columns; computed ones the
                // merge computes again)
                let (merge, exprs) = match &child {
                    Plan::Sort { keys, exprs, .. } => (keys.clone(), exprs.clone()),
                    c => match self.sort_on(c.clone(), &p.pathkeys) {
                        Plan::Sort { keys, exprs, .. } => (keys, exprs),
                        _ => unreachable!(),
                    },
                };
                Plan::Gather {
                    merge,
                    exprs,
                    child: Box::new(child),
                    workers: sub.workers,
                    single_copy: false,
                    invisible: false,
                    // (the relation's or compute_gather_rows, as chosen)
                    rows: Some(p.rows),
                }
            }
            Kind::Index(ip) => {
                let ix = &self.indexes[ip.index];
                // (made when a qual gets that far)
                let stripped = std::cell::OnceCell::new();
                let stripped = || {
                    stripped.get_or_init(|| {
                        (ip.clauses.iter())
                            .flat_map(|c| c.quals().to_vec())
                            .collect::<Vec<Expr>>()
                    })
                };
                // create_indexscan_plan's qpqual
                let qual = (self.restrict(ix).iter())
                    .filter(|q| {
                        !ip.clauses.iter().any(|c| !c.lossy && c.is(q))
                            && !self.redundant_with(q, &ip.clauses)
                            && (cost::func_volatility(self.cat, q, b's')
                                || !implied_by(self.cat, q, stripped()))
                    })
                    .cloned()
                    .collect();
                Plan::IndexScan {
                    scanrelid: r.rti,
                    relid: r.relid,
                    cols: r.cols.clone(),
                    qual: super::order_qual_clauses(self.cat, qual, r.security, r.qual_level),
                    index: Box::new(self.spec(ip)),
                    backward: ip.backward,
                    index_only: ip.only,
                    cost: self.cost_of(p),
                }
            }
            Kind::Tid(tq, range) => {
                // create_tidscan_plan: a lone qual is dropped from the
                // filter, an OR'ed list only as the whole OR clause
                let cond = if tq.len() == 1 {
                    tq[0].clone()
                } else {
                    Expr::Bool(crate::nodes::BoolExpr {
                        boolop: if *range {
                            BoolExprType::And
                        } else {
                            BoolExprType::Or
                        },
                        args: tq.clone(),
                        location: crate::nodes::Loc(-1),
                    })
                };
                let qual: Vec<Expr> = r
                    .quals
                    .iter()
                    .filter(|q| {
                        if *range {
                            !tq.contains(q)
                        } else if tq.len() == 1 {
                            // is_redundant_derived_clause: same class
                            **q != tq[0]
                                && self
                                    .ec_class(q)
                                    .is_none_or(|k| self.ec_class(&tq[0]) != Some(k))
                        } else {
                            **q != cond
                        }
                    })
                    .cloned()
                    .collect();
                Plan::TidScan {
                    scanrelid: r.rti,
                    relid: r.relid,
                    cols: r.cols.clone(),
                    qual: super::order_qual_clauses(self.cat, qual, r.security, r.qual_level),
                    tidcond: cond,
                    range: *range,
                    parallel: p.workers,
                    cost: self.cost_of(p),
                }
            }
            Kind::Bitmap(bq) => {
                let (bitmap, bqual, indexquals) = self.bitmap_subplan(bq);
                let qual: Vec<Expr> = r
                    .quals
                    .iter()
                    .filter(|q| {
                        !indexquals.contains(q)
                            && !(self.ec_class(q))
                                .is_some_and(|k| bqual.iter().any(|i| self.ec_class(i) == Some(k)))
                            && (cost::func_volatility(self.cat, q, b's')
                                || !implied_by(self.cat, q, &indexquals))
                    })
                    .cloned()
                    .collect();
                let recheck = bqual.into_iter().filter(|q| !qual.contains(q)).collect();
                let qual = super::order_qual_clauses(self.cat, qual, r.security, r.qual_level);
                Plan::BitmapHeapScan {
                    scanrelid: r.rti,
                    relid: r.relid,
                    cols: r.cols.clone(),
                    qual,
                    recheck,
                    bitmap: Box::new(bitmap),
                    cost: self.cost_of(p),
                }
            }
        }
    }

    fn spec(&self, ip: &IndexPath) -> IndexScanSpec {
        IndexScanSpec {
            indexid: self.indexes[ip.index].oid,
            quals: ip
                .clauses
                .iter()
                .flat_map(|c| c.quals().iter().map(|q| (c.col + 1, q.clone())))
                .collect(),
            orderbys: ip
                .orderbys
                .iter()
                .map(|(c, e)| (c + 1, e.clone()))
                .collect(),
        }
    }

    /// `create_bitmap_subplan`: the plan, its `bitmapqualorig` and
    /// index quals (both implicit AND).
    fn bitmap_subplan(&self, b: &Bitmap) -> (Plan, Vec<Expr>, Vec<Expr>) {
        let tuples = self.tuples;
        match b {
            Bitmap::And(cs, cost, sel) => {
                let mut plans = Vec::new();
                let mut quals: Vec<Expr> = Vec::new();
                let mut iquals: Vec<Expr> = Vec::new();
                for c in cs {
                    let (p, q, iq) = self.bitmap_subplan(c);
                    plans.push(p);
                    for x in q {
                        if !quals.contains(&x) {
                            quals.push(x);
                        }
                    }
                    for x in iq {
                        if !iquals.contains(&x) {
                            iquals.push(x);
                        }
                    }
                }
                let plan = Plan::BitmapAnd {
                    children: plans,
                    cost: ScanCost {
                        startup: *cost,
                        total: *cost,
                        rows: clamp_row_est(sel * tuples),
                        tuples,
                        ..Default::default()
                    },
                };
                (plan, quals, iquals)
            }
            Bitmap::Or(cs, cost, sel) => {
                let mut plans = Vec::new();
                let (mut quals, mut iquals) = (Vec::new(), Vec::new());
                let (mut const_true_q, mut const_true_iq) = (false, false);
                for c in cs {
                    let (p, q, iq) = self.bitmap_subplan(c);
                    plans.push(p);
                    if q.is_empty() {
                        const_true_q = true;
                    } else if !const_true_q {
                        quals.push(and_of(q));
                    }
                    if iq.is_empty() {
                        const_true_iq = true;
                    } else if !const_true_iq {
                        iquals.push(and_of(iq));
                    }
                }
                let plan = if plans.len() == 1 {
                    plans.pop().unwrap()
                } else {
                    Plan::BitmapOr {
                        children: plans,
                        cost: ScanCost {
                            startup: *cost,
                            total: *cost,
                            rows: clamp_row_est(sel * tuples),
                            tuples,
                            ..Default::default()
                        },
                    }
                };
                let wrap = |t: bool, v: Vec<Expr>| {
                    if t || v.is_empty() {
                        Vec::new()
                    } else {
                        vec![or_of(v)]
                    }
                };
                (plan, wrap(const_true_q, quals), wrap(const_true_iq, iquals))
            }
            Bitmap::Index(ip) => {
                let plan = Plan::BitmapIndexScan {
                    scanrelid: self.r.rti,
                    index: Box::new(self.spec(ip)),
                    cost: ScanCost {
                        startup: 0.0,
                        total: ip.indextotalcost,
                        rows: clamp_row_est(ip.indexselectivity * tuples),
                        tuples,
                        ..Default::default()
                    },
                };
                let mut quals: Vec<Expr> = ip.clauses.iter().map(|c| c.rinfo.clone()).collect();
                let mut iquals: Vec<Expr> =
                    ip.clauses.iter().flat_map(|c| c.quals().to_vec()).collect();
                for p in &self.indexes[ip.index].pred {
                    if !implied_by(self.cat, p, &quals) {
                        quals.push(p.clone());
                        iquals.push(p.clone());
                    }
                }
                (plan, quals, iquals)
            }
        }
    }
}

/// `index_pages_fetched` (Mackert and Lohman).
fn index_pages_fetched(
    tuples_fetched: f64,
    pages: f64,
    index_pages: f64,
    total_table_pages: f64,
    effective_cache_size: f64,
) -> f64 {
    let t = if pages > 1.0 { pages } else { 1.0 };
    let total = (total_table_pages + index_pages).max(1.0);
    let b = effective_cache_size * t / total;
    let b = if b <= 1.0 { 1.0 } else { b.ceil() };
    if t <= b {
        let pf = (2.0 * t * tuples_fetched) / (2.0 * t + tuples_fetched);
        if pf >= t { t } else { pf.ceil() }
    } else {
        let lim = (2.0 * t * b) / (2.0 * t - b);
        let pf = if tuples_fetched <= lim {
            (2.0 * t * tuples_fetched) / (2.0 * t + tuples_fetched)
        } else {
            b + (tuples_fetched - lim) * (t - b) / t
        };
        pf.ceil()
    }
}

// --- predicate proofs (predtest.c, a subset) ---

/// `predicate_implied_by(preds, clauses)`: the AND of `preds` follows
/// from the AND of `clauses`.
pub(crate) fn implied_by_list(cat: &CatalogSnapshot, preds: &[Expr], clauses: &[Expr]) -> bool {
    implied_by_list_w(cat, preds, clauses, false)
}

/// `predicate_implied_by(preds, clauses, weak)`.
pub(crate) fn implied_by_list_w(
    cat: &CatalogSnapshot,
    preds: &[Expr],
    clauses: &[Expr],
    weak: bool,
) -> bool {
    if preds.is_empty() {
        return true;
    }
    if clauses.is_empty() {
        return false;
    }
    implies(
        cat,
        &and_of(clauses.to_vec()),
        &and_of(preds.to_vec()),
        weak,
    )
}

/// `predicate_implied_by([pred], clauses)`.
pub(crate) fn implied_by(cat: &CatalogSnapshot, pred: &Expr, clauses: &[Expr]) -> bool {
    implied_by_list(cat, std::slice::from_ref(pred), clauses)
}

fn is_and(e: &Expr) -> Option<&[Expr]> {
    match e {
        Expr::Bool(b) if b.boolop == BoolExprType::And => Some(&b.args),
        _ => None,
    }
}

fn is_or(e: &Expr) -> Option<&[Expr]> {
    match e {
        Expr::Bool(b) if b.boolop == BoolExprType::Or => Some(&b.args),
        _ => None,
    }
}

/// `predicate_classify`.
enum Class {
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Atom,
}

/// `MAX_SAOP_ARRAY_SIZE`.
const MAX_SAOP_ARRAY_SIZE: usize = 100;

fn classify(cat: &CatalogSnapshot, e: &Expr) -> Class {
    match e {
        Expr::Bool(b) if b.boolop == BoolExprType::And => Class::And(b.args.clone()),
        Expr::Bool(b) if b.boolop == BoolExprType::Or => Class::Or(b.args.clone()),
        Expr::ScalarArrayOp(s) => {
            let elems: Vec<Expr> = match &s.args[1] {
                Expr::Const(c) if c.value.is_some() => {
                    let Some(items) = cost::const_array_elems(cat, c) else {
                        return Class::Atom;
                    };
                    if items.len() > MAX_SAOP_ARRAY_SIZE {
                        return Class::Atom;
                    }
                    let et = cat.element_type(c.consttype);
                    let len = cat.typ(et).map_or(-1, |t| t.typlen);
                    items
                        .into_iter()
                        .map(|value| {
                            Expr::Const(Const {
                                consttype: et,
                                consttypmod: -1,
                                constcollid: c.constcollid,
                                constlen: len,
                                value,
                                location: Loc(-1),
                            })
                        })
                        .collect()
                }
                Expr::Array(a) if !a.multidims && a.elements.len() <= MAX_SAOP_ARRAY_SIZE => {
                    a.elements.clone()
                }
                _ => return Class::Atom,
            };
            let items = elems
                .into_iter()
                .map(|el| {
                    Expr::Op(OpExpr {
                        kind: OpKind::Op,
                        opno: s.opno,
                        opfuncid: s.opfuncid,
                        opresulttype: types::typoid::BOOL,
                        opretset: false,
                        opcollid: 0,
                        inputcollid: s.inputcollid,
                        args: vec![s.args[0].clone(), el],
                        location: Loc(-1),
                    })
                })
                .collect();
            if s.use_or {
                Class::Or(items)
            } else {
                Class::And(items)
            }
        }
        _ => Class::Atom,
    }
}

/// `predicate_implied_by_recurse` (not weak).
fn implies(cat: &CatalogSnapshot, c: &Expr, p: &Expr, weak: bool) -> bool {
    let pc = classify(cat, p);
    match (classify(cat, c), pc) {
        (Class::And(_), Class::And(ps)) | (Class::Atom, Class::And(ps)) => {
            ps.iter().all(|x| implies(cat, c, x, weak))
        }
        (Class::And(cs), Class::Or(ps)) => {
            ps.iter().any(|x| implies(cat, c, x, weak))
                || cs.iter().any(|x| implies(cat, x, p, weak))
        }
        (Class::And(cs), Class::Atom) => cs.iter().any(|x| implies(cat, x, p, weak)),
        (Class::Or(cs), Class::Or(ps)) => cs
            .iter()
            .all(|ci| ps.iter().any(|pi| implies(cat, ci, pi, weak))),
        (Class::Or(cs), _) => cs.iter().all(|x| implies(cat, x, p, weak)),
        (Class::Atom, Class::Or(ps)) => ps.iter().any(|x| implies(cat, c, x, weak)),
        (Class::Atom, Class::Atom) => atom_implies(cat, c, p, weak),
    }
}

/// `predicate_implied_by_simple_clause` with `operator_predicate_proof`.
fn atom_implies(cat: &CatalogSnapshot, c: &Expr, p: &Expr, weak: bool) -> bool {
    if c == p {
        return true;
    }
    // x = true implies x; x = false implies NOT x
    if let Expr::Op(o) = c
        && o.opno == BOOLEAN_EQUAL_OPERATOR
        && let [l, Expr::Const(k)] = o.args.as_slice()
        && let Some(v) = &k.value
    {
        let implied = if v.as_bool() {
            same_expr(p, l)
        } else {
            matches!(p, Expr::Bool(b) if b.boolop == BoolExprType::Not && same_expr(&b.args[0], l))
        };
        if implied {
            return true;
        }
    }
    // x IS NOT NULL follows from a strict clause on x (not weakly:
    // predtest.c predicate_implied_by_simple_clause)
    if !weak
        && let Expr::NullTest(n) = p
        && n.nulltesttype == NullTestType::IsNotNull
        && !n.argisrow
        && let Expr::Op(o) = c
        && o.kind == OpKind::Op
        && cat
            .oper(o.opno)
            .and_then(|op| cat.proc(op.oprcode))
            .is_some_and(|f| f.proisstrict)
        && o.args.iter().any(|a| same_expr(a, &n.arg))
    {
        return true;
    }
    // the same operands in either order, the clause's operator (commuted
    // if need be) the predicate's (predtest.c operator_predicate_proof)
    if let (Expr::Op(co), Expr::Op(po)) = (c, p)
        && co.kind == OpKind::Op
        && po.kind == OpKind::Op
        && co.args.len() == 2
        && po.args.len() == 2
        && co.inputcollid == po.inputcollid
        && same_expr(&co.args[0], &po.args[1])
        && same_expr(&co.args[1], &po.args[0])
        && cat.oper(co.opno).is_some_and(|op| op.oprcom == po.opno)
        && !cost::func_volatility(cat, c, b'v')
    {
        return true;
    }
    let (Some((cx, cop, cc)), Some((px, pop, pc))) = (op_clause(cat, c), op_clause(cat, p)) else {
        return false;
    };
    if !same_expr(cx, px) || cop.1 != pop.1 {
        return false;
    }
    // the same operator and arguments, one side commuted
    // (predtest.c operator_predicate_proof)
    if cop.0 == pop.0 && cc == pc {
        return true;
    }
    // a shared btree opfamily where both are members
    let fams = |op: Oid| -> Vec<(Oid, i16, Oid, Oid)> {
        cat.amops_of(op)
            .filter(|a| a.amopmethod == BTREE_AM_OID)
            .map(|a| {
                (
                    a.amopfamily,
                    a.amopstrategy,
                    a.amoplefttype,
                    a.amoprighttype,
                )
            })
            .collect()
    };
    for (fam, cs, _, ct) in fams(cop.0) {
        // `<>` is its negator's strategy, negated (get_op_btree_interpretation)
        let neg = cat.oper(pop.0).map_or(0, |o| o.oprnegate);
        let Some((_, ps, _, pt)) = fams(pop.0).into_iter().find(|f| f.0 == fam).or_else(|| {
            fams(neg)
                .into_iter()
                .find(|f| f.0 == fam && f.1 == BT_EQ)
                .map(|f| (f.0, BT_NE, f.2, f.3))
        }) else {
            continue;
        };
        let (Some(cv), Some(pv)) = (&cc.value, &pc.value) else {
            return false;
        };
        // compare the clause's constant with the predicate's
        let Some(cmp) = cat
            .amproc(fam, ct, pt, 1)
            .and_then(|p| cat.support(p.amproc))
        else {
            continue;
        };
        let Ok(r) = cmp.call(&[cv.clone(), pv.clone()]) else {
            continue;
        };
        let r = r.as_i32().signum();
        // the clause's range lies within the predicate's
        return match (ps, cs) {
            (BT_LT, BT_LT) | (BT_LE, BT_LT) | (BT_LE, BT_LE) | (BT_LE, BT_EQ) => r <= 0,
            (BT_LT, BT_LE) | (BT_LT, BT_EQ) => r < 0,
            (BT_EQ, BT_EQ) => r == 0,
            (BT_GE, BT_GT) | (BT_GE, BT_GE) | (BT_GE, BT_EQ) | (BT_GT, BT_GT) => r >= 0,
            (BT_GT, BT_GE) | (BT_GT, BT_EQ) => r > 0,
            // x <> k2 from x = k1 / x < k1 / x <= k1 / x > k1 / x >= k1
            (BT_NE, BT_EQ) => r != 0,
            (BT_NE, BT_LT) => r <= 0,
            (BT_NE, BT_LE) => r < 0,
            (BT_NE, BT_GT) => r >= 0,
            (BT_NE, BT_GE) => r > 0,
            _ => false,
        };
    }
    false
}

/// Pseudo strategy for `<>` (a negated BTEqualStrategyNumber).
const BT_NE: i16 = 6;

/// An operator clause `expr op constant` (commuted if the constant is on
/// the left): the expression, (operator, collation), the constant.
fn op_clause<'e>(cat: &CatalogSnapshot, e: &'e Expr) -> Option<(&'e Expr, (Oid, Oid), &'e Const)> {
    let Expr::Op(o) = e else { return None };
    if o.kind != OpKind::Op || o.args.len() != 2 {
        return None;
    }
    match (strip(&o.args[0]), strip(&o.args[1])) {
        (x, Expr::Const(c)) if !matches!(x, Expr::Const(_)) => {
            Some((x, (o.opno, o.inputcollid), c))
        }
        (Expr::Const(c), x) if !matches!(x, Expr::Const(_)) => {
            let com = cat.oper(o.opno).map_or(0, |op| op.oprcom);
            (com != 0).then_some((x, (com, o.inputcollid), c))
        }
        _ => None,
    }
}
