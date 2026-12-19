//! Partitionwise aggregation (planner.c `create_partitionwise_grouping_paths`,
//! `group_by_has_partkey`; allpaths.c `add_paths_to_append_rel` over the
//! child grouped rels): a grouped query over a lone partitioned table (or a
//! partitionwise join, its child joins as the partitions) is also planned as an Append of each partition's grouping (all of it when
//! the GROUP BY has the partition key, else Partial Aggs finalized above).
//!
//! Each partition's grouping is planned by [`super::Planner::agg_one`] over
//! its scan projected to the parent's columns, and then its expressions are
//! translated to the partition's (`adjust_appendrel_attrs`).
//!
//! With parallel query, a Parallel Append of the full groupings (also
//! sorted for the ORDER BY and Gather Merged), or of Partial Aggs over the
//! partitions' partial scans, is Gathered; each partition's own grouping
//! may be parallel too (a Gather under its Finalize).
//!
//! Child joins' grouped paths (eager aggregation) are grouped like the
//! partitions' plain ones.
//!
//! Sub-partitioned child joins are expanded into their own child joins
//! (create_ordinary_grouping_paths recursing), their grouped paths too.
//!
//! ponytail: no parallel paths over partitionwise joins.

use super::inherit::{child_attno, translate};
use super::{PARTIAL_VARNO, Sorted, sort_group_col, sort_key};
use crate::nodes::*;
use errors::Result;

/// `group_by_has_partkey`: every partition key column of the table at
/// range table index `rti` is one of `groups` (under the key's collation).
fn group_by_has_partkey(groups: &[Expr], rti: usize, key: &crate::partition::PartKey) -> bool {
    key.cols.iter().all(|k| {
        let pe = match &k.expr {
            Some(e) => {
                let mut e = e.clone();
                super::inherit::set_varno(&mut e, rti);
                e
            }
            None => crate::analyze::var(rti, k.attnum, k.typid, k.typmod, k.typcoll),
        };
        groups.iter().any(|g| {
            let coll = g.collation();
            let g: &Expr = match g {
                Expr::Relabel(r) => &r.arg,
                g => g,
            };
            // (equal() but for the Vars' locations)
            strip_loc(g) == strip_loc(&pe) && (k.collation == 0 || coll == 0 || k.collation == coll)
        })
    })
}

/// A member scan's candidate groupings (full, else partial).
type LeafCands<'x> = &'x dyn Fn(&Plan, bool) -> Result<Vec<(Plan, Sorted)>>;

