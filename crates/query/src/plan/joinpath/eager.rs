//! Eager aggregation (plan/initsplan.c `setup_eager_aggregation`,
//! util/relnode.c `create_rel_agg_info` / `init_grouping_targets`,
//! path/allpaths.c `generate_grouped_paths`, path/joinrels.c
//! `make_grouped_join_rel`): a Partial Aggregate pushed below a join, the
//! Finalize Aggregate above the top join (planner.c
//! `create_partial_grouping_paths` takes the grouped paths).
//!
//! A relation (base or join) gets a grouped relation when every aggregate
//! reads only its relations, none of them is nullable by an outer join or
//! the RHS of a semi / anti join above it, and its output columns are
//! grouping keys (a GROUP BY key or one equal to it by an equivalence
//! class, or a column a join above needs, which keeps each partial group's
//! rows with one fate at that join) or only aggregate arguments. Grouped
//! paths are a Partial Aggregate over the relation's paths (at the lowest
//! join level where that is useful, `min_eager_agg_group_size`), or a
//! grouped input joined to a plain one.
//!
//! ponytail: no grouped partial (parallel) paths, inner joins only, no
//! partitionwise grouped joins, no functionally dependent columns
//! (`check_functional_grouping`), no PlaceHolderVars, LATERAL, sublinks in
//! the target list or volatile join clauses anywhere in the query.

use super::*;

/// pg_aggregate `aggtranstype` INTERNAL.
const INTERNAL: Oid = 2281;
/// `BTEQUALIMAGE_PROC`.
const BTEQUALIMAGE_PROC: i16 = 4;

/// What eager aggregation needs of the query (`agg_clause_list`,
/// `tlist_vars`, `group_expr_list`, the columns' `attr_needed`).
pub(super) struct Setup {
    /// The aggregates (in the target list's then HAVING's order, each
    /// once: the Finalize Agg's order) and the relations each reads.
    aggs: Vec<(Aggref, BTreeSet<usize>)>,
    /// Plain Vars of the target list and HAVING outside aggregates.
    tlist_vars: Vec<(usize, i16)>,
    /// The GROUP BY keys: Var, clause, its equivalence class.
    groups: Vec<(Var, SortGroupClause, Option<usize>)>,
    /// Every column used above its scan, in reltarget order, with what
    /// needs it: the upper query (`true`) and the relations of the clauses
    /// and classes reading it.
    cols: Vec<(Var, bool, BTreeSet<usize>)>,
    min_group_size: f64,
    /// The target list and HAVING are parallel safe (the grouped
    /// relations' `consider_parallel`).
    parallel: bool,
}

/// A grouping key: Var, sort/group clause, hash procs, pathkey.
type Key = (Var, SortGroupClause, Option<(Oid, Oid)>, Option<Pk>);
/// `eager_shape`'s result: the Finalize shape, the target, the hashing.
type EagerShape = (super::super::partagg::Shape, Vec<Expr>, Option<AggHash>);

/// A relation's grouping (`RelAggInfo`).
pub(super) struct AggInfo {
    /// The grouping keys: Var, sort/group clause, hash procs, pathkey.
    keys: Vec<Key>,
    /// The Partial Agg's input columns (`agg_input`).
    input: Vec<Var>,
    /// Estimated groups over the relation's rows, and whether that is
    /// worth it (`agg_useful`).
    rows: f64,
    useful: bool,
}

impl AggInfo {
    /// The indexes of the keys that sort (a key whose pathkey an earlier
    /// one's is redundant: `make_pathkeys_for_sortclauses`).
    fn sort_keys(&self) -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for (i, k) in self.keys.iter().enumerate() {
            if k.3.is_none() || !out.iter().any(|&j| self.keys[j].3 == k.3) {
                out.push(i);
            }
        }
        out
    }

    /// The grouping's pathkeys (`group_pathkeys`), if every key has one.
    fn pathkeys(&self) -> Option<Vec<Pk>> {
        (self.sort_keys().into_iter())
            .map(|i| self.keys[i].3.clone())
            .collect()
    }
}

/// How a join relation is made ([`Solver::make_join_rel`]).
pub(super) enum Kind {
    Inner,
    /// A LEFT join of `a` to nullable `b` by `on`.
    Left {
        a: usize,
        b: usize,
        on: Vec<usize>,
    },
    /// A semi or anti join of LHS `a` and RHS `b`; `full`: `a` has the
    /// whole `min_lefthand`; `unique`: the RHS made unique (paths, rows).
    Semi {
        a: usize,
        b: usize,
        jointype: JoinType,
        full: bool,
        unique: Option<(Vec<Path>, f64)>,
    },
}

/// A grouped relation: its grouping, rows, paths and the relations its
/// Partial Agg reads (`apply_agg_at`).
pub(super) struct Grouped {
    info: Rc<AggInfo>,
    rows: f64,
    pub(super) paths: Vec<Path>,
    partial: Vec<Path>,
    at: BTreeSet<usize>,
}

