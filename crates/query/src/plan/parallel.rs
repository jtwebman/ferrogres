//! Parallel query planning: function parallel safety (clauses.c
//! `max_parallel_hazard`), which relations a partial path may scan
//! (allpaths.c `set_rel_consider_parallel`) and with how many workers
//! (`compute_parallel_worker`).
//!
//! ponytail: the executor runs a Gather's child in the leader only (a
//! partial scan there returns every row); real worker threads later.

use super::indxpath::Env;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use storage::Oid;

pub(crate) const SAFE: u8 = b's';
pub(crate) const RESTRICTED: u8 = b'r';
pub(crate) const UNSAFE: u8 = b'u';

fn rank(h: u8) -> u8 {
    match h {
        SAFE => 0,
        RESTRICTED => 1,
        _ => 2,
    }
}

fn func_parallel(cat: &CatalogSnapshot, f: Oid) -> u8 {
    cat.proc(f).map_or(SAFE, |p| p.proparallel)
}

/// `max_parallel_hazard_walker` over `e` (sublinks' queries included):
/// the worst of its functions' `proparallel` and its other constructs.
pub(crate) fn hazard(cat: &CatalogSnapshot, e: &Expr) -> u8 {
    hazard_in(cat, e, &[])
}

/// [`hazard`] where the Params `set` are set below the Gather (a nested
/// loop's, `safe_param_ids`).
fn hazard_in(cat: &CatalogSnapshot, e: &Expr, set: &[usize]) -> u8 {
    let mut max = SAFE;
    // an uncorrelated SubPlan's output Params, safe in its test
    // expression (`safe_param_ids`)
    let mut safe_params = set.to_vec();
    walk_expr(e, 0, &mut |e, _| {
        if let Expr::SubPlan(sp) = e
            && sp.par_params.is_empty()
        {
            safe_params.extend(sp.param_ids.iter().copied());
        }
        true
    });
    walk_expr(e, 0, &mut |e, _| {
        let h = match e {
            Expr::Func(f) => func_parallel(cat, f.funcid),
            Expr::Op(o) => func_parallel(cat, o.opfuncid),
            Expr::ScalarArrayOp(o) => func_parallel(cat, o.opfuncid),
            Expr::Aggref(a) => func_parallel(cat, a.aggfnoid),
            Expr::WindowFunc(w) => rank_max(func_parallel(cat, w.winfnoid), RESTRICTED),
            Expr::NextValue(_) => UNSAFE,
            // an InitPlan's value (the leader computes it), an uncorrelated
            // (hashed) subplan the workers can run
            Expr::SubPlan(sp)
                if sp.par_params.is_empty()
                    && (crate::explain::is_init_plan(sp) || plan_safe(cat, &sp.plan)) =>
            {
                SAFE
            }
            Expr::CoerceToDomain(_) | Expr::SubLink(_) | Expr::SubPlan(_) => RESTRICTED,
            Expr::Param(p)
                if p.paramkind == ParamKind::Exec && safe_params.contains(&p.paramid) =>
            {
                SAFE
            }
            Expr::Param(p) if p.paramkind != ParamKind::Extern => RESTRICTED,
            _ => SAFE,
        };
        max = rank_max(max, h);
        max != UNSAFE
    });
    max
}

fn rank_max(a: u8, b: u8) -> u8 {
    if rank(b) > rank(a) { b } else { a }
}

/// `is_parallel_safe` of a list of expressions.
pub(crate) fn safe<'e>(cat: &CatalogSnapshot, es: impl IntoIterator<Item = &'e Expr>) -> bool {
    es.into_iter().all(|e| hazard(cat, e) == SAFE)
}

/// equivclass.c `relation_can_be_sorted_early` (require_parallel_safe)
/// for a sort key whose Vars a scan or join returns: parallel safe, not
/// set-returning, and no aggregate or window function of this level
/// (`find_computable_ec_member` treats those as Vars no reltarget has).
pub(crate) fn sortable_early(cat: &CatalogSnapshot, e: &Expr) -> bool {
    let mut ok = safe(cat, [e]);
    walk_expr(e, 0, &mut |x, d| {
        ok &= d > 0
            || !matches!(
                x,
                Expr::Aggref(_) | Expr::WindowFunc(_) | Expr::GroupingFunc(_)
            ) && !matches!(x, Expr::Func(f) if f.funcretset)
                && !matches!(x, Expr::Op(o) if o.opretset);
        ok
    });
    ok
}

