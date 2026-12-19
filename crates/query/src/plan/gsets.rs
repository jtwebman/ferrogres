//! Grouping sets preprocessing: `preprocess_grouping_sets`,
//! `extract_rollup_sets` and `reorder_grouping_sets` (planner.c), with
//! `BipartiteMatch` (lib/bipartite_match.c) and `DiscreteKnapsack`
//! (lib/knapsack.c). Sets are lists of sortgrouprefs.

use crate::nodes::{AggHash, AggRollup, AggSets, Aggref, Expr, Plan, SortGroupClause, SortKey};
use errors::{Result, error, sqlstate};
use storage::Oid;

/// `RollupData`: sets that are prefixes of `clause`, largest first.
#[derive(Clone, Debug)]
pub(super) struct Rollup {
    /// The groupClause order (sortgrouprefs).
    pub clause: Vec<u32>,
    /// `gsets_data`: each set's sortgrouprefs, a prefix of `clause`.
    pub sets: Vec<Vec<u32>>,
    pub hashable: bool,
    pub is_hashed: bool,
    pub num_groups: f64,
    /// Per set.
    pub set_groups: Vec<f64>,
}

/// `grouping_sets_data`.
pub(super) struct SetsData {
    pub rollups: Vec<Rollup>,
    /// Sets with an unsortable column (hashed only).
    pub unsortable: Vec<Vec<u32>>,
    pub unsortable_groups: Vec<f64>,
    pub any_hashable: bool,
}

/// `preprocess_grouping_sets`: `gsets` expanded (shortest first);
/// `unsortable` / `unhashable`: the sortgrouprefs of such columns.
pub(super) fn preprocess(
    gsets: Vec<Vec<u32>>,
    unsortable: &[u32],
    unhashable: &[u32],
    sort_clause: &[SortGroupClause],
) -> Result<SetsData> {
    let overlap = |s: &[u32], refs: &[u32]| s.iter().any(|r| refs.contains(r));
    let mut d = SetsData {
        rollups: Vec::new(),
        unsortable: Vec::new(),
        unsortable_groups: Vec::new(),
        any_hashable: false,
    };
    let sortable: Vec<Vec<u32>> = if unsortable.is_empty() {
        gsets
    } else {
        let mut sortable = Vec::new();
        for s in gsets {
            if overlap(&s, unsortable) {
                if overlap(&s, unhashable) {
                    return Err(error!(sqlstate::FEATURE_NOT_SUPPORTED, "could not implement GROUP BY")
                        .detail(
                            "Some of the datatypes only support hashing, while others only support sorting.",
                            vec![],
                        ));
                }
                d.unsortable.push(s);
            } else {
                sortable.push(s);
            }
        }
        sortable
    };
    let chains = if sortable.is_empty() {
        Vec::new()
    } else {
        extract_rollup_sets(sortable)
    };
    let single = chains.len() == 1;
    for chain in chains {
        let sets = reorder_grouping_sets(&chain, if single { sort_clause } else { &[] });
        let clause = sets[0].clone();
        let hashable = !clause.is_empty() && !overlap(&clause, unhashable);
        d.any_hashable |= hashable;
        d.rollups.push(Rollup {
            clause,
            sets,
            hashable,
            is_hashed: false,
            num_groups: 0.0,
            set_groups: Vec::new(),
        });
    }
    if !d.unsortable.is_empty() {
        d.any_hashable = true;
    }
    Ok(d)
}

/// The first rollup's groupClause (sortgrouprefs) of `q`'s grouping
/// sets: what `group_pathkeys` sorts on (standard_qp_callback).
pub(super) fn first_rollup(q: &crate::nodes::Query) -> Vec<u32> {
    let gsets = crate::analyze::expand_grouping_sets(&q.grouping_sets, q.group_distinct, None)
        .unwrap_or_default();
    let unsortable: Vec<u32> = (q.group_clause.iter())
        .filter(|g| g.sortop == 0)
        .map(|g| g.tle_sort_group_ref)
        .collect();
    preprocess(gsets, &unsortable, &[], &q.sort_clause)
        .ok()
        .and_then(|d| d.rollups.into_iter().next())
        .map_or_else(Vec::new, |r| r.clause)
}