/// The aggregate setup of the query `p` plans, if eager aggregation applies.
pub(super) fn setup(
    p: &Planner,
    clauses: &[Expr],
    scopes: [&HashMap<usize, BTreeSet<usize>>; 2],
    info: &EcInfo,
    members: &mut Members,
    srels: &[usize],
    phvs_or_lateral: bool,
) -> Option<Setup> {
    let (q, cat) = (p.q, p.cat);
    let env = p.g.env?;
    if !env.enable.eager_aggregate
        || !q.grouping_sets.is_empty()
        || srels.len() < 2
        || phvs_or_lateral
        || q.target_list.iter().any(|t| super::super::has_srf(&t.expr))
        || q.rtable.iter().any(|r| !r.security_quals.is_empty())
    {
        return None;
    }
    let gc = p.group_clause();
    if gc.is_empty() {
        return None;
    }
    // (volatile join clauses: ponytail, refused for every relation)
    if clauses
        .iter()
        .any(|c| crate::tablecmds::is_volatile(cat, c))
    {
        return None;
    }
    let upper: Vec<&Expr> = (q.target_list.iter().map(|t| &t.expr))
        .chain(&q.having_qual)
        .collect();
    let mut aggs: Vec<(Aggref, BTreeSet<usize>)> = Vec::new();
    let mut tlist_vars: Vec<(usize, i16)> = Vec::new();
    let mut ok = true;
    for e in &upper {
        walk_expr(e, 0, &mut |e, _| {
            match e {
                Expr::SubLink(_) | Expr::SubPlan(_) | Expr::GroupingFunc(_) => ok = false,
                Expr::Var(v) if v.varlevelsup == 0 => {
                    if !tlist_vars.contains(&(v.varno, v.varattno)) {
                        tlist_vars.push((v.varno, v.varattno));
                    }
                }
                Expr::Aggref(a) if a.agglevelsup == 0 => {
                    let ae = Expr::Aggref(a.clone());
                    ok &= partial_ok(cat, a) && !crate::tablecmds::is_volatile(cat, &ae);
                    if !aggs.iter().any(|x| x.0 == **a) {
                        let rels = (ae.vars().iter())
                            .filter(|v| v.varlevelsup == 0)
                            .map(|v| v.varno)
                            .collect();
                        aggs.push(((**a).clone(), rels));
                    }
                    return false;
                }
                _ => {}
            }
            ok
        });
    }
    let all: BTreeSet<usize> = srels.iter().copied().collect();
    let agg_rels: BTreeSet<usize> = aggs.iter().flat_map(|a| a.1.clone()).collect();
    if !ok || aggs.is_empty() || all.is_subset(&agg_rels) {
        return None;
    }
    // create_grouping_expr_infos: plain Vars whose equality is image
    // equality
    let mut groups = Vec::new();
    for sc in &gc {
        let Expr::Var(v) = &q.target_list[super::super::sort_group_col(&q.target_list, sc)].expr
        else {
            return None;
        };
        // a VIRTUAL column's Var is stock's PlaceHolderVar over its
        // expansion (read above an outer join nulling it): not a Var
        let virt = matches!(&q.rte(v.varno).kind, RteKind::Relation { relid, .. }
            if cat.attribute(*relid, v.varattno).is_some_and(|a| a.attgenerated == b'v'));
        if v.varlevelsup != 0 || virt || !equal_image(cat, v.vartype, v.varcollid) {
            return None;
        }
        // get_eclass_for_sortgroupclause
        let family = crate::analyze::ordering_op_properties(cat, sc.sortop).map(|p| p.0);
        let ec = (0..info.ecs.len()).find(|&k| {
            let ec = &info.ecs[k];
            family.is_some_and(|f| ec.families.contains(&f))
                && ec.coll == v.varcollid
                && (ec.members.iter()).any(|m| same_member(&m.expr, &Expr::Var(v.clone())))
        });
        groups.push((v.clone(), sc.clone(), ec));
    }
    // attr_needed: the upper query's columns, then the clauses' and
    // classes' (build_base_rel_tlists, distribute_qual_to_rels)
    let mut cols: Vec<(Var, bool, BTreeSet<usize>)> = Vec::new();
    let mut need = |v: &Var, upper: bool, by: &BTreeSet<usize>| {
        if v.varlevelsup != 0 || v.varattno == 0 {
            return;
        }
        match cols
            .iter_mut()
            .find(|c| (c.0.varno, c.0.varattno) == (v.varno, v.varattno))
        {
            Some(c) => {
                c.1 |= upper;
                c.2.extend(by);
            }
            None => cols.push((v.clone(), upper, by.clone())),
        }
    };
    for e in &upper {
        for v in e.vars() {
            need(v, true, &BTreeSet::new());
        }
    }
    // (an outer join clause's at its join's scope, as attr_needed)
    // matches src/backend/optimizer/plan/initsplan.c distribute_qual_to_rels
    for (i, c) in clauses.iter().enumerate() {
        let mut by = varnos(c);
        scopes
            .iter()
            .filter_map(|m| m.get(&i))
            .for_each(|r| by.extend(r));
        for v in c.vars() {
            need(v, false, &by);
        }
    }
    for ec in &info.ecs {
        let by = ec.relids().iter().collect();
        for m in &ec.members {
            for v in m.expr.vars() {
                need(v, false, &by);
            }
        }
    }
    // (a column's whole row or a system column: ponytail, refused)
    if cols.iter().any(|c| c.0.varattno < 0) {
        return None;
    }
    // the grouping keys are pathkeys
    for c in &cols {
        members.add(&Expr::Var(c.0.clone()), c.0.vartype);
    }
    Some(Setup {
        aggs,
        tlist_vars,
        groups,
        cols,
        min_group_size: env.enable.min_eager_agg_group_size,
        parallel: super::super::parallel::safe(cat, upper.iter().copied()),
    })
}

impl Setup {
    /// This setup over partition position `kd`'s partitions
    /// (`adjust_appendrel_attrs` of the parent's `RelAggInfo`).
    pub(super) fn for_kid(&self, kd: &partwise::Kid) -> Option<Setup> {
        let var = |v: &Var| match kd.to_child(&Expr::Var(v.clone())) {
            Expr::Var(v) => Some(v),
            _ => None,
        };
        let rel = |r: usize| kd.fwd(r, 0).0;
        let rels = |rs: &BTreeSet<usize>| rs.iter().map(|&r| rel(r)).collect();
        Some(Setup {
            aggs: (self.aggs.iter())
                .map(
                    |(a, rs)| match kd.to_child(&Expr::Aggref(Box::new(a.clone()))) {
                        Expr::Aggref(a) => Some((*a, rels(rs))),
                        _ => None,
                    },
                )
                .collect::<Option<_>>()?,
            tlist_vars: self.tlist_vars.iter().map(|&(r, a)| kd.fwd(r, a)).collect(),
            groups: (self.groups.iter())
                .map(|(v, sc, ec)| Some((var(v)?, sc.clone(), *ec)))
                .collect::<Option<_>>()?,
            cols: (self.cols.iter())
                .map(|(v, up, by)| Some((var(v)?, *up, rels(by))))
                .collect::<Option<_>>()?,
            min_group_size: self.min_group_size,
            parallel: self.parallel,
        })
    }
}