fn safe_in<'e>(
    cat: &CatalogSnapshot,
    es: impl IntoIterator<Item = &'e Expr>,
    set: &[usize],
) -> bool {
    es.into_iter().all(|e| hazard_in(cat, e, set) == SAFE)
}

/// standard_planner's `parallelModeOK`: a SELECT without FOR UPDATE, data
/// modifying WITH or parallel-unsafe functions, with workers allowed.
pub(crate) fn mode_ok(cat: &CatalogSnapshot, env: Option<&Env>, q: &Query) -> bool {
    if env.is_none_or(|e| e.par.max_workers_per_gather == 0)
        || q.command_type != CmdType::Select
        || !q.row_marks.is_empty()
        || (q.cte_list.iter()).any(|c| c.query.command_type != CmdType::Select)
    {
        return false;
    }
    let mut ok = true;
    walk_query(q, 0, &mut |e, _| {
        ok &= hazard(cat, e) != UNSAFE;
        ok
    });
    ok
}

/// `compute_parallel_worker` for a table of `pages` heap pages
/// (`index_pages` < 0: no index), `child`: an inheritance member (no
/// minimum size).
pub(crate) fn compute_parallel_worker(
    cat: &CatalogSnapshot,
    p: super::indxpath::Parallel,
    relid: Oid,
    pages: f64,
    index_pages: f64,
    child: bool,
) -> u32 {
    let reloption = cat.rel(relid).and_then(|r| {
        (r.reloptions.iter().flatten())
            .find_map(|o| o.strip_prefix("parallel_workers=")?.parse::<u32>().ok())
    });
    let workers = match reloption {
        Some(n) => n,
        None => {
            if !child
                && ((pages >= 0.0 && pages < p.min_table_pages)
                    || (index_pages >= 0.0 && index_pages < p.min_index_pages))
            {
                return 0;
            }
            let log3 = |pages: f64, min: f64| {
                let mut threshold = min.max(1.0);
                let mut n = 1;
                while pages >= threshold * 3.0 {
                    n += 1;
                    threshold *= 3.0;
                    if threshold > (i32::MAX / 3) as f64 {
                        break;
                    }
                }
                n
            };
            let mut w = 0;
            if pages >= 0.0 {
                w = log3(pages, p.min_table_pages);
            }
            if index_pages >= 0.0 {
                let iw = log3(index_pages, p.min_index_pages);
                w = if w > 0 { w.min(iw) } else { iw };
            }
            w
        }
    };
    workers.min(p.max_workers_per_gather)
}

/// `set_rel_consider_parallel` for a plain table scanned with `quals`
/// (its reltarget is plain Vars).
pub(crate) fn rel_consider_parallel(
    cat: &CatalogSnapshot,
    rte: &RangeTblEntry,
    quals: &[Expr],
) -> bool {
    let RteKind::Relation { relid, relkind, .. } = rte.kind else {
        return false;
    };
    // ponytail: TABLESAMPLE scans stay serial (stock checks the method)
    relkind != b'f'
        && rte.tablesample.is_none()
        && cat.rel(relid).is_some_and(|r| r.relpersistence != b't')
        && safe(cat, quals)
}

impl super::Planner<'_, '_> {
    /// Whether table `rti` scanned with `quals` may have partial paths
    /// (`consider_parallel`), and its partial seq scan's workers
    /// (`create_plain_partial_paths`; 0: none).
    pub(super) fn partial_workers(&self, rti: usize, relid: Oid, quals: &[Expr]) -> (bool, u32) {
        let Some(env) = self.g.env else {
            return (false, 0);
        };
        if !self.g.parallel_ok || !rel_consider_parallel(self.cat, self.q.rte(rti), quals) {
            return (false, 0);
        }
        let cur = self
            .cat
            .locator(env.cluster, relid)
            .and_then(|l| env.cluster.nblocks(l))
            .unwrap_or(0);
        let (pages, _) = super::cost::rel_size(self.cat, relid, cur);
        (
            true,
            compute_parallel_worker(self.cat, env.par, relid, pages, -1.0, false),
        )
    }
}