/// `extract_rollup_sets`: the fewest chains of sets ordered by inclusion
/// (each chain smallest first, the empty sets in the first one).
fn extract_rollup_sets(sets: Vec<Vec<u32>>) -> Vec<Vec<Vec<u32>>> {
    let num_empty = sets.iter().take_while(|s| s.is_empty()).count();
    if num_empty == sets.len() {
        return vec![sets];
    }
    let n = sets.len();
    // Indexed from 1 (0 is the graph's NIL node).
    let mut orig: Vec<Vec<Vec<u32>>> = vec![Vec::new(); n + 1];
    let mut masks: Vec<Vec<u32>> = vec![Vec::new(); n + 1];
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); n + 1];
    let (mut j_size, mut j, mut i) = (0, 0, 1);
    for cand in &sets[num_empty..] {
        let mut mask = cand.clone();
        mask.sort_unstable();
        mask.dedup();
        let mut dup_of = 0;
        if j_size == cand.len() {
            dup_of = (j..i).find(|&k| masks[k] == mask).unwrap_or(0);
        } else if j_size < cand.len() {
            j_size = cand.len();
            j = i;
        }
        if dup_of > 0 {
            orig[dup_of].push(cand.clone());
        } else {
            orig[i] = vec![cand.clone()];
            adjacency[i] = (1..j)
                .rev()
                .filter(|&k| masks[k].iter().all(|r| mask.contains(r)))
                .collect();
            masks[i] = mask;
            i += 1;
        }
    }
    let num_sets = i - 1;
    let (pair_uv, pair_vu) = bipartite_match(num_sets, &adjacency);
    let mut chains = vec![0; num_sets + 1];
    let mut num_chains = 0;
    for i in 1..=num_sets {
        let (u, v) = (pair_vu[i], pair_uv[i]);
        chains[i] = if u > 0 && u < i {
            chains[u]
        } else if v > 0 && v < i {
            chains[v]
        } else {
            num_chains += 1;
            num_chains
        };
    }
    let mut results: Vec<Vec<Vec<u32>>> = vec![Vec::new(); num_chains + 1];
    for i in 1..=num_sets {
        let o = std::mem::take(&mut orig[i]);
        results[chains[i]].extend(o);
    }
    for _ in 0..num_empty {
        results[1].insert(0, Vec::new());
    }
    results.remove(0);
    results
}

/// `BipartiteMatch` (Hopcroft-Karp) over U = V = 1..=n: (pair_uv, pair_vu).
/// `adj[u]` lists u's neighbours; they are tried last to first, like
/// upstream's `[n, v1..vn]` arrays.
fn bipartite_match(n: usize, adj: &[Vec<usize>]) -> (Vec<usize>, Vec<usize>) {
    const INF: i32 = i16::MAX as i32;
    let mut pair_uv = vec![0usize; n + 1];
    let mut pair_vu = vec![0usize; n + 1];
    let mut dist = vec![0i32; n + 1];
    fn bfs(
        n: usize,
        adj: &[Vec<usize>],
        pair_uv: &[usize],
        pair_vu: &[usize],
        dist: &mut [i32],
    ) -> bool {
        let mut queue = Vec::new();
        dist[0] = INF;
        for u in 1..=n {
            if pair_uv[u] == 0 {
                dist[u] = 0;
                queue.push(u);
            } else {
                dist[u] = INF;
            }
        }
        let mut t = 0;
        while t < queue.len() {
            let u = queue[t];
            t += 1;
            if dist[u] < dist[0] {
                for &v in adj[u].iter().rev() {
                    let next = pair_vu[v];
                    if dist[next] == INF {
                        dist[next] = 1 + dist[u];
                        queue.push(next);
                    }
                }
            }
        }
        dist[0] != INF
    }
    fn dfs(
        u: usize,
        adj: &[Vec<usize>],
        pair_uv: &mut [usize],
        pair_vu: &mut [usize],
        dist: &mut [i32],
    ) -> bool {
        if u == 0 {
            return true;
        }
        if dist[u] == INF {
            return false;
        }
        let next = dist[u] + 1;
        for &v in adj[u].iter().rev() {
            if dist[pair_vu[v]] == next && dfs(pair_vu[v], adj, pair_uv, pair_vu, dist) {
                pair_vu[v] = u;
                pair_uv[u] = v;
                return true;
            }
        }
        dist[u] = INF;
        false
    }
    while bfs(n, adj, &pair_uv, &pair_vu, &mut dist) {
        for u in 1..=n {
            if pair_uv[u] == 0 {
                dfs(u, adj, &mut pair_uv, &mut pair_vu, &mut dist);
            }
        }
    }
    (pair_uv, pair_vu)
}