/// The aggregate can be split (`hasNonPartialAggs` / `hasNonSerialAggs`,
/// `numOrderedAggs`) and its state is of bounded size (`aggtransspace`,
/// `is_partial_agg_memory_risky`).
fn partial_ok(cat: &catalog::CatalogSnapshot, a: &Aggref) -> bool {
    a.aggkind == b'n'
        && a.aggorder.is_empty()
        && a.aggdistinct.is_empty()
        && cat.aggregate(a.aggfnoid).is_some_and(|ag| {
            ag.aggcombinefn != 0
                && ag.aggtransspace >= 0
                && (ag.aggtranstype != INTERNAL || (ag.aggserialfn != 0 && ag.aggdeserialfn != 0))
        })
        && super::super::parallel::args_send_receive_ok(cat, a)
}

/// Equality of `typ` under collation `coll` implies image equality
/// (`BTEQUALIMAGE_PROC` of its default btree opclass): btequalimage, or
/// btvarstrequalimage under a deterministic collation.
fn equal_image(cat: &catalog::CatalogSnapshot, typ: Oid, coll: Oid) -> bool {
    let Some(opc) = (cat
        .default_opclass(typ, catalog::typecmp::BTREE_AM)
        .ok()
        .flatten())
    .and_then(|o| cat.opclass(o)) else {
        return false;
    };
    let Some(p) = cat.amproc(
        opc.opcfamily,
        opc.opcintype,
        opc.opcintype,
        BTEQUALIMAGE_PROC,
    ) else {
        return false;
    };
    match cat.proc(p.amproc).map(|p| p.proname.as_str()) {
        Some("btequalimage") => true,
        Some("btvarstrequalimage") => {
            coll == 0 || cat.collation(coll).is_some_and(|c| c.collisdeterministic)
        }
        _ => false,
    }
}

impl Solver<'_, '_> {
    /// `create_rel_agg_info` of a relation of `relids` (its base relations
    /// in reltarget order: `order`) and `rows`, if it can be grouped:
    /// `eager_aggregation_possible_for_relation` (`ojs`: the LEFT joins,
    /// `semis`: the semi and anti joins of the problem) and
    /// `init_grouping_targets`.
    pub(super) fn agg_info(
        &self,
        st: &Setup,
        relids: &BTreeSet<usize>,
        order: &[usize],
        rows: f64,
        ojs: &[Sj],
        semis: &[(usize, &SemiJoin, Mask)],
    ) -> Option<AggInfo> {
        // (a child relation's: as its parent's)
        let prels: BTreeSet<usize> = match self.kid {
            Some(kd) => relids.iter().map(|&r| kd.to_parent_rel(r)).collect(),
            None => relids.clone(),
        };
        // not nullable by an outer join done above it
        for sj in ojs {
            if !sj.syn_r.is_disjoint(&prels)
                && !(sj.syn_l.is_subset(&prels) && sj.syn_r.is_subset(&prels))
            {
                return None;
            }
        }
        // no semi / anti join's RHS without its LHS
        for (_, sj, _) in semis {
            let mut rhs = BTreeSet::new();
            problem_rels(&sj.right, &mut rhs);
            if !rhs.is_disjoint(&prels) && !sj.lhs.is_subset(&prels) {
                return None;
            }
        }
        if !st.aggs.iter().all(|a| a.1.is_subset(relids)) {
            return None;
        }
        let cat = self.est.cat;
        let mut keys: Vec<Key> = Vec::new();
        let mut input: Vec<Var> = Vec::new();
        for &r in order {
            for (v, up, by) in st.cols.iter().filter(|c| c.0.varno == r) {
                let above = *up || !by.is_subset(relids);
                if !above {
                    continue;
                }
                // get_expression_sortgroupref
                let group = st.groups.iter().find(|(g, _, ec)| {
                    (g.varno, g.varattno) == (v.varno, v.varattno)
                        || (g.vartype == v.vartype
                            && ec.is_some_and(|k| self.ec_has(k, &Expr::Var(v.clone()))))
                });
                let sgc = if let Some((_, sc, _)) = group {
                    sc.clone()
                } else if !by.is_subset(relids) {
                    // is_var_needed_by_join: a key of its own
                    if !equal_image(cat, v.vartype, v.varcollid) {
                        return None;
                    }
                    let (lt, eq, _) = crate::analyze::sort_group_ops(cat, v.vartype).ok()?;
                    if lt == 0 || eq == 0 {
                        return None;
                    }
                    SortGroupClause {
                        tle_sort_group_ref: 0,
                        eqop: eq,
                        sortop: lt,
                        nulls_first: false,
                    }
                } else if self.in_aggref_only(st, v) {
                    input.push(v.clone());
                    continue;
                } else {
                    // ponytail: no check_functional_grouping
                    return None;
                };
                input.push(v.clone());
                let dup = (group.is_some() && sgc.tle_sort_group_ref != 0)
                    && keys
                        .iter()
                        .any(|k| k.1.tle_sort_group_ref == sgc.tle_sort_group_ref);
                if dup {
                    continue;
                }
                let hash = super::super::group_hash_procs(cat, sgc.eqop, v.vartype);
                let pk = self.key_pathkey(v, &sgc);
                keys.push((v.clone(), sgc, hash, pk));
            }
        }
        if keys.is_empty() {
            return None;
        }
        let groups = self.key_groups(&keys, rows);
        Some(AggInfo {
            keys,
            input,
            rows: groups,
            useful: rows / groups >= st.min_group_size,
        })
    }

    /// `estimate_num_groups` of grouping keys over `rows`, a key known
    /// equal to an earlier one of another relation dropped
    /// (`add_unique_group_var`).
    // ponytail: keeps the earlier key, not the one with fewer distinct values
    fn key_groups(&self, keys: &[Key], rows: f64) -> f64 {
        let mut exprs: Vec<Expr> = Vec::new();
        for (v, ..) in keys {
            let e = Expr::Var(v.clone());
            // (exprs_known_equal ignores child members)
            let known_equal = self.kid.is_none()
                && exprs.iter().any(|x| {
                    matches!(x, Expr::Var(w) if w.varno != v.varno)
                        && (0..self.ec.keys.len()).any(|k| self.ec_has(k, x) && self.ec_has(k, &e))
                });
            if !known_equal {
                exprs.push(e);
            }
        }
        let refs: Vec<&Expr> = exprs.iter().collect();
        self.est.num_groups(&refs, rows, LVL).0
    }