impl super::Planner<'_, '_> {
    /// add_paths_to_append_rel's partial paths for inheritance parent
    /// `rti` (scanned with `qual`) over its members' cheapest paths `np`
    /// and cheapest partial paths `partial`: an Append of the partial
    /// paths (parallel-aware with enable_parallel_append) and a Parallel
    /// Append mixing partial and non-partial paths; the cheaper of the
    /// two. ponytail: the mixed Append's rows aren't overridden by the
    /// partial one's (`partial_rows`).
    pub(super) fn partial_append(
        &self,
        rti: usize,
        qual: &[Expr],
        np: Vec<&Plan>,
        partial: Vec<Option<Plan>>,
        cols: &[i16],
    ) -> Option<Plan> {
        self.g.env?;
        let members = self.inh.get(&rti)?;
        // set_rel_consider_parallel of the parent and each member
        // (a UNION ALL parent is a subquery: only its quals and its
        // members' columns to check)
        let parent = match self.q.rte(rti).kind {
            RteKind::Subquery(_) => safe(self.cat, qual),
            _ => rel_consider_parallel(self.cat, self.q.rte(rti), qual),
        };
        let consider = self.g.parallel_ok
            && parent
            && (members.iter()).all(|c| {
                // (a subquery member: nothing to check but its columns)
                (matches!(self.q.rte(c.rti).kind, RteKind::Subquery(_))
                    || rel_consider_parallel(self.cat, self.q.rte(c.rti), &[]))
                    && safe(self.cat, &c.exprs)
            });
        if !consider || np.is_empty() {
            return None;
        }
        let append = |children: Vec<Plan>, parallel, aware| Plan::Append {
            children,
            apprelid: rti,
            relid: self.q.rte_relid(rti),
            cols: cols.to_vec(),
            prune: Vec::new(),
            merge: Vec::new(),
            exprs: Vec::new(),
            ordered: false,
            parallel,
            aware,
        };
        // (by range table index: the leftmost UNION ALL leaf's member
        // entry comes last)
        let ties: Vec<usize> = members.iter().map(|c| c.rti).collect();
        self.append_partials(np, partial, &ties, &append, true)
    }