/// `reorder_grouping_sets`: the chain (smallest first) as prefixes of
/// one order, largest first, following ORDER BY as far as it can.
fn reorder_grouping_sets(sets: &[Vec<u32>], sort_clause: &[SortGroupClause]) -> Vec<Vec<u32>> {
    let mut sort_clause = sort_clause;
    let mut previous: Vec<u32> = Vec::new();
    let mut out = Vec::new();
    for cand in sets {
        let mut new: Vec<u32> = cand
            .iter()
            .copied()
            .filter(|r| !previous.contains(r))
            .collect();
        while sort_clause.len() > previous.len() && !new.is_empty() {
            let r = sort_clause[previous.len()].tle_sort_group_ref;
            if let Some(p) = new.iter().position(|&x| x == r) {
                previous.push(r);
                new.remove(p);
            } else {
                sort_clause = &[];
                break;
            }
        }
        previous.extend(new);
        out.insert(0, previous.clone());
    }
    out
}

/// `DiscreteKnapsack` with every item worth 1: the items (indexes) to take.
pub(super) fn knapsack(max_weight: usize, weights: &[usize]) -> Vec<usize> {
    let mut values = vec![0.0f64; max_weight + 1];
    let mut sets: Vec<Vec<usize>> = vec![Vec::new(); max_weight + 1];
    for (i, &w) in weights.iter().enumerate() {
        if w > max_weight {
            continue;
        }
        for j in (w..=max_weight).rev() {
            let ow = j - w;
            if values[j] <= values[ow] + 1.0 {
                if j != ow {
                    sets[j] = sets[ow].clone();
                }
                if !sets[j].contains(&i) {
                    sets[j].push(i);
                }
                values[j] = values[ow] + 1.0;
            }
        }
    }
    let mut r = std::mem::take(&mut sets[max_weight]);
    r.sort_unstable();
    r
}