    /// The first member of `pk`'s class (`linitial(ec_members)`: as over
    /// the parents, child members aren't in it).
    pub(super) fn first_member(&self, pk: &Pk) -> Expr {
        let k = pk.vars[0];
        let m = (self.ec.keys.iter())
            .find(|ks| ks.contains(&k))
            .map_or(k, |ks| ks[0]);
        let e = &self.members.0[m].expr;
        match self.kid {
            Some(kd) => kd.to_parent(e),
            None => e.clone(),
        }
    }

    /// Class `k` has member `e` (over this solver's relations).
    fn ec_has(&self, k: usize, e: &Expr) -> bool {
        (self.ec.keys[k].iter()).any(|&m| same_member(&self.members.0[m].expr, e))
    }

    /// `is_var_in_aggref_only`.
    fn in_aggref_only(&self, st: &Setup, v: &Var) -> bool {
        let col = (v.varno, v.varattno);
        st.aggs.iter().any(|(a, rels)| {
            rels.contains(&v.varno)
                && Expr::Aggref(Box::new(a.clone()))
                    .vars()
                    .iter()
                    .any(|x| (x.varno, x.varattno) == col)
        }) && !st.tlist_vars.contains(&col)
    }

    /// A grouping key's pathkey (ascending by its sort operator).
    fn key_pathkey(&self, v: &Var, sgc: &SortGroupClause) -> Option<Pk> {
        let (family, _, strategy) =
            crate::analyze::ordering_op_properties(self.est.cat, sgc.sortop)?;
        let k = self.members.find(&Expr::Var(v.clone()))?;
        Some(Pk {
            vars: self.closure(&[k], None, family, v.varcollid).into(),
            opfamily: family,
            coll: v.varcollid,
            reverse: strategy == 5,
            nulls_first: sgc.nulls_first,
        })
    }

    /// `build_simple_grouped_rel` + `generate_grouped_paths` of base item
    /// `r` (its paths `paths`).
    pub(super) fn grouped_base(
        &self,
        st: &Setup,
        r: usize,
        (paths, partial): (&[Path], &[Path]),
        ojs: &[Sj],
        semis: &[(usize, &SemiJoin, Mask)],
    ) -> Option<Grouped> {
        if self.is_dummy(paths) {
            return None;
        }
        let relids = BTreeSet::from([r]);
        let rows = cheapest(paths).est.rows;
        let info = self.agg_info(st, &relids, &[r], rows, ojs, semis)?;
        if !info.useful {
            return None;
        }
        let info = Rc::new(info);
        let paths = self.partial_agg_paths(st, &info, paths, info.rows);
        let partial = self.partial_grouped(st, &info, partial);
        Some(Grouped {
            rows: info.rows,
            info,
            paths,
            partial,
            at: relids,
        })
    }

    /// `generate_grouped_paths`: sorted Partial Aggs over the paths sorted
    /// on the keys and over the cheapest one sorted, a hashed one over the
    /// cheapest.
    pub(super) fn partial_agg_paths(
        &self,
        st: &Setup,
        info: &Rc<AggInfo>,
        paths: &[Path],
        groups: f64,
    ) -> Vec<Path> {
        let mut out = Vec::new();
        if paths.is_empty() {
            return out;
        }
        let gpk = info.pathkeys();
        let ci = cheapest_of(paths, false);
        if let Some(gpk) = &gpk {
            for (i, p) in paths.iter().enumerate() {
                // (pathkeys_count_contained_in; the path's of its own
                // relation's members)
                let lead = (gpk.iter().zip(&p.pathkeys))
                    .take_while(|(a, b)| same_ec(b, a))
                    .count();
                let sorted = lead == gpk.len();
                // (an incremental sort of a path with presorted keys)
                let presorted = if self.en.incremental_sort { lead } else { 0 };
                if !sorted && i != ci && presorted == 0 {
                    continue;
                }
                let sort = (!sorted).then_some(presorted);
                let new = self.partial_agg(st, info, p, sort, None, gpk.clone(), groups);
                self.add_path(&mut out, new);
            }
        }
        let procs: Option<Vec<(Oid, Oid)>> = info.keys.iter().map(|k| k.2).collect();
        if let Some(procs) = procs {
            let new = self.partial_agg(st, info, &paths[ci], None, Some(procs), Vec::new(), groups);
            self.add_path(&mut out, new);
        }
        out
    }

    /// `generate_grouped_paths`' partial paths: Partial Aggs over the
    /// relation's partial paths (none unless parallel safe), groups
    /// estimated over the cheapest one's rows.
    fn partial_grouped(&self, st: &Setup, info: &Rc<AggInfo>, partial: &[Path]) -> Vec<Path> {
        let Some(cp) = partial.first().filter(|_| st.parallel) else {
            return Vec::new();
        };
        let groups = self.key_groups(&info.keys, cp.est.rows);
        let mut out = Vec::new();
        for p in self.partial_agg_paths(st, info, partial, groups) {
            if self.safe(&p.shape) {
                add_path(&mut out, p, false);
            }
        }
        out
    }