    /// [`Self::partial_append`]'s paths over members' cheapest paths `np`
    /// and cheapest partial paths `partial`, `append` making the Append;
    /// `ties`: each member's rank on equal costs (its relids,
    /// append_*_cost_compare's bms_compare). `mixed`: also a Parallel
    /// Append with non-partial members (generate_union_paths has none).
    fn append_partials(
        &self,
        np: Vec<&Plan>,
        partial: Vec<Option<Plan>>,
        ties: &[usize],
        append: &dyn Fn(Vec<Plan>, u32, Option<usize>) -> Plan,
        mixed: bool,
    ) -> Option<Plan> {
        let env = self.g.env?;
        // (the estimator memoizes by address: plans costed in place)
        type Cost = (u32, f64, f64);
        let cost_of = |est: &crate::explain::Estimator, p: &Plan| -> Cost {
            let e = est.est(p, super::LVL);
            (super::tree_disabled(p, &env.enable), e.startup, e.total)
        };
        let est = self.estimator()?;
        let npc: Vec<Cost> = np.iter().map(|p| cost_of(&est, p)).collect();
        let pc: Vec<Option<Cost>> = (partial.iter())
            .map(|p| p.as_ref().map(|p| cost_of(&est, p)))
            .collect();
        let max_workers = env.par.max_workers_per_gather;
        // pg_leftmost_one_pos32(# children) + 1
        let log_workers = (u32::BITS - (np.len() as u32).leading_zeros()).min(max_workers);
        // create_append_path's orders: non-partial by total cost, partial
        // by startup cost, both descending (`ties` order on ties)
        let sort = |mut v: Vec<(usize, Cost)>, total: bool| -> Vec<usize> {
            let key = |c: Cost| {
                if total {
                    (c.0, c.2, c.1)
                } else {
                    (c.0, c.1, c.2)
                }
            };
            v.sort_by(|a, b| {
                (key(b.1).partial_cmp(&key(a.1)))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(ties[a.0].cmp(&ties[b.0]))
            });
            v.into_iter().map(|x| x.0).collect()
        };
        let partial_of = |i: usize| partial[i].clone().unwrap();
        let workers_of = |idx: &[usize]| {
            (idx.iter())
                .map(|&i| crate::explain::partial_workers(partial[i].as_ref().unwrap()))
                .max()
                .unwrap_or(0)
        };
        let mut cands = Vec::new();
        if pc.iter().all(Option::is_some) {
            let all: Vec<usize> = (0..np.len()).collect();
            let mut w = workers_of(&all);
            let order = if env.par.append {
                w = w.max(log_workers).min(max_workers);
                sort(all.iter().map(|&i| (i, pc[i].unwrap())).collect(), false)
            } else {
                all
            };
            let children = order.into_iter().map(partial_of).collect();
            cands.push(append(children, w, env.par.append.then_some(0)));
        }
        if env.par.append && mixed {
            let (mut subs, mut parts) = (Vec::new(), Vec::new());
            for i in 0..np.len() {
                let safe = plan_safe(self.cat, np[i]);
                match (safe, pc[i]) {
                    (false, None) => {
                        subs.clear();
                        break;
                    }
                    (_, Some(p)) if !safe || p.2 < npc[i].2 => parts.push((i, p)),
                    _ => subs.push((i, npc[i])),
                }
            }
            if !subs.is_empty() {
                let pidx: Vec<usize> = parts.iter().map(|p| p.0).collect();
                let w = workers_of(&pidx).max(log_workers).min(max_workers);
                let first = subs.len();
                let children = (sort(subs, true).into_iter())
                    .map(|i| np[i].clone())
                    .chain(sort(parts, false).into_iter().map(partial_of))
                    .collect();
                cands.push(append(children, w, Some(first)));
            }
        }
        // add_partial_path: the cheaper total (fewer disabled nodes first)
        let est = self.estimator()?;
        let cc: Vec<Cost> = cands.iter().map(|p| cost_of(&est, p)).collect();
        let best = match cc.as_slice() {
            [a, b] if (b.0, b.2) < (a.0, a.2 / 1.0000000001) => 1,
            _ => 0,
        };
        cands.into_iter().nth(best)
    }
}

impl super::Planner<'_, '_> {
    /// A UNION ALL planned as a set operation (one
    /// flatten_simple_union_all leaves alone) over leaves `children` (each
    /// a projection of its leaf's Subquery Scan): add_paths_to_append_rel's
    /// partial Append of the leaves' partial paths ([`ungather`]), and
    /// generate_gather_paths' Gather over it. `flat`: a UNION ALL
    /// flattened into an appendrel (else generate_union_paths' Gather).
    pub(super) fn union_gather(&self, children: &[Plan], flat: bool) -> Option<Plan> {
        if !self.g.parallel_ok {
            return None;
        }
        let partial: Vec<Option<Plan>> = children.iter().map(|c| ungather(self.cat, c)).collect();
        let append = |children: Vec<Plan>, parallel, aware| Plan::Append {
            children,
            apprelid: 0,
            relid: 0,
            cols: Vec::new(),
            prune: Vec::new(),
            merge: Vec::new(),
            exprs: Vec::new(),
            ordered: false,
            parallel,
            aware,
        };
        // (ties by relids: a flattened UNION ALL's leftmost leaf's member
        // entry comes last in the range table)
        let ties: Vec<usize> = (0..children.len())
            .map(|i| if i == 0 && flat { children.len() } else { i })
            .collect();
        let p = self.append_partials(children.iter().collect(), partial, &ties, &append, flat)?;
        Some(Plan::Gather {
            workers: p.parallel_workers(),
            child: Box::new(p),
            single_copy: false,
            invisible: false,
            merge: Vec::new(),
            exprs: Vec::new(),
            rows: None,
        })
    }
}

