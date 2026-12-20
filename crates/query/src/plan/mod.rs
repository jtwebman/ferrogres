//! The planner, trivially: one fixed plan shape per query (the optimizer
//! directory upstream, `planner.c`/`createplan.c`/`setrefs.c`,
//! `subselect.c`, `prepunion.c`).
//!
//! FROM items are joined in the order and by the methods (nested loop,
//! hash join) that cost least (`joinpath`); a WHERE conjunct that names
//! one relation (not on the nullable side of an outer join) is pushed
//! into that scan, one naming several into the lowest join that has
//! them. Without costs (no `env`), or with LATERAL references, they
//! become a left-deep tree of nested loops in FROM order and the WHERE
//! conjuncts that name several relations filter the top. Then a
//! projection (`Result`) computing the target list, DISTINCT (`Sort` +
//! `Unique`, or a hashed `Agg`), `Sort`, `Limit`.
//!
//! A grouped query (aggregates, GROUP BY or HAVING) puts an `Agg` under
//! that projection: a `Result` computing the group keys and the columns
//! above need, sorted on the keys if there are any (or not, for a hashed
//! `Agg`), then `Agg`; the
//! projection reads the keys and aggregates from it (setrefs.c's job) and
//! filters by HAVING.
//!
//! Window functions go between that and the projection: a `Result`
//! computing the windows' sort keys, then a `Sort` and a `WindowAgg` per
//! window (`create_window_paths`, see `Planner::windows`).
//!
//! Subqueries (`subselect.c`): references to outer query levels (Vars and
//! aggregates with a levelsup) become `PARAM_EXEC` [`Param`]s, numbered
//! across the statement; the level they point to supplies them, as the
//! `args` of the [`SubPlan`] a SubLink becomes, or as the `params` of the
//! nested loop over a LATERAL subquery. WITH queries are inlined as
//! subqueries or planned once into [`Planned::ctes`] (`SS_process_ctes`'s
//! rules); recursive ones become a `RecursiveUnion`. Set operations are an
//! `Append` of the children (prepunion.c), deduplicated by `Sort` +
//! `Unique` (UNION) or a sorted `SetOp` (INTERSECT, EXCEPT). A scan of an
//! inheritance parent (no ONLY) is an `Append` of its member tables' scans
//! (the `inherit` module).
//!
//! Grouping, DISTINCT, UNION and INTERSECT/EXCEPT are also done by
//! hashing (a hashed `Agg` or `SetOp`, whose rows come in stock's hash
//! table order) where the keys are hashable; with costs, the cheaper of
//! the sorted and hashed finished plans is kept like stock's `add_path`
//! would (`Planner::cheapest_plan`). ponytail: finished plans are
//! compared as wholes, not path by path per upper relation; no presorted
//! input for grouping, no Merge Append. Subplans are never hashed: same
//! answers, different speed. IN / EXISTS / NOT EXISTS conjuncts of WHERE
//! become semi and anti joins (the `sublinks` module, pull_up_sublinks).
//!
//! A plain table's scan is chosen by cost among a Seq Scan and its btree
//! index paths (`indxpath`), including ORDER BY / LIMIT through index
//! order when the table is the whole FROM list.
//!
//! ponytail: costs drive only scan and join choices; no merge joins, no
//! parameterized index scans. EXPLAIN computes the nodes' costs again
//! (the same [`crate::explain::Estimator`]). Constant folding (`clauses`) runs before planning
//! in [`crate::prepare`]; plans made by [`plan`] alone (SQL functions, SPI,
//! CREATE TABLE AS) only get [`fold_consts`] on scan quals.

mod analyzejoins;
pub(crate) mod clauses;
pub mod cost;
mod equivclass;
pub(crate) mod extstats;
mod gsets;
pub mod indxpath;
pub(crate) mod inherit;
mod joinpath;
mod likesupport;
mod merge;
mod outerjoin;
mod parallel;
mod partagg;
pub(crate) mod partprune;
pub(crate) mod planagg;
mod pullup;
mod relids;
use relids::Relids;
pub(crate) mod selfuncs;
mod sublinks;
pub(crate) mod support;
mod wholerow;
pub(crate) use parallel::plan_safe_in as parallel_plan_safe_in;
pub(crate) use wholerow::null_whole_rows;
mod wincond;

use inherit::expand_inherited_tables;
use joinpath::LVL;

use crate::analyze::BTREE_AM_OID;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use errors::{Result, error, sqlstate};
use indxpath::ConstraintExclusion;
use parser::ast::{BoolExprType, JoinType};
use std::borrow::Cow;
use std::collections::BTreeSet;
use storage::Oid;

/// The planner's maps: keys are range table indexes, column numbers and
/// OIDs, never client data, so FxHash instead of SipHash (P5-36: hashing
/// was ~4% of planning a one-row query).
pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, catalog::FastHash>;
pub(crate) type HashSet<K> = std::collections::HashSet<K, catalog::FastHash>;

const BTORDER_PROC: i16 = 1;
/// `FirstNormalObjectId`.
const FIRST_NORMAL_OBJECT_ID: storage::Oid = 16384;
const HASH_AM_OID: storage::Oid = 405;

/// A planned statement: what execution needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    pub plan: Plan,
    /// The number of `PARAM_EXEC` parameters.
    pub nparams: usize,
    /// The materialized WITH queries, by `CteScan.cte`.
    pub ctes: Vec<Plan>,
    /// The number of `RecursiveUnion` working tables.
    pub nworktables: usize,
    /// Per materialized WITH query: its plan name and query level.
    pub cte_info: Vec<(String, usize)>,
    /// Per materialized WITH query: the `PARAM_EXEC` parameters of outer
    /// levels it reads (its `extParam`): a rescan that changes one resets it.
    pub cte_params: Vec<Vec<usize>>,
    /// What EXPLAIN shows of each query level, in the order the levels
    /// were planned (the statement's own level is last).
    pub levels: Vec<Level>,
    /// The planner's `Env::expr_stats_denied` (for EXPLAIN's costs).
    pub expr_stats_denied: Vec<Oid>,
}

/// [`Level::attr_needed`].
/// Inheritance members by range table index: their parent's index and
/// table, and its columns' attnums in the member (`translated_vars`).
pub type InhMembers = HashMap<usize, (usize, storage::Oid, Vec<i16>)>;

/// Join OR clauses that gave tables a restriction
/// (`extract_restriction_or_clauses`), each with those restrictions'
/// selectivities in the order they were made: the clause's selectivity is
/// divided by each (orclauses.c `consider_new_or_clause`'s `norm_selec`).
pub type OrSels = Vec<(Expr, Vec<f64>)>;

pub type AttrNeeded = HashMap<(usize, i16), Vec<BTreeSet<usize>>>;

/// What orders a join's output columns (relnode.c build_join_rel ->
/// build_joinrel_tlist, once per join relation): each join relation's
/// first pair of input relations, as make_join_rel made it (the outer
/// one first), with their inheritance members' range table indexes; and
/// the relations each join PlaceHolderVar is evaluated at.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JoinOrder {
    pub pairs: Vec<(BTreeSet<usize>, BTreeSet<usize>)>,
    pub phv_at: HashMap<(usize, i16), BTreeSet<usize>>,
}

impl JoinOrder {
    pub fn order(&self, j: &BTreeSet<usize>, keys: &[(usize, i16)]) -> Vec<usize> {
        let mut idx: Vec<usize> = (0..keys.len()).collect();
        let jo = self;
        type Pair = (BTreeSet<usize>, BTreeSet<usize>);
        let size = |p: &&Pair| p.0.len() + p.1.len();
        let top = (jo.pairs.iter())
            .filter(|p| j.iter().all(|r| p.0.contains(r) || p.1.contains(r)))
            .min_by_key(size);
        let Some(top) = top else {
            return idx;
        };
        let exact = |s: &BTreeSet<usize>| {
            (jo.pairs.iter()).find(|p| p.0.len() + p.1.len() == s.len() && p.0.union(&p.1).eq(s))
        };
        let path = |k: &(usize, i16)| {
            let at = jo
                .phv_at
                .get(k)
                .cloned()
                .unwrap_or_else(|| BTreeSet::from([k.0]));
            let mut out = Vec::new();
            let mut cur = Some(top);
            while let Some((a, b)) = cur {
                if at.is_subset(a) {
                    out.push(0);
                    cur = exact(a);
                } else if at.is_subset(b) {
                    out.push(1);
                    cur = exact(b);
                } else {
                    out.push(2);
                    break;
                }
            }
            out
        };
        let paths: Vec<Vec<u8>> = keys.iter().map(path).collect();
        idx.sort_by(|&x, &y| paths[x].cmp(&paths[y]));
        idx
    }
}

/// Attnums in the order they were first added (`reltarget->exprs`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AttSet(Vec<i16>);

impl AttSet {
    pub fn insert(&mut self, a: i16) {
        if !self.0.contains(&a) {
            self.0.push(a);
        }
    }
    pub fn contains(&self, a: &i16) -> bool {
        self.0.contains(a)
    }
    pub fn iter(&self) -> std::slice::Iter<'_, i16> {
        self.0.iter()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl FromIterator<i16> for AttSet {
    fn from_iter<I: IntoIterator<Item = i16>>(it: I) -> Self {
        let mut s = AttSet::default();
        it.into_iter().for_each(|a| s.insert(a));
        s
    }
}

impl<'a> IntoIterator for &'a AttSet {
    type Item = &'a i16;
    type IntoIter = std::slice::Iter<'a, i16>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

/// One query level as EXPLAIN names it: its range table entries and the
/// WITH queries it materializes.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Level {
    /// The level's range table, named on first use ([`Level::rtes`]: only
    /// EXPLAIN and friends read the names).
    rtable: Vec<RangeTblEntry>,
    /// A SELECT without FROM: its RTE_RESULT ends the names.
    result_rte: bool,
    rtes: std::sync::OnceLock<Vec<RteName>>,
    /// Indexes into [`Planned::ctes`].
    pub ctes: Vec<usize>,
    /// Per range table entry: the attnums used above its scan (`reltarget`,
    /// what `set_rel_width` sizes the scan by).
    pub reltarget: HashMap<usize, AttSet>,
    /// Per column read in the join search: the relation sets it is needed
    /// at (`attr_needed`; an empty set: above the join search).
    pub attr_needed: AttrNeeded,
    pub join_order: JoinOrder,
    /// Range table entries pulled up into a grouping sets query: stock
    /// wraps their outputs in PlaceHolderVars (`REPLACE_WRAP_ALL`).
    pub phv_rels: BTreeSet<usize>,
    /// The level's query has grouping sets.
    pub grouping_sets: bool,
    /// The inheritance members scanned (`RELOPT_OTHER_MEMBER_REL`s: never
    /// a physical target list, `use_physical_tlist`), each with its
    /// parent.
    pub members: InhMembers,
    /// [`OrSels`].
    pub or_sels: OrSels,
    /// Range table entries of partitions that partition pruning removed
    /// every member of a table with: stock never adds them
    /// (`expand_partitioned_rtentry`), so EXPLAIN doesn't count them.
    pub pruned: usize,
    /// The member entries partition pruning removed at plan time (not in
    /// stock's range table: pg_overexplain).
    pub pruned_rtis: BTreeSet<usize>,
    /// InitPlans of the security quals of relations join removal took
    /// away: stock made them first (`SS_process_sublinks`), so they stay
    /// attached to the level's top node, unused. Also those of quals
    /// pushed down into subqueries (attached here, read below).
    pub dead_init: Vec<SubPlan>,
    /// A subquery that no SubqueryScan in its parent's plan reads (never
    /// planned or dummy): its range table is not in stock's flat one,
    /// except for the relations (`add_rtes_to_flat_rtable(recursing)`).
    pub dead: bool,
    /// The level's Result stands for its (degenerate) aggregation:
    /// RESULT_TYPE_UPPER, shown as `Replaces: Aggregate`.
    pub degenerate_group: bool,
    /// The query's GROUP BY items as written (before
    /// `remove_useless_groupby_columns`): selfuncs.c examine_simple_variable
    /// takes a subquery's column as unique only if it is the one.
    pub group_keys: usize,
    /// The level's `plan_name` (`choose_plan_name`; `None`: the
    /// statement's own level).
    pub plan_name: Option<String>,
    /// `alternative_plan_name`: the levels sharing one are alternatives
    /// for the same work (an EXISTS and its hashed ANY form, a query and
    /// its MIN/MAX InitPlans); its own plan name otherwise.
    pub alternative: Option<String>,
}

/// A range table entry's names (what ruleutils reads of it).
#[derive(Clone, Debug, PartialEq)]
pub struct RteName {
    /// The alias, else `eref`'s name; `None` for an unnamed join.
    pub refname: Option<String>,
    pub colnames: Vec<String>,
    /// The table of a relation entry, else 0.
    pub relid: storage::Oid,
    /// The WITH query a CTE entry reads.
    pub ctename: Option<String>,
    /// The GROUP entry (never referenced by the plan).
    pub group: bool,
    /// `securityQuals` (they order the scan's Filter).
    pub security_quals: Vec<Expr>,
    /// An inheritance parent with no children left that is scanned itself
    /// (inherit.rs): the index of its unused member entry, where stock's
    /// scan of that member takes its name (else 0).
    pub member: usize,
    /// A sub-partitioned partition (an appendrel parent that is itself a
    /// child): its Append's columns show as its first member's.
    pub mid: bool,
    /// The RTE_RESULT `replace_empty_jointree` added (no FROM).
    pub result: bool,
    /// What pg_overexplain's range table shows of it.
    pub flat: FlatRte,
}

/// A range table entry without its contents (pg_overexplain's
/// `overexplain_range_table`).
#[derive(Clone, Debug, PartialEq)]
pub struct FlatRte {
    /// `rtekind`, as overexplain names it.
    pub kind: &'static str,
    pub inh: bool,
    pub alias: Option<Alias>,
    pub eref: Alias,
    /// A relation's `relkind` (0: not a relation).
    pub relkind: u8,
    /// It has an `RTEPermissionInfo`.
    pub perm: bool,
    pub security_barrier: bool,
    pub jointype: Option<JoinType>,
    pub ordinality: bool,
    /// A CTE reference's name, levels up and self-reference.
    pub cte: Option<(String, u32, bool)>,
}

impl FlatRte {
    fn of(rte: &RangeTblEntry) -> FlatRte {
        let kind = match &rte.kind {
            RteKind::Relation { .. } => "relation",
            RteKind::Subquery(_) => "subquery",
            RteKind::Join { .. } => "join",
            RteKind::Function { .. } => "function",
            RteKind::TableFunc(_) => "tablefunc",
            RteKind::Values { .. } => "values",
            RteKind::Cte { .. } => "cte",
            RteKind::Enr { .. } => "namedtuplestore",
            RteKind::Group { .. } => "group",
        };
        FlatRte {
            kind,
            inh: matches!(rte.kind, RteKind::Relation { inh: true, .. }),
            alias: rte.alias.clone(),
            eref: rte.eref.clone(),
            relkind: match rte.kind {
                RteKind::Relation { relkind, .. } => relkind,
                _ => 0,
            },
            perm: rte.perm.is_some(),
            security_barrier: rte.security_barrier,
            jointype: match &rte.kind {
                RteKind::Join { jointype, .. } => Some(*jointype),
                _ => None,
            },
            ordinality: matches!(
                rte.kind,
                RteKind::Function {
                    ordinality: true,
                    ..
                }
            ),
            cte: match &rte.kind {
                RteKind::Cte {
                    ctename,
                    levelsup,
                    self_reference,
                } => Some((ctename.clone(), *levelsup, *self_reference)),
                _ => None,
            },
        }
    }

    /// The RTE_RESULT of a FROM-less query.
    pub fn result() -> FlatRte {
        FlatRte {
            kind: "result",
            inh: false,
            alias: None,
            eref: Alias {
                aliasname: "*RESULT*".into(),
                colnames: Default::default(),
            },
            relkind: 0,
            perm: false,
            security_barrier: false,
            jointype: None,
            ordinality: false,
            cte: None,
        }
    }
}

impl Level {
    /// The range table entries as EXPLAIN names them.
    pub fn rtes(&self) -> &Vec<RteName> {
        self.rtes.get_or_init(|| {
            let rtable = &self.rtable;
            let mut rtes: Vec<RteName> = rtable.iter().map(RteName::of).collect();
            // (parents of one table are expanded in range table order, so each
            // takes the first member entry an earlier one didn't)
            let mut claimed = BTreeSet::new();
            for (i, r) in rtable.iter().enumerate() {
                if let RteKind::Relation {
                    relid,
                    relkind: b'r',
                    inh: true,
                } = r.kind
                {
                    rtes[i].member = (i + 1..rtable.len())
                        .find(|&j| {
                            !claimed.contains(&j)
                                && matches!(rtable[j].kind, RteKind::Relation { relid: c, inh: false, .. } if c == relid)
                                && rtable[j].alias.is_none()
                                && rtable[j].eref.aliasname == r.eref.aliasname
                        })
                        .map_or(0, |j| {
                            claimed.insert(j);
                            j + 1
                        });
                }
            }
            // replace_empty_jointree: SELECT without FROM reads an RTE_RESULT
            if self.result_rte {
                rtes.push(RteName {
                    refname: None,
                    colnames: Vec::new(),
                    relid: 0,
                    ctename: None,
                    group: false,
                    security_quals: Vec::new(),
                    member: 0,
                    mid: false,
                    result: true,
                    flat: FlatRte::result(),
                });
            }
            rtes
        })
    }
}

impl RteName {
    fn of(rte: &RangeTblEntry) -> RteName {
        RteName {
            refname: match (&rte.alias, &rte.kind) {
                (Some(a), _) => Some(a.aliasname.clone()),
                (None, RteKind::Join { .. }) => None,
                (None, _) => Some(rte.eref.aliasname.clone()),
            },
            // set_relation_column_names: names unique within the entry
            // (make_colname_unique; "" is a dropped column)
            colnames: rte.eref.colnames.iter().fold(Vec::new(), |mut out, n| {
                let mut m = n.clone();
                for i in 1.. {
                    if n.is_empty() || !out.contains(&m) {
                        break;
                    }
                    m = crate::ruleutils::suffixed(n, i);
                }
                out.push(m);
                out
            }),
            relid: match rte.kind {
                RteKind::Relation { relid, .. } => relid,
                _ => 0,
            },
            ctename: match &rte.kind {
                RteKind::Cte { ctename, .. } => Some(ctename.clone()),
                _ => None,
            },
            group: matches!(rte.kind, RteKind::Group { .. }),
            security_quals: rte.security_quals.clone(),
            member: 0,
            mid: matches!(
                rte.kind,
                RteKind::Relation {
                    relkind: b'p',
                    inh: false,
                    ..
                }
            ),
            result: false,
            flat: FlatRte::of(rte),
        }
    }
}

/// How a reference to a WITH item is planned.
#[derive(Clone)]
enum CtePlan {
    /// Copied in as a subquery.
    Inline(Box<Query>),
    /// Read from materialized CTE `id`; a recursive one's self-reference
    /// reads working table `wt`.
    Scan {
        id: usize,
        ncols: usize,
        wt: Option<usize>,
        /// (type, typmod) of each column
        coltypes: Vec<(Oid, i32)>,
        /// A recursive item's working table rows: 10 x the non-recursive
        /// term's, set once that is planned (`set_cte_size_estimates`).
        wt_rows: f64,
        /// Its ORDER BY as pathkeys of a scan of it (range table index 0).
        pathkeys: Vec<indxpath::PathKey>,
    },
}

/// State shared by the planning of all levels (`PlannerGlobal`, plus each
/// level's `plan_params` and WITH items).
struct Glob<'a> {
    cat: &'a CatalogSnapshot,
    /// For cost-based scan choice; `None`: every table is a Seq Scan.
    env: Option<&'a indxpath::Env<'a>>,
    nparams: usize,
    /// Per query level being planned (outermost first): the values its
    /// subqueries need from it, each with its parameter number.
    levels: Vec<Vec<(Expr, usize)>>,
    /// Per query level: its WITH items.
    cte_levels: Vec<Vec<(String, CtePlan)>>,
    ctes: Vec<Option<Plan>>,
    nworktables: usize,
    /// The next query planned is this recursive WITH item's (its working
    /// table).
    recursive: Option<usize>,
    cte_info: Vec<(String, usize)>,
    /// Finished query levels, and per level being planned the WITH
    /// queries it materializes.
    done_levels: Vec<Level>,
    level_ctes: Vec<Vec<usize>>,
    /// `subplanNames`.
    subplan_names: Vec<String>,
    /// The name [`Glob::choose_plan_name`] chose last, for the next
    /// query level planned (its `plan_name`), and per level being
    /// planned its name (`None`: the statement's own level).
    next_plan_name: Option<String>,
    /// The next level's [`Level::alternative`], if not its own name.
    next_alternative: Option<Option<String>>,
    plan_names: Vec<Option<String>>,
    /// The plan name of the set operation leaf planned last: its sorted
    /// variant is the same subquery (`build_setop_child_paths`).
    setop_leaf: Option<String>,
    /// Subplans made so far (orders InitPlans).
    nsubplans: usize,
    /// The level of the MERGE being planned (its subqueries read
    /// `MERGE_ACTION()` from it as a parameter).
    merge_level: Option<usize>,
    /// The MULTIEXPR subplans made so far, by (level, `sub_link_id`,
    /// location): planned once, read by each of the SET columns.
    // ponytail: the location tells apart MERGE actions' numbering (each
    // starts at 1); rule-stored sublinks all have -1.
    multiexpr: HashMap<(usize, usize, i32), SubPlan>,
    /// The finished level's `Planner::upper_needed`, for `plan_query`.
    last_reltarget: HashMap<usize, AttSet>,
    /// The finished level's [`Level::phv_rels`].
    last_phv_rels: BTreeSet<usize>,
    /// The finished level's [`Level::attr_needed`].
    last_attr_needed: AttrNeeded,
    last_join_order: JoinOrder,
    /// The finished level's [`Level::members`].
    last_members: InhMembers,
    last_or_sels: OrSels,
    last_pruned: usize,
    last_pruned_rtis: BTreeSet<usize>,
    /// Per level being planned: its [`Level::dead_init`].
    level_dead: Vec<Vec<SubPlan>>,
    /// Per level being planned: the levels of its subquery RTEs.
    level_subs: Vec<Vec<usize>>,
    /// For the next query planned: run conditions on its window
    /// functions, by output column.
    run_conds: Vec<(usize, wincond::RunCond)>,
    /// The next query planned is an EXISTS subquery: it needs one row
    /// (make_subplan `tuple_fraction = 1.0`).
    exists: bool,
    /// The next query planned may plan for this LIMIT's rows (a UNION ALL
    /// leaf under a LIMIT: set_subquery_pathlist's `tuple_fraction`).
    limit_hint: Option<cost::LimitArgs>,
    /// The next query planned is a joined subquery's sorted path: it
    /// sorts on its DISTINCT or (remaining) GROUP BY keys, left here.
    sort_by_group: bool,
    sorted_by: Vec<SortGroupClause>,
    /// `parallelModeOK` ([`parallel::mode_ok`]).
    parallel_ok: bool,
    /// Every (level, parameter) [`Glob::param_for`] handed out, in order.
    param_log: Vec<(usize, usize)>,
    /// [`Planned::cte_params`].
    cte_params: Vec<Vec<usize>>,
    /// The PlaceHolderVar outputs of the levels' RESULT entries with
    /// sublinks ([`convert_level_sublinks`]): (level, rti, attno,
    /// expression, the copies converted so far).
    phv_cols: Vec<(usize, usize, i16, Expr, Vec<Expr>)>,
}

impl Glob<'_> {
    fn level(&self) -> usize {
        self.levels.len() - 1
    }

    /// The parameter carrying `e` from the query `up` levels out
    /// (`replace_outer_var` / `replace_outer_agg`).
    fn param_for(&mut self, up: u32, e: Expr) -> Expr {
        let lvl = self.level() - up as usize;
        let id = match self.levels[lvl].iter().find(|(x, _)| *x == e) {
            Some((_, id)) => *id,
            None => {
                let id = self.nparams;
                self.nparams += 1;
                self.levels[lvl].push((e.clone(), id));
                id
            }
        };
        self.param_log.push((lvl, id));
        Expr::Param(Param {
            paramkind: ParamKind::Exec,
            paramid: id,
            paramtype: e.typ(),
            paramtypmod: e.typmod(),
            paramcollid: e.collation(),
            location: Loc(-1),
        })
    }

    /// `choose_plan_name` (planner.c).
    fn choose_plan_name(&mut self, name: &str, always_number: bool) -> String {
        let mut chosen = name.to_string();
        let mut n = 0;
        while always_number && n == 0 || self.subplan_names.contains(&chosen) {
            n += 1;
            chosen = format!("{name}_{n}");
        }
        self.subplan_names.push(chosen.clone());
        self.next_plan_name = Some(chosen.clone());
        chosen
    }

    /// The `plan_name` of the query level being planned (`None`: the
    /// statement's own).
    pub(crate) fn plan_name(&self) -> Option<&str> {
        self.plan_names.last()?.as_deref()
    }

    fn new_param(&mut self) -> usize {
        self.nparams += 1;
        self.nparams - 1
    }

    fn cte(&self, up: u32, name: &str) -> Result<&CtePlan> {
        self.cte_levels[self.level() - up as usize]
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, c)| c)
            .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "could not find CTE \"%s\"", name))
    }
}

/// Plan an analyzed statement with sequential scans only.
pub fn plan(cat: &CatalogSnapshot, q: &Query) -> Result<Planned> {
    plan_with(cat, q, None)
}

/// Plan an analyzed statement; with `env`, scans of tables with indexes
/// are chosen by cost (`indxpath`).
pub fn plan_with(
    cat: &CatalogSnapshot,
    q: &Query,
    env: Option<&indxpath::Env<'_>>,
) -> Result<Planned> {
    plan_cow(cat, Cow::Borrowed(q), env)
}

/// [`plan_with`] of a query nothing needs after planning: the planner
/// works on it instead of a copy.
pub fn plan_owned(
    cat: &CatalogSnapshot,
    q: Query,
    env: Option<&indxpath::Env<'_>>,
) -> Result<Planned> {
    plan_cow(cat, Cow::Owned(q), env)
}

fn plan_cow(
    cat: &CatalogSnapshot,
    q: Cow<'_, Query>,
    env: Option<&indxpath::Env<'_>>,
) -> Result<Planned> {
    let env = env.map(|e| indxpath::Env {
        expr_stats_denied: expr_stats_denied(cat, &q, e),
        ..e.clone()
    });
    let mut planned = plan_inner(cat, q, env.as_ref())?;
    // matches src/backend/optimizer/util/plancat.c get_relation_info:
    // temporary and unlogged relations are inaccessible during recovery
    // ponytail: checked on the planned levels' range tables, so a member
    // partition pruning removed (not all of a table's) still counts
    if env.as_ref().is_some_and(|e| e.cluster.in_recovery()) {
        let rels = (planned.levels.iter()).flat_map(|l| {
            (l.rtes().iter().enumerate())
                .filter(|(i, _)| !l.pruned_rtis.contains(&(i + 1)))
                .map(|(_, r)| r.relid)
        });
        for relid in rels {
            if cat.rel(relid).is_some_and(|r| r.relpersistence != b'p') {
                return Err(errors::error!(
                    errors::sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot access temporary or unlogged relations during recovery"
                ));
            }
        }
    }
    planned.expr_stats_denied = env.map_or(Vec::new(), |e| e.expr_stats_denied);
    Ok(planned)
}

/// The tables of `q` whose expression index statistics its user may not
/// use: no table-wide SELECT for the user checking it (matches
/// selfuncs.c all_rows_selectable with no columns).
// Inheritance children are checked on their parent (the descendants of a
// denied table are denied too).
// ponytail: by table, not range table entry (a child also named on its
// own is denied with its parent); no securityQuals test.
fn expr_stats_denied(cat: &CatalogSnapshot, q: &Query, env: &indxpath::Env) -> Vec<Oid> {
    if env.role == 0 || env.superuser {
        return Vec::new();
    }
    let mut out = Vec::new();
    for r in crate::aclchk::perms_of(q).rels {
        let user = if r.check_as == 0 {
            env.role
        } else {
            r.check_as
        };
        let ok = cat.is_superuser(user)
            || cat.pg_class_aclmask(r.relid, user, catalog::ACL_SELECT, catalog::MaskHow::All)
                == catalog::ACL_SELECT;
        if !ok {
            for c in cat.find_all_inheritors(r.relid) {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
    }
    out
}

fn plan_inner<'a>(
    cat: &'a CatalogSnapshot,
    q: Cow<'_, Query>,
    env: Option<&'a indxpath::Env<'a>>,
) -> Result<Planned> {
    let mut g = Glob {
        cat,
        env,
        nparams: 0,
        levels: Vec::new(),
        cte_levels: Vec::new(),
        ctes: Vec::new(),
        nworktables: 0,
        recursive: None,
        cte_info: Vec::new(),
        done_levels: Vec::new(),
        level_ctes: Vec::new(),
        subplan_names: Vec::new(),
        next_plan_name: None,
        next_alternative: None,
        plan_names: Vec::new(),
        setop_leaf: None,
        nsubplans: 0,
        merge_level: None,
        multiexpr: HashMap::default(),
        last_reltarget: HashMap::default(),
        last_attr_needed: HashMap::default(),
        last_join_order: JoinOrder::default(),
        last_members: HashMap::default(),
        last_or_sels: Vec::new(),
        last_pruned: 0,
        last_pruned_rtis: BTreeSet::new(),
        last_phv_rels: BTreeSet::new(),
        level_dead: Vec::new(),
        level_subs: Vec::new(),
        run_conds: Vec::new(),
        exists: false,
        // (a cursor's fraction, as a LIMIT of that fraction of the rows)
        limit_hint: env
            .filter(|e| e.tuple_fraction > 0.0)
            .map(|e| (None, Some(Some(e.tuple_fraction)))),
        sort_by_group: false,
        sorted_by: Vec::new(),
        parallel_ok: parallel::mode_ok(cat, env, &q),
        param_log: Vec::new(),
        cte_params: Vec::new(),
        phv_cols: Vec::new(),
    };
    let (plan, _) = plan_query(&mut g, q)?;
    let plan = parallel::debug_gather(cat, env, g.parallel_ok, plan);
    Ok(Planned {
        plan,
        nparams: g.nparams,
        ctes: g
            .ctes
            .into_iter()
            .map(|c| c.expect("planned CTE"))
            .collect(),
        nworktables: g.nworktables,
        cte_info: g.cte_info,
        cte_params: g.cte_params,
        levels: g.done_levels,
        expr_stats_denied: Vec::new(),
    })
}

/// The query levels of the SubqueryScans in `p`'s level.
fn live_levels(p: &Plan, out: &mut BTreeSet<usize>) {
    if let Plan::SubqueryScan { level: Some(l), .. } = p {
        out.insert(*l);
    }
    for c in crate::explain::same_level_children(p) {
        live_levels(c, out);
    }
}

/// `create_degenerate_grouping_paths` applies (is_degenerate_grouping):
/// HAVING or only empty grouping sets (`GROUP BY ()`) without GROUP BY
/// items or aggregates (the query level's Result replaces the
/// aggregation, one per grouping set).
fn degenerate_grouping(q: &Query) -> bool {
    degenerate_sets(q).is_some()
}

/// The row count of a degenerate grouping ([`degenerate_grouping`]): its
/// grouping sets' (1 without).
fn degenerate_sets(q: &Query) -> Option<usize> {
    if !q.has_aggs && q.grouping_sets.is_empty() {
        return None;
    }
    let mut has_agg = false;
    for e in q.target_list.iter().map(|t| &t.expr).chain(&q.having_qual) {
        walk_expr(e, 0, &mut |n, _| {
            has_agg |= matches!(n, Expr::Aggref(_));
            !has_agg
        });
    }
    // (preprocess_grouping_sets: the expanded sets; ponytail: up to 4096)
    let empty_sets = match q.grouping_sets.is_empty() {
        true => None,
        false => {
            crate::analyze::expand_grouping_sets(&q.grouping_sets, q.group_distinct, Some(4096))
                .filter(|s| s.iter().all(|s| s.is_empty()))
                .map(|s| s.len())
        }
    };
    ((q.has_aggs || empty_sets.is_some())
        && !has_agg
        && q.group_clause.is_empty()
        && (q.grouping_sets.is_empty() || empty_sets.is_some()))
    .then_some(empty_sets.unwrap_or(1))
}

/// Plan `q` as a new query level: its plan and its index in
/// [`Planned::levels`].
fn plan_query(g: &mut Glob, q: Cow<'_, Query>) -> Result<(Plan, usize)> {
    errors::check_stack_depth()?;
    g.levels.push(Vec::new());
    g.cte_levels.push(Vec::new());
    g.level_ctes.push(Vec::new());
    g.level_dead.push(Vec::new());
    g.level_subs.push(Vec::new());
    let plan_name = g.next_plan_name.take();
    let alternative = g
        .next_alternative
        .take()
        .unwrap_or_else(|| plan_name.clone());
    g.plan_names.push(plan_name.clone());
    // (of the unplanned query: plan_level takes it)
    // replace_empty_jointree: SELECT without FROM reads an RTE_RESULT
    let result_rte = q.command_type == CmdType::Select
        && q.set_operations.is_none()
        && q.jointree.fromlist.is_empty();
    let degenerate_group = degenerate_grouping(&q);
    let group_keys = q.group_clause.len();
    let grouping_sets = !q.grouping_sets.is_empty();
    let r = plan_level(g, q);
    g.plan_names.pop();
    let dead_init = g.level_dead.pop().unwrap_or_default();
    let subs = g.level_subs.pop().unwrap_or_default();
    g.cte_levels.pop();
    g.levels.pop();
    let ctes = g.level_ctes.pop().unwrap_or_default();
    let (plan, rtable) = r?;
    // the subqueries the final plan no longer reads
    let mut live = BTreeSet::new();
    live_levels(&plan, &mut live);
    for l in subs {
        if !live.contains(&l) {
            g.done_levels[l].dead = true;
        }
    }
    let reltarget = std::mem::take(&mut g.last_reltarget);
    let phv_rels = std::mem::take(&mut g.last_phv_rels);
    let attr_needed = std::mem::take(&mut g.last_attr_needed);
    let join_order = std::mem::take(&mut g.last_join_order);
    let members = std::mem::take(&mut g.last_members);
    let or_sels = std::mem::take(&mut g.last_or_sels);
    let pruned = std::mem::take(&mut g.last_pruned);
    let pruned_rtis = std::mem::take(&mut g.last_pruned_rtis);
    let foreign =
        (rtable.iter()).any(|r| matches!(r.kind, RteKind::Relation { relkind: b'f', .. }));
    g.done_levels.push(Level {
        rtable,
        result_rte,
        rtes: Default::default(),
        ctes,
        reltarget,
        attr_needed,
        join_order,
        phv_rels,
        dead_init,
        dead: false,
        degenerate_group,
        group_keys,
        grouping_sets,
        members,
        or_sels,
        pruned,
        pruned_rtis,
        plan_name,
        alternative,
    });
    let level = g.done_levels.len() - 1;
    let mut plan = plan;
    // (only SubPlans have alternatives; a foreign scan's estimate asks its
    // wrapper, whose errors, e.g. a missing user mapping, are planning's)
    if (g.nsubplans > 0 || foreign)
        && let Some(est) = glob_estimator(g)
    {
        choose_alternatives(&est, &mut plan, level);
    }
    if g.env.is_none_or(|e| e.enable.async_append) {
        crate::fdw::mark_async_append(g.cat, &mut plan);
    }
    crate::fdw::name_columns(&g.done_levels[level].rtable, &mut plan);
    Ok((plan, level))
}

/// setrefs.c `fix_alternative_subplan`: each EXISTS SubPlan with a
/// hashed ANY alternative becomes the cheaper one for the number of
/// times its node evaluates it (twice the node's rows in a qual, its
/// rows in a target list; `NUM_EXEC_QUAL`, `NUM_EXEC_TLIST`), the
/// alternative on a tie. ponytail: scans, joins and projections only
/// (elsewhere the EXISTS form runs).
fn choose_alternatives(est: &crate::explain::Estimator, p: &mut Plan, level: usize) {
    fn pick(e: &mut Expr, num_exec: f64) {
        if let Expr::SubPlan(sp) = e
            && let Some(alt) = sp.alt.take()
        {
            let cost = |s: &SubPlan| s.cost.startup + num_exec * s.cost.per_tuple;
            // (fewer disabled nodes wins first)
            if (alt.disabled, cost(&alt)) <= (sp.disabled, cost(sp)) {
                *sp = alt;
            }
        }
        for c in e.children_mut() {
            pick(c, num_exec);
        }
    }
    let rows = est.est(p, level).rows;
    // an index scan's conditions run once per scan (fix_scan_list's
    // num_exec 1); its recheck copy (`recheckqual`, `indexqualorig`) is
    // a qual, the choice EXPLAIN lists the node's SubPlan by: kept as the
    // other's `alt` when it differs
    if let Plan::IndexScan { index, .. } = p {
        fn pick_index(e: &mut Expr, num_exec: f64) {
            if let Expr::SubPlan(sp) = e
                && let Some(alt) = sp.alt.take()
            {
                let cost =
                    |s: &SubPlan, n: f64| (s.disabled, s.cost.startup + n * s.cost.per_tuple);
                let (once, recheck) = (
                    cost(&alt, 1.0) <= cost(sp, 1.0),
                    cost(&alt, num_exec) <= cost(sp, num_exec),
                );
                let other = if once {
                    std::mem::replace(&mut **sp, *alt)
                } else {
                    *alt
                };
                if once != recheck {
                    sp.alt = Some(Box::new(other));
                }
            }
            for c in e.children_mut() {
                pick_index(c, num_exec);
            }
        }
        for (_, e) in &mut index.quals {
            pick_index(e, rows * 2.0);
        }
    }
    // setrefs.c ModifyTable: check options with num_exec 1 (fix_scan_list),
    // ON CONFLICT's WHERE as a qual (fix_join_expr, NUM_EXEC_QUAL)
    if let Plan::ModifyTable {
        wcos, on_conflict, ..
    } = p
    {
        for e in wcos.iter_mut().filter_map(|w| w.qual.as_mut()) {
            pick(e, 1.0);
        }
        if let Some(e) = on_conflict.as_mut().and_then(|oc| oc.where_clause.as_mut()) {
            pick(e, rows * 2.0);
        }
    }
    // run-time pruning steps run once per (re)scan (register_partpruneinfo)
    if let Plan::Append { prune, .. } = p {
        for e in prune.iter_mut().flat_map(|pr| &mut pr.quals) {
            pick(e, 1.0);
        }
    }
    let (quals, tlists, kids): (Vec<&mut Vec<Expr>>, Vec<&mut Vec<Expr>>, Vec<&mut Plan>) = match p
    {
        Plan::SeqScan { qual, .. }
        | Plan::IndexScan { qual, .. }
        | Plan::BitmapHeapScan { qual, .. }
        | Plan::TidScan { qual, .. }
        | Plan::ValuesScan { qual, .. }
        | Plan::CteScan { qual, .. } => (vec![qual], vec![], vec![]),
        Plan::SubqueryScan { qual, .. } => (vec![qual], vec![], vec![]),
        Plan::FunctionScan { qual, child, .. } | Plan::TableFuncScan { qual, child, .. } => (
            vec![qual],
            vec![],
            child.iter_mut().map(|c| &mut **c).collect(),
        ),
        Plan::NestLoop {
            joinqual,
            qual,
            outer,
            inner,
            ..
        }
        | Plan::HashJoin {
            joinqual,
            qual,
            outer,
            inner,
            ..
        }
        | Plan::MergeJoin {
            joinqual,
            qual,
            outer,
            inner,
            ..
        } => (
            vec![joinqual, qual],
            vec![],
            vec![&mut **outer, &mut **inner],
        ),
        Plan::Result { tlist, qual, child } => (
            vec![qual],
            vec![tlist],
            child.iter_mut().map(|c| &mut **c).collect(),
        ),
        Plan::Project { tlist, child, .. } => (vec![], vec![tlist], vec![&mut **child]),
        Plan::Hash { child, .. }
        | Plan::Material { child, .. }
        | Plan::Memoize { child, .. }
        | Plan::Unique { child, .. }
        | Plan::Sort { child, .. }
        | Plan::Limit { child, .. }
        | Plan::LockRows { child, .. }
        | Plan::Agg { child, .. }
        | Plan::Gather { child, .. }
        | Plan::WindowAgg { child, .. } => (vec![], vec![], vec![&mut **child]),
        Plan::Append { children, .. } => (vec![], vec![], children.iter_mut().collect()),
        Plan::ModifyTable { child, .. } => (vec![], vec![], vec![&mut **child]),
        Plan::SetOp { left, right, .. } => (vec![], vec![], vec![&mut **left, &mut **right]),
        Plan::RecursiveUnion { nonrec, rec, .. } => {
            (vec![], vec![], vec![&mut **nonrec, &mut **rec])
        }
        Plan::ProjectSet { qual, child, .. } => (
            vec![qual],
            vec![],
            child.iter_mut().map(|c| &mut **c).collect(),
        ),
        _ => (vec![], vec![], vec![]),
    };
    for e in quals.into_iter().flatten() {
        pick(e, rows * 2.0);
    }
    for e in tlists.into_iter().flatten() {
        pick(e, rows);
    }
    for k in kids {
        choose_alternatives(est, k, level);
    }
}

/// A planned subquery: its plan, `plan_params` and level index.
type Child = (Plan, Vec<(Expr, usize)>, usize);

/// Plan `q` one level below the current one: its plan, the values it
/// needs from the current level (its `plan_params`) and its level index.
fn plan_child(g: &mut Glob, q: &Query) -> Result<Child> {
    let cur = g.level();
    let saved = std::mem::take(&mut g.levels[cur]);
    let r = plan_query(g, Cow::Borrowed(q));
    let pp = std::mem::replace(&mut g.levels[cur], saved);
    let (p, level) = r?;
    Ok((p, pp, level))
}

/// `contain_volatile_functions` over a whole query tree.
fn has_volatile(cat: &CatalogSnapshot, q: &Query) -> bool {
    let mut found = false;
    walk_query(q, 0, &mut |e, _| {
        let f = match e {
            Expr::Func(f) => f.funcid,
            Expr::Op(o) => o.opfuncid,
            _ => 0,
        };
        if f != 0 && cat.proc(f).is_some_and(|p| p.provolatile == b'v') {
            found = true;
        }
        !found
    });
    found
}

// matches src/backend/optimizer/plan/subselect.c contain_dml: not a plain
// SELECT, or has row marks (FOR UPDATE/SHARE), anywhere inside.
fn contain_dml(q: &Query) -> bool {
    if q.command_type != CmdType::Select || !q.row_marks.is_empty() {
        return true;
    }
    let mut found = q
        .rtable
        .iter()
        .any(|r| matches!(&r.kind, RteKind::Subquery(sq) if contain_dml(sq)))
        || q.cte_list.iter().any(|c| contain_dml(&c.query));
    for e in q.exprs() {
        walk_expr(e, 0, &mut |e, _| {
            if let Expr::SubLink(s) = e
                && contain_dml(&s.subselect)
            {
                found = true;
            }
            !found
        });
    }
    found
}

/// SS_process_ctes's test for copying a WITH item into its references.
fn cte_inlinable(cat: &CatalogSnapshot, cte: &CommonTableExpr) -> bool {
    (cte.materialized == CteMaterialize::Never
        || (cte.materialized == CteMaterialize::Default && cte.refcount == 1))
        && !cte.recursive
        && !contain_dml(&cte.query)
        && (cte.refcount <= 1 || !outer_selfref(&cte.query, 1))
        && !has_volatile(cat, &cte.query)
}

/// `contain_outer_selfref`: `q` (`depth` levels below the WITH item's
/// query, counting it) reads a recursive WITH query's working table from
/// outside it.
fn outer_selfref(q: &Query, depth: u32) -> bool {
    let mut found = q.rtable.iter().any(|r| match &r.kind {
        RteKind::Cte {
            self_reference: true,
            levelsup,
            ..
        } => *levelsup >= depth,
        RteKind::Subquery(sq) => outer_selfref(sq, depth + 1),
        _ => false,
    }) || q
        .cte_list
        .iter()
        .any(|c| outer_selfref(&c.query, depth + 1));
    for e in q.exprs() {
        // (a sublink's own sublinks: in the recursion)
        walk_expr(e, 0, &mut |e, d| {
            if let Expr::SubLink(s) = e
                && d == 0
                && outer_selfref(&s.subselect, depth + 1)
            {
                found = true;
            }
            !found
        });
    }
    found
}

/// The query's WITH items: inlined, or planned once (SS_process_ctes).
fn plan_ctes(g: &mut Glob, q: &Query) -> Result<()> {
    let cur = g.level();
    for cte in &q.cte_list {
        // a data-modifying item runs once to completion, used or not
        let dml = cte.query.command_type != CmdType::Select;
        if cte.refcount == 0 && !cte.recursive && !dml {
            continue;
        }
        if cte_inlinable(g.cat, cte) {
            g.cte_levels[cur].push((
                cte.ctename.clone(),
                CtePlan::Inline(Box::new(cte.query.clone())),
            ));
            continue;
        }
        let id = g.ctes.len();
        g.ctes.push(None);
        g.cte_params.push(Vec::new());
        // (by id: the WITH items planned inside this one come after it)
        g.cte_info.push((String::new(), 0));
        let wt = cte.recursive.then(|| {
            g.nworktables += 1;
            g.nworktables - 1
        });
        g.cte_levels[cur].push((
            cte.ctename.clone(),
            CtePlan::Scan {
                id,
                ncols: cte.coltypes.len(),
                wt,
                coltypes: (cte.coltypes.iter().copied())
                    .zip(cte.coltypmods.iter().copied())
                    .collect(),
                wt_rows: 10.0,
                pathkeys: query_pathkeys(g.cat, 0, &cte.query),
            },
        ));
        g.recursive = wt;
        let name = g.choose_plan_name(&cte.ctename, false);
        let logged = g.param_log.len();
        let (p, _, level) = plan_child(g, &cte.query)?;
        g.ctes[id] = Some(p);
        // the parameters of levels outside the item's own
        let mut ext: Vec<usize> = (g.param_log[logged..].iter())
            .filter(|&&(l, _)| l <= cur)
            .map(|&(_, p)| p)
            .collect();
        ext.sort_unstable();
        ext.dedup();
        g.cte_params[id] = ext;
        g.cte_info[id] = (name, level);
        g.level_ctes[cur].push(id);
    }
    Ok(())
}

/// `convert_subquery_pathkeys`: query `sub`'s ORDER BY as pathkeys on
/// its output columns (scan `rti`).
fn query_pathkeys(cat: &CatalogSnapshot, rti: usize, sub: &Query) -> Vec<indxpath::PathKey> {
    let mut out = Vec::new();
    for sc in &sub.sort_clause {
        let tle = &sub.target_list[sort_group_col(&sub.target_list, sc)];
        let Some((family, _, strategy)) = crate::analyze::ordering_op_properties(cat, sc.sortop)
        else {
            break;
        };
        if tle.resjunk {
            break;
        }
        let e = &tle.expr;
        out.push(indxpath::PathKey {
            expr: crate::analyze::var(rti, tle.resno, e.typ(), e.typmod(), e.collation()),
            opfamily: family,
            collation: e.collation(),
            reverse: strategy == indxpath::BT_GT,
            nulls_first: sc.nulls_first,
        });
    }
    out
}

/// `preprocess_groupclause`: GROUP BY items in ORDER BY's order where
/// that is a prefix, so the grouping sort serves the ORDER BY too.
fn preprocess_groupclause(q: &Query) -> Vec<SortGroupClause> {
    let mut out: Vec<SortGroupClause> = Vec::new();
    for sc in &q.sort_clause {
        match q.group_clause.iter().find(|gc| *gc == sc) {
            Some(gc) => out.push(gc.clone()),
            None => break,
        }
    }
    if out.is_empty() {
        return q.group_clause.clone();
    }
    for gc in &q.group_clause {
        if out.contains(gc) {
            continue;
        }
        if gc.sortop == 0 {
            return q.group_clause.clone();
        }
        out.push(gc.clone());
    }
    out
}

/// clauses.c `simplify_aggref` with int8.c `int8inc_support`: count(x) of
/// a never-NULL `x` (a constant, or a NOT NULL column no outer join
/// nulls) becomes count(*).
fn simplify_count(cat: &CatalogSnapshot, q: &Query, nulls: &BTreeSet<usize>, e: &mut Expr) {
    const F_COUNT_ANY: Oid = 2147;
    const F_COUNT_: Oid = 2803;
    for c in e.children_mut() {
        simplify_count(cat, q, nulls, c);
    }
    let Expr::Aggref(a) = e else {
        return;
    };
    if a.aggfnoid != F_COUNT_ANY
        || a.args.len() != 1
        || !a.aggdistinct.is_empty()
        || !a.aggorder.is_empty()
        || a.agglevelsup != 0
    {
        return;
    }
    let nonnull = match &a.args[0].expr {
        Expr::Const(c) => c.value.is_some(),
        Expr::Var(v) => {
            v.varlevelsup == 0
                && v.varattno > 0
                && !nulls.contains(&v.varno)
                && matches!(q.rte(v.varno).kind, RteKind::Relation { relid, .. }
                    if cat.attribute(relid, v.varattno).is_some_and(|at| cat.att_not_null_valid(at)))
        }
        _ => false,
    };
    if nonnull {
        a.aggfnoid = F_COUNT_;
        a.aggargtypes = Vec::new();
        a.args = Vec::new();
        a.aggstar = true;
        a.location = Loc(-1);
    }
}

/// initsplan.c `remove_useless_groupby_columns`: drop the GROUP BY columns
/// of a table that some of its other GROUP BY columns are a unique key of
/// (a unique, immediate, non-partial index on NOT NULL columns, or NULLS
/// NOT DISTINCT outside an outer join's nullable side); the index with the
/// fewest columns wins.
fn remove_useless_groupby_columns(cat: &CatalogSnapshot, q: &mut Query) {
    if q.group_clause.len() < 2 {
        return;
    }
    // per table: its GROUP BY Vars (attno, eqop, collation)
    let mut cols: HashMap<usize, Vec<(i16, Oid, Oid)>> = HashMap::default();
    for sc in &q.group_clause {
        if let Expr::Var(v) = &q.target_list[sort_group_col(&q.target_list, sc)].expr
            && v.varlevelsup == 0
        {
            cols.entry(v.varno)
                .or_default()
                .push((v.varattno, sc.eqop, v.varcollid));
        }
    }
    let mut nulls = BTreeSet::new();
    for n in &q.jointree.fromlist {
        nullable(n, &mut nulls);
    }
    let mut surplus: HashSet<(usize, i16)> = HashSet::default();
    for (&rti, gcols) in &cols {
        let attnos: BTreeSet<i16> = gcols.iter().map(|c| c.0).collect();
        if attnos.len() < 2 {
            continue;
        }
        let RteKind::Relation { relid, relkind, .. } = q.rte(rti).kind else {
            continue;
        };
        // an inheritance child may repeat a key; a partition can't
        if relkind != b'p' && is_inh_parent(cat, &q.rte(rti).kind) {
            continue;
        }
        let mut best: Option<BTreeSet<i16>> = None;
        for ind in cat.indexes_of(relid) {
            if !ind.indisunique
                || !ind.indimmediate
                || ind.indpred.is_some()
                || ind.indexprs.is_some()
            {
                continue;
            }
            let mut keys = BTreeSet::new();
            let ok = (0..ind.indnkeyatts as usize).all(|i| {
                let attno = ind.indkey[i];
                let notnull = cat
                    .attribute(relid, attno)
                    .is_some_and(|a| cat.att_not_null_valid(a));
                if (!ind.indnullsnotdistinct || nulls.contains(&rti)) && !notnull {
                    return false;
                }
                let Some(family) = ind.indclass.get(i).and_then(|oc| cat.opclass(*oc)) else {
                    return false;
                };
                let coll = ind.indcollation.get(i).copied().unwrap_or(0);
                keys.insert(attno);
                gcols.iter().any(|&(a, eqop, c)| {
                    a == attno
                        && analyzejoins::merge_family(cat, eqop, family.opcfamily)
                        && analyzejoins::collations_agree(cat, coll, c)
                })
            });
            // a proper subset of the GROUP BY columns
            if ok
                && keys.len() < attnos.len()
                && keys.is_subset(&attnos)
                && best.as_ref().is_none_or(|b| keys.len() < b.len())
            {
                best = Some(keys);
            }
        }
        if let Some(b) = best {
            surplus.extend(attnos.difference(&b).map(|&a| (rti, a)));
        }
    }
    if surplus.is_empty() {
        return;
    }
    let tlist = &q.target_list;
    q.group_clause
        .retain(|sc| match &tlist[sort_group_col(tlist, sc)].expr {
            Expr::Var(v) => v.varlevelsup > 0 || !surplus.contains(&(v.varno, v.varattno)),
            _ => true,
        });
}

/// `find_having_conflicts` (planner.c): the HAVING conjuncts that tell
/// apart values GROUP BY treats as equal (another collation or equality),
/// flattened. Before `flatten_group_vars`, while GROUP Vars carry the
/// grouping collation.
fn having_conflicts(cat: &CatalogSnapshot, q: &Query) -> Vec<Expr> {
    let (Some(h), Some((rti, _))) = (&q.having_qual, q.group_rte()) else {
        return Vec::new();
    };
    // group_var_eqop: GROUP Var attno counts the GROUP BY items in the
    // target list
    let eqops: Vec<Oid> = (q.group_clause.iter())
        .filter(|g| (q.target_list.iter()).any(|t| t.ressortgroupref == g.tle_sort_group_ref))
        .map(|g| g.eqop)
        .collect();
    let eqop_of = |v: &Var| match v.varno == rti && v.varlevelsup == 0 && v.varattno > 0 {
        true => eqops.get(v.varattno as usize - 1).copied().unwrap_or(0),
        false => 0,
    };
    let mut cs = Vec::new();
    conjuncts(h.clone(), &mut cs);
    cs.into_iter()
        .filter(|c| wincond::grouping_conflict(cat, c, &eqop_of))
        .map(|mut c| {
            q.flatten_group_expr(&mut c);
            c
        })
        .collect()
}

/// `flatten_group_exprs`, then `subquery_planner`'s HAVING clauses
/// without aggregates, volatile functions, subqueries or grouping
/// conflicts are WHERE clauses (also kept in HAVING if there is no GROUP
/// BY).
fn having_to_where(cat: &CatalogSnapshot, q: &mut Query) {
    let conflicts = having_conflicts(cat, q);
    q.flatten_group_vars();
    fn keep(cat: &CatalogSnapshot, e: &Expr) -> bool {
        let volatile = |f: storage::Oid| cat.proc(f).is_some_and(|p| p.provolatile == b'v');
        match e {
            Expr::Aggref(_) | Expr::GroupingFunc(_) | Expr::SubLink(_) | Expr::SubPlan(_) => {
                return true;
            }
            Expr::Func(f) if volatile(f.funcid) => return true,
            Expr::Op(o) if volatile(o.opfuncid) => return true,
            _ => {}
        }
        e.children().into_iter().any(|c| keep(cat, c))
    }
    let Some(h) = q.having_qual.take() else {
        return;
    };
    // root->hasHavingQual: HAVING makes the query aggregated even if the
    // clause later folds away (grouping_planner)
    if q.group_clause.is_empty() && q.grouping_sets.is_empty() {
        q.has_aggs = true;
    }
    let mut cs = Vec::new();
    conjuncts(h, &mut cs);
    // With grouping sets, a clause over a column some set nulls needs the
    // nulled values (a nullable group RTE Var upstream).
    let sets = crate::analyze::expand_grouping_sets(&q.grouping_sets, q.group_distinct, None)
        .unwrap_or_default();
    let groups: Vec<&Expr> = (q.group_clause.iter())
        .filter(|g| sets.iter().any(|s| !s.contains(&g.tle_sort_group_ref)))
        .map(|g| &q.target_list[sort_group_col(&q.target_list, g)].expr)
        .collect();
    let grouped = |e: &Expr| {
        let mut found = false;
        walk_expr(e, 0, &mut |n, d| {
            found |= d == 0 && groups.contains(&n);
            !found
        });
        found
    };
    let (stay, moved): (Vec<Expr>, Vec<Expr>) = cs
        .into_iter()
        .partition(|c| keep(cat, c) || grouped(c) || conflicts.contains(c));
    let and = |mut v: Vec<Expr>| match v.len() {
        0 => None,
        1 => v.pop(),
        _ => Some(Expr::Bool(BoolExpr {
            boolop: BoolExprType::And,
            args: v,
            location: Loc(-1),
        })),
    };
    let mut having = stay;
    // An empty grouping set (or no GROUP BY) still needs the clause.
    let empty_set = sets.first().is_some_and(Vec::is_empty);
    if q.group_clause.is_empty() || empty_set {
        having.extend(moved.iter().cloned());
    }
    if !moved.is_empty() {
        let mut w = Vec::new();
        if let Some(old) = q.jointree.quals.take() {
            conjuncts(old, &mut w);
        }
        w.extend(moved);
        q.jointree.quals = and(w);
    }
    q.having_qual = and(having);
}

/// A foreign scan or join a grouping can be pushed onto.
fn is_foreign_leaf(p: &Plan) -> bool {
    match p {
        Plan::SeqScan { fdw: Some(f), .. } => f.operation.is_none(),
        Plan::ForeignRel { tlist, .. } => tlist.is_empty(),
        _ => false,
    }
}

/// Replace references to outer query levels in `e` by parameters (not
/// inside sublink subqueries: those are planned on their own).
fn replace_correlation(g: &mut Glob, e: &mut Expr) {
    match e {
        Expr::Var(v) if v.varlevelsup > 0 => {
            let up = v.varlevelsup;
            let mut v = v.clone();
            v.varlevelsup = 0;
            *e = g.param_for(up, Expr::Var(v));
            return;
        }
        // an outer table's whole row is one Param (stock's whole-row Var),
        // so the outer scan's dropped columns' values are in it
        Expr::Row(r) if r.table_whole_row().is_some_and(|v| v.varlevelsup > 0) => {
            let up = r.table_whole_row().unwrap().varlevelsup;
            let mut r = e.clone();
            adjust_levels(&mut r, -(up as i32), 0);
            *e = g.param_for(up, r);
            return;
        }
        Expr::Aggref(a) if a.agglevelsup > 0 => {
            let up = a.agglevelsup;
            let mut a = Expr::Aggref(a.clone());
            adjust_levels(&mut a, -(up as i32), 0);
            *e = g.param_for(up, a);
            return;
        }
        // replace_outer_grouping
        Expr::GroupingFunc(f) if f.agglevelsup > 0 => {
            let up = f.agglevelsup;
            let mut f = Expr::GroupingFunc(f.clone());
            adjust_levels(&mut f, -(up as i32), 0);
            *e = g.param_for(up, f);
            return;
        }
        Expr::SubLink(s) => {
            if let Some(t) = &mut s.testexpr {
                replace_correlation(g, t);
            }
            return;
        }
        // replace_outer_returning: the OLD/NEW row's existence is known
        // at the level of the RETURNING list
        Expr::Returning(r) if r.retlevelsup > 0 => {
            let up = r.retlevelsup;
            let mut r = e.clone();
            adjust_levels(&mut r, -(up as i32), 0);
            *e = g.param_for(up, r);
            return;
        }
        // replace_outer_merge_support
        Expr::MergeSupportFunc(_) if g.merge_level.is_some_and(|l| l < g.level()) => {
            let up = g.level() - g.merge_level.unwrap();
            *e = g.param_for(up as u32, e.clone());
            return;
        }
        _ => {}
    }
    for c in e.children_mut() {
        replace_correlation(g, c);
    }
}

/// The level's sublinks become SubPlans (`preprocess_expression`'s
/// `SS_process_sublinks`, the target list as one expression).
///
/// Under grouping sets a FROM-less subquery kept in FROM is stock's
/// RTE_RESULT whose outputs are PlaceHolderVars of this level
/// (prepjointree.c `REPLACE_WRAP_ALL`): each copy of an output with a
/// sublink makes its own SubPlan here, first the copies inside sublink
/// subqueries (planner.c `preprocess_subquery_phvs`), then the others in
/// order. The RESULT's Result computes the last (the GROUP entry's, the
/// one `build_base_rel_tlists` meets); all show as this level's InitPlans.
// ponytail: the last copy, not the first the target list reads, for an
// output that isn't grouped by
fn convert_level_sublinks(g: &mut Glob, q: &mut Query) -> Result<()> {
    let base = g.phv_cols.len();
    if !q.grouping_sets.is_empty() {
        let mut rels = BTreeSet::new();
        for n in &q.jointree.fromlist {
            rels_of(n, &mut rels);
        }
        for r in rels {
            let rte = q.rte(r);
            let RteKind::Subquery(sub) = &rte.kind else {
                continue;
            };
            if !sub.jointree.fromlist.is_empty()
                || rte.security_barrier
                || !sublinks::is_simple(g.cat, sub)
            {
                continue;
            }
            for t in sub.target_list.iter().filter(|t| !t.resjunk) {
                let (mut link, mut outer) = (false, false);
                walk_expr(&t.expr, 0, &mut |e, d| {
                    match e {
                        Expr::SubLink(_) => link |= d == 0,
                        Expr::Var(v) => outer |= v.varlevelsup > d,
                        _ => {}
                    }
                    true
                });
                if link && !outer {
                    let l = g.level();
                    g.phv_cols.push((l, r, t.resno, t.expr.clone(), Vec::new()));
                }
            }
        }
    }
    // (preprocess_expression's EXPRKIND_QUAL ones: WHERE, JOIN/ON, HAVING)
    let quals: Vec<*const Expr> = {
        fn join(n: &JoinNode, out: &mut Vec<*const Expr>) {
            if let JoinNode::Join(j) = n {
                join(&j.larg, out);
                join(&j.rarg, out);
                out.extend(j.quals.as_ref().map(|e| e as *const Expr));
            }
        }
        let mut v: Vec<*const Expr> = (q.jointree.quals.iter().chain(&q.having_qual))
            .map(|e| e as *const Expr)
            .collect();
        q.jointree.fromlist.iter().for_each(|n| join(n, &mut v));
        v
    };
    let top = |e: &Expr| quals.contains(&(e as *const Expr));
    // matches planner.c preprocess_subquery_phvs: the level's
    // PlaceHolderVars read inside sublink and LATERAL subqueries first,
    // in walk order (before the sublinks reading them become SubPlans)
    let mut first: Vec<usize> = Vec::new();
    // (none without placeholders: skip the walks)
    let phvs = !q.placeholders.is_empty();
    walk_query(q, 0, &mut |e, d| {
        if !phvs {
            return false;
        }
        if let Expr::Var(v) = e
            && d > 0
            && v.varlevelsup == d
            && v.varattno >= PHV_ATTNO
            && let Some(i) =
                (q.placeholders.iter()).position(|p| (p.rti, p.attno) == (v.varno, v.varattno))
            && !first.contains(&i)
        {
            first.push(i);
        }
        true
    });
    // (and, for the LATERAL subqueries, once more per copy after the
    // level's expressions: the RTE pass's preprocess_subquery_phvs; the
    // nested loop parameter reads the placeholder_list's version
    // (paramassign.c identify_current_nestloop_params), so these SubPlans
    // are shown but unused)
    let mut lat_copies: Vec<Expr> = Vec::new();
    for rte in q.rtable.iter().filter(|_| phvs) {
        let RteKind::Subquery(sq) = &rte.kind else {
            continue;
        };
        walk_query(sq, 1, &mut |e, d| {
            if let Expr::Var(v) = e
                && v.varlevelsup == d
                && v.varattno >= PHV_ATTNO
                && let Some(p) =
                    (q.placeholders.iter()).find(|p| (p.rti, p.attno) == (v.varno, v.varattno))
                && has_sublink(&p.expr)
            {
                lat_copies.push(p.expr.clone());
            }
            true
        });
    }
    for i in first {
        convert_sublinks(g, &mut q.placeholders[i].expr, false)?;
    }
    if g.phv_cols.len() == base {
        for e in q.exprs_mut() {
            let t = top(e);
            convert_sublinks(g, e, t)?;
        }
        for mut c in lat_copies {
            convert_sublinks(g, &mut c, false)?;
            init_plans_shown(g, &c);
        }
        return Ok(());
    }
    let ntl = q.target_list.len();
    let mut es = q.exprs_mut().to_vec();
    let mut i = 0;
    while i < es.len() {
        let j = if i == 0 && ntl > 0 { ntl } else { i + 1 };
        // the copies inside sublink subqueries
        let mut hits = Vec::new();
        for e in &es[i..j] {
            walk_expr(e, 0, &mut |e, d| {
                if let Expr::Var(v) = e
                    && d > 0
                    && v.varlevelsup == d
                    && let Some(c) =
                        (g.phv_cols[base..].iter()).find(|c| (c.1, c.2) == (v.varno, v.varattno))
                {
                    hits.push(c.3.clone());
                }
                true
            });
        }
        for mut h in hits {
            convert_sublinks(g, &mut h, false)?;
            init_plans_shown(g, &h);
        }
        for e in &mut es[i..j] {
            let t = top(e);
            convert_sublinks(g, e, t)?;
        }
        i = j;
    }
    drop(es);
    for mut c in lat_copies {
        convert_sublinks(g, &mut c, false)?;
        init_plans_shown(g, &c);
    }
    for (_, r, a, _, mut copies) in g.phv_cols.split_off(base) {
        for c in &copies {
            init_plans_shown(g, c);
        }
        let (Some(used), RteKind::Subquery(sub)) = (copies.pop(), &mut q.rtable[r - 1].kind) else {
            continue;
        };
        if let Some(t) = sub.target_list.iter_mut().find(|t| t.resno == a) {
            t.expr = used;
        }
    }
    Ok(())
}

/// `e`'s InitPlans shown at the level's top (`SS_attach_initplans`), read
/// or not.
fn init_plans_shown(g: &mut Glob, e: &Expr) {
    let dead = g.level_dead.last_mut().expect("level");
    walk_expr(e, 0, &mut |e, _| {
        if let Expr::SubPlan(sp) = e
            && crate::explain::is_init_plan(sp)
            && !dead.iter().any(|d| d.plan_id == sp.plan_id)
        {
            dead.push((**sp).clone());
        }
        true
    });
}

/// Each SubLink in `e` becomes a SubPlan. `top`: `e` is a qual, whose
/// AND/OR tree's sublinks need not tell FALSE from NULL
/// (subselect.c process_sublinks_mutator `isTopQual`).
fn convert_sublinks(g: &mut Glob, e: &mut Expr, top: bool) -> Result<()> {
    // a copy of a RESULT entry's PlaceHolderVar ([`convert_level_sublinks`])
    if let Expr::Var(v) = e
        && v.varlevelsup == 0
        && let Some(i) =
            (g.phv_cols.iter()).position(|c| (c.0, c.1, c.2) == (g.level(), v.varno, v.varattno))
    {
        let mut c = g.phv_cols[i].3.clone();
        convert_sublinks(g, &mut c, false)?;
        g.phv_cols[i].4.push(c);
        return Ok(());
    }
    let child_top = top && matches!(e, Expr::Bool(b) if b.boolop != BoolExprType::Not);
    for c in e.children_mut() {
        convert_sublinks(g, c, child_top)?;
    }
    make_subplan(g, e, None, top)
}

/// `make_subplan` of SubLink `e` (`name`: its plan name's prefix, if not
/// its type's).
fn make_subplan(g: &mut Glob, e: &mut Expr, name: Option<&str>, top: bool) -> Result<()> {
    let Expr::SubLink(s) = e else {
        return Ok(());
    };
    let multi_key = (s.sub_link_type == SubLinkType::MultiExpr)
        .then(|| (g.level(), s.sub_link_id, s.location.0));
    if let Some(sp) = multi_key.and_then(|k| g.multiexpr.get(&k)) {
        let mut sp = sp.clone();
        sp.out_col = s.out_col;
        sp.typ = s.typ;
        sp.typmod = s.typmod;
        sp.collid = s.collid;
        *e = Expr::SubPlan(Box::new(sp));
        return Ok(());
    }
    let ctes_start = g.ctes.len();
    let plan_name = g.choose_plan_name(name.unwrap_or(sublink_type_name(s.sub_link_type)), true);
    g.exists = s.sub_link_type == SubLinkType::Exists;
    // make_subplan: an EXISTS subquery returns no columns
    let mut simple = None;
    let (plan, pp, level) = if g.exists {
        let mut sub = (*s.subselect).clone();
        let ok = sublinks::simplify_exists(&mut sub);
        let r = plan_child(g, &sub)?;
        simple = ok.then_some(sub);
        r
    } else {
        plan_child(g, &s.subselect)?
    };
    g.nsubplans += 1;
    // (before the arguments make their own SubPlans)
    let plan_id = g.nsubplans;
    let ctes = ctes_start..g.ctes.len();
    let mut ids = HashMap::default();
    let mut param_ids = Vec::new();
    for t in s.subselect.target_list.iter().filter(|t| !t.resjunk) {
        let id = g.new_param();
        ids.insert(t.resno as usize, id);
        param_ids.push(id);
    }
    fn sublink_params(e: &mut Expr, ids: &HashMap<usize, usize>) {
        if let Expr::Param(p) = e
            && p.paramkind == ParamKind::Sublink
        {
            p.paramkind = ParamKind::Exec;
            p.paramid = ids[&p.paramid];
        }
        for c in e.children_mut() {
            sublink_params(c, ids);
        }
    }
    let mut testexpr = s.testexpr.take();
    if let Some(t) = &mut testexpr {
        sublink_params(t, &ids);
    }
    let (par_params, mut args): (Vec<usize>, Vec<Expr>) =
        pp.into_iter().map(|(e, id)| (id, e)).unzip();
    // (a PlaceHolderVar in them is the level's own, converted there)
    let phv_cols = std::mem::take(&mut g.phv_cols);
    for a in &mut args {
        convert_sublinks(g, a, false)?;
    }
    g.phv_cols = phv_cols;
    let unknown_eq_false = top;
    let use_hash_table = s.sub_link_type == SubLinkType::Any
        && par_params.is_empty()
        && subplan_is_hashable(g, &plan, level, unknown_eq_false)
        && testexpr
            .as_ref()
            .is_some_and(|t| testexpr_is_hashable(g.cat, t, &param_ids));
    // matches subselect.c build_subplan: an uncorrelated ANY / ALL subplan
    // read for each outer row gets a Material on top (materialize_finished_plan)
    let mut plan = plan;
    if matches!(s.sub_link_type, SubLinkType::Any | SubLinkType::All)
        && par_params.is_empty()
        && !use_hash_table
        && g.env.is_some_and(|e| e.enable.material)
        && !materializes_output(&plan)
    {
        plan = Plan::Material {
            child: Box::new(plan),
            for_merge: false,
        };
    }
    let mut sp = SubPlan {
        cost: Default::default(),
        use_hash_table,
        unknown_eq_false,
        sub_link_type: s.sub_link_type,
        testexpr,
        param_ids,
        out_col: 0,
        plan: std::sync::Arc::new(plan),
        par_params,
        args,
        ctes,
        first_col_type: s.subselect.target_list.first().map_or(0, |t| t.expr.typ()),
        plan_name,
        plan_id,
        level,
        typ: s.typ,
        typmod: s.typmod,
        collid: s.collid,
        alt: None,
        disabled: 0,
    };
    // (cost_subplan)
    if let Some(est) = glob_estimator(g) {
        sp.cost = est.subplan_cost(&sp);
    }
    sp.disabled = hooks_disabled(g, &sp.plan, level);
    // a correlated EXISTS: also as a hashed ANY, if it converts and its
    // rows fit in hash_mem; setrefs picks one (choose_alternatives)
    if let Some(sub) = simple
        && !sp.par_params.is_empty()
        && g.env.is_some()
        && let Some(any) = sublinks::exists_to_any(g.cat, &sub)
    {
        let mut ae = Expr::SubLink(Box::new(any));
        // (subquery_planner's alternative_root)
        g.next_alternative = Some(Some(sp.plan_name.clone()));
        make_subplan(g, &mut ae, Some("exists_to_any"), true)?;
        if let Expr::SubPlan(a) = ae
            && a.use_hash_table
        {
            sp.alt = Some(a);
        }
    }
    let Expr::SubLink(s) = e else { unreachable!() };
    let out_col = s.out_col;
    let (typ, typmod, collid) = (s.typ, s.typmod, s.collid);
    if let Some(k) = multi_key {
        g.multiexpr.insert(k, sp.clone());
    }
    *e = Expr::SubPlan(Box::new(SubPlan {
        out_col,
        typ,
        typmod,
        collid,
        ..sp
    }));
    Ok(())
}

/// The nodes of finished level `level`'s plan the planner hooks disabled
/// (a SubPlan's `disabled_nodes`). ponytail: the hooks' only, not the
/// enable_* GUCs'; add `tree_disabled` if an alternative choice needs them.
fn hooks_disabled(g: &Glob, plan: &Plan, level: usize) -> u32 {
    let Some(env) = g.env.filter(|e| !e.planner_hooks.is_empty()) else {
        return 0;
    };
    let (tree, ptrs) = crate::explain::plan_tree(g.cat, &g.done_levels, None, plan, level, &[]);
    crate::modules::disabled_nodes(&env.planner_hooks, &tree, &ptrs).len() as u32
}

/// An estimator of the finished query levels' plans (with costs only).
fn glob_estimator<'g>(g: &'g Glob) -> Option<crate::explain::Estimator<'g>> {
    let env = g.env?;
    let mut est = crate::explain::Estimator::new(g.cat, env.cluster, env.cp);
    est.spc_costs = env.spc_costs.clone();
    est.expr_stats_denied = &env.expr_stats_denied;
    est.fdw = env.fdw.clone();
    est.ctes = (g.ctes.iter().enumerate())
        .map(|(i, c)| Some((c.as_ref()?, g.cte_info.get(i)?.1)))
        .collect();
    est.reltargets = g.done_levels.iter().map(|l| &l.reltarget).collect();
    est.group_keys = g.done_levels.iter().map(|l| l.group_keys).collect();
    est.members = g.done_levels.iter().map(|l| &l.members).collect();
    est.or_sels = g.done_levels.iter().map(|l| &l.or_sels).collect();
    Some(est)
}

/// `subplan_is_hashable`: the subquery's rows fit in `hash_mem`
/// (`EstimateSubplanHashTableSpace`).
// ponytail: always sized with the second (NULL-keys) table, as for
// unknownEqFalse = false; only matters right at the memory limit.
fn subplan_is_hashable(g: &Glob, plan: &Plan, level: usize, unknown_eq_false: bool) -> bool {
    let Some(est) = glob_estimator(g) else {
        return false;
    };
    let e = est.est(plan, level);
    let space = |n: f64| {
        let buckets = (n / 0.9).max(2.0).ceil().log2().ceil().exp2();
        buckets * 16.0 + n * (16.0 + ((e.width.max(0) as f64) / 8.0).ceil() * 8.0)
    };
    let n = e.rows;
    // (EstimateSubplanHashTableSpace: no hashnulls table if unknownEqFalse)
    let total = space(n)
        + if unknown_eq_false {
            0.0
        } else {
            space((n / 16.0).max(1.0))
        };
    total < est.cp.work_mem * 1024.0 * est.cp.hash_mem_multiplier
}

/// `testexpr_is_hashable`: one operator or an AND of them, each hashable
/// and strict, with the outer value on the left and the subquery's
/// output on the right.
fn testexpr_is_hashable(cat: &CatalogSnapshot, t: &Expr, param_ids: &[usize]) -> bool {
    let ops: Vec<&Expr> = match t {
        Expr::Bool(b) if b.boolop == BoolExprType::And => b.args.iter().collect(),
        e => vec![e],
    };
    ops.iter().all(|e| {
        let Expr::Op(o) = e else { return false };
        let [l, r] = o.args.as_slice() else {
            return false;
        };
        let strict = cat
            .oper(o.opno)
            .and_then(|op| cat.proc(op.oprcode))
            .is_some_and(|p| p.proisstrict);
        let mut lhs_params = false;
        walk_expr(l, 0, &mut |e, _| {
            lhs_params |= matches!(e, Expr::Param(p) if param_ids.contains(&p.paramid));
            true
        });
        o.kind == OpKind::Op
            && strict
            && (!joinpath::POLYMORPHIC_EQ.contains(&o.opno) || type_hashable(cat, l.typ()))
            && crate::exec::hashjoin::hash_procs(cat, o.opno).is_some()
            && !lhs_params
            && !r.has_vars()
    })
}

/// `sublinktype_to_string` (subselect.c).
fn sublink_type_name(t: SubLinkType) -> &'static str {
    match t {
        SubLinkType::Exists => "exists",
        SubLinkType::All => "all",
        SubLinkType::Any => "any",
        SubLinkType::RowCompare => "rowcompare",
        SubLinkType::Expr => "expr",
        SubLinkType::MultiExpr => "multiexpr",
        SubLinkType::Array => "array",
    }
}

/// The leftmost leaf of a set operation tree.
/// The leaves of a set operation.
fn setop_leaves(op: &SetOperationStmt, out: &mut Vec<usize>) {
    for c in [&op.larg, &op.rarg] {
        match c {
            SetOpChild::Leaf(rti) => out.push(*rti),
            SetOpChild::Op(o) => setop_leaves(o, out),
        }
    }
}

/// A set operation proven empty (`mark_dummy_rel` of its
/// `UPPERREL_SETOP` relation).
fn setop_dummy(op: &SetOperationStmt) -> Plan {
    let mut relids = Vec::new();
    setop_leaves(op, &mut relids);
    relids.sort();
    // (its output columns are named for the leftmost leaf's)
    let first = leftmost(op);
    Plan::Dummy {
        layout: (1..=op.col_types.len() as i16)
            .map(|a| (first, a))
            .collect(),
        relids,
        upper: true,
    }
}

fn leftmost(op: &SetOperationStmt) -> usize {
    let mut node = &op.larg;
    loop {
        match node {
            SetOpChild::Leaf(rti) => return *rti,
            SetOpChild::Op(o) => node = &o.larg,
        }
    }
}

/// `is_simple_values` + `pull_up_simple_values`: a subquery that is just
/// `SELECT * FROM (VALUES ...)` (constants only) becomes the VALUES entry
/// itself, so it plans as a Values Scan on "*VALUES*".
fn simple_values(sq: &Query) -> Option<RangeTblEntry> {
    let [rte] = sq.rtable.as_slice() else {
        return None;
    };
    let RteKind::Values { lists, .. } = &rte.kind else {
        return None;
    };
    let plain = sq.command_type == CmdType::Select
        && sq.jointree.fromlist.len() == 1
        && matches!(sq.jointree.fromlist[0], JoinNode::Rel(1))
        && sq.jointree.quals.is_none()
        && sq.sort_clause.is_empty()
        && sq.group_clause.is_empty()
        && sq.having_qual.is_none()
        && !sq.has_aggs
        && !sq.has_window_funcs
        && sq.limit_offset.is_none()
        && sq.limit_count.is_none()
        && sq.distinct_clause.is_empty()
        && sq.set_operations.is_none()
        && sq.cte_list.is_empty()
        && sq.target_list.len() == lists.first().map_or(0, Vec::len)
        && sq.target_list.iter().enumerate().all(|(i, t)| {
            !t.resjunk
                && matches!(&t.expr, Expr::Var(v)
                    if v.varno == 1 && v.varlevelsup == 0 && v.varattno as usize == i + 1)
        });
    let mut simple = plain;
    for e in lists.iter().flatten() {
        walk_expr(e, 0, &mut |e, _| {
            simple &= !matches!(
                e,
                Expr::Var(_) | Expr::Param(_) | Expr::SubLink(_) | Expr::SubPlan(_)
            );
            true
        });
    }
    simple.then(|| rte.clone())
}

/// `remove_unused_subquery_outputs` (allpaths.c): a FROM subquery's
/// output columns nothing reads become NULL, so they aren't computed (and
/// can't raise errors). Kept: sort/group columns, volatile or set-returning
/// ones; nothing is done to set operations, DISTINCT and whole-row uses.
/// `lateral`: LATERAL references are nulled too (the planner's pass, after
/// the pull-ups), noted in `nulled_lateral`; before the pull-ups they stay
/// (is_simple_subquery and friends see them in stock).
fn remove_unused_subquery_outputs(cat: &CatalogSnapshot, q: &mut Query, lateral: bool) {
    // (the arms of a set operation are read whole; no FROM subquery: nothing to do)
    if q.set_operations.is_some()
        || !(q.rtable.iter()).any(|r| matches!(r.kind, RteKind::Subquery(_)))
    {
        return;
    }
    let mut used: Vec<Option<BTreeSet<i16>>> = vec![Some(BTreeSet::new()); q.rtable.len()];
    fn mark(used: &mut [Option<BTreeSet<i16>>], e: &Expr, depth: u32) -> bool {
        if let Expr::Var(v) = e
            && v.varlevelsup == depth
            && let Some(u) = used.get_mut(v.varno.wrapping_sub(1))
        {
            match (u.as_mut(), v.varattno) {
                (Some(_), 0) => *u = None,
                (Some(s), a) => {
                    s.insert(a);
                }
                (None, _) => {}
            }
        }
        true
    }
    walk_query(q, 0, &mut |e, d| mark(&mut used, e, d));
    // a join alias Var reads what it stands for (an outer join's entry
    // comes after its inputs': feed them first)
    for j in (0..q.rtable.len()).rev() {
        if let RteKind::Join { aliasvars, .. } = &q.rtable[j].kind {
            let cols: Vec<&Expr> = match &used[j] {
                None => aliasvars.iter().collect(),
                Some(s) => (s.iter())
                    .filter_map(|&a| aliasvars.get((a as usize).wrapping_sub(1)))
                    .collect(),
            };
            for e in cols {
                walk_expr(e, 0, &mut |e, d| mark(&mut used, e, d));
            }
        }
    }
    // MERGE reads its target whole (the wholerow it fetches)
    if q.command_type == CmdType::Merge
        && let Some(u) = used.get_mut(q.merge_target().wrapping_sub(1))
    {
        *u = None;
    }
    for (i, rte) in q.rtable.iter_mut().enumerate() {
        let (RteKind::Subquery(sq), Some(used)) = (&mut rte.kind, &used[i]) else {
            continue;
        };
        if sq.set_operations.is_some() || !sq.distinct_clause.is_empty() || sq.has_distinct_on {
            continue;
        }
        let mut nulled = std::mem::take(&mut sq.nulled_lateral);
        for t in &mut sq.target_list {
            if t.resjunk || t.ressortgroupref != 0 || used.contains(&t.resno) {
                continue;
            }
            let mut keep = has_srf(&t.expr) || cost::func_volatility(cat, &t.expr, b'v');
            let mut refs = Vec::new();
            walk_expr(&t.expr, 0, &mut |e, depth| {
                match e {
                    Expr::SubLink(s) => keep |= has_volatile(cat, &s.subselect),
                    Expr::Var(v) if v.varlevelsup > depth => {
                        keep |= !lateral;
                        if v.varlevelsup == depth + 1 {
                            refs.push(Var {
                                varlevelsup: 1,
                                ..v.clone()
                            });
                        }
                    }
                    _ => {}
                }
                !keep
            });
            if !keep {
                // (makeNullConst of its type, typmod and collation)
                t.expr = Expr::Const(Const {
                    consttypmod: t.expr.typmod(),
                    constcollid: t.expr.collation(),
                    ..match crate::analyze::null_const(t.expr.typ()) {
                        Expr::Const(c) => c,
                        _ => unreachable!(),
                    }
                });
                for v in refs {
                    if !nulled.contains(&v) {
                        nulled.push(v);
                    }
                }
            }
        }
        sq.nulled_lateral = nulled;
    }
}

/// `walk_query(sq, 1, f)` over FROM subquery `sq`, then over the LATERAL
/// references of its outputs nulled as unused (`nulled_lateral`): what
/// stock's find_lateral_references saw before remove_unused_subquery_outputs.
pub(crate) fn walk_lateral(sq: &Query, f: &mut dyn FnMut(&Expr, u32) -> bool) {
    walk_query(sq, 1, &mut *f);
    for v in &sq.nulled_lateral {
        f(&Expr::Var(v.clone()), 1);
    }
}

/// Add to `perms` what rewritten statement `q` needs: its relation entries'
/// permissions (setrefs.c `add_rtes_to_flat_rtable`'s flattened
/// `permInfos`, then row security's) and the functions it calls
/// (`record_plan_function_dependency`; [`crate::aclchk::gather_with_funcs`]).
/// With `check_views` (role, superuser), the views' are checked first, as
/// subquery_planner does first thing.
// (not inlined: profiles count it as planning)
#[inline(never)]
pub(crate) fn flatten_perms(
    cat: &CatalogSnapshot,
    q: &mut Query,
    perms: &mut crate::aclchk::Perms,
    check_views: Option<(Oid, bool)>,
) -> Result<()> {
    let mut mine = Vec::new();
    crate::aclchk::gather_with_funcs(q, &mut mine, perms);
    if let Some((role, superuser)) = check_views {
        crate::aclchk::check_as(cat, role, superuser, &crate::views_of(cat, &mine))?;
    }
    perms.rels.append(&mut mine);
    perms.rels.extend(std::mem::take(&mut q.rls_perms));
    Ok(())
}

/// subquery_planner's preprocessing of rewritten statement `q` (and the
/// queries nested in it) before [`plan_with`]: whole-row references under
/// outer joins (`pullup_replace_vars`), unused subquery outputs, then
/// constant folding (`eval_const_expressions`; with `bound`, a custom
/// plan's Param values). `nested` false: `q` has no subqueries, WITH or
/// sublinks (the rewriter's `plain` with no sublinks).
// (not inlined: profiles count it as planning)
#[inline(never)]
pub(crate) fn preprocess_query(
    cat: &CatalogSnapshot,
    cx: &crate::exec::ExecCx,
    q: &mut Query,
    bound: Option<&[Option<types::Datum>]>,
    nested: bool,
) -> Result<()> {
    // (before folding makes a zero-column whole row a constant)
    if nested {
        null_whole_rows(cat, q);
        prune_subquery_outputs(cat, q);
    } else {
        // (no subqueries, WITH or sublinks: one level to do)
        wholerow::null_whole_rows_level(cat, q);
    }
    clauses::fold_query(cx, q, bound)
}

/// [`remove_unused_subquery_outputs`] over `q` and the queries nested in
/// it, before constant folding (an unused `1/0` must not raise an error).
pub(crate) fn prune_subquery_outputs(cat: &CatalogSnapshot, q: &mut Query) {
    remove_unused_subquery_outputs(cat, q, false);
    for rte in &mut q.rtable {
        if let RteKind::Subquery(sq) = &mut rte.kind {
            prune_subquery_outputs(cat, sq);
        }
    }
    for c in &mut q.cte_list {
        prune_subquery_outputs(cat, &mut c.query);
    }
    q.for_each_expr_mut(|e| {
        crate::rewrite::sublinks_mut(e, &mut |s| prune_subquery_outputs(cat, s));
    });
}

/// The other relations' Vars an UPDATE or DELETE's RETURNING reads, which
/// end its target list ([`crate::analyze::returning_extras`]).
fn returning_extras_of(q: &Query) -> Vec<Var> {
    match q.command_type {
        CmdType::Update | CmdType::Delete => crate::analyze::returning_extras(
            q.result_relation,
            q.returning_list.iter().map(|t| &t.expr),
        ),
        _ => Vec::new(),
    }
}

/// After the pull-ups replaced a subquery's Vars in RETURNING and in the
/// target list, the `n` RETURNING columns of the target list again hold
/// what the executor reads back: the Vars RETURNING reads now (setrefs.c
/// matches RETURNING against the subplan's output instead).
fn refresh_returning_extras(q: &mut Query, block: Option<(usize, usize)>) {
    let Some((end, n)) = block else { return };
    let now = returning_extras_of(q);
    if n == 0 && now.is_empty() {
        return;
    }
    q.target_list.splice(
        end - n..end,
        now.into_iter().map(|v| TargetEntry {
            expr: Expr::Var(v),
            resno: 0,
            resname: None,
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        }),
    );
    renumber_junk(&mut q.target_list);
}

/// Where the RETURNING columns are in `q`'s target list (the end of
/// their block, and how many), if they are where
/// [`refresh_returning_extras`] expects them: at the end, or before the
/// parents' row-mark tableoids.
fn returning_extras_block(q: &Query) -> Option<(usize, usize)> {
    let want = returning_extras_of(q);
    let tail = (q.target_list.iter().rev())
        .take_while(|t| {
            t.resjunk
                && t.resname
                    .as_deref()
                    .is_some_and(|n| n.starts_with("tableoid"))
                && matches!(&t.expr, Expr::Var(v) if v.varattno == -6)
        })
        .count();
    let end = q.target_list.len() - tail;
    let block = q.target_list.get(end.checked_sub(want.len())?..end)?;
    (block.iter().zip(&want))
        .all(|(t, v)| {
            t.resjunk
                && matches!(&t.expr, Expr::Var(w) if (w.varno, w.varattno) == (v.varno, v.varattno))
        })
        .then_some((end, want.len()))
}

/// Inline the WITH items that are copied in.
fn inline_ctes(g: &Glob, q: &mut Query) -> Result<()> {
    for rte in &mut q.rtable {
        if let RteKind::Cte {
            ctename,
            levelsup,
            self_reference: false,
        } = &rte.kind
            && let CtePlan::Inline(cq) = g.cte(*levelsup, ctename)?
        {
            let mut cq = (**cq).clone();
            adjust_query_levels(&mut cq, *levelsup as i32, 1);
            rte.kind = RteKind::Subquery(Box::new(cq));
        }
    }
    Ok(())
}

/// Plan one level: preprocessing (WITH, outer references, sublinks), then
/// the set operation or the join tree, then the upper steps.
fn plan_level(g: &mut Glob, q: Cow<'_, Query>) -> Result<(Plan, Vec<RangeTblEntry>)> {
    let recursive = g.recursive.take();
    let run_conds = std::mem::take(&mut g.run_conds);
    let exists = std::mem::take(&mut g.exists);
    let limit_hint = std::mem::take(&mut g.limit_hint);
    let sort_by_group = std::mem::take(&mut g.sort_by_group);
    let mut q = q.into_owned();
    if cfg!(debug_assertions) {
        crate::nodes::nullingrels::check(&q)?;
    }
    // (the top level's were nulled before folding: [`Env::rows_nulled`])
    if g.levels.len() > 1 || !g.env.is_some_and(|e| e.rows_nulled.get()) {
        wholerow::null_whole_rows(g.cat, &mut q);
    }
    let extras = returning_extras_block(&q);
    debug_assert!(
        extras.is_some(),
        "RETURNING columns not at the end of the target list"
    );
    plan_ctes(g, &q)?;
    if q.command_type == CmdType::Merge {
        merge::merge_join(&mut q);
    }
    // (the sublinks pulled up are folded again below, like stock's
    // preprocess_expression after pull_up_sublinks)
    let fold = g.env.and_then(|e| e.fold);
    // (plain tables only, no sublinks in the quals: nothing below pulls
    // anything up, so skip the copy)
    let plain = q.set_operations.is_none()
        && (q.jointree.fromlist.iter()).all(|n| matches!(n, JoinNode::Rel(_)))
        && (q.rtable.iter()).all(|r| matches!(r.kind, RteKind::Relation { .. }))
        && !q.jointree.quals.as_ref().is_some_and(has_sublink);
    let before = fold
        .filter(|_| !plain)
        .map(|_| (q.rtable.clone(), q.jointree.clone()));
    if g.env.is_some() {
        sublinks::pull_up_sublinks(g.cat, &mut q);
    }
    inline_ctes(g, &mut q)?;
    let mut phv_rels = BTreeSet::new();
    let mut flat = None;
    if g.env.is_some() {
        let n0 = q.rtable.len();
        pullup::pull_up_subqueries(g.cat, &mut q);
        pullup::alias_placeholders(&mut q);
        if recursive.is_none() {
            flat = pullup::flatten_simple_union_all(g.cat, &mut q);
        }
        if !q.grouping_sets.is_empty() {
            phv_rels.extend(n0 + 1..=q.rtable.len());
        }
        // (the WITH references of the subqueries pulled up)
        inline_ctes(g, &mut q)?;
    }
    if q.set_operations.is_none() {
        for i in 0..q.rtable.len() {
            if let RteKind::Subquery(sq) = &q.rtable[i].kind
                && let Some(inner) = simple_values(sq)
            {
                if !q.grouping_sets.is_empty() {
                    phv_rels.insert(i + 1);
                }
                // Like stock, the dead subquery entry stays in the range
                // table (EXPLAIN's prefix rule counts it).
                let dead = std::mem::replace(&mut q.rtable[i], inner);
                q.rtable.push(dead);
                // its whole-row references are ROWs of the VALUES columns now
                clauses::expand_whole_row_null_tests(&mut q, 0, i + 1);
                analyzejoins::rename_whole_rows(&mut q, 0, i + 1, 0);
            }
        }
    }
    // preprocess_expression after the pull-ups: their outputs replaced
    // Vars, so fold again (the first pass ran on the unflattened query)
    if let (Some(f), Some(b)) = (fold, before)
        && (b.0 != q.rtable || b.1 != q.jointree)
    {
        f(&mut q)?;
    }
    refresh_returning_extras(&mut q, extras);
    // matches planner.c grouping_planner: const-folding may have removed
    // every window function call (the window clauses then go unused)
    if q.has_window_funcs {
        let mut funcs = Vec::new();
        q.target_list
            .iter()
            .for_each(|t| window_funcs(&t.expr, &mut funcs));
        q.has_window_funcs = !funcs.is_empty();
    }
    if q.command_type == CmdType::Merge {
        g.merge_level = Some(g.level());
    }
    remove_unused_subquery_outputs(g.cat, &mut q, true);
    if q.command_type == CmdType::Update {
        // read the MULTIEXPR sublinks' columns (setrefs.c)
        let junk: Vec<Expr> = (q.target_list.iter())
            .filter(|t| t.resjunk && matches!(&t.expr, Expr::SubLink(s) if s.sub_link_type == SubLinkType::MultiExpr))
            .map(|t| t.expr.clone())
            .collect();
        if !junk.is_empty() {
            q.for_each_expr_mut(|e| {
                crate::analyze::multiexpr_to_sublinks(e, &junk);
            });
        }
    }
    // (before the sublinks' outer aggregates come up as this level's)
    if q.has_aggs {
        let mut nulls = BTreeSet::new();
        for n in &q.jointree.fromlist {
            nullable(n, &mut nulls);
        }
        let mut tl = std::mem::take(&mut q.target_list);
        let mut hv = q.having_qual.take();
        for e in tl.iter_mut().map(|t| &mut t.expr).chain(hv.as_mut()) {
            simplify_count(g.cat, &q, &nulls, e);
        }
        q.target_list = tl;
        q.having_qual = hv;
    }
    q.for_each_expr_mut(|e| {
        replace_correlation(g, e);
    });
    convert_level_sublinks(g, &mut q)?;
    // After preprocessing, so the GROUP BY expressions' subplans are made
    // once (subquery_planner); then the projection above the grouping
    // matches them again (setrefs.c).
    having_to_where(g.cat, &mut q);
    if q.grouping_sets.is_empty() {
        q.group_clause = preprocess_groupclause(&q);
        remove_useless_groupby_columns(g.cat, &mut q);
    }
    if sort_by_group && q.sort_clause.is_empty() {
        q.sort_clause = match q.distinct_clause.is_empty() {
            true => q.group_clause.clone(),
            false => q.distinct_clause.clone(),
        };
        g.sorted_by = q.sort_clause.clone();
    }
    // preprocess_targetlist: UPDATE computes only the columns it sets and
    // DELETE none, then the row's identity (the executor fetches the old
    // row by its ctid; a view with INSTEAD OF triggers reads its old
    // row whole), the other tables' ctids (row marks) and the columns
    // RETURNING reads of them.
    let mut epq_marks = Vec::new();
    // expand_insert_targetlist: NULL for the columns INSERT doesn't give.
    if q.command_type == CmdType::Insert
        && let RteKind::Relation {
            relid,
            relkind: b'r' | b'p' | b'f',
            ..
        } = q.rte(q.result_relation).kind
    {
        let mut old = std::mem::take(&mut q.target_list);
        for a in g.cat.columns(relid) {
            let at = old.iter().position(|t| !t.resjunk && t.resno == a.attnum);
            q.target_list.push(match at {
                Some(i) => old.remove(i),
                None => TargetEntry {
                    expr: match crate::analyze::null_const(a.atttypid) {
                        _ if a.attisdropped => crate::analyze::null_const(23),
                        // coerce_null_to_domain: the column's typmod and
                        // collation (a domain's are the analyzer's)
                        Expr::Const(c) if g.cat.base_type(a.atttypid) == a.atttypid => {
                            Expr::Const(Const {
                                consttypmod: a.atttypmod,
                                constcollid: a.attcollation,
                                ..c
                            })
                        }
                        e => e,
                    },
                    resno: a.attnum,
                    resname: Some(a.attname.clone()),
                    ressortgroupref: 0,
                    resorigtbl: 0,
                    resorigcol: 0,
                    resjunk: false,
                },
            });
        }
        q.target_list.extend(old);
    }
    // (a view with INSTEAD OF triggers: the rewriter kept the SET columns
    // and the old row, `instead_target`)
    if matches!(q.command_type, CmdType::Update | CmdType::Delete)
        && matches!(
            q.rte(q.result_relation).kind,
            RteKind::Relation {
                relkind: b'r' | b'p' | b'v' | b'f',
                ..
            }
        )
    {
        let rti = q.result_relation;
        let nextra =
            crate::analyze::returning_extras(rti, q.returning_list.iter().map(|t| &t.expr)).len();
        let plain = |t: &TargetEntry| {
            matches!(&t.expr, Expr::Var(v) if v.varno == rti && v.varlevelsup == 0
                && v.varattno == t.resno && v.location.0 < 0)
        };
        let attrs = g.cat.columns(match q.rte(rti).kind {
            RteKind::Relation { relid, .. } => relid,
            _ => unreachable!(),
        });
        let dead = |t: &TargetEntry| {
            attrs
                .iter()
                .any(|a| a.attnum == t.resno && (a.attisdropped || a.attgenerated == b'v'))
        };
        let delete = q.command_type == CmdType::Delete;
        q.target_list
            .retain(|t| t.resjunk || !(delete || plain(t) || dead(t)));
        // the other tables' ctids go before RETURNING's columns
        let mut in_tree = Relids::default();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| rels_of(n, &mut in_tree));
        let at = q.target_list.len() - nextra;
        // (preprocess_rowmarks: a table's ctid (ROW_MARK_REFERENCE), the
        // whole row of another relation (ROW_MARK_COPY); named by mark
        // number like preprocess_targetlist's, see modify_row_layout)
        let marked: Vec<(usize, Option<Expr>)> = (in_tree.into_iter())
            .filter(|&r| r != rti)
            .filter_map(|r| match q.rte(r).kind {
                RteKind::Relation {
                    relkind: b'r' | b'p',
                    ..
                } => Some((r, None)),
                // (a foreign table's: select_rowmark_type's ROW_MARK_COPY)
                RteKind::Relation {
                    relkind: b'f',
                    relid,
                    ..
                } => Some((r, Some(foreign_copy_mark(g.cat, relid, r)))),
                _ => copy_mark(g.cat, &q, r).map(|e| (r, Some(e))),
            })
            .collect();
        let tables: Vec<usize> = (marked.iter())
            .filter(|m| m.1.is_none())
            .map(|m| m.0)
            .collect();
        let junk = |r, attno, typ, name: &str| TargetEntry {
            expr: crate::analyze::var(r, attno, typ, -1, 0),
            resno: 0,
            resname: Some(name.into()),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        };
        // (an inheritance parent's members aren't found by its ctid)
        epq_marks = (marked.iter().enumerate())
            .filter(|(_, m)| m.1.is_some() || !is_inh_parent(g.cat, &q.rte(m.0).kind))
            .map(|(i, m)| (m.0, i, m.1.is_some()))
            .collect();
        let id = |r: usize| marked.iter().position(|m| m.0 == r).unwrap() + 1;
        // expand_inherited_rtentry's tableoids of the parents go last, after
        // RETURNING's columns (the target's own row identity among them in
        // range table order, inherit.rs)
        let tableoids: Vec<TargetEntry> = (tables.iter())
            .filter(|&&r| is_inh_parent(g.cat, &q.rte(r).kind))
            .map(|&r| junk(r, -6, types::typoid::OID, &format!("tableoid{}", id(r))))
            .collect();
        let marks: Vec<TargetEntry> = (marked.into_iter().enumerate())
            .map(|(i, (r, copy))| match copy {
                None => junk(
                    r,
                    -1,
                    crate::exec::typeio::oid::TID,
                    &format!("ctid{}", i + 1),
                ),
                Some(expr) => TargetEntry {
                    expr,
                    resname: Some(format!("wholerow{}", i + 1)),
                    ..junk(r, -1, 0, "")
                },
            })
            .collect();
        // (a whole row stands for stock's whole-row Var, nulled by the
        // outer joins above its relation)
        let rows: Vec<&Expr> = (marks.iter())
            .filter(|t| matches!(t.expr, Expr::Row(_)))
            .map(|t| &t.expr)
            .collect();
        let ids = wholerow::var_ids(&rows);
        q.target_list.splice(at..at, marks);
        q.target_list.extend(tableoids);
        renumber_junk(&mut q.target_list);
        wholerow::remark(&mut q, &ids);
    }
    // preprocess_rowmarks + preprocess_targetlist: SELECT ... FOR UPDATE
    // reads each locked row's ctid, and an inheritance parent's member's
    // tableoid. ponytail: tables only (no views or subqueries in FROM).
    if q.command_type == CmdType::Select {
        // CheckValidRowMarkRel (execMain.c); `locked` are the relations a
        // locked view's query reads (markQueryForLocking)
        for rti in q
            .row_marks
            .iter()
            .map(|m| m.rti)
            .chain(q.locked.iter().copied())
        {
            if let RteKind::Relation { relkind, relid, .. } = q.rtable[rti - 1].kind {
                let what = match relkind {
                    b'S' => "sequence",
                    b't' => "TOAST relation",
                    b'm' => "materialized view",
                    _ => continue,
                };
                let name = g.cat.rel(relid).map_or("", |r| r.relname.as_str());
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot lock rows in %s \"%s\"", what, name
                ));
            }
        }
    }
    if q.command_type == CmdType::Select && !q.row_marks.is_empty() {
        let cat = g.cat;
        q.row_locking = true;
        q.row_marks.retain(|m| {
            matches!(
                q.rtable[m.rti - 1].kind,
                RteKind::Relation {
                    relkind: b'r' | b'p' | b'f',
                    ..
                }
            )
        });
        let junk = |rti, attno, typ, name: String| TargetEntry {
            expr: crate::analyze::var(rti, attno, typ, -1, 0),
            resno: 0,
            resname: Some(name),
            ressortgroupref: 0,
            resorigtbl: 0,
            resorigcol: 0,
            resjunk: true,
        };
        let tid = crate::exec::typeio::oid::TID;
        for (i, m) in q.row_marks.iter().enumerate() {
            // a foreign table's is ROW_MARK_COPY (select_rowmark_type: no
            // GetForeignRowMarkType): its whole row
            if let RteKind::Relation {
                relkind: b'f',
                relid,
                ..
            } = q.rte(m.rti).kind
            {
                let row = foreign_copy_mark(cat, relid, m.rti);
                q.target_list.push(TargetEntry {
                    expr: row,
                    resname: Some(format!("wholerow{}", i + 1)),
                    ..junk(m.rti, -1, tid, String::new())
                });
                continue;
            }
            q.target_list
                .push(junk(m.rti, -1, tid, format!("ctid{}", i + 1)));
        }
        // the other relations: an unlocked table's ctid (ROW_MARK_REFERENCE),
        // the whole row of one that isn't a table (ROW_MARK_COPY)
        let mut in_tree = Relids::default();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| rels_of(n, &mut in_tree));
        let mut marked: Vec<usize> = q.row_marks.iter().map(|m| m.rti).collect();
        for r in in_tree {
            if marked.contains(&r) {
                continue;
            }
            if let RteKind::Relation {
                relkind: b'r' | b'p',
                ..
            } = q.rte(r).kind
            {
                marked.push(r);
                let name = format!("ctid{}", marked.len());
                q.target_list.push(junk(r, -1, tid, name));
            } else if let Some(expr) = match q.rte(r).kind {
                // (a foreign table's: select_rowmark_type's ROW_MARK_COPY)
                RteKind::Relation {
                    relkind: b'f',
                    relid,
                    ..
                } => Some(foreign_copy_mark(cat, relid, r)),
                _ => copy_mark(cat, &q, r),
            } {
                marked.push(r);
                q.target_list.push(TargetEntry {
                    expr,
                    resname: Some(format!("wholerow{}", marked.len())),
                    ..junk(r, -1, 0, String::new())
                });
            }
        }
        // expand_inherited_rtentry adds the tableoids after all the ctids
        for (i, &r) in marked.iter().enumerate() {
            if is_inh_parent(cat, &q.rtable[r - 1].kind) {
                let oid = types::typoid::OID;
                q.target_list
                    .push(junk(r, -6, oid, format!("tableoid{}", i + 1)));
            }
        }
        renumber_junk(&mut q.target_list);
        // (a whole row stands for stock's whole-row Var, nulled by the
        // outer joins above its relation)
        let rows: Vec<&Expr> = (q.target_list.iter())
            .filter(|t| t.resjunk && matches!(t.expr, Expr::Row(_)))
            .filter(|t| {
                t.resname
                    .as_deref()
                    .is_some_and(|n| n.starts_with("wholerow"))
            })
            .map(|t| &t.expr)
            .collect();
        let ids = wholerow::var_ids(&rows);
        wholerow::remark(&mut q, &ids);
    }
    // (after the row marks: their whole rows are computed at the scans too)
    wholerow::scan_whole_rows(g.cat, &mut q);
    let merge =
        (q.command_type == CmdType::Merge).then(|| merge::transform_merge_to_join(g.cat, &mut q));
    // (not into a view with INSTEAD OF triggers: no EvalPlanQual there)
    if merge.is_some()
        && matches!(
            q.rte(q.result_relation).kind,
            RteKind::Relation {
                relkind: b'r' | b'p',
                ..
            }
        )
    {
        // preprocess_rowmarks for MERGE: the source's tables' ctids
        // (ROW_MARK_REFERENCE) and the whole rows of its other relations
        // (ROW_MARK_COPY), before the target's ctid. ponytail: not an
        // inheritance parent's (its members are scanned again).
        let mut in_tree = Relids::default();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| rels_of(n, &mut in_tree));
        let marks: Vec<(usize, Expr, bool)> = (in_tree.into_iter())
            .filter(|&r| r != q.result_relation && r != q.merge_target())
            .filter_map(|r| match q.rte(r).kind {
                RteKind::Relation {
                    relkind: b'r' | b'p',
                    ..
                } => (!is_inh_parent(g.cat, &q.rte(r).kind)).then(|| {
                    (
                        r,
                        crate::analyze::var(r, -1, crate::exec::typeio::oid::TID, -1, 0),
                        false,
                    )
                }),
                _ => copy_mark(g.cat, &q, r).map(|e| (r, e, true)),
            })
            .collect();
        epq_marks = (marks.iter().enumerate())
            .map(|(i, m)| (m.0, i, m.2))
            .collect();
        // (after the other Vars when the target's ctid comes first)
        let at = q.target_list.len() - usize::from(!merge.as_ref().is_some_and(|m| m.ctid_first));
        q.target_list.splice(
            at..at,
            marks.into_iter().map(|(_, expr, copy)| TargetEntry {
                expr,
                resno: 0,
                resname: Some(if copy { "wholerow" } else { "ctid" }.into()),
                ressortgroupref: 0,
                resorigtbl: 0,
                resorigcol: 0,
                resjunk: true,
            }),
        );
        renumber_junk(&mut q.target_list);
    }
    for e in q.rtable.iter_mut().flat_map(|r| &mut r.security_quals) {
        fold_consts(g.cat, e);
    }
    if g.env.is_some() {
        outerjoin::reduce_outer_joins(g.cat, &mut q);
        pullup::remove_useless_result_rtes(g.cat, &mut q);
        let sje = g.env.is_some_and(|e| e.enable.self_join_elimination);
        // (only security quals hold them: skip the copies and walks without any)
        let sec: Option<Vec<Vec<Expr>>> = (q.rtable.iter())
            .any(|r| !r.security_quals.is_empty())
            .then(|| q.rtable.iter().map(|r| r.security_quals.clone()).collect());
        analyzejoins::remove_useless_joins(g.cat, &mut q, sje);
        // the removed relations' InitPlans no one reads now
        let mut live = HashSet::default();
        if sec.is_some() {
            walk_query(&q, 0, &mut |e, _| {
                if let Expr::SubPlan(sp) = e {
                    live.insert(sp.plan_id);
                }
                true
            });
        }
        let dead = g.level_dead.last_mut().expect("level");
        for (r, quals) in q.rtable.iter().zip(sec.iter().flatten()) {
            if !r.security_quals.is_empty() {
                continue;
            }
            for e in quals {
                walk_expr(e, 0, &mut |e, _| {
                    if let Expr::SubPlan(sp) = e
                        && crate::explain::is_init_plan(sp)
                        && !live.contains(&sp.plan_id)
                        && !dead.iter().any(|d| d.plan_id == sp.plan_id)
                    {
                        dead.push((**sp).clone());
                    }
                    true
                });
            }
        }
    }
    wholerow::place_join_placeholders(&mut q, g.env.is_some());
    // (what the join search reads)
    if cfg!(debug_assertions) {
        crate::nodes::nullingrels::check(&q)?;
    }
    let minmax = planagg::preprocess_minmax_aggregates(g, &q)?;
    let (mut inh, inh_mid, mut union_parts) = expand_inherited_tables(g.cat, &mut q, g.env, flat)?;
    // a pulled-up UNION ALL leaf's outer references are Params too
    // (subquery_planner's preprocess_expression of the appendrels'
    // translated_vars, EXPRKIND_APPINFO)
    // matches src/backend/optimizer/plan/planner.c subquery_planner
    let union_leaves = union_parts.values_mut().flatten().map(|p| &mut p.leaf);
    for c in inh.values_mut().flatten().chain(union_leaves) {
        c.exprs.iter_mut().for_each(|e| replace_correlation(g, e));
    }
    let mut level_q = q;
    let q = &level_q;
    let mut p = Planner {
        cat: g.cat,
        q,
        g,
        needed: HashMap::default(),
        pushed: HashMap::default(),
        gates: HashMap::default(),
        phv_quals: HashMap::default(),
        phv_keys: HashMap::default(),
        members: (inh.iter())
            .flat_map(|(&p, cs)| cs.iter().map(move |c| (p, c)))
            .filter(|(_, c)| !inh.contains_key(&c.rti))
            .map(|(p, c)| (c.rti, (p, q.rte_relid(p), c.attmap.clone())))
            .collect(),
        or_sels: Vec::new(),
        pruned: 0,
        pruned_rtis: BTreeSet::new(),
        inh,
        inh_mid,
        upper_needed: HashMap::default(),
        attr_needed: HashMap::default(),
        join_order: JoinOrder::default(),
        phv_only: HashSet::default(),
        scan_only: HashSet::default(),
        want: None,
        presorted: false,
        total_table_pages: 0.0,
        join_wants: HashMap::default(),
        scan_paths: HashMap::default(),
        param_scans: HashMap::default(),
        param_inh: HashMap::default(),
        virt: HashMap::default(),
        run_conds,
        limit_hint: limit_hint.or(exists.then_some((None, Some(Some(1.0))))),
        scan_order: Vec::new(),
        join_inputs: Vec::new(),
        fdw_input: None,
        partial_paths: Vec::new(),
        group_ecs: Vec::new(),
        lone_quals: Vec::new(),
        partial: None,
        eager_inputs: Vec::new(),
        union_subs: HashMap::default(),
        pw_input: None,
        union_parts,
    };
    let cat = p.cat;

    // Whether each candidate below is over the cheapest input path.
    let mut cheap: Vec<bool> = Vec::new();
    let mut gathered = Vec::new();
    let cands = if let Some(op) = &q.set_operations {
        let body = match recursive {
            Some(wt) => p.recursive_union(op, wt)?,
            None => p.top_set_op(op)?,
        };
        vec![(
            Plan::Result {
                tlist: q.target_list.iter().map(|t| t.expr.clone()).collect(),
                qual: Vec::new(),
                child: Some(Box::new(Plan::SubqueryScan {
                    scanrelid: leftmost(op),
                    ncols: op.col_types.len(),
                    child: Box::new(body),
                    qual: Vec::new(),
                    level: None,
                    projects: false,
                    wholerow: false,
                })),
            },
            Some(Vec::new()),
            None,
        )]
    } else {
        p.collect_needed();
        // process_security_barrier_quals: a relation's securityQuals are
        // its first scan quals.
        let mut in_tree = Relids::default();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| rels_of(n, &mut in_tree));
        for &r in in_tree.iter() {
            let mut cs = Vec::new();
            for e in &q.rte(r).security_quals {
                conjuncts(e.clone(), &mut cs);
            }
            if !cs.is_empty() {
                p.pushed.entry(r).or_default().extend(cs);
            }
        }
        let mut top_quals = Vec::new();
        let search = p.join_search(&mut top_quals);
        if search.is_none()
            && let Some(w) = q.jointree.quals.clone()
        {
            let mut cs = Vec::new();
            conjuncts(w, &mut cs);
            if let [JoinNode::Rel(r)] = q.jointree.fromlist.as_slice()
                && q.rte(*r).security_quals.is_empty()
            {
                cs = equivclass::base_quals(cat, cs);
            }
            let mut nulls = BTreeSet::new();
            for n in &q.jointree.fromlist {
                nullable(n, &mut nulls);
            }
            for c in cs {
                let rels: Relids = c.vars().iter().map(|v| v.varno).collect();
                // A volatile qual without Vars isn't a one-time filter: it
                // runs per row of the lone FROM item (distribute_qual_to_rels).
                let lone = match q.jointree.fromlist.as_slice() {
                    [JoinNode::Rel(r)]
                        if rels.is_empty() && cost::func_volatility(cat, &c, b'v') =>
                    {
                        Some(*r)
                    }
                    _ => None,
                };
                // matches initsplan.c distribute_qual_to_rels: a
                // pseudoconstant of a lone FROM item is its restriction; an
                // appendrel's members each check it (set_append_rel_size)
                let gate = match q.jointree.fromlist.as_slice() {
                    [JoinNode::Rel(r)]
                        if rels.is_empty()
                            && lone.is_none()
                            && !is_const_false(&c)
                            && p.inh.contains_key(r) =>
                    {
                        Some(*r)
                    }
                    _ => None,
                };
                if let Some(r) = gate {
                    p.gates.entry(r).or_default().push(c);
                    continue;
                }
                match rels.first().copied().or(lone) {
                    Some(r) if (rels.len() == 1 || lone.is_some()) && !nulls.contains(&r) => {
                        p.pushed.entry(r).or_default().push(c)
                    }
                    _ => top_quals.push(c),
                }
            }
        }
        p.prepare_scans();

        let mut child: Option<Plan> = None;
        let searched = search.is_some();
        if let Some(s) = search {
            child = Some(p.plan_join_search(s)?);
        }
        // (the relations joined so far)
        let mut done = BTreeSet::new();
        for n in q.jointree.fromlist.iter().filter(|_| !searched) {
            // A function reading earlier FROM items (LATERAL) runs per row of
            // the join so far.
            if let JoinNode::Rel(rti) = n
                && let RteKind::TableFunc(tf) = &q.rte(*rti).kind
                && tf.is_lateral()
            {
                child = Some(Plan::TableFuncScan {
                    scanrelid: *rti,
                    tf: tf.clone(),
                    qual: p.pushed.remove(rti).unwrap_or_default(),
                    child: child.map(Box::new),
                });
                continue;
            }
            if let JoinNode::Rel(rti) = n
                && let RteKind::Function { functions, .. } = &q.rte(*rti).kind
                && functions
                    .iter()
                    .any(|f| f.funcexpr.vars().iter().any(|v| v.varno != *rti))
            {
                let RteKind::Function {
                    functions,
                    ordinality,
                } = q.rte(*rti).kind.clone()
                else {
                    unreachable!()
                };
                child = Some(Plan::FunctionScan {
                    scanrelid: *rti,
                    functions,
                    ordinality,
                    qual: p.pushed.remove(rti).unwrap_or_default(),
                    child: child.map(Box::new),
                });
                continue;
            }
            let (sub, params) = p.join_node(n)?;
            let mut rrels = BTreeSet::new();
            rels_of(n, &mut rrels);
            let lrels = done.clone();
            done.extend(rrels.iter().copied());
            child = Some(match child {
                None if params.is_empty() => sub,
                None => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "LATERAL reference with nothing to its left"
                    ));
                }
                Some(outer) => p.with_phvs(
                    Plan::NestLoop {
                        jointype: JoinType::Inner,
                        outer: Box::new(outer),
                        inner: Box::new(sub),
                        joinqual: Vec::new(),
                        qual: Vec::new(),
                        params,
                        size: None,
                        inner_unique: None,
                    },
                    &lrels,
                    &rrels,
                ),
            });
        }
        // A constant FALSE (or NULL) WHERE empties the whole FROM list
        // (relation_excluded_by_constraints → a dummy rel).
        if let Some(c) = &child
            && top_quals.iter().any(is_const_false)
        {
            let mut relids = BTreeSet::new();
            q.jointree
                .fromlist
                .iter()
                .for_each(|n| rels_of(n, &mut relids));
            // (one relation: the qual is its own, so it prunes every
            // partition, prune_append_rel_partitions)
            if let [rti] = *relids.iter().copied().collect::<Vec<_>>()
                && matches!(q.rte(rti).kind, RteKind::Relation { relkind: b'p', .. })
                && p.g.env.is_some_and(|e| e.enable.partition_pruning)
            {
                p.note_all_pruned(rti);
            }
            child = Some(dummy(c, relids));
            top_quals.clear();
        }
        // create_degenerate_grouping_paths: HAVING without GROUP BY or
        // aggregates yields one row (or none) and never reads the input.
        let plain = !degenerate_grouping(q)
            && !q.has_aggs
            && q.group_clause.is_empty()
            && q.having_qual.is_none()
            && q.grouping_sets.is_empty()
            && q.distinct_clause.is_empty()
            && !q.has_window_funcs;
        let cands = if degenerate_grouping(q) {
            vec![(
                Plan::Result {
                    tlist: q.target_list.iter().map(|t| t.expr.clone()).collect(),
                    qual: q.having_qual.iter().cloned().collect(),
                    child: None,
                },
                Some(Vec::new()),
            )]
        } else if q.has_aggs
            || !q.group_clause.is_empty()
            || q.having_qual.is_some()
            || !q.grouping_sets.is_empty()
        {
            let inputs = p.input_paths(child, searched);
            let eager = std::mem::take(&mut p.eager_inputs);
            let mut cands = p.agg(inputs, top_quals, eager)?;
            // create_minmaxagg_path: competes with the plain aggregate (added
            // first: the old path wins a cost tie)
            if let Some(mm) = &minmax {
                let mut qual = Vec::new();
                if let Some(h) = &q.having_qual {
                    conjuncts(planagg::replace_aggs(h, mm), &mut qual);
                }
                let tlist = (q.target_list.iter())
                    .map(|t| planagg::replace_aggs(&t.expr, mm))
                    .collect();
                let plan = Plan::Result {
                    tlist,
                    qual,
                    child: None,
                };
                cands.insert(0, (plan, Some(Vec::new())));
            }
            cands
        } else if !q.distinct_clause.is_empty() && !q.has_window_funcs {
            // DISTINCT over each input path (create_final_distinct_paths)
            let tlist: Vec<Expr> = q.target_list.iter().map(|t| t.expr.clone()).collect();
            if !searched {
                gathered = p.partial_distinct(&tlist, &top_quals)?;
            }
            let mut cands = Vec::new();
            for (i, (child, keys)) in p.input_paths(child, searched).into_iter().enumerate() {
                let order = if keys.is_empty() {
                    p.scan_order.clone()
                } else {
                    p.clauses_of(&keys)
                };
                let plan = Plan::Result {
                    tlist: tlist.clone(),
                    qual: top_quals.clone(),
                    child: child.map(Box::new),
                };
                cands.push((plan, Some(order)));
                cheap.push(i == 0);
            }
            cands
        } else if q.has_window_funcs {
            // create_window_paths: from the cheapest total path and
            // those sorted (partly) for the first window
            let tlist: Vec<Expr> = q.target_list.iter().map(|t| t.expr.clone()).collect();
            let mut cands = Vec::new();
            for (i, (child, keys)) in p.input_paths(child, searched).into_iter().enumerate() {
                let order = if i == 0 && keys.is_empty() {
                    p.scan_order.clone()
                } else {
                    p.clauses_of(&keys)
                };
                let plan = Plan::Result {
                    tlist: tlist.clone(),
                    qual: top_quals.clone(),
                    child: child.map(Box::new),
                };
                cands.push((plan, Some(order)));
                cheap.push(i == 0);
            }
            cands
        } else {
            vec![(
                Plan::Result {
                    tlist: q.target_list.iter().map(|t| t.expr.clone()).collect(),
                    qual: top_quals,
                    child: child.map(Box::new),
                },
                Some(p.scan_order.clone()),
            )]
        };
        let mut out = Vec::new();
        for (mut plan, mut hashed) in cands {
            if q.has_window_funcs {
                let (w, order) = p.windows(plan, hashed.unwrap_or_default())?;
                plan = w;
                hashed = Some(order);
            }
            let (mut plan, post) = make_sort_input_target(cat, q, plan);
            // (an INSERT's columns it doesn't give are a projection too,
            // over a SELECT stock can't pull up: ours never pulls it up)
            let kept_insert_select = q.command_type == CmdType::Insert
                && matches!(q.jointree.fromlist.as_slice(), [JoinNode::Rel(r)]
                    if matches!(&q.rte(*r).kind, RteKind::Subquery(sq)
                        if !sublinks::is_simple(cat, sq)));
            if q.command_type == CmdType::Select || kept_insert_select {
                // the top target list's junk columns (create_plan's
                // apply_tlist_labeling reaches the scan through the Sort,
                // Unique and Limit sharing its target list)
                let junk = post.is_none() && q.target_list.iter().any(|t| t.resjunk);
                mark_projecting_scan(&mut plan, junk);
            }
            let mut plan = p.push_target(project_set(cat, plan)?);
            // (several empty grouping sets: an Append of one Result per set)
            if let Some(n @ 2..) = degenerate_sets(q)
                && let Plan::Result { child: None, .. } = &plan
            {
                plan = Plan::Append {
                    children: vec![plan; n],
                    apprelid: 0,
                    relid: 0,
                    cols: Vec::new(),
                    prune: Vec::new(),
                    merge: Vec::new(),
                    exprs: Vec::new(),
                    ordered: false,
                    parallel: 0,
                    aware: None,
                };
            }
            // apply_scanjoin_target_to_paths: a parallel-safe final target
            // is computed below the Gather, in the workers (ponytail: not
            // below a Gather Merge, whose Sort can't project, unless it
            // sorts on computed keys the target has)
            if plain
                && post.is_none()
                && matches!(&plan, Plan::Result { child: Some(c), .. }
                    if matches!(&**c, Plan::Gather { merge, exprs, .. }
                        if merge.is_empty() || !exprs.is_empty()))
            {
                plan = project_below_gather(cat, plan);
            }
            out.push((plan, hashed, post));
        }
        out
    };
    let mut finished = Vec::new();
    for (i, (plan, hashed, post)) in cands.into_iter().enumerate() {
        let cheapest = cheap.get(i).copied().unwrap_or(true);
        finished.extend(p.finish_upper(plan, hashed, cheapest, post.as_ref())?);
    }
    // the final DISTINCT over the partial DISTINCT's Gathers
    for (plan, by, cheapest) in gathered {
        finished.extend(p.finish_upper(plan, by, cheapest, None)?);
    }
    let mut plan = if finished.len() == 1 {
        finished.pop().unwrap()
    } else {
        p.cheapest_plan(finished)
    };
    if q.command_type != CmdType::Select {
        let RteKind::Relation { relid, relkind, .. } = q.rte(q.result_relation).kind else {
            unreachable!()
        };
        // make_modifytable: GetFdwRoutineByRelId (CheckValidResultRel's
        // errors come at executor start, `fdw::check_result_rels`)
        if relkind == b'f' {
            crate::fdw::routine_by_relid(cat, relid)?;
        }
        let mut children = p.inh.remove(&q.result_relation).unwrap_or_default();
        let nx = crate::analyze::returning_extras(
            q.result_relation,
            q.returning_list.iter().map(|t| &t.expr),
        )
        .len();
        let mut row = modify_row_layout(&q.target_list, nx);
        // (the dummy target's scan computing its `wholerow` PlaceHolderVar,
        // `virtual_scan`, the projection pushed into it: the projection)
        if !children.is_empty()
            && let Plan::Append {
                apprelid,
                children: kids,
                cols,
                ..
            } = &mut plan
            && *apprelid == q.result_relation
            && cols.is_empty()
            && let [Plan::Result { child: Some(c), .. }] = kids.as_slice()
            && matches!(&**c, Plan::Dummy { .. })
        {
            plan = kids.pop().unwrap();
        }
        if !children.is_empty()
            && matches!(
                q.command_type,
                CmdType::Update | CmdType::Delete | CmdType::Merge
            )
            && let Plan::Result {
                tlist,
                child: Some(c),
                ..
            } = &mut plan
            && matches!(&**c, Plan::Dummy { relids, .. } if relids.len() == 1)
            && tlist.len() == q.target_list.len()
        {
            // grouping_planner: every member was excluded, so the parent is
            // the one target. Its row identity columns: a partitioned
            // table's (all partitions pruned, expand_partitioned_rtentry)
            // are its own ctid; an inheritance tree's are NULL (setrefs.c,
            // ROWID_VARs of a childless Result), without a ctid when no
            // member is a table (add_row_identity_columns).
            // ponytail: with tables and foreign members, stock orders the
            // NULLs by the members' order; here ctid comes first
            let pruned = relkind == b'p' && p.g.env.is_some_and(|e| e.enable.partition_pruning);
            let no_ctid =
                (children.iter()).all(|c| cat.rel(c.relid).is_some_and(|r| r.relkind == b'f'));
            children.clear();
            let rowid = |name: &str| {
                (q.target_list.iter()).position(|t| t.resjunk && t.resname.as_deref() == Some(name))
            };
            if let Some(w) = rowid("wholerow") {
                tlist[w] = crate::analyze::null_const(2249);
            }
            if let (Some(oid), Some(ctid)) = (rowid("tableoid"), rowid("ctid")) {
                let drop = match pruned {
                    true => Some(oid),
                    false => {
                        tlist[oid] = crate::analyze::null_const(26);
                        tlist[ctid] = crate::analyze::null_const(27);
                        no_ctid.then_some(ctid)
                    }
                };
                if let Some(i) = drop {
                    tlist.remove(i);
                    let mut tl = q.target_list.clone();
                    tl.remove(i);
                    row = modify_row_layout(&tl, nx);
                }
            }
        }
        // make_modifytable: the foreign members' routines, and its refusal
        // of MERGE on one
        for c in children
            .iter()
            .filter(|c| cat.rel(c.relid).is_some_and(|r| r.relkind == b'f'))
        {
            crate::fdw::routine_by_relid(cat, c.relid)?;
            if q.command_type == CmdType::Merge {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "cannot execute MERGE on relation \"%s\"",
                    cat.rel(c.relid).map_or("", |r| r.relname.as_str())
                )
                .detail(crate::tablecmds::relkind_detail(b'f'), vec![]));
            }
        }
        let attnums: Vec<i16> = match q.command_type {
            CmdType::Merge => Vec::new(),
            _ => (q.target_list.iter())
                .filter(|t| !t.resjunk || q.command_type == CmdType::Insert)
                .map(|t| t.resno)
                .collect(),
        };
        foreign_direct_plan(cat, q, relid, &children, &mut plan)?;
        let fdw_modify = foreign_modify_plans(cat, q, relid, &children)?;
        plan = Plan::ModifyTable {
            operation: q.command_type,
            relid,
            rti: q.result_relation,
            attnums,
            fdw_modify,
            row,
            epq_marks,
            returning: q.returning_list.iter().map(|t| t.expr.clone()).collect(),
            child: Box::new(plan),
            children,
            on_conflict: match &q.on_conflict {
                Some(oc) => Some(Box::new(OnConflictPlan {
                    action: oc.action,
                    arbiters: infer_arbiter_indexes(cat, relid, oc)?,
                    excl_rel_index: oc.excl_rel_index,
                    set: oc.set.clone(),
                    where_clause: oc.where_clause.clone(),
                    lock_strength: oc.lock_strength,
                })),
                None => None,
            },
            merge: merge.map(Box::new),
            wcos: q.with_check_options.clone(),
            returning_aliases: Box::new([
                q.returning_old_alias.clone(),
                q.returning_new_alias.clone(),
            ]),
        };
    }
    p.g.last_reltarget = std::mem::take(&mut p.upper_needed);
    p.g.last_phv_rels = phv_rels;
    p.g.last_attr_needed = std::mem::take(&mut p.attr_needed);
    p.g.last_join_order = std::mem::take(&mut p.join_order);
    p.g.last_members = std::mem::take(&mut p.members);
    p.g.last_or_sels = std::mem::take(&mut p.or_sels);
    p.g.last_pruned = p.pruned;
    p.g.last_pruned_rtis = std::mem::take(&mut p.pruned_rtis);
    drop(p);
    Ok((plan, std::mem::take(&mut level_q.rtable)))
}

/// plancat.c `infer_arbiter_indexes`: the unique indexes of `relid` that
/// the ON CONFLICT clause names (empty for DO NOTHING without a target:
/// every unique index arbitrates). The elements' expressions are compared
/// as written, not simplified, and a partial index needs the same
/// predicate (not just an implied one).
fn infer_arbiter_indexes(
    cat: &CatalogSnapshot,
    relid: storage::Oid,
    oc: &OnConflictExpr,
) -> Result<Vec<storage::Oid>> {
    use crate::nodes::out::node_to_string;
    if oc.arbiter_elems.is_empty() && oc.constraint == 0 {
        return Ok(Vec::new());
    }
    // The index expressions' Vars are those of table 1.
    fn table_one(e: &mut Expr) {
        if let Expr::Var(v) = e {
            v.varno = 1;
        }
        for c in e.children_mut() {
            table_one(c);
        }
    }
    fn as_table_one(e: &Expr) -> String {
        let mut e = e.clone();
        table_one(&mut e);
        node_to_string(&e)
    }
    // RelationGetIndexExpressions / RelationGetIndexPredicate:
    // eval_const_expressions, as the ON CONFLICT clause had
    // clauses.c simplify COALESCE: arguments after a NOT NULL column of
    // the target (or a non-null constant) are never reached
    fn notnull_coalesce(cat: &CatalogSnapshot, relid: storage::Oid, e: &mut Expr) {
        for c in e.children_mut() {
            notnull_coalesce(cat, relid, c);
        }
        if let Expr::Coalesce(c) = e {
            let nonnull = |a: &Expr| match a {
                Expr::Const(k) => k.value.is_some(),
                Expr::Var(v) => {
                    v.varlevelsup == 0
                        && v.varattno > 0
                        && cat
                            .attribute(relid, v.varattno)
                            .is_some_and(|a| cat.att_not_null_valid(a))
                }
                _ => false,
            };
            if let Some(i) = c.args.iter().position(nonnull) {
                c.args.truncate(i + 1);
            }
            if c.args.len() == 1 && c.args[0].typ() == c.coalescetype {
                *e = c.args.pop().expect("one argument");
            }
        }
    }
    let folded = |mut e: Expr| {
        fold_consts(cat, &mut e);
        notnull_coalesce(cat, relid, &mut e);
        table_one(&mut e);
        e
    };
    let mut elems = oc.arbiter_elems.clone();
    for el in &mut elems {
        notnull_coalesce(cat, relid, &mut el.expr);
    }
    let mut infer_attrs: Vec<i16> = Vec::new();
    let mut infer_exprs: Vec<String> = Vec::new();
    for el in &elems {
        match &el.expr {
            Expr::Var(v) if v.varattno == 0 => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "whole row unique index inference specifications are not supported"
                ));
            }
            Expr::Var(v) => {
                if !infer_attrs.contains(&v.varattno) {
                    infer_attrs.push(v.varattno)
                }
            }
            e => infer_exprs.push(as_table_one(e)),
        }
    }
    infer_attrs.sort_unstable();
    let from_constraint = if oc.constraint != 0 {
        let c = cat.constraint(oc.constraint).unwrap();
        if c.conindid == 0 {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "constraint in ON CONFLICT clause has no associated index"
            ));
        }
        Some(c.conindid)
    } else {
        None
    };
    let mut results: Vec<storage::Oid> = Vec::new();
    let mut indexes: Vec<&catalog::PgIndex> = cat.indexes_of(relid).collect();
    indexes.sort_by_key(|i| i.indexrelid);
    let partitioned = cat.rel(relid).is_some_and(|r| r.relkind == b'p');
    for ind in indexes {
        if !ind.indisready || (partitioned && !ind.indisvalid) {
            continue;
        }
        if let Some(ci) = from_constraint {
            if ind.indexrelid == ci {
                if ind.indisexclusion && oc.action != OnConflictKind::Nothing {
                    return Err(error!(
                        sqlstate::WRONG_OBJECT_TYPE,
                        "%s not supported with exclusion constraints",
                        if oc.action == OnConflictKind::Update {
                            "ON CONFLICT DO UPDATE"
                        } else {
                            "ON CONFLICT DO SELECT"
                        }
                    ));
                }
                results.push(ind.indexrelid);
            }
            continue;
        }
        if !ind.indisunique || ind.indisexclusion {
            continue;
        }
        let idx_exprs: Vec<Expr> = match &ind.indexprs {
            Some(s) => crate::nodes::read::string_to_list(s)?
                .into_iter()
                .map(folded)
                .collect(),
            None => Vec::new(),
        };
        let mut next_expr = idx_exprs.iter();
        let mut idx_attrs: Vec<i16> = Vec::new();
        let mut idx_nonvar: Vec<String> = Vec::new();
        for k in 0..ind.indnkeyatts as usize {
            let a = ind.indkey[k];
            if a == 0 {
                let e = next_expr.next();
                match e {
                    Some(Expr::Var(v)) if v.varattno > 0 => idx_attrs.push(v.varattno),
                    Some(e) => idx_nonvar.push(as_table_one(e)),
                    None => {}
                }
            } else {
                idx_attrs.push(a);
            }
        }
        idx_attrs.sort_unstable();
        idx_attrs.dedup();
        if idx_attrs != infer_attrs {
            continue;
        }
        // infer_collation_opclass_match, and each expression element must
        // be one the index has
        let mut ok = true;
        for el in &elems {
            if el.infercollid != 0 || el.inferopclass != 0 {
                let this = match &el.expr {
                    Expr::Var(v) => Some(v.varattno),
                    _ => None,
                };
                let mut exprs = idx_exprs.iter();
                let mut hit = false;
                for k in 0..ind.indnkeyatts as usize {
                    let a = ind.indkey[k];
                    let matches = if a == 0 {
                        let e = exprs.next();
                        match (e, this) {
                            (Some(Expr::Var(v)), Some(t)) => v.varattno == t,
                            (Some(e), None) => as_table_one(e) == as_table_one(&el.expr),
                            _ => false,
                        }
                    } else {
                        this == Some(a)
                    };
                    if matches
                        && (el.infercollid == 0 || ind.indcollation.get(k) == Some(&el.infercollid))
                        && (el.inferopclass == 0 || ind.indclass.get(k) == Some(&el.inferopclass))
                    {
                        hit = true;
                        break;
                    }
                }
                if !hit {
                    ok = false;
                    break;
                }
            } else if !matches!(el.expr, Expr::Var(_))
                && !idx_exprs
                    .iter()
                    .any(|e| as_table_one(e) == as_table_one(&el.expr))
            {
                ok = false;
                break;
            }
        }
        if !ok {
            continue;
        }
        // every index expression must be named
        if idx_nonvar.iter().any(|e| !infer_exprs.contains(e)) {
            continue;
        }
        // partial index: its predicate must be implied by the WHERE of the
        // ON CONFLICT (predicate_implied_by)
        if let Some(p) = &ind.indpred {
            let mut have = Vec::new();
            if let Some(w) = &oc.arbiter_where {
                conjuncts(folded(w.clone()), &mut have);
            }
            let mut need = Vec::new();
            conjuncts(folded(crate::nodes::read::string_to_node(p)?), &mut need);
            if !indxpath::implied_by_list(cat, &need, &have) {
                continue;
            }
        }
        results.push(ind.indexrelid);
    }
    let valid = results
        .iter()
        .any(|&o| cat.index(o).is_some_and(|i| i.indisvalid));
    if !valid {
        return Err(error!(
            sqlstate::INVALID_COLUMN_REFERENCE,
            "there is no unique or exclusion constraint matching the ON CONFLICT specification"
        ));
    }
    Ok(results)
}

/// Sort keys over the target list positions of `clauses`.
fn sort_keys(
    cat: &CatalogSnapshot,
    tlist: &[TargetEntry],
    clauses: &[&SortGroupClause],
) -> Result<Vec<SortKey>> {
    clauses
        .iter()
        .map(|sc| {
            if sc.sortop == 0 {
                // ponytail: such types (equality but no btree ordering)
                // need hashing.
                return Err(crate::analyze::not_supported(
                    "DISTINCT of a type that cannot be sorted",
                ));
            }
            let mut col = sort_group_col(tlist, sc);
            let coll = tlist[col].expr.collation();
            // prepare_sort_from_pathkeys: the first tlist item matching the
            // key's EC member, relabels stripped (find_ec_member_matching_expr)
            if let Expr::Relabel(r) = &tlist[col].expr
                && let Expr::Var(_) = cost::strip(&r.arg)
            {
                let key = cost::strip(&r.arg);
                col = (tlist.iter())
                    .position(|t| cost::strip(&t.expr) == key)
                    .unwrap_or(col);
            }
            let k = sort_key(cat, sc, col, Some(coll))?;
            Ok(k)
        })
        .collect()
}

struct Planner<'a, 'g> {
    cat: &'a CatalogSnapshot,
    q: &'a Query,
    g: &'a mut Glob<'g>,
    /// Attnums used per relation rtindex.
    needed: HashMap<usize, BTreeSet<i16>>,
    /// WHERE conjuncts pushed into each base relation's scan.
    pushed: HashMap<usize, Vec<Expr>>,
    /// An appendrel's pseudoconstant WHERE conjuncts (its
    /// `baserestrictinfo`'s): checked by a gating Result over each member
    /// (`set_append_rel_size` → `create_scan_plan`'s `create_gating_plan`).
    gates: HashMap<usize, Vec<Expr>>,
    /// The `pushed` quals that compute the relation's own PlaceHolderVars
    /// (expanded): never index conditions, since the PHV references the
    /// relation itself (`right_relids` includes `ph_eval_at`).
    phv_quals: HashMap<usize, Vec<Expr>>,
    /// A table computing lateral PlaceHolderVars: its Memoize cache keys,
    /// its quals' parameters then the PlaceHolderVars' lateral references
    /// (joinpath.c `extract_lateral_vars_from_PHVs`).
    phv_keys: HashMap<usize, Vec<Expr>>,
    /// The member tables of each inheritance parent (`append_rel_list`).
    inh: HashMap<usize, Vec<InhChild>>,
    /// A partitioned table's sub-partitioned partitions (at any depth),
    /// over its columns: range table entries, not scanned.
    inh_mid: HashMap<usize, Vec<InhChild>>,
    /// [`Level::members`].
    members: InhMembers,
    /// [`Level::or_sels`].
    or_sels: OrSels,
    /// [`Level::pruned`].
    pruned: usize,
    /// [`Level::pruned_rtis`].
    pruned_rtis: BTreeSet<usize>,
    /// Attnums used above each relation's scan (`reltarget`).
    upper_needed: HashMap<usize, AttSet>,
    /// [`Level::attr_needed`].
    attr_needed: AttrNeeded,
    /// [`Level::join_order`].
    join_order: JoinOrder,
    /// The columns only join PlaceHolderVars read above the scans: the
    /// join computing them doesn't return them.
    phv_only: HashSet<(usize, i16)>,
    /// The columns only their scans' own quals read.
    scan_only: HashSet<(usize, i16)>,
    /// The ORDER BY / LIMIT a lone table's scan may satisfy.
    want: Option<(usize, indxpath::Want)>,
    /// That scan returns the rows in ORDER BY order.
    presorted: bool,
    /// `total_table_pages`.
    total_table_pages: f64,
    /// Per relation of a join search: the orders its scan paths could
    /// usefully have (ORDER BY's, a merge join's).
    join_wants: HashMap<usize, indxpath::Want>,
    /// The scan paths of such a relation (`indxpath::scan_paths`).
    scan_paths: HashMap<usize, indxpath::ScanPaths>,
    /// Such a relation's table, scan columns and restriction clauses, for
    /// its parameterized scans.
    param_scans: HashMap<usize, (Oid, Vec<i16>, Vec<Expr>)>,
    /// An inheritance parent's such members' scans, and its restriction
    /// clauses, for its parameterized Appends.
    param_inh: HashMap<usize, (Vec<inherit::MemberScan>, Vec<Expr>)>,
    /// Per relation: its output columns and the VIRTUAL ones among them
    /// that its scan computes ([`Planner::virtual_scan`]).
    virt: HashMap<usize, VirtScan>,
    /// Run conditions on the window functions of output columns.
    run_conds: Vec<(usize, wincond::RunCond)>,
    /// Plan for these rows when the query has no LIMIT of its own (an
    /// EXISTS subquery: its first row, like a LIMIT 1).
    limit_hint: Option<cost::LimitArgs>,
    /// The ORDER BY / window clauses the lone FROM item's rows come
    /// sorted on (its path's pathkeys, `convert_subquery_pathkeys` for a
    /// subquery).
    scan_order: Vec<SortGroupClause>,
    /// A join search's final paths for a grouped or DISTINCT query,
    /// cheapest total first, with their pathkeys as the upper query's.
    join_inputs: Vec<(Plan, Vec<indxpath::PathKey>)>,
    /// The join search's top relation's foreign join (its wrapper's
    /// Foreign Scan), whether or not it is one of `join_inputs`.
    fdw_input: Option<Plan>,
    /// The lone table's partial paths with their pathkeys, cheapest
    /// first (its `partial_pathlist`, for partial aggregation).
    partial_paths: Vec<(Plan, Vec<indxpath::PathKey>)>,
    /// The top join domain's equivalence classes: their members and
    /// btree opfamilies.
    /// (members, opfamilies, collation): a key matches a class only under
    /// its collation (nondeterministic equality isn't the key's)
    group_ecs: Vec<(Vec<Expr>, Vec<Oid>, Oid)>,
    /// A grouped query's restriction clauses of FROM tables no outer join
    /// nulls (the keys they make constant are redundant).
    lone_quals: Vec<Expr>,
    /// The lone FROM table's partial path (a parallel seq scan), for
    /// partial aggregation.
    partial: Option<Plan>,
    /// A join search's grouped paths (eager aggregation: partially
    /// aggregated rows), cheapest first, with their pathkeys.
    eager_inputs: Vec<(Plan, Vec<indxpath::PathKey>)>,
    /// A UNION ALL appendrel's subquery members, planned: their Subquery
    /// Scans by member range table index (cheapest first, then sorted
    /// ones), with their pathkeys.
    union_subs: HashMap<usize, Vec<(Plan, Vec<indxpath::PathKey>)>>,
    /// A partitionwise join search's top join: the Append of its child
    /// joins' cheapest paths (each projected to its columns), its
    /// partition key expressions (`partexprs`) and their collations, for
    /// partitionwise aggregation; and each live child join's grouped
    /// plans (eager aggregation, as `eager_inputs`, projected the same).
    #[allow(clippy::type_complexity)]
    pw_input: Option<(
        Plan,
        Vec<Vec<Expr>>,
        Vec<Oid>,
        Vec<Vec<(Plan, Vec<indxpath::PathKey>)>>,
    )>,
    /// The partitioned leaves of each UNION ALL appendrel.
    union_parts: inherit::UnionParts,
}

/// A scan's output attnums, and the VIRTUAL columns among them with their
/// expressions.
type VirtScan = (Vec<i16>, Vec<(i16, Expr)>);

/// A bit of `eval_const_expressions`: immutable built-in functions and
/// operators of constants, relabeled constants and ARRAY[...] of
/// constants become constants (bottom up). A call that fails is left for
/// the executor.
///
/// ponytail: only scan quals are folded, and only calls with a built-in,
/// context-free implementation.
pub(crate) fn fold_consts(cat: &CatalogSnapshot, e: &mut Expr) {
    for c in e.children_mut() {
        fold_consts(cat, c);
    }
    let all_const = |args: &[Expr]| args.iter().all(|a| matches!(a, Expr::Const(_)));
    let (funcid, args, typ, coll) = match &*e {
        Expr::Func(f) if !f.funcretset && all_const(&f.args) => {
            (f.funcid, &f.args, f.funcresulttype, f.funccollid)
        }
        Expr::Op(o) if o.kind == OpKind::Op && !o.opretset && all_const(&o.args) => {
            (o.opfuncid, &o.args, o.opresulttype, o.opcollid)
        }
        Expr::Relabel(r) => {
            if let Expr::Const(c) = &*r.arg {
                *e = Expr::Const(Const {
                    consttype: r.resulttype,
                    consttypmod: r.resulttypmod,
                    constcollid: r.resultcollid,
                    ..c.clone()
                });
            }
            return;
        }
        // COALESCE whose first non-NULL-constant argument is a constant
        Expr::Coalesce(c) => {
            let first = c
                .args
                .iter()
                .find(|a| !matches!(a, Expr::Const(k) if k.value.is_none()));
            if let Some(k @ Expr::Const(_)) = first {
                *e = k.clone();
            }
            return;
        }
        Expr::NullTest(n) if !n.argisrow && matches!(*n.arg, Expr::Const(_)) => {
            let Expr::Const(k) = &*n.arg else {
                unreachable!()
            };
            let isnull = k.value.is_none();
            *e = clauses::bool_const(Some(match n.nulltesttype {
                parser::ast::NullTestType::IsNull => isnull,
                parser::ast::NullTestType::IsNotNull => !isnull,
            }));
            return;
        }
        Expr::Array(a) if !a.multidims && all_const(&a.elements) => {
            let Ok(elem) = crate::exec::typeio::elem_info(cat, a.element_typeid) else {
                return;
            };
            let items = a
                .elements
                .iter()
                .map(|x| match x {
                    Expr::Const(c) => c.value.clone(),
                    _ => None,
                })
                .collect();
            let value = types::array::Array::from_items(a.element_typeid, items).encode(&elem);
            *e = Expr::Const(Const {
                consttype: a.array_typeid,
                consttypmod: -1,
                constcollid: a.array_collid,
                constlen: -1,
                value: Some(value),
                location: a.location,
            });
            return;
        }
        _ => return,
    };
    let Some(p) = cat.proc(funcid) else { return };
    if p.provolatile != b'i' || args.len() != p.pronargs as usize {
        return;
    }
    let vals: Vec<Option<types::Datum>> = args
        .iter()
        .map(|a| match a {
            Expr::Const(c) => c.value.clone(),
            _ => None,
        })
        .collect();
    let value = if vals.iter().any(|v| v.is_none()) {
        if !p.proisstrict {
            return;
        }
        None
    } else {
        let Some(f) = cat.support(funcid) else { return };
        let vals: Vec<types::Datum> = vals.into_iter().flatten().collect();
        match f.call(&vals) {
            Ok(d) => Some(d),
            Err(_) => return,
        }
    };
    let typmod = e.typmod();
    *e = Expr::Const(Const {
        consttype: typ,
        consttypmod: typmod,
        constcollid: coll,
        constlen: cat.typ(typ).map_or(-1, |t| t.typlen),
        value,
        location: Loc(-1),
    });
}

/// get_relation_info's second eval_const_expressions of index expressions
/// and predicates, for what the planner's `root` adds: `col IS [NOT] NULL`
/// of a NOT NULL column of table `rti` is constant, and AND/OR drop the
/// constants.
// ponytail: ignores that attnotnull is per-inheritance-level (stock needs
// !inh or a partitioned table); fine for the indexes of plain tables.
pub(crate) fn reduce_nulltests(
    cat: &CatalogSnapshot,
    relid: storage::Oid,
    rti: usize,
    e: &mut Expr,
) {
    for c in e.children_mut() {
        reduce_nulltests(cat, relid, rti, c);
    }
    let is_const_bool = |x: &Expr, v: bool| {
        matches!(x, Expr::Const(k) if k.consttype == types::typoid::BOOL
            && k.value.as_ref().is_some_and(|d| d.as_bool() == v))
    };
    match e {
        Expr::NullTest(n) if !n.argisrow => {
            if let Expr::Var(v) = &*n.arg
                && v.varlevelsup == 0
                && v.varno == rti
                && v.varattno > 0
                && cat
                    .attribute(relid, v.varattno)
                    .is_some_and(|a| cat.att_not_null_valid(a))
            {
                *e = clauses::bool_const(Some(
                    n.nulltesttype == parser::ast::NullTestType::IsNotNull,
                ));
            }
        }
        Expr::Bool(b) if matches!(b.boolop, BoolExprType::And | BoolExprType::Or) => {
            let and = b.boolop == BoolExprType::And;
            let (neutral, absorbing) = (and, !and);
            if let Some(k) = b.args.iter().find(|a| is_const_bool(a, absorbing)) {
                *e = k.clone();
                return;
            }
            b.args.retain(|a| !is_const_bool(a, neutral));
            match b.args.len() {
                0 => *e = clauses::bool_const(Some(and)),
                1 => *e = b.args.pop().expect("one argument"),
                _ => {}
            }
        }
        _ => {}
    }
}

/// A relation's restriction clauses in `baserestrictinfo` order: the
/// mergejoinable equalities (which become EquivalenceClasses) after the
/// rest, as `generate_base_implied_equalities` puts them back.
fn ec_order(cat: &CatalogSnapshot, quals: Vec<Expr>) -> Vec<Expr> {
    if quals.len() < 2 {
        return quals;
    }
    let is_ec = |e: &Expr| {
        let Expr::Op(o) = e else { return false };
        o.kind == OpKind::Op
            && o.args.len() == 2
            && cat.oper(o.opno).is_some_and(|op| op.oprcanmerge)
            && !cost::func_volatility(cat, e, b'v')
            && !has_sublink(e)
            && !has_correlated_subplan(e)
    };
    let (ec, rest): (Vec<Expr>, Vec<Expr>) = quals.into_iter().partition(is_ec);
    rest.into_iter().chain(ec).collect()
}

fn has_subplan(e: &Expr) -> bool {
    matches!(e, Expr::SubPlan(_)) || e.children().into_iter().any(has_subplan)
}

/// clauses.c `contain_subplans` after SS_process_sublinks: SubPlans that
/// aren't InitPlans (those are a Param there).
fn has_correlated_subplan(e: &Expr) -> bool {
    matches!(e, Expr::SubPlan(sp) if !crate::explain::is_init_plan(sp))
        || e.children().into_iter().any(has_correlated_subplan)
}

/// `order_qual_clauses`: the order a scan evaluates its quals in, by
/// security level (`sec`: the relation's `securityQuals`), then cheapest
/// first (stable); SubPlans last (ponytail: their cost is EXPLAIN's to
/// compute).
pub(crate) fn order_qual_clauses(
    cat: &CatalogSnapshot,
    mut qs: Vec<Expr>,
    sec: &[Expr],
    user: usize,
) -> Vec<Expr> {
    let cp = cost::Params::default();
    let key = |e: &Expr| {
        let c = cp.qual_cost(cat, [e], &|_| cost::QualCost::default());
        (
            qual_security_level(cat, &cp, sec, user, e, c.per_tuple),
            has_subplan(e),
            c.per_tuple,
        )
    };
    qs.sort_by(|a, b| {
        let (ka, kb) = (key(a), key(b));
        (ka.0, ka.1)
            .cmp(&(kb.0, kb.1))
            .then(ka.2.partial_cmp(&kb.2).unwrap_or(std::cmp::Ordering::Equal))
    });
    qs
}

/// The security level `order_qual_clauses` sorts qual `e` (costing
/// `cost` per row) at: the position of the `securityQuals` entry it's
/// part of, else (a user qual) after all of them. A leakproof qual
/// that's cheap (under 10 operators) may go first.
pub(crate) fn qual_security_level(
    cat: &CatalogSnapshot,
    cp: &cost::Params,
    sec: &[Expr],
    user: usize,
    e: &Expr,
    cost: f64,
) -> usize {
    let level = security_level(sec, user, e);
    if level > 0 && cost < 10.0 * cp.cpu_operator_cost && !clauses::contain_leaked_vars(cat, e) {
        return 0;
    }
    level
}

/// `RestrictInfo.security_level` of qual `e` on a relation with
/// `securityQuals` `sec`; user quals are at `user`
/// (`qual_security_level`, see [`qual_level`]) or above the relation's.
pub(crate) fn security_level(sec: &[Expr], user: usize, e: &Expr) -> usize {
    fn part_of(s: &Expr, e: &Expr) -> bool {
        s == e
            || matches!(s, Expr::Bool(b) if b.boolop == BoolExprType::And
                && b.args.iter().any(|a| part_of(a, e)))
    }
    // a scan qual's EXISTS SubPlans had their alternative chosen
    // (choose_alternatives); the securityQuals copy still holds both
    fn chosen(e: &Expr, take_alt: bool) -> Expr {
        let mut e = e.clone();
        fn walk(e: &mut Expr, take_alt: bool) {
            if let Expr::SubPlan(sp) = e
                && let Some(alt) = sp.alt.take()
                && take_alt
            {
                **sp = *alt;
            }
            e.children_mut().for_each(|c| walk(c, take_alt));
        }
        walk(&mut e, take_alt);
        e
    }
    (sec.iter().position(|s| part_of(s, e)))
        .or_else(|| {
            (sec.iter()).position(|s| part_of(&chosen(s, false), e) || part_of(&chosen(s, true), e))
        })
        .unwrap_or(sec.len().max(user))
}

/// `root->qual_security_level`: the security level of a query's own
/// quals, above every `securityQuals` entry of its relations.
pub(crate) fn qual_level(rtable: &[RangeTblEntry]) -> usize {
    rtable
        .iter()
        .map(|r| r.security_quals.len())
        .max()
        .unwrap_or(0)
}

/// `restriction_is_securely_promotable`: qual `e` may run before the
/// relation's other quals (as an index condition): at the relation's
/// lowest level (`baserestrict_min_security`: user quals' without
/// `securityQuals`), or leakproof.
pub(crate) fn securely_promotable(
    cat: &CatalogSnapshot,
    sec: &[Expr],
    user: usize,
    e: &Expr,
) -> bool {
    sec.is_empty() || security_level(sec, user, e) == 0 || !clauses::contain_leaked_vars(cat, e)
}

/// A subquery without grouping, set operations, LIMIT, DISTINCT, ORDER BY or window
/// functions: one whose quals may also read other relations (LATERAL
/// references become outer references inside it; stock gets those by
/// pulling the subquery up).
pub(super) fn subquery_pushdown_safe(sub: &Query) -> bool {
    !(sub.set_operations.is_some()
        || sub.has_aggs
        || !sub.group_clause.is_empty()
        || !sub.grouping_sets.is_empty()
        || sub.having_qual.is_some()
        || sub.limit_count.is_some()
        || sub.limit_offset.is_some()
        || !sub.distinct_clause.is_empty()
        || sub.has_window_funcs
        // (nor pulled up: prepjointree.c is_simple_subquery)
        || !sub.sort_clause.is_empty())
}

// `pushdown_safety_info.unsafeFlags` bits
const UNSAFE_HAS_VOLATILE_FUNC: u8 = 1;
const UNSAFE_HAS_SET_FUNC: u8 = 2;
const UNSAFE_NOTIN_DISTINCTON_CLAUSE: u8 = 4;
const UNSAFE_NOTIN_PARTITIONBY_CLAUSE: u8 = 8;
const UNSAFE_TYPE_MISMATCH: u8 = 16;

/// `pushdown_safety_info`: `cols[k]`, the unsafe flags of output column k.
struct Safety {
    volatile: bool,
    cols: Vec<u8>,
}

/// `subquery_is_pushdown_safe` (allpaths.c): None if no qual may go into
/// `sub`, else what limits the quals that may.
fn pushdown_safety(cat: &CatalogSnapshot, sub: &Query) -> Option<Safety> {
    let mut s = Safety {
        volatile: false,
        cols: vec![0; sub.target_list.len() + 1],
    };
    pushdown_safe_rec(cat, sub, sub, &mut s).then_some(s)
}

// matches src/backend/optimizer/path/allpaths.c subquery_is_pushdown_safe
fn pushdown_safe_rec(cat: &CatalogSnapshot, sub: &Query, top: &Query, s: &mut Safety) -> bool {
    if sub.limit_offset.is_some() || sub.limit_count.is_some() || !sub.grouping_sets.is_empty() {
        return false;
    }
    let srfs = sub.target_list.iter().any(|t| has_srf(&t.expr));
    if !sub.distinct_clause.is_empty() || sub.has_window_funcs || srfs {
        s.volatile = true;
    }
    if sub.set_operations.is_none() {
        check_output_expressions(cat, sub, s);
    }
    if std::ptr::eq(sub, top) {
        if let Some(op) = &sub.set_operations
            && !recurse_pushdown_safe(cat, op, top, s)
        {
            return false;
        }
    } else {
        // a set operation leaf with set operations of its own: too weird
        if sub.set_operations.is_some() {
            return false;
        }
        // compare_tlist_datatypes
        let types = &top
            .set_operations
            .as_ref()
            .expect("set operation")
            .col_types;
        for (t, ty) in sub.target_list.iter().filter(|t| !t.resjunk).zip(types) {
            if t.expr.typ() != *ty {
                s.cols[t.resno as usize] |= UNSAFE_TYPE_MISMATCH;
            }
        }
    }
    true
}

// matches src/backend/optimizer/path/allpaths.c recurse_pushdown_safe
fn recurse_pushdown_safe(
    cat: &CatalogSnapshot,
    op: &SetOperationStmt,
    top: &Query,
    s: &mut Safety,
) -> bool {
    if op.op == SetOpKind::Except {
        return false;
    }
    [&op.larg, &op.rarg].into_iter().all(|c| match c {
        SetOpChild::Leaf(rti) => match &top.rte(*rti).kind {
            RteKind::Subquery(sq) => pushdown_safe_rec(cat, sq, top, s),
            _ => false,
        },
        SetOpChild::Op(o) => recurse_pushdown_safe(cat, o, top, s),
    })
}

// matches src/backend/optimizer/path/allpaths.c check_output_expressions
fn check_output_expressions(cat: &CatalogSnapshot, sub: &Query, s: &mut Safety) {
    let flat;
    let sub = if sub.group_rte().is_some() {
        let mut f = sub.clone();
        f.flatten_group_vars();
        flat = f;
        &flat
    } else {
        sub
    };
    for t in sub.target_list.iter().filter(|t| !t.resjunk) {
        let flag = &mut s.cols[t.resno as usize];
        if has_srf(&t.expr) {
            *flag |= UNSAFE_HAS_SET_FUNC;
        } else if cost::func_volatility(cat, &t.expr, b'v') {
            *flag |= UNSAFE_HAS_VOLATILE_FUNC;
        } else if sub.has_distinct_on && sort_group_eqop(&sub.distinct_clause, t) == 0 {
            *flag |= UNSAFE_NOTIN_DISTINCTON_CLAUSE;
        } else if sub.has_window_funcs && wincond::partition_eqop(sub, t) == 0 {
            *flag |= UNSAFE_NOTIN_PARTITIONBY_CLAUSE;
        }
    }
}

/// The equality operator of `t` in `list` (`targetIsInSortList`), or 0.
fn sort_group_eqop(list: &[SortGroupClause], t: &TargetEntry) -> Oid {
    if t.ressortgroupref == 0 {
        return 0;
    }
    list.iter()
        .find(|c| c.tle_sort_group_ref == t.ressortgroupref)
        .map_or(0, |c| c.eqop)
}

/// `subquery_column_grouping_eqop`: the equality operator `sub` groups
/// output column `attno` by (DISTINCT, every window's PARTITION BY, a set
/// operation), or 0.
fn column_grouping_eqop(sub: &Query, attno: i16) -> Oid {
    fn setop(op: &SetOperationStmt, attno: i16) -> Oid {
        if let Some(c) = op.group_clauses.get(attno as usize - 1) {
            return c.eqop;
        }
        [&op.larg, &op.rarg]
            .into_iter()
            .find_map(|c| match c {
                SetOpChild::Op(o) => Some(setop(o, attno)).filter(|&e| e != 0),
                SetOpChild::Leaf(_) => None,
            })
            .unwrap_or(0)
    }
    let Some(t) = (attno > 0)
        .then(|| sub.target_list.get(attno as usize - 1))
        .flatten()
    else {
        return 0;
    };
    let eq = sort_group_eqop(&sub.distinct_clause, t);
    if eq != 0 {
        return eq;
    }
    let eq = if sub.has_window_funcs {
        wincond::partition_eqop(sub, t)
    } else {
        0
    };
    if eq != 0 {
        return eq;
    }
    sub.set_operations.as_ref().map_or(0, |op| setop(op, attno))
}

fn setop_has_grouping(op: &SetOperationStmt) -> bool {
    !op.group_clauses.is_empty()
        || [&op.larg, &op.rarg]
            .into_iter()
            .any(|c| matches!(c, SetOpChild::Op(o) if setop_has_grouping(o)))
}

/// `qual_is_pushdown_safe` of `c` for subquery `sub` (range table entry
/// `rti`, `barrier`: a security barrier, so `unsafeLeaky`). Vars of other
/// relations (LATERAL references the subquery reads anyway) become outer
/// references inside a [`subquery_pushdown_safe`] one; stock punts on them.
fn qual_pushdown_safe(
    cat: &CatalogSnapshot,
    rti: usize,
    sub: &Query,
    s: &Safety,
    c: &Expr,
    barrier: bool,
) -> wincond::Pushdown {
    use wincond::Pushdown;
    // (SubLinks that became initplans are fine: stock's are Params)
    if has_correlated_subplan(c)
        || has_sublink(c)
        || (s.volatile && cost::func_volatility(cat, c, b'v'))
        || (barrier && clauses::contain_leaked_vars(cat, c))
    {
        return Pushdown::Unsafe;
    }
    // (a qual reading only other relations, now outer references, of a
    // UNION ALL member stock pulls up: qual_is_pushdown_safe's lateral
    // references)
    let mut outer_ref = false;
    walk_expr(c, 0, &mut |e, _| {
        outer_ref |= matches!(e, Expr::Param(p) if p.paramkind == ParamKind::Exec);
        !outer_ref
    });
    if outer_ref
        && !c
            .vars()
            .iter()
            .any(|v| v.varlevelsup == 0 && v.varno == rti)
    {
        return Pushdown::Unsafe;
    }
    let lateral_ok = subquery_pushdown_safe(sub);
    // a join clause over outputs that are outer references only (an IN
    // subquery's correlated output, pulled up): pushed, it would read no
    // relation of the subquery's and gate it; stock keeps it as the scan's
    // Filter (qual_is_pushdown_safe punts on lateral references)
    let vars = c.vars();
    if vars.iter().any(|v| v.varno != rti)
        && vars.iter().filter(|v| v.varno == rti).all(|v| {
            (sub.target_list.get((v.varattno as usize).wrapping_sub(1)))
                .is_some_and(|t| sublinks::level_varnos(&t.expr, 0).is_empty())
        })
    {
        return Pushdown::Unsafe;
    }
    let mut safe = Pushdown::Safe;
    for v in c.vars() {
        if v.varlevelsup != 0 || (v.varno != rti && !lateral_ok) {
            return Pushdown::Unsafe;
        }
        if v.varno != rti {
            continue;
        }
        let Some(&f) = (v.varattno > 0)
            .then(|| s.cols.get(v.varattno as usize))
            .flatten()
        else {
            return Pushdown::Unsafe;
        };
        if sub.target_list[v.varattno as usize - 1].resjunk
            || f & !UNSAFE_NOTIN_PARTITIONBY_CLAUSE != 0
        {
            return Pushdown::Unsafe;
        }
        if f != 0 {
            safe = Pushdown::RunCond;
        }
    }
    if safe == Pushdown::Safe
        && (sub.has_window_funcs
            || !sub.distinct_clause.is_empty()
            || sub
                .set_operations
                .as_ref()
                .is_some_and(|o| setop_has_grouping(o)))
        && wincond::grouping_conflict(cat, c, &|v: &Var| {
            if v.varlevelsup != 0 || v.varno != rti {
                0
            } else {
                column_grouping_eqop(sub, v.varattno)
            }
        })
    {
        return Pushdown::Unsafe;
    }
    safe
}

/// `subquery_push_qual`: qual `c` over the outputs of `sub` (range table
/// entry `rti`) goes into its WHERE (HAVING if it groups), into each leaf
/// of a set operation. `leaf`: `sub` is a UNION ALL appendrel's
/// subquery member.
fn push_qual_ex(cat: &CatalogSnapshot, sub: &mut Query, rti: usize, c: &Expr, leaf: bool) {
    if let Some(op) = sub.set_operations.take() {
        // recurse_push_qual
        let mut leaves = Vec::new();
        setop_leaves(&op, &mut leaves);
        for l in leaves {
            if let RteKind::Subquery(sq) = &mut sub.rtable[l - 1].kind {
                push_qual_ex(cat, sq, rti, c, false);
            }
        }
        sub.set_operations = Some(op);
        return;
    }
    let mut c = c.clone();
    crate::nodes::read::map_vars(&mut c, 0, &mut |v, d| {
        if d != 0 || v.varlevelsup != 0 {
            return None;
        }
        if v.varno == rti {
            return Some(sub.target_list[v.varattno as usize - 1].expr.clone());
        }
        let mut o = v.clone();
        o.varlevelsup = 1;
        Some(Expr::Var(o))
    });
    // (the subquery's preprocess_expression)
    fold_consts(cat, &mut c);
    let c = clauses::canonicalize(c);
    if matches!(&c, Expr::Const(k) if k.value.as_ref().is_some_and(|d| d.as_bool())) {
        return;
    }
    // a UNION ALL member stock pulls up into the appendrel
    // (is_safe_append_member): a qual reading only other relations
    // (LATERAL) is its one relation's restriction, not a one-time filter
    if leaf
        && let [JoinNode::Rel(k)] = sub.jointree.fromlist[..]
        && sub.jointree.quals.is_none()
        && sublinks::is_simple(cat, sub)
        && c.has_vars()
        && c.vars().iter().all(|v| v.varlevelsup > 0)
        && !cost::func_volatility(cat, &c, b'v')
    {
        // ponytail: carried as its first scan qual (a security qual: no
        // other quals to order it before); a real appendrel pullup of
        // such members would place it like stock everywhere
        sub.rtable[k - 1].security_quals.push(c);
        return;
    }
    let and = |w: Option<Expr>| match w {
        None => c,
        Some(w) => Expr::Bool(BoolExpr {
            boolop: BoolExprType::And,
            args: vec![w, c],
            location: Loc(-1),
        }),
    };
    if sub.has_aggs
        || !sub.group_clause.is_empty()
        || !sub.grouping_sets.is_empty()
        || sub.having_qual.is_some()
    {
        sub.having_qual = Some(and(sub.having_qual.take()));
    } else {
        sub.jointree.quals = Some(and(sub.jointree.quals.take()));
    }
}

/// `set_subquery_pathlist`'s qual pushdown: the quals of `qual` safe to
/// run inside subquery `sub` (range table entry `rti`) go into it; the
/// others stay on the Subquery Scan. The InitPlans of pushed quals go to
/// `inits`: they stay this level's (stock pushes their Params).
fn push_into_subquery(
    cat: &CatalogSnapshot,
    rti: usize,
    sub: &Query,
    qual: Vec<Expr>,
    barrier: bool,
    member: bool,
    inits: &mut Vec<SubPlan>,
) -> (Query, Vec<Expr>, Vec<(usize, wincond::RunCond)>) {
    let mut sub = sub.clone();
    let mut run_conds = Vec::new();
    let Some(safety) = pushdown_safety(cat, &sub) else {
        return (sub, qual, run_conds);
    };
    let mut above = Vec::new();
    for c in qual {
        match qual_pushdown_safe(cat, rti, &sub, &safety, &c, barrier) {
            wincond::Pushdown::Safe => {
                walk_expr(&c, 0, &mut |e, _| {
                    if let Expr::SubPlan(sp) = e
                        && crate::explain::is_init_plan(sp)
                        && !inits.iter().any(|i| i.plan_id == sp.plan_id)
                    {
                        inits.push((**sp).clone());
                    }
                    true
                });
                push_qual_ex(cat, &mut sub, rti, &c, member)
            }
            wincond::Pushdown::RunCond
                if !wincond::check_and_push_window_quals(cat, &sub, &c, &mut run_conds) => {}
            _ => above.push(c),
        }
    }
    (sub, above, run_conds)
}

/// A projection `Result` right over a Subquery Scan that returns other
/// columns than the subquery's (in order) makes the scan non-trivial
/// (`trivial_subqueryscan`: stock's scan would do the projection), as do
/// `junk` columns in it (their resjunk differs from the subquery's).
fn mark_projecting_scan(p: &mut Plan, junk: bool) {
    if let Plan::Result {
        tlist,
        child: Some(c),
        ..
    } = p
        && let Plan::SubqueryScan {
            scanrelid,
            ncols,
            projects,
            child,
            level: Some(_),
            ..
        } = &mut **c
    {
        // (stock flattens a UNION ALL subquery: no scan)
        let union = matches!(&**child, Plan::Result { child: Some(c), .. }
            if matches!(&**c, Plan::SubqueryScan { level: None, child, .. }
                if matches!(**child, Plan::Append { .. })));
        let exact = union
            || !junk
            && tlist.len() == *ncols
            && (tlist.iter().enumerate()).all(|(i, e)| {
                matches!(e, Expr::Var(v) if v.varno == *scanrelid && v.varattno as usize == i + 1)
            });
        *projects |= !exact;
    }
}

/// A Sort computing keys over a Subquery Scan: they join the scan's target
/// list (createplan.c prepare_sort_from_pathkeys), so it is not trivial.
pub(crate) fn mark_sort_input(child: &mut Plan, exprs: &[Expr]) {
    if let Plan::SubqueryScan { projects, .. } = child
        && !exprs.is_empty()
    {
        *projects = true;
    }
}

fn has_sublink(e: &Expr) -> bool {
    matches!(e, Expr::SubLink(_)) || e.children().into_iter().any(has_sublink)
}

/// Split an AND tree into its conjuncts (`make_ands_implicit`).
fn conjuncts(e: Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::Bool(b) if b.boolop == BoolExprType::And => {
            for a in b.args {
                conjuncts(a, out);
            }
        }
        e => out.push(e),
    }
}

/// [`conjuncts`] without copying.
fn conjuncts_ref<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Bool(b) if b.boolop == BoolExprType::And => {
            for a in &b.args {
                conjuncts_ref(a, out);
            }
        }
        e => out.push(e),
    }
}

/// The other relations the lateral PlaceHolderVars evaluated at `rti`'s
/// scan read (placeholder.c `ph_lateral`; a join PlaceHolderVar's: the
/// relations evaluating it).
/// `rti` is in the `ph_eval_at` of a join PlaceHolderVar with LATERAL
/// references (its `lateral_relids` has them: create_lateral_join_info).
pub(super) fn join_phv_lateral(q: &Query, rti: usize) -> bool {
    (q.placeholders.iter())
        .filter(|p| p.eval_at.len() > 1 && p.eval_at.contains(&rti))
        .any(|p| !sublinks::level_varnos(&p.expr, 0).is_subset(&p.eval_at))
}

pub(super) fn phv_lateral(q: &Query, rti: usize) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for p in q
        .placeholders
        .iter()
        .filter(|p| p.rti == rti && p.eval_at.is_empty())
    {
        for v in p
            .expr
            .vars()
            .iter()
            .filter(|v| v.varlevelsup == 0 && v.varno != rti)
        {
            match (q.placeholders.iter())
                .find(|j| !j.eval_at.is_empty() && (j.rti, j.attno) == (v.varno, v.varattno))
            {
                Some(j) => out.extend(&j.eval_at),
                None => {
                    out.insert(v.varno);
                }
            }
        }
    }
    out
}

/// LATERAL references of a scan's expressions to other items of the same
/// query become parameters the nested loop above supplies: the
/// (parameter, Var) pairs.
fn lateral_params<'e>(
    g: &mut Glob,
    exprs: impl Iterator<Item = &'e mut Expr>,
    own: usize,
) -> Vec<(usize, Expr)> {
    lateral_params_of(g, exprs, |r| r == own)
}

/// [`lateral_params`] of the relations not `own`.
fn lateral_params_of<'e>(
    g: &mut Glob,
    exprs: impl Iterator<Item = &'e mut Expr>,
    own: impl Fn(usize) -> bool,
) -> Vec<(usize, Expr)> {
    let mut params: Vec<(usize, Expr)> = Vec::new();
    for e in exprs {
        crate::nodes::read::map_vars(e, 0, &mut |v, depth| {
            if v.varlevelsup != 0 || depth != 0 || own(v.varno) {
                return None;
            }
            let var = Expr::Var(v.clone());
            let id = match params.iter().find(|(_, x)| *x == var) {
                Some((id, _)) => *id,
                None => {
                    let id = g.new_param();
                    params.push((id, var.clone()));
                    id
                }
            };
            Some(Expr::Param(Param {
                paramkind: ParamKind::Exec,
                paramid: id,
                paramtype: var.typ(),
                paramtypmod: var.typmod(),
                paramcollid: var.collation(),
                location: Loc(-1),
            }))
        });
    }
    params
}

/// Exec parameters in `e` become Vars of `rti` with no statistics (a
/// lateral PlaceHolderVar for selectivity: examine_variable).
pub(super) fn phv_params_as_rel_vars(e: &mut Expr, rti: usize) {
    if let Expr::Param(p) = e
        && p.paramkind == ParamKind::Exec
    {
        *e = crate::analyze::var(rti, PHV_ATTNO, p.paramtype, p.paramtypmod, p.paramcollid);
        return;
    }
    e.children_mut()
        .for_each(|c| phv_params_as_rel_vars(c, rti));
}

/// The exec parameters of `params` (parameter → relation) in `e` become
/// Vars of their relations with no statistics.
pub(crate) fn phv_params_as_vars(e: &mut Expr, params: &HashMap<usize, usize>) {
    if let Expr::Param(p) = e
        && p.paramkind == ParamKind::Exec
        && let Some(&rti) = params.get(&p.paramid)
    {
        *e = crate::analyze::var(rti, PHV_ATTNO, p.paramtype, p.paramtypmod, p.paramcollid);
        return;
    }
    e.children_mut().for_each(|c| phv_params_as_vars(c, params));
}

/// Exec parameter `from` in `e` becomes `to`.
fn renumber_param(e: &mut Expr, from: usize, to: usize) {
    if let Expr::Param(p) = e
        && p.paramkind == ParamKind::Exec
        && p.paramid == from
    {
        p.paramid = to;
    }
    for c in e.children_mut() {
        renumber_param(c, from, to);
    }
}

/// A constant FALSE or NULL qual.
fn is_const_false(e: &Expr) -> bool {
    matches!(e, Expr::Const(k) if !k.value.as_ref().is_some_and(|d| d.as_bool()))
}

/// `ExecMaterializesOutput`.
pub(crate) fn materializes_output(p: &Plan) -> bool {
    matches!(
        p,
        Plan::Material { .. }
            | Plan::FunctionScan { .. }
            | Plan::TableFuncScan { .. }
            | Plan::CteScan { .. }
            | Plan::WorkTableScan { .. }
            | Plan::Sort { .. }
    )
}

/// A plan proven to return no rows: a dummy rel, or a subquery whose
/// final relation is one (`set_subquery_pathlist`), projected, sorted or
/// limited.
fn is_dummy_plan(p: &Plan) -> bool {
    match p {
        Plan::Dummy { .. } => true,
        Plan::SubqueryScan { child, .. }
        | Plan::Result {
            child: Some(child), ..
        }
        | Plan::ProjectSet {
            child: Some(child), ..
        }
        | Plan::Sort { child, .. }
        | Plan::Project { child, .. }
        | Plan::Limit { child, .. } => is_dummy_plan(child),
        _ => false,
    }
}

/// A plan whose order comes from a Sort (or Incremental Sort) at its top
/// (under projections): no sorted path of its own (the sort is
/// create_merge_append_plan's).
fn sorted_on_top(p: &Plan) -> bool {
    match p {
        Plan::SubqueryScan { child, .. }
        | Plan::Result {
            child: Some(child), ..
        } => sorted_on_top(child),
        Plan::Sort { .. } => true,
        _ => false,
    }
}

/// A projection (`tlist`, `qual`) over `p`: if `p` is a scan computing
/// VIRTUAL columns ([`Planner::virtual_scan`]), the projection reads the
/// scan with those columns' expressions in place (a scan can project,
/// createplan.c `is_projection_capable_plan`), and the scan is returned.
fn unwrap_virtual(p: Plan, tlist: &mut [Expr], qual: &mut [Expr]) -> Plan {
    // (an inheritance parent's members compute them: their Vars differ)
    let is_virt = matches!(&p, Plan::Append { apprelid, children, prune, .. }
        if prune.is_empty() && *apprelid > 0 && matches!(children.as_slice(),
            [Plan::Result { tlist: vt, child: Some(_), .. }]
                if vt.iter().all(|e| e.vars().iter().all(|v| v.varno == *apprelid))));
    if !is_virt {
        return p;
    }
    let Plan::Append {
        apprelid,
        cols,
        mut children,
        ..
    } = p
    else {
        unreachable!()
    };
    let Some(Plan::Result {
        tlist: vt,
        child: Some(scan),
        ..
    }) = children.pop()
    else {
        unreachable!()
    };
    for e in tlist.iter_mut().chain(qual.iter_mut()) {
        crate::nodes::read::map_vars(e, 0, &mut |v, d| {
            if v.varno != apprelid || v.varlevelsup != d {
                return None;
            }
            let i = cols.iter().position(|&a| a == v.varattno)?;
            Some(crate::nodes::read::level_copy(&vt[i], d))
        });
    }
    *scan
}

/// The empty stand-in for `p`, which reads `relids`.
fn dummy(p: &Plan, relids: BTreeSet<usize>) -> Plan {
    // a RESULT entry's: its Result, gated (no `Replaces`; its outputs are
    // PlaceHolderVars)
    if let Plan::SubqueryScan {
        child, qual: sq, ..
    } = p
        && sq.is_empty()
        && let Plan::Result {
            tlist,
            qual,
            child: None,
        } = &**child
        && qual.is_empty()
        && relids.len() == 1
    {
        let mut p = p.clone();
        if let Plan::SubqueryScan { child, .. } = &mut p {
            **child = Plan::Result {
                tlist: tlist.clone(),
                qual: vec![clauses::bool_const(Some(false))],
                child: None,
            };
        }
        return p;
    }
    // a scan computing VIRTUAL columns ([`Planner::virtual_scan`]): the
    // empty rel still emits its PlaceHolderVars
    if let Plan::Append {
        children,
        apprelid,
        relid,
        cols,
        ..
    } = p
        && *apprelid > 0
        && let [
            Plan::Result {
                tlist,
                child: Some(c),
                ..
            },
        ] = children.as_slice()
        && relids.len() == 1
    {
        return Plan::Append {
            children: vec![Plan::Result {
                tlist: tlist.clone(),
                qual: Vec::new(),
                child: Some(Box::new(dummy(c, relids))),
            }],
            apprelid: *apprelid,
            relid: *relid,
            cols: cols.clone(),
            prune: Vec::new(),
            merge: Vec::new(),
            exprs: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        };
    }
    Plan::Dummy {
        layout: p.layout(),
        relids: relids.into_iter().collect(),
        upper: false,
    }
}

/// Junk entries are numbered after the columns the command assigns.
/// Where the executor finds an UPDATE/DELETE's junk columns in `tl`, the
/// final target list (`nx`: how many columns of other tables RETURNING
/// reads): the target's row identity is `ctid` / `tableoid` (`wholerow`
/// for a view with INSTEAD OF triggers), the other relations' marks
/// `ctid<n>` / `wholerow<n>` (preprocess_targetlist); RETURNING's columns
/// are the last `nx` unnamed ones (MULTIEXPR SubLinks' come before them).
fn modify_row_layout(tl: &[TargetEntry], nx: usize) -> crate::nodes::RowLayout {
    let named = |f: &dyn Fn(&str) -> bool| {
        (tl.iter()).position(|t| t.resjunk && t.resname.as_deref().is_some_and(f))
    };
    let numbered = |n: &str, p: &str| {
        n.strip_prefix(p)
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
    };
    let unnamed: Vec<usize> = (tl.iter().enumerate())
        .filter(|(_, t)| t.resjunk && t.resname.is_none())
        .map(|(i, _)| i)
        .collect();
    crate::nodes::RowLayout {
        rowid: named(&|n| n == "ctid" || n == "wholerow").unwrap_or(0),
        wholerow: named(&|n| n == "wholerow"),
        tableoid: named(&|n| n == "tableoid"),
        marks: named(&|n| numbered(n, "ctid") || numbered(n, "wholerow")).unwrap_or(0),
        extras: unnamed
            .len()
            .checked_sub(nx)
            .and_then(|k| unnamed.get(k))
            .copied()
            .unwrap_or(0),
    }
}

/// `PlanForeignModify` of each foreign result relation (`make_modifytable`):
/// the table itself and the members of its inheritance tree.
fn foreign_modify_plans(
    cat: &CatalogSnapshot,
    q: &Query,
    relid: Oid,
    children: &[crate::nodes::InhChild],
) -> Result<Vec<(Oid, Vec<String>)>> {
    if q.command_type == CmdType::Merge {
        return Ok(Vec::new());
    }
    let rti = q.result_relation;
    // the columns RETURNING and the check options read
    let mut used: Vec<i16> = Vec::new();
    let exprs = (q.returning_list.iter().map(|t| &t.expr))
        .chain(q.with_check_options.iter().filter_map(|w| w.qual.as_ref()));
    for e in exprs {
        crate::nodes::walk_expr(e, 0, &mut |e, depth| {
            match e {
                Expr::Var(v) if v.varno == rti && v.varlevelsup == depth => used.push(v.varattno),
                Expr::Row(r) if r.wholerow.0 == rti && r.wholerow.2 == depth => used.push(0),
                _ => {}
            }
            true
        });
    }
    let mut rels: Vec<(Oid, Option<&[i16]>)> = Vec::new();
    if !children.iter().any(|c| c.relid == relid) {
        rels.push((relid, None));
    }
    rels.extend(children.iter().map(|c| (c.relid, Some(&c.attmap[..]))));
    let mut out = Vec::new();
    for (oid, map) in rels {
        if cat.rel(oid).is_none_or(|r| r.relkind != b'f') {
            continue;
        }
        let tr = |a: &i16| match (map, *a) {
            (Some(m), a) if a > 0 => m.get(a as usize - 1).copied().unwrap_or(0),
            (_, a) => a,
        };
        let translate = |v: &[i16]| -> Vec<i16> {
            let mut r: Vec<i16> = v
                .iter()
                .filter(|&&a| a == 0 || a == -1 || tr(&a) > 0)
                .map(|a| if *a <= 0 { *a } else { tr(a) })
                .collect();
            r.sort_unstable();
            r.dedup();
            r
        };
        let m = crate::fdw::ModifyRel {
            cat,
            relid: oid,
            operation: q.command_type,
            updated: if q.command_type == CmdType::Update {
                // (the analyzer filled the other columns in as plain copies)
                let set: Vec<i16> = (q.target_list.iter())
                    .filter(|t| {
                        !t.resjunk
                            && !(cat.columns(relid))
                                .get(t.resno as usize - 1)
                                .is_some_and(|a| a.attisdropped)
                            && !matches!(&t.expr, Expr::Var(v) if v.varno == rti
                                && v.varlevelsup == 0
                                && v.varattno == t.resno
                                && v.location.0 < 0)
                    })
                    .map(|t| t.resno)
                    .collect();
                let mut set = translate(&set);
                // get_rel_all_updated_cols: and the generated columns
                // reading them
                for a in cat.columns(oid) {
                    if matches!(a.attgenerated, b's' | b'v')
                        && let Some(d) = cat.attrdef(oid, a.attnum)
                        && let Ok(e) = crate::nodes::read::string_to_node(&d.adbin)
                        && e.vars().iter().any(|v| set.contains(&v.varattno))
                    {
                        set.push(a.attnum);
                    }
                }
                set.sort_unstable();
                set
            } else {
                Vec::new()
            },
            returning: translate(&used),
            do_nothing: q
                .on_conflict
                .as_ref()
                .is_some_and(|oc| oc.action == OnConflictKind::Nothing),
            plain: q.returning_list.is_empty() && q.with_check_options.is_empty(),
        };
        if let Some(p) = crate::fdw::routine_by_relid(cat, oid)?.plan_modify(&m)? {
            out.push((oid, p));
        }
    }
    Ok(out)
}

/// `PlanDirectModify` (createplan.c make_modifytable): an UPDATE or DELETE
/// of a foreign table that its wrapper can run remotely replaces the
/// scan of the table, of each foreign member through an inheritance
/// parent (find_modifytable_subplan: the member's scan under the Append).
/// `plan` is the ModifyTable's input.
fn foreign_direct_plan(
    cat: &CatalogSnapshot,
    q: &Query,
    relid: Oid,
    children: &[crate::nodes::InhChild],
    plan: &mut Plan,
) -> Result<()> {
    use parser::ast::{TRIGGER_TYPE_AFTER, TRIGGER_TYPE_INSTEAD};
    let ev = crate::trigger::event_of(q.command_type);
    // contain_vars_returning_old_or_new
    let mut old_or_new = false;
    for t in &q.returning_list {
        crate::nodes::walk_expr(&t.expr, 0, &mut |e, depth| {
            old_or_new |= match e {
                Expr::Var(v) => {
                    v.varlevelsup == depth && v.varreturningtype != ReturningType::Default
                }
                Expr::Returning(r) => r.retlevelsup == depth,
                _ => false,
            };
            !old_or_new
        });
    }
    if old_or_new
        || !matches!(q.command_type, CmdType::Update | CmdType::Delete)
        || !q.with_check_options.is_empty()
        // has_transition_tables of the named relation
        || (cat.triggers(relid).iter()).any(|t| {
            t.tgtype & (TRIGGER_TYPE_AFTER | TRIGGER_TYPE_INSTEAD | ev) == TRIGGER_TYPE_AFTER | ev
                && (t.tgoldtable.is_some() || t.tgnewtable.is_some())
        })
    {
        return Ok(());
    }
    if children.is_empty() {
        let mut p = &*plan;
        while let Plan::Result {
            child: Some(c),
            qual,
            ..
        } = p
            && qual.is_empty()
        {
            p = c;
        }
        if let Some(d) = direct_scan(cat, q, q.result_relation, relid, None, p)? {
            *plan = d;
        }
        return Ok(());
    }
    // the Append, maybe under a Result computing the new values
    let kids = match plan {
        Plan::Append { children, .. } => children,
        Plan::Result {
            child: Some(c),
            qual,
            ..
        } if qual.is_empty() => match &mut **c {
            Plan::Append { children, .. } => children,
            _ => return Ok(()),
        },
        _ => return Ok(()),
    };
    // the member's scan, under the projections computing its output
    fn scan_of(p: &mut Plan, rti: usize) -> Option<&mut Plan> {
        match p {
            Plan::SeqScan { scanrelid, .. } if *scanrelid == rti => Some(p),
            Plan::Result {
                child: Some(c),
                qual,
                ..
            } if qual.is_empty() => scan_of(c, rti),
            Plan::Project { child, .. } => scan_of(child, rti),
            _ => None,
        }
    }
    for c in children.iter().filter(|c| c.rti != q.result_relation) {
        let Some(k) = kids.iter_mut().find_map(|k| scan_of(k, c.rti)) else {
            continue;
        };
        if let Some(d) = direct_scan(cat, q, c.rti, c.relid, Some(c), k)? {
            *k = d;
        }
    }
    Ok(())
}

/// `PlanDirectModify` of result relation `rti` (table `relid`; `member`:
/// an inheritance member, the query's columns are the parent's) whose
/// rows `p` reads: the direct modify scan replacing `p`.
fn direct_scan(
    cat: &CatalogSnapshot,
    q: &Query,
    rti: usize,
    relid: Oid,
    member: Option<&crate::nodes::InhChild>,
    p: &Plan,
) -> Result<Option<Plan>> {
    use parser::ast::{TRIGGER_TYPE_INSTEAD, TRIGGER_TYPE_ROW};
    let ev = crate::trigger::event_of(q.command_type);
    if cat.rel(relid).is_none_or(|r| r.relkind != b'f')
        // has_row_triggers
        || (cat.triggers(relid).iter())
            .any(|t| t.tgtype & (TRIGGER_TYPE_ROW | TRIGGER_TYPE_INSTEAD | ev) == TRIGGER_TYPE_ROW | ev)
        // has_stored_generated_columns
        || (cat.columns(relid).iter()).any(|a| a.attgenerated == b's')
    {
        return Ok(None);
    }
    let parent = q.result_relation;
    // find_modifytable_subplan: the scan of the table, or a join of the
    // wrapper's (scanrelid 0) including it
    let (f, relids) = match p {
        Plan::SeqScan {
            scanrelid,
            relid: srel,
            qual,
            sample: None,
            fdw: Some(f),
            ..
        } if *scanrelid == rti && *srel == relid && qual.is_empty() => (f, None),
        Plan::ForeignRel {
            relids, qual, fdw, ..
        } if member.is_none() && relids.contains(&rti) && qual.is_empty() => (fdw, Some(relids)),
        _ => return Ok(None),
    };
    if f.operation.is_some() {
        return Ok(None);
    }
    let join = match relids {
        Some(relids) => {
            let mut rels = Vec::new();
            for &r in relids {
                let RteKind::Relation { relid, .. } = q.rte(r).kind else {
                    return Ok(None);
                };
                rels.push((r, relid));
            }
            let ret: Vec<Expr> = q.returning_list.iter().map(|t| t.expr.clone()).collect();
            let reltype = |r: usize| match q.rte(r).kind {
                RteKind::Relation { relid, .. } => cat.rel(relid).map_or(0, |c| c.reltype),
                _ => 0,
            };
            Some((rels, crate::fdw::direct_others(&reltype, rti, &ret)))
        }
        None => None,
    };
    // (a member's columns: get_translated_update_targetlist)
    let to_member = |a: i16| member.map_or(a, |c| inherit::child_attno(c, a));
    let RteKind::Relation { relid: prel, .. } = q.rte(parent).kind else {
        return Ok(None);
    };
    let attrs = cat.columns(prel);
    let set: Vec<(i16, Expr)> = if q.command_type == CmdType::Update {
        (q.target_list.iter())
            .filter(|t| {
                !t.resjunk
                    && !attrs
                        .get(t.resno as usize - 1)
                        .is_some_and(|a| a.attisdropped)
                    && !matches!(&t.expr, Expr::Var(v) if v.varno == parent
                        && v.varlevelsup == 0
                        && v.varattno == t.resno
                        && v.location.0 < 0)
            })
            .map(|t| {
                let mut e = t.expr.clone();
                if let Some(c) = member {
                    inherit::translate(&mut e, parent, c);
                }
                (to_member(t.resno), e)
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut used: Vec<i16> = Vec::new();
    for e in q.returning_list.iter().map(|t| &t.expr) {
        crate::nodes::walk_expr(e, 0, &mut |e, depth| {
            match e {
                Expr::Var(v) if v.varno == parent && v.varlevelsup == depth => {
                    used.push(to_member(v.varattno))
                }
                Expr::Row(r) if r.wholerow.0 == parent && r.wholerow.2 == depth => used.push(0),
                _ => {}
            }
            true
        });
    }
    used.sort_unstable();
    used.dedup();
    let is_join = join.is_some();
    let d = crate::fdw::DirectRel {
        cat,
        relid,
        rti,
        operation: q.command_type,
        set: set.iter().map(|(a, e)| (*a, e)).collect(),
        returning: used,
        scan: &f.private,
        quals: &f.remote,
        join,
    };
    let Some(private) = crate::fdw::routine_by_relid(cat, relid)?.plan_direct(&d)? else {
        return Ok(None);
    };
    if let (true, Plan::ForeignRel { relids, cost, .. }) = (is_join, p) {
        // (no local join plan: nothing is rechecked)
        return Ok(Some(Plan::ForeignRel {
            relid,
            relids: relids.clone(),
            layout: Vec::new(),
            tlist: Vec::new(),
            qual: Vec::new(),
            fdw: Box::new(ForeignScan {
                private,
                exprs: f.exprs.clone(),
                operation: Some(q.command_type),
                remote: Vec::new(),
                cost: None,
                sorted: false,
                keys: Vec::new(),
                lock: "",
                async_capable: false,
                attrs: Vec::new(),
                user: f.user,
                names: Vec::new(),
            }),
            cost: *cost,
            outer: None,
        }));
    }
    // (a member keeps its output columns: its rows carry its tableoid up
    // to the ModifyTable)
    let cols = match (member, p) {
        (Some(_), Plan::SeqScan { cols, .. }) => cols.clone(),
        _ => Vec::new(),
    };
    Ok(Some(Plan::SeqScan {
        parallel: 0,
        scanrelid: rti,
        relid,
        cols,
        qual_only: 0,
        qual: Vec::new(),
        sample: None,
        fdw: Some(Box::new(ForeignScan {
            private,
            exprs: f.exprs.clone(),
            operation: Some(q.command_type),
            remote: Vec::new(),
            cost: None,
            sorted: false,
            keys: Vec::new(),
            lock: "",
            async_capable: false,
            attrs: Vec::new(),
            user: f.user,
            names: Vec::new(),
        })),
    }))
}

pub(crate) fn renumber_junk(tl: &mut [TargetEntry]) {
    let mut next = (tl.iter().filter(|t| !t.resjunk).map(|t| t.resno)).fold(0, i16::max);
    for t in tl.iter_mut().filter(|t| t.resjunk) {
        next += 1;
        t.resno = next;
    }
}

fn rels_of(n: &JoinNode, out: &mut impl Extend<usize>) {
    match n {
        JoinNode::Rel(r) => out.extend([*r]),
        JoinNode::Join(j) => {
            rels_of(&j.larg, out);
            rels_of(&j.rarg, out);
        }
    }
}

/// Relations on the nullable side of some outer join.
pub(crate) fn nullable(n: &JoinNode, out: &mut BTreeSet<usize>) {
    if let JoinNode::Join(j) = n {
        nullable(&j.larg, out);
        nullable(&j.rarg, out);
        if matches!(j.jointype, JoinType::Right | JoinType::Full) {
            rels_of(&j.larg, out);
        }
        if matches!(j.jointype, JoinType::Left | JoinType::Full) {
            rels_of(&j.rarg, out);
        }
    }
}

/// Whether `e` calls a set-returning function.
fn has_srf(e: &Expr) -> bool {
    matches!(e, Expr::Func(f) if f.funcretset) || e.children().into_iter().any(has_srf)
}

/// `e` is a set-returning call itself.
fn bottom_srf_call(e: &Expr) -> bool {
    matches!(e, Expr::Func(f) if f.funcretset) || matches!(e, Expr::Op(o) if o.opretset)
}

/// The set-returning calls in `e` that have none in their arguments.
fn bottom_srfs<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match e {
        Expr::Func(f) if f.funcretset && !f.args.iter().any(has_srf) => {
            if !out.contains(&e) {
                out.push(e);
            }
        }
        _ => e.children().for_each(|c| bottom_srfs(c, out)),
    }
}

/// Replace the calls in `srfs` with Vars `(varno, i + 1)`.
fn replace_srfs(e: &mut Expr, srfs: &[Expr], varno: usize) {
    if let Some(i) = srfs.iter().position(|s| s == e) {
        *e = crate::analyze::var(varno, i as i16 + 1, e.typ(), e.typmod(), e.collation());
        return;
    }
    for c in e.children_mut() {
        replace_srfs(c, srfs, varno);
    }
}

/// The first `ProjectSet`'s input target (`split_pathtarget_at_srfs`): the
/// Vars the SRFs read, by nesting level, then those the rest reads, in the
/// order they come up.
fn srf_input_vars(tlist: &[Expr]) -> Vec<Var> {
    fn walk(e: &Expr, cur: &mut Vec<Var>, levels: &mut Vec<Vec<Var>>) -> usize {
        match e {
            Expr::Var(v) => {
                cur.push(v.clone());
                0
            }
            _ if bottom_srf_call(e) => {
                let mut inner = Vec::new();
                let d = e
                    .children()
                    .map(|c| walk(c, &mut inner, levels))
                    .max()
                    .unwrap_or(0)
                    + 1;
                if levels.len() <= d {
                    levels.resize(d + 1, Vec::new());
                }
                levels[d].extend(inner);
                d
            }
            _ => e
                .children()
                .map(|c| walk(c, cur, levels))
                .max()
                .unwrap_or(0),
        }
    }
    let (mut top, mut levels) = (Vec::new(), vec![Vec::new()]);
    for e in tlist {
        walk(e, &mut top, &mut levels);
    }
    let mut vars: Vec<Var> = Vec::new();
    for v in levels.into_iter().skip(1).flatten().chain(top) {
        if !vars
            .iter()
            .any(|x| x.varno == v.varno && x.varattno == v.varattno)
        {
            vars.push(v);
        }
    }
    vars
}

/// Split set-returning functions out of a projection into `ProjectSet`s
/// under it, one level per nesting depth (`split_pathtarget_at_srfs`): the
/// first level runs the calls whose arguments have none, the next the
/// calls over those, and so on; the projection reads their results. The
/// projection's qual (WHERE or HAVING) filters the lowest level's input.
fn project_set(_cat: &CatalogSnapshot, plan: Plan) -> Result<Plan> {
    let Plan::Result {
        mut tlist,
        qual,
        mut child,
    } = plan
    else {
        unreachable!()
    };
    if !tlist.iter().any(has_srf) {
        return Ok(Plan::Result { tlist, qual, child });
    }
    // An Agg returns the first ProjectSet's input target
    // (split_pathtarget_at_srfs): the columns the SRFs read, by nesting
    // level, then those the rest reads, in the order they come up.
    if qual.is_empty()
        && let Some(agg) =
            child.take_if(|c| matches!(&**c, Plan::Agg { layout, .. } if !layout.is_empty()))
    {
        let vars = srf_input_vars(&tlist);
        child = Some(Box::new(Plan::Project {
            layout: vars.iter().map(|v| (v.varno, v.varattno)).collect(),
            tlist: vars.into_iter().map(Expr::Var).collect(),
            child: agg,
        }));
    }
    // Over a Gather Merge, that target is a Result under it (planner.c
    // create_ordered_paths' apply_projection_to_path), the merge keys
    // naming its columns.
    if qual.is_empty()
        && let Some(Plan::Gather {
            child: sorted,
            merge,
            ..
        }) = child.as_deref_mut()
        && !merge.is_empty()
    {
        let vars = srf_input_vars(&tlist);
        let pos = |a: i16| {
            vars.iter()
                .position(|v| v.varno == RESULT_VARNO && v.varattno == a)
        };
        let keys: Option<Vec<SortKey>> = (merge.iter())
            .map(|k| {
                Some(SortKey {
                    col: pos(k.col as i16 + 1)?,
                    ..k.clone()
                })
            })
            .collect();
        if let Some(keys) = keys
            && vars
                .iter()
                .all(|v| v.varno == RESULT_VARNO && v.varlevelsup == 0)
        {
            for e in tlist.iter_mut() {
                crate::nodes::read::map_vars(e, 0, &mut |v, d| {
                    (v.varno == RESULT_VARNO && v.varlevelsup == d).then(|| {
                        Expr::Var(Var {
                            varattno: pos(v.varattno).unwrap() as i16 + 1,
                            ..v.clone()
                        })
                    })
                });
            }
            *merge = keys;
            let inner = std::mem::replace(
                &mut **sorted,
                Plan::Result {
                    tlist: Vec::new(),
                    qual: Vec::new(),
                    child: None,
                },
            );
            **sorted = Plan::Result {
                tlist: vars.into_iter().map(Expr::Var).collect(),
                qual: Vec::new(),
                child: Some(Box::new(inner)),
            };
        }
    }
    // no FROM: the SRFs run over a one-row empty Result, as in stock
    let mut qual = Some(qual);
    child = child.or_else(|| {
        Some(Box::new(Plan::Result {
            tlist: Vec::new(),
            qual: qual.take().unwrap_or_default(),
            child: None,
        }))
    });
    let mut varno = PROJSET_VARNO;
    loop {
        let mut found = Vec::new();
        for e in &tlist {
            bottom_srfs(e, &mut found);
        }
        if found.is_empty() {
            break;
        }
        let srfs: Vec<Expr> = found.into_iter().cloned().collect();
        for e in tlist.iter_mut() {
            replace_srfs(e, &srfs, varno);
        }
        child = Some(Box::new(Plan::ProjectSet {
            srfs,
            varno,
            qual: qual.take().unwrap_or_default(),
            child,
        }));
        varno -= 1;
    }
    Ok(Plan::Result {
        tlist,
        qual: Vec::new(),
        child,
    })
}

/// The final target list over a sort-input target, and the sort input's
/// columns as target entries (for the Sort and Unique keys).
type SortInput = (Vec<Expr>, Vec<TargetEntry>);

/// `p` with the foreign scan or join under its projections replaced by
/// `f`'s.
fn swap_foreign_leaf(p: &Plan, f: &mut dyn FnMut(&Plan) -> Option<Plan>) -> Option<Plan> {
    match p {
        Plan::Result {
            tlist,
            qual,
            child: Some(c),
        } if qual.is_empty() => Some(Plan::Result {
            tlist: tlist.clone(),
            qual: Vec::new(),
            child: Some(Box::new(swap_foreign_leaf(c, f)?)),
        }),
        Plan::SeqScan { fdw: Some(_), .. } | Plan::ForeignRel { .. } => f(p),
        _ => None,
    }
}

/// A parallel-safe projection right over a Gather (Merge) goes under it,
/// so the workers compute it (a ProjectSet's input too).
// matches pathnode.c apply_projection_to_path
fn project_below_gather(cat: &CatalogSnapshot, plan: Plan) -> Plan {
    match plan {
        // (over a Gather Merge on computed keys: under its Sort, the keys
        // naming the projection's columns)
        Plan::Result {
            ref tlist,
            child: Some(ref c),
            ..
        } if matches!(&**c, Plan::Gather { exprs, .. } if !exprs.is_empty())
            && parallel::safe(cat, tlist) =>
        {
            sort_input_below_gather(plan)
        }
        Plan::Result {
            tlist,
            qual,
            child: Some(c),
        } if qual.is_empty()
            && matches!(&*c, Plan::Gather { exprs, .. } if exprs.is_empty())
            && parallel::safe(cat, &tlist) =>
        {
            let Plan::Gather {
                child,
                workers,
                single_copy,
                invisible,
                merge,
                rows,
                ..
            } = *c
            else {
                unreachable!()
            };
            Plan::Gather {
                rows: rows.filter(|_| qual.is_empty()),
                child: Box::new(Plan::Result {
                    tlist,
                    qual,
                    child: Some(child),
                }),
                workers,
                single_copy,
                invisible,
                merge,
                exprs: Vec::new(),
            }
        }
        Plan::ProjectSet {
            srfs,
            varno,
            qual,
            child: Some(c),
        } => Plan::ProjectSet {
            srfs,
            varno,
            qual,
            child: Some(Box::new(project_below_gather(cat, *c))),
        },
        p => p,
    }
}

/// The sort-input projection over a Gather Merge goes under it and its
/// Sort, onto the scan/join (stock applies it as the scan/join target to
/// the partial paths before `generate_useful_gather_paths`): the sort keys
/// then name its columns. Unchanged if a key isn't one of its plain Vars
/// or computed sort expressions.
// matches planner.c apply_scanjoin_target_to_paths
fn sort_input_below_gather(plan: Plan) -> Plan {
    let Plan::Result {
        tlist,
        qual,
        child: Some(c),
    } = plan
    else {
        return plan;
    };
    let remap = |keys: &[SortKey], layout: &[(usize, i16)], exprs: &[Expr]| {
        (keys.iter())
            .map(|k| {
                let col = match layout.get(k.col) {
                    Some(&(vn, va)) => tlist.iter().position(|e| {
                        matches!(e, Expr::Var(v) if v.varno == vn && v.varattno == va && v.varlevelsup == 0)
                    }),
                    None => tlist.iter().position(|e| *e == exprs[k.col - layout.len()]),
                }?;
                Some(SortKey { col, ..k.clone() })
            })
            .collect::<Option<Vec<_>>>()
    };
    if qual.is_empty()
        && let Plan::Gather {
            child: s,
            merge,
            workers,
            single_copy,
            invisible,
            exprs: gexprs,
            rows,
        } = &*c
        && let Plan::Sort {
            keys,
            exprs,
            presorted,
            child: scan,
        } = &**s
        && exprs == gexprs
        && !merge.is_empty()
        && let layout = scan.layout()
        && let (Some(keys), Some(merge)) =
            (remap(keys, &layout, exprs), remap(merge, &layout, exprs))
    {
        return Plan::Gather {
            child: Box::new(Plan::Sort {
                keys,
                exprs: Vec::new(),
                presorted: *presorted,
                child: Box::new(Plan::Result {
                    tlist,
                    qual,
                    child: Some(scan.clone()),
                }),
            }),
            merge,
            exprs: Vec::new(),
            workers: *workers,
            single_copy: *single_copy,
            invisible: *invisible,
            rows: *rows,
        };
    }
    Plan::Result {
        tlist,
        qual,
        child: Some(c),
    }
}

/// matches planner.c `make_sort_input_target`: with ORDER BY, the
/// set-returning and volatile columns that aren't sort / group / DISTINCT
/// keys run after the Sort and Unique (SRFs only if none is a key). The
/// projection `plan` then computes the other columns and the Vars the
/// postponed ones read; the returned final target list reads those as
/// `(RESULT_VARNO, n)`.
///
/// ponytail: expensive columns aren't postponed under a LIMIT (no row
/// changes), nor columns with subqueries (nor any SRF if one has one).
fn make_sort_input_target(
    cat: &CatalogSnapshot,
    q: &Query,
    plan: Plan,
) -> (Plan, Option<SortInput>) {
    let Plan::Result {
        tlist,
        qual,
        child: Some(child),
    } = plan
    else {
        return (plan, None);
    };
    // (the cheap tests of the bail-out below first)
    if q.sort_clause.iter().all(|sc| const_sort_key(cat, q, sc))
        || tlist.len() != q.target_list.len()
    {
        let plan = Plan::Result {
            tlist,
            qual,
            child: Some(child),
        };
        return (plan, None);
    }
    let keyed = |i: usize| q.target_list.get(i).is_none_or(|t| t.ressortgroupref != 0);
    let opaque = |e: &Expr| has_sublink(e) || has_subplan(e);
    let srf_col = |i: usize| !keyed(i) && has_srf(&tlist[i]);
    let correlated = |e: &Expr| {
        let mut c = has_subplan(e);
        walk_expr(e, 0, &mut |x, d| {
            c |= matches!(x, Expr::Var(v) if d > 0 && v.varlevelsup == d);
            !c
        });
        c
    };
    let srf_keys = (0..tlist.len()).any(|i| keyed(i) && has_srf(&tlist[i]));
    let srfs = !srf_keys && (0..tlist.len()).any(srf_col);
    let postpone: Vec<bool> = (0..tlist.len())
        .map(|i| {
            if srf_col(i) {
                srfs
            } else {
                // a column with a correlated subquery is expensive (more
                // than 10 cpu_operator_cost): postponed with the SRFs
                !keyed(i)
                    && if opaque(&tlist[i]) {
                        srfs && correlated(&tlist[i])
                    } else {
                        cost::func_volatility(cat, &tlist[i], b'v')
                    }
            }
        })
        .collect();
    if (0..tlist.len()).any(|i| postpone[i] && srf_col(i) && opaque(&tlist[i]))
        || !postpone.contains(&true)
    {
        let plan = Plan::Result {
            tlist,
            qual,
            child: Some(child),
        };
        return (plan, None);
    }
    let out_var = |col: usize, e: &Expr| {
        crate::analyze::var(
            RESULT_VARNO,
            col as i16 + 1,
            e.typ(),
            e.typmod(),
            e.collation(),
        )
    };
    let (mut lower, mut entries, mut top) = (Vec::new(), Vec::new(), Vec::new());
    for (i, e) in tlist.iter().enumerate() {
        top.push(if postpone[i] {
            e.clone()
        } else {
            lower.push(e.clone());
            entries.push(q.target_list[i].clone());
            out_var(lower.len() - 1, e)
        });
    }
    for (i, e) in top.iter_mut().enumerate() {
        if !postpone[i] {
            continue;
        }
        crate::nodes::read::map_vars(e, 0, &mut |v, d| {
            if v.varlevelsup != d {
                return None;
            }
            let me = Expr::Var(Var {
                varlevelsup: 0,
                ..v.clone()
            });
            let col = lower.iter().position(|x| *x == me).unwrap_or_else(|| {
                lower.push(me.clone());
                lower.len() - 1
            });
            let Expr::Var(o) = out_var(col, &me) else {
                unreachable!()
            };
            Some(Expr::Var(Var {
                varlevelsup: d,
                ..o
            }))
        });
    }
    let plan = Plan::Result {
        tlist: lower,
        qual,
        child: Some(child),
    };
    (plan, Some((top, entries)))
}

/// A sort clause over a constant (as [`const_expr`]: outer references
/// too): its pathkey is redundant (`get_eclass_for_sort_expr` marks the
/// class `ec_has_const`). Not under grouping sets, which null the
/// grouped constant (a Var there).
fn const_sort_key(cat: &CatalogSnapshot, q: &Query, sc: &SortGroupClause) -> bool {
    // (only empty grouping sets null nothing)
    q.set_operations.is_none()
        && (q.grouping_sets.is_empty() || q.group_clause.is_empty())
        && const_expr(cat, &q.target_list[sort_group_col(&q.target_list, sc)].expr)
}

/// A sort key that is a constant as far as this query level goes
/// (equivclass.c `get_eclass_for_sort_expr` marks its class
/// `ec_has_const`): no Vars of this level (sublinks' queries included),
/// nothing volatile, set-returning, aggregate or window.
fn const_expr(cat: &CatalogSnapshot, e: &Expr) -> bool {
    let mut ok = sublinks::level_varnos(e, 0).is_empty() && !cost::func_volatility(cat, e, b'v');
    walk_expr(e, 0, &mut |x, d| {
        ok &= d > 0
            || !matches!(
                x,
                Expr::Aggref(_) | Expr::WindowFunc(_) | Expr::GroupingFunc(_)
            ) && !matches!(x, Expr::Func(f) if f.funcretset);
        ok
    });
    ok
}

/// The target list position of a sort or group clause's expression.
pub(crate) fn sort_group_col(tlist: &[TargetEntry], sc: &SortGroupClause) -> usize {
    tlist
        .iter()
        .position(|t| t.ressortgroupref == sc.tle_sort_group_ref)
        .unwrap()
}

/// Sort input column `col` by `sc`'s ordering operator, through its btree
/// comparison function.
pub(crate) fn sort_key(
    cat: &CatalogSnapshot,
    sc: &SortGroupClause,
    col: usize,
    collation: Option<Oid>,
) -> Result<SortKey> {
    let (family, intype, strategy) = crate::analyze::ordering_op_properties(cat, sc.sortop)
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "operator %u is not a valid ordering operator", sc.sortop
            )
        })?;
    let cmp = cat
        .amproc(family, intype, intype, BTORDER_PROC)
        .ok_or_else(|| {
            error!(
                sqlstate::INTERNAL_ERROR,
                "missing support function %d(%u,%u) in opfamily %u",
                BTORDER_PROC,
                intype,
                intype,
                family
            )
        })?;
    debug_assert!(
        cat.opfamily(family)
            .is_some_and(|f| f.opfmethod == BTREE_AM_OID)
    );
    Ok(SortKey {
        col,
        cmp_proc: cmp.amproc,
        opfamily: Some((family, intype)),
        reverse: strategy == 5,
        nulls_first: sc.nulls_first,
        collation,
    })
}

/// The hash function and equality function of grouping values of type
/// `typ` by equality operator `eqop` (`grouping_is_hashable`), if
/// hashable here.
fn group_hash_procs(cat: &CatalogSnapshot, eqop: Oid, typ: Oid) -> Option<(Oid, Oid)> {
    if joinpath::POLYMORPHIC_EQ.contains(&eqop) && !type_hashable(cat, typ) {
        return None;
    }
    let (hf, _) = crate::exec::hashjoin::hash_procs(cat, eqop)?;
    let eq = cat.oper(eqop)?.oprcode;
    let runs = |f| crate::exec::expr::function_support(cat, f).is_ok();
    (runs(hf) && runs(eq)).then_some((hf, eq))
}

/// typcache.c `TYPECACHE_HASH_PROC`: `typ`'s default hash opclass has a
/// hash function that works for it: an array's if its element type is
/// hashable, a composite's if all its columns are (never plain RECORD),
/// a range's if its subtype is. ponytail: multiranges never.
// matches src/backend/utils/cache/typcache.c lookup_type_cache
pub(super) fn type_hashable(cat: &CatalogSnapshot, typ: Oid) -> bool {
    const HASH_AM: Oid = 405;
    let t = cat.base_type(typ);
    let Some(opc) = (cat.default_opclass(t, HASH_AM).ok().flatten()).and_then(|o| cat.opclass(o))
    else {
        return false;
    };
    let Some(p) = cat.amproc(opc.opcfamily, opc.opcintype, opc.opcintype, 1) else {
        return false;
    };
    match p.amproc {
        // hash_array: array_element_has_hashing
        626 => cat
            .typ(t)
            .is_some_and(|ty| ty.typelem != 0 && type_hashable(cat, ty.typelem)),
        // hash_record: record_fields_have_hashing
        6192 => cat.typ(t).is_some_and(|ty| {
            ty.typrelid != 0
                && (cat.attributes(ty.typrelid).iter())
                    .filter(|a| a.attnum > 0 && !a.attisdropped)
                    .all(|a| type_hashable(cat, a.atttypid))
        }),
        // hash_range: range_element_has_hashing
        3902 => cat
            .range(t)
            .is_some_and(|r| type_hashable(cat, r.rngsubtype)),
        4278 => false,
        _ => true,
    }
}

/// The type of the grouped expression of `sgc` in `q`'s target list.
fn sgc_type(q: &Query, sgc: &SortGroupClause) -> Oid {
    (q.target_list.iter())
        .find(|t| t.ressortgroupref == sgc.tle_sort_group_ref)
        .map_or(0, |t| t.expr.typ())
}

/// The sort clauses a grouping plan returns its rows in (None: unsorted).
type Sorted = Option<Vec<SortGroupClause>>;

/// A finished plan's costs for choosing among grouping strategies.
#[derive(Clone, Copy)]
struct Path {
    disabled: u32,
    startup: f64,
    total: f64,
    /// Ends in sorted grouping (has its pathkeys).
    sorted: bool,
    /// `parallel_safe`: no Gather in it.
    // ponytail: ignores consider_parallel (a parallel-restricted target
    // with a Gather below compares as safe vs unsafe, stock: both unsafe)
    safe: bool,
    rows: f64,
}

/// Whether a Gather (or Gather Merge) is anywhere in `p`.
fn has_gather(p: &Plan) -> bool {
    matches!(p, Plan::Gather { .. })
        || (crate::explain::plan_children(p).into_iter()).any(has_gather)
}

/// Sort clauses without those repeating an earlier one's expression and
/// order (`pathkey_is_redundant`: already in the list).
fn drop_repeated<'c>(q: &Query, l: Vec<&'c SortGroupClause>) -> Vec<&'c SortGroupClause> {
    let expr =
        |c: &SortGroupClause| cost::strip(&q.target_list[sort_group_col(&q.target_list, c)].expr);
    let mut out: Vec<&SortGroupClause> = Vec::new();
    for c in l {
        if !out
            .iter()
            .any(|o| o.sortop == c.sortop && o.nulls_first == c.nulls_first && expr(o) == expr(c))
        {
            out.push(c);
        }
    }
    out
}

/// Whether `p` returns its rows in some order (has pathkeys): it ends in
/// a Sort or a sorted grouping.
fn has_pathkeys(mut p: &Plan) -> bool {
    loop {
        p = match p {
            Plan::Sort { .. } => return true,
            Plan::SeqScan { fdw: Some(f), .. } | Plan::ForeignRel { fdw: f, .. } => {
                return f.sorted;
            }
            Plan::Agg { sets: Some(s), .. } => {
                let r = &s.rollups;
                return r.len() == 1 && r[0].hashed.is_none() && r[0].lens[0] > 0;
            }
            Plan::Agg { group, hashed, .. } => return hashed.is_none() && !group.is_empty(),
            Plan::SetOp { hashed, .. } => return hashed.is_none(),
            Plan::Gather { merge, .. } if !merge.is_empty() => return true,
            Plan::Append { merge, ordered, .. } if !merge.is_empty() || *ordered => return true,
            Plan::Limit { child, .. }
            | Plan::LockRows { child, .. }
            | Plan::Unique { child, .. } => child,
            Plan::Result { child: Some(c), .. }
            | Plan::ProjectSet { child: Some(c), .. }
            | Plan::Project { child: c, .. } => c,
            _ => return false,
        }
    }
}

/// The lone group key a sorted grouping plan `p` returns its rows in.
fn sorted_group_key(mut p: &Plan) -> Option<&SortKey> {
    loop {
        p = match p {
            Plan::Agg {
                group,
                hashed: None,
                sets: None,
                ..
            } if group.len() == 1 => return Some(&group[0]),
            Plan::Limit { child, .. } | Plan::Project { child, .. } => child,
            Plan::Result { child: Some(c), .. } => c,
            _ => return None,
        }
    }
}

/// The disabled nodes (`disabled_nodes`) the plans of [`Planner::agg`]
/// differ in: Sorts above and below the grouping and a hashed Agg.
fn upper_disabled(mut p: &Plan, en: &indxpath::Enable) -> u32 {
    let mut n = 0;
    loop {
        p = match p {
            Plan::Sort {
                child, presorted, ..
            } => {
                n += (!en.sort && *presorted == 0) as u32;
                child
            }
            Plan::Agg {
                sets: Some(s),
                child,
                ..
            } => {
                for r in &s.rollups {
                    n += (r.hashed.is_some() && !en.hashagg) as u32 + (r.sort && !en.sort) as u32;
                }
                n += (matches!(**child, Plan::Sort { .. }) && !en.sort) as u32;
                // and its input's: it may be a presorted path
                let input = match &**child {
                    Plan::Sort { child, .. } => child,
                    c => c,
                };
                return n + tree_disabled(input, en);
            }
            Plan::Agg {
                hashed,
                child,
                layout,
                split,
                ..
            } => {
                n += (hashed.is_some() && !en.hashagg) as u32;
                if layout.is_empty() || *split == AggSplit::Final {
                    // hashed DISTINCT
                    child
                } else {
                    n += (matches!(**child, Plan::Sort { .. }) && !en.sort) as u32;
                    let input = match &**child {
                        Plan::Sort { child, .. } => child,
                        c => c,
                    };
                    return n + tree_disabled(input, en);
                }
            }
            Plan::Limit { child, .. }
            | Plan::LockRows { child, .. }
            | Plan::Unique { child, .. }
            | Plan::WindowAgg { child, .. } => child,
            // a MinMaxAggPath: its InitPlans' (create_minmaxagg_path)
            Plan::Result {
                child: None, tlist, ..
            } => {
                let mut sps = 0;
                for e in tlist {
                    walk_expr(e, 0, &mut |n, _| {
                        if let Expr::SubPlan(sp) = n {
                            sps += sp.disabled;
                        }
                        true
                    });
                }
                return n + sps;
            }
            Plan::Result { child: Some(c), .. }
            | Plan::ProjectSet { child: Some(c), .. }
            | Plan::Project { child: c, .. } => c,
            Plan::SetOp {
                hashed,
                left,
                right,
                ..
            } => {
                // ponytail: not disabled when the table looks too big for
                // hash_mem
                n += (hashed.is_some() && !en.hashagg) as u32;
                for c in [left, right] {
                    n += (matches!(**c, Plan::Sort { .. }) && !en.sort) as u32;
                }
                return n;
            }
            // a Gather (create_gather_path / create_gather_merge_path: its
            // own plus every disabled node of the partial plan below), a
            // scan or a join: the whole subtree's
            _ => return n + tree_disabled(p, en),
        }
    }
}

/// The disabled nodes of a whole plan (`disabled_nodes`), for plans whose
/// inputs differ too (a Merge Append's sorted children).
fn tree_disabled(p: &Plan, en: &indxpath::Enable) -> u32 {
    let own = crate::explain::node_disabled(p, en) as u32;
    own + (crate::explain::plan_children(p).into_iter())
        .map(|c| tree_disabled(c, en))
        .sum::<u32>()
}

/// An order on a set operation's columns: (column, clause) keys, and the
/// set operation's column types.
struct SetOpOrder {
    keys: Vec<(usize, SortGroupClause)>,
    col_types: Vec<Oid>,
    col_collations: Vec<Oid>,
    /// A UNION ALL flattened into an appendrel (`flatten_simple_union_all`).
    appendrel: bool,
}

impl SetOpOrder {
    /// Every column, by the set operation's group clauses.
    fn of(op: &SetOperationStmt) -> SetOpOrder {
        SetOpOrder {
            keys: op.group_clauses.iter().cloned().enumerate().collect(),
            col_types: op.col_types.clone(),
            col_collations: op.col_collations.clone(),
            appendrel: false,
        }
    }

    fn sort_keys(&self, cat: &CatalogSnapshot) -> Result<Vec<SortKey>> {
        (self.keys.iter())
            .map(|(col, sc)| {
                let k = sort_key(cat, sc, *col, self.col_collations.get(*col).copied())?;
                Ok(k)
            })
            .collect()
    }
}

/// `is_simple_union_all_recurse`: only UNION ALLs, with `top`'s column
/// types.
fn simple_union_all(op: &SetOperationStmt, top: &SetOperationStmt) -> bool {
    op.op == SetOpKind::Union
        && op.all
        && op.col_types == top.col_types
        && [&op.larg, &op.rarg].into_iter().all(|c| match c {
            SetOpChild::Op(o) => simple_union_all(o, top),
            SetOpChild::Leaf(_) => true,
        })
}

/// A set operation leaf that can be planned a second time, sorted, without
/// side effects (no subplans, WITH queries or upper steps of its own).
fn simple_setop_leaf(sq: &Query) -> bool {
    let mut sublink = false;
    walk_query(sq, 0, &mut |e, _| {
        sublink |= matches!(e, Expr::SubLink(_));
        !sublink
    });
    !sublink
        && (sq.rtable.iter())
            .all(|r| matches!(r.kind, RteKind::Relation { .. } | RteKind::Join { .. }))
        && sq.cte_list.is_empty()
        && sq.sort_clause.is_empty()
        && sq.group_clause.is_empty()
        && sq.grouping_sets.is_empty()
        && sq.having_qual.is_none()
        && !sq.has_aggs
        && sq.distinct_clause.is_empty()
        && !sq.has_window_funcs
        && sq.limit_count.is_none()
        && sq.limit_offset.is_none()
        && sq.row_marks.is_empty()
        && sq.set_operations.is_none()
}

/// `compare_path_costs_fuzzily`: Some(true) if `a` is better, Some(false)
/// if `b` is, None if they're different (each better on one cost).
fn fuzzy_better(a: &Path, b: &Path, fuzz: f64, startup: bool) -> Option<Option<bool>> {
    if a.disabled != b.disabled {
        return Some(Some(a.disabled < b.disabled));
    }
    if a.total > b.total * fuzz {
        return (!(startup && b.startup > a.startup * fuzz)).then_some(Some(false));
    }
    if b.total > a.total * fuzz {
        return (!(startup && a.startup > b.startup * fuzz)).then_some(Some(true));
    }
    if a.startup > b.startup * fuzz {
        return Some(Some(false));
    }
    if b.startup > a.startup * fuzz {
        return Some(Some(true));
    }
    // fuzzily equal
    Some(None)
}

/// `add_path` among plans whose pathkeys are the grouping's (`sorted`)
/// or none.
fn add_path(list: &mut Vec<(usize, Path)>, new: (usize, Path), startup: bool) {
    let sorted = |i: usize| {
        if i == new.0 {
            new.1.sorted
        } else {
            list.iter().find(|k| k.0 == i).is_some_and(|k| k.1.sorted)
        }
    };
    let keys: Vec<(usize, bool)> = list.iter().map(|k| (k.0, sorted(k.0))).collect();
    let n = new.1.sorted;
    add_path_by(
        list,
        new,
        |o| {
            let o = keys.iter().find(|k| k.0 == o).is_some_and(|k| k.1);
            Some((n != o).then_some(n))
        },
        startup,
    );
}

/// `add_path`, with `cmp_keys(old)` comparing the new path's pathkeys to
/// old path `old`'s (`compare_pathkeys`): None if different, Some(None)
/// if equal, Some(Some(true)) if the new ones are better.
fn add_path_by(
    list: &mut Vec<(usize, Path)>,
    new: (usize, Path),
    cmp_keys: impl Fn(usize) -> Option<Option<bool>>,
    startup: bool,
) {
    let n = new.1;
    let mut accept = true;
    let mut i = 0;
    while i < list.len() {
        let old = list[i].1;
        let mut remove = false;
        let cost = fuzzy_better(&n, &old, 1.01, startup);
        let keys = match cost {
            None => None,
            Some(_) => cmp_keys(list[i].0),
        };
        // (a parallel-safe path wins a tie, and only one at least as
        // parallel safe beats another)
        match (cost, keys) {
            (None, _) | (_, None) => {}
            (Some(None), Some(keys)) => match keys {
                Some(true) => remove = n.safe || !old.safe,
                Some(false) => accept = n.safe && !old.safe,
                None if n.safe != old.safe => {
                    remove = n.safe;
                    accept = n.safe;
                }
                // (then the fewer rows)
                None if n.rows != old.rows => {
                    remove = n.rows < old.rows;
                    accept = remove;
                }
                None => {
                    if fuzzy_better(&n, &old, 1.0000000001, startup) == Some(Some(true)) {
                        remove = true;
                    } else {
                        accept = false;
                    }
                }
            },
            (Some(Some(true)), Some(keys)) => remove = keys != Some(false) && (n.safe || !old.safe),
            (Some(Some(false)), Some(keys)) => accept = keys == Some(true) || (n.safe && !old.safe),
        }
        if remove {
            list.remove(i);
        } else {
            i += 1;
        }
        if !accept {
            return;
        }
    }
    list.push(new);
}

/// `pathkeys_count_contained_in` over sort clauses: how many leading
/// clauses of `want` the rows sorted on `have` are sorted on already.
fn common_prefix(want: &[&SortGroupClause], have: &[&SortGroupClause]) -> usize {
    want.iter()
        .zip(have)
        .take_while(|(a, b)| {
            a.tle_sort_group_ref == b.tle_sort_group_ref
                && a.sortop == b.sortop
                && a.nulls_first == b.nulls_first
        })
        .count()
}

fn want_of(l: &[SortGroupClause]) -> Vec<&SortGroupClause> {
    l.iter().collect()
}

/// A column of an `Agg`'s output.
fn agg_var(attno: usize, like: &Expr) -> Expr {
    crate::analyze::var(
        AGG_VARNO,
        attno as i16,
        like.typ(),
        like.typmod(),
        like.collation(),
    )
}

/// `e` as the projection above an `Agg` computes it: grouped expressions
/// and aggregate calls become `Agg` output columns (each distinct
/// aggregate once, added to `aggs`). Other columns stay Vars (grouped by
/// functional dependency: the group's first row has them).
fn upper_expr(
    e: &Expr,
    groups: &[&Expr],
    aggs: &mut Vec<Aggref>,
    gfs: &mut Vec<GroupingFunc>,
    gsets: bool,
) -> Expr {
    // Under grouping sets a variable-free group key read anywhere but as
    // its own output column is a separate PlaceHolderVar, never nulled by
    // the grouping step (matches optimizer/util/var.c
    // mark_nullable_by_grouping: each one gets a new phid). The input
    // computes it, so a group with no input row reads NULL.
    if let Some(i) = groups.iter().position(|g| *g == e) {
        if !(gsets && !e.has_vars()) {
            return agg_var(i + 1, e);
        }
        return crate::analyze::var(
            GSET_PHV_VARNO,
            (i + 1) as i16,
            e.typ(),
            e.typmod(),
            e.collation(),
        );
    }
    if let Expr::Aggref(a) = e {
        let j = aggs.iter().position(|x| x == &**a).unwrap_or_else(|| {
            aggs.push((**a).clone());
            aggs.len() - 1
        });
        return agg_var(groups.len() + j + 1, e);
    }
    if let Expr::GroupingFunc(g) = e {
        let j = gfs.iter().position(|x| x == &**g).unwrap_or_else(|| {
            gfs.push((**g).clone());
            gfs.len() - 1
        });
        return crate::analyze::var(AGG_VARNO, -1 - j as i16, types::typoid::INT4, -1, 0);
    }
    let mut out = e.clone();
    for c in out.children_mut() {
        *c = upper_expr(c, groups, aggs, gfs, gsets);
    }
    out
}

fn strip_relabel(mut e: &Expr) -> &Expr {
    while let Expr::Relabel(r) = e {
        e = &r.arg;
    }
    e
}

/// The pathkey of one sort clause over `e`, with the clause and expression.
fn keyed(
    cat: &CatalogSnapshot,
    tlist: &[TargetEntry],
    sc: &SortGroupClause,
    e: &Expr,
) -> Option<(indxpath::PathKey, SortGroupClause, Expr)> {
    let mut pk = indxpath::sort_pathkeys(cat, tlist, std::slice::from_ref(sc), &[])?;
    // Constants are redundant keys.
    let pk = pk
        .pop()
        .filter(|_| !matches!(cost::strip(e), Expr::Const(_)))?;
    Some((pk, sc.clone(), e.clone()))
}

/// `adjust_group_pathkeys_for_groupagg`: the aggregates (by index) that
/// share the best presorted input and the full sort keys (the group
/// keys, then theirs) it needs.
#[allow(clippy::type_complexity)]
fn best_agg_pathkeys(
    cat: &CatalogSnapshot,
    aggs: &[Aggref],
    gk: &[(indxpath::PathKey, SortGroupClause, Expr)],
) -> (Vec<usize>, Vec<(indxpath::PathKey, SortGroupClause, Expr)>) {
    type K = (indxpath::PathKey, SortGroupClause, Expr);
    let plain = |a: &Aggref| {
        a.args.iter().all(|t| {
            let mut e = &t.expr;
            while let Expr::Relabel(r) = e {
                e = &r.arg;
            }
            matches!(e, Expr::Var(_) | Expr::Const(_))
        })
    };
    let mut unprocessed: Vec<usize> = (0..aggs.len())
        .filter(|&i| {
            let a = &aggs[i];
            a.aggkind == b'n'
                && !(a.aggdistinct.is_empty() && a.aggorder.is_empty())
                && (a.aggfilter.is_none() || plain(a))
        })
        .collect();
    let (mut best, mut best_keys): (Vec<usize>, Vec<K>) = (Vec::new(), Vec::new());
    while unprocessed.len() > best.len() {
        let mut idx = Vec::new();
        let mut cur: Vec<K> = Vec::new();
        for i in unprocessed.clone() {
            let a = &aggs[i];
            let sl = if a.aggdistinct.is_empty() {
                &a.aggorder
            } else {
                &a.aggdistinct
            };
            let mut pk: Vec<K> = Vec::new();
            for sc in sl {
                let e = &a.args[sort_group_col(&a.args, sc)].expr;
                if let Some(k) = keyed(cat, &a.args, sc, e)
                    && !pk.iter().any(|x| x.0 == k.0)
                {
                    pk.push(k);
                }
            }
            if pk.iter().any(|k| cost::func_volatility(cat, &k.2, b'v')) {
                unprocessed.retain(|&x| x != i);
                continue;
            }
            // append_pathkeys
            let mut full: Vec<K> = gk.to_vec();
            for k in pk {
                if !full.iter().any(|x| x.0 == k.0) {
                    full.push(k);
                }
            }
            if cur.is_empty() {
                cur = full;
                idx.push(i);
            } else {
                let (x, y): (Vec<_>, Vec<_>) = (
                    cur.iter().map(|k| k.0.clone()).collect(),
                    full.iter().map(|k| k.0.clone()).collect(),
                );
                match indxpath::compare_pathkeys(&x, &y) {
                    indxpath::KeysCmp::Better2 => {
                        cur = full;
                        idx.push(i);
                    }
                    indxpath::KeysCmp::Better1 | indxpath::KeysCmp::Equal => idx.push(i),
                    indxpath::KeysCmp::Different => {}
                }
            }
        }
        unprocessed.retain(|x| !idx.contains(x));
        if idx.len() > best.len() {
            best = idx;
            best_keys = cur;
        }
    }
    (best, best_keys)
}

impl Planner<'_, '_> {
    /// The plans of a grouped query up to its projection over each input
    /// path (`add_paths_to_grouping_rel`): `inputs` are the FROM list's
    /// paths with their pathkeys, cheapest total first; each is grouped
    /// by the GROUP BY orders it could use (`get_useful_group_keys_orderings`),
    /// sorted as `make_ordered_path` would; the cheapest is also hashed.
    fn agg(
        &self,
        inputs: Vec<(Option<Plan>, Vec<indxpath::PathKey>)>,
        top_quals: Vec<Expr>,
        eager: Vec<(Plan, Vec<indxpath::PathKey>)>,
    ) -> Result<Vec<(Plan, Sorted)>> {
        let q = self.q;
        let (gpk, k) = self.group_pathkeys();
        if !q.grouping_sets.is_empty() {
            // the cheapest input, and those sorted on group_pathkeys
            // (consider_groupingsets_paths)
            let mut out = Vec::new();
            for (i, (child, keys)) in inputs.into_iter().enumerate() {
                if i == 0 || keys.starts_with(&gpk) {
                    let from = (&keys[..], i == 0);
                    out.extend(self.agg_one(
                        &q.group_clause,
                        child,
                        top_quals.clone(),
                        from,
                        i == 0,
                    )?);
                }
            }
            out = self.prune_grouped(out);
            out.sort_by_key(|c| c.1.is_none());
            return Ok(out);
        }
        let mut out = Vec::new();
        for (i, (child, keys)) in inputs.iter().enumerate() {
            for (j, gc) in self.group_orderings(&gpk, k, keys).iter().enumerate() {
                out.extend(self.agg_one(
                    gc,
                    child.clone(),
                    top_quals.clone(),
                    (keys, i == 0),
                    i == 0 && j == 0,
                )?);
            }
        }
        out.extend(self.partial_agg(&top_quals)?);
        let mut pw = self.partitionwise_agg(inputs[0].0.as_ref(), &top_quals)?;
        let eager = self.partially_grouped(eager, &mut pw);
        if !eager.is_empty() && top_quals.is_empty() {
            out.extend(self.eager_finalize(inputs[0].0.as_ref(), eager)?);
        }
        out.extend(pw);
        // (the wrapper's path comes after the local ones)
        out.extend(self.foreign_group(&inputs, &top_quals).map(|p| (p, None)));
        out = self.prune_grouped(out);
        // the sorted ones first (kept on a tie)
        out.sort_by_key(|c| c.1.is_none());
        Ok(out)
    }

    /// The partially grouped rel's `add_path` between the grouped paths
    /// (eager aggregation) and partial partitionwise aggregation's Append
    /// (`create_partial_grouping_paths` adds those first, then
    /// `create_partitionwise_grouping_paths` the Append): an unsorted one
    /// the other beats on cost goes, with what is finalized over it.
    fn partially_grouped(
        &self,
        mut eager: Vec<(Plan, Vec<indxpath::PathKey>)>,
        pw: &mut Vec<(Plan, Sorted)>,
    ) -> Vec<(Plan, Vec<indxpath::PathKey>)> {
        let Some(est) = self.estimator() else {
            return eager;
        };
        // a Finalize Agg's (sorted) plain Append of partial groupings
        fn append_of(p: &Plan) -> Option<&Plan> {
            let Plan::Result { child: Some(c), .. } = p else {
                return None;
            };
            let Plan::Agg {
                split: AggSplit::Final,
                child,
                ..
            } = &**c
            else {
                return None;
            };
            let a = match &**child {
                Plan::Sort { child, .. } => child,
                a => a,
            };
            matches!(a, Plan::Append { merge, parallel: 0, .. } if merge.is_empty()).then_some(a)
        }
        let cost = |p: &Plan| {
            let e = est.est(p, LVL);
            (e.startup, e.total)
        };
        let Some(a) = pw.iter().find_map(|(p, _)| append_of(p)).map(cost) else {
            return eager;
        };
        // (compare_path_costs_fuzzily: total, then startup)
        let beats = |x: (f64, f64), y: (f64, f64)| {
            x.1 * 1.01 < y.1 || (x.1 <= y.1 * 1.01 && x.0 * 1.01 < y.0)
        };
        let unsorted = |e: &(Plan, Vec<indxpath::PathKey>)| e.1.is_empty();
        let best = (eager.iter())
            .filter(|e| unsorted(e))
            .map(|e| cost(&e.0))
            .reduce(|x, y| if y.1 < x.1 { y } else { x });
        match best {
            Some(b) if beats(b, a) => pw.retain(|(p, _)| append_of(p).is_none()),
            Some(b) if beats(a, b) => eager.retain(|e| !unsorted(e)),
            _ => {}
        }
        eager
    }

    /// The grouped rel's `add_path`: grouping plans another one beats on
    /// cost (fuzzily) without worse pathkeys are dropped.
    fn prune_grouped(&self, cands: Vec<(Plan, Sorted)>) -> Vec<(Plan, Sorted)> {
        let Some(est) = self.estimator() else {
            return cands;
        };
        let en = self.g.env.unwrap().enable;
        let startup = self.q.limit_count.is_some();
        let keys = |c: &Sorted| c.clone().unwrap_or_default();
        let mut kept: Vec<(usize, Path)> = Vec::new();
        for (i, (p, s)) in cands.iter().enumerate() {
            let e = est.est(p, LVL);
            let new = Path {
                disabled: upper_disabled(p, &en),
                startup: e.startup,
                total: e.total,
                sorted: s.as_ref().is_some_and(|k| !k.is_empty()),
                safe: !has_gather(p),
                rows: e.rows,
            };
            let nk = keys(s);
            add_path_by(
                &mut kept,
                (i, new),
                |o| {
                    // compare_pathkeys: a prefix is worse
                    let ok = keys(&cands[o].1);
                    if nk == ok {
                        Some(None)
                    } else if nk.starts_with(&ok) {
                        Some(Some(true))
                    } else if ok.starts_with(&nk) {
                        Some(Some(false))
                    } else {
                        None
                    }
                },
                startup,
            );
        }
        let keep: HashSet<usize> = kept.iter().map(|k| k.0).collect();
        (cands.into_iter().enumerate())
            .filter(|(i, _)| keep.contains(i))
            .map(|(_, c)| c)
            .collect()
    }

    /// `get_useful_group_keys_orderings` (`group_keys_reorder_by_pathkeys`):
    /// GROUP BY as written (after `preprocess_groupclause`), and reordered
    /// to follow the leading `keys` of an input path where they're group
    /// keys. `gpk`: `group_pathkeys`, the first `k` the GROUP BY's.
    fn group_orderings(
        &self,
        gpk: &[indxpath::PathKey],
        k: usize,
        keys: &[indxpath::PathKey],
    ) -> Vec<Vec<SortGroupClause>> {
        let gc = &self.group_clause();
        let mut out = vec![gc.clone()];
        let en = self.g.env.map(|e| e.enable);
        if !en.is_some_and(|e| e.group_by_reordering)
            || keys.is_empty()
            || gpk.is_empty()
            || (keys.len() <= gpk.len() && keys == &gpk[..keys.len()])
        {
            return out;
        }
        let mut idx: Vec<usize> = Vec::new();
        for (i, pk) in keys.iter().enumerate() {
            match (gpk[..k].iter()).position(|g| g == pk) {
                Some(j) if i < k && !idx.contains(&j) => idx.push(j),
                _ => break,
            }
        }
        let n = idx.len();
        if n == 0 || !(self.incremental_sort() || n == k) {
            return out;
        }
        let rest: Vec<usize> = (0..k).filter(|j| !idx.contains(j)).collect();
        idx.extend(rest);
        if idx.iter().enumerate().any(|(a, &b)| a != b) {
            out.push(idx.iter().map(|&j| gc[j].clone()).collect());
        }
        out
    }

    /// One grouping plan of [`Planner::agg`]: by `gc` over `child`, whose
    /// rows come sorted on `from.0`; `from.1`: it's the cheapest input
    /// (else it's only used when presorted, or partly with incremental
    /// sort); `hash`: also the hashed grouping.
    fn agg_one(
        &self,
        gc: &[SortGroupClause],
        child: Option<Plan>,
        top_quals: Vec<Expr>,
        from: (&[indxpath::PathKey], bool),
        hash: bool,
    ) -> Result<Vec<(Plan, Sorted)>> {
        let q = self.q;
        let gc_groups: Vec<&Expr> = gc
            .iter()
            .map(|g| &q.target_list[sort_group_col(&q.target_list, g)].expr)
            .collect();
        // make_group_input_target: the group key columns come first, in
        // target list order (`pos`: each GROUP BY item's input column)
        let mut order: Vec<usize> = (0..gc.len()).collect();
        order.sort_by_key(|&i| sort_group_col(&q.target_list, &gc[i]));
        let mut pos = vec![0; gc.len()];
        for (c, &i) in order.iter().enumerate() {
            pos[i] = c;
        }
        let groups: Vec<&Expr> = order.iter().map(|&i| gc_groups[i]).collect();
        // (a grouped output column is its group key's column)
        let upper: Vec<&Expr> = (q.target_list.iter())
            .filter(|t| {
                !(t.ressortgroupref > 0
                    && gc.iter().any(|g| g.tle_sort_group_ref == t.ressortgroupref))
            })
            .map(|t| &t.expr)
            .chain(&q.having_qual)
            .collect();
        let gsets = !q.grouping_sets.is_empty();
        // The columns read above the Agg other than through group keys,
        // and the aggregates' and GROUPING()s' arguments (make_group_input_target:
        // PVC_RECURSE_AGGREGATES).
        let (mut found, mut found_gfs) = (Vec::new(), Vec::new());
        let mut computed: Vec<Expr> = Vec::new();
        for e in &upper {
            // (an expression's aggregates' columns come with it:
            // pull_var_clause recurses into them where they are)
            let n0 = found.len();
            computed.push(upper_expr(e, &groups, &mut found, &mut found_gfs, gsets));
            computed.extend(
                found[n0..]
                    .iter()
                    .map(|a| Expr::Aggref(Box::new(a.clone()))),
            );
        }
        for a in found_gfs.iter().flat_map(|g| &g.args) {
            computed.push(upper_expr(
                a,
                &groups,
                &mut Vec::new(),
                &mut Vec::new(),
                gsets,
            ));
        }
        // (add_new_columns_to_pathtarget: a group key column isn't
        // repeated; the aggregates read it as the key column)
        let key_col = |v: &Var| {
            (!gsets && v.varlevelsup == 0)
                .then(|| {
                    groups.iter().position(|g| {
                        matches!(g, Expr::Var(x) if x.varlevelsup == 0
                            && (x.varno, x.varattno) == (v.varno, v.varattno))
                    })
                })
                .flatten()
        };
        let mut vars: Vec<Var> = Vec::new();
        for v in computed.iter().flat_map(|e| e.vars()) {
            if v.varno != AGG_VARNO
                && key_col(v).is_none()
                && !vars
                    .iter()
                    .any(|x| x.varno == v.varno && x.varattno == v.varattno)
            {
                vars.push(v.clone());
            }
        }
        let mut input_tlist: Vec<Expr> = groups.iter().map(|&g| g.clone()).collect();
        input_tlist.extend(vars.iter().map(|v| match v.varno {
            GSET_PHV_VARNO => groups[v.varattno as usize - 1].clone(),
            _ => Expr::Var(v.clone()),
        }));
        let mut aggs = Vec::new();
        let mut gfs = Vec::new();
        let tlist: Vec<Expr> = q
            .target_list
            .iter()
            .map(|t| {
                // A grouped output column is its own group key, even if
                // another one is equal() (`GROUP BY x AS a, ROLLUP(x AS b)`).
                match gc.iter().position(|g| {
                    t.ressortgroupref > 0 && g.tle_sort_group_ref == t.ressortgroupref
                }) {
                    Some(i) => agg_var(pos[i] + 1, &t.expr),
                    None => upper_expr(&t.expr, &groups, &mut aggs, &mut gfs, gsets),
                }
            })
            .collect();
        let mut qual = Vec::new();
        if let Some(h) = &q.having_qual {
            conjuncts(
                upper_expr(h, &groups, &mut aggs, &mut gfs, gsets),
                &mut qual,
            );
        }
        let k = groups.len();
        let grouping: Vec<Vec<(usize, Option<Expr>)>> = gfs
            .iter()
            .map(|g| {
                (g.refs.iter().zip(&g.args))
                    .map(|(r, a)| {
                        let c = (gc.iter())
                            .position(|c| c.tle_sort_group_ref == *r)
                            .unwrap_or(0);
                        // (no key at all: every one was redundant; GROUPING()
                        // is 0 without grouping sets)
                        let col = pos.get(c).copied().unwrap_or(0);
                        (col, (gc_groups.get(c) != Some(&a)).then(|| a.clone()))
                    })
                    .collect()
            })
            .collect();
        let mut layout: Vec<(usize, i16)> = (1..=k).map(|i| (AGG_VARNO, i as i16)).collect();
        layout.extend(vars.iter().map(|v| (v.varno, v.varattno)));
        layout.extend((0..aggs.len()).map(|j| (AGG_VARNO, (k + j + 1) as i16)));
        layout.extend((0..gfs.len()).map(|j| (AGG_VARNO, -1 - j as i16)));

        // GROUPING_CAN_USE_SORT / GROUPING_CAN_USE_HASH
        let can_sort = gc.iter().all(|g| g.sortop != 0);
        let ordered = aggs
            .iter()
            .any(|a| a.aggkind != b'n' || !a.aggorder.is_empty() || !a.aggdistinct.is_empty());
        if !q.grouping_sets.is_empty() {
            // the scan computes the VIRTUAL columns (PlaceHolderVars under
            // grouping sets) and projects the input directly
            let (mut input_tlist, mut top_quals) = (input_tlist, top_quals);
            let child = child.map(|c| unwrap_virtual(c, &mut input_tlist, &mut top_quals));
            // SRFs in GROUP BY run under the aggregation (ProjectSet)
            let input = project_set(
                self.cat,
                Plan::Result {
                    tlist: input_tlist,
                    qual: top_quals,
                    child: child.map(Box::new),
                },
            )?;
            return self.agg_sets(
                input,
                aggs,
                grouping,
                layout,
                tlist,
                qual,
                ordered,
                &pos,
                (from.0.starts_with(&self.group_pathkeys().0), from.1),
            );
        }
        let procs: Option<Vec<(Oid, Oid)>> = if k == 0 || ordered {
            None
        } else {
            gc.iter()
                .map(|g| group_hash_procs(self.cat, g.eqop, sgc_type(self.q, g)))
                .collect()
        };
        if !can_sort && procs.is_none() {
            // ponytail: such types (equality but no btree ordering) with
            // an ordered aggregate.
            return Err(crate::analyze::not_supported(
                "GROUP BY of a type that cannot be sorted",
            ));
        }
        // adjust_group_pathkeys_for_groupagg: sort once on the group keys
        // and the best aggregate's keys.
        let mut agg_keys: Vec<(indxpath::PathKey, SortGroupClause, Expr)> = Vec::new();
        if can_sort && ordered {
            let en = self.g.env.is_none_or(|e| e.enable.presorted_aggregate);
            if en {
                let gk: Vec<_> = gc
                    .iter()
                    .zip(&gc_groups)
                    .filter_map(|(sc, e)| keyed(self.cat, &q.target_list, sc, e))
                    .collect();
                if gk.len() == k {
                    let (best, keys) = best_agg_pathkeys(self.cat, &aggs, &gk);
                    for i in best {
                        aggs[i].aggpresorted = true;
                    }
                    agg_keys = keys;
                }
            }
        }
        // The sort's key columns; computed ones become extra input columns.
        let mut agg_sort: Vec<SortKey> = Vec::new();
        let mut extras: Vec<(usize, i16)> = Vec::new();
        for (_, sc, e) in &agg_keys {
            let col = if let Some(i) = groups.iter().position(|g| *g == e) {
                i
            } else if let Expr::Var(v) = strip_relabel(e)
                && let Some(i) = vars
                    .iter()
                    .position(|x| x.varno == v.varno && x.varattno == v.varattno)
            {
                // find_ec_member_matching_expr looks through RelabelTypes
                k + i
            } else if let Some(i) = input_tlist[k + vars.len()..].iter().position(|x| x == e) {
                k + vars.len() + i
            } else {
                input_tlist.push(e.clone());
                extras.push((AGG_VARNO, (k + aggs.len() + 1 + extras.len()) as i16));
                input_tlist.len() - 1
            };
            agg_sort.push(sort_key(self.cat, sc, col, Some(e.collation()))?);
        }
        layout.splice(k + vars.len()..k + vars.len(), extras);
        let mut input = project_set(
            self.cat,
            Plan::Result {
                tlist: input_tlist,
                qual: top_quals,
                child: child.map(Box::new),
            },
        )?;
        // (over a Gather Merge on computed keys: the workers compute the
        // group input, apply_scanjoin_target_to_paths)
        if let Plan::Result {
            tlist,
            child: Some(c),
            ..
        } = &input
            && matches!(&**c, Plan::Gather { exprs, .. } if !exprs.is_empty())
            && parallel::safe(self.cat, tlist)
        {
            input = sort_input_below_gather(input);
        }
        let mut group = Vec::new();
        for (i, g) in gc.iter().enumerate() {
            group.push(if can_sort {
                sort_key(self.cat, g, pos[i], Some(gc_groups[i].collation()))?
            } else {
                SortKey {
                    col: pos[i],
                    cmp_proc: 0,
                    opfamily: None,
                    reverse: false,
                    nulls_first: false,
                    // hashing under a nondeterministic collation needs it
                    collation: Some(gc_groups[i].collation()),
                }
            });
        }
        let top = |agg: Plan| Plan::Result {
            tlist: tlist.clone(),
            qual: qual.clone(),
            child: Some(Box::new(agg)),
        };
        let mut out = Vec::new();
        if let Some(procs) = procs.filter(|_| hash)
            && (!can_sort || self.g.env.is_some())
        {
            let (nbuckets, partitions, groups, entry) = match self.estimator() {
                Some(est) => {
                    let e = est.est(&input, LVL);
                    let ngroups = est.groups(&input, LVL, 0..k, e.rows);
                    let entry = est.hash_entry_size(&aggs, e.width);
                    let cp = est.cp;
                    (
                        cp.hashagg_buckets(entry, ngroups, aggs.len()),
                        cp.hash_agg_set_limits(entry, ngroups).2,
                        ngroups,
                        entry,
                    )
                }
                // ponytail: without costs, the default group estimate.
                None => (200, 0, 0.0, 0),
            };
            out.push((
                top(Plan::Agg {
                    split: crate::nodes::AggSplit::Simple,
                    grouped: false,
                    has_aggs: q.has_aggs,
                    group: group.clone(),
                    hashed: Some(AggHash {
                        procs,
                        nbuckets,
                        partitions,
                        groups,
                        entry,
                    }),
                    aggs: aggs.clone(),
                    grouping: grouping.clone(),
                    sets: None,
                    layout: layout.clone(),
                    child: Box::new(input.clone()),
                }),
                None,
            ));
        }
        // make_ordered_path: the sort keys as pathkeys (None: not all
        // have one), how many the input has already
        let needed: Option<Vec<indxpath::PathKey>> = if !agg_sort.is_empty() {
            Some(agg_keys.iter().map(|k| k.0.clone()).collect())
        } else {
            (gc.iter().zip(&gc_groups))
                .map(|(sc, e)| keyed(self.cat, &q.target_list, sc, e).map(|k| k.0))
                .collect()
        };
        let (keys, cheapest) = from;
        let n = needed.as_ref().map_or(0, |nd| {
            nd.iter().zip(keys).take_while(|(a, b)| a == b).count()
        });
        let sorted = needed.as_ref().is_some_and(|nd| n == nd.len());
        let sort_keys = if !agg_sort.is_empty() {
            agg_sort
        } else {
            group.clone()
        };
        let usable = if sort_keys.is_empty() || sorted {
            cheapest || !sort_keys.is_empty()
        } else {
            cheapest || (n > 0 && self.incremental_sort())
        };
        if can_sort && usable {
            if !sort_keys.is_empty() && !sorted {
                input = Plan::Sort {
                    keys: sort_keys,
                    exprs: Vec::new(),
                    presorted: if self.incremental_sort() { n } else { 0 },
                    child: Box::new(input),
                };
            }
            out.insert(
                0,
                (
                    top(Plan::Agg {
                        split: crate::nodes::AggSplit::Simple,
                        // every GROUP BY key redundant: still AGG_SORTED
                        grouped: gc.is_empty() && !q.group_clause.is_empty(),
                        has_aggs: q.has_aggs,
                        group,
                        hashed: None,
                        aggs,
                        grouping,
                        sets: None,
                        layout,
                        child: Box::new(input),
                    }),
                    Some(gc.to_vec()),
                ),
            );
        }
        Ok(out)
    }

    /// prepare_sort_from_pathkeys: a Sort by a pathkey sorts by the first
    /// column of `tl` in its equivalence class (here: of the same type and
    /// collation, so the key's comparison applies).
    fn ec_sort_columns(&self, keys: &mut [SortKey], tl: &[TargetEntry]) {
        if self.q.set_operations.is_some() || !self.q.grouping_sets.is_empty() {
            return;
        }
        for k in keys {
            let e = &tl[k.col].expr;
            let fam = k.opfamily.map(|f| f.0);
            let Some((ms, _, _)) = (self.group_ecs.iter()).find(|(ms, fams, coll)| {
                fam.is_none_or(|f| fams.contains(&f))
                    && *coll == e.collation()
                    && ms.iter().any(|m| cost::strip(m) == cost::strip(e))
            }) else {
                continue;
            };
            if let Some(j) = tl.iter().position(|t| {
                t.expr.typ() == e.typ()
                    && t.expr.collation() == e.collation()
                    && ms.iter().any(|m| cost::strip(m) == cost::strip(&t.expr))
            }) {
                k.col = j;
            }
        }
    }

    /// The steps above grouping, windows and the projection: DISTINCT
    /// (sorted, and hashed where it can be: `create_final_distinct_paths`),
    /// ORDER BY, LIMIT. `by`: the order the grouping returns its rows in.
    /// `cheapest`: `plan` is over the cheapest input path (else DISTINCT
    /// only uses it presorted, or partly with incremental sort).
    /// `post`: the final target list over a sort-input target
    /// ([`make_sort_input_target`]), projected after the ORDER BY.
    fn finish_upper(
        &self,
        plan: Plan,
        by: Sorted,
        cheapest: bool,
        post: Option<&SortInput>,
    ) -> Result<Vec<Plan>> {
        let (q, cat) = (self.q, self.cat);
        // the columns the Sort and Unique see
        let tl: &[TargetEntry] = post.map_or(&q.target_list, |p| &p.1);
        // The order the rows are in so far (sort clauses), for ORDER BY.
        let mut sorted: Vec<&SortGroupClause> = Vec::new();
        if q.set_operations.is_none() {
            sorted = by.iter().flatten().collect();
        } else if let Plan::Result { child: Some(c), .. } = &plan
            && let Plan::SubqueryScan {
                child: body,
                level: None,
                ..
            } = &**c
            && let Plan::Unique { keys, .. } = &**body
        {
            // a sorted UNION's rows come in its keys' order (the
            // pathkeys of its Unique path): the ORDER BY keys that match
            for sc in &q.sort_clause {
                let same = |k: &SortKey, o: &SortKey| {
                    (k.col, k.cmp_proc, k.reverse, k.nulls_first)
                        == (o.col, o.cmp_proc, o.reverse, o.nulls_first)
                };
                match (keys.get(sorted.len()), sort_keys(cat, tl, &[sc])) {
                    (Some(k), Ok(o)) if same(k, &o[0]) => sorted.push(sc),
                    _ => break,
                }
            }
        }
        // make_pathkeys_for_sortclauses: keys that are constant, or that a
        // WHERE clause equates to a constant, are redundant.
        // ponytail: the WHERE clause only without grouping sets or windows.
        // (copied only when a sort key needs them)
        let quals = std::cell::OnceCell::new();
        let quals = || {
            quals.get_or_init(|| {
                let mut quals = Vec::new();
                if q.set_operations.is_none()
                    && !q.has_window_funcs
                    && q.grouping_sets.is_empty()
                    && let Some(w) = &q.jointree.quals
                {
                    conjuncts(w.clone(), &mut quals);
                }
                quals
            })
        };
        // pathkey_is_redundant: a key an equivalence class makes equal to
        // an earlier one
        // (the ORDER BY's, then the DISTINCT's own list)
        let ec_dups = |list: &[SortGroupClause]| {
            let mut ec_dup = HashSet::default();
            if q.set_operations.is_some() {
                return ec_dup;
            }
            let mut seen: Vec<(Oid, usize)> = Vec::new();
            for sc in list {
                let e = &q.target_list[sort_group_col(&q.target_list, sc)].expr;
                let Some((pk, _, _)) = keyed(cat, &q.target_list, sc, e) else {
                    continue;
                };
                let Some(c) = (self.group_ecs.iter()).position(|(ms, fams, coll)| {
                    fams.contains(&pk.opfamily)
                        && *coll == e.collation()
                        && ms.iter().any(|m| cost::strip(m) == cost::strip(&pk.expr))
                }) else {
                    continue;
                };
                // EC_MUST_BE_REDUNDANT (not under grouping sets, which
                // null the key)
                let has_const = q.grouping_sets.is_empty()
                    && self.group_ecs[c].0.iter().any(|m| const_expr(cat, m));
                if has_const || seen.contains(&(pk.opfamily, c)) {
                    ec_dup.insert(sc.tle_sort_group_ref);
                } else {
                    seen.push((pk.opfamily, c));
                }
            }
            ec_dup
        };
        let (ec_dup, ec_dup_distinct) = (ec_dups(&q.sort_clause), ec_dups(&q.distinct_clause));
        let redundant_in = |sc: &SortGroupClause, ec_dup: &HashSet<u32>| {
            q.set_operations.is_none()
                && (const_sort_key(cat, q, sc)
                    || ec_dup.contains(&sc.tle_sort_group_ref)
                    || (!quals().is_empty()
                        && indxpath::sort_pathkeys(
                            cat,
                            &q.target_list,
                            std::slice::from_ref(sc),
                            quals(),
                        )
                        .is_some_and(|k| k.is_empty())))
        };
        let redundant = |sc: &SortGroupClause| redundant_in(sc, &ec_dup);
        sorted.retain(|sc| !redundant(sc));
        let order: Vec<&SortGroupClause> =
            q.sort_clause.iter().filter(|sc| !redundant(sc)).collect();
        let mut cands = Vec::new();
        if q.distinct_clause.is_empty() {
            cands.push((plan, sorted));
        } else {
            let all: Vec<&SortGroupClause> = q.distinct_clause.iter().collect();
            // distinct_pathkeys
            let dclauses: Vec<&SortGroupClause> = drop_repeated(
                q,
                (all.iter().copied())
                    .filter(|sc| !redundant_in(sc, &ec_dup_distinct))
                    .collect(),
            );
            let can_sort = all.iter().all(|c| c.sortop != 0);
            let procs: Option<Vec<(Oid, Oid)>> = all
                .iter()
                .map(|c| group_hash_procs(cat, c.eqop, sgc_type(q, c)))
                .collect();
            let allow_hash =
                !can_sort || (!q.has_distinct_on && self.g.env.is_some_and(|e| e.enable.hashagg));
            if let Some(procs) = procs.filter(|_| allow_hash && cheapest) {
                // processed_distinctClause (all of them if all redundant)
                let hashed: Vec<&SortGroupClause> = if dclauses.is_empty() {
                    all.clone()
                } else {
                    dclauses.clone()
                };
                let procs = (all.iter().zip(procs))
                    .filter(|(c, _)| hashed.iter().any(|h| std::ptr::eq(*h, **c)))
                    .map(|(_, p)| p)
                    .collect();
                let group = hashed
                    .iter()
                    .map(|c| SortKey {
                        col: sort_group_col(tl, c),
                        cmp_proc: 0,
                        opfamily: None,
                        reverse: false,
                        nulls_first: false,
                        collation: Some(tl[sort_group_col(tl, c)].expr.collation()),
                    })
                    .collect::<Vec<_>>();
                cands.push((self.hashed_distinct(plan.clone(), group, procs), Vec::new()));
            } else if !can_sort {
                // planner.c create_distinct_paths
                return Err(error!(sqlstate::FEATURE_NOT_SUPPORTED, "could not implement DISTINCT")
                    .detail(
                        "Some of the datatypes only support hashing, while others only support sorting.",
                        vec![],
                    ));
            }
            if can_sort {
                // DISTINCT ON sorts by the ORDER BY if that is longer.
                let by: Vec<&SortGroupClause> = if q.has_distinct_on && order.len() > dclauses.len()
                {
                    order.clone()
                } else {
                    dclauses.clone()
                };
                let dkeys = sort_keys(cat, tl, &dclauses)?;
                for by in self.distinct_orders(&by, &sorted, &dclauses) {
                    let keys = sort_keys(cat, tl, &by)?;
                    // make_ordered_path
                    let n = common_prefix(&by, &sorted);
                    let child = if n == by.len() {
                        plan.clone()
                    } else if !cheapest && (n == 0 || !self.incremental_sort()) {
                        continue;
                    } else {
                        Plan::Sort {
                            keys,
                            exprs: Vec::new(),
                            presorted: if self.incremental_sort() { n } else { 0 },
                            child: Box::new(plan.clone()),
                        }
                    };
                    // all keys redundant: every row is the same, take
                    // the first
                    let unique = if dkeys.is_empty() {
                        Plan::Limit {
                            offset: None,
                            count: Some(Expr::Const(Const {
                                consttype: types::typoid::INT8,
                                consttypmod: -1,
                                constcollid: 0,
                                constlen: 8,
                                value: Some(types::Datum::from_i64(1)),
                                location: Loc(-1),
                            })),
                            ties: Vec::new(),
                            child: Box::new(child),
                        }
                    } else {
                        Plan::Unique {
                            keys: dkeys.clone(),
                            child: Box::new(child),
                        }
                    };
                    cands.insert(0, (unique, by));
                }
            }
        }
        let mut out = Vec::new();
        for (mut plan, sorted) in cands {
            // pathkeys_count_contained_in
            let n = common_prefix(&order, &sorted);
            let satisfied = (self.presorted && !q.has_window_funcs) || n == order.len();
            if !satisfied {
                let mut keys = sort_keys(cat, tl, &order)?;
                self.ec_sort_columns(&mut keys, tl);
                plan = Plan::Sort {
                    keys,
                    exprs: Vec::new(),
                    presorted: if self.incremental_sort() { n } else { 0 },
                    child: Box::new(plan),
                };
            }
            if let Some((tlist, _)) = post {
                let mut tlist = tlist.clone();
                plan = sort_input_below_gather(plan);
                // matches pathnode.c create_projection_path: no projection
                // directly above another (no Sort or Unique came between):
                // the final target is computed over the lower one's input.
                if let Plan::Result {
                    tlist: lower,
                    qual,
                    child: Some(c),
                } = &plan
                    && qual.is_empty()
                    && !matches!(**c, Plan::ProjectSet { .. })
                    && !matches!(&**c, Plan::Gather { merge, .. } if !merge.is_empty())
                {
                    for e in &mut tlist {
                        crate::nodes::read::map_vars(e, 0, &mut |v, d| {
                            (v.varno == RESULT_VARNO && v.varlevelsup == 0 && d == 0)
                                .then(|| lower[v.varattno as usize - 1].clone())
                        });
                    }
                    let Plan::Result { child, .. } = plan else {
                        unreachable!()
                    };
                    plan = *child.unwrap();
                }
                let proj = Plan::Result {
                    tlist,
                    qual: Vec::new(),
                    child: Some(Box::new(plan)),
                };
                plan = project_below_gather(cat, project_set(cat, proj)?);
            }
            // postgres_fdw's add_foreign_final_paths: a foreign scan doing
            // the whole query locks its rows itself (remotely); its final
            // path has no local join plan
            if !q.row_marks.is_empty() && crate::fdw::scans_all(&plan) {
                crate::fdw::drop_outer(&mut plan);
            }
            if q.row_locking && !crate::fdw::scans_all(&plan) {
                // create_lockrows_path, under the LIMIT
                let marks = (q.row_marks.iter().enumerate())
                    // (a foreign parent's: if a table member added a ctid)
                    .filter(|(i, m)| {
                        !matches!(q.rte(m.rti).kind, RteKind::Relation { relkind: b'f', .. })
                            || (q.target_list.iter()).any(|t| {
                                t.resjunk && t.resname.as_deref() == Some(&format!("ctid{}", i + 1))
                            })
                    })
                    .map(|(i, m)| {
                        let name = format!("ctid{}", i + 1);
                        LockMark {
                            relid: match q.rtable[m.rti - 1].kind {
                                RteKind::Relation { relid, .. } => relid,
                                _ => 0,
                            },
                            rti: m.rti,
                            col: (q.target_list.iter())
                                .position(|t| t.resjunk && t.resname.as_deref() == Some(&name))
                                .unwrap(),
                            tableoid: (q.target_list.iter()).position(|t| {
                                t.resjunk
                                    && t.resname.as_deref() == Some(&format!("tableoid{}", i + 1))
                            }),
                            strength: m.strength,
                            wait: m.wait,
                        }
                    })
                    .collect();
                // (an inheritance parent's members aren't found by its ctid)
                let n = q.row_marks.len();
                let unlocked = |t: &TargetEntry, kind: &str| {
                    t.resjunk
                        && (t.resname.as_deref())
                            .and_then(|s| s.strip_prefix(kind))
                            .and_then(|s| s.parse::<usize>().ok())
                            .is_some_and(|k| k > n)
                };
                let copies = (q.target_list.iter().enumerate())
                    .filter_map(|(i, t)| match &t.expr {
                        Expr::Row(r)
                            if unlocked(t, "wholerow")
                                && !is_inh_parent(cat, &q.rte(r.wholerow.0).kind) =>
                        {
                            Some((r.wholerow.0, i, true))
                        }
                        Expr::Var(v)
                            if unlocked(t, "ctid") && !is_inh_parent(cat, &q.rte(v.varno).kind) =>
                        {
                            Some((v.varno, i, false))
                        }
                        _ => None,
                    })
                    .collect();
                plan = Plan::LockRows {
                    marks,
                    copies,
                    child: Box::new(plan),
                };
            }
            // limit_needed: no node for OFFSET 0 or LIMIT ALL / NULL
            let needed = |e: &Option<Expr>, offset: bool| match e {
                None => false,
                Some(Expr::Const(c)) => {
                    c.value.as_ref().is_some_and(|d| !offset || d.as_i64() != 0)
                }
                Some(_) => true,
            };
            if needed(&q.limit_offset, true) || needed(&q.limit_count, false) {
                let ties = if q.limit_with_ties {
                    let by: Vec<_> = q.sort_clause.iter().collect();
                    sort_keys(cat, &q.target_list, &by)?
                } else {
                    Vec::new()
                };
                plan = Plan::Limit {
                    offset: q.limit_offset.clone(),
                    count: q.limit_count.clone(),
                    ties,
                    child: Box::new(plan),
                };
            }
            // (the wrapper's paths come after the local ones: add_path
            // keeps the first of equal costs)
            let pushed = self.foreign_final(&plan, &order, post.is_some());
            out.push(plan);
            out.extend(pushed);
        }
        Ok(out)
    }

    /// `GetForeignUpperPaths` for `UPPERREL_GROUP_AGG`: the grouping done
    /// by the wrapper of a foreign scan or join that is the whole FROM
    /// list (one of `inputs`), as a projection over its Foreign Scan.
    // matches optimizer/plan/planner.c create_ordinary_grouping_paths
    // (its FDW hook)
    fn foreign_group(
        &self,
        inputs: &[(Option<Plan>, Vec<indxpath::PathKey>)],
        top_quals: &[Expr],
    ) -> Option<Plan> {
        let leaf = (inputs.iter().filter_map(|(c, _)| c.as_ref())).chain(&self.fdw_input);
        let leaf = leaf.clone().find(|c| is_foreign_leaf(c))?;
        let q = self.q;
        self.foreign_group_of(leaf, &q.target_list, q.having_qual.as_ref(), top_quals)
    }

    /// [`Self::foreign_group`] over the foreign scan or join `leaf`, the
    /// query's target list and HAVING in `leaf`'s terms (`tl`, `having`:
    /// a partition's, partitionwise).
    pub(super) fn foreign_group_of(
        &self,
        leaf: &Plan,
        tl: &[TargetEntry],
        having_qual: Option<&Expr>,
        top_quals: &[Expr],
    ) -> Option<Plan> {
        let q = self.q;
        if !q.grouping_sets.is_empty() || q.command_type != CmdType::Select {
            return None;
        }
        let (relid, relids, rels, scan, local) = match leaf {
            Plan::SeqScan {
                scanrelid,
                relid,
                qual,
                fdw: Some(f),
                ..
            } => (
                *relid,
                vec![*scanrelid],
                vec![(*scanrelid, *relid)],
                &**f,
                !qual.is_empty(),
            ),
            Plan::ForeignRel {
                relid,
                relids,
                qual,
                fdw,
                ..
            } => {
                let rels = (relids.iter())
                    .map(|&r| match q.rte(r).kind {
                        RteKind::Relation { relid, .. } => (r, relid),
                        _ => (r, 0),
                    })
                    .collect();
                (*relid, relids.clone(), rels, &**fdw, !qual.is_empty())
            }
            _ => return None,
        };
        let est = self.estimator()?;
        let e = est.est(leaf, LVL);
        let in_group = |r: u32| r > 0 && q.group_clause.iter().any(|g| g.tle_sort_group_ref == r);
        let mut target: Vec<(&Expr, u32)> = (tl.iter())
            .filter(|t| !q.has_window_funcs || t.ressortgroupref > 0)
            .map(|t| (&t.expr, t.ressortgroupref))
            .map(|(e, r)| (e, if in_group(r) { r } else { 0 }))
            .collect();
        if q.has_window_funcs {
            // make_window_input_target: the other columns flattened to
            // their Vars and aggregates, window functions to their arguments
            fn flat<'e>(e: &'e Expr, out: &mut Vec<(&'e Expr, u32)>) {
                match e {
                    Expr::Var(v) if v.varlevelsup == 0 => {}
                    Expr::Aggref(a) if a.agglevelsup == 0 => {}
                    Expr::GroupingFunc(_) => {}
                    _ => return e.children().for_each(|c| flat(c, out)),
                }
                if !out.iter().any(|(x, _)| *x == e) {
                    out.push((e, 0));
                }
            }
            for t in tl.iter().filter(|t| t.ressortgroupref == 0) {
                flat(&t.expr, &mut target);
            }
        }
        let mut having = Vec::new();
        if let Some(h) = having_qual {
            conjuncts(h.clone(), &mut having);
        }
        // estimate_num_groups of processed_groupClause
        let gc = self.group_clause();
        let gexprs: Vec<&Expr> = (gc.iter())
            .map(|g| &tl[sort_group_col(tl, g)].expr)
            .collect();
        let groups = if gexprs.is_empty() {
            1.0
        } else {
            est.num_groups(&gexprs, e.rows, LVL).0
        };
        fn aggrefs<'e>(e: &'e Expr, out: &mut Vec<&'e Aggref>) {
            match e {
                Expr::Aggref(a) if a.agglevelsup == 0 => {
                    // (one transition state per distinct aggregate)
                    if !out.contains(&&**a) {
                        out.push(a)
                    }
                }
                _ => e.children().for_each(|c| aggrefs(c, out)),
            }
        }
        let mut aggs: Vec<&Aggref> = Vec::new();
        for x in (tl.iter().map(|t| &t.expr)).chain(having_qual) {
            aggrefs(x, &mut aggs);
        }
        let (trans, fin) = est.agg_costs(aggs, AggSplit::Simple);
        let g = crate::fdw::GroupRel {
            cat: self.cat,
            est: &est,
            cp: &est.cp,
            lvl: LVL,
            relid,
            rels: &rels,
            scan,
            cost: (e.startup, e.total, e.rows),
            local: local || !top_quals.is_empty(),
            target,
            having,
            group: q
                .group_clause
                .iter()
                .map(|g| g.tle_sort_group_ref)
                .collect(),
            groups,
            ngroup_cols: gc.len(),
            trans,
            fin,
            input_target: est.qual_cost(gexprs.iter().copied()),
            target_cost: est.qual_cost(tl.iter().map(|t| &t.expr)),
        };
        let routine = crate::fdw::routine_by_relid(self.cat, relid).ok()?;
        let gp = routine.push_group(&g)?;
        // setrefs.c fix_upper_expr over the scan's tlist (search_indexed_tlist_for_non_var)
        fn over(e: &Expr, tl: &[Expr]) -> Expr {
            // (search_indexed_tlist_for_non_var leaves a Const)
            if let Some(i) = tl
                .iter()
                .position(|t| t == e && !matches!(e, Expr::Const(_)))
            {
                return crate::analyze::var(
                    FDW_VARNO,
                    i as i16 + 1,
                    e.typ(),
                    e.typmod(),
                    e.collation(),
                );
            }
            let mut out = e.clone();
            for c in out.children_mut() {
                *c = over(c, tl);
            }
            out
        }
        let tlist = (tl.iter()).map(|t| over(&t.expr, &gp.tlist)).collect();
        let qual = gp.local.iter().map(|c| over(c, &gp.tlist)).collect();
        Some(Plan::Result {
            tlist,
            qual: Vec::new(),
            child: Some(Box::new(Plan::ForeignRel {
                relid,
                relids,
                layout: (1..=gp.tlist.len() as i16)
                    .map(|a| (FDW_VARNO, a))
                    .collect(),
                tlist: gp.tlist,
                qual,
                fdw: Box::new(gp.scan),
                cost: gp.cost,
                outer: None,
            })),
        })
    }

    /// `GetForeignUpperPaths` for `UPPERREL_ORDERED` and `UPPERREL_FINAL`:
    /// `plan` with a foreign scan or join that does the whole query level
    /// taking over its Sort (by `order`) and Limit too, where the wrapper
    /// can.
    // matches optimizer/plan/planner.c create_ordered_paths,
    // create_final_paths (their FDW hooks)
    fn foreign_final(&self, plan: &Plan, order: &[&SortGroupClause], post: bool) -> Vec<Plan> {
        let q = self.q;
        // (a grouping's: only over its foreign upper relation)
        let grouped = q.has_aggs || !q.group_clause.is_empty() || q.having_qual.is_some();
        if q.command_type != CmdType::Select
            || q.set_operations.is_some()
            || !q.grouping_sets.is_empty()
            || q.has_window_funcs
            || !q.distinct_clause.is_empty()
            // (ORDER BY keys all redundant: postgres_fdw's ordered
            // relation isn't pushdown_safe, qp_is_pushdown_safe unset)
            || (order.is_empty() && !q.sort_clause.is_empty())
        {
            return Vec::new();
        }
        let (limit, below) = match plan {
            Plan::Limit {
                offset,
                count,
                ties,
                child,
            } if ties.is_empty() => (Some((offset.as_ref(), count.as_ref())), &**child),
            // (WITH TIES isn't shipped, the ORDER BY is)
            Plan::Limit { child, .. } => (None, &**child),
            p => (None, p),
        };
        // the final target over the sort-input target, above the Sort
        let (post, below) = match below {
            Plan::Result {
                tlist,
                qual,
                child: Some(c),
            } if post && qual.is_empty() => (Some(tlist), &**c),
            _ if post => return Vec::new(),
            p => (None, p),
        };
        let (sorted, input) = match below {
            Plan::Sort {
                presorted: 0,
                exprs,
                child,
                ..
            } if exprs.is_empty() => (true, &**child),
            Plan::Sort { .. } => return Vec::new(),
            p => (false, p),
        };
        // (a foreign scan its path sorted already: the ordered relation's,
        // only the LIMIT left to push)
        let mut fdw_sorted = false;
        if !sorted && !order.is_empty() {
            swap_foreign_leaf(input, &mut |l| {
                fdw_sorted = matches!(l, Plan::SeqScan { fdw: Some(f), .. }
                    | Plan::ForeignRel { fdw: f, .. } if f.sorted);
                None
            });
        }
        if !sorted && !fdw_sorted && (limit.is_none() || !order.is_empty()) {
            return Vec::new();
        }
        let Some(est) = self.estimator() else {
            return Vec::new();
        };
        let sort: Vec<crate::fdw::SortSpec> = (order.iter())
            .filter(|_| sorted)
            .map(|sc| crate::fdw::SortSpec {
                expr: &q.target_list[sort_group_col(&q.target_list, sc)].expr,
                sortop: sc.sortop,
                nulls_first: sc.nulls_first,
            })
            .collect();
        let la = cost::limit_args(limit.and_then(|l| l.0), limit.and_then(|l| l.1));
        let arg = |a: Option<Option<f64>>| match a {
            None => 0.0,
            Some(None) => -1.0,
            Some(Some(v)) => v,
        };
        let limit_est = (arg(la.0), arg(la.1));
        // adjust_foreign_grouping_path_cost: a grouping sortable on GROUP
        // BY, the ORDER BY a prefix of group_pathkeys
        let group_sorted = grouped && {
            let gpk = self.group_pathkeys().0;
            let keys: Option<Vec<_>> = (order.iter())
                .map(|sc| {
                    let e = &q.target_list[sort_group_col(&q.target_list, sc)].expr;
                    keyed(self.cat, &q.target_list, sc, e).map(|k| k.0)
                })
                .collect();
            q.group_clause.iter().all(|g| g.sortop != 0)
                && keys.is_some_and(|k| k.len() <= gpk.len() && k[..] == gpk[..k.len()])
        };
        // the foreign scan's replacement doing `limit` too (or not)
        let push = |leaf: &Plan, limit| {
            let (relid, rels, scan, local) = match leaf {
                Plan::SeqScan {
                    relid,
                    qual,
                    fdw: Some(f),
                    ..
                } if f.operation.is_none() && !grouped => {
                    (*relid, Vec::new(), &**f, !qual.is_empty())
                }
                Plan::ForeignRel {
                    relid,
                    relids,
                    tlist,
                    qual,
                    fdw,
                    ..
                } if grouped != tlist.is_empty() => {
                    // (a grouping of one table: its columns unqualified)
                    let rels = (relids.iter())
                        .filter(|_| relids.len() > 1 || tlist.is_empty())
                        .map(|&r| match q.rte(r).kind {
                            RteKind::Relation { relid, .. } => (r, relid),
                            _ => (r, 0),
                        })
                        .collect();
                    (*relid, rels, &**fdw, !qual.is_empty())
                }
                _ => return None,
            };
            let e = est.est(leaf, LVL);
            let f = crate::fdw::FinalRel {
                cat: self.cat,
                cp: &est.cp,
                pcx: est.fdw.as_deref(),
                relid,
                rels: &rels,
                scan,
                cost: (e.startup, e.total, e.rows),
                width: e.width,
                group_sorted: grouped.then_some(group_sorted),
                local,
                sort: (sort.iter())
                    .map(|s| crate::fdw::SortSpec { ..*s })
                    .collect(),
                limit,
                limit_est,
                ties: false,
            };
            let routine = crate::fdw::routine_by_relid(self.cat, relid).ok()?;
            let (new, c) = routine.push_final(&f)?;
            let mut leaf = leaf.clone();
            match &mut leaf {
                Plan::SeqScan { fdw: Some(f), .. } => **f = new,
                Plan::ForeignRel {
                    fdw, cost, outer, ..
                } => {
                    **fdw = new;
                    *cost = c;
                    *outer = None;
                }
                _ => unreachable!(),
            }
            Some(leaf)
        };
        let mut out = Vec::new();
        let post = |p: Plan| match post {
            Some(t) => Plan::Result {
                tlist: t.clone(),
                qual: Vec::new(),
                child: Some(Box::new(p)),
            },
            None => p,
        };
        // the ordered scan under the Limit
        if sorted && let Some(p) = swap_foreign_leaf(input, &mut |l| push(l, None)) {
            let p = post(p);
            out.push(match plan {
                Plan::Limit {
                    offset,
                    count,
                    ties,
                    ..
                } => Plan::Limit {
                    offset: offset.clone(),
                    count: count.clone(),
                    ties: ties.clone(),
                    child: Box::new(p),
                },
                _ => p,
            });
        }
        if limit.is_some()
            && let Some(p) = swap_foreign_leaf(input, &mut |l| push(l, limit))
        {
            out.push(post(p));
        }
        out
    }

    /// `get_useful_pathkeys_for_distinct`: the DISTINCT order `by`, and
    /// (enable_distinct_reordering) also the input's (`sorted`) leading
    /// keys first, then the rest.
    fn distinct_orders<'c>(
        &self,
        by: &[&'c SortGroupClause],
        sorted: &[&'c SortGroupClause],
        dclauses: &[&SortGroupClause],
    ) -> Vec<Vec<&'c SortGroupClause>> {
        let same = |a: &SortGroupClause, b: &SortGroupClause| {
            (a.tle_sort_group_ref, a.sortop, a.nulls_first)
                == (b.tle_sort_group_ref, b.sortop, b.nulls_first)
        };
        let mut bys = vec![by.to_vec()];
        if self.g.env.is_some_and(|e| e.enable.distinct_reordering) {
            let mut useful: Vec<&SortGroupClause> = Vec::new();
            for c in sorted {
                if !by.iter().any(|b| same(b, c))
                    || (self.q.has_distinct_on && !dclauses.iter().any(|d| same(d, c)))
                {
                    break;
                }
                useful.push(c);
            }
            if !useful.is_empty() && (useful.len() == by.len() || self.incremental_sort()) {
                for b in by {
                    if !useful.iter().any(|u| same(u, b)) {
                        useful.push(b);
                    }
                }
                if !useful.iter().zip(by).all(|(a, b)| same(a, b)) {
                    bys.push(useful);
                }
            }
        }
        bys
    }

    /// A hashed Agg de-duplicating `child`'s rows on columns `group`
    /// (DISTINCT, UNION): its output is its input's columns.
    /// planner.c `create_partial_distinct_paths` +
    /// `generate_useful_gather_paths`: DISTINCT over the lone table's
    /// cheapest partial path in the workers (a Unique over a Sort, a
    /// Limit 1 if every key is redundant, a hashed Agg), Gathered (a
    /// Gather Merge over the sorted ones and over the cheapest sorted);
    /// with each its order and whether it is the cheapest, for
    /// [`Planner::finish_upper`]'s final DISTINCT.
    fn partial_distinct(
        &self,
        tlist: &[Expr],
        top_quals: &[Expr],
    ) -> Result<Vec<(Plan, Sorted, bool)>> {
        let (q, cat) = (self.q, self.cat);
        let Some(partial) = self.partial.clone() else {
            return Ok(Vec::new());
        };
        let workers = crate::explain::partial_workers(&partial);
        // ponytail: no postponed (volatile or set-returning) target
        // columns, no DISTINCT ON
        if workers == 0
            || q.has_distinct_on
            || !q.sort_clause.is_empty()
            || !parallel::safe(cat, tlist.iter().chain(top_quals))
            || (tlist.iter().zip(&q.target_list)).any(|(e, t)| {
                has_srf(e) || (t.ressortgroupref == 0 && cost::func_volatility(cat, e, b'v'))
            })
        {
            return Ok(Vec::new());
        }
        let tl = &q.target_list;
        let all: Vec<&SortGroupClause> = q.distinct_clause.iter().collect();
        // distinct_pathkeys (as finish_upper's)
        let mut quals = Vec::new();
        if !q.has_aggs
            && q.group_clause.is_empty()
            && let Some(w) = &q.jointree.quals
        {
            conjuncts(w.clone(), &mut quals);
        }
        let dclauses: Vec<&SortGroupClause> = drop_repeated(
            q,
            (all.iter().copied())
                .filter(|sc| {
                    !(const_sort_key(cat, q, sc)
                        || (!quals.is_empty()
                            && indxpath::sort_pathkeys(cat, tl, std::slice::from_ref(*sc), &quals)
                                .is_some_and(|k| k.is_empty())))
                })
                .collect(),
        );
        let can_sort = all.iter().all(|c| c.sortop != 0);
        let input = |child: Plan| Plan::Result {
            tlist: tlist.to_vec(),
            qual: top_quals.to_vec(),
            child: Some(Box::new(child)),
        };
        // the input's partial paths (the cheapest first), with their
        // order: a lone table's sorted partial index scans too
        let mut inputs: Vec<(Plan, Vec<SortGroupClause>)> = vec![(partial.clone(), Vec::new())];
        if let [JoinNode::Rel(r)] = q.jointree.fromlist.as_slice()
            && let Some(paths) = self.scan_paths.get(r)
        {
            for (plan, keys, _) in paths {
                if crate::explain::partial_workers(plan) == 0 || keys.is_empty() {
                    continue;
                }
                let order = self.clauses_of(keys);
                if *plan == partial {
                    inputs[0].1 = order;
                } else {
                    inputs.push((plan.clone(), order));
                }
            }
        }
        // (partial plan, its order)
        let mut partials: Vec<(Plan, Sorted)> = Vec::new();
        if can_sort {
            let dkeys = sort_keys(cat, tl, &dclauses)?;
            if dkeys.is_empty() {
                let one = Expr::Const(Const {
                    consttype: types::typoid::INT8,
                    consttypmod: -1,
                    constcollid: 0,
                    constlen: 8,
                    value: Some(types::Datum::from_i64(1)),
                    location: Loc(-1),
                });
                let limit = Plan::Limit {
                    offset: None,
                    count: Some(one),
                    ties: Vec::new(),
                    child: Box::new(input(partial.clone())),
                };
                partials.push((limit, None));
            } else {
                for (i, (path, order)) in inputs.iter().enumerate() {
                    let sorted: Vec<&SortGroupClause> = order.iter().collect();
                    for by in self.distinct_orders(&dclauses, &sorted, &dclauses) {
                        // make_ordered_path
                        let n = common_prefix(&by, &sorted);
                        let child = if n == by.len() {
                            input(path.clone())
                        } else if i != 0 && (n == 0 || !self.incremental_sort()) {
                            continue;
                        } else {
                            Plan::Sort {
                                keys: sort_keys(cat, tl, &by)?,
                                exprs: Vec::new(),
                                presorted: if self.incremental_sort() { n } else { 0 },
                                child: Box::new(input(path.clone())),
                            }
                        };
                        let unique = Plan::Unique {
                            keys: dkeys.clone(),
                            child: Box::new(child),
                        };
                        partials.push((unique, Some(by.into_iter().cloned().collect())));
                    }
                }
            }
        }
        let procs: Option<Vec<(Oid, Oid)>> = dclauses
            .iter()
            .map(|c| group_hash_procs(cat, c.eqop, sgc_type(q, c)))
            .collect();
        if let Some(procs) =
            procs.filter(|_| !dclauses.is_empty() && self.g.env.is_some_and(|e| e.enable.hashagg))
        {
            let group = (dclauses.iter())
                .map(|c| SortKey {
                    col: sort_group_col(tl, c),
                    cmp_proc: 0,
                    opfamily: None,
                    reverse: false,
                    nulls_first: false,
                    collation: Some(tl[sort_group_col(tl, c)].expr.collation()),
                })
                .collect();
            partials.push((self.hashed_distinct(input(partial), group, procs), None));
        }
        if partials.is_empty() {
            return Ok(Vec::new());
        }
        let gather = |child: Plan, merge: Vec<SortKey>| Plan::Gather {
            // (the partial path's own workers, under its Unique or Limit)
            workers: match &child {
                Plan::Unique { child: c, .. } | Plan::Limit { child: c, .. } => {
                    crate::explain::partial_workers(c)
                }
                c => crate::explain::partial_workers(c),
            },
            child: Box::new(child),
            single_copy: false,
            rows: None,
            invisible: false,
            merge,
            exprs: Vec::new(),
        };
        let dkeys = sort_keys(cat, tl, &dclauses)?;
        let order: Vec<SortGroupClause> = dclauses.iter().map(|c| (*c).clone()).collect();
        // add_partial_path keeps the cheapest in total and a sorted one
        let cheapest = self.cheapest_index(
            &partials.iter().map(|p| p.0.clone()).collect::<Vec<_>>(),
            upper_disabled,
        );
        let mut out: Vec<(Plan, Sorted, bool)> = Vec::new();
        let mut gathers = Vec::new();
        for (i, (p, sorted)) in partials.iter().enumerate() {
            if i == cheapest {
                gathers.push((gather(p.clone(), Vec::new()), Some(Vec::new())));
            }
            if let Some(by) = sorted {
                let keys = sort_keys(cat, tl, &by.iter().collect::<Vec<_>>())?;
                gathers.push((gather(p.clone(), keys), Some(by.clone())));
            } else if i == cheapest && can_sort && !dkeys.is_empty() {
                let sort = Plan::Sort {
                    keys: dkeys.clone(),
                    exprs: Vec::new(),
                    presorted: 0,
                    child: Box::new(p.clone()),
                };
                gathers.push((gather(sort, dkeys.clone()), Some(order.clone())));
            }
        }
        let best = self.cheapest_index(
            &gathers.iter().map(|g| g.0.clone()).collect::<Vec<_>>(),
            upper_disabled,
        );
        for (i, (g, by)) in gathers.into_iter().enumerate() {
            out.push((g, by, i == best));
        }
        Ok(out)
    }

    fn hashed_distinct(&self, child: Plan, group: Vec<SortKey>, procs: Vec<(Oid, Oid)>) -> Plan {
        let (nbuckets, partitions, groups, entry) = match self.estimator() {
            Some(est) => {
                let e = est.est(&child, LVL);
                let cols = group.iter().map(|k| k.col);
                let ngroups = est.distinct_groups(&child, LVL, cols, e.rows);
                let entry = est.hash_entry_size(&[], e.width);
                (
                    est.cp.hashagg_buckets(entry, ngroups, 0),
                    est.cp.hash_agg_set_limits(entry, ngroups).2,
                    ngroups,
                    entry,
                )
            }
            // ponytail: without costs, the default group estimate.
            None => (200, 0, 0.0, 0),
        };
        Plan::Agg {
            split: crate::nodes::AggSplit::Simple,
            grouped: false,
            has_aggs: false,
            group,
            hashed: Some(AggHash {
                procs,
                nbuckets,
                partitions,
                groups,
                entry,
            }),
            aggs: Vec::new(),
            grouping: Vec::new(),
            sets: None,
            layout: Vec::new(),
            child: Box::new(child),
        }
    }

    /// The ORDER BY, DISTINCT and window clauses (the first of equal
    /// ones) that could sort on each expression.
    fn order_clauses(&self) -> Vec<&SortGroupClause> {
        let q = self.q;
        let mut out: Vec<&SortGroupClause> = Vec::new();
        let all = (q.sort_clause.iter().chain(&q.distinct_clause)).chain(
            q.window_clause
                .iter()
                .flat_map(|w| w.partition_clause.iter().chain(&w.order_clause)),
        );
        for c in all {
            if !out.iter().any(|o| {
                (o.tle_sort_group_ref, o.sortop, o.nulls_first)
                    == (c.tle_sort_group_ref, c.sortop, c.nulls_first)
            }) {
                out.push(c);
            }
        }
        out
    }

    /// Scan pathkeys as the upper query's sort clauses, as far as some
    /// ORDER BY or window clause sorts like them.
    fn clauses_of(&self, keys: &[indxpath::PathKey]) -> Vec<SortGroupClause> {
        let (q, cat) = (self.q, self.cat);
        let cands = self.order_clauses();
        let mut out = Vec::new();
        for k in keys {
            let found = cands.iter().find(|c| {
                indxpath::sort_pathkeys(cat, &q.target_list, std::slice::from_ref(**c), &[])
                    .is_some_and(|pk| pk.len() == 1 && pk[0] == *k)
            });
            match found {
                Some(c) => out.push((*c).clone()),
                None => break,
            }
        }
        out
    }

    /// `convert_subquery_pathkeys`: subquery `sub`'s ORDER BY as the
    /// upper query's sort clauses on its output columns (scan `rti`).
    fn subquery_order(
        &self,
        rti: usize,
        sub: &Query,
        order: &[SortGroupClause],
    ) -> Vec<SortGroupClause> {
        let q = self.q;
        let cands = self.order_clauses();
        let mut out = Vec::new();
        for sc in order {
            let tle = &sub.target_list[sort_group_col(&sub.target_list, sc)];
            if tle.resjunk {
                break;
            }
            let found = cands.iter().find(|c| {
                let e = &q.target_list[sort_group_col(&q.target_list, c)].expr;
                c.sortop == sc.sortop
                    && c.nulls_first == sc.nulls_first
                    && matches!(cost::strip(e), Expr::Var(v)
                        if v.varno == rti && v.varlevelsup == 0 && v.varattno == tle.resno)
            });
            match found {
                Some(c) => out.push((*c).clone()),
                None => break,
            }
        }
        out
    }

    /// `convert_subquery_pathkeys`: subquery `sub`'s ORDER BY as
    /// pathkeys on its output columns (scan `rti`).
    fn subquery_pathkeys(&self, rti: usize, sub: &Query) -> Vec<indxpath::PathKey> {
        query_pathkeys(self.cat, rti, sub)
    }

    /// `enable_incremental_sort` (and costs to plan with).
    fn incremental_sort(&self) -> bool {
        self.g.env.is_some_and(|e| e.enable.incremental_sort)
    }

    /// An estimator of this level's plans (with costs only).
    fn estimator(&self) -> Option<crate::explain::Estimator<'_>> {
        let env = self.g.env?;
        let g = &*self.g;
        let mut est = crate::explain::Estimator::new(self.cat, env.cluster, env.cp);
        est.spc_costs = env.spc_costs.clone();
        est.expr_stats_denied = &env.expr_stats_denied;
        est.fdw = env.fdw.clone();
        est.ctes = (g.ctes.iter().enumerate())
            .map(|(i, c)| Some((c.as_ref()?, g.cte_info.get(i)?.1)))
            .collect();
        est.reltargets = g.done_levels.iter().map(|l| &l.reltarget).collect();
        est.group_keys = g.done_levels.iter().map(|l| l.group_keys).collect();
        est.reltarget_cur = Some(&self.upper_needed);
        est.members = g.done_levels.iter().map(|l| &l.members).collect();
        est.members_cur = Some(&self.members);
        est.or_sels = g.done_levels.iter().map(|l| &l.or_sels).collect();
        est.or_sels_cur = Some(&self.or_sels);
        Some(est)
    }

    /// The cheapest of the finished plans `cands` (the same query with
    /// sorted or hashed grouping) as stock's `add_path` and `set_cheapest`
    /// pick them: costs compared fuzzily, startup costs too under a
    /// LIMIT, the sorted grouping kept on a tie.
    fn cheapest_plan(&self, cands: Vec<Plan>) -> Plan {
        self.cheapest_plan_by(cands, upper_disabled)
    }

    /// [`Planner::cheapest_plan`], counting disabled nodes with `disabled`.
    fn cheapest_plan_by(
        &self,
        mut cands: Vec<Plan>,
        disabled: fn(&Plan, &indxpath::Enable) -> u32,
    ) -> Plan {
        let best = self.cheapest_index(&cands, disabled);
        cands.swap_remove(best)
    }

    /// The position of [`Planner::cheapest_plan_by`]'s choice.
    fn cheapest_index(
        &self,
        cands: &[Plan],
        disabled: fn(&Plan, &indxpath::Enable) -> u32,
    ) -> usize {
        if cands.len() < 2 {
            return 0;
        }
        let Some(est) = self.estimator() else {
            return 0;
        };
        let en = self.g.env.unwrap().enable;
        let consider_startup = self.q.limit_count.is_some();
        let mut kept: Vec<(usize, Path)> = Vec::new();
        for (i, c) in cands.iter().enumerate() {
            let e = est.est(c, LVL);
            let new = Path {
                disabled: disabled(c, &en),
                startup: e.startup,
                total: e.total,
                sorted: has_pathkeys(c),
                safe: !has_gather(c),
                rows: e.rows,
            };
            add_path(&mut kept, (i, new), consider_startup);
        }
        kept.iter()
            .min_by(|a, b| {
                (a.1.disabled, a.1.total, a.1.startup)
                    .partial_cmp(&(b.1.disabled, b.1.total, b.1.startup))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map_or(0, |k| k.0)
    }

    /// Before the scans are planned: the pushed quals in stock's order
    /// (with constant arrays folded), what each scan must return above
    /// it, and what ORDER BY / LIMIT a lone table's scan could satisfy.
    fn prepare_scans(&mut self) {
        let (q, cat) = (self.q, self.cat);
        for qs in self.pushed.values_mut() {
            for e in qs.iter_mut() {
                fold_consts(cat, e);
            }
            *qs = ec_order(cat, std::mem::take(qs));
        }
        let Some(env) = self.g.env else {
            return;
        };
        // reltarget: every Var use except inside the pushed quals
        // (in order of appearance: build_base_rel_tlists adds the target
        // list's Vars first, then those of the quals needed above the scan)
        // (build_base_rel_tlists: the target list; then
        // find_lateral_references, RTE by RTE; then deconstruct_jointree's
        // quals; then the rest)
        // (each use, and whether it is outside the join PlaceHolderVars)
        let mut uses: Vec<((usize, i16), bool)> = Vec::new();
        let add = |uses: &mut Vec<_>, e: &Expr| {
            if self.placeholder_expr(e) {
                return;
            }
            let ret = self.target_returning(e);
            let phv = self.join_placeholder_expr(e);
            // a foreign table's whole row: its whole-row Var
            if let Some(r) = joinpath::foreign_whole_row(cat, q, e) {
                uses.push(((r, 0), true));
                return;
            }
            // a ROW_MARK_COPY junk column: stock's is the whole-row Var
            // (preprocess_rowmarks), in the reltarget as such
            if let Expr::Row(r) = e
                && r.wholerow.0 > 0
                && (q.target_list.iter()).any(|t| {
                    t.resjunk
                        && std::ptr::eq(&t.expr, e)
                        && (t.resname.as_deref()).is_some_and(|n| n.starts_with("wholerow"))
                })
            {
                uses.push(((r.wholerow.0, 0), true));
                // (not its columns: a subquery scan returns them all;
                // a flattened view's row reads its tables' columns)
                if matches!(q.rte(r.wholerow.0).kind, RteKind::Subquery(_))
                    && e.vars().iter().all(|v| v.varno == r.wholerow.0)
                {
                    return;
                }
            }
            for v in e.vars() {
                if !(ret && v.varno == q.result_relation) {
                    uses.push(((v.varno, v.varattno), !phv));
                }
            }
        };
        let all = q.exprs().to_vec();
        let head = q.target_list.len()
            + (q.with_check_options.iter())
                .map(|w| w.qual.iter().count())
                .sum::<usize>()
            + q.returning_list.len();
        all[..head].iter().for_each(|e| add(&mut uses, e));
        let mut lat: Vec<&Expr> = Vec::new();
        for rte in &q.rtable {
            let from = lat.len();
            match &rte.kind {
                RteKind::Subquery(sq) => walk_lateral(sq, &mut |e, depth| {
                    if let Expr::Var(v) = e
                        && v.varlevelsup == depth
                    {
                        // (a LATERAL reference is a use outside the join
                        // PlaceHolderVars)
                        uses.push(((v.varno, v.varattno), true));
                    }
                    true
                }),
                RteKind::Function { functions, .. } => {
                    lat.extend(functions.iter().map(|f| &f.funcexpr))
                }
                RteKind::Values { lists, .. } => lat.extend(lists.iter().flatten()),
                RteKind::TableFunc(tf) => lat.extend(tf.exprs()),
                _ => {}
            }
            lat.extend(rte.tablesample.iter().flat_map(|t| t.exprs()));
            for e in &lat[from..] {
                add(&mut uses, e);
            }
        }
        for e in &all[head..] {
            if !lat.iter().any(|l| std::ptr::eq(*l, *e)) {
                add(&mut uses, e);
            }
        }
        // (a lateral PlaceHolderVar's other relations' columns, parameters
        // of the nested loop above its scan: fix_placeholder_input_needed_levels)
        for p in q.placeholders.iter().filter(|p| p.eval_at.is_empty()) {
            for v in p.expr.vars() {
                if v.varlevelsup == 0 && v.varno != p.rti {
                    uses.push(((v.varno, v.varattno), true));
                }
            }
        }
        // Per column used (sorted, `col`): its uses (`all`), those outside
        // the join PlaceHolderVars (`non_phv`), those left after taking
        // the pushed quals' out (`count`; columns only those quals read
        // don't matter), its own scan's pushed quals' uses (`own`) and
        // whether a join clause reads it (`join`).
        #[derive(Default, Clone, Copy)]
        struct Uses {
            all: i64,
            non_phv: i64,
            count: i64,
            own: i64,
            join: bool,
        }
        let mut keys: Vec<(usize, i16)> = uses.iter().map(|u| u.0).collect();
        keys.sort_unstable();
        keys.dedup();
        let col = |k: (usize, i16)| keys.binary_search(&k).ok();
        let mut cnt = vec![Uses::default(); keys.len()];
        for &(k, outside) in &uses {
            let c = &mut cnt[col(k).unwrap()];
            c.all += 1;
            c.non_phv += outside as i64;
        }
        for c in &mut cnt {
            c.count = c.all;
        }
        // (a join clause pushed into a LATERAL table's scan stays a join
        // clause for its reltarget: stock's parameterized path)
        let lat_pushed = |r: usize, e: &Expr| {
            matches!(q.rte(r).kind, RteKind::Relation { .. })
                && (q.rte(r).tablesample.is_some() || !self.phv_lateral(r).is_empty())
                && e.vars().iter().any(|v| v.varlevelsup == 0 && v.varno != r)
        };
        // the columns only join PlaceHolderVars read above the scan (a
        // qual pushed into another relation's scan reads it as a parameter)
        for (&r, qs) in &self.pushed {
            for e in qs {
                if lat_pushed(r, e) {
                    continue;
                }
                for v in e.vars() {
                    if let Some(i) = col((v.varno, v.varattno)) {
                        cnt[i].count -= 1;
                        cnt[i].own += (v.varno == r) as i64;
                    }
                }
            }
        }
        // Inheritance children's copies of the parent's securityQuals
        // (for EXPLAIN) aren't read above the scan either.
        let mut in_tree = Relids::default();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| rels_of(n, &mut in_tree));
        for (i, rte) in q.rtable.iter().enumerate() {
            if !in_tree.contains(&(i + 1)) {
                for v in rte.security_quals.iter().flat_map(|e| e.vars()) {
                    if let Some(i) = col((v.varno, v.varattno)) {
                        cnt[i].count -= 1;
                    }
                }
            }
        }
        // a join clause's columns are needed at the join even when a
        // class makes the clause redundant (distribute_qual_to_rels adds
        // them before process_equivalence)
        fn join_quals<'e>(n: &'e JoinNode, out: &mut Vec<&'e Expr>) {
            if let JoinNode::Join(j) = n {
                join_quals(&j.larg, out);
                join_quals(&j.rarg, out);
                out.extend(&j.quals);
            }
        }
        let mut quals: Vec<&Expr> = q.jointree.quals.iter().collect();
        q.jointree
            .fromlist
            .iter()
            .for_each(|n| join_quals(n, &mut quals));
        let mut cs = Vec::new();
        for e in quals {
            conjuncts_ref(e, &mut cs);
        }
        for c in cs {
            let vs = c.vars();
            let mut vs = vs.iter().filter(|v| v.varlevelsup == 0);
            let Some(first) = vs.next().map(|v| v.varno) else {
                continue;
            };
            if vs.any(|v| v.varno != first) {
                for v in c.vars().iter().filter(|v| v.varlevelsup == 0) {
                    if let Some(i) = col((v.varno, v.varattno)) {
                        cnt[i].join = true;
                    }
                }
            }
        }
        for (k, c) in keys.iter().zip(&cnt) {
            if c.all - c.own <= 0 && !c.join {
                self.scan_only.insert(*k);
            } else if c.non_phv - c.own <= 0 {
                self.phv_only.insert(*k);
            }
        }
        // the uses removed above are taken to be the latest ones (the
        // target list comes first)
        let mut skip: Vec<i64> = cnt.iter().map(|c| c.all - c.count.max(0)).collect();
        let mut kept = Vec::with_capacity(uses.len());
        for &(k, _) in uses.iter().rev() {
            let s = &mut skip[col(k).unwrap()];
            if *s > 0 {
                *s -= 1;
            } else {
                kept.push(k);
            }
        }
        kept.reverse();
        // expand_inherited_rtentry adds a parent's tableoid (and a target
        // parent's row identity) to its reltarget after the rest
        // (and the ctid / whole row its members' row marks add:
        // inherit.rs child_mark_columns)
        let late = |k: &(usize, i16)| {
            let foreign = matches!(q.rte(k.0).kind, RteKind::Relation { relkind: b'f', .. });
            let mark_row = || {
                (q.target_list.iter()).any(|t| {
                    t.resjunk
                        && (t.resname.as_deref()).is_some_and(|n| n.starts_with("wholerow"))
                        && matches!(&t.expr, Expr::Var(v) if (v.varno, v.varattno) == *k)
                })
            };
            is_inh_parent(cat, &q.rte(k.0).kind)
                && (k.1 == -6
                    || k.1 == -1 && (k.0 == q.result_relation || foreign)
                    || k.1 >= PHV_ATTNO && !foreign && mark_row())
        };
        let (early, late): (Vec<_>, Vec<_>) = kept.into_iter().partition(|k| !late(k));
        for k in early.into_iter().chain(late) {
            self.upper_needed.entry(k.0).or_default().insert(k.1);
        }
        let mut rels = Relids::default();
        for n in &q.jointree.fromlist {
            rels_of(n, &mut rels);
        }
        for &r in rels.iter() {
            let relid = match q.rte(r).kind {
                RteKind::Relation { relid, .. } => relid,
                _ if self.union_rel(r) => 0,
                _ => continue,
            };
            {
                // an inheritance parent's pages are its members'
                // ponytail: before pruning and constraint exclusion
                let members: Vec<Oid> = match self.inh.get(&r) {
                    Some(m) => m.iter().map(|c| c.relid).collect(),
                    None => vec![relid],
                };
                for relid in members {
                    let cur = cat
                        .locator(env.cluster, relid)
                        .and_then(|l| env.cluster.nblocks(l))
                        .unwrap_or(0);
                    self.total_table_pages += cost::rel_size(cat, relid, cur).0;
                }
            }
        }
        // a scan's quals compute its PlaceHolderVars themselves (setrefs.c
        // fix_scan_expr)
        if !q.placeholders.is_empty() {
            for (&rti, qs) in self.pushed.iter_mut() {
                for e in qs.iter_mut() {
                    let before = e.clone();
                    pullup::expand_placeholders(q, rti, e);
                    if *e != before {
                        self.phv_quals.entry(rti).or_default().push(e.clone());
                    }
                }
            }
        }
        let [JoinNode::Rel(rti)] = q.jointree.fromlist.as_slice() else {
            return;
        };
        // A grouped or DISTINCT query over one table: its scan paths
        // sorted usefully for the grouping all go up (`input_paths`).
        let grouped = q.has_aggs || !q.group_clause.is_empty() || q.having_qual.is_some();
        // (only grouping reads them: no copy otherwise)
        if grouped || !q.grouping_sets.is_empty() || !q.distinct_clause.is_empty() {
            self.lone_quals = self.pushed.get(rti).cloned().unwrap_or_default();
        }
        // (a UNION ALL appendrel too: its Merge Appends, inh_scan)
        if q.command_type == CmdType::Select
            && (matches!(q.rte(*rti).kind, RteKind::Relation { .. }) || self.union_rel(*rti))
            && !q.has_window_funcs
            && (grouped || !q.distinct_clause.is_empty())
        {
            let w = self.upper_want(&self.lone_quals);
            self.join_wants.insert(*rti, w);
            return;
        }
        let simple = q.command_type == CmdType::Select
            && (matches!(q.rte(*rti).kind, RteKind::Relation { .. }) || self.union_rel(*rti))
            && !q.has_aggs
            && q.group_clause.is_empty()
            && q.having_qual.is_none()
            && q.distinct_clause.is_empty();
        if !simple {
            return;
        }
        let empty = Vec::new();
        let quals = self.pushed.get(rti).unwrap_or(&empty);
        // standard_qp_callback: the first window's sort
        // (make_pathkeys_for_window) comes before ORDER BY's
        let clauses = if q.has_window_funcs {
            let tlist: Vec<Expr> = q.target_list.iter().map(|t| t.expr.clone()).collect();
            match active_windows(cat, q, &tlist).2.into_iter().next() {
                Some((_, keys)) => keys,
                None => return,
            }
        } else {
            q.sort_clause.clone()
        };
        let Some(pathkeys) = indxpath::sort_pathkeys(cat, &q.target_list, &clauses, quals) else {
            return;
        };
        let limit = (!q.has_window_funcs && (q.limit_count.is_some() || q.limit_offset.is_some()))
            .then(|| cost::limit_args(q.limit_offset.as_ref(), q.limit_count.as_ref()))
            .or(self.limit_hint);
        let width = q
            .target_list
            .iter()
            .map(|t| cost::expr_width(cat, &t.expr))
            .sum();
        let order = match q.has_window_funcs {
            true => indxpath::sort_pathkeys(cat, &q.target_list, &q.sort_clause, quals)
                .unwrap_or_default(),
            false => Vec::new(),
        };
        self.want = Some((
            *rti,
            indxpath::Want {
                pathkeys,
                order,
                merge: Vec::new(),
                unordered: Vec::new(),
                limit,
                width,
                partial_workers: 0,
                parallel: false,
                member: false,
                gather: None,
                advice_deny: 0,
            },
        ));
    }

    /// The FROM list's paths an upper step can start from, cheapest
    /// total (`child`) first, with their pathkeys: a lone table's
    /// [`Planner::upper_want`] scan paths, a lone subquery's order.
    fn input_paths(
        &mut self,
        child: Option<Plan>,
        searched: bool,
    ) -> Vec<(Option<Plan>, Vec<indxpath::PathKey>)> {
        let q = self.q;
        let joined = std::mem::take(&mut self.join_inputs);
        if searched && !joined.is_empty() && child.as_ref() == Some(&joined[0].0) {
            return (joined.into_iter())
                .map(|(plan, keys)| (Some(plan), keys))
                .collect();
        }
        // (grouped paths go with the join search's)
        self.eager_inputs.clear();
        if !searched && let [JoinNode::Rel(r)] = q.jointree.fromlist.as_slice() {
            if let Some(paths) = self.scan_paths.remove(r)
                && child.as_ref() == Some(&paths[0].0)
            {
                self.partial_paths = (paths.iter())
                    .filter(|p| crate::explain::partial_workers(&p.0) > 0)
                    .map(|(plan, keys, _)| (plan.clone(), keys.clone()))
                    .collect();
                return (paths.into_iter())
                    .filter(|p| crate::explain::partial_workers(&p.0) == 0)
                    .map(|(plan, keys, _)| (Some(plan), keys))
                    .collect();
            }
            if let RteKind::Subquery(sub) = &q.rte(*r).kind {
                let keys = self.subquery_pathkeys(*r, sub);
                return vec![(child, keys)];
            }
        }
        vec![(child, Vec::new())]
    }

    /// `processed_groupClause`: GROUP BY without the keys an equivalence
    /// class makes equal to an earlier one or to a constant
    /// (`pathkey_is_redundant`). All of them can go: the grouping is then
    /// still `AGG_SORTED`, with no keys (no input, no row).
    fn group_clause(&self) -> Vec<SortGroupClause> {
        let (q, cat) = (self.q, self.cat);
        let mut out: Vec<SortGroupClause> = Vec::new();
        let mut seen: Vec<indxpath::PathKey> = Vec::new();
        // grouping sets keep every key (planner.c: processed_groupClause
        // is parse->groupClause there)
        let gsets = !q.grouping_sets.is_empty();
        // WHERE equalities to constants (the lone-relation case has no
        // equivalence classes)
        let mut quals = Vec::new();
        if !gsets && let Some(w) = &q.jointree.quals {
            conjuncts(w.clone(), &mut quals);
        }
        for sc in &q.group_clause {
            let e = &q.target_list[sort_group_col(&q.target_list, sc)].expr;
            if !gsets && sc.sortop != 0 && const_expr(cat, e) {
                continue;
            }
            if let Some((pk, _, _)) = keyed(cat, &q.target_list, sc, e) {
                let class = |x: &Expr| {
                    (self.group_ecs.iter()).position(|(ms, fams, coll)| {
                        fams.contains(&pk.opfamily)
                            && *coll == e.collation()
                            && ms.iter().any(|m| cost::strip(m) == cost::strip(x))
                    })
                };
                let c = class(&pk.expr);
                // EC_MUST_BE_REDUNDANT: the class holds a constant
                if !gsets
                    && (c.is_some_and(|c| self.group_ecs[c].0.iter().any(|m| const_expr(cat, m)))
                        || indxpath::const_pathkey(cat, &quals, &pk))
                {
                    continue;
                }
                if c.is_some()
                    && seen
                        .iter()
                        .any(|s| s.opfamily == pk.opfamily && class(&s.expr) == c)
                {
                    continue;
                }
                seen.push(pk);
            }
            out.push(sc.clone());
        }
        out
    }

    /// The pathkeys a grouped or DISTINCT query's grouping could use
    /// presorted (`group_pathkeys`, `distinct_pathkeys`); empty for other
    /// queries.
    fn upper_sets(&self) -> Vec<Vec<indxpath::PathKey>> {
        let q = self.q;
        let grouped = q.has_aggs || !q.group_clause.is_empty() || q.having_qual.is_some();
        if q.command_type != CmdType::Select {
            return Vec::new();
        }
        if q.has_window_funcs {
            // the first window's sort (window_pathkeys)
            return match grouped {
                false => vec![self.window_pathkeys()]
                    .into_iter()
                    .filter(|k| !k.is_empty())
                    .collect(),
                true => Vec::new(),
            };
        }
        if !(grouped || !q.distinct_clause.is_empty()) {
            return Vec::new();
        }
        self.upper_want(&[]).unordered
    }

    /// `make_pathkeys_for_window` of the first active window (empty if
    /// none or some key isn't sortable).
    fn window_pathkeys(&self) -> Vec<indxpath::PathKey> {
        let (q, cat) = (self.q, self.cat);
        let tlist: Vec<Expr> = q.target_list.iter().map(|t| t.expr.clone()).collect();
        match active_windows(cat, q, &tlist).2.into_iter().next() {
            Some((_, keys)) => {
                indxpath::sort_pathkeys(cat, &q.target_list, &keys, &[]).unwrap_or_default()
            }
            None => Vec::new(),
        }
    }

    /// `standard_qp_callback` for a grouped or DISTINCT query: the
    /// orders a scan feeding it could usefully have.
    fn upper_want(&self, quals: &[Expr]) -> indxpath::Want {
        let (q, cat) = (self.q, self.cat);
        let sort = |l: &[SortGroupClause]| {
            indxpath::sort_pathkeys(cat, &q.target_list, l, quals).unwrap_or_default()
        };
        let group = self.group_pathkeys().0;
        let distinct = sort(&q.distinct_clause);
        let order = sort(&q.sort_clause);
        let window = match q.has_window_funcs {
            true => self.window_pathkeys(),
            false => Vec::new(),
        };
        let pathkeys = if !group.is_empty() {
            group.clone()
        } else if !window.is_empty() {
            window.clone()
        } else if distinct.len() > order.len() {
            distinct.clone()
        } else {
            order.clone()
        };
        indxpath::Want {
            pathkeys,
            order,
            unordered: vec![group, distinct],
            ..Default::default()
        }
    }

    /// `make_pathkeys_for_sortclauses` of `clauses` (GROUP BY items): the
    /// ones whose pathkey isn't redundant (a constant, a qual of the lone
    /// FROM table or an equivalence class makes it one, or an earlier key
    /// has its expression), with it.
    fn sort_refs(&self, clauses: &[SortGroupClause]) -> Vec<(u32, indxpath::PathKey)> {
        let (q, cat) = (self.q, self.cat);
        let quals = &self.lone_quals;
        let mut out: Vec<(u32, indxpath::PathKey)> = Vec::new();
        let mut n = 0;
        for (i, sc) in clauses.iter().enumerate() {
            let Some(mut pks) = indxpath::sort_pathkeys(cat, &q.target_list, &clauses[..=i], quals)
            else {
                return Vec::new();
            };
            if pks.len() == n {
                continue;
            }
            n = pks.len();
            let pk = pks.pop().expect("pathkey");
            let e = &q.target_list[sort_group_col(&q.target_list, sc)].expr;
            let ec_const = self.group_ecs.iter().any(|(ms, fams, coll)| {
                fams.contains(&pk.opfamily)
                    && *coll == e.collation()
                    && ms.iter().any(|m| cost::strip(m) == cost::strip(&pk.expr))
                    && ms.iter().any(|m| !m.has_vars())
            });
            // (a constant isn't: under grouping sets it's a PlaceHolderVar)
            if !ec_const {
                out.push((sc.tle_sort_group_ref, pk));
            }
        }
        out
    }

    /// `group_pathkeys` (with `adjust_group_pathkeys_for_groupagg`'s
    /// aggregate keys after the GROUP BY ones) and the number of GROUP BY
    /// keys among them (`num_groupby_pathkeys`); empty if some GROUP BY
    /// key has no pathkey.
    fn group_pathkeys(&self) -> (Vec<indxpath::PathKey>, usize) {
        let (q, cat) = (self.q, self.cat);
        if !q.grouping_sets.is_empty() {
            // standard_qp_callback: the first rollup's groupClause
            let clause = (gsets::first_rollup(q).iter())
                .filter_map(|&r| q.group_clause.iter().find(|g| g.tle_sort_group_ref == r))
                .cloned()
                .collect::<Vec<_>>();
            let keys: Vec<_> = self.sort_refs(&clause).into_iter().map(|k| k.1).collect();
            let n = keys.len();
            return (keys, n);
        }
        let gc = self.group_clause();
        let groups: Vec<&Expr> = (gc.iter())
            .map(|g| &q.target_list[sort_group_col(&q.target_list, g)].expr)
            .collect();
        let gk: Vec<_> = (gc.iter().zip(&groups))
            .filter_map(|(sc, e)| keyed(cat, &q.target_list, sc, e))
            .collect();
        if gk.len() != groups.len() {
            return (Vec::new(), 0);
        }
        let n = gk.len();
        let mut aggs = Vec::new();
        for e in q.target_list.iter().map(|t| &t.expr).chain(&q.having_qual) {
            upper_expr(e, &groups, &mut aggs, &mut Vec::new(), false);
        }
        let ordered = aggs
            .iter()
            .any(|a| a.aggkind != b'n' || !a.aggorder.is_empty() || !a.aggdistinct.is_empty());
        let mut keys = Vec::new();
        if ordered && self.g.env.is_none_or(|e| e.enable.presorted_aggregate) {
            keys = best_agg_pathkeys(cat, &aggs, &gk).1;
        }
        if keys.is_empty() {
            keys = gk;
        }
        (keys.into_iter().map(|k| k.0).collect(), n)
    }

    /// `e` is the RETURNING list of an UPDATE/DELETE on a table: its columns
    /// of the target come from the row written (a foreign table's: what
    /// the wrapper sends back), not from the scan.
    fn target_returning(&self, e: &Expr) -> bool {
        matches!(self.q.command_type, CmdType::Update | CmdType::Delete)
            && matches!(
                self.q.rte(self.q.result_relation).kind,
                RteKind::Relation {
                    relkind: b'r' | b'p' | b'f',
                    ..
                }
            )
            && self
                .q
                .returning_list
                .iter()
                .any(|t| std::ptr::eq(&t.expr, e))
    }

    /// `e` is the expression of a PlaceHolderVar a scan computes (read
    /// only there).
    fn placeholder_expr(&self, e: &Expr) -> bool {
        (self.q.placeholders.iter()).any(|p| p.eval_at.is_empty() && std::ptr::eq(&p.expr, e))
    }

    /// The PlaceHolderVars joins compute (expressions folded).
    fn join_phvs(&self) -> Vec<joinpath::JoinPhv> {
        (self.q.placeholders.iter())
            .filter(|p| !p.eval_at.is_empty())
            .map(|p| {
                let mut e = p.expr.clone();
                fold_consts(self.cat, &mut e);
                (p.rti, p.attno, e, p.eval_at.iter().collect())
            })
            .collect()
    }

    /// `join` of `o` and `i` computing the PlaceHolderVars first
    /// computable there ([`joinpath::with_phvs`]).
    fn with_phvs(&self, join: Plan, o: &BTreeSet<usize>, i: &BTreeSet<usize>) -> Plan {
        if self.q.placeholders.iter().all(|p| p.eval_at.is_empty()) {
            return join;
        }
        let phvs = self.join_phvs();
        let (o, i) = (&o.iter().collect(), &i.iter().collect());
        joinpath::with_phvs(join, o, i, &phvs, &self.phv_only, &self.scan_only, &|_| {
            true
        })
    }

    /// `e` is the expression of a PlaceHolderVar a join computes.
    fn join_placeholder_expr(&self, e: &Expr) -> bool {
        (self.q.placeholders.iter()).any(|p| !p.eval_at.is_empty() && std::ptr::eq(&p.expr, e))
    }

    /// A scan's columns: the reltarget's, in its order, then those only the
    /// scan's own quals read (EXPLAIN shows just the reltarget's).
    fn scan_cols(&self, rti: usize) -> Vec<i16> {
        let Some(need) = self.needed.get(&rti) else {
            return Vec::new();
        };
        let mut cols: Vec<i16> = (self.upper_needed.get(&rti).into_iter().flatten())
            .copied()
            .filter(|a| need.contains(a))
            .collect();
        let rest: Vec<i16> = need.iter().copied().filter(|a| !cols.contains(a)).collect();
        cols.extend(rest);
        cols
    }

    /// How many of scan `cols` of `rti`, at the end, only the scan's own
    /// quals read (`scan_only`): not in the reltarget ([`Self::scan_cols`]
    /// puts those last) nor read by what the scan computes (VIRTUAL
    /// columns, PlaceHolderVars: `virt`).
    fn qual_only(&self, rti: usize, cols: &[i16]) -> usize {
        let above = self.upper_needed.get(&rti);
        let computed: Vec<i16> = (self.virt.get(&rti).into_iter())
            .flat_map(|(_, es)| es.iter().flat_map(|(_, e)| e.vars()))
            .filter(|v| v.varlevelsup == 0 && v.varno == rti)
            .map(|v| v.varattno)
            .collect();
        (cols.iter().rev())
            .take_while(|&&a| {
                self.scan_only.contains(&(rti, a))
                    && !above.is_some_and(|s| s.contains(&a))
                    && !computed.contains(&a)
            })
            .count()
    }

    fn collect_needed(&mut self) {
        let mut needed: Vec<(usize, i16)> = Vec::new();
        self.q.for_each_expr(|e| {
            if self.placeholder_expr(e) {
                return;
            }
            if let Some(r) = joinpath::foreign_whole_row(self.cat, self.q, e) {
                needed.push((r, 0));
                return;
            }
            let ret = self.target_returning(e);
            needed.extend(
                (e.vars().iter())
                    .filter(|v| !(ret && v.varno == self.q.result_relation))
                    .map(|v| (v.varno, v.varattno)),
            );
        });
        // LATERAL subqueries read columns of this level.
        for rte in &self.q.rtable {
            if let RteKind::Subquery(sq) = &rte.kind {
                walk_lateral(sq, &mut |e, depth| {
                    if let Expr::Var(v) = e
                        && v.varlevelsup == depth
                    {
                        needed.push((v.varno, v.varattno));
                    }
                    true
                });
            }
        }
        for (varno, attno) in needed {
            self.needed.entry(varno).or_default().insert(attno);
        }
        // VIRTUAL columns the rewriter left as Vars (read above an outer
        // join that nulls them): computed at the scan from the columns
        // they use, like stock's PlaceHolderVars.
        // So are the PlaceHolderVars evaluated at the scan (a lateral one's
        // other relations' columns are needed there as parameters).
        loop {
            let mut more = Vec::new();
            for p in self.q.placeholders.iter().filter(|p| p.eval_at.is_empty()) {
                if !self
                    .needed
                    .get(&p.rti)
                    .is_some_and(|s| s.contains(&p.attno))
                {
                    continue;
                }
                for v in p.expr.vars() {
                    if v.varlevelsup == 0
                        && v.varno != p.rti
                        && !self
                            .needed
                            .get(&v.varno)
                            .is_some_and(|s| s.contains(&v.varattno))
                    {
                        more.push((v.varno, v.varattno));
                    }
                }
            }
            if more.is_empty() {
                break;
            }
            for (r, a) in more {
                self.needed.entry(r).or_default().insert(a);
            }
        }
        for (&rti, set) in &mut self.needed {
            let mut cols = match self.q.rte(rti).kind {
                RteKind::Relation { relid, .. } => {
                    crate::generated::virtual_columns(self.cat, relid).unwrap_or_default()
                }
                RteKind::Function { .. }
                | RteKind::Cte { .. }
                | RteKind::Subquery(_)
                | RteKind::Values { .. } => Vec::new(),
                _ => continue,
            };
            for p in self.q.placeholders.iter().filter(|p| p.rti == rti) {
                cols.push((p.attno, p.expr.clone()));
            }
            if cols.is_empty() {
                continue;
            }
            let out: Vec<i16> = set.iter().copied().collect();
            let mut exprs = Vec::new();
            for (a, mut e) in cols {
                if set.remove(&a) {
                    if a < PHV_ATTNO {
                        crate::generated::retarget(&mut e, rti, 0);
                    }
                    set.extend(
                        (e.vars().iter())
                            .filter(|v| v.varlevelsup == 0 && v.varno == rti)
                            .map(|v| v.varattno),
                    );
                    // (eval_const_expressions after the expansion)
                    fold_consts(self.cat, &mut e);
                    exprs.push((a, e));
                }
            }
            if !exprs.is_empty() {
                // the reltarget: the whole-row Vars (attno 0), the
                // columns, then the PlaceHolderVars
                // (add_placeholders_to_base_rels)
                let mut out = out;
                out.sort_by_key(|a| match exprs.iter().find(|e| e.0 == *a) {
                    Some((_, Expr::Row(r))) if r.table_whole_row().is_some() => 0,
                    Some(_) => 2,
                    None => 1,
                });
                self.virt.insert(rti, (out, exprs));
            }
        }
        // A table's whole-row value keeps the stored values of its dropped
        // columns (ExecEvalWholeRowVar copies the tuple): the scan reads
        // them too, after the columns EXPLAIN shows (the executor's ROW
        // picks them up, `compile`).
        for rti in whole_row_tables(self.q) {
            if let RteKind::Relation {
                relid,
                relkind: b'r' | b'm',
                ..
            } = self.q.rte(rti).kind
                && !is_inh_parent(self.cat, &self.q.rte(rti).kind)
                && let Some(set) = self.needed.get_mut(&rti)
            {
                let cols = self.cat.columns(relid);
                set.extend(cols.iter().filter(|a| a.attisdropped).map(|a| a.attnum));
            }
        }
    }

    /// The other relations the lateral PlaceHolderVars evaluated at `rti`'s
    /// scan read (placeholder.c `ph_lateral`).
    pub(super) fn phv_lateral(&self, rti: usize) -> BTreeSet<usize> {
        phv_lateral(self.q, rti)
    }

    /// `deparseLockingClause` of a foreign scan of `rti`.
    fn lock_clause(&self, rti: usize) -> &'static str {
        use parser::ast::LockClauseStrength as L;
        if rti == self.q.result_relation
            && matches!(self.q.command_type, CmdType::Update | CmdType::Delete)
        {
            return " FOR UPDATE";
        }
        match self.q.row_marks.iter().find(|m| m.rti == rti) {
            Some(m) if matches!(m.strength, L::ForShare | L::ForKeyShare) => " FOR SHARE",
            Some(m) if matches!(m.strength, L::ForUpdate | L::ForNoKeyUpdate) => " FOR UPDATE",
            _ => "",
        }
    }

    /// A scan of `rti` that also computes the VIRTUAL columns read above
    /// it (`self.virt`): an Append of one projection over the scan, which
    /// EXPLAIN shows as the scan with those expressions in its output.
    /// `samplefract` of the built-in methods' `SampleScanGetSampleSize`
    /// (matches src/backend/access/tablesample/bernoulli.c and system.c):
    /// the percentage argument as `estimate_expression_value` sees it
    /// (PlaceHolderVars stripped), else 10%.
    fn sample_fract(&self, ts: &TableSampleClause) -> f32 {
        // ponytail: contrib's system_rows/system_time sizes (a row or time
        // limit, not a percentage) are not estimated
        if !crate::exec::sample::Method::of(self.cat, ts.tsmhandler).is_some_and(|m| m.repeatable())
        {
            return 0.1;
        }
        let Some(mut e) = ts.args.first().cloned() else {
            return 0.1;
        };
        // (a constant output of a subquery not pulled up is what a
        // pulled-up one's PlaceHolderVar would hold)
        crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
            if v.varlevelsup != d {
                return None;
            }
            if let Some(p) =
                (self.q.placeholders.iter()).find(|p| p.rti == v.varno && p.attno == v.varattno)
            {
                return Some(crate::nodes::read::level_copy(&p.expr, d));
            }
            let RteKind::Subquery(sub) = &self.q.rte(v.varno).kind else {
                return None;
            };
            (sub.target_list.iter())
                .find(|t| t.resno == v.varattno && matches!(t.expr, Expr::Const(_)))
                .map(|t| t.expr.clone())
        });
        fold_consts(self.cat, &mut e);
        match &e {
            Expr::Const(Const { value: Some(d), .. }) => {
                let f = d.as_f32();
                if (0.0..=100.0).contains(&f) {
                    f / 100.0
                } else {
                    0.1
                }
            }
            _ => 0.1,
        }
    }

    fn virtual_scan(&self, rti: usize, scan: Plan) -> Plan {
        let Some((out, exprs)) = self.virt.get(&rti) else {
            return scan;
        };
        // (a function scan's too: set_function_size_estimates' reltarget)
        let relid = match self.q.rte(rti).kind {
            RteKind::Relation { relid, .. } => relid,
            RteKind::Function { .. }
            | RteKind::Cte { .. }
            | RteKind::Subquery(_)
            | RteKind::Values { .. } => 0,
            _ => return scan,
        };
        // the reltarget: Vars (whole-row ones too) in order of appearance
        // (build_base_rel_tlists), then the PlaceHolderVars
        // (add_placeholders_to_base_rels)
        let mut out = out.clone();
        // (a PlaceHolderVar only the scan's own quals read isn't returned:
        // add_placeholders_to_base_rels, ph_needed within ph_eval_at)
        let mut kept = out.clone();
        kept.retain(|&a| !self.scan_only.contains(&(rti, a)));
        // (none returned: the plain scan, its quals computing them)
        if !kept.iter().any(|a| exprs.iter().any(|e| e.0 == *a)) {
            return scan;
        }
        if out.len() > 1 {
            out = kept;
        }
        if let Some(up) = self.upper_needed.get(&rti) {
            out.sort_by_key(|a| {
                let phv = match exprs.iter().find(|e| e.0 == *a) {
                    Some((_, Expr::Row(r))) => r.table_whole_row().is_none(),
                    Some(_) => true,
                    None => false,
                };
                (phv, up.iter().position(|b| b == a).unwrap_or(usize::MAX))
            });
        }
        let tlist = out
            .iter()
            .map(|&a| match exprs.iter().find(|e| e.0 == a) {
                Some((_, e)) => e.clone(),
                None => {
                    let att = (relid != 0).then(|| self.cat.attribute(relid, a)).flatten();
                    crate::analyze::var(
                        rti,
                        a,
                        att.map_or(0, |a| a.atttypid),
                        att.map_or(-1, |a| a.atttypmod),
                        att.map_or(0, |a| a.attcollation),
                    )
                }
            })
            .collect::<Vec<Expr>>();
        // an inheritance parent's members compute them themselves
        // (set_append_rel_size translates the reltarget's PlaceHolderVars)
        // (the columns only the members' own quals read stay below)
        let keep: Vec<usize> = (0..out.len())
            .filter(|&i| !self.scan_only.contains(&(rti, out[i])))
            .collect();
        // a Merge Append's keys (its members' Sorts' too: the members
        // return `cols`) on the projected columns
        let moved = |keys: &[SortKey], cols: &[i16], exprs: &[Expr]| {
            (keys.iter())
                .map(|k| {
                    let a = cols.get(k.col).filter(|_| exprs.is_empty())?;
                    let col = keep.iter().position(|&i| out[i] == *a)?;
                    Some(SortKey { col, ..k.clone() })
                })
                .collect::<Option<Vec<SortKey>>>()
        };
        if let Plan::Append {
            children,
            apprelid,
            prune,
            merge,
            ordered,
            parallel,
            aware,
            cols,
            exprs,
            ..
        } = &scan
            && *apprelid == rti
            && let Some(members) = self.inh.get(&rti)
            && members.len() == children.len()
            && let Some(merge) = moved(merge, cols, exprs)
        {
            // (the target's `wholerow`: the member's own whole row, or
            // NULL::record; adjust_appendrel_attrs of a ROWID_VAR)
            let rowid = (rti == self.q.result_relation)
                .then(|| inherit::rowid_attno(self.q))
                .flatten();
            let unwrap = |c: &Plan| match c {
                Plan::Result { child: Some(s), .. } => (**s).clone(),
                s => s.clone(),
            };
            let children = (children.iter().zip(members))
                .map(|(c, ic)| (c, self.member(rti, c).unwrap_or(ic)))
                .map(|(c, ic)| {
                    let tlist = (keep.iter().map(|&i| (out[i], &tlist[i])))
                        .map(|(a, e)| {
                            if Some(a) == rowid
                                && inherit::rowid_wholerow(self.cat, self.q.command_type, ic.relid)
                            {
                                return inherit::rowid_row(self.cat, ic);
                            }
                            let mut e = e.clone();
                            inherit::translate(&mut e, rti, ic);
                            e
                        })
                        .collect();
                    // (a sub-partitioned partition's own Merge Append: the
                    // projection over the whole one instead)
                    if !merge.is_empty() && matches!(c, Plan::Append { .. }) {
                        return None;
                    }
                    // a member sorted for the Merge Append: projected below
                    // its Sort
                    if let Plan::Sort {
                        keys,
                        exprs,
                        presorted,
                        child,
                    } = c
                        && !merge.is_empty()
                    {
                        return Some(Plan::Sort {
                            keys: moved(keys, cols, exprs)?,
                            exprs: Vec::new(),
                            presorted: *presorted,
                            child: Box::new(Plan::Result {
                                tlist,
                                qual: Vec::new(),
                                child: Some(Box::new(unwrap(child))),
                            }),
                        });
                    }
                    Some(Plan::Result {
                        tlist,
                        qual: Vec::new(),
                        child: Some(Box::new(unwrap(c))),
                    })
                })
                .collect::<Option<Vec<Plan>>>();
            if let Some(children) = children {
                return Plan::Append {
                    children,
                    apprelid: rti,
                    relid: self.q.rte_relid(rti),
                    cols: keep.iter().map(|&i| out[i]).collect(),
                    prune: prune.clone(),
                    merge,
                    exprs: Vec::new(),
                    ordered: *ordered,
                    parallel: *parallel,
                    aware: *aware,
                };
            }
        }
        Plan::Append {
            children: vec![Plan::Result {
                tlist,
                qual: Vec::new(),
                child: Some(Box::new(scan)),
            }],
            apprelid: rti,
            // a plain table's scan computing them: no inheritance tree
            relid: 0,
            cols: out.clone(),
            prune: Vec::new(),
            merge: Vec::new(),
            exprs: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        }
    }

    /// A join tree node's plan and the parameters (LATERAL references)
    /// it needs from items to its left that it can't supply itself.
    fn join_node(&mut self, n: &JoinNode) -> Result<(Plan, Vec<(usize, Expr)>)> {
        match n {
            JoinNode::Rel(rti) => self.scan(*rti),
            JoinNode::Join(j) => {
                let (outer, mut up) = self.join_node(&j.larg)?;
                let (inner, iparams) = self.join_node(&j.rarg)?;
                let mut lrels = BTreeSet::new();
                rels_of(&j.larg, &mut lrels);
                let mut params = Vec::new();
                let phvs = self.join_phvs();
                for (id, e) in iparams {
                    if joinpath::phv_varnos(&e, &phvs)
                        .iter()
                        .all(|r| lrels.contains(r))
                    {
                        params.push((id, e));
                    } else {
                        up.push((id, e));
                    }
                }
                let mut joinqual = Vec::new();
                if let Some(q) = j.quals.clone() {
                    conjuncts(q, &mut joinqual);
                }
                let empty = j.jointype == JoinType::Inner && joinqual.iter().any(is_const_false);
                let join = Plan::NestLoop {
                    jointype: j.jointype,
                    outer: Box::new(outer),
                    inner: Box::new(inner),
                    joinqual,
                    qual: Vec::new(),
                    params,
                    size: None,
                    inner_unique: None,
                };
                let mut rrels = BTreeSet::new();
                rels_of(&j.rarg, &mut rrels);
                if empty {
                    let relids = &lrels | &rrels;
                    return Ok((dummy(&join, relids), up));
                }
                Ok((self.with_phvs(join, &lrels, &rrels), up))
            }
        }
    }

    fn scan(&mut self, rti: usize) -> Result<(Plan, Vec<(usize, Expr)>)> {
        // a table computing lateral PlaceHolderVars: its paths are
        // parameterized by them, the join clauses pushed into it read the
        // parameters (index conditions too)
        let mut pre = Vec::new();
        let mut phv_only: Vec<usize> = Vec::new();
        if matches!(self.q.rte(rti).kind, RteKind::Relation { .. })
            && !self.phv_lateral(rti).is_empty()
            && let Some(qs) = self.pushed.get_mut(&rti)
        {
            // (the quals computing its own PlaceHolderVars stay no index
            // conditions with the parameters read)
            let phv = self.phv_quals.get(&rti);
            let is_phv: Vec<bool> = qs
                .iter()
                .map(|q| phv.is_some_and(|p| p.contains(q)))
                .collect();
            // (its restriction clauses first, then the join clauses moved
            // into it: create_scan_plan's baserestrictinfo + ppi_clauses)
            let (mut quals, mut joins): (Vec<_>, Vec<_>) =
                (std::mem::take(qs).into_iter().zip(is_phv))
                    .partition(|(q, p)| *p || q.vars().iter().all(|v| v.varno == rti));
            let nrestrict = quals.len();
            quals.append(&mut joins);
            // (a Var read only by its PlaceHolderVars is no cache key, the
            // PlaceHolderVar is: extract_lateral_vars_from_PHVs)
            let direct: BTreeSet<(usize, i16)> = (quals.iter().filter(|x| !x.1))
                .flat_map(|x| x.0.vars().into_iter().map(|v| (v.varno, v.varattno)))
                .collect();
            let is_phv: Vec<bool> = quals.iter().map(|x| x.1).collect();
            *qs = quals.into_iter().map(|x| x.0).collect();
            // (the join clauses' parameters first: the cache keys' order)
            let mut refs: Vec<&mut Expr> = qs.iter_mut().collect();
            refs.rotate_left(nrestrict);
            pre = lateral_params(self.g, refs.into_iter(), rti);
            phv_only = (pre.iter())
                .filter(
                    |p| !matches!(&p.1, Expr::Var(v) if direct.contains(&(v.varno, v.varattno))),
                )
                .map(|p| p.0)
                .collect();
            if is_phv.contains(&true) {
                let own = qs.iter().zip(is_phv).filter(|x| x.1).map(|x| x.0.clone());
                self.phv_quals.insert(rti, own.collect());
            }
        }
        let (mut plan, mut params) = self.rel_scan(rti)?;
        params.splice(0..0, pre);
        // an inheritance parent's LATERAL TABLESAMPLE: its members' samples
        // (and the join clauses pushed into them) read the nested loop's
        // parameters
        if self.inh.contains_key(&rti) && self.q.rte(rti).tablesample.is_some() {
            fn samples<'p>(p: &'p mut Plan, out: &mut Vec<&'p mut Expr>) {
                match p {
                    Plan::SeqScan {
                        sample: Some(ts),
                        qual,
                        ..
                    } => {
                        out.extend(qual.iter_mut());
                        out.extend(ts.exprs_mut());
                    }
                    Plan::Append { children, .. } => {
                        children.iter_mut().for_each(|c| samples(c, out))
                    }
                    Plan::Result { child: Some(c), .. } => samples(c, out),
                    _ => {}
                }
            }
            let mut exprs = Vec::new();
            samples(&mut plan, &mut exprs);
            let own: BTreeSet<usize> = self.inh[&rti].iter().map(|c| c.rti).collect();
            params.extend(lateral_params_of(self.g, exprs.into_iter(), |r| {
                own.contains(&r)
            }));
        }
        if self.virt.contains_key(&rti) {
            fn tlists<'p>(p: &'p mut Plan, out: &mut Vec<&'p mut Expr>) {
                match p {
                    Plan::Append { children, .. } => {
                        children.iter_mut().for_each(|c| tlists(c, out))
                    }
                    Plan::Result { tlist, .. } => out.extend(tlist.iter_mut()),
                    _ => {}
                }
            }
            let mut plan = self.virtual_scan(rti, plan);
            let mut phv_params = Vec::new();
            // lateral PlaceHolderVars read the nested loop's parameters
            if !self.phv_lateral(rti).is_empty() {
                // (the keys: a PlaceHolderVar not reading the table itself
                // by its expression, else by its lateral references)
                let mut keys: Vec<Expr> = (params.iter())
                    .filter(|p| !phv_only.contains(&p.0))
                    .map(|p| p.1.clone())
                    .collect();
                for p in self.q.placeholders.iter().filter(|p| p.rti == rti) {
                    let vars = p.expr.vars();
                    if !vars.iter().any(|v| v.varlevelsup == 0 && v.varno != rti) {
                        continue;
                    }
                    if !vars.iter().any(|v| v.varlevelsup == 0 && v.varno == rti) {
                        keys.push(p.expr.clone());
                    } else {
                        keys.extend(
                            (vars.into_iter())
                                .filter(|v| v.varlevelsup == 0 && v.varno != rti)
                                .map(|v| Expr::Var(v.clone())),
                        );
                    }
                }
                self.phv_keys.insert(rti, keys);
                let mut exprs = Vec::new();
                tlists(&mut plan, &mut exprs);
                // (an inheritance parent's members compute them over their
                // own columns)
                let own: BTreeSet<usize> = (self.inh.get(&rti).into_iter().flatten())
                    .map(|c| c.rti)
                    .chain([rti])
                    .collect();
                phv_params = lateral_params_of(self.g, exprs.into_iter(), |r| own.contains(&r));
            }
            // (the other paths' read the same parameters)
            if let Some(mut paths) = self.scan_paths.remove(&rti) {
                for p in &mut paths {
                    p.0 = self.virtual_scan(rti, p.0.clone());
                    let mut exprs = Vec::new();
                    tlists(&mut p.0, &mut exprs);
                    for e in exprs {
                        crate::nodes::read::map_vars(e, 0, &mut |v, d| {
                            let var = Expr::Var(v.clone());
                            let (id, _) = phv_params.iter().find(|(_, x)| d == 0 && *x == var)?;
                            Some(Expr::Param(Param {
                                paramkind: ParamKind::Exec,
                                paramid: *id,
                                paramtype: var.typ(),
                                paramtypmod: var.typmod(),
                                paramcollid: var.collation(),
                                location: Loc(-1),
                            }))
                        });
                    }
                }
                self.scan_paths.insert(rti, paths);
            }
            params.extend(phv_params);
            return Ok((plan, params));
        }
        Ok((plan, params))
    }

    /// An inheritance parent's scan; for a lone parent under an ORDER BY
    /// its Merge Append (or ordered Append) instead when that is cheaper
    /// than sorting the plain Append, both as final paths under the LIMIT
    /// (`self.presorted` then).
    fn inh_scan(&mut self, rti: usize, qual: Vec<Expr>) -> Result<Plan> {
        let want = match self.want.take() {
            Some((r, w)) if r == rti => Some(w),
            other => {
                self.want = other;
                None
            }
        };
        let q = self.q;
        // a join search's member: its members' scans, for parameterized
        // Appends (add_paths_to_append_rel's parameterized paths)
        let mut scans = (want.is_none() && self.join_wants.contains_key(&rti)).then(Vec::new);
        // the wanted order's clauses: the first window's, else ORDER BY's
        let order = match &want {
            Some(w) if q.has_window_funcs => self.clauses_of(&w.pathkeys),
            _ => q.sort_clause.clone(),
        };
        let (mut cands, partial) = self.inherited_scans(
            rti,
            qual.clone(),
            want.as_ref().map(|w| (w, &order[..])),
            scans.as_mut(),
        )?;
        // generate_useful_gather_paths: a Gather over the cheapest partial
        // path, if cheaper than the plain Append (planner hooks: none
        // when they discard partial paths; the one they leave enabled)
        let (deny, discard) = self.gather_advice(rti, false);
        if let Some(p) = partial.filter(|_| !discard) {
            if matches!(q.jointree.fromlist.as_slice(), [JoinNode::Rel(r)] if *r == rti) {
                self.partial = Some(p.clone());
            }
            let gather = Plan::Gather {
                workers: p.parallel_workers(),
                child: Box::new(p),
                single_copy: false,
                invisible: false,
                merge: Vec::new(),
                exprs: Vec::new(),
                rows: None,
            };
            let pair = [cands[0].clone(), gather];
            let off = (
                deny & ext::hooks::pgs::CONSIDER_NONPARTIAL != 0,
                deny & ext::hooks::pgs::GATHER != 0,
            );
            let pick = match off {
                (a, g) if a != g => a as usize,
                _ => self.cheapest_index(&pair, tree_disabled),
            };
            if pick == 1 {
                let [_, g] = pair;
                cands[0] = g;
            }
        }
        // an appendrel (UNION ALL or inheritance) in a join search: its
        // Merge Appends on the keys merge joins could use
        // (generate_orderedappend_paths over the pathkeys useful for
        // merging)
        if want.is_none()
            && cands.len() == 1
            && let Some(jw) = self.join_wants.get(&rti)
        {
            let own = |e: &Expr| matches!(e, Expr::Var(v) if v.varno == rti && v.varlevelsup == 0);
            let mut orders: Vec<Vec<indxpath::PathKey>> = Vec::new();
            for (e, f, r) in &jw.merge {
                let pk = indxpath::PathKey {
                    collation: e.collation(),
                    expr: e.clone(),
                    opfamily: *f,
                    reverse: *r,
                    nulls_first: *r,
                };
                if own(e) && !orders.iter().any(|o| o[..] == [pk.clone()]) {
                    orders.push(vec![pk]);
                }
            }
            // a grouped or DISTINCT query's order (upper_want)
            if !jw.pathkeys.is_empty()
                && jw.pathkeys.iter().all(|k| own(&k.expr))
                && !orders.contains(&jw.pathkeys)
            {
                orders.push(jw.pathkeys.clone());
            }
            let en = self.g.env.map(|e| e.enable).unwrap_or_default();
            let mut paths: indxpath::ScanPaths = vec![(cands[0].clone(), Vec::new(), 0)];
            'orders: for pks in orders {
                let mut scs = Vec::new();
                for pk in &pks {
                    let t = pk.expr.typ();
                    let strategy = if pk.reverse { 5 } else { 1 };
                    let (Some(lt), Some(eq)) = (
                        self.cat.amop(pk.opfamily, t, t, strategy),
                        self.cat.amop(pk.opfamily, t, t, 3),
                    ) else {
                        continue 'orders;
                    };
                    scs.push(SortGroupClause {
                        tle_sort_group_ref: 0,
                        eqop: eq.amopopr,
                        sortop: lt.amopopr,
                        nulls_first: pk.nulls_first,
                    });
                }
                let w = indxpath::Want {
                    pathkeys: pks.clone(),
                    ..Default::default()
                };
                let (more, _) = self.inherited_scans(rti, qual.clone(), Some((&w, &scs)), None)?;
                for p in more.into_iter().skip(1) {
                    let d = tree_disabled(&p, &en);
                    paths.push((p, pks.clone(), d));
                }
            }
            if paths.len() > 1 {
                paths[0].2 = tree_disabled(&paths[0].0, &en);
                self.scan_paths.insert(rti, paths);
            }
        }
        // (a RESULT member's parameterized path is its Result with the
        // join clauses: reparameterize_path's T_Result)
        if let Some(scans) = scans
            && scans.len()
                + (self.inh[&rti].iter())
                    .filter(|c| self.result_member(c.rti))
                    .count()
                == self.inh[&rti].len()
        {
            self.param_inh.insert(rti, (scans, qual));
        }
        if cands.len() == 1 {
            return Ok(cands.swap_remove(0));
        }
        let best = self.ordered_cheaper(&cands[0], &cands[1..]);
        if best > 0 {
            self.presorted = true;
            self.scan_order = order;
        }
        Ok(cands.swap_remove(best))
    }

    /// A UNION ALL subquery pulled up into an appendrel.
    fn union_rel(&self, rti: usize) -> bool {
        matches!(self.q.rte(rti).kind, RteKind::Subquery(_)) && self.inh.contains_key(&rti)
    }

    /// Partition pruning removed every member of `rti`: [`Level::pruned`].
    fn note_all_pruned(&mut self, rti: usize) {
        let kids = (self.members.iter()).filter(|m| m.1.0 == rti).map(|m| *m.0);
        let mids = self.inh_mid.get(&rti).into_iter().flatten().map(|c| c.rti);
        self.pruned_rtis.extend(kids.chain(mids));
        let n = |m: &HashMap<usize, Vec<InhChild>>| m.get(&rti).map_or(0, Vec::len);
        self.pruned += self.members.values().filter(|m| m.0 == rti).count() + n(&self.inh_mid);
    }

    fn rel_scan(&mut self, rti: usize) -> Result<(Plan, Vec<(usize, Expr)>)> {
        let qual = self.pushed.remove(&rti).unwrap_or_default();
        // a constant FALSE restriction (a row-level security default deny)
        // makes it a dummy rel (relation_excluded_by_constraints)
        // constraint_exclusion = on: also a qual refuting the others or
        // the table's constraints
        let refuted = |p: &Self| -> Result<bool> {
            let RteKind::Relation { relid, relkind, .. } = p.q.rte(rti).kind else {
                return Ok(false);
            };
            let on =
                p.g.env
                    .is_some_and(|e| e.enable.constraint_exclusion == ConstraintExclusion::On);
            Ok(on
                && relkind != b'p'
                && !p.inh.contains_key(&rti)
                && !qual.is_empty()
                && partprune::excluded_by_constraints(p.cat, relid, relid, rti, &qual, true)?)
        };
        if let RteKind::Relation { relid, relkind, .. } = self.q.rte(rti).kind
            && (qual.iter().any(is_const_false) || refuted(self)?)
        {
            // (prune_append_rel_partitions: a FALSE qual contradicts)
            if relkind == b'p' && self.g.env.is_some_and(|e| e.enable.partition_pruning) {
                self.note_all_pruned(rti);
            }
            let scan = if self.inh.contains_key(&rti) {
                self.inherited_scan(rti, Vec::new())?
            } else {
                Plan::SeqScan {
                    parallel: 0,
                    scanrelid: rti,
                    relid,
                    cols: self.scan_cols(rti),
                    qual_only: 0,
                    qual: Vec::new(),
                    sample: None,
                    fdw: None,
                }
            };
            return Ok((dummy(&scan, BTreeSet::from([rti])), Vec::new()));
        }
        if let RteKind::Relation { relid, relkind, .. } = self.q.rte(rti).kind
            && self.inh.contains_key(&rti)
            && !qual.is_empty()
        {
            let enable = self.g.env.map_or(Default::default(), |e| e.enable);
            let pruning = relkind == b'p' && enable.partition_pruning;
            if pruning {
                // prune_append_rel_partitions
                let p = partprune::prune(
                    self.cat,
                    relid,
                    rti,
                    &qual,
                    partprune::Target::Planner,
                    &mut |_| unreachable!("the planner prunes with constants only"),
                    None,
                )?;
                let removed = &mut self.pruned_rtis;
                self.inh.get_mut(&rti).unwrap().retain(|c| {
                    let keep = p.leaves.contains(&c.relid);
                    if !keep {
                        removed.insert(c.rti);
                    }
                    keep
                });
                if self.inh[&rti].is_empty() {
                    self.note_all_pruned(rti);
                }
            }
            // relation_excluded_by_constraints for each member: a qual
            // its NOT NULL columns make FALSE, then its constraints
            let cat = self.cat;
            self.inh.get_mut(&rti).unwrap().retain(|c| {
                !qual
                    .iter()
                    .any(|q| inherit::member_qual_const(cat, rti, c, q) == Some(false))
            });
            if enable.constraint_exclusion != ConstraintExclusion::Off {
                let mut keep = Vec::new();
                for c in &self.inh[&rti] {
                    if !partprune::excluded_by_constraints(
                        self.cat, relid, c.relid, rti, &qual, false,
                    )? {
                        keep.push(c.clone());
                    }
                }
                self.inh.insert(rti, keep);
            }
            if self.inh[&rti].is_empty() {
                let scan = self.inherited_scan(rti, qual)?;
                return Ok((dummy(&scan, BTreeSet::from([rti])), Vec::new()));
            }
            // make_partition_pruneinfo: quals the executor can prune with.
            let rt = if pruning {
                partprune::prune(
                    self.cat,
                    relid,
                    rti,
                    &qual,
                    partprune::Target::Check,
                    &mut |_| unreachable!("checking evaluates nothing"),
                    None,
                )?
            } else {
                Default::default()
            };
            // (setrefs.c removes an Append of one member, its pruning too)
            if (rt.mutable || rt.exec_param) && !rt.contradictory && self.inh[&rti].len() > 1 {
                let mut scan = self.inh_scan(rti, qual.clone())?;
                let pr = AppendPrune {
                    relid,
                    rti,
                    quals: qual,
                    parts: Vec::new(),
                    initial: rt.mutable,
                    exec: rt.exec_param,
                };
                // every Append of the members (a Parallel Append under a
                // Gather too, its children in cost order)
                let members = &self.inh[&rti];
                attach_prune(&mut scan, rti, members, &pr);
                if let Some(p) = self.partial.as_mut() {
                    attach_prune(p, rti, members, &pr);
                }
                return Ok((scan, Vec::new()));
            }
        }
        Ok((
            match &self.q.rte(rti).kind {
                RteKind::Relation { .. } if self.inh.contains_key(&rti) => {
                    self.inh_scan(rti, qual)?
                }
                // a UNION ALL appendrel (pull_up_simple_union_all)
                RteKind::Subquery(_) if self.inh.contains_key(&rti) => {
                    // a member whose quals fold to FALSE, or that its
                    // CHECK constraints refute, is left out
                    // (relation_excluded_by_constraints of each member)
                    let excl = self.g.env.map(|e| e.enable.constraint_exclusion);
                    let prune = self.prune_union_parts(rti, &qual)?;
                    let mut keep = Vec::new();
                    for c in &self.inh[&rti] {
                        let Some(mq) = inherit::union_member_quals(self.cat, self.q, rti, c, &qual)
                        else {
                            continue;
                        };
                        if excl.is_some_and(|x| x != ConstraintExclusion::Off)
                            && !mq.is_empty()
                            && c.relid != 0
                            && partprune::excluded_by_constraints(
                                self.cat, c.relid, c.relid, c.rti, &mq, false,
                            )?
                        {
                            continue;
                        }
                        keep.push(c.clone());
                    }
                    self.inh.insert(rti, keep);
                    let params = self.plan_subquery_members(rti, &qual)?;
                    if qual.iter().any(is_const_false) || self.inh[&rti].is_empty() {
                        let scan = self.inherited_scan(rti, Vec::new())?;
                        return Ok((dummy(&scan, BTreeSet::from([rti])), Vec::new()));
                    }
                    let mut scan = self.inh_scan(rti, qual)?;
                    // (setrefs.c removes an Append of one member, its pruning too)
                    if self.inh[&rti].len() > 1 {
                        for (pr, rtis) in &prune {
                            let members: Vec<InhChild> = (self.inh[&rti].iter())
                                .filter(|c| rtis.contains(&c.rti))
                                .cloned()
                                .collect();
                            attach_prune(&mut scan, rti, &members, pr);
                            if let Some(p) = self.partial.as_mut() {
                                attach_prune(p, rti, &members, pr);
                            }
                        }
                    }
                    return Ok((scan, params));
                }
                // A partitioned table without partitions, or with ONLY:
                // nothing to scan (set_rel_size → set_dummy_rel_pathlist).
                RteKind::Relation {
                    relid,
                    relkind: b'p',
                    ..
                } => {
                    let cols = self.scan_cols(rti);
                    let scan = Plan::SeqScan {
                        parallel: 0,
                        scanrelid: rti,
                        relid: *relid,
                        cols,
                        qual_only: 0,
                        qual: Vec::new(),
                        sample: None,
                        fdw: None,
                    };
                    dummy(&scan, BTreeSet::from([rti]))
                }
                RteKind::Relation { relid, relkind, .. } => {
                    let cols = self.scan_cols(rti);
                    let (consider, workers) = self.partial_workers(rti, *relid, &qual);
                    match self.g.env {
                        // (a foreign table has its wrapper's one path)
                        Some(env)
                            if *relkind != b'f'
                                && self.q.rte(rti).tablesample.is_none()
                                && (self.cat.rel(*relid).is_some_and(|r| r.relhasindex)
                                    || workers > 0
                                    // a table computing lateral PlaceHolderVars:
                                    // its seq scan is parameterized too
                                    || (self.join_wants.contains_key(&rti)
                                        && (!self.phv_lateral(rti).is_empty()
                                            || join_phv_lateral(self.q, rti)))
                                    // a TID scan is a path too (parameterized
                                    // by a join clause on ctid: tidpath.c)
                                    || (self.join_wants.contains_key(&rti) && cols.contains(&-1))
                                    || qual.iter().any(|q| {
                                        q.vars().iter().any(|v| {
                                            v.varno == rti && v.varattno == -1 && v.varlevelsup == 0
                                        })
                                    })) =>
                        {
                            let want = match self.want.take() {
                                Some((r, w)) if r == rti => Some(w),
                                other => {
                                    self.want = other;
                                    None
                                }
                            };
                            let empty = AttSet::default();
                            let sr = indxpath::ScanRel {
                                rti,
                                relid: *relid,
                                qual_only: self.qual_only(rti, &cols),
                                cols,
                                quals: qual,
                                reltarget: self.upper_needed.get(&rti).unwrap_or(&empty),
                                total_table_pages: self.total_table_pages,
                                // check_index_predicates is_target_rel: result relation or FOR UPDATE
                                is_target: rti == self.q.result_relation
                                    || self.q.row_marks.iter().any(|m| m.rti == rti),
                                security: &self.q.rte(rti).security_quals,
                                qual_level: qual_level(&self.q.rtable),
                                phv_quals: self.phv_quals.get(&rti).cloned().unwrap_or_default(),
                                advice: self.scan_advice(rti, *relid),
                            };
                            // the planner hooks' Gather strategies and
                            // partial paths
                            let (deny, discard) = self.gather_advice(rti, true);
                            let consider = consider && !discard;
                            let mut w = want.clone().unwrap_or_default();
                            w.partial_workers = workers;
                            w.parallel = consider;
                            w.advice_deny = deny;
                            let single = consider
                                && matches!(self.q.jointree.fromlist.as_slice(), [JoinNode::Rel(r)] if *r == rti);
                            if let Some(jw) = self.join_wants.get(&rti)
                                && want.is_none()
                            {
                                let mut jw = jw.clone();
                                jw.partial_workers = workers;
                                jw.parallel = consider;
                                jw.advice_deny = deny;
                                // (the same useful orders: an index path
                                // sorted for the grouping makes no bitmap
                                // path, partial or not)
                                if single {
                                    self.partial =
                                        indxpath::cheapest_partial(self.cat, env, &jw, &sr)?;
                                }
                                let paths = indxpath::scan_paths(self.cat, env, &jw, &sr)?;
                                let plan = paths[0].0.clone();
                                self.param_scans
                                    .insert(rti, (sr.relid, sr.cols.clone(), sr.quals.clone()));
                                self.scan_paths.insert(rti, paths);
                                plan
                            } else {
                                let (plan, sorted, keys, partial) =
                                    indxpath::best_scan_and_partial(
                                        self.cat, env, &w, &sr, single,
                                    )?;
                                if single {
                                    self.partial = partial;
                                }
                                self.presorted = want.is_some() && sorted;
                                if want.is_some() {
                                    self.scan_order = self.clauses_of(&keys);
                                }
                                plan
                            }
                        }
                        _ => {
                            let mut qual = order_qual_clauses(
                                self.cat,
                                qual,
                                &self.q.rte(rti).security_quals,
                                qual_level(&self.q.rtable),
                            );
                            let mut sample = self.q.rte(rti).tablesample.clone();
                            // (a LATERAL TABLESAMPLE's pushed join clauses
                            // read the parameters too)
                            if let Some(ts) = &mut sample {
                                ts.fract = Some(self.sample_fract(ts));
                            }
                            let exprs = qual
                                .iter_mut()
                                .chain(sample.iter_mut().flat_map(|ts| ts.exprs_mut()));
                            let params = lateral_params(self.g, exprs, rti);
                            // set_tablesample_rel_pathlist: a method that can't rescan
                            // is wrapped in a Materialize if a join might rescan it
                            let rescans = sample.as_ref().is_some_and(|ts| {
                                !crate::exec::sample::Method::of(self.cat, ts.tsmhandler)
                                    .is_some_and(|m| m.repeatable_across_scans())
                            }) && (self.g.level() > 0 || {
                                fn leaves(n: &JoinNode) -> usize {
                                    match n {
                                        JoinNode::Rel(_) => 1,
                                        JoinNode::Join(j) => leaves(&j.larg) + leaves(&j.rarg),
                                    }
                                }
                                self.q.jointree.fromlist.iter().map(leaves).sum::<usize>() != 1
                            });
                            let lock = self.lock_clause(rti);
                            // (a foreign table's reltarget: not the columns
                            // only its quals read)
                            let target: Vec<i16> = (cols.iter().copied())
                                .filter(|&a| !self.scan_only.contains(&(rti, a)))
                                .collect();
                            // (its wrapper's parameterized paths: postgresGetForeignPaths)
                            if self.g.env.is_some()
                                && self.join_wants.contains_key(&rti)
                                && crate::fdw::param_paths(self.cat, *relid)
                            {
                                self.param_scans
                                    .insert(rti, (*relid, cols.clone(), qual.clone()));
                            }
                            let (qual, fdw) = crate::fdw::scan_node(
                                self.cat,
                                self.g.env.and_then(|e| e.fdw.as_deref()),
                                (rti, *relid),
                                &target,
                                qual,
                                lock,
                                self.q.rte(rti).perm.as_ref().map_or(0, |p| p.check_as),
                            )?;
                            let qual_only = match fdw {
                                None => self.qual_only(rti, &cols),
                                Some(_) => 0,
                            };
                            let mut plan = Plan::SeqScan {
                                parallel: 0,
                                scanrelid: rti,
                                relid: *relid,
                                cols,
                                qual_only,
                                qual,
                                sample,
                                fdw,
                            };
                            if rescans {
                                plan = Plan::Material {
                                    child: Box::new(plan),
                                    for_merge: false,
                                };
                            }
                            // a lone table under a grouping: its wrapper's
                            // scan sorted on the query pathkeys too
                            // (add_paths_with_pathkeys_for_rel), for `input_paths`
                            if self.g.env.is_some()
                                && matches!(self.q.jointree.fromlist.as_slice(), [JoinNode::Rel(r)] if *r == rti)
                                && let Some(w) = self.join_wants.get(&rti)
                                && !w.pathkeys.is_empty()
                                && let Some(sorted) =
                                    self.foreign_sorted_scan(rti, &plan, &w.pathkeys)
                            {
                                let keys = w.pathkeys.clone();
                                self.scan_paths.insert(
                                    rti,
                                    vec![(plan.clone(), Vec::new(), 0), (sorted, keys, 0)],
                                );
                            }
                            return Ok((plan, params));
                        }
                    }
                }
                RteKind::Values { lists, .. }
                    if (lists.iter().flatten()).any(|e| {
                        e.vars()
                            .iter()
                            .any(|v| v.varlevelsup == 0 && v.varno != rti)
                    }) =>
                {
                    // A rule action's VALUES reading OLD/NEW (LATERAL): the
                    // columns it reads become parameters of the nested loop.
                    let mut lists = lists.clone();
                    let params = lateral_params(self.g, lists.iter_mut().flatten(), 0);
                    let plan = Plan::ValuesScan {
                        scanrelid: rti,
                        lists,
                        qual,
                    };
                    return Ok((plan, params));
                }
                RteKind::Values { lists, .. } => Plan::ValuesScan {
                    scanrelid: rti,
                    lists: lists.clone(),
                    qual,
                },
                RteKind::Subquery(sub) => {
                    self.g
                        .choose_plan_name(&self.q.rte(rti).eref.aliasname, false);
                    // a LATERAL subquery's Memoize cache keys: the outer
                    // sides of the join clauses moved into its path, then
                    // its lateral references; none if a clause has no
                    // hashable outer side (paraminfo_get_equal_hashops)
                    let own = Relids::from([rti]);
                    let jkeys: Option<Vec<Expr>> = (qual.iter())
                        .filter(|c| {
                            c.vars()
                                .iter()
                                .any(|v| v.varlevelsup == 0 && v.varno != rti)
                        })
                        .map(|c| match c {
                            Expr::Op(o) if o.args.len() == 2 => {
                                let (l, r) =
                                    (joinpath::varnos(&o.args[0]), joinpath::varnos(&o.args[1]));
                                let outer = if r == own && !l.is_empty() && !l.contains(&rti) {
                                    &o.args[0]
                                } else if l == own && !r.is_empty() && !r.contains(&rti) {
                                    &o.args[1]
                                } else {
                                    return None;
                                };
                                type_hashable(self.cat, outer.typ()).then(|| outer.clone())
                            }
                            _ => None,
                        })
                        .collect();
                    let (sub, qual, run_conds) = push_into_subquery(
                        self.cat,
                        rti,
                        sub,
                        qual,
                        self.q.rte(rti).security_barrier,
                        false,
                        self.g.level_dead.last_mut().expect("level"),
                    );
                    self.g.run_conds = run_conds;
                    let (child, pp, level) = plan_child(self.g, &sub)?;
                    self.g.level_subs.last_mut().expect("level").push(level);
                    let mut pp: Vec<(usize, Expr)> =
                        pp.into_iter().map(|(e, id)| (id, e)).collect();
                    // join clauses kept above it read the other relations
                    // as parameters of the nested loop
                    // (theirs first: get_memoize_path's keys are the
                    // ppi_clauses' before the lateral_vars)
                    let mut qual = qual;
                    let mut first = Vec::new();
                    for (id, e) in lateral_params(self.g, qual.iter_mut(), rti) {
                        match pp.iter().position(|(_, x)| *x == e) {
                            // the subquery's parameter for the same Var
                            Some(i) => {
                                let same = pp[i].0;
                                for c in &mut qual {
                                    renumber_param(c, id, same);
                                }
                                first.push(pp.remove(i));
                            }
                            None => first.push((id, e)),
                        }
                    }
                    first.append(&mut pp);
                    let pp = first;
                    // (the references of outputs nulled as unused: still
                    // its lateral_vars)
                    let nulled: Vec<Expr> = (sub.nulled_lateral.iter())
                        .map(|v| {
                            Expr::Var(Var {
                                varlevelsup: 0,
                                ..v.clone()
                            })
                        })
                        .collect();
                    if !pp.is_empty() || !nulled.is_empty() {
                        let keys = jkeys.map_or(Vec::new(), |mut keys| {
                            for e in pp.iter().map(|(_, e)| e).chain(&nulled) {
                                if !keys.contains(e) {
                                    keys.push(e.clone());
                                }
                            }
                            keys
                        });
                        self.phv_keys.insert(rti, keys);
                    }
                    let lone = matches!(self.q.jointree.fromlist.as_slice(), [JoinNode::Rel(r)] if *r == rti);
                    if lone {
                        self.scan_order = self.subquery_order(rti, &sub, &sub.sort_clause);
                        // convert_subquery_pathkeys of a sorted grouping's
                        // pathkeys (one key only: its column is then known)
                        if sub.sort_clause.is_empty()
                            && let [gc] = sub.group_clause.as_slice()
                            && sub.grouping_sets.is_empty()
                            && sorted_group_key(&child)
                                .is_some_and(|k| !k.reverse && k.nulls_first == gc.nulls_first)
                        {
                            self.scan_order =
                                self.subquery_order(rti, &sub, std::slice::from_ref(gc));
                        }
                    }
                    // (its whole row as a ROW_MARK_COPY mark is its own
                    // projection; its whole row needed above: stock's scan
                    // returns that too)
                    let wholerow = self.upper_needed.get(&rti).is_some_and(|s| s.contains(&0))
                        || self.q.target_list.iter().any(|t| {
                            t.resjunk
                                && (t.resname.as_deref()).is_some_and(|n| n.starts_with("wholerow"))
                                && t.expr.vars().iter().any(|v| v.varno == rti)
                        });
                    // (a reltarget short of its columns: trivial only
                    // under a parent taking a physical tlist, createplan.c
                    // use_physical_tlist); a lone one's projection above
                    // decides (mark_projecting_scan)
                    let ncols = sub.target_list.iter().filter(|t| !t.resjunk).count();
                    let short = self.g.env.is_some()
                        && !lone
                        && (1..=ncols as i16)
                            .any(|a| !self.upper_needed.get(&rti).is_some_and(|s| s.contains(&a)));
                    let plan = Plan::SubqueryScan {
                        scanrelid: rti,
                        ncols,
                        child: Box::new(child),
                        qual,
                        level: Some(level),
                        projects: wholerow
                            || short
                            || sub.target_list.iter().any(|t| t.resjunk)
                            || !sub.row_marks.is_empty(),
                        wholerow,
                    };
                    // convert_subquery_pathkeys: a joined subquery's path
                    // keeps its ORDER BY as pathkeys on its output columns
                    if !lone && !sub.sort_clause.is_empty() && pp.is_empty() {
                        let keys = self.subquery_pathkeys(rti, &sub);
                        self.scan_paths.insert(rti, vec![(plan.clone(), keys, 0)]);
                    }
                    // set_subquery_pathlist: a joined DISTINCT or grouped
                    // subquery's sorted path too (its cheapest one sorted
                    // on the DISTINCT or remaining GROUP BY keys), when a
                    // merge join could read it
                    // ponytail: planned again sorted; not with sublinks or
                    // WITH queries (their SubPlans would be made twice)
                    let merge = (self.join_wants.get(&rti)).is_some_and(|w| !w.merge.is_empty());
                    let mut links = false;
                    walk_query(&sub, 0, &mut |e, _| {
                        links |= matches!(e, Expr::SubLink(_));
                        !links
                    });
                    if !lone
                        && merge
                        && !links
                        && sub.cte_list.is_empty()
                        && sub.sort_clause.is_empty()
                        && pp.is_empty()
                        && sub.limit_count.is_none()
                        && sub.limit_offset.is_none()
                        && sub.grouping_sets.is_empty()
                        && (!sub.distinct_clause.is_empty() || !sub.group_clause.is_empty())
                    {
                        // (the same subquery: its level's name again)
                        self.g.next_plan_name = self
                            .g
                            .done_levels
                            .get(level)
                            .and_then(|l| l.plan_name.clone());
                        self.g.sort_by_group = true;
                        let (child2, pp2, level2) = plan_child(self.g, &sub)?;
                        if pp2.is_empty() {
                            self.g.level_subs.last_mut().expect("level").push(level2);
                            // (its pathkeys: the keys it sorted on)
                            let mut sorted = sub.clone();
                            sorted.sort_clause = std::mem::take(&mut self.g.sorted_by);
                            let keys = self.subquery_pathkeys(rti, &sorted);
                            let mut plan2 = plan.clone();
                            if let Plan::SubqueryScan { child, level, .. } = &mut plan2 {
                                **child = child2;
                                *level = Some(level2);
                            }
                            self.scan_paths
                                .insert(rti, vec![(plan.clone(), Vec::new(), 0), (plan2, keys, 0)]);
                        }
                    }
                    return Ok((plan, pp));
                }
                RteKind::Cte {
                    ctename,
                    levelsup,
                    self_reference,
                } => match self.g.cte(*levelsup, ctename)? {
                    CtePlan::Scan {
                        ncols,
                        wt,
                        coltypes,
                        wt_rows,
                        ..
                    } if *self_reference => Plan::WorkTableScan {
                        scanrelid: rti,
                        wt: wt.expect("recursive CTE"),
                        ncols: *ncols,
                        coltypes: coltypes.clone(),
                        rows: *wt_rows,
                        qual,
                    },
                    CtePlan::Scan {
                        id,
                        ncols,
                        pathkeys,
                        ..
                    } => {
                        let plan = Plan::CteScan {
                            scanrelid: rti,
                            cte: *id,
                            ncols: *ncols,
                            qual,
                        };
                        // set_cte_pathlist: the WITH query's order as the
                        // scan's pathkeys (convert_subquery_pathkeys)
                        let lone = matches!(self.q.jointree.fromlist.as_slice(), [JoinNode::Rel(r)] if *r == rti);
                        if !lone && !pathkeys.is_empty() {
                            let mut keys = pathkeys.clone();
                            for k in &mut keys {
                                if let Expr::Var(v) = &mut k.expr {
                                    v.varno = rti;
                                }
                            }
                            self.scan_paths.insert(rti, vec![(plan.clone(), keys, 0)]);
                        }
                        plan
                    }
                    CtePlan::Inline(_) => unreachable!("inlined CTE reference"),
                },
                RteKind::TableFunc(tf) if tf.is_lateral() => {
                    // The columns it reads become parameters of the nested
                    // loop above (as for a LATERAL subquery).
                    let mut tf = tf.clone();
                    let params = lateral_params(self.g, tf.exprs_mut(), 0);
                    let plan = Plan::TableFuncScan {
                        scanrelid: rti,
                        tf,
                        qual,
                        child: None,
                    };
                    return Ok((plan, params));
                }
                RteKind::TableFunc(tf) => Plan::TableFuncScan {
                    scanrelid: rti,
                    tf: tf.clone(),
                    qual,
                    child: None,
                },
                RteKind::Function { functions, .. }
                    if functions
                        .iter()
                        .any(|f| f.funcexpr.vars().iter().any(|v| v.varno != rti)) =>
                {
                    // Inside a JOIN: the columns it reads become parameters
                    // of the nested loop above.
                    let mut functions = functions.clone();
                    let params =
                        lateral_params(self.g, functions.iter_mut().map(|f| &mut f.funcexpr), 0);
                    let RteKind::Function { ordinality, .. } = self.q.rte(rti).kind else {
                        unreachable!()
                    };
                    let plan = Plan::FunctionScan {
                        scanrelid: rti,
                        functions,
                        ordinality,
                        qual,
                        child: None,
                    };
                    return Ok((plan, params));
                }
                RteKind::Function {
                    functions,
                    ordinality,
                } => Plan::FunctionScan {
                    scanrelid: rti,
                    functions: functions.clone(),
                    ordinality: *ordinality,
                    qual,
                    child: None,
                },
                RteKind::Enr {
                    name,
                    coltypes,
                    coltypmods,
                } => {
                    // (a FunctionScan whose call is the table's name:
                    // exec::FromCall::Enr)
                    let call = Expr::Const(crate::nodes::Const {
                        consttype: 25,
                        consttypmod: -1,
                        constcollid: 0,
                        constlen: -1,
                        value: Some(types::Datum::from_bytes(name.clone().into_bytes())),
                        location: Loc(-1),
                    });
                    let names = &self.q.rte(rti).eref.colnames;
                    Plan::FunctionScan {
                        scanrelid: rti,
                        functions: vec![crate::nodes::RangeTblFunction {
                            funcexpr: call,
                            colcount: coltypes.len(),
                            coldefs: (0..coltypes.len())
                                .map(|i| (names[i].clone(), coltypes[i], coltypmods[i]))
                                .collect(),
                        }],
                        ordinality: false,
                        qual,
                        child: None,
                    }
                }
                RteKind::Join { .. } | RteKind::Group { .. } => {
                    unreachable!("join or group RTE in a scan position")
                }
            },
            Vec::new(),
        ))
    }

    /// A set operation child's rows in the parent's column types
    /// (`recurse_set_operations` + `generate_setop_tlist`).
    fn set_op_child(&mut self, c: &SetOpChild, tlist: &[Expr]) -> Result<Plan> {
        match c {
            SetOpChild::Leaf(rti) => {
                let RteKind::Subquery(sq) = &self.q.rte(*rti).kind else {
                    unreachable!("set operation leaf is not a subquery")
                };
                self.set_op_leaf(sq, tlist, false)
            }
            SetOpChild::Op(o) => {
                let p = self.set_op(o)?;
                Ok(Self::set_op_output(p, o.col_types.len(), None, tlist))
            }
        }
    }

    /// `again`: the sorted variant of the leaf just planned (its name).
    fn set_op_leaf(&mut self, sq: &Query, tlist: &[Expr], again: bool) -> Result<Plan> {
        if again {
            self.g.next_plan_name = self.g.setop_leaf.clone();
        } else {
            self.g.setop_leaf = Some(self.g.choose_plan_name("setop", true));
        }
        // a UNION ALL flattened into an appendrel (flatten_simple_union_all)
        // under a LIMIT and nothing else passes its tuple_fraction to the
        // members (set_subquery_pathlist; add_paths_to_append_rel's
        // startup Append of their cheapest fractional paths)
        let q = self.q;
        if (q.limit_count.is_some() || q.limit_offset.is_some())
            && q.sort_clause.is_empty()
            && q.set_operations
                .as_deref()
                .is_some_and(|op| simple_union_all(op, op))
        {
            let l = cost::limit_args(q.limit_offset.as_ref(), q.limit_count.as_ref());
            self.g.limit_hint = l.1.is_some().then_some(l);
        }
        let (p, _, level) = plan_child(self.g, sq)?;
        let n = sq.target_list.iter().filter(|t| !t.resjunk).count();
        Ok(Self::set_op_output(p, n, Some(level), tlist))
    }

    /// A set operation child's plan sorted on the set operation's columns
    /// (`build_setop_child_paths` + `get_cheapest_path_for_pathkeys`): a
    /// simple leaf planned again with them as its ORDER BY (so an index can
    /// supply the order), else `cheap` sorted. `None` when a leaf's columns
    /// aren't of the set operation's types (no sorted paths,
    /// `generate_setop_child_grouplist`).
    fn sorted_set_op_child(
        &mut self,
        c: &SetOpChild,
        tlist: &[Expr],
        by: &SetOpOrder,
        cheap: &Plan,
    ) -> Result<Option<Plan>> {
        if let SetOpChild::Leaf(rti) = c {
            let RteKind::Subquery(sq) = &self.q.rte(*rti).kind else {
                unreachable!("set operation leaf is not a subquery")
            };
            let cols = sq.target_list.iter().filter(|t| !t.resjunk);
            if cols.zip(&by.col_types).any(|(t, &ty)| t.expr.typ() != ty) {
                return Ok(None);
            }
            let mut sq = (**sq).clone();
            let mut next = (sq.target_list.iter())
                .map(|t| t.ressortgroupref)
                .max()
                .unwrap_or(0);
            let mut clauses = Vec::new();
            for (col, sc) in &by.keys {
                let Some(t) = sq.target_list.iter_mut().filter(|t| !t.resjunk).nth(*col) else {
                    return Ok(None);
                };
                if t.ressortgroupref == 0 {
                    next += 1;
                    t.ressortgroupref = next;
                }
                clauses.push(SortGroupClause {
                    tle_sort_group_ref: t.ressortgroupref,
                    ..sc.clone()
                });
            }
            // A key the leaf finds redundant (repeated, or equated to a
            // constant) is missing from its paths' pathkeys, so none
            // matches the set operation's.
            let mut quals = Vec::new();
            if let Some(q) = &sq.jointree.quals {
                conjuncts(q.clone(), &mut quals);
            }
            // An appendrel member (a flattened UNION ALL) is planned
            // without the order unless it pulls up into a plain scan
            // (is_safe_append_member: one relation, no WHERE).
            let member = !by.appendrel
                || (matches!(sq.jointree.fromlist.as_slice(), [JoinNode::Rel(_)])
                    && sq.jointree.quals.is_none()
                    && sublinks::is_simple(self.cat, &sq));
            let keys = indxpath::sort_pathkeys(self.cat, &sq.target_list, &clauses, &quals);
            // An appendrel member's redundant keys (create_merge_append_plan):
            // the set operation's order over its paths' (the keys up to
            // the first redundant one), an incremental sort on that prefix.
            // ponytail: the prefix's order comes from planning the leaf
            // with the ORDER BY, used if no costlier than the cheapest plan
            // (stock reads the cheapest path's pathkeys)
            if by.appendrel
                && member
                && simple_setop_leaf(&sq)
                && keys.as_ref().is_some_and(|k| k.len() < clauses.len())
            {
                // (a constant key is redundant too: EC_MUST_BE_REDUNDANT)
                let n = (0..clauses.len())
                    .take_while(|&i| {
                        let e = &sq.target_list[sort_group_col(&sq.target_list, &clauses[i])];
                        if !e.expr.has_vars() {
                            return false;
                        }
                        let ks = indxpath::sort_pathkeys(
                            self.cat,
                            &sq.target_list,
                            &clauses[..=i],
                            &quals,
                        );
                        ks.is_some_and(|ks| ks.len() == i + 1)
                    })
                    .count();
                let mut child = cheap.clone();
                let mut presorted = 0;
                if n > 0 && self.incremental_sort() {
                    sq.sort_clause = clauses;
                    let p = self.set_op_leaf(&sq, tlist, true)?;
                    // (only when it is the cheapest path anyway)
                    let cands = [p, cheap.clone()];
                    if !sorted_on_top(&cands[0]) && self.cheapest_index(&cands, tree_disabled) == 0
                    {
                        let [p, _] = cands;
                        (child, presorted) = (p, n);
                    }
                }
                return Ok(Some(Plan::Sort {
                    keys: by.sort_keys(self.cat)?,
                    exprs: Vec::new(),
                    presorted,
                    child: Box::new(child),
                }));
            }
            if member && keys.is_none_or(|k| k.len() < clauses.len()) {
                return Ok(None);
            }
            if member && simple_setop_leaf(&sq) {
                sq.sort_clause = clauses;
                return Ok(Some(self.set_op_leaf(&sq, tlist, true)?));
            }
        }
        Ok(Some(Plan::Sort {
            keys: by.sort_keys(self.cat)?,
            exprs: Vec::new(),
            presorted: 0,
            child: Box::new(cheap.clone()),
        }))
    }

    fn set_op_output(child: Plan, ncols: usize, level: Option<usize>, tlist: &[Expr]) -> Plan {
        Plan::Result {
            tlist: tlist.to_vec(),
            qual: Vec::new(),
            child: Some(Box::new(Plan::SubqueryScan {
                scanrelid: SETOP_VARNO,
                ncols,
                child: Box::new(child),
                qual: Vec::new(),
                level,
                projects: false,
                wholerow: false,
            })),
        }
    }

    /// The children of a UNION, flattening nested UNIONs that can be
    /// (`recurse_union_children`).
    /// With `sorted`, each child's plan sorted that way too.
    fn union_children(
        &mut self,
        op: &SetOperationStmt,
        sorted: Option<&SetOpOrder>,
        out: &mut Vec<(Plan, Option<Plan>)>,
    ) -> Result<()> {
        for (c, tlist) in [(&op.larg, &op.larg_tlist), (&op.rarg, &op.rarg_tlist)] {
            if let SetOpChild::Op(o) = c
                && o.op == SetOpKind::Union
                && (o.all == op.all || o.all)
                && o.col_types == op.col_types
                && o.col_collations == op.col_collations
            {
                self.union_children(o, sorted, out)?;
                continue;
            }
            let cheap = self.set_op_child(c, tlist)?;
            let s = match sorted {
                Some(by) => self.sorted_set_op_child(c, tlist, by, &cheap)?,
                None => None,
            };
            out.push((cheap, s));
        }
        Ok(())
    }

    /// Sort keys on every column, by the set operation's group clauses.
    fn set_op_keys(&self, op: &SetOperationStmt) -> Result<Vec<SortKey>> {
        op.group_clauses
            .iter()
            .enumerate()
            .map(|(i, sc)| {
                if sc.sortop == 0 {
                    // ponytail: equality-only types need hashed set ops.
                    return Err(crate::analyze::not_supported(
                        "UNION/INTERSECT/EXCEPT of a type that cannot be sorted",
                    ));
                }
                sort_key(self.cat, sc, i, op.col_collations.get(i).copied())
            })
            .collect()
    }

    /// The query's set operation; a UNION ALL under an ORDER BY of its
    /// columns also as a Merge Append of its children's sorted plans
    /// (an appendrel's `generate_orderedappend_paths`), kept if cheaper
    /// than sorting the Append (`self.presorted` then).
    fn top_set_op(&mut self, op: &SetOperationStmt) -> Result<Plan> {
        let q = self.q;
        let keys: Option<Vec<(usize, SortGroupClause)>> = (q.sort_clause.iter())
            .map(
                |sc| match &q.target_list[sort_group_col(&q.target_list, sc)].expr {
                    Expr::Var(v) if v.varattno > 0 && sc.sortop != 0 => {
                        Some((v.varattno as usize - 1, sc.clone()))
                    }
                    _ => None,
                },
            )
            .collect();
        let (Some(keys), true) = (
            keys.clone(),
            op.op == SetOpKind::Union
                && op.all
                && !q.sort_clause.is_empty()
                && self.g.env.is_some(),
        ) else {
            let plan = self.set_op(op)?;
            // a sorted UNION / INTERSECT / EXCEPT returns its rows in its
            // columns' order (union_pathkeys / nonunion_pathkeys): an ORDER
            // BY of a prefix of them needs no Sort
            let prefix = keys.is_some_and(|ks| {
                ks.iter().enumerate().all(|(i, (col, sc))| {
                    *col == i
                        && (op.group_clauses.get(i)).is_some_and(|g| {
                            (g.sortop, g.nulls_first) == (sc.sortop, sc.nulls_first)
                        })
                })
            });
            if prefix
                && !q.sort_clause.is_empty()
                && matches!(
                    &plan,
                    Plan::Unique { .. } | Plan::SetOp { hashed: None, .. }
                )
            {
                self.presorted = true;
            }
            return Ok(plan);
        };
        let by = SetOpOrder {
            keys,
            col_types: op.col_types.clone(),
            col_collations: op.col_collations.clone(),
            appendrel: true,
        };
        let mut both = Vec::new();
        self.union_children(op, Some(&by), &mut both)?;
        both.retain(|c| !is_dummy_plan(&c.0));
        if both.is_empty() {
            return Ok(setop_dummy(op));
        }
        let (children, sorted): (Vec<Plan>, Vec<Option<Plan>>) = both.into_iter().unzip();
        let append = |mut children: Vec<Plan>, merge: Vec<SortKey>| match children.len() {
            1 => children.pop().unwrap(),
            _ => Plan::Append {
                children,
                apprelid: 0,
                relid: 0,
                cols: Vec::new(),
                prune: Vec::new(),
                merge,
                exprs: Vec::new(),
                ordered: false,
                parallel: 0,
                aware: None,
            },
        };
        let plain = append(children, Vec::new());
        let Some(sorted) = sorted.into_iter().collect::<Option<Vec<Plan>>>() else {
            return Ok(plain);
        };
        // add_paths_to_append_rel's all_child_pathkeys: a Merge Append
        // only when some child has a sorted path of its own
        if sorted.iter().all(sorted_on_top) {
            return Ok(plain);
        }
        let merged = append(sorted, by.sort_keys(self.cat)?);
        if self.ordered_cheaper(&plain, std::slice::from_ref(&merged)) > 0 {
            self.presorted = true;
            return Ok(merged);
        }
        Ok(plain)
    }

    /// Which is cheapest as the query's final path under its LIMIT: 0
    /// for `plain` sorted, else 1 + the position among the `ordered`.
    fn ordered_cheaper(&self, plain: &Plan, ordered: &[Plan]) -> usize {
        let q = self.q;
        let finals: Vec<Plan> = std::iter::once(Plan::Sort {
            // (a Sort's cost doesn't depend on its keys)
            keys: Vec::new(),
            exprs: Vec::new(),
            presorted: 0,
            child: Box::new(plain.clone()),
        })
        .chain(ordered.iter().cloned())
        .map(|p| {
            if q.limit_count.is_none() && q.limit_offset.is_none() {
                return p;
            }
            Plan::Limit {
                offset: q.limit_offset.clone(),
                count: q.limit_count.clone(),
                ties: Vec::new(),
                child: Box::new(p),
            }
        })
        .collect();
        self.cheapest_index(&finals, tree_disabled)
    }

    /// A set operation's rows, in its column types.
    fn set_op(&mut self, op: &SetOperationStmt) -> Result<Plan> {
        if op.op == SetOpKind::Union {
            let can_sort = op.group_clauses.iter().all(|c| c.sortop != 0);
            // generate_union_paths: try_sorted
            let try_sorted =
                !op.all && can_sort && !op.group_clauses.is_empty() && self.g.env.is_some();
            let mut both = Vec::new();
            let by = SetOpOrder::of(op);
            self.union_children(op, try_sorted.then_some(&by), &mut both)?;
            // generate_union_paths: empty children add nothing
            both.retain(|c| !is_dummy_plan(&c.0));
            if both.is_empty() {
                return Ok(setop_dummy(op));
            }
            let (mut children, sorted): (Vec<Plan>, Vec<Option<Plan>>) = both.into_iter().unzip();
            let sorted: Option<Vec<Plan>> = sorted.into_iter().collect();
            // (a single-child Append goes in setrefs.c)
            let plan = if children.len() == 1 {
                children.pop().unwrap()
            } else {
                Plan::Append {
                    children,
                    apprelid: 0,
                    relid: 0,
                    cols: Vec::new(),
                    prune: Vec::new(),
                    merge: Vec::new(),
                    exprs: Vec::new(),
                    ordered: false,
                    parallel: 0,
                    aware: None,
                }
            };
            if op.all {
                // a top-level UNION ALL (flatten_simple_union_all): its
                // Gather over a Parallel Append, if cheaper
                if std::ptr::eq(op, self.q.set_operations.as_deref().unwrap_or(op))
                    && simple_union_all(op, op)
                    && let Plan::Append { children, .. } = &plan
                    && let Some(g) = self.union_gather(children, true)
                {
                    let cands = [plan, g];
                    let i = self.cheapest_index(&cands, tree_disabled);
                    return Ok(cands.into_iter().nth(i).unwrap());
                }
                return Ok(plan);
            }
            // generate_union_paths: hashed and sorted, the cheaper; each
            // also over the Gather of the children's partial paths
            // (ponytail: not for a lone child)
            let gpath = match &plan {
                Plan::Append { children, .. } => self.union_gather(children, false),
                _ => None,
            };
            let inputs: Vec<Plan> = std::iter::once(plan).chain(gpath).collect();
            let procs: Option<Vec<(Oid, Oid)>> = op
                .group_clauses
                .iter()
                .zip(&op.col_types)
                .map(|(c, &t)| group_hash_procs(self.cat, c.eqop, t))
                .collect();
            let mut cands = Vec::new();
            if let Some(procs) = procs
                && (!can_sort || self.g.env.is_some())
            {
                let group = (0..op.group_clauses.len())
                    .map(|col| SortKey {
                        col,
                        cmp_proc: 0,
                        opfamily: None,
                        reverse: false,
                        nulls_first: false,
                        collation: op.col_collations.get(col).copied(),
                    })
                    .collect::<Vec<_>>();
                for p in &inputs {
                    cands.push(self.hashed_distinct(p.clone(), group.clone(), procs.clone()));
                }
            }
            if can_sort || cands.is_empty() {
                let keys = self.set_op_keys(op)?;
                for (i, plan) in inputs.into_iter().enumerate() {
                    // no columns: no Sort (generate_union_paths)
                    let child = if keys.is_empty() {
                        plan
                    } else {
                        Plan::Sort {
                            keys: keys.clone(),
                            exprs: Vec::new(),
                            presorted: 0,
                            child: Box::new(plan),
                        }
                    };
                    cands.insert(
                        i,
                        Plan::Unique {
                            keys: keys.clone(),
                            child: Box::new(child),
                        },
                    );
                }
            }
            // ... and a Merge Append of the children's sorted plans, made
            // unique
            if try_sorted && let Some(sorted) = sorted {
                let keys = self.set_op_keys(op)?;
                let merged = match <[Plan; 1]>::try_from(sorted) {
                    Ok([one]) => one,
                    Err(sorted) => Plan::Append {
                        children: sorted,
                        apprelid: 0,
                        relid: 0,
                        cols: Vec::new(),
                        prune: Vec::new(),
                        merge: keys.clone(),
                        exprs: Vec::new(),
                        ordered: false,
                        parallel: 0,
                        aware: None,
                    },
                };
                cands.push(Plan::Unique {
                    keys,
                    child: Box::new(merged),
                });
            }
            return Ok(if cands.len() == 1 {
                cands.pop().unwrap()
            } else {
                self.cheapest_plan_by(cands, tree_disabled)
            });
        }
        // generate_nonunion_paths
        let can_sort = op.group_clauses.iter().all(|c| c.sortop != 0);
        let procs: Option<Vec<(Oid, Oid)>> = op
            .group_clauses
            .iter()
            .zip(&op.col_types)
            .map(|(c, &t)| group_hash_procs(self.cat, c.eqop, t))
            .collect();
        let keys = if can_sort || procs.is_none() {
            self.set_op_keys(op)?
        } else {
            (0..op.group_clauses.len())
                .map(|col| SortKey {
                    col,
                    cmp_proc: 0,
                    opfamily: None,
                    reverse: false,
                    nulls_first: false,
                    collation: op.col_collations.get(col).copied(),
                })
                .collect()
        };
        let mut left = self.set_op_child(&op.larg, &op.larg_tlist)?;
        let mut right = self.set_op_child(&op.rarg, &op.rarg_tlist)?;
        // build_setop_child_paths: the inputs' cheapest sorted plans
        let (mut sleft, mut sright) = (None, None);
        if can_sort && self.g.env.is_some() && !op.group_clauses.is_empty() {
            let by = SetOpOrder::of(op);
            sleft = self.sorted_set_op_child(&op.larg, &op.larg_tlist, &by, &left)?;
            sright = self.sorted_set_op_child(&op.rarg, &op.rarg_tlist, &by, &right)?;
        }
        // generate_nonunion_paths: an empty left input (or either input
        // of an INTERSECT) empties it; EXCEPT ALL of an empty right input
        // is the left one
        let (ldummy, rdummy) = (is_dummy_plan(&left), is_dummy_plan(&right));
        if ldummy || (rdummy && op.op == SetOpKind::Intersect) {
            return Ok(setop_dummy(op));
        }
        if rdummy && op.all {
            return Ok(left);
        }
        let mut cands = Vec::new();
        if let Some(est) = self.estimator() {
            let el = est.est(&left, LVL);
            let er = est.est(&right, LVL);
            let mut gl = est.setop_groups(&left, el.rows);
            let gr = est.setop_groups(&right, er.rows);
            // INTERSECT puts the input with fewer groups first
            if op.op == SetOpKind::Intersect && gl > gr {
                std::mem::swap(&mut left, &mut right);
                std::mem::swap(&mut sleft, &mut sright);
                gl = gr;
            }
            if let Some(procs) = procs {
                // BuildTupleHashTable for numGroups entries with a
                // SetOpStatePerGroupData each
                let cap = est.cp.hash_mem() as usize / 32;
                let nbuckets = if gl >= u32::MAX as f64 {
                    u32::MAX
                } else {
                    gl.max(1.0) as u32
                };
                cands.push(Plan::SetOp {
                    op: op.op,
                    all: op.all,
                    keys: keys.clone(),
                    hashed: Some(AggHash {
                        procs,
                        nbuckets: nbuckets.min(cap.min(u32::MAX as usize) as u32),
                        partitions: 0,
                        groups: 0.0,
                        entry: 0,
                    }),
                    left: Box::new(left.clone()),
                    right: Box::new(right.clone()),
                });
            }
        } else if !can_sort && let Some(procs) = procs {
            // ponytail: without costs, the default group estimate.
            cands.push(Plan::SetOp {
                op: op.op,
                all: op.all,
                keys: keys.clone(),
                hashed: Some(AggHash {
                    procs,
                    nbuckets: 200,
                    partitions: 0,
                    groups: 0.0,
                    entry: 0,
                }),
                left: Box::new(left.clone()),
                right: Box::new(right.clone()),
            });
        }
        if can_sort {
            let sorted = |child: Plan, s: Option<Plan>| {
                // empty pathkeys: any input is sorted
                if keys.is_empty() {
                    return Box::new(child);
                }
                Box::new(s.unwrap_or_else(|| Plan::Sort {
                    keys: keys.clone(),
                    exprs: Vec::new(),
                    presorted: 0,
                    child: Box::new(child),
                }))
            };
            cands.insert(
                0,
                Plan::SetOp {
                    op: op.op,
                    all: op.all,
                    keys: keys.clone(),
                    hashed: None,
                    left: sorted(left, sleft),
                    right: sorted(right, sright),
                },
            );
        }
        Ok(if cands.len() == 1 {
            cands.pop().unwrap()
        } else {
            self.cheapest_plan_by(cands, tree_disabled)
        })
    }

    /// A recursive WITH item's UNION (`generate_recursion_path`).
    fn recursive_union(&mut self, op: &SetOperationStmt, wt: usize) -> Result<Plan> {
        let distinct = if op.all {
            None
        } else {
            for &t in &op.col_types {
                if self.cat.default_opclass(t, HASH_AM_OID)?.is_none() {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "could not implement recursive UNION"
                    )
                    .detail("All column datatypes must be hashable.", vec![]));
                }
            }
            Some(op.col_types.clone())
        };
        let nonrec = Box::new(self.set_op_child(&op.larg, &op.larg_tlist)?);
        // the recursive term is planned against the working table's size
        if let Some(est) = self.estimator() {
            let rows = est.est(&nonrec, LVL).rows * 10.0;
            for (_, c) in self.g.cte_levels.iter_mut().flatten() {
                if let CtePlan::Scan {
                    wt: Some(w),
                    wt_rows,
                    ..
                } = c
                    && *w == wt
                {
                    *wt_rows = rows;
                }
            }
        }
        let start = self.g.ctes.len();
        let rec = Box::new(self.set_op_child(&op.rarg, &op.rarg_tlist)?);
        Ok(Plan::RecursiveUnion {
            wt,
            nonrec,
            rec,
            rec_ctes: start..self.g.ctes.len(),
            distinct,
        })
    }
}

/// The distinct window function calls in `e`, depth first.
fn window_funcs(e: &Expr, out: &mut Vec<WindowFunc>) {
    if let Expr::WindowFunc(w) = e {
        if !out.contains(w) {
            out.push((**w).clone());
        }
        return;
    }
    for c in e.children() {
        window_funcs(c, out);
    }
}

/// Window function calls in `e` become their `WindowAgg` result columns.
fn replace_window_funcs(e: &mut Expr, funcs: &[WindowFunc]) {
    if let Expr::WindowFunc(w) = e {
        let i = funcs
            .iter()
            .position(|f| f == &**w)
            .expect("window function");
        *e = crate::analyze::var(WINDOW_VARNO, i as i16 + 1, w.wintype, -1, w.wincollid);
        return;
    }
    for c in e.children_mut() {
        replace_window_funcs(c, funcs);
    }
}

/// `optimize_window_clauses`: a window whose functions all say (through
/// their support functions) that the frame doesn't matter to them runs
/// as ROWS UNBOUNDED PRECEDING; if that makes it equal to another window,
/// its functions move there (`funcs`' winrefs change).
fn optimize_window_clauses(
    cat: &CatalogSnapshot,
    clauses: &[WindowClause],
    funcs: &mut [WindowFunc],
) -> Vec<WindowClause> {
    use parser::ast::{
        FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_NONDEFAULT, FRAMEOPTION_ROWS,
        FRAMEOPTION_START_UNBOUNDED_PRECEDING,
    };
    // What window_row_number_support and its siblings answer.
    const ROWS_TO_CURRENT: i32 = FRAMEOPTION_NONDEFAULT
        | FRAMEOPTION_ROWS
        | FRAMEOPTION_START_UNBOUNDED_PRECEDING
        | FRAMEOPTION_END_CURRENT_ROW;
    let mut clauses = clauses.to_vec();
    for i in 0..clauses.len() {
        let wr = clauses[i].winref;
        let mine: Vec<usize> = (0..funcs.len())
            .filter(|&f| funcs[f].winref == wr)
            .collect();
        let optimizable = !mine.is_empty()
            && mine.iter().all(|&f| {
                let support = cat.proc(funcs[f].winfnoid).map_or(0, |p| p.prosupport);
                let s = support::internal(cat, support);
                s.starts_with("window_") && s.ends_with("_support")
            });
        if !optimizable || clauses[i].frame_options == ROWS_TO_CURRENT {
            continue;
        }
        clauses[i].frame_options = ROWS_TO_CURRENT;
        let wc = &clauses[i];
        let dup = clauses.iter().enumerate().find(|(j, x)| {
            *j != i
                && x.partition_clause == wc.partition_clause
                && x.order_clause == wc.order_clause
                && x.frame_options == wc.frame_options
                && x.start_offset == wc.start_offset
                && x.end_offset == wc.end_offset
        });
        if let Some((_, x)) = dup {
            let to = x.winref;
            for f in mine {
                funcs[f].winref = to;
            }
        }
    }
    clauses
}

/// `common_prefix_cmp` (planner.c): windows needing the same sort end up
/// next to each other, a stronger sort before a weaker prefix of it.
/// A window some function uses, with its sort clauses.
type ActiveWindow = (WindowClause, Vec<SortGroupClause>);

/// `select_active_windows`: the window functions of `tlist` (as written,
/// and with frames optimized) and the windows they use, each with its sort clauses
/// (PARTITION BY, then the ORDER BY ones not in it), in the order their
/// sorts are done.
fn active_windows(
    cat: &CatalogSnapshot,
    q: &Query,
    tlist: &[Expr],
) -> (Vec<WindowFunc>, Vec<WindowFunc>, Vec<ActiveWindow>) {
    let mut funcs = Vec::new();
    for e in tlist {
        window_funcs(e, &mut funcs);
    }
    let mut wfuncs = funcs.clone();
    let clauses = optimize_window_clauses(cat, &q.window_clause, &mut wfuncs);
    let mut active: Vec<ActiveWindow> = clauses
        .into_iter()
        .filter(|w| wfuncs.iter().any(|f| f.winref == w.winref))
        .map(|w| {
            let mut u: Vec<SortGroupClause> = w.partition_clause.clone();
            for o in &w.order_clause {
                if !u.contains(o) {
                    u.push(o.clone());
                }
            }
            (w, u)
        })
        .collect();
    // pg's qsort is an insertion sort at these sizes: stable.
    active.sort_by(|a, b| common_prefix_cmp(&a.1, &b.1));
    (funcs, wfuncs, active)
}

/// Whether a WHERE conjunct `a = b` (or `b = a`) by an equality of the
/// btree family of `sortop` puts `a` and `b` in one equivalence class.
fn equated(cat: &CatalogSnapshot, quals: &[Expr], a: &Expr, b: &Expr, sortop: Oid) -> bool {
    let Some((fam, _, _)) = crate::analyze::ordering_op_properties(cat, sortop) else {
        return false;
    };
    let (a, b) = (cost::strip(a), cost::strip(b));
    quals.iter().any(|q| {
        matches!(q, Expr::Op(o) if o.kind == OpKind::Op && o.args.len() == 2
            && ((cost::strip(&o.args[0]) == a && cost::strip(&o.args[1]) == b)
                || (cost::strip(&o.args[0]) == b && cost::strip(&o.args[1]) == a))
            && cat.amops_of(o.opno).any(|m| m.amopfamily == fam && m.amopstrategy == 3))
    })
}

fn common_prefix_cmp(a: &[SortGroupClause], b: &[SortGroupClause]) -> std::cmp::Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = y
            .tle_sort_group_ref
            .cmp(&x.tle_sort_group_ref)
            .then(y.sortop.cmp(&x.sortop))
            .then(y.nulls_first.cmp(&x.nulls_first));
        if o.is_ne() {
            return o;
        }
    }
    b.len().cmp(&a.len())
}

impl Planner<'_, '_> {
    /// Window functions (`create_window_paths`): under the projection
    /// `plan`, a `Result` computing the windows' PARTITION BY / ORDER BY
    /// values (once, as `WINKEY_VARNO` columns) and the columns the rest
    /// needs, then per active window in `select_active_windows` order a
    /// `Sort` and a `WindowAgg`. The projection reads their results; its
    /// qual (WHERE or HAVING) moves down to that first `Result`.
    fn windows(
        &self,
        plan: Plan,
        input: Vec<SortGroupClause>,
    ) -> Result<(Plan, Vec<SortGroupClause>)> {
        let Plan::Result {
            mut tlist,
            qual,
            child,
        } = plan
        else {
            unreachable!()
        };
        let (q, cat) = (self.q, self.cat);
        let (funcs, wfuncs, active) = active_windows(cat, q, &tlist);
        // name_active_windows: made-up names for EXPLAIN.
        let mut names: Vec<String> = Vec::new();
        let mut next = 1;
        for (w, _) in &active {
            let name = match &w.name {
                Some(n) => n.clone(),
                None => loop {
                    let n = format!("w{next}");
                    next += 1;
                    if !active
                        .iter()
                        .any(|(x, _)| x.name.as_deref() == Some(n.as_str()))
                    {
                        break n;
                    }
                },
            };
            names.push(name);
        }
        for (w, _) in &active {
            for (l, what, detail) in [
                (
                    &w.partition_clause,
                    "could not implement window PARTITION BY",
                    "Window partitioning columns must be of sortable datatypes.",
                ),
                (
                    &w.order_clause,
                    "could not implement window ORDER BY",
                    "Window ordering columns must be of sortable datatypes.",
                ),
            ] {
                if l.iter().any(|sc| sc.sortop == 0) {
                    let e = errors::PgError::new(
                        errors::Severity::Error,
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        what,
                        vec![],
                    );
                    return Err(e.detail(detail, vec![]));
                }
            }
        }
        // The key columns: target entries some active window sorts on.
        let mut keys: Vec<usize> = Vec::new();
        for (w, _) in &active {
            for sc in w.partition_clause.iter().chain(&w.order_clause) {
                let i = sort_group_col(&q.target_list, sc);
                if !keys.contains(&i) {
                    keys.push(i);
                }
            }
        }
        // make_window_input_target: the GROUP BY items aren't flattened
        // either; in the final target list's order
        for sc in &q.group_clause {
            let i = sort_group_col(&q.target_list, sc);
            if !keys.contains(&i) {
                keys.push(i);
            }
        }
        keys.sort_unstable();
        let mut input_tlist: Vec<Expr> = keys.iter().map(|&i| tlist[i].clone()).collect();
        let mut layout: Vec<(usize, i16)> =
            (1..=keys.len()).map(|a| (WINKEY_VARNO, a as i16)).collect();
        for (j, &i) in keys.iter().enumerate() {
            let e = &tlist[i];
            // A plain column key is also the column other references read
            // (add_column_to_pathtarget doesn't add it twice).
            if let Expr::Var(v) = e
                && v.varno != WINKEY_VARNO
                && !layout.contains(&(v.varno, v.varattno))
            {
                layout[j] = (v.varno, v.varattno);
                continue;
            }
            tlist[i] = crate::analyze::var(
                WINKEY_VARNO,
                j as i16 + 1,
                e.typ(),
                e.typmod(),
                e.collation(),
            );
        }
        for e in &tlist {
            for v in e.vars() {
                if v.varno != WINKEY_VARNO && !layout.contains(&(v.varno, v.varattno)) {
                    layout.push((v.varno, v.varattno));
                    input_tlist.push(Expr::Var(v.clone()));
                }
            }
        }
        let mut plan = Plan::Result {
            tlist: input_tlist,
            qual,
            child,
        };
        mark_projecting_scan(&mut plan, false);
        let nactive = active.len();
        let mut top_qual = Vec::new();
        // make_pathkeys_for_window: constant keys and keys a WHERE clause equates to a
        // constant or to an earlier key are redundant (PARTITION BY drops
        // them; ORDER BY keeps them for peers and RANGE offsets, the sort
        // doesn't need them).
        let mut where_quals = Vec::new();
        // (grouping sets null columns WHERE compared: not equivalent above)
        if let Some(w) = &q.jointree.quals
            && q.grouping_sets.is_empty()
        {
            conjuncts(w.clone(), &mut where_quals);
        }
        let redundant = |sc: &SortGroupClause, before: &[SortGroupClause]| {
            let e = &q.target_list[sort_group_col(&q.target_list, sc)].expr;
            const_sort_key(cat, q, sc)
                || indxpath::sort_pathkeys(
                    cat,
                    &q.target_list,
                    std::slice::from_ref(sc),
                    &where_quals,
                )
                .is_some_and(|k| k.is_empty())
                || before.iter().any(|b| {
                    let be = &q.target_list[sort_group_col(&q.target_list, b)].expr;
                    b.tle_sort_group_ref == sc.tle_sort_group_ref
                        || equated(cat, &where_quals, e, be, sc.sortop)
                })
        };
        // The order the rows come in (`path->pathkeys`).
        let mut cur: Vec<SortGroupClause> = Vec::new();
        for (k, ((mut w, _), name)) in active.into_iter().zip(names).enumerate() {
            let col = |sc: &SortGroupClause| {
                let i = sort_group_col(&q.target_list, sc);
                keys.iter().position(|&k| k == i).expect("window key")
            };
            let sk = |l: &mut dyn Iterator<Item = &SortGroupClause>| {
                l.map(|sc| {
                    let e = &q.target_list[sort_group_col(&q.target_list, sc)].expr;
                    sort_key(cat, sc, col(sc), Some(e.collation()))
                })
                .collect::<Result<Vec<_>>>()
            };
            let mut part: Vec<SortGroupClause> = Vec::new();
            for sc in &w.partition_clause {
                if !redundant(sc, &part) {
                    part.push(sc.clone());
                }
            }
            w.partition_clause = part.clone();
            let mut pathkeys = part;
            for sc in &w.order_clause {
                if !redundant(sc, &pathkeys) {
                    pathkeys.push(sc.clone());
                }
            }
            // the first window's input may come sorted (the scan's order)
            if k == 0 {
                // the rows of the scan (or grouping) come sorted already
                cur = input.clone();
                if self.presorted
                    && common_prefix(&want_of(&pathkeys), &want_of(&cur)) < pathkeys.len()
                {
                    cur = pathkeys.clone();
                }
            }
            // pathkeys_count_contained_in; with presorted keys an
            // incremental sort (create_one_window_path)
            let n = common_prefix(&want_of(&pathkeys), &want_of(&cur));
            if n < pathkeys.len() {
                plan = Plan::Sort {
                    keys: sk(&mut pathkeys.iter())?,
                    exprs: Vec::new(),
                    presorted: if self.incremental_sort() { n } else { 0 },
                    child: Box::new(plan),
                };
                cur = pathkeys;
            }
            let (ids, mine): (Vec<i16>, Vec<WindowFunc>) = wfuncs
                .iter()
                .enumerate()
                .filter(|(_, f)| f.winref == w.winref)
                .map(|(i, f)| (i as i16 + 1, f.clone()))
                .unzip();
            // The WindowFuncRunConditions of its functions as OpExprs
            // (create_one_window_path).
            let top = k == nactive - 1;
            let mut run_condition = Vec::new();
            for &id in &ids {
                let f = &funcs[id as usize - 1];
                for (resno, rc) in &self.run_conds {
                    let tle = crate::plan::cost::strip(&q.target_list[*resno - 1].expr);
                    if !matches!(tle, Expr::WindowFunc(x) if **x == *f) {
                        continue;
                    }
                    let wf = crate::analyze::var(WINDOW_VARNO, id, f.wintype, -1, f.wincollid);
                    let args = if rc.wfunc_left {
                        vec![wf, rc.arg.clone()]
                    } else {
                        vec![rc.arg.clone(), wf]
                    };
                    let e = Expr::Op(OpExpr {
                        kind: OpKind::Op,
                        opno: rc.opno,
                        opfuncid: cat.oper(rc.opno).map_or(0, |o| o.oprcode),
                        opresulttype: types::typoid::BOOL,
                        opretset: false,
                        opcollid: 0,
                        inputcollid: rc.inputcollid,
                        args,
                        location: Loc(-1),
                    });
                    if !top {
                        top_qual.push(e.clone());
                    }
                    run_condition.push(e);
                }
            }
            plan = Plan::WindowAgg {
                funcs: mine,
                ids: ids.clone(),
                partition: sk(&mut w.partition_clause.iter())?,
                order: sk(&mut w.order_clause.iter())?,
                clause: Box::new(WindowClause {
                    name: Some(name),
                    ..w.clone()
                }),
                layout: layout.clone(),
                run_condition,
                qual: if top {
                    std::mem::take(&mut top_qual)
                } else {
                    Vec::new()
                },
                top,
                child: Box::new(plan),
            };
            layout.extend(ids.iter().map(|&i| (WINDOW_VARNO, i)));
        }
        for e in &mut tlist {
            replace_window_funcs(e, &funcs);
        }
        let plan = Plan::Result {
            tlist,
            qual: Vec::new(),
            child: Some(Box::new(plan)),
        };
        Ok((plan, cur))
    }
}

/// An RTE that inheritance expansion turns into an Append of its members
/// (`PlanRowMark.isParent`).
/// The whole-row Var of a relation that isn't a table (`ROW_MARK_COPY`,
/// planner.c select_rowmark_type): a WITH query stock doesn't inline, a
/// subquery it doesn't pull up, VALUES, functions, JSON_TABLE, a
/// transition table. EvalPlanQual's scan of it returns the stored row.
/// The whole-row junk of foreign table `relid` (`rti`), a `ROW_MARK_COPY`
/// mark (`makeWholeRowVar`).
pub(super) fn foreign_copy_mark(cat: &CatalogSnapshot, relid: Oid, rti: usize) -> Expr {
    Expr::Row(RowExpr {
        args: (cat.columns(relid).iter())
            .map(|a| match a.attisdropped {
                true => crate::analyze::null_const(types::typoid::INT4),
                false => {
                    crate::analyze::var(rti, a.attnum, a.atttypid, a.atttypmod, a.attcollation)
                }
            })
            .collect(),
        row_typeid: cat.rel(relid).map_or(0, |r| r.reltype),
        row_format: parser::ast::CoercionForm::ImplicitCast,
        colnames: Vec::new(),
        wholerow: Syn(rti, 0, 0),
        location: Loc(-1),
    })
}

/// The named composite type and its table a function entry's row is
/// (one function returning one, no ORDINALITY, as many columns).
pub(super) fn function_rowtype(cat: &CatalogSnapshot, rte: &RangeTblEntry) -> Option<(Oid, Oid)> {
    if let RteKind::Function {
        functions,
        ordinality: false,
    } = &rte.kind
        && let [f] = &functions[..]
        && let t = cat.base_type(f.funcexpr.typ())
        && let Some(relid) = cat.typ(t).map(|t| t.typrelid).filter(|&r| r != 0)
        && cat.columns(relid).len() == f.colcount
    {
        return Some((t, relid));
    }
    None
}

fn copy_mark(cat: &CatalogSnapshot, q: &Query, r: usize) -> Option<Expr> {
    let rte = q.rte(r);
    // a function returning a named composite: the row as that type,
    // stamped with its version now, which EvalPlanQual's scan checks
    // (execMain.c EvalPlanQualFetchRowMark, ExecStoreHeapTupleDatum)
    if let Some((t, relid)) = function_rowtype(cat, rte) {
        let cols = cat.columns(relid);
        return Some(Expr::Row(RowExpr {
            args: (cols.iter().enumerate())
                .map(|(i, a)| {
                    if a.attisdropped {
                        crate::analyze::null_const(types::typoid::INT4)
                    } else {
                        crate::analyze::var(
                            r,
                            i as i16 + 1,
                            a.atttypid,
                            a.atttypmod,
                            a.attcollation,
                        )
                    }
                })
                .collect(),
            row_typeid: t,
            row_format: parser::ast::CoercionForm::ImplicitCast,
            colnames: Vec::new(),
            wholerow: Syn(r, 0, 0),
            location: Loc(-1),
        }));
    }
    // (type, typmod, collation) of each column; None: a dropped one
    let cols: Vec<Option<(Oid, i32, Oid)>> = match &rte.kind {
        // (one without FROM stock pulls up into a Result, unmarked; ours
        // computes the same row again)
        RteKind::Subquery(sq)
            if sq.jointree.fromlist.is_empty() && sublinks::is_simple(cat, sq) =>
        {
            return None;
        }
        RteKind::Subquery(sq) => (sq.target_list.iter())
            .filter(|t| !t.resjunk)
            .map(|t| Some((t.expr.typ(), t.expr.typmod(), t.expr.collation())))
            .collect(),
        RteKind::Cte {
            ctename,
            levelsup: 0,
            self_reference: false,
        } => {
            let c = q.cte_list.iter().find(|c| &c.ctename == ctename)?;
            if cte_inlinable(cat, c) {
                return None;
            }
            (c.coltypes.iter().zip(&c.coltypmods).zip(&c.colcollations))
                .map(|((&t, &m), &k)| Some((t, m, k)))
                .collect()
        }
        RteKind::Values {
            lists,
            coltypes,
            coltypmods,
        } => (coltypes.iter().zip(coltypmods).zip(&lists[0]))
            .map(|((&t, &m), e)| Some((t, m, e.collation())))
            .collect(),
        RteKind::Enr {
            coltypes,
            coltypmods,
            ..
        } => (coltypes.iter().zip(coltypmods))
            .map(|(&t, &m)| Some((t, m, cat.typ(t).map_or(0, |t| t.typcollation))))
            .collect(),
        RteKind::TableFunc(tf) => (tf
            .coltypes
            .iter()
            .zip(&tf.coltypmods)
            .zip(&tf.colcollations))
        .map(|((&t, &m), &k)| Some((t, m, k)))
        .collect(),
        RteKind::Function {
            functions,
            ordinality,
        } => {
            let mut cols = Vec::new();
            for f in functions {
                let c = function_columns(cat, f)?;
                if c.len() != f.colcount {
                    return None;
                }
                cols.extend(c);
            }
            if *ordinality {
                cols.push(Some((types::typoid::INT8, -1, 0)));
            }
            cols
        }
        _ => return None,
    };
    Some(Expr::Row(RowExpr {
        args: (cols.iter().enumerate())
            .map(|(i, c)| match *c {
                Some((t, m, k)) => crate::analyze::var(r, i as i16 + 1, t, m, k),
                None => crate::analyze::null_const(types::typoid::INT4),
            })
            .collect(),
        row_typeid: catalog::pseudo::RECORD,
        row_format: parser::ast::CoercionForm::ImplicitCast,
        colnames: rte.eref.colnames.to_vec(),
        wholerow: Syn(r, 0, 0),
        location: Loc(-1),
    }))
}

/// A FROM function's result columns (funcapi.c get_expr_result_type):
/// `None` where it can't tell (polymorphic OUT parameters).
fn function_columns(
    cat: &CatalogSnapshot,
    f: &RangeTblFunction,
) -> Option<Vec<Option<(Oid, i32, Oid)>>> {
    let coll = |t: Oid| cat.typ(t).map_or(0, |t| t.typcollation);
    if !f.coldefs.is_empty() {
        return Some(
            f.coldefs
                .iter()
                .map(|c| Some((c.1, c.2, coll(c.1))))
                .collect(),
        );
    }
    let e = &f.funcexpr;
    let t = cat.base_type(e.typ());
    if let Some(relid) = cat.typ(t).map(|t| t.typrelid).filter(|&r| r != 0) {
        return Some(
            (cat.columns(relid).iter())
                .map(|a| (!a.attisdropped).then_some((a.atttypid, a.atttypmod, a.attcollation)))
                .collect(),
        );
    }
    if t != catalog::pseudo::RECORD {
        return Some(vec![Some((e.typ(), e.typmod(), e.collation()))]);
    }
    let Expr::Func(fe) = e else { return None };
    let cols = crate::exec::sqlfunc::result_columns(cat, cat.proc(fe.funcid)?, t)?;
    (cols.iter())
        .map(|c| match *c {
            Some((t, m)) if !crate::analyze::is_polymorphic(t) => Some(Some((t, m, coll(t)))),
            _ => None,
        })
        .collect()
}

/// The relations of `q`'s level a table whole-row ROW of the level reads.
fn whole_row_tables(q: &Query) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    let mut f = |e: &Expr, d: u32| {
        if let Expr::Row(r) = e
            && let Some(v) = r.table_whole_row()
            && v.varlevelsup == d
        {
            out.insert(v.varno);
        }
        true
    };
    q.for_each_expr(|e| {
        walk_expr(e, 0, &mut f);
    });
    for p in &q.placeholders {
        walk_expr(&p.expr, 0, &mut f);
    }
    out
}

pub(super) fn is_inh_parent(cat: &CatalogSnapshot, k: &RteKind) -> bool {
    matches!(*k, RteKind::Relation { relkind, relid, inh: true, .. }
        if relkind == b'p' || cat.rel(relid).is_some_and(|c| c.relhassubclass))
}

/// Adds `pr` to the run-time pruning of each Append of parent `rti` in
/// `p` (through a Gather), each child's partition found from the member
/// table of `members` it scans (0: none, the child stays).
fn attach_prune(p: &mut Plan, rti: usize, members: &[InhChild], pr: &AppendPrune) {
    fn member(p: &Plan, members: &[InhChild]) -> Option<Oid> {
        let r = match p {
            Plan::SeqScan { scanrelid, .. }
            | Plan::IndexScan { scanrelid, .. }
            | Plan::BitmapHeapScan { scanrelid, .. }
            | Plan::TidScan { scanrelid, .. } => *scanrelid,
            _ => {
                return crate::explain::plan_children(p)
                    .into_iter()
                    .find_map(|c| member(c, members));
            }
        };
        members.iter().find(|c| c.rti == r).map(|c| c.relid)
    }
    // (a sub-partitioned partition's Merge Append prunes its own leaves)
    fn push(
        children: &mut [Plan],
        prune: &mut Vec<AppendPrune>,
        members: &[InhChild],
        pr: &AppendPrune,
    ) {
        let parts: Vec<Oid> = (children.iter())
            .map(|c| match c {
                Plan::Append { .. } => 0,
                c => member(c, members).unwrap_or(0),
            })
            .collect();
        if parts.iter().any(|&o| o != 0) {
            prune.push(AppendPrune {
                parts,
                ..pr.clone()
            });
        }
        for c in children {
            if let Plan::Append {
                children, prune, ..
            } = c
            {
                push(children, prune, members, pr);
            }
        }
    }
    match p {
        Plan::Append {
            apprelid,
            children,
            prune,
            ..
        } if *apprelid == rti && !prune.iter().any(|g| g.rti == pr.rti) => {
            push(children, prune, members, pr);
        }
        Plan::Gather { child, .. } => attach_prune(child, rti, members, pr),
        _ => {}
    }
}

/// A SELECT's output typmods where the planner's differ from the parser's
/// (a set operation's columns); empty otherwise.
pub(crate) fn query_plan_typmods(q: &Query) -> Vec<i32> {
    match (&q.set_operations, q.command_type) {
        (Some(op), CmdType::Select) => setop_plan_typmods(op, &q.rtable),
        _ => Vec::new(),
    }
}

/// The typmods of a set operation's planned output columns: a UNION's
/// (`generate_append_tlist`) are those its inputs agree on, else -1; the
/// others' (`generate_setop_tlist`) are the left input's.
pub(crate) fn setop_plan_typmods(op: &SetOperationStmt, rtable: &[RangeTblEntry]) -> Vec<i32> {
    let child = |c: &SetOpChild, tl: &[Expr]| -> Vec<i32> {
        match c {
            SetOpChild::Leaf(rti) => {
                let mut tm: Vec<i32> = tl.iter().map(Expr::typmod).collect();
                // a leaf that is itself a set operation (it has an ORDER BY
                // or LIMIT) is planned with the planner's typmods
                if let RteKind::Subquery(sq) = &rtable[rti - 1].kind
                    && let Some(o) = &sq.set_operations
                {
                    let inner = setop_plan_typmods(o, &sq.rtable);
                    for (i, t) in tm.iter_mut().enumerate() {
                        if inner.get(i).is_some() && o.col_types.get(i) == op.col_types.get(i) {
                            *t = inner[i];
                        }
                    }
                }
                tm
            }
            SetOpChild::Op(o) => {
                let tm = setop_plan_typmods(o, rtable);
                (0..tm.len())
                    .map(|i| {
                        if o.col_types[i] == op.col_types[i] {
                            tm[i]
                        } else {
                            -1
                        }
                    })
                    .collect()
            }
        }
    };
    let l = child(&op.larg, &op.larg_tlist);
    if op.op != SetOpKind::Union {
        return l;
    }
    let r = child(&op.rarg, &op.rarg_tlist);
    l.iter()
        .zip(r)
        .map(|(&a, b)| if a == b { a } else { -1 })
        .collect()
}

impl Planner<'_, '_> {
    /// What the planner hooks leave base relation `rti` of this level
    /// (`build_simple_rel_hook`); `inh`: whether it is expanded as an
    /// inheritance parent, if known.
    fn rel_strategy(&self, rti: usize, inh: Option<bool>) -> Option<ext::hooks::RelStrategy> {
        let env = self.g.env.filter(|e| !e.planner_hooks.is_empty())?;
        let mut level =
            crate::modules::planning_level(self.cat, self.q, self.g.plan_name(), &self.inh);
        Some(crate::modules::rel_strategy(
            &env.planner_hooks,
            &mut level,
            rti,
            inh,
        ))
    }

    /// The Gather bits the planner hooks clear for base relation `rti` of
    /// this level, and whether its partial paths go. `plain`: no
    /// inheritance parent.
    pub(super) fn gather_advice(&self, rti: usize, plain: bool) -> (u64, bool) {
        use ext::hooks::pgs;
        let Some(st) = self.rel_strategy(rti, Some(!plain)) else {
            return (0, false);
        };
        let gather = pgs::GATHER | pgs::GATHER_MERGE | pgs::CONSIDER_NONPARTIAL;
        (!st.pgs_mask & gather, st.discard_partial_paths)
    }

    /// The scan strategies the planner hooks leave base relation `rti`
    /// (`None`: all).
    pub(super) fn scan_advice(&self, rti: usize, _relid: Oid) -> Option<indxpath::ScanAdvice> {
        use ext::hooks::pgs;
        let st = self.rel_strategy(rti, None)?;
        let mask = st.pgs_mask & pgs::SCAN_ANY;
        (mask != pgs::SCAN_ANY || !st.disabled_indexes.is_empty()).then_some(indxpath::ScanAdvice {
            mask,
            disabled_indexes: st.disabled_indexes,
        })
    }
}