    /// `gather_grouping_paths` of the top grouped relation: a Gather over
    /// its cheapest partial path, Gather Merges over the sorted ones and
    /// over the cheapest sorted on the keys.
    pub(super) fn grouped_gather(&self, g: &Grouped) -> Vec<Path> {
        let Some(cheapest) = g.partial.first() else {
            return Vec::new();
        };
        let cp = self.est.cp;
        let gather = |p: &Path, merge: Option<(Vec<Pk>, Option<usize>)>| {
            let w = self.workers(&p.shape);
            let (est, disabled, keys) = match &merge {
                None => (cp.gather(p.est, w, None), p.disabled, Vec::new()),
                Some((k, None)) => (cp.gather_merge(p.est, w, None), p.disabled, k.clone()),
                Some((k, Some(_))) => (
                    cp.gather_merge(cp.sort(p.est, None), w, None),
                    p.disabled + !self.en.sort as u32,
                    k.clone(),
                ),
            };
            Path {
                par_unsafe: true,
                // (cost_gather_merge: PGS_GATHER_MERGE)
                disabled: disabled + (merge.is_some() && !self.en.gathermerge) as u32,
                est,
                shape: Rc::new(Shape::Gather {
                    child: p.shape.clone(),
                    workers: w,
                    merge,
                    rows: None,
                }),
                pathkeys: keys,
            }
        };
        let mut out = vec![gather(cheapest, None)];
        for p in g.partial.iter().filter(|p| !p.pathkeys.is_empty()) {
            out.push(gather(p, Some((p.pathkeys.clone(), None))));
        }
        let gpk = g.info.pathkeys();
        if let Some(gpk) = gpk
            && !contained_in(&gpk, &cheapest.pathkeys)
        {
            out.push(gather(cheapest, Some((gpk, Some(0)))));
        }
        out
    }

    /// A Partial Agg path over `child` (sorted on the keys first if `sort`,
    /// incrementally past its presorted keys if more than 0),
    /// hashed by `procs` if given (`create_agg_path`, `cost_agg`).
    #[allow(clippy::too_many_arguments)]
    fn partial_agg(
        &self,
        st: &Setup,
        info: &Rc<AggInfo>,
        child: &Path,
        sort: Option<usize>,
        procs: Option<Vec<(Oid, Oid)>>,
        pathkeys: Vec<Pk>,
        groups: f64,
    ) -> Path {
        let (cat, cp) = (self.est.cat, self.est.cp);
        let mut input = child.est;
        match sort {
            Some(0) => input = cp.sort(input, None),
            Some(k) => {
                // (cost_incremental_sort: each presorted pathkey's class's
                // first member, a parent's)
                let exprs: Vec<Expr> = (info.sort_keys()[..k].iter())
                    .map(|&j| {
                        let key = &info.keys[j];
                        match &key.3 {
                            Some(pk) => self.first_member(pk),
                            None => Expr::Var(key.0.clone()),
                        }
                    })
                    .collect();
                let refs: Vec<&Expr> = exprs.iter().collect();
                let (groups, _) = self.est.num_groups(&refs, input.rows.max(2.0), LVL);
                input = cp.incremental_sort(input, Some(groups), None);
            }
            None => {}
        }
        let mut trans = (0.0, 0.0);
        let mut fin = 0.0;
        let f = |f: Oid| {
            if f != 0 {
                cp.function_cost(cat, f)
            } else {
                0.0
            }
        };
        for (a, _) in &st.aggs {
            if let Some(ag) = cat.aggregate(a.aggfnoid) {
                trans.1 += f(ag.aggtransfn);
                fin += f(ag.aggserialfn);
            }
            let args: Vec<Expr> = (a.aggdirectargs.iter().cloned())
                .chain(a.args.iter().map(|t| t.expr.clone()))
                .chain(a.aggfilter.iter().cloned())
                .collect();
            let ac = cp.qual_cost(cat, &args, &|_| cost::QualCost::default());
            trans.0 += ac.startup;
            trans.1 += ac.per_tuple;
        }
        let ng = groups.min(input.rows).max(1.0);
        let ncols = info.keys.len() as f64;
        let aggs: Vec<Aggref> = st.aggs.iter().map(|a| a.0.clone()).collect();
        let mut hash = None;
        let est = if let Some(procs) = procs {
            let startup = input.total
                + trans.0
                + trans.1 * input.rows
                + cp.cpu_operator_cost * ncols * input.rows;
            let total = startup + fin * ng + cp.cpu_tuple_cost * ng;
            let entry = self.est.hash_entry_size(&aggs, input.width);
            let (s, t) = cp.hashagg_spill(entry, ng, input.rows, input.width);
            hash = Some(AggHash {
                procs,
                nbuckets: cp.hashagg_buckets(entry, ng, aggs.len()),
                partitions: cp.hash_agg_set_limits(entry, ng).2,
                groups: ng,
                entry,
            });
            Est {
                startup: startup + s,
                total: total + t,
                rows: ng,
                width: input.width,
            }
        } else {
            Est {
                startup: input.startup,
                total: input.total
                    + trans.0
                    + trans.1 * input.rows
                    + cp.cpu_operator_cost * ncols * input.rows
                    + fin * ng
                    + cp.cpu_tuple_cost * ng,
                rows: ng,
                width: input.width,
            }
        };
        Path {
            par_unsafe: child.par_unsafe,
            disabled: child.disabled
                + (sort == Some(0) && !self.en.sort) as u32
                + (hash.is_some() && !self.en.hashagg) as u32,
            est,
            shape: Rc::new(Shape::PartialAgg {
                child: child.shape.clone(),
                info: info.clone(),
                aggs: Rc::new(aggs),
                sort,
                hash,
            }),
            pathkeys,
        }
    }