/// A UNION ALL leaf's partial path: its plan with its top Gather taken
/// off (set_subquery_pathlist's partial paths of the subquery's final rel).
/// ponytail: only seen when the leaf's cheapest plan is a Gather.
pub(super) fn ungather(cat: &CatalogSnapshot, p: &Plan) -> Option<Plan> {
    Some(match p {
        Plan::Result {
            tlist,
            qual,
            child: Some(c),
        } => Plan::Result {
            tlist: tlist.clone(),
            qual: qual.clone(),
            child: Some(Box::new(ungather(cat, c)?)),
        },
        Plan::SubqueryScan {
            scanrelid,
            ncols,
            child,
            qual,
            level,
            projects,
            wholerow,
        } => Plan::SubqueryScan {
            scanrelid: *scanrelid,
            ncols: *ncols,
            child: Box::new(ungather(cat, child)?),
            qual: qual.clone(),
            level: *level,
            projects: *projects,
            wholerow: *wholerow,
        },
        // (SS_charge_for_initplans: a parallel-unsafe InitPlan
        // leaves the leaf no partial paths)
        Plan::Gather {
            child,
            single_copy: false,
            merge,
            ..
        } if merge.is_empty() && init_plans_safe(cat, child) => (**child).clone(),
        _ => return None,
    })
}

/// The InitPlans a plan's scans and projections read are parallel safe.
/// ponytail: looks at scan quals and Result/Append nodes only.
fn init_plans_safe(cat: &CatalogSnapshot, p: &Plan) -> bool {
    let ok = |es: &[Expr]| {
        let mut ok = true;
        for e in es {
            walk_expr(e, 0, &mut |e, _| {
                if let Expr::SubPlan(sp) = e
                    && crate::explain::is_init_plan(sp)
                {
                    ok &= plan_safe(cat, &sp.plan);
                }
                ok
            });
        }
        ok
    };
    match p {
        Plan::Result { tlist, qual, child } => {
            ok(tlist) && ok(qual) && child.as_deref().is_none_or(|c| init_plans_safe(cat, c))
        }
        Plan::Append { children, .. } => children.iter().all(|c| init_plans_safe(cat, c)),
        Plan::SeqScan { qual, .. }
        | Plan::IndexScan { qual, .. }
        | Plan::BitmapHeapScan { qual, .. } => ok(qual),
        _ => true,
    }
}

/// The `internal` pseudo-type.
const INTERNAL: Oid = 2281;

impl super::Planner<'_, '_> {
    /// planner.c `can_partial_agg` and the grouped rel's
    /// `consider_parallel`: no grouping sets, every aggregate has a
    /// combine function (and serialization functions for an `internal`
    /// state), no DISTINCT / ORDER BY aggregates, and the target list and
    /// HAVING are parallel safe.
    pub(super) fn can_partial_agg(&self) -> bool {
        let q = self.q;
        if !q.grouping_sets.is_empty() || !(q.has_aggs || !q.group_clause.is_empty()) {
            return false;
        }
        let exprs: Vec<&Expr> = (q.target_list.iter().map(|t| &t.expr))
            .chain(&q.having_qual)
            .collect();
        if !safe(self.cat, exprs.iter().copied()) {
            return false;
        }
        let mut ok = true;
        for e in exprs {
            walk_expr(e, 0, &mut |e, _| {
                if let Expr::Aggref(a) = e {
                    ok &= a.aggkind == b'n'
                        && a.aggorder.is_empty()
                        && a.aggdistinct.is_empty()
                        && self.cat.aggregate(a.aggfnoid).is_some_and(|ag| {
                            ag.aggcombinefn != 0
                                && (ag.aggtranstype != INTERNAL
                                    || (ag.aggserialfn != 0
                                        && ag.aggdeserialfn != 0
                                        && (ag.aggserialfn != F_ARRAY_AGG_SERIALIZE
                                            || args_send_receive(self.cat, a))))
                        });
                }
                ok
            });
        }
        ok
    }