impl super::Planner<'_, '_> {
    /// Whether a table partitioned below top table `relid` (range table
    /// index `rti`) isn't grouped by its own partition key (`groups`: the
    /// GROUP BY over the top table); stock then mixes full and partial
    /// levels.
    fn mixed_levels(
        &self,
        rti: usize,
        relid: storage::Oid,
        groups: &[Expr],
        desc: &crate::partition::PartDesc,
    ) -> Result<bool> {
        for (&oid, &leaf) in desc.oids.iter().zip(&desc.is_leaf) {
            if leaf {
                continue;
            }
            // (its columns under a range table index of its own)
            let c = InhChild {
                rti: usize::MAX / 4,
                relid: oid,
                attmap: super::inherit::translation(self.cat, relid, oid)?,
                exprs: Vec::new(),
            };
            let tg: Vec<Expr> = (groups.iter())
                .map(|g| {
                    let mut g = g.clone();
                    translate(&mut g, rti, &c);
                    g
                })
                .collect();
            let key = crate::partition::part_key(self.cat, oid)?;
            let sub = crate::partition::part_desc(self.cat, &key, oid)?;
            if !group_by_has_partkey(&tg, c.rti, &key)
                || self.mixed_levels(rti, relid, groups, &sub)?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The partitionwise plans of a grouped query over a lone partitioned
    /// table: an Append (and a Merge Append, when each partition's grouping
    /// can come sorted) of the partitions' groupings, Partial Aggs
    /// finalized above it when the GROUP BY lacks the partition key.
    pub(super) fn partitionwise_agg(
        &self,
        input: Option<&Plan>,
        top_quals: &[Expr],
    ) -> Result<Vec<(Plan, Sorted)>> {
        let q = self.q;
        let Some(env) = self.g.env else {
            return Ok(Vec::new());
        };
        if !env.enable.partitionwise_aggregate
            || !q.grouping_sets.is_empty()
            || !(q.has_aggs || !q.group_clause.is_empty())
            || q.target_list.iter().any(|t| super::has_srf(&t.expr))
        {
            return Ok(Vec::new());
        }
        let Some(Plan::Append {
            children,
            apprelid,
            cols,
            merge,
            parallel: 0,
            ..
        }) = input
        else {
            return self.join_pw_agg(input, top_quals);
        };
        let rti = *apprelid;
        if rti == 0 {
            return self.join_pw_agg(input, top_quals);
        }
        if !merge.is_empty() {
            return Ok(Vec::new());
        }
        let RteKind::Relation {
            relid,
            relkind: b'p',
            ..
        } = q.rte(rti).kind
        else {
            return Ok(Vec::new());
        };
        let key = crate::partition::part_key(self.cat, relid)?;
        let desc = crate::partition::part_desc(self.cat, &key, relid)?;
        let groups: Vec<Expr> = (q.group_clause.iter())
            .map(|sc| {
                q.target_list[sort_group_col(&q.target_list, sc)]
                    .expr
                    .clone()
            })
            .collect();
        let full = group_by_has_partkey(&groups, rti, &key);
        // Sub-partitioned tables: stock's Appends flatten into one when
        // every level groups fully, or the top one partially; a level
        // below a full one that groups partially is finalized on its own
        // (create_ordinary_grouping_paths' patype per child)
        let mixed = full && self.mixed_levels(rti, relid, &groups, &desc)?;
        if !full && !self.can_partial_agg_pw() {
            return Ok(Vec::new());
        }
        let Some(members) = self.inh.get(&rti) else {
            return Ok(Vec::new());
        };
        let gc = self.group_clause();
        let par_ok = self.parallel_groups_ok();
        // a member's candidate groupings (partial ones when not `full`)
        let leaf_cands = |child: &Plan, full: bool| -> Result<Vec<(Plan, Sorted)>> {
            // (a member computing the whole-row PlaceHolderVar: its
            // scan's projection)
            let (child, ptl) = match child {
                Plan::Result {
                    tlist,
                    qual,
                    child: Some(s),
                } if qual.is_empty() && scan_rti(s).is_some() => (&**s, Some(tlist)),
                c => (c, None),
            };
            let Some(c) = scan_rti(child).and_then(|r| members.iter().find(|m| m.rti == r)) else {
                return Ok(Vec::new());
            };
            let proj = |child: &Plan| Plan::Project {
                tlist: ptl.cloned().unwrap_or_else(|| {
                    (cols.iter())
                        .map(|&a| {
                            let att = self.cat.attribute(c.relid, child_attno(c, a));
                            crate::analyze::var(
                                c.rti,
                                child_attno(c, a),
                                att.map_or(0, |a| a.atttypid),
                                att.map_or(-1, |a| a.atttypmod),
                                att.map_or(0, |a| a.attcollation),
                            )
                        })
                        .collect()
                }),
                layout: cols.iter().map(|&a| (rti, a)).collect(),
                child: Box::new(child.clone()),
            };
            // (a foreign partition's scan sorted on the grouping too:
            // add_paths_with_pathkeys_for_rel, query_pathkeys)
            let (gk, _) = self.group_pathkeys();
            let mut inputs = vec![(proj(child), &[][..], true)];
            if !gk.is_empty() {
                let mut keys = gk.clone();
                keys.iter_mut().for_each(|k| translate(&mut k.expr, rti, c));
                if let Some(s) = self.foreign_sorted_scan(c.rti, child, &keys) {
                    inputs.push((proj(&s), &gk[..], false));
                }
            }
            let mut cands = Vec::new();
            for (plan, sorted) in (inputs.into_iter())
                .map(|(p, keys, cheapest)| {
                    self.agg_one(&gc, Some(p), top_quals.to_vec(), (keys, cheapest), cheapest)
                })
                .collect::<Result<Vec<_>>>()?
                .into_iter()
                .flatten()
            {
                let plan = if full {
                    plan
                } else {
                    match to_partial(plan) {
                        Some((p, _)) => p,
                        None => continue,
                    }
                };
                cands.push((plan, sorted));
            }
            // the partition's own parallel grouping: Partial Aggs over its
            // partial scan, Gathered and finalized (create_ordinary_grouping_paths)
            if full
                && par_ok
                && let Some(p) = self.member_partial(rti, c, child)?
            {
                let parts =
                    self.agg_one(&gc, Some(proj(&p)), top_quals.to_vec(), (&[], true), true)?;
                let parts: Vec<(Plan, Shape)> = parts
                    .into_iter()
                    .filter_map(|(p, _)| to_partial(p))
                    .collect();
                let hashed = parts.iter().find_map(|(p, _)| match p {
                    Plan::Agg {
                        hashed: Some(h), ..
                    } => Some(h.clone()),
                    _ => None,
                });
                if let Some((_, shape)) = parts.first() {
                    let best = self.cheapest_plan(parts.iter().map(|p| p.0.clone()).collect());
                    let workers = crate::explain::partial_workers(&p);
                    cands.extend(gather_final(best, workers, shape, &gc, hashed));
                }
            }
            for (p, _) in &mut cands {
                translate_plan(p, &[(rti, c.clone())]);
            }
            // the partition's grouping done by its foreign server
            // (GetForeignUpperPaths of the child grouped rel)
            if full && super::is_foreign_leaf(child) {
                let tr = |e: &Expr| {
                    let mut e = e.clone();
                    translate(&mut e, rti, c);
                    e
                };
                let tl: Vec<TargetEntry> = (q.target_list.iter())
                    .map(|t| TargetEntry {
                        expr: tr(&t.expr),
                        ..t.clone()
                    })
                    .collect();
                let having = q.having_qual.as_ref().map(tr);
                let p = self.foreign_group_of(child, &tl, having.as_ref(), top_quals);
                cands.extend(p.map(|p| (p, None)));
            }
            Ok(cands)
        };
        // per partition: its candidate groupings
        let mut per: Vec<Vec<(Plan, Sorted)>> = Vec::new();
        if !mixed {
            for child in children {
                per.push(leaf_cands(child, full)?);
            }
        }
        // (the member scans among `children`, by table)
        let scan_of = |o: storage::Oid| {
            (children.iter()).find(|ch| {
                scan_rti(ch).is_some_and(|r| members.iter().any(|m| m.rti == r && m.relid == o))
            })
        };
        for (&oid, &leaf) in desc.oids.iter().zip(&desc.is_leaf).filter(|_| mixed) {
            if leaf {
                if let Some(ch) = scan_of(oid) {
                    per.push(leaf_cands(ch, true)?);
                }
                continue;
            }
            let mids = self.inh_mid.get(&rti).map_or(&[][..], |m| &m[..]);
            let Some(x) = mids.iter().find(|m| m.relid == oid) else {
                continue;
            };
            let leaves: Vec<&Plan> = (super::inherit::partition_leaves(self.cat, oid)?.into_iter())
                .filter_map(scan_of)
                .collect();
            if leaves.is_empty() {
                continue;
            }
            let xgroups: Vec<Expr> = (groups.iter())
                .map(|g| {
                    let mut g = g.clone();
                    translate(&mut g, rti, x);
                    g
                })
                .collect();
            let xkey = crate::partition::part_key(self.cat, oid)?;
            let xdesc = crate::partition::part_desc(self.cat, &xkey, oid)?;
            if group_by_has_partkey(&xgroups, x.rti, &xkey) {
                // ponytail: a full level below a partial one below a full one
                if self.mixed_levels(rti, relid, &groups, &xdesc)? {
                    return Ok(Vec::new());
                }
                for ch in leaves {
                    per.push(leaf_cands(ch, true)?);
                }
                continue;
            }
            let Some(first) = scan_rti(leaves[0]).and_then(|r| members.iter().find(|m| m.rti == r))
            else {
                return Ok(Vec::new());
            };
            let cands =
                self.partial_level(x, first, &leaves, cols, rti, &gc, top_quals, &leaf_cands)?;
            per.push(cands);
        }
        // the partially grouped rel's partial paths (parallel): each
        // partition's Partial Agg over its partial scan
        let env = self.g.env.unwrap();
        let pper: Option<Vec<Plan>> = (!mixed
            && self.g.parallel_ok
            && env.par.max_workers_per_gather > 0
            && self.can_partial_agg())
        .then(|| {
            (children.iter())
                .map(|child| {
                    let c = scan_rti(child).and_then(|r| members.iter().find(|m| m.rti == r))?;
                    let p = self.member_partial(rti, c, child).ok()??;
                    let cands: Vec<Plan> = leaf_cands(&p, false)
                        .ok()?
                        .into_iter()
                        .map(|c| c.0)
                        .collect();
                    (!cands.is_empty()).then(|| self.cheapest_plan(cands))
                })
                .collect()
        })
        .flatten();
        self.pw_agg_paths(per, full, &gc, input, top_quals, pper, None)
    }

    /// The partitionwise plans of a grouped query over a partitionwise
    /// join (`create_partitionwise_grouping_paths` over a partitioned join
    /// rel): `pw_input`'s child joins grouped like a partitioned table's
    /// partitions.
    fn join_pw_agg(&self, input: Option<&Plan>, top_quals: &[Expr]) -> Result<Vec<(Plan, Sorted)>> {
        let q = self.q;
        let Some((Plan::Append { children, .. }, keys, colls, eager)) = &self.pw_input else {
            return Ok(Vec::new());
        };
        // (each child join's grouped plans, unless its children were
        // flattened into it)
        let eager = (eager.len() == children.len() && top_quals.is_empty()).then_some(eager);
        let groups: Vec<Expr> = (q.group_clause.iter())
            .map(|sc| {
                q.target_list[sort_group_col(&q.target_list, sc)]
                    .expr
                    .clone()
            })
            .collect();
        // group_by_has_partkey over the join's partexprs
        let full = keys.iter().zip(colls).all(|(ks, &kc)| {
            ks.iter().any(|k| {
                groups.iter().any(|g| {
                    let coll = g.collation();
                    let g: &Expr = match g {
                        Expr::Relabel(r) => &r.arg,
                        g => g,
                    };
                    strip_loc(g) == strip_loc(k) && (kc == 0 || coll == 0 || kc == coll)
                })
            })
        });
        if !full && !self.can_partial_agg_pw() {
            return Ok(Vec::new());
        }
        let gc = self.group_clause();
        // (partial: with grouped paths, every partition's partial rows are
        // the grouped target, the Finalize Agg over that)
        let reduced = match eager {
            Some(e) if !full && e.iter().any(|c| !c.is_empty()) => self.eager_shape(input)?,
            _ => None,
        };
        let mut per = Vec::new();
        for (ci, child) in children.iter().enumerate() {
            // (each child join projected to the parent join's columns)
            let Plan::Project { tlist, layout, .. } = child else {
                return Ok(Vec::new());
            };
            let mut map: Vec<(usize, InhChild)> = Vec::new();
            for (&(r, _), e) in layout.iter().zip(tlist) {
                let Expr::Var(v) = e else {
                    return Ok(Vec::new());
                };
                if v.varno == r || map.iter().any(|m| m.0 == r) {
                    continue;
                }
                let (pr, cr) = (q.rte_relid(r), q.rte_relid(v.varno));
                map.push((
                    r,
                    InhChild {
                        rti: v.varno,
                        relid: cr,
                        attmap: super::inherit::translation(self.cat, pr, cr)?,
                        exprs: Vec::new(),
                    },
                ));
            }
            let mut cands = Vec::new();
            for (mut plan, sorted) in self.agg_one(
                &gc,
                Some(child.clone()),
                top_quals.to_vec(),
                (&[], true),
                true,
            )? {
                if !full {
                    match to_partial(plan) {
                        Some((p, _)) => plan = p,
                        None => continue,
                    }
                    if let Some((_, tlist, _)) = &reduced {
                        plan = self.eager_project(plan, tlist);
                    }
                }
                translate_plan(&mut plan, &map);
                cands.push((plan, sorted));
            }
            // its grouped rel's paths: Finalize Aggs over them, or (partial)
            // themselves (create_partial_grouping_paths' eager_agg_rel)
            if let Some(e) = eager.map(|e| &e[ci]).filter(|e| !e.is_empty()) {
                let more = match &reduced {
                    Some((_, tlist, _)) => self.eager_partial(tlist, e),
                    None if full => self.eager_finalize(Some(child), e.clone())?,
                    None => Vec::new(),
                };
                for (mut plan, sorted) in more {
                    translate_plan(&mut plan, &map);
                    cands.push((plan, sorted));
                }
            }
            per.push(cands);
        }
        let shape = reduced.map(|r| r.0);
        self.pw_agg_paths(per, full, &gc, input, top_quals, None, shape)
    }

    /// The Append (and Merge Append) of the partitions' groupings `per`
    /// (Partial Aggs finalized above it when not `full`; `input`: the
    /// grouping's input over the parent's columns); `pper`: each
    /// partition's partial Partial Agg, for a Parallel Append of them
    /// gathered and finalized.
    #[allow(clippy::too_many_arguments)]
    fn pw_agg_paths(
        &self,
        per: Vec<Vec<(Plan, Sorted)>>,
        full: bool,
        gc: &[SortGroupClause],
        input: Option<&Plan>,
        top_quals: &[Expr],
        pper: Option<Vec<Plan>>,
        shape: Option<Shape>,
    ) -> Result<Vec<(Plan, Sorted)>> {
        if per.is_empty() || per.iter().any(|c| c.is_empty()) {
            return Ok(Vec::new());
        }
        let mut out = self.pw_agg_plans(&per, full, gc, input, top_quals, shape)?;
        if let Some(pp) = pper {
            out.extend(self.parallel_pw_agg(pp, &per, gc, input, top_quals)?);
        }
        Ok(out)
    }

    /// `gather_grouping_paths` of the partially grouped rel whose partial
    /// path is a Parallel Append of the partitions' Partial Aggs `pp`
    /// (add_paths_to_append_rel), then the Finalize Aggs.
    fn parallel_pw_agg(
        &self,
        pp: Vec<Plan>,
        per: &[Vec<(Plan, Sorted)>],
        gc: &[SortGroupClause],
        input: Option<&Plan>,
        top_quals: &[Expr],
    ) -> Result<Vec<(Plan, Sorted)>> {
        let mut out = Vec::new();
        let (Some(env), Some(est)) = (self.g.env, self.estimator()) else {
            return Ok(out);
        };
        let template = self.agg_one(gc, input.cloned(), top_quals.to_vec(), (&[], true), true)?;
        let Some((_, shape)) = template.into_iter().find_map(|(p, _)| to_partial(p)) else {
            return Ok(out);
        };
        let (append, workers) = partial_append(env, &est, pp);
        let hashed = per.iter().flatten().find_map(|(p, _)| match p {
            Plan::Agg {
                hashed: Some(h), ..
            } => Some(h.clone()),
            _ => None,
        });
        out.extend(gather_final(append, workers, &shape, gc, hashed));
        Ok(out)
    }

    /// [`Self::pw_agg_paths`]' serial plans.
    fn pw_agg_plans(
        &self,
        per: &[Vec<(Plan, Sorted)>],
        full: bool,
        gc: &[SortGroupClause],
        input: Option<&Plan>,
        top_quals: &[Expr],
        shape: Option<Shape>,
    ) -> Result<Vec<(Plan, Sorted)>> {
        let q = self.q;
        // allpaths.c add_paths_to_append_rel: the cheapest of each, and
        // generate_orderedappend_paths: the sorted ones merged
        let cheapest: Vec<Plan> = (per.iter())
            .map(|cs| self.cheapest_plan(cs.iter().map(|c| c.0.clone()).collect()))
            .collect();
        let sorted: Option<Vec<Plan>> = (per.iter())
            .map(|cs| {
                let s: Vec<Plan> = (cs.iter())
                    .filter(|c| c.1.as_deref() == Some(gc))
                    .map(|c| c.0.clone())
                    .collect();
                (!s.is_empty()).then(|| self.cheapest_plan(s))
            })
            .collect();
        let append = |children: Vec<Plan>, merge: Vec<SortKey>| Plan::Append {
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
        };
        let mut out = Vec::new();
        let can_sort = !gc.is_empty() && gc.iter().all(|g| g.sortop != 0);
        // (the grouped rows as the top projection's input)
        let pass = |child: Plan| Plan::Result {
            tlist: (q.target_list.iter().enumerate())
                .map(|(i, t)| {
                    let e = &t.expr;
                    crate::analyze::var(
                        RESULT_VARNO,
                        i as i16 + 1,
                        e.typ(),
                        e.typmod(),
                        e.collation(),
                    )
                })
                .collect(),
            qual: Vec::new(),
            child: Some(Box::new(child)),
        };
        if full {
            // (get_cheapest_parallel_safe_total_inner of each partition)
            let safe: Option<Vec<Plan>> = (per.iter())
                .map(|cs| {
                    let s: Vec<Plan> = (cs.iter())
                        .filter(|c| super::parallel::plan_safe(self.cat, &c.0))
                        .map(|c| c.0.clone())
                        .collect();
                    (!s.is_empty()).then(|| self.cheapest_plan(s))
                })
                .collect();
            if let Some((app, workers)) = safe.and_then(|s| self.parallel_append(&s)) {
                let gather = |child: Plan, merge: Vec<SortKey>| Plan::Gather {
                    workers,
                    child: Box::new(child),
                    single_copy: false,
                    invisible: false,
                    merge,
                    exprs: Vec::new(),
                    rows: None,
                };
                // create_ordered_paths: the partial path sorted by the
                // ORDER BY in the workers, Gather Merged
                if !q.sort_clause.is_empty()
                    && q.distinct_clause.is_empty()
                    && !q.has_window_funcs
                    && q.sort_clause.iter().all(|sc| sc.sortop != 0)
                {
                    let keys = (q.sort_clause.iter())
                        .map(|sc| {
                            let col = sort_group_col(&q.target_list, sc);
                            let coll = q.target_list[col].expr.collation();
                            sort_key(self.cat, sc, col, Some(coll))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let sort = Plan::Sort {
                        keys: keys.clone(),
                        exprs: Vec::new(),
                        presorted: 0,
                        child: Box::new(app.clone()),
                    };
                    out.push((pass(gather(sort, keys)), Some(q.sort_clause.clone())));
                }
                out.push((pass(gather(app, Vec::new())), None));
            }
            out.push((pass(append(cheapest, Vec::new())), None));
            if let Some(s) = sorted.filter(|_| can_sort) {
                // the merge keys: the group columns among the outputs
                let keys = (gc.iter())
                    .map(|sc| {
                        let col = sort_group_col(&q.target_list, sc);
                        let coll = q.target_list[col].expr.collation();
                        sort_key(self.cat, sc, col, Some(coll))
                    })
                    .collect::<Result<Vec<_>>>()?;
                out.push((pass(append(s, keys)), Some(gc.to_vec())));
            }
            return Ok(out);
        }
        // Finalize over the Append of partial groupings (as parallel.rs)
        let shape = match shape {
            Some(s) => s,
            None => {
                let template =
                    self.agg_one(gc, input.cloned(), top_quals.to_vec(), (&[], true), true)?;
                let Some((_, shape)) = template.into_iter().find_map(|(p, _)| to_partial(p)) else {
                    return Ok(Vec::new());
                };
                shape
            }
        };
        let group = shape.group.clone();
        // (a partial grouping may be projected to the grouped target)
        let hashed = per[0].iter().find_map(|(p, _)| match p {
            Plan::Result { child: Some(c), .. } => match &**c {
                Plan::Agg {
                    hashed: Some(h), ..
                } => Some(h.clone()),
                _ => None,
            },
            Plan::Agg {
                hashed: Some(h), ..
            } => Some(h.clone()),
            _ => None,
        });
        if group.is_empty() {
            out.push((
                shape.finalize(append(cheapest, Vec::new()), None),
                Some(Vec::new()),
            ));
            return Ok(out);
        }
        if can_sort {
            let sort = |child: Plan| Plan::Sort {
                keys: group.clone(),
                exprs: Vec::new(),
                presorted: 0,
                child: Box::new(child),
            };
            if let Some(s) = sorted {
                out.push((
                    shape.finalize(append(s, group.clone()), None),
                    Some(gc.to_vec()),
                ));
            }
            out.push((
                shape.finalize(sort(append(cheapest.clone(), Vec::new())), None),
                Some(gc.to_vec()),
            ));
        }
        if let Some(h) = hashed {
            out.push((shape.finalize(append(cheapest, Vec::new()), Some(h)), None));
        }
        Ok(out)
    }

    /// add_paths_to_append_rel's Parallel Append of the fully grouped
    /// partitions' cheapest (non-partial) plans (the grouped rel's partial
    /// path), and its workers.
    fn parallel_append(&self, children: &[Plan]) -> Option<(Plan, u32)> {
        let env = self.g.env?;
        let q = self.q;
        let max = env.par.max_workers_per_gather;
        let upper = (q.target_list.iter().map(|t| &t.expr)).chain(&q.having_qual);
        if !self.g.parallel_ok
            || !env.par.append
            || max == 0
            || !super::parallel::safe(self.cat, upper)
            || !children
                .iter()
                .all(|c| super::parallel::plan_safe(self.cat, c))
        {
            return None;
        }
        // create_append_path: non-partial children by total cost, descending
        let est = self.estimator()?;
        let mut kids: Vec<(f64, &Plan)> = (children.iter())
            .map(|c| (est.est(c, super::LVL).total, c))
            .collect();
        kids.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        // pg_leftmost_one_pos32(# children) + 1
        let workers = (u32::BITS - (children.len() as u32).leading_zeros()).min(max);
        let append = Plan::Append {
            children: kids.into_iter().map(|k| k.1.clone()).collect(),
            apprelid: 0,
            relid: 0,
            cols: Vec::new(),
            exprs: Vec::new(),
            prune: Vec::new(),
            merge: Vec::new(),
            ordered: false,
            parallel: workers,
            aware: Some(children.len()),
        };
        Some((append, workers))
    }

    /// The groupings of sub-partitioned partition `x` (over top table
    /// `rti`'s columns; `leaves`: its leaves' scans, projecting `cols`)
    /// when its partitions group partially: a full grouping over its
    /// Append, and Finalize Aggs over an Append of its leaves' Partial
    /// Aggs (`first`: the first leaf's member;
    /// `create_partitionwise_grouping_paths` with
    /// `PARTITIONWISE_AGGREGATE_PARTIAL`, the child grouped rel's paths).
    #[allow(clippy::too_many_arguments)]
    fn partial_level(
        &self,
        x: &InhChild,
        first: &InhChild,
        leaves: &[&Plan],
        cols: &[i16],
        rti: usize,
        gc: &[SortGroupClause],
        top_quals: &[Expr],
        leaf_cands: LeafCands,
    ) -> Result<Vec<(Plan, Sorted)>> {
        let xcols: Vec<i16> = cols.iter().map(|&a| child_attno(x, a)).collect();
        let xapp = Plan::Append {
            children: leaves.iter().map(|&p| p.clone()).collect(),
            apprelid: x.rti,
            relid: x.relid,
            cols: xcols,
            prune: Vec::new(),
            merge: Vec::new(),
            exprs: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        };
        let proj = Plan::Project {
            tlist: (cols.iter())
                .map(|&a| {
                    let att = self.cat.attribute(x.relid, child_attno(x, a));
                    crate::analyze::var(
                        x.rti,
                        child_attno(x, a),
                        att.map_or(0, |a| a.atttypid),
                        att.map_or(-1, |a| a.atttypmod),
                        att.map_or(0, |a| a.attcollation),
                    )
                })
                .collect(),
            layout: cols.iter().map(|&a| (rti, a)).collect(),
            child: Box::new(xapp),
        };
        let mut out = self.agg_one(gc, Some(proj), top_quals.to_vec(), (&[], true), true)?;
        let shape = (out.iter()).find_map(|(p, _)| to_partial(p.clone()).map(|s| s.1));
        for (p, _) in &mut out {
            translate_plan(p, &[(rti, x.clone())]);
        }
        let shape = match shape {
            Some(s) if self.can_partial_agg_pw() => s,
            _ => return Ok(out),
        };
        let nfull = out.len();
        let mut per = Vec::new();
        for &l in leaves {
            let cs = leaf_cands(l, false)?;
            if cs.is_empty() {
                return Ok(Vec::new());
            }
            per.push(cs);
        }
        let cheapest: Vec<Plan> = (per.iter())
            .map(|cs| self.cheapest_plan(cs.iter().map(|c| c.0.clone()).collect()))
            .collect();
        let sorted: Option<Vec<Plan>> = (per.iter())
            .map(|cs| {
                let s: Vec<Plan> = (cs.iter())
                    .filter(|c| c.1.as_deref() == Some(gc))
                    .map(|c| c.0.clone())
                    .collect();
                (!s.is_empty()).then(|| self.cheapest_plan(s))
            })
            .collect();
        // (its relids: the child grouped rel's, `apprelids`)
        let append = |children: Vec<Plan>, merge: Vec<SortKey>| Plan::Append {
            children,
            apprelid: 0,
            relid: x.relid,
            cols: vec![x.rti as i16],
            prune: Vec::new(),
            merge,
            exprs: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        };
        let group = shape.group.clone();
        let hashed = per[0].iter().find_map(|(p, _)| match p {
            Plan::Agg {
                hashed: Some(h), ..
            } => Some(h.clone()),
            _ => None,
        });
        if gc.iter().all(|g| g.sortop != 0) && !group.is_empty() {
            if let Some(s) = sorted {
                out.push((
                    shape.finalize(append(s, group.clone()), None),
                    Some(gc.to_vec()),
                ));
            }
            let sort = Plan::Sort {
                keys: group.clone(),
                exprs: Vec::new(),
                presorted: 0,
                child: Box::new(append(cheapest.clone(), Vec::new())),
            };
            out.push((shape.finalize(sort, None), Some(gc.to_vec())));
        }
        if let Some(h) = hashed.clone() {
            out.push((shape.finalize(append(cheapest, Vec::new()), Some(h)), None));
        }
        // the partially grouped rel's partial path: a Parallel Append of
        // the leaves' Partial Aggs over their partial scans, Gathered
        let members = self.inh.get(&rti).map_or(&[][..], |m| &m[..]);
        let pp: Option<Vec<Plan>> = self
            .parallel_groups_ok()
            .then(|| {
                (leaves.iter())
                    .map(|&l| {
                        let c = scan_rti(l).and_then(|r| members.iter().find(|m| m.rti == r))?;
                        let p = self.member_partial(rti, c, l).ok()??;
                        let cands: Vec<Plan> = leaf_cands(&p, false)
                            .ok()?
                            .into_iter()
                            .map(|c| c.0)
                            .collect();
                        (!cands.is_empty()).then(|| self.cheapest_plan(cands))
                    })
                    .collect()
            })
            .flatten();
        if let (Some(pp), Some(env), Some(est)) = (pp, self.g.env, self.estimator()) {
            let (mut app, workers) = partial_append(env, &est, pp);
            if let Plan::Append { relid, cols, .. } = &mut app {
                *relid = x.relid;
                *cols = vec![x.rti as i16];
            }
            out.extend(gather_final(app, workers, &shape, gc, hashed));
        }
        // (a Finalize Agg's expressions show as over its first input's:
        // the first leaf's)
        for (p, _) in &mut out[nfull..] {
            translate_plan(p, &[(rti, first.clone())]);
        }
        Ok(out)
    }

    /// Whether a grouping may have partial paths: parallel query on, the
    /// grouped target parallel safe (`grouped_rel->consider_parallel`),
    /// partial aggregation possible.
    fn parallel_groups_ok(&self) -> bool {
        let q = self.q;
        let upper = (q.target_list.iter().map(|t| &t.expr)).chain(&q.having_qual);
        self.g.parallel_ok
            && self.g.env.is_some_and(|e| e.par.max_workers_per_gather > 0)
            && super::parallel::safe(self.cat, upper)
            && self.can_partial_agg()
    }

    /// `can_partial_agg` for partitionwise aggregation (no serialization):
    /// every aggregate has a combine function, none is ordered.
    fn can_partial_agg_pw(&self) -> bool {
        let q = self.q;
        let mut ok = true;
        for e in q.target_list.iter().map(|t| &t.expr).chain(&q.having_qual) {
            walk_expr(e, 0, &mut |e, _| {
                if let Expr::Aggref(a) = e {
                    ok &= a.aggkind == b'n'
                        && a.aggorder.is_empty()
                        && a.aggdistinct.is_empty()
                        && (self.cat.aggregate(a.aggfnoid)).is_some_and(|ag| ag.aggcombinefn != 0);
                }
                ok
            });
        }
        ok
    }
}

/// An [`super::Planner::agg_one`] plan's grouping, as a Partial Agg and the
/// parts its Finalize Agg needs.
pub(super) struct Shape {
    pub(super) tlist: Vec<Expr>,
    pub(super) qual: Vec<Expr>,
    pub(super) group: Vec<SortKey>,
    pub(super) aggs: Vec<Aggref>,
    pub(super) layout: Vec<(usize, i16)>,
    grouped: bool,
    has_aggs: bool,
}

impl Shape {
    /// The Finalize Agg (with the projection above it) over `child`, the
    /// partial rows.
    pub(super) fn finalize(&self, child: Plan, hashed: Option<AggHash>) -> Plan {
        let nin = self.layout.len() - self.aggs.len();
        let mut flayout = self.layout[..nin].to_vec();
        flayout.extend((1..=self.aggs.len() as i16).map(|j| (PARTIAL_VARNO, j)));
        flayout.extend_from_slice(&self.layout[nin..]);
        Plan::Result {
            tlist: self.tlist.clone(),
            qual: self.qual.clone(),
            child: Some(Box::new(Plan::Agg {
                group: self.group.clone(),
                hashed,
                aggs: self.aggs.clone(),
                grouping: Vec::new(),
                sets: None,
                layout: flayout,
                split: AggSplit::Final,
                grouped: self.grouped,
                has_aggs: self.has_aggs,
                child: Box::new(child),
            })),
        }
    }
}

/// add_paths_to_append_rel's Parallel Append of partial plans `pp`, and
/// its workers.
fn partial_append(
    env: &super::indxpath::Env,
    est: &crate::explain::Estimator,
    pp: Vec<Plan>,
) -> (Plan, u32) {
    let max = env.par.max_workers_per_gather;
    // create_append_path: partial children by startup cost, descending
    // (the estimator memoizes by address: costed in place)
    let costs: Vec<f64> = pp.iter().map(|c| est.est(c, super::LVL).startup).collect();
    let mut kids: Vec<(f64, Plan)> = costs.into_iter().zip(pp).collect();
    kids.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut workers = (kids.iter())
        .map(|k| crate::explain::partial_workers(&k.1))
        .max()
        .unwrap_or(0);
    if env.par.append {
        // pg_leftmost_one_pos32(# children) + 1
        workers = workers
            .max(u32::BITS - (kids.len() as u32).leading_zeros())
            .min(max);
    }
    let append = Plan::Append {
        children: kids.into_iter().map(|k| k.1).collect(),
        apprelid: 0,
        relid: 0,
        cols: Vec::new(),
        exprs: Vec::new(),
        prune: Vec::new(),
        merge: Vec::new(),
        ordered: false,
        parallel: workers,
        aware: env.par.append.then_some(0),
    };
    (append, workers)
}

/// `gather_grouping_paths` of a partially grouped rel whose partial path
/// is `partial` (on `workers`), then add_paths_to_grouping_rel's Finalize
/// Aggs over its Gather (Merge): sorted, and hashed when `hashed`.
fn gather_final(
    partial: Plan,
    workers: u32,
    shape: &Shape,
    gc: &[SortGroupClause],
    hashed: Option<AggHash>,
) -> Vec<(Plan, Sorted)> {
    let gather = |child: Plan, merge: Vec<SortKey>| Plan::Gather {
        workers,
        child: Box::new(child),
        single_copy: false,
        invisible: false,
        merge,
        exprs: Vec::new(),
        rows: None,
    };
    let group = shape.group.clone();
    if group.is_empty() {
        return vec![(
            shape.finalize(gather(partial, Vec::new()), None),
            Some(Vec::new()),
        )];
    }
    let mut out = Vec::new();
    let sort = |child: Plan| Plan::Sort {
        keys: group.clone(),
        exprs: Vec::new(),
        presorted: 0,
        child: Box::new(child),
    };
    if !gc.is_empty() && gc.iter().all(|g| g.sortop != 0) {
        out.push((
            shape.finalize(gather(sort(partial.clone()), group.clone()), None),
            Some(gc.to_vec()),
        ));
        out.push((
            shape.finalize(sort(gather(partial.clone(), Vec::new())), None),
            Some(gc.to_vec()),
        ));
    }
    if let Some(h) = hashed {
        out.push((shape.finalize(gather(partial, Vec::new()), Some(h)), None));
    }
    out
}

/// `agg_one`'s `Result { Agg }` as the Partial Agg alone (its aggregates'
/// columns their states), and its [`Shape`].
pub(super) fn to_partial(plan: Plan) -> Option<(Plan, Shape)> {
    let Plan::Result { tlist, qual, child } = plan else {
        return None;
    };
    let Some(Plan::Agg {
        group,
        hashed,
        aggs,
        layout,
        child,
        sets: None,
        grouped,
        has_aggs,
        ..
    }) = child.map(|c| *c)
    else {
        return None;
    };
    let nin = layout.len() - aggs.len();
    let mut playout = layout[..nin].to_vec();
    playout.extend((1..=aggs.len() as i16).map(|j| (PARTIAL_VARNO, j)));
    let shape = Shape {
        tlist,
        qual,
        group: group.clone(),
        aggs: aggs.clone(),
        layout,
        grouped,
        has_aggs,
    };
    Some((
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
        shape,
    ))
}

/// The range table index a partition's scan reads.
fn scan_rti(p: &Plan) -> Option<usize> {
    match p {
        Plan::SeqScan { scanrelid, .. }
        | Plan::IndexScan { scanrelid, .. }
        | Plan::BitmapHeapScan { scanrelid, .. }
        | Plan::TidScan { scanrelid, .. } => Some(*scanrelid),
        Plan::Dummy { relids, .. } => relids.first().copied(),
        _ => None,
    }
}

/// `e` with its Vars' (and other nodes') locations cleared, for equal().
fn strip_loc(e: &Expr) -> Expr {
    let mut e = e.clone();
    clear_loc(&mut e);
    e
}

fn clear_loc(e: &mut Expr) {
    if let Expr::Var(v) = e {
        v.location = Loc(-1);
    }
    for c in e.children_mut() {
        clear_loc(c);
    }
}

/// A partition's grouping plan, built over its scan projected to parent
/// table `rti`'s columns ([`Plan::Project`]): its expressions and column
/// names translated to partition `c`'s, the projection dropped.
fn translate_plan(p: &mut Plan, map: &[(usize, InhChild)]) {
    let tr = |e: &mut Expr| {
        for (rti, c) in map {
            translate(e, *rti, c);
        }
    };
    let tr_layout = |l: &mut Vec<(usize, i16)>| {
        for (r, a) in l.iter_mut() {
            if let Some((_, c)) = map.iter().find(|m| m.0 == *r) {
                (*r, *a) = (c.rti, child_attno(c, *a));
            }
        }
    };
    match p {
        // (one computing the whole-row PlaceHolderVar stays: its
        // expressions are the partition's already)
        Plan::Project { tlist, layout, .. } if tlist.iter().any(|e| !matches!(e, Expr::Var(_))) => {
            tr_layout(layout)
        }
        Plan::Project { child, .. } => {
            let child = std::mem::replace(
                &mut **child,
                Plan::Result {
                    tlist: Vec::new(),
                    qual: Vec::new(),
                    child: None,
                },
            );
            *p = child;
        }
        Plan::Result { tlist, qual, child } => {
            tlist.iter_mut().chain(qual.iter_mut()).for_each(tr);
            if let Some(ch) = child {
                translate_plan(ch, map);
            }
        }
        Plan::Agg {
            aggs,
            layout,
            child,
            ..
        } => {
            for a in aggs.iter_mut() {
                let mut e = Expr::Aggref(Box::new(a.clone()));
                tr(&mut e);
                let Expr::Aggref(t) = e else { unreachable!() };
                *a = *t;
            }
            tr_layout(layout);
            translate_plan(child, map);
        }
        Plan::Sort { exprs, child, .. } => {
            exprs.iter_mut().for_each(tr);
            translate_plan(child, map);
        }
        Plan::Gather { child, .. } => translate_plan(child, map),
        _ => {}
    }
}