    /// `make_grouped_join_rel` for join `j` of `r1` and `r2` (by
    /// `restrict`, as `kind`): the grouped join is a grouped input joined
    /// to the other one, else (if useful) a Partial Agg over `j`'s paths,
    /// made once its level is done ([`Self::grouped_level`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn grouped_join(
        &self,
        st: &Setup,
        grouped: &mut HashMap<Mask, Grouped>,
        rels: &[JoinRel],
        (j, r1, r2): (usize, usize, usize),
        restrict: &[usize],
        kind: &Kind,
        ojs: &[Sj],
        semis: &[(usize, &SemiJoin, Mask)],
    ) {
        let g = |r: usize| {
            grouped
                .get(&rels[r].mask)
                .filter(|g| !g.paths.is_empty() && !self.is_dummy(&g.paths))
                .map(|g| (g.rows, g.at.clone()))
        };
        let (g1, g2) = (g(r1), g(r2));
        let jm = rels[j].mask;
        // set_joinrel_size_estimates with grouped input `gi` (never an
        // outer join's nullable side or a semi join's RHS)
        let join_rows = |grows: f64, gi: usize| -> Option<f64> {
            Some(match kind {
                Kind::Inner => {
                    let other = if gi == r1 { r2 } else { r1 };
                    clamp_row_est(
                        grows * rels[other].rows * self.est.selectivity(&self.exprs(restrict), LVL),
                    )
                }
                Kind::Left { a, b, on } if *a == gi => self.est.join_rows(
                    JoinType::Left,
                    grows,
                    rels[*b].rows,
                    &self.exprs(on),
                    &self.exprs(restrict),
                    &BTreeSet::new(),
                    0.0,
                    LVL,
                ),
                Kind::Semi { a, b, jointype, .. } if *a == gi => self.est.join_rows(
                    *jointype,
                    grows,
                    rels[*b].rows,
                    &self.exprs(restrict),
                    &[],
                    &rels[*b].relids,
                    rels[*b].rows,
                    LVL,
                ),
                _ => return None,
            })
        };
        if let std::collections::hash_map::Entry::Vacant(e) = grouped.entry(jm) {
            let order: Vec<usize> = (rels[r1].relids.iter())
                .chain(&rels[r2].relids)
                .copied()
                .collect();
            let Some(info) = self.agg_info(st, &rels[j].relids, &order, rels[j].rows, ojs, semis)
            else {
                return;
            };
            if !info.useful && g1.is_some() == g2.is_some() {
                return;
            }
            let (rows, at) = match (&g1, &g2) {
                (Some((gr, at)), None) => (join_rows(*gr, r1), at.clone()),
                (None, Some((gr, at))) => (join_rows(*gr, r2), at.clone()),
                _ => (Some(info.rows), rels[j].relids.clone()),
            };
            let Some(rows) = rows else { return };
            e.insert(Grouped {
                info: Rc::new(info),
                rows,
                paths: Vec::new(),
                partial: Vec::new(),
                at,
            });
        }
        // joining two grouped relations isn't done
        let (gi, other, at) = match (g1, g2) {
            (Some((_, at)), None) => (r1, r2, at),
            (None, Some((_, at))) => (r2, r1, at),
            _ => return,
        };
        if self.is_dummy(&rels[j].paths) {
            return;
        }
        let Some(rows_here) = join_rows(grouped[&rels[gi].mask].rows, gi) else {
            return;
        };
        let gj = grouped.get_mut(&jm).expect("made above");
        if at != gj.at {
            if !at.is_subset(&gj.at) {
                return;
            }
            gj.at = at;
            gj.rows = rows_here;
        }
        let gpaths = grouped[&rels[gi].mask].paths.clone();
        let gpartial = grouped[&rels[gi].mask].partial.clone();
        let rows = grouped[&jm].rows;
        let safe = rels[j].safe && st.parallel;
        let gj = grouped.get_mut(&jm).expect("made above");
        let mut list = std::mem::take(&mut gj.paths);
        let mut plist = std::mem::take(&mut gj.partial);
        let grels = &rels[gi].relids;
        let jrels = &rels[j].relids;
        // jointype, other side's paths and relids, grouped side outer?,
        // join quals, filter quals
        type Side<'p> = (
            JoinType,
            &'p [Path],
            &'p BTreeSet<usize>,
            bool,
            &'p [usize],
            &'p [usize],
        );
        let mut sides: Vec<Side> = Vec::new();
        let opartial = &rels[other].partial[..];
        let (urels, urows) = match kind {
            Kind::Inner => {
                let o = (&rels[other].paths[..], &rels[other].relids);
                sides.push((JoinType::Inner, o.0, o.1, true, restrict, &[]));
                sides.push((JoinType::Inner, o.0, o.1, false, restrict, &[]));
                (&rels[r2].relids, rels[r2].rows)
            }
            Kind::Left { b, on, .. } => {
                let o = (&rels[*b].paths[..], &rels[*b].relids);
                sides.push((JoinType::Left, o.0, o.1, true, on, restrict));
                sides.push((JoinType::Right, o.0, o.1, false, on, restrict));
                (&rels[*b].relids, cheapest(&rels[*b].paths).est.rows)
            }
            Kind::Semi {
                b,
                jointype,
                full,
                unique,
                ..
            } => {
                // populate_joinrel_with_paths
                let o = (&rels[*b].paths[..], &rels[*b].relids);
                let right = match jointype {
                    JoinType::Semi => JoinType::RightSemi,
                    _ => JoinType::RightAnti,
                };
                if *full {
                    sides.push((*jointype, o.0, o.1, true, restrict, &[]));
                    sides.push((right, o.0, o.1, false, restrict, &[]));
                }
                if let Some(u) = unique {
                    let inner = match full {
                        true => JoinType::UniqueInner,
                        false => JoinType::UniqueInnerPartial,
                    };
                    sides.push((inner, &u.0, o.1, true, restrict, &[]));
                    sides.push((JoinType::UniqueOuter, &u.0, o.1, false, restrict, &[]));
                }
                (&rels[*b].relids, rels[*b].rows)
            }
        };
        for (jointype, opaths, orels, grouped_outer, quals, filter) in sides {
            let factors = match kind {
                Kind::Semi { unique, .. } => {
                    let inner_rows = match (jointype, unique) {
                        (JoinType::UniqueInner, Some(u)) => u.1,
                        _ => urows,
                    };
                    let q = self.exprs(quals);
                    self.est
                        .join_factors(jointype, &q, &[], urels, urows, inner_rows, LVL)
                }
                _ => None,
            };
            let (outer, orl, inner, irl) = if grouped_outer {
                (&gpaths[..], grels, opaths, orels)
            } else {
                (opaths, orels, &gpaths[..], grels)
            };
            let (op, ip) = if grouped_outer {
                (&gpartial[..], opartial)
            } else {
                (opartial, &gpartial[..])
            };
            let s = JoinSides {
                jointype,
                outer,
                orels: orl,
                inner,
                irels: irl,
                jrels,
                quals,
                filter,
                rows,
                rel_rows: rows,
                factors,
                unique: false,
                safe,
                grouped_inner: !grouped_outer,
            };
            let s = self.with_unique(s, urels, urows);
            self.add_paths(&mut list, &s);
            if safe && matches!(kind, Kind::Inner | Kind::Left { .. }) {
                self.add_partial(&mut plist, &s, op, ip);
            }
        }
        let gj = grouped.get_mut(&jm).expect("made above");
        gj.paths = list;
        gj.partial = plist;
    }

    /// After a join level: `generate_grouped_paths` of each of its join
    /// relations whose grouped relation partially aggregates there (not
    /// the top one's: the grouping planner's own paths do that).
    pub(super) fn grouped_level(
        &self,
        st: &Setup,
        g: Option<&mut Grouped>,
        rel: &JoinRel,
        top: bool,
    ) {
        if top {
            return;
        }
        let Some(g) = g else {
            return;
        };
        if g.at != rel.relids || !g.info.useful || !g.paths.is_empty() {
            return;
        }
        if self.is_dummy(&rel.paths) {
            g.paths = dummy_paths(&rel.paths, &rel.relids);
            return;
        }
        let info = g.info.clone();
        g.paths = self.partial_agg_paths(st, &info, &rel.paths, info.rows);
        if rel.safe {
            g.partial = self.partial_grouped(st, &info, &rel.partial);
        }
    }
}