    /// `create_partial_grouping_paths` + `gather_grouping_paths` + the
    /// Finalize steps of `add_paths_to_grouping_rel`: Partial Aggs over
    /// the lone table's partial path, Gathered, then finalized; as
    /// [`super::Planner::agg`]'s plans.
    pub(super) fn partial_agg(
        &self,
        top_quals: &[Expr],
    ) -> errors::Result<Vec<(Plan, super::Sorted)>> {
        let Some(partial) = self.partial.clone() else {
            return Ok(Vec::new());
        };
        let workers = crate::explain::partial_workers(&partial);
        if workers == 0 || !self.can_partial_agg() {
            return Ok(Vec::new());
        }
        let gc = self.group_clause();
        let can_sort = gc.iter().all(|g| g.sortop != 0);
        // every partial path of the input (the cheapest first) in each
        // useful group key order (create_partial_grouping_paths)
        let mut inputs: Vec<(Plan, Vec<super::indxpath::PathKey>)> = vec![(partial, Vec::new())];
        for (plan, keys) in &self.partial_paths {
            if *plan == inputs[0].0 {
                inputs[0].1 = keys.clone();
            } else if !keys.is_empty() {
                inputs.push((plan.clone(), keys.clone()));
            }
        }
        let (gpk, k) = self.group_pathkeys();
        let mut simple = Vec::new();
        for (i, (plan, keys)) in inputs.iter().enumerate() {
            for (j, order) in self.group_orderings(&gpk, k, keys).iter().enumerate() {
                let from = (&keys[..], i == 0);
                let plans = self.agg_one(
                    order,
                    Some(plan.clone()),
                    top_quals.to_vec(),
                    from,
                    i == 0 && j == 0,
                )?;
                simple.extend(plans);
            }
        }
        // (partial plan, sorted on the group keys)
        let mut partials: Vec<(Plan, bool)> = Vec::new();
        let mut shape = None;
        for (plan, sorted) in simple {
            let Plan::Result { tlist, qual, child } = plan else {
                continue;
            };
            let Some(Plan::Agg {
                group,
                hashed,
                aggs,
                layout,
                grouped,
                has_aggs,
                child,
                ..
            }) = child.map(|c| *c)
            else {
                continue;
            };
            let nin = layout.len() - aggs.len();
            let mut playout = layout[..nin].to_vec();
            playout.extend((1..=aggs.len() as i16).map(|j| (PARTIAL_VARNO, j)));
            let first =
                shape.get_or_insert((tlist, qual, group.clone(), aggs.clone(), layout, grouped));
            // ponytail: one Finalize step for all, so only the partials
            // grouping like the first (no reordered group keys)
            if first.2 != group {
                continue;
            }
            partials.push((
                Plan::Agg {
                    group,
                    hashed,
                    aggs,
                    grouping: Vec::new(),
                    sets: None,
                    layout: playout,
                    split: AggSplit::Initial,
                    grouped,
                    has_aggs,
                    child,
                },
                sorted.is_some(),
            ));
        }
        let Some((tlist, qual, group, aggs, layout, grouped)) = shape else {
            return Ok(Vec::new());
        };
        // matches pathnode.c add_partial_path: a sorted partial path
        // fuzzily as cheap as an unsorted one drops it (better pathkeys);
        // startup costs count under a LIMIT (the upper rel's
        // consider_startup: tuple_fraction > 0)
        if let Some(est) = self.estimator() {
            let en = self.g.env.unwrap().enable;
            let startup = self.q.limit_count.is_some();
            let mut kept: Vec<(usize, super::Path)> = Vec::new();
            for (i, (p, sorted)) in partials.iter().enumerate() {
                let e = est.est(p, super::LVL);
                let new = super::Path {
                    disabled: super::upper_disabled(p, &en),
                    startup: e.startup,
                    total: e.total,
                    sorted: *sorted,
                    safe: true,
                    // (add_partial_path breaks no ties by rows)
                    rows: 0.0,
                };
                let cmp = |o: usize| match (*sorted, partials[o].1) {
                    (a, b) if a == b => Some(None),
                    (a, _) => Some(Some(a)),
                };
                super::add_path_by(&mut kept, (i, new), cmp, startup);
            }
            let keep: Vec<usize> = kept.iter().map(|k| k.0).collect();
            partials = (partials.into_iter().enumerate())
                .filter(|(i, _)| keep.contains(i))
                .map(|(_, p)| p)
                .collect();
        }
        let gather = |child: Plan, merge: Vec<SortKey>| Plan::Gather {
            workers: crate::explain::partial_workers(&child),
            child: Box::new(child),
            single_copy: false,
            invisible: false,
            merge,
            exprs: Vec::new(),
            rows: None,
        };
        let sort = |child: Plan| Plan::Sort {
            keys: group.clone(),
            exprs: Vec::new(),
            presorted: 0,
            child: Box::new(child),
        };
        let nin = layout.len() - aggs.len();
        let mut flayout = layout[..nin].to_vec();
        flayout.extend((1..=aggs.len() as i16).map(|j| (PARTIAL_VARNO, j)));
        flayout.extend_from_slice(&layout[nin..]);
        let finalize = |child: Plan, hashed: Option<AggHash>| Plan::Result {
            tlist: tlist.clone(),
            qual: qual.clone(),
            child: Some(Box::new(Plan::Agg {
                group: group.clone(),
                hashed,
                aggs: aggs.clone(),
                grouping: Vec::new(),
                sets: None,
                layout: flayout.clone(),
                split: AggSplit::Final,
                grouped,
                has_aggs: self.q.has_aggs,
                child: Box::new(child),
            })),
        };
        let mut out = Vec::new();
        if group.is_empty() {
            for (p, _) in partials {
                out.push((finalize(gather(p, Vec::new()), None), Some(Vec::new())));
            }
            return Ok(out);
        }
        // generate_useful_gather_paths: Gather each, Gather Merge the
        // sorted one and the hashed one sorted
        let mut unsorted = Vec::new();
        let mut merged = Vec::new();
        let mut hash = None;
        for (p, sorted) in partials {
            if let Plan::Agg {
                hashed: Some(h), ..
            } = &p
            {
                hash = Some(h.clone());
            }
            unsorted.push(gather(p.clone(), Vec::new()));
            if sorted {
                merged.push(gather(p, group.clone()));
            } else if can_sort {
                merged.push(gather(sort(p), group.clone()));
            }
        }
        // the partially grouped rel's add_path: a Gather Merge fuzzily as
        // cheap as the Gather drops it (better pathkeys)
        let mut pg = vec![(self.cheapest_plan(unsorted), None)];
        pg.extend(merged.into_iter().map(|g| (g, Some(gc.clone()))));
        let pg = self.prune_grouped(pg);
        let cheapest = self.cheapest_plan(pg.iter().map(|p| p.0.clone()).collect());
        let (merged, unsorted): (Vec<_>, Vec<_>) = pg.into_iter().partition(|p| p.1.is_some());
        for (g, _) in merged {
            out.push((finalize(g, None), Some(gc.clone())));
        }
        for (g, _) in unsorted {
            if can_sort && g == cheapest {
                out.push((finalize(sort(g), None), Some(gc.clone())));
            }
        }
        if let Some(h) = hash {
            out.push((finalize(cheapest, Some(h)), None));
        }
        Ok(out)
    }
}