impl super::Planner<'_, '_> {
    /// `consider_groupingsets_paths` (from `add_paths_to_grouping_rel`):
    /// the sorted, mixed and hashed plans of a query with grouping sets,
    /// with the order each returns its rows in.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn agg_sets(
        &self,
        input: Plan,
        aggs: Vec<Aggref>,
        grouping: Vec<Vec<(usize, Option<Expr>)>>,
        layout: Vec<(usize, i16)>,
        tlist: Vec<Expr>,
        qual: Vec<Expr>,
        ordered: bool,
        pos: &[usize],
        (presorted, cheapest): (bool, bool),
    ) -> Result<Vec<(Plan, super::Sorted)>> {
        let (q, cat) = (self.q, self.cat);
        let gc = &q.group_clause;
        // a sortgroupref's GROUP BY item, and its input column
        let gci = |r: u32| {
            gc.iter()
                .position(|g| g.tle_sort_group_ref == r)
                .unwrap_or(0)
        };
        let col = |r: u32| pos[gci(r)];
        let procs: Vec<Option<(Oid, Oid)>> = gc
            .iter()
            .map(|g| super::group_hash_procs(cat, g.eqop, super::sgc_type(q, g)))
            .collect();
        let unsortable: Vec<u32> = (gc.iter())
            .filter(|g| g.sortop == 0)
            .map(|g| g.tle_sort_group_ref)
            .collect();
        let unhashable: Vec<u32> = (gc.iter().zip(&procs))
            .filter(|(_, p)| p.is_none())
            .map(|(g, _)| g.tle_sort_group_ref)
            .collect();
        let gsets = crate::analyze::expand_grouping_sets(&q.grouping_sets, q.group_distinct, None)
            .unwrap_or_default();
        // Only columns in every set keep their order above the grouping.
        let common: Vec<u32> = (gc.iter())
            .map(|g| g.tle_sort_group_ref)
            .filter(|r| gsets.iter().all(|s| s.contains(r)))
            .collect();
        let mut d = preprocess(gsets, &unsortable, &unhashable, &q.sort_clause)?;
        // get_number_of_groups
        let est = self.estimator();
        let input_est = est.as_ref().map(|e| e.est(&input, super::LVL));
        let ngroups = |set: &[u32]| match (&est, &input_est) {
            _ if set.is_empty() => 1.0,
            (Some(e), Some(i)) => e.groups(&input, super::LVL, set.iter().map(|&r| col(r)), i.rows),
            // ponytail: without costs, the default group estimate.
            _ => 200.0,
        };
        let mut total_groups = 0.0;
        for r in &mut d.rollups {
            r.set_groups = r.sets.iter().map(|s| ngroups(s)).collect();
            r.num_groups = r.set_groups.iter().sum();
            total_groups += r.num_groups;
        }
        d.unsortable_groups = d.unsortable.iter().map(|s| ngroups(s)).collect();
        let hash_groups: f64 = d.unsortable_groups.iter().sum();
        total_groups += hash_groups;
        let entry = match (&est, &input_est) {
            (Some(e), Some(i)) => e.hash_entry_size(&aggs, i.width) as f64,
            _ => 0.0,
        };
        let hash_mem = est.as_ref().map_or(f64::MAX, |e| e.cp.hash_mem());
        let hashed_rollup = |set: &[u32], groups: f64| Rollup {
            clause: set.to_vec(),
            sets: vec![set.to_vec()],
            hashable: true,
            is_hashed: true,
            num_groups: groups,
            set_groups: vec![groups],
        };

        let can_sort = !d.rollups.is_empty() || unsortable.is_empty();
        let can_hash = !gc.is_empty() && !ordered && d.any_hashable;
        let mut out: Vec<(Vec<Rollup>, bool)> = Vec::new();
        // (an input that isn't the cheapest is used only presorted)
        if can_sort && !d.rollups.is_empty() && (presorted || cheapest) {
            // The input sorted for the first rollup (is_sorted).
            if can_hash && d.any_hashable {
                let mut rollups: Vec<Rollup> = Vec::new();
                let mut hash_sets: Vec<(Vec<u32>, f64)> = (d.unsortable.iter().cloned())
                    .zip(d.unsortable_groups.iter().copied())
                    .collect();
                let avail = hash_mem - entry * hash_groups;
                let n = d.rollups.len();
                if avail > 0.0 && n > 1 {
                    let scale = (avail / (20.0 * n as f64)).max(1.0);
                    let cap = (avail / scale).floor() as usize;
                    let weights: Vec<usize> = (d.rollups[1..].iter())
                        .filter(|r| r.hashable)
                        .map(|r| {
                            (entry * r.num_groups / scale).floor().min(cap as f64 + 1.0) as usize
                        })
                        .collect();
                    let items = if weights.is_empty() {
                        Vec::new()
                    } else {
                        knapsack(cap, &weights)
                    };
                    if !items.is_empty() {
                        rollups.push(d.rollups[0].clone());
                        let mut i = 0;
                        for r in &d.rollups[1..] {
                            if r.hashable {
                                if items.contains(&i) {
                                    hash_sets.extend(
                                        r.sets.iter().cloned().zip(r.set_groups.iter().copied()),
                                    );
                                } else {
                                    rollups.push(r.clone());
                                }
                                i += 1;
                            } else {
                                rollups.push(r.clone());
                            }
                        }
                    }
                }
                if rollups.is_empty() && !hash_sets.is_empty() {
                    rollups = d.rollups.clone();
                }
                for (s, g) in &hash_sets {
                    rollups.insert(0, hashed_rollup(s, *g));
                }
                if !rollups.is_empty() {
                    out.push((rollups, true));
                }
            }
            if d.unsortable.is_empty() {
                out.push((d.rollups.clone(), true));
            }
        }
        if can_hash && cheapest {
            // The cheapest (unsorted) input: everything hashed, but the
            // first rollup when the input is coincidentally sorted for it
            // (AGG_MIXED).
            let unhashed = (presorted && !d.rollups.is_empty()).then(|| d.rollups[0].clone());
            let rest = &d.rollups[unhashed.is_some() as usize..];
            let exclude = unhashed.as_ref().map_or(0.0, |r| r.num_groups);
            let fits = entry * (total_groups - exclude) <= hash_mem || d.rollups.is_empty();
            if fits && rest.iter().all(|r| r.hashable) {
                let mut rollups = Vec::new();
                let mut empty = Vec::new();
                let sets = (d.unsortable.iter().zip(&d.unsortable_groups))
                    .chain(rest.iter().flat_map(|r| r.sets.iter().zip(&r.set_groups)));
                for (s, &g) in sets {
                    if s.is_empty() {
                        empty.push(Vec::new());
                    } else {
                        rollups.push(hashed_rollup(s, g));
                    }
                }
                if !rollups.is_empty() {
                    if let Some(r) = unhashed {
                        rollups.push(r);
                    } else if !empty.is_empty() {
                        rollups.push(Rollup {
                            clause: Vec::new(),
                            num_groups: empty.len() as f64,
                            set_groups: vec![1.0; empty.len()],
                            sets: empty,
                            hashable: false,
                            is_hashed: false,
                        });
                    }
                    out.push((rollups, false));
                }
            }
        }
        if est.is_none() {
            out.truncate(1);
        }
        if out.is_empty() {
            // create_ordinary_grouping_paths found no path
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "could not implement GROUP BY"
            )
            .detail(
                "Some of the datatypes only support hashing, while others only support sorting.",
                vec![],
            ));
        }
        // create_groupingsets_plan
        let key = |r: u32| -> Result<SortKey> {
            let (i, c) = (gci(r), col(r));
            if gc[i].sortop != 0 {
                let e = &q.target_list[super::sort_group_col(&q.target_list, &gc[i])].expr;
                super::sort_key(cat, &gc[i], c, Some(e.collation()))
            } else {
                Ok(SortKey {
                    col: c,
                    cmp_proc: 0,
                    opfamily: None,
                    reverse: false,
                    nulls_first: false,
                    collation: None,
                })
            }
        };
        // group_pathkeys' GROUP BY items
        let first: Vec<SortGroupClause> = (first_rollup(q).iter())
            .filter_map(|&r| gc.iter().find(|g| g.tle_sort_group_ref == r))
            .cloned()
            .collect();
        let sort_refs: Vec<u32> = self.sort_refs(&first).into_iter().map(|k| k.0).collect();
        let group = (gc.iter())
            .map(|g| key(g.tle_sort_group_ref))
            .collect::<Result<Vec<_>>>()?;
        let mut plans = Vec::new();
        for (rollups, sorted_input) in out {
            let nhash = rollups.iter().filter(|r| r.is_hashed).count();
            let hashed_total: f64 = rollups
                .iter()
                .filter(|r| r.is_hashed)
                .map(|r| r.num_groups)
                .sum();
            let (mem_limit, partitions) = match &est {
                Some(e) if nhash > 0 => {
                    let (m, _, p) = e.cp.hash_agg_set_limits(entry as usize, hashed_total);
                    (m, p)
                }
                _ => (0, 0),
            };
            let mut ar = Vec::new();
            let mut first_sort = true;
            let mut input_keys = None;
            for r in &rollups {
                let keys = r
                    .clause
                    .iter()
                    .map(|&x| key(x))
                    .collect::<Result<Vec<_>>>()?;
                let hashed = if r.is_hashed {
                    let procs = r.clause.iter().map(|&x| procs[gci(x)].unwrap()).collect();
                    let nbuckets = match &est {
                        Some(e) => e.cp.hashagg_buckets_in(
                            entry as usize,
                            r.num_groups,
                            aggs.len(),
                            mem_limit / nhash,
                        ),
                        None => 200,
                    };
                    Some(AggHash {
                        procs,
                        nbuckets,
                        partitions,
                        groups: r.num_groups,
                        entry: entry as usize,
                    })
                } else {
                    None
                };
                let sort = !r.is_hashed && !first_sort;
                if !r.is_hashed && first_sort {
                    first_sort = false;
                    input_keys = Some(
                        sort_refs
                            .iter()
                            .filter(|x| r.clause.contains(x))
                            .map(|&x| key(x))
                            .collect::<Result<Vec<_>>>()?,
                    );
                }
                ar.push(AggRollup {
                    keys,
                    lens: r.sets.iter().map(Vec::len).collect(),
                    hashed,
                    sort,
                    num_groups: r.num_groups,
                });
            }
            let one_sorted =
                rollups.len() == 1 && !rollups[0].is_hashed && !rollups[0].clause.is_empty();
            let by = one_sorted.then(|| {
                (rollups[0].clause.iter())
                    .take_while(|r| common.contains(r))
                    .map(|&x| gc[gci(x)].clone())
                    .collect::<Vec<_>>()
            });
            // make_ordered_path: sorted on group_pathkeys (the first
            // rollup's keys, without redundant ones) unless it is already
            let child = match input_keys.filter(|k| sorted_input && !presorted && !k.is_empty()) {
                Some(keys) => Plan::Sort {
                    keys,
                    exprs: Vec::new(),
                    presorted: 0,
                    child: Box::new(input.clone()),
                },
                None => input.clone(),
            };
            let agg = Plan::Agg {
                split: crate::nodes::AggSplit::Simple,
                grouped: false,
                has_aggs: q.has_aggs,
                group: group.clone(),
                hashed: None,
                aggs: aggs.clone(),
                grouping: grouping.clone(),
                sets: Some(Box::new(AggSets { rollups: ar })),
                layout: layout.clone(),
                child: Box::new(child),
            };
            plans.push((
                Plan::Result {
                    tlist: tlist.clone(),
                    qual: qual.clone(),
                    child: Some(Box::new(agg)),
                },
                by,
            ));
        }
        Ok(plans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollup_chains() {
        // cube(a, b): (), (a), (b), (a, b)
        let c = extract_rollup_sets(vec![vec![], vec![1], vec![2], vec![1, 2]]);
        assert_eq!(c, vec![vec![vec![], vec![1], vec![1, 2]], vec![vec![2]]]);
        let r = reorder_grouping_sets(&c[0], &[]);
        assert_eq!(r, vec![vec![1, 2], vec![1], vec![]]);
        assert_eq!(knapsack(10, &[3, 4, 20]), vec![0, 1]);
    }
}