impl Builder<'_> {
    /// The plan of a Partial Agg path: the input columns projected from
    /// `child`, sorted on the keys if `sort`, aggregated (its output: the
    /// input columns, the keys named as their Vars, then each aggregate's
    /// partial state as `(PARTIAL_VARNO, n)`).
    pub(super) fn partial_agg(
        &self,
        child: Plan,
        info: &AggInfo,
        aggs: &[Aggref],
        sort: Option<usize>,
        hash: Option<&AggHash>,
    ) -> Plan {
        let col = |v: &Var| {
            (info.input.iter())
                .position(|x| (x.varno, x.varattno) == (v.varno, v.varattno))
                .expect("a key is an input column")
        };
        let group: Vec<SortKey> = (info.keys.iter())
            .map(|(v, sc, _, _)| match hash {
                Some(_) => SortKey {
                    col: col(v),
                    cmp_proc: 0,
                    opfamily: None,
                    reverse: false,
                    nulls_first: false,
                    collation: Some(v.varcollid),
                },
                None => super::super::sort_key(self.cat, sc, col(v), Some(v.varcollid))
                    .expect("a key's sort operator"),
            })
            .collect();
        let mut input = Plan::Result {
            tlist: info.input.iter().map(|v| Expr::Var(v.clone())).collect(),
            qual: Vec::new(),
            child: Some(Box::new(child)),
        };
        if let Some(presorted) = sort {
            input = Plan::Sort {
                keys: (info.sort_keys().into_iter())
                    .map(|i| group[i].clone())
                    .collect(),
                exprs: Vec::new(),
                presorted,
                child: Box::new(input),
            };
        }
        let mut layout: Vec<(usize, i16)> =
            info.input.iter().map(|v| (v.varno, v.varattno)).collect();
        layout.extend((1..=aggs.len() as i16).map(|j| (PARTIAL_VARNO, j)));
        Plan::Agg {
            group,
            hashed: hash.cloned(),
            aggs: aggs.to_vec(),
            grouping: Vec::new(),
            sets: None,
            layout,
            split: AggSplit::Initial,
            grouped: false,
            has_aggs: true,
            child: Box::new(input),
        }
    }
}

impl Planner<'_, '_> {
    /// The Finalize Aggs over the join search's grouped paths `eager`
    /// (`create_partial_grouping_paths`' eager_agg_rel, then
    /// `add_paths_to_grouping_rel`'s Finalize steps): sorted over the
    /// cheapest one (sorted first) and those sorted on the keys, hashed
    /// over the cheapest. `input`: the cheapest plain input.
    pub(in crate::plan) fn eager_finalize(
        &self,
        input: Option<&Plan>,
        eager: Vec<(Plan, Vec<super::super::indxpath::PathKey>)>,
    ) -> Result<Vec<(Plan, super::super::Sorted)>> {
        let Some((shape, tlist, hashed)) = self.eager_shape(input)? else {
            return Ok(Vec::new());
        };
        let gc = self.group_clause();
        let project = |child: Plan| project(child, &tlist);
        let can_sort = !gc.is_empty() && gc.iter().all(|g| g.sortop != 0);
        let mut out = Vec::new();
        for (i, (plan, keys)) in eager.iter().enumerate() {
            let (presorted, sorted) = self.eager_presorted(keys);
            let incremental = presorted > 0 && self.incremental_sort();
            if !can_sort || !(sorted || i == 0 || incremental) {
                continue;
            }
            let mut child = project(plan.clone());
            if !sorted {
                child = Plan::Sort {
                    keys: shape.group.clone(),
                    exprs: Vec::new(),
                    presorted: if incremental { presorted } else { 0 },
                    child: Box::new(child),
                };
            }
            out.push((shape.finalize(child, None), Some(gc.clone())));
        }
        if let Some(h) = hashed {
            out.push((shape.finalize(project(eager[0].0.clone()), Some(h)), None));
        }
        Ok(out)
    }

    /// The partially grouped rows of grouped paths `eager` themselves (a
    /// partition's, for partial partitionwise aggregation), projected to
    /// [`Self::eager_shape`]'s `tlist`: the cheapest and the sorted ones.
    pub(in crate::plan) fn eager_partial(
        &self,
        tlist: &[Expr],
        eager: &[(Plan, Vec<super::super::indxpath::PathKey>)],
    ) -> Vec<(Plan, super::super::Sorted)> {
        let gc = self.group_clause();
        let mut out = Vec::new();
        for (i, (plan, keys)) in eager.iter().enumerate() {
            let sorted = self.eager_presorted(keys).1;
            if sorted || i == 0 {
                out.push((project(plan.clone(), tlist), sorted.then(|| gc.clone())));
            }
        }
        out
    }

    /// A plain partial grouping `plan` projected to [`Self::eager_shape`]'s
    /// `tlist` (in an Append with grouped paths' rows).
    pub(in crate::plan) fn eager_project(&self, plan: Plan, tlist: &[Expr]) -> Plan {
        project(plan, tlist)
    }