fn temp(cat: &CatalogSnapshot, relid: Oid) -> bool {
    cat.rel(relid).is_none_or(|r| r.relpersistence == b't')
}

/// A plan's `parallel_safe`: every node could run in a worker (no CTE,
/// temporary table, Gather, row locking or window function), every
/// expression parallel safe.
pub(crate) fn plan_safe(cat: &CatalogSnapshot, p: &Plan) -> bool {
    plan_safe_in(cat, p, &[])
}

/// [`plan_safe`] where the Params `set` are set above `p`, below the
/// Gather (a nested loop's parameters for its inner side).
pub(crate) fn plan_safe_in(cat: &CatalogSnapshot, p: &Plan, set: &[usize]) -> bool {
    let ex = |es: &[Expr]| safe_in(cat, es, set);
    let ps = |p: &Plan| plan_safe_in(cat, p, set);
    match p {
        Plan::Result { tlist, qual, child } => {
            ex(tlist) && ex(qual) && child.as_deref().is_none_or(ps)
        }
        Plan::Project { tlist, child, .. } => ex(tlist) && ps(child),
        Plan::SeqScan {
            relid,
            qual,
            sample,
            ..
        } => sample.is_none() && !temp(cat, *relid) && ex(qual),
        Plan::IndexScan {
            relid, qual, index, ..
        } => {
            !temp(cat, *relid) && ex(qual) && index.quals.iter().all(|q| safe_in(cat, [&q.1], set))
        }
        Plan::BitmapHeapScan {
            relid,
            qual,
            recheck,
            bitmap,
            ..
        } => !temp(cat, *relid) && ex(qual) && ex(recheck) && ps(bitmap),
        Plan::BitmapIndexScan { index, .. } => {
            index.quals.iter().all(|q| safe_in(cat, [&q.1], set))
        }
        Plan::BitmapAnd { children, .. }
        | Plan::BitmapOr { children, .. }
        | Plan::Append { children, .. } => children.iter().all(ps),
        Plan::TidScan {
            relid,
            qual,
            tidcond,
            ..
        } => !temp(cat, *relid) && ex(qual) && safe_in(cat, [tidcond], set),
        Plan::ValuesScan { lists, qual, .. } => ex(qual) && lists.iter().all(|l| ex(l)),
        Plan::FunctionScan {
            functions,
            qual,
            child: None,
            ..
        } => ex(qual) && functions.iter().all(|f| safe_in(cat, [&f.funcexpr], set)),
        Plan::SubqueryScan { child, qual, .. } => ex(qual) && ps(child),
        Plan::NestLoop {
            outer,
            inner,
            joinqual,
            qual,
            params,
            ..
        } => {
            let mut inner_set = set.to_vec();
            inner_set.extend(params.iter().map(|p| p.0));
            ex(joinqual) && ex(qual) && ps(outer) && plan_safe_in(cat, inner, &inner_set)
        }
        Plan::HashJoin {
            outer,
            inner,
            hashclauses,
            joinqual,
            qual,
            ..
        }
        | Plan::MergeJoin {
            outer,
            inner,
            mergeclauses: hashclauses,
            joinqual,
            qual,
            ..
        } => ex(hashclauses) && ex(joinqual) && ex(qual) && ps(outer) && ps(inner),
        Plan::Hash { child, .. } | Plan::Material { child, .. } | Plan::Unique { child, .. } => {
            ps(child)
        }
        Plan::Memoize { child, keys, .. } => ex(keys) && ps(child),
        Plan::Sort { exprs, child, .. } => ex(exprs) && ps(child),
        Plan::Limit {
            offset,
            count,
            child,
            ..
        } => safe_in(cat, offset.iter().chain(count), set) && ps(child),
        Plan::Agg { aggs, child, .. } => {
            aggs.iter()
                .all(|a| safe_in(cat, [&Expr::Aggref(Box::new(a.clone()))], set))
                && ps(child)
        }
        Plan::SetOp { left, right, .. } => ps(left) && ps(right),
        Plan::Dummy { .. } => true,
        _ => false,
    }
}