    /// How many of the GROUP BY's pathkeys lead `keys`, and whether all.
    fn eager_presorted(&self, keys: &[super::super::indxpath::PathKey]) -> (usize, bool) {
        use super::super::sort_group_col;
        let q = self.q;
        let needed: Option<Vec<super::super::indxpath::PathKey>> = (self.group_clause().iter())
            .map(|sc| {
                let e = &q.target_list[sort_group_col(&q.target_list, sc)].expr;
                super::super::keyed(self.cat, &q.target_list, sc, e).map(|k| k.0)
            })
            .collect();
        let nd = needed.as_deref().unwrap_or_default();
        let presorted = nd.iter().zip(keys).take_while(|(a, b)| a == b).count();
        (presorted, needed.is_some() && presorted == nd.len())
    }

    /// The Finalize Agg over partially grouped rows of the grouped
    /// relations' target (`RelAggInfo.target`: the group keys, the columns
    /// the projection reads outside aggregates, the states): its shape,
    /// the target over the plain grouping's columns, and its hashing.
    pub(in crate::plan) fn eager_shape(&self, input: Option<&Plan>) -> Result<Option<EagerShape>> {
        use super::super::partagg::to_partial;
        use super::super::sort_group_col;
        let q = self.q;
        let gc = self.group_clause();
        let template = self.agg_one(&gc, input.cloned(), Vec::new(), (&[], true), true)?;
        let hashed = template.iter().find_map(|(p, _)| match p {
            Plan::Result { child: Some(c), .. } => match &**c {
                Plan::Agg {
                    hashed: Some(h), ..
                } => Some(h.clone()),
                _ => None,
            },
            _ => None,
        });
        let Some((_, mut shape)) = template.into_iter().find_map(|(p, _)| to_partial(p)) else {
            return Ok(None);
        };
        // the grouped paths' partial states are the aggregates in this order
        let mut aggs: Vec<Aggref> = Vec::new();
        for e in (q.target_list.iter().map(|t| &t.expr)).chain(&q.having_qual) {
            walk_expr(e, 0, &mut |e, _| {
                if let Expr::Aggref(a) = e
                    && a.agglevelsup == 0
                {
                    if !aggs.contains(a) {
                        aggs.push((**a).clone());
                    }
                    return false;
                }
                true
            });
        }
        if aggs != shape.aggs {
            return Ok(None);
        }
        // the Finalize Agg's input: the group keys (in agg_one's order),
        // the columns the projection reads outside aggregates, the states
        let mut order: Vec<usize> = (0..gc.len()).collect();
        order.sort_by_key(|&i| sort_group_col(&q.target_list, &gc[i]));
        let mut tlist: Vec<Expr> = (order.iter())
            .map(|&i| {
                q.target_list[sort_group_col(&q.target_list, &gc[i])]
                    .expr
                    .clone()
            })
            .collect();
        let k = tlist.len();
        let n = shape.aggs.len();
        let nin = shape.layout.len() - n;
        let used: Vec<(usize, i16)> = (shape.tlist.iter().chain(&shape.qual))
            .flat_map(|e| e.vars())
            .map(|v| (v.varno, v.varattno))
            .collect();
        let keep: Vec<(usize, i16)> = (shape.layout[k..nin].iter())
            .filter(|c| used.contains(c))
            .copied()
            .collect();
        for &(r, a) in &keep {
            let v = (q.target_list.iter().map(|t| &t.expr))
                .chain(&q.having_qual)
                .flat_map(|e| e.vars())
                .find(|v| (v.varno, v.varattno) == (r, a))
                .cloned();
            match v {
                Some(v) => tlist.push(Expr::Var(v)),
                None => return Ok(None),
            }
        }
        for (j, a) in shape.aggs.iter().enumerate() {
            tlist.push(crate::analyze::var(
                PARTIAL_VARNO,
                j as i16 + 1,
                a.aggtype,
                -1,
                a.aggcollid,
            ));
        }
        let mut layout: Vec<(usize, i16)> = shape.layout[..k].to_vec();
        layout.extend(&keep);
        layout.extend_from_slice(&shape.layout[nin..]);
        shape.layout = layout;
        Ok(Some((shape, tlist, hashed)))
    }
}

/// The Finalize input's projection `tlist` over `plan`; below a Gather (and
/// a Sort under it), so the workers do it (`apply_scanjoin_target_to_paths`).
fn project(plan: Plan, tlist: &[Expr]) -> Plan {
    let result = |child: Plan| Plan::Result {
        tlist: tlist.to_vec(),
        qual: Vec::new(),
        child: Some(Box::new(child)),
    };
    // sort keys over `child`'s columns, as the projection's columns
    let remap = |keys: &[SortKey], child: &Plan| -> Option<Vec<SortKey>> {
        let layout = child.layout();
        (keys.iter())
            .map(|k| {
                let name = layout.get(k.col)?;
                let col = (tlist.iter())
                    .position(|e| matches!(e, Expr::Var(v) if (v.varno, v.varattno) == *name))?;
                Some(SortKey { col, ..k.clone() })
            })
            .collect()
    };
    let Plan::Gather {
        child,
        workers,
        single_copy,
        invisible,
        merge,
        exprs: gexprs,
        rows,
    } = plan
    else {
        return result(plan);
    };
    let sort = match &*child {
        Plan::Sort {
            keys, exprs, child, ..
        } if exprs.is_empty() => remap(keys, child).map(Some),
        Plan::Sort { .. } => None,
        _ => Some(None),
    };
    let (Some(merge_keys), Some(sort)) = (remap(&merge, &child), sort) else {
        return result(Plan::Gather {
            child,
            workers,
            single_copy,
            invisible,
            merge,
            exprs: gexprs,
            rows,
        });
    };
    let child = match (sort, *child) {
        (
            Some(keys),
            Plan::Sort {
                exprs,
                presorted,
                child,
                ..
            },
        ) => Plan::Sort {
            keys,
            exprs,
            presorted,
            child: Box::new(result(*child)),
        },
        (_, c) => result(c),
    };
    Plan::Gather {
        child: Box::new(child),
        workers,
        single_copy,
        invisible,
        merge: merge_keys,
        exprs: gexprs,
        rows,
    }
}