/// standard_planner's `debug_parallel_query`: a single-copy Gather (one
/// worker) over a parallel-safe plan.
pub(crate) fn debug_gather(cat: &CatalogSnapshot, env: Option<&Env>, ok: bool, plan: Plan) -> Plan {
    match env {
        Some(e) if e.par.debug > 0 && ok && plan_safe(cat, &plan) => Plan::Gather {
            child: Box::new(plan),
            workers: 1,
            single_copy: true,
            invisible: e.par.debug == 2,
            merge: Vec::new(),
            exprs: Vec::new(),
            rows: None,
        },
        _ => plan,
    }
}

/// pg_proc `array_agg_serialize`.
const F_ARRAY_AGG_SERIALIZE: Oid = 6294;

/// [`args_send_receive`] where the aggregate's serialization needs it
/// (array_agg's).
pub(super) fn args_send_receive_ok(cat: &CatalogSnapshot, a: &crate::nodes::Aggref) -> bool {
    cat.aggregate(a.aggfnoid)
        .is_some_and(|ag| ag.aggserialfn != F_ARRAY_AGG_SERIALIZE || args_send_receive(cat, a))
}

/// parse_agg.c `agg_args_support_sendreceive`: array_agg's serialization
/// sends its inputs, so they need send/receive functions (and an
/// anonymous record can't be received).
fn args_send_receive(cat: &CatalogSnapshot, a: &crate::nodes::Aggref) -> bool {
    a.args.iter().all(|t| {
        let ty = t.expr.typ();
        ty != 2249 // RECORDOID
            && cat
                .typ(ty)
                .is_some_and(|p| p.typbyval || (p.typsend != 0 && p.typreceive != 0))
    })
}
