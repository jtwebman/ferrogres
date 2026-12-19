//! Partitionwise join (path/joinrels.c `try_partitionwise_join`,
//! util/relnode.c `build_joinrel_partition_info` /
//! `have_partkey_equi_join`, path/allpaths.c
//! `generate_partitionwise_join_paths`): a join of partitioned tables with
//! the same partition bounds, joined on their partition keys, is also
//! done as an Append of the joins of their matching partitions.
//!
//! Each partition position has its own [`Solver`] (a "kid") whose clauses
//! and equivalence members are the query's translated to that position's
//! partitions (`adjust_appendrel_attrs`, same indexes), so a child join is
//! made by the same `make_join_rel` as its parent.
//!
//! Unequal bounds are merged (`partition_bounds_merge`); a merged
//! position's solver maps each table to the partition joined there. The
//! solvers of positions first met in a join search are made for a second
//! search ([`Setup::want`]).
//!
//! LATERAL references between partitioned tables (a TABLESAMPLE's) are
//! the child joins' own: a position's solver reads its partitions'.
//!
//! A sub-partitioned partition is a [`Base`] too, its partitions' positions
//! its position's sub-solvers ([`Kid::sub`]): child joins of partitioned
//! partitions are partitionwise themselves, their Appends flattened.
//!
//! ponytail: no partial Appends of child joins, no other LATERAL
//! references (PlaceHolderVars with ph_lateral).

use super::*;
use crate::partition::{Bounds, PartKey};
use crate::plan::indxpath;
use crate::plan::inherit::{MemberScan, child_attno, translate};

/// The partitioned tables of a join search, by range table index.
pub(in crate::plan) struct Setup {
    pub rels: HashMap<usize, Base>,
    /// The most partitions any of them has.
    pub nparts: usize,
    /// The (parent, partition) maps of the merged positions' solvers
    /// (numbered from `nparts`): those of two tables' merged bounds.
    pub extra: Vec<Vec<(usize, InhChild)>>,
    /// Maps of merged positions without a solver yet: the search is
    /// done again with them.
    pub want: RefCell<Vec<Vec<(usize, InhChild)>>>,
}

/// The join search's LATERAL references and the parameters supplying them
/// (`lateral_relids`, the scans' nested loop parameters,
/// `direct_lateral_relids`, and the constant classes' relations), its
/// join PlaceHolderVars and the join clauses LATERAL scans enforce.
pub(in crate::plan) type Lat<'x> = (
    &'x HashMap<usize, BTreeSet<usize>>,
    &'x HashMap<usize, Vec<(usize, Expr)>>,
    &'x HashMap<usize, BTreeSet<usize>>,
    &'x [BTreeSet<usize>],
    &'x [JoinPhv],
    &'x [Expr],
    &'x HashMap<usize, Expr>,
);

/// A position of a partitioned join: its two inputs' partitions (indexes
/// into their `kids`) and the solver of its child join.
type Pos = (Option<usize>, Option<usize>, usize);

/// A partitioned table of the join search (`RelOptInfo`'s partitioning
/// fields).
pub(in crate::plan) struct Base {
    /// Its `PartitionScheme` (equal ids: equal schemes).
    scheme: usize,
    key: PartKey,
    bounds: Rc<Bounds>,
    /// The partition key expressions, over the table.
    keys: Vec<Expr>,
    /// Per partition (bound order): its member, None if pruned. A
    /// sub-partitioned one is a [`Base`] itself, its member over this
    /// table's columns as its partitions' are over its own.
    pub kids: Vec<Option<InhChild>>,
    /// A table of the join search (not a sub-partitioned partition).
    top: bool,
    /// A sub-partitioned partition's: its scan's Append's children's
    /// leaves (over its columns), for its parameterized Appends; None if
    /// an Append child isn't one.
    pub leaves: Option<Vec<InhChild>>,
}

/// One partition position: the join search's clauses and equivalence
/// members over that position's partitions.
pub(in crate::plan) struct Kid {
    pub clauses: Vec<Expr>,
    pub members: Members,
    pub req: HashMap<usize, BTreeSet<usize>>,
    /// The LATERAL references among its partitions, and their parameters.
    pub lateral: HashMap<usize, BTreeSet<usize>>,
    pub lparams: HashMap<usize, Vec<(usize, Expr)>>,
    pub direct: HashMap<usize, BTreeSet<usize>>,
    pub const_ecs: Vec<BTreeSet<usize>>,
    /// The join PlaceHolderVars over its partitions (their Vars the
    /// parents', `adjust_appendrel_attrs` of the expressions).
    pub phvs: Vec<JoinPhv>,
    /// The join clauses its LATERAL scans enforce.
    pub lat_quals: Vec<Expr>,
    /// [`EcInfo::kept`](super::EcInfo)'s source clauses over its partitions.
    pub kept: HashMap<usize, Expr>,
    /// (parent, member) of each partitioned table with a partition here.
    map: Vec<(usize, InhChild)>,
    /// Its sub-partitioned partitions' positions (their child joins'
    /// solvers, by position).
    pub sub: Vec<Kid>,
    /// Eager aggregation's setup over its partitions (the parent's
    /// `RelAggInfo` translated: `create_rel_agg_info` of a child rel).
    pub(super) eager: Option<super::eager::Setup>,
}

impl Kid {
    pub(in crate::plan) fn new(
        setup: &Setup,
        i: usize,
        clauses: &[Expr],
        members: &Members,
        req: &HashMap<usize, BTreeSet<usize>>,
        lat: Lat,
    ) -> Kid {
        let map: Vec<(usize, InhChild)> = (setup.rels.iter())
            .filter(|(_, b)| b.top)
            .filter_map(|(&r, b)| Some((r, b.kids.get(i)?.clone()?)))
            .collect();
        Kid::with_map(setup, map, clauses, members, req, lat)
    }

    /// A position's solver data for these (parent, partition) pairs.
    pub(in crate::plan) fn with_map(
        setup: &Setup,
        map: Vec<(usize, InhChild)>,
        clauses: &[Expr],
        members: &Members,
        req: &HashMap<usize, BTreeSet<usize>>,
        lat: Lat,
    ) -> Kid {
        let tr = |e: &Expr| {
            let mut e = e.clone();
            for (r, c) in &map {
                translate(&mut e, *r, c);
            }
            e
        };
        let rel = |r: usize| map.iter().find(|m| m.0 == r).map_or(r, |m| m.1.rti);
        let phvs: Vec<JoinPhv> = (lat.4.iter())
            .map(|(r, a, e, at)| (*r, *a, tr(e), at.iter().map(|&x| rel(x)).collect()))
            .collect();
        let mut kid = Kid {
            clauses: clauses.iter().map(tr).collect(),
            members: Members(
                (members.0.iter())
                    .map(|m| {
                        let expr = tr(&m.expr);
                        Member {
                            relids: phv_varnos(&expr, &phvs),
                            expr,
                            typ: m.typ,
                        }
                    })
                    .collect(),
            ),
            req: (req.iter())
                .map(|(&c, rs)| (c, rs.iter().map(|&r| rel(r)).collect()))
                .collect(),
            lateral: (lat.0.iter())
                .filter(|(r, _)| rel(**r) != **r)
                .map(|(&r, refs)| (rel(r), refs.iter().map(|&x| rel(x)).collect()))
                .collect(),
            lparams: (lat.1.iter())
                .filter(|(r, _)| rel(**r) != **r)
                .map(|(&r, ps)| (rel(r), ps.iter().map(|(id, e)| (*id, tr(e))).collect()))
                .collect(),
            direct: (lat.2.iter())
                .filter(|(r, _)| rel(**r) != **r)
                .map(|(&r, refs)| (rel(r), refs.iter().map(|&x| rel(x)).collect()))
                .collect(),
            const_ecs: (lat.3.iter())
                .map(|rs| rs.iter().map(|&r| rel(r)).collect())
                .collect(),
            phvs,
            lat_quals: lat.5.iter().map(tr).collect(),
            kept: lat.6.iter().map(|(&c, e)| (c, tr(e))).collect(),
            map,
            sub: Vec::new(),
            eager: None,
        };
        // the positions of its sub-partitioned partitions' partitions
        // (try_partitionwise_join recursing into child joins)
        let mids: Vec<&Base> = (kid.map.iter())
            .filter_map(|(_, c)| setup.rels.get(&c.rti))
            .collect();
        let n = mids.iter().map(|b| b.kids.len()).max().unwrap_or(0);
        kid.sub = (0..n)
            .map(|j| {
                let m = (kid.map.iter())
                    .filter(|(_, c)| setup.rels.contains_key(&c.rti))
                    .filter_map(|(_, c)| Some((c.rti, setup.rels[&c.rti].kids.get(j)?.clone()?)))
                    .collect();
                let lat = (
                    &kid.lateral,
                    &kid.lparams,
                    &kid.direct,
                    &kid.const_ecs[..],
                    &kid.phvs[..],
                    &kid.lat_quals[..],
                    &kid.kept,
                );
                Kid::with_map(setup, m, &kid.clauses, &kid.members, &kid.req, lat)
            })
            .collect();
        kid
    }

    /// Its eager aggregation setup from the parents' `st`, and its
    /// sub-partitioned partitions' positions' from its own.
    pub(super) fn set_eager(&mut self, st: Option<&super::eager::Setup>) {
        self.eager = st.and_then(|s| s.for_kid(self));
        for k in &mut self.sub {
            k.set_eager(self.eager.as_ref());
        }
    }

    /// A parent's column as this position's partition's.
    pub(super) fn fwd(&self, r: usize, a: i16) -> (usize, i16) {
        match self.map.iter().find(|m| m.0 == r) {
            Some((_, c)) => (c.rti, child_attno(c, a)),
            None => (r, a),
        }
    }

    /// `e` over their parents as over this position's partitions.
    pub(super) fn to_child(&self, e: &Expr) -> Expr {
        let mut e = e.clone();
        for (r, c) in &self.map {
            translate(&mut e, *r, c);
        }
        e
    }

    /// `e` over this position's partitions as over their parents.
    pub(super) fn to_parent(&self, e: &Expr) -> Expr {
        fn walk(k: &Kid, e: &mut Expr) {
            if let Expr::Var(v) = e
                && v.varlevelsup == 0
            {
                (v.varno, v.varattno) = k.back(v.varno, v.varattno);
            }
            for c in e.children_mut() {
                walk(k, c);
            }
        }
        let mut e = e.clone();
        walk(self, &mut e);
        e
    }

    /// A partition's relation as its parent's.
    /// Relations `s` (parents) as this position's partitions.
    pub(super) fn child_rels(&self, s: &BTreeSet<usize>) -> BTreeSet<usize> {
        (s.iter())
            .map(|r| self.map.iter().find(|m| m.0 == *r).map_or(*r, |m| m.1.rti))
            .collect()
    }

    /// Outer joins `sjs` over this position's partitions.
    pub(super) fn child_sjs(&self, sjs: &[Sj]) -> Vec<Sj> {
        (sjs.iter())
            .map(|sj| Sj {
                ojrelid: sj.ojrelid,
                syn_l: self.child_rels(&sj.syn_l),
                syn_r: self.child_rels(&sj.syn_r),
                min_l: self.child_rels(&sj.min_l),
                min_r: self.child_rels(&sj.min_r),
                lhs_strict: sj.lhs_strict,
                delay_upper: sj.delay_upper,
                on: sj.on.clone(),
                commute_below: self.child_rels(&sj.commute_below),
                pairs: sj.pairs,
            })
            .collect()
    }

    /// Partition column `c` and relations `rels` as their parents'.
    pub(super) fn parent_col(
        &self,
        c: (usize, i16),
        rels: &BTreeSet<usize>,
    ) -> ((usize, i16), BTreeSet<usize>) {
        let rels = rels.iter().map(|&r| self.to_parent_rel(r)).collect();
        (self.back(c.0, c.1), rels)
    }

    pub(super) fn to_parent_rel(&self, r: usize) -> usize {
        self.back(r, 0).0
    }

    /// A partition's column as its parent's.
    fn back(&self, r: usize, a: i16) -> (usize, i16) {
        match self.map.iter().find(|m| m.1.rti == r) {
            Some((p, c)) if a > 0 => (
                *p,
                c.attmap
                    .iter()
                    .position(|&x| x == a)
                    .map_or(a, |k| k as i16 + 1),
            ),
            Some((p, _)) => (*p, a),
            None => (r, a),
        }
    }

    /// The relid of a partition column's table, if a partition's.
    fn relid(&self, r: usize) -> Option<storage::Oid> {
        self.map.iter().find(|m| m.1.rti == r).map(|m| m.1.relid)
    }
}

/// The partitioning of a join relation (`part_scheme`, `partexprs`,
/// `nullable_partexprs`, `part_rels`).
pub(super) struct PwJoin {
    scheme: usize,
    /// A base table of the scheme (for its partition key).
    keyrel: usize,
    /// None until a pair of partitioned inputs computes them
    /// (`nparts == -1`).
    bounds: Option<Rc<Bounds>>,
    keys: Vec<Vec<Expr>>,
    nkeys: Vec<Vec<Expr>>,
    /// Per partition: the child join (or child table), None if pruned or
    /// (a join) proven empty.
    pub kids: Vec<Option<JoinRel>>,
    /// Per partition: the inputs' partitions and its solver.
    pos: Vec<Pos>,
    /// Merged bounds (`partbounds_merged`).
    merged: bool,
    /// Not partitionwise after all (`nparts == 0`): only its scheme and
    /// keys count (for joins above, `build_joinrel_partition_info`).
    failed: bool,
}

impl PwJoin {
    /// `IS_PARTITIONED_REL`.
    fn partitioned(&self) -> bool {
        self.bounds.is_some() && !self.failed
    }
}

/// A position's (parent, partition) map in parent order.
fn sorted_map(mut m: Vec<(usize, InhChild)>) -> Vec<(usize, InhChild)> {
    m.sort_by_key(|x| x.0);
    m
}

/// `partition_bounds_equal`.
fn bounds_equal(a: &Bounds, b: &Bounds) -> bool {
    a.indexes == b.indexes
        && a.null_index == b.null_index
        && a.default_index == b.default_index
        && a.kind == b.kind
        && a.datums.len() == b.datums.len()
        && (a.datums.iter().zip(&b.datums).enumerate()).all(|(i, (x, y))| {
            (x.iter().zip(y).enumerate()).all(|(j, (u, v))| {
                a.kind
                    .get(i)
                    .and_then(|k| k.get(j))
                    .is_some_and(|&k| k != RANGE_VALUE)
                    || u == v
            })
        })
}

impl Planner<'_, '_> {
    /// The partitioned tables of a join search whose partitions can be
    /// joined partitionwise (`set_append_rel_size`'s
    /// `consider_partitionwise_join`), their partitions' scan paths added
    /// to `plans` and their scans to `scanrels`.
    pub(in crate::plan) fn pw_setup<'q>(
        &'q self,
        srels: &[usize],
        param_inh: &'q HashMap<usize, (Vec<MemberScan>, Vec<Expr>)>,
        plans: &mut HashMap<usize, ScanPaths>,
        scanrels: &mut HashMap<usize, ScanRel<'q>>,
        lparams: &HashMap<usize, Vec<(usize, Expr)>>,
    ) -> Result<Option<Setup>> {
        let Some(env) = self.g.env else {
            return Ok(None);
        };
        // (a representative table of each scheme)
        let mut schemes: Vec<usize> = Vec::new();
        let mut rels: HashMap<usize, Base> = HashMap::default();
        for &r in srels {
            let RteKind::Relation {
                relid,
                relkind: b'p',
                ..
            } = self.q.rte(r).kind
            else {
                continue;
            };
            let Some(members) = self.inh.get(&r) else {
                continue;
            };
            // (a TABLESAMPLE's members: their Sample Scans in its Append)
            let sampled = self.q.rte(r).tablesample.is_some();
            let scans = match param_inh.get(&r) {
                Some((scans, _)) => &scans[..],
                None if sampled => &[],
                None => continue,
            };
            let samples: Vec<(usize, Plan)> = match plans.get(&r).map(|p| &p[0].0) {
                Some(Plan::Append { children, .. })
                    if sampled && children.len() == members.len() =>
                {
                    (members.iter().map(|c| c.rti))
                        .zip(children.iter().cloned())
                        .collect()
                }
                _ if sampled => continue,
                _ => Vec::new(),
            };
            // its PlaceHolderVars are computed by its partitions' scans
            // (set_append_rel_size translates the reltarget's)
            // ponytail: not whole rows or VIRTUAL columns
            let phvs: &[(i16, Expr)] = match self.virt.get(&r) {
                Some((_, exprs))
                    if (exprs.iter())
                        .all(|(a, e)| *a >= PHV_ATTNO && !matches!(e, Expr::Row(_))) =>
                {
                    exprs
                }
                Some(_) => continue,
                None => &[],
            };
            // (a parent's lateral PlaceHolderVars' quals read the
            // parameters: its partitions' scans translate them)
            if self.phv_quals.contains_key(&r) && self.phv_lateral(r).is_empty()
                || (sampled && !phvs.is_empty())
                || (self.upper_needed.get(&r).into_iter().flatten())
                    .any(|&a| a == 0 || a >= PHV_ATTNO && !phvs.iter().any(|(b, _)| *b == a))
            {
                continue;
            }
            let key = crate::partition::part_key(self.cat, relid)?;
            let desc = crate::partition::part_desc(self.cat, &key, relid)?;
            let Some(bounds) = desc.bounds.clone() else {
                continue;
            };
            let keys = (key.cols.iter())
                .map(|k| match &k.expr {
                    Some(e) => {
                        let mut e = e.clone();
                        crate::plan::inherit::set_varno(&mut e, r);
                        e
                    }
                    None => crate::analyze::var(r, k.attnum, k.typid, k.typmod, k.typcoll),
                })
                .collect();
            let mids = self.inh_mid.get(&r).map_or(&[][..], |m| &m[..]);
            let mut kids: Vec<Option<InhChild>> = (desc.oids.iter())
                .map(|o| {
                    (members.iter().chain(mids))
                        .find(|c| c.relid == *o)
                        .cloned()
                })
                .collect();
            let want = self.join_wants.get(&r).cloned().unwrap_or_default();
            for m in scans {
                let tr = |e: &Expr| {
                    let mut e = e.clone();
                    translate(&mut e, r, &m.c);
                    e
                };
                let w = indxpath::Want {
                    pathkeys: (want.pathkeys.iter())
                        .map(|k| indxpath::PathKey {
                            expr: tr(&k.expr),
                            ..k.clone()
                        })
                        .collect(),
                    merge: want.merge.iter().map(|(e, f, r)| (tr(e), *f, *r)).collect(),
                    ..Default::default()
                };
                let sr = m.scanrel(self);
                // (a foreign partition: its wrapper's path)
                let mut paths = match &m.foreign {
                    Some(f) => vec![(f.clone(), Vec::new(), 0)],
                    None => indxpath::scan_paths(self.cat, env, &w, &sr)?,
                };
                if !phvs.is_empty() {
                    for p in &mut paths {
                        let scan = std::mem::replace(
                            &mut p.0,
                            Plan::Result {
                                tlist: Vec::new(),
                                qual: Vec::new(),
                                child: None,
                            },
                        );
                        p.0 = self.member_phvs(scan, r, &m.c, phvs);
                        if let Some(ps) = lparams.get(&r) {
                            super::lateral_phv_params(&mut p.0, ps);
                        }
                    }
                }
                plans.insert(m.c.rti, paths);
                if m.foreign.is_none() {
                    scanrels.insert(m.c.rti, sr);
                }
            }
            for (rti, p) in samples {
                plans.insert(rti, vec![(p, Vec::new(), 0)]);
            }
            // (a sub-partitioned partition none of whose leaves is scanned
            // is pruned)
            for k in &mut kids {
                if let Some(c) = k
                    && mids.iter().any(|m| m.rti == c.rti)
                    && !self.mid_base(r, c, &mut rels, plans)?
                {
                    *k = None;
                }
            }
            let b = Base {
                scheme: 0,
                key,
                bounds: Rc::new(bounds),
                keys,
                kids,
                top: true,
                leaves: None,
            };
            rels.insert(r, b);
        }
        if rels.is_empty() {
            return Ok(None);
        }
        // find_partition_scheme
        let same = |a: &PartKey, b: &PartKey| {
            a.strategy == b.strategy
                && a.cols.len() == b.cols.len()
                && (a.cols.iter().zip(&b.cols)).all(|(x, y)| {
                    x.opfamily == y.opfamily
                        && x.opcintype == y.opcintype
                        && x.collation == y.collation
                })
        };
        let mut order: Vec<usize> = rels.keys().copied().collect();
        order.sort();
        for r in order {
            let id = match schemes
                .iter()
                .position(|&s| same(&rels[&s].key, &rels[&r].key))
            {
                Some(id) => id,
                None => {
                    schemes.push(r);
                    schemes.len() - 1
                }
            };
            rels.get_mut(&r).unwrap().scheme = id;
        }
        let nparts = (rels.values())
            .filter(|b| b.top)
            .map(|b| b.kids.len())
            .max()
            .unwrap_or(0);
        // the solvers of the positions of each two tables' merged bounds
        let mut extra: Vec<Vec<(usize, InhChild)>> = Vec::new();
        let mut keys: Vec<usize> = rels.keys().copied().collect();
        keys.sort();
        keys.retain(|r| rels[r].top);
        for &r1 in &keys {
            for &r2 in &keys {
                let (a, b) = (&rels[&r1], &rels[&r2]);
                if r1 == r2
                    || a.scheme != b.scheme
                    || a.kids.len() == b.kids.len() && bounds_equal(&a.bounds, &b.bounds)
                {
                    continue;
                }
                let live = |x: &Base| x.kids.iter().map(|k| k.is_some()).collect::<Vec<_>>();
                for class in 0..3u8 {
                    let jt = crate::partition::MergeJoin {
                        outer: class > 0,
                        full: class == 2,
                    };
                    let Some((pairs, _)) = crate::partition::bounds_merge(
                        &a.key,
                        &a.bounds,
                        &b.bounds,
                        &live(a),
                        &live(b),
                        jt,
                    )?
                    else {
                        continue;
                    };
                    for (x, y) in pairs {
                        let (Some(c1), Some(c2)) = (
                            x.and_then(|x| a.kids[x].clone()),
                            y.and_then(|y| b.kids[y].clone()),
                        ) else {
                            continue;
                        };
                        // (a position of equal partitions has its solver)
                        if x == y {
                            continue;
                        }
                        let m = sorted_map(vec![(r1, c1), (r2, c2)]);
                        if !extra.contains(&m) {
                            extra.push(m);
                        }
                    }
                }
            }
        }
        Ok(Some(Setup {
            rels,
            nparts,
            extra,
            want: RefCell::default(),
        }))
    }
}

impl Planner<'_, '_> {
    /// The [`Base`] of sub-partitioned partition `c` (its member) of join
    /// search table `top`, its partitions' recursively, and its scan's
    /// path: an Append of its partitions' cheapest (`set_append_rel_size`
    /// / `add_paths_to_append_rel` of a child appendrel). False if none
    /// of its leaves is scanned.
    fn mid_base(
        &self,
        top: usize,
        c: &InhChild,
        rels: &mut HashMap<usize, Base>,
        plans: &mut HashMap<usize, ScanPaths>,
    ) -> Result<bool> {
        let cat = self.cat;
        let key = crate::partition::part_key(cat, c.relid)?;
        let desc = crate::partition::part_desc(cat, &key, c.relid)?;
        let Some(bounds) = desc.bounds.clone() else {
            return Ok(false);
        };
        let mids = self.inh_mid.get(&top).map_or(&[][..], |m| &m[..]);
        let mut kids = Vec::new();
        for (&o, &leaf) in desc.oids.iter().zip(&desc.is_leaf) {
            let found = match leaf {
                true => self.inh[&top].iter().find(|m| m.relid == o),
                false => mids.iter().find(|m| m.relid == o),
            };
            let Some(m) = found else {
                kids.push(None);
                continue;
            };
            let k = InhChild {
                rti: m.rti,
                relid: o,
                attmap: crate::plan::inherit::translation(cat, c.relid, o)?,
                exprs: Vec::new(),
            };
            let live = match leaf {
                true => plans.contains_key(&m.rti),
                false => self.mid_base(top, &k, rels, plans)?,
            };
            kids.push(live.then_some(k));
        }
        if kids.iter().all(|k| k.is_none()) {
            return Ok(false);
        }
        // each partition's cheapest path, over its columns as this table's
        let Some(est) = self.estimator() else {
            return Ok(false);
        };
        let mut picked: Vec<(&InhChild, Plan, u32)> = Vec::new();
        for k in kids.iter().flatten() {
            let paths = &plans[&k.rti];
            let cost = |i: usize| (paths[i].2, est.est(&paths[i].0, LVL).total);
            let best = (0..paths.len())
                .min_by(|&a, &b| cost(a).partial_cmp(&cost(b)).unwrap())
                .unwrap_or(0);
            picked.push((k, paths[best].0.clone(), paths[best].2));
        }
        drop(est);
        let back = |k: &InhChild, a: i16| match a {
            a if a > 0 => (k.attmap.iter().position(|&x| x == a)).map_or(a, |i| i as i16 + 1),
            a => a,
        };
        let cols: Vec<i16> = (picked[0].1.layout().into_iter())
            .map(|(_, a)| back(picked[0].0, a))
            .collect();
        let disabled = picked.iter().map(|p| p.2).sum();
        // (the Append children's leaves, over this table's columns)
        let mut leaves = Some(Vec::new());
        let children = (picked.into_iter())
            .flat_map(|(k, p, _)| {
                let want: Vec<(usize, i16)> =
                    cols.iter().map(|&a| (k.rti, child_attno(k, a))).collect();
                let sub = rels.get(&k.rti).map(|b| b.leaves.clone());
                let mut add = |l: Option<Vec<InhChild>>| match (&mut leaves, l) {
                    (Some(v), Some(l)) => v.extend(l),
                    _ => leaves = None,
                };
                if p.layout() == want {
                    // a sub-partitioned partition's Append: its children
                    // (accumulate_append_subpath)
                    return match p {
                        Plan::Append {
                            children,
                            apprelid: 1..,
                            merge,
                            parallel: 0,
                            prune,
                            ..
                        } if merge.is_empty() && prune.is_empty() => {
                            add(sub.flatten().and_then(|l| {
                                (l.into_iter())
                                    .map(|x| {
                                        let t = crate::plan::inherit::translation;
                                        let attmap = t(cat, c.relid, x.relid).ok()?;
                                        Some(InhChild { attmap, ..x })
                                    })
                                    .collect()
                            }));
                            children
                        }
                        p => {
                            add(sub.map_or(Some(vec![k.clone()]), |_| None));
                            vec![p]
                        }
                    };
                }
                add(sub.map_or(Some(vec![k.clone()]), |_| None));
                let tlist = (want.iter())
                    .map(|&(r, a)| {
                        let att = cat.attribute(k.relid, a);
                        crate::analyze::var(
                            r,
                            a,
                            att.map_or(0, |a| a.atttypid),
                            att.map_or(-1, |a| a.atttypmod),
                            att.map_or(0, |a| a.attcollation),
                        )
                    })
                    .collect();
                vec![Plan::Result {
                    tlist,
                    qual: Vec::new(),
                    child: Some(Box::new(p)),
                }]
            })
            .collect();
        let append = Plan::Append {
            children,
            apprelid: c.rti,
            relid: c.relid,
            cols,
            prune: Vec::new(),
            merge: Vec::new(),
            exprs: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        };
        plans.insert(c.rti, vec![(append, Vec::new(), disabled)]);
        let keys = (key.cols.iter())
            .map(|k| match &k.expr {
                Some(e) => {
                    let mut e = e.clone();
                    crate::plan::inherit::set_varno(&mut e, c.rti);
                    e
                }
                None => crate::analyze::var(c.rti, k.attnum, k.typid, k.typmod, k.typcoll),
            })
            .collect();
        rels.insert(
            c.rti,
            Base {
                scheme: 0,
                key,
                bounds: Rc::new(bounds),
                keys,
                kids,
                top: false,
                leaves,
            },
        );
        Ok(true)
    }

    /// A partition's scan computing its parent's PlaceHolderVars `phvs`
    /// (translated) after its columns.
    pub(super) fn member_phvs(
        &self,
        scan: Plan,
        r: usize,
        c: &InhChild,
        phvs: &[(i16, Expr)],
    ) -> Plan {
        let mut layout = scan.layout();
        let mut tlist: Vec<Expr> = (layout.iter())
            .map(|&(cr, a)| {
                let att = self.cat.attribute(c.relid, a);
                crate::analyze::var(
                    cr,
                    a,
                    att.map_or(0, |a| a.atttypid),
                    att.map_or(-1, |a| a.atttypmod),
                    att.map_or(0, |a| a.attcollation),
                )
            })
            .collect();
        for (a, e) in phvs {
            let mut e = e.clone();
            translate(&mut e, r, c);
            tlist.push(e);
            layout.push((c.rti, *a));
        }
        Plan::Project {
            tlist,
            layout,
            child: Box::new(scan),
        }
    }
}

impl<'s, 'a> Solver<'s, 'a> {
    /// The solver of partition position `kd`.
    pub(super) fn kid(&self, kd: &'a Kid) -> Solver<'s, 'a> {
        let mut s = Solver {
            attr_needed: self.attr_needed,
            scan_only: self.scan_only,
            est: self.est,
            plans: self.plans,
            clauses: &kd.clauses,
            hashop: self.hashop.clone(),
            mclause: self.mclause.clone(),
            cmerge: self.cmerge.clone(),
            members: &kd.members,
            ec: self.ec,
            joinclauses: self.joinclauses.clone(),
            query: self.query.clone(),
            qp: self.qp.clone(),
            unordered: self.unordered.clone(),
            en: self.en,
            // (child joins of partitions: the hooks see their relations)
            jadv: self.jadv,
            epq: self.epq,
            env: self.env,
            scanrels: self.scanrels,
            inh_rels: self.inh_rels,
            ppaths: RefCell::default(),
            pvars: self.pvars,
            next_param: self.next_param,
            semi_unique: RefCell::default(),
            lateral: &kd.lateral,
            direct: &kd.direct,
            const_ecs: &kd.const_ecs,
            // (parent terms: no partition column matches)
            const_classes: &[],
            lparams: &kd.lparams,
            lkeys: self.lkeys,
            lat_quals: &kd.lat_quals,
            phvs: &kd.phvs,
            placeholders: self.placeholders,
            virt: self.virt,
            distinct: self.distinct,
            req: &kd.req,
            top_partial: RefCell::default(),
            outer_prels: RefCell::default(),
            semi_on: RefCell::default(),
            top_param: RefCell::default(),
            scoped: &[],
            restricted: RefCell::default(),
            eager: kd.eager.as_ref(),
            top_grouped: RefCell::default(),
            limit: self.limit,
            kids: Vec::new(),
            pw: self.pw,
            kid: Some(kd),
            top_pw: RefCell::default(),
            top_fdw: RefCell::default(),
            pairs: self.pairs,
            nrtable: self.nrtable,
            joininfo: RefCell::default(),
            unneeded: RefCell::default(),
            ec_made: self.ec_made,
            sel_cache: RefCell::default(),
            scansel_cache: RefCell::default(),
            hashable: RefCell::default(),
            kid_param: RefCell::default(),
        };
        // (its sub-partitioned partitions' positions)
        let sub = kd.sub.iter().map(|k| s.kid(k)).collect();
        s.kids = sub;
        s
    }

    /// The partitioning of base item `it` (a partitioned table's), its
    /// partitions as child relations.
    pub(super) fn base_pw(&self, it: &Item, mask: Mask) -> Result<Option<Box<PwJoin>>> {
        // (a semi or anti join's RHS of one table: that table)
        let r = match it {
            Item::Rel(r) => r,
            Item::Semi(sj) => match &sj.right.items[..] {
                [Item::Rel(r)] if sj.right.ojs.is_empty() && sj.right.consts.is_empty() => r,
                _ => return Ok(None),
            },
            Item::Outer(_) | Item::Sub(_) => return Ok(None),
        };
        let Some(setup) = self.pw else {
            return Ok(None);
        };
        let Some(b) = setup.rels.get(r) else {
            return Ok(None);
        };
        let mut kids = Vec::new();
        for (i, c) in b.kids.iter().enumerate() {
            kids.push(match c {
                Some(c) => {
                    let kid = &self.kids[i];
                    let (paths, _, relids) = kid.item(&Item::Rel(c.rti))?;
                    let rows = cheapest(&paths).est.rows;
                    Some(JoinRel {
                        fdw: kid.base_fdw(c.rti, rows),
                        fdw_tried: true,
                        mask,
                        rows,
                        relids,
                        paths,
                        partial: Vec::new(),
                        safe: false,
                        // a sub-partitioned partition's partitioning
                        pw: kid.base_pw(&Item::Rel(c.rti), mask)?,
                        grouped: None,
                        param: super::ParamRel::default(),
                    })
                }
                None => None,
            });
        }
        Ok(Some(Box::new(PwJoin {
            scheme: b.scheme,
            keyrel: *r,
            bounds: Some(b.bounds.clone()),
            keys: b.keys.iter().map(|k| vec![k.clone()]).collect(),
            nkeys: vec![Vec::new(); b.keys.len()],
            pos: (0..kids.len()).map(|i| (Some(i), Some(i), i)).collect(),
            kids,
            merged: false,
            failed: false,
        })))
    }

    fn base(&self, pj: &PwJoin) -> &'s Base {
        &self.pw.expect("partitioned").rels[&pj.keyrel]
    }

    /// The (parent, partition) map of position `x` of `p` (a relation over
    /// `relids`), if it has a solver.
    fn pos_map(
        &self,
        p: &PwJoin,
        x: usize,
        relids: &BTreeSet<usize>,
    ) -> Option<Vec<(usize, InhChild)>> {
        let k = p.pos.get(x)?.2;
        let kd = self.kids.get(k)?.kid?;
        Some(
            kd.map
                .iter()
                .filter(|m| relids.contains(&m.0))
                .cloned()
                .collect(),
        )
    }

    /// The solver whose map has these pairs (else it is wanted).
    fn find_kid(&self, want: Vec<(usize, InhChild)>) -> Option<usize> {
        let found = self.kids.iter().position(|s| {
            s.kid.is_some_and(|kd| {
                (want.iter()).all(|(p, c)| kd.map.iter().any(|(q, d)| q == p && d.rti == c.rti))
            })
        });
        // ponytail: merged bounds of sub-partitioned partitions only
        // when a search already made their solvers
        if found.is_none()
            && self.kid.is_none()
            && let Some(setup) = self.pw
        {
            let m = sorted_map(want);
            let mut w = setup.want.borrow_mut();
            if !w.contains(&m) {
                w.push(m);
            }
        }
        found
    }

    /// `build_joinrel_partition_info`: the partitioning of the join of
    /// `a` and `b` (outer side first) by `quals`, if partitionwise.
    pub(super) fn joinrel_pw(
        &self,
        a: &JoinRel,
        b: &JoinRel,
        jointype: JoinType,
        quals: &[usize],
    ) -> Option<Box<PwJoin>> {
        let (pa, pb) = (a.pw.as_deref()?, b.pw.as_deref()?);
        if pa.scheme != pb.scheme
            || !matches!(
                jointype,
                JoinType::Inner | JoinType::Left | JoinType::Full | JoinType::Semi | JoinType::Anti
            )
            || !self.partkey_equi_join(a, b, quals)
        {
            return None;
        }
        // set_joinrel_partition_key_exprs
        let cat2 = |x: &[Expr], y: &[Expr]| x.iter().chain(y).cloned().collect::<Vec<_>>();
        let n = pa.keys.len();
        let (mut keys, mut nkeys) = (Vec::new(), Vec::new());
        for k in 0..n {
            let (ok, on, ik, inn) = (&pa.keys[k], &pa.nkeys[k], &pb.keys[k], &pb.nkeys[k]);
            match jointype {
                JoinType::Inner => {
                    keys.push(cat2(ok, ik));
                    nkeys.push(cat2(on, inn));
                }
                JoinType::Semi | JoinType::Anti => {
                    keys.push(ok.clone());
                    nkeys.push(on.clone());
                }
                // (and COALESCE(outer, inner) of each pair, for USING
                // columns)
                JoinType::Full => {
                    keys.push(Vec::new());
                    let mut n = cat2(&cat2(ok, ik), &cat2(on, inn));
                    for x in cat2(ok, on) {
                        for y in cat2(ik, inn) {
                            n.push(Expr::Coalesce(CoalesceExpr {
                                coalescetype: x.typ(),
                                coalescecollid: x.collation(),
                                args: vec![x.clone(), y],
                                location: Loc(-1),
                                syn: Syn(0, 0, 0),
                            }));
                        }
                    }
                    nkeys.push(n);
                }
                _ => {
                    keys.push(ok.clone());
                    nkeys.push(cat2(&cat2(ik, on), inn));
                }
            }
        }
        Some(Box::new(PwJoin {
            scheme: pa.scheme,
            keyrel: pa.keyrel,
            bounds: None,
            keys,
            nkeys,
            kids: Vec::new(),
            pos: Vec::new(),
            merged: false,
            failed: false,
        }))
    }

    /// `compute_partition_bounds` of partitioned `a` and `b` (outer side
    /// first): the pairs of their partitions joined, the bounds, whether
    /// merged. None: not partitionwise (in this search).
    fn compute_bounds(
        &self,
        a: &JoinRel,
        b: &JoinRel,
        jointype: JoinType,
    ) -> Option<(Vec<Pos>, Rc<Bounds>, bool)> {
        let (pa, pb) = (a.pw.as_deref()?, b.pw.as_deref()?);
        let (ba, bb) = (pa.bounds.as_ref()?, pb.bounds.as_ref()?);
        if !pa.merged && !pb.merged && pa.kids.len() == pb.kids.len() && bounds_equal(ba, bb) {
            let n = pa.kids.len();
            let pos = (0..n).map(|i| (Some(i), Some(i), i)).collect();
            return Some((pos, ba.clone(), false));
        }
        let class = match jointype {
            JoinType::Inner | JoinType::Semi => 0,
            JoinType::Full => 2,
            _ => 1,
        };
        let jt = crate::partition::MergeJoin {
            outer: class > 0,
            full: class == 2,
        };
        let live = |p: &PwJoin| {
            (p.kids.iter())
                .map(|k| k.as_ref().is_some_and(|k| !self.is_dummy(&k.paths)))
                .collect::<Vec<_>>()
        };
        let key = &self.base(pa).key;
        let (pairs, mb) =
            crate::partition::bounds_merge(key, ba, bb, &live(pa), &live(pb), jt).ok()??;
        let mut pos = Vec::new();
        let mut ok = true;
        for (x, y) in pairs {
            let k = match (x, y) {
                (Some(x), Some(y)) => {
                    match (
                        self.pos_map(pa, x, &a.relids),
                        self.pos_map(pb, y, &b.relids),
                    ) {
                        (Some(m1), Some(m2)) => {
                            let m: Vec<_> = m1.into_iter().chain(m2).collect();
                            self.find_kid(m).unwrap_or_else(|| {
                                ok = false;
                                usize::MAX
                            })
                        }
                        _ => usize::MAX,
                    }
                }
                _ => usize::MAX,
            };
            pos.push((x, y, k));
        }
        ok.then(|| (pos, Rc::new(mb), true))
    }

    /// `have_partkey_equi_join` (`quals`: an outer join's own clauses).
    fn partkey_equi_join(&self, a: &JoinRel, b: &JoinRel, quals: &[usize]) -> bool {
        let (pa, pb) = (a.pw.as_deref().unwrap(), b.pw.as_deref().unwrap());
        let key = &self.base(pa).key;
        let n = key.cols.len();
        let mut known = vec![false; n];
        let cat = self.est.cat;
        // match_expr_to_partition_keys (a strict operator's sides match
        // with their nulling stripped: the keys have none)
        let find = |e: &Expr, p: &PwJoin, strict: bool| {
            let mut e = e;
            while let Expr::Relabel(r) = e {
                e = &r.arg;
            }
            let same = |x: &Expr| match (x, e) {
                (Expr::Var(a), Expr::Var(b)) if strict => {
                    (a.varno, a.varattno, a.varlevelsup) == (b.varno, b.varattno, b.varlevelsup)
                }
                (x, e) if strict => x == e,
                (x, e) => same_member(x, e),
            };
            (0..n).find(|&k| p.keys[k].iter().any(same) || strict && p.nkeys[k].iter().any(same))
        };
        // (and the join clauses a LATERAL TABLESAMPLE's scan enforces)
        let both = &a.relids | &b.relids;
        let cands = (quals.iter())
            .map(|&c| (&self.clauses[c], self.mclause[c].is_some(), self.hashop[c]))
            .chain(
                (self.lat_quals.iter())
                    .filter(|e| varnos(e).is_subset(&both))
                    .map(|e| {
                        (
                            e,
                            merge_clause(cat, e, &mut Members::default()).is_some(),
                            hashable_op(cat, e),
                        )
                    }),
            );
        for (e, merges, hashop) in cands {
            if !merges && !hashop {
                continue;
            }
            let Expr::Op(o) = e else {
                continue;
            };
            let (l, r) = (varnos(&o.args[0]), varnos(&o.args[1]));
            if l.is_empty() || r.is_empty() || !l.is_disjoint(&r) {
                continue;
            }
            let (e1, e2) = if l.is_subset(&a.relids) && r.is_subset(&b.relids) {
                (&o.args[0], &o.args[1])
            } else if l.is_subset(&b.relids) && r.is_subset(&a.relids) {
                (&o.args[1], &o.args[0])
            } else {
                continue;
            };
            let strict = (cat.oper(o.opno))
                .and_then(|op| cat.proc(op.oprcode))
                .is_some_and(|p| p.proisstrict);
            let (Some(k1), Some(k2)) = (find(e1, pa, strict), find(e2, pb, strict)) else {
                continue;
            };
            if k1 != k2 || known[k1] {
                continue;
            }
            if key.cols[k1].collation != o.inputcollid {
                return false;
            }
            let fam = key.cols[k1].opfamily;
            let ok = if key.strategy == b'h' {
                hashop && cat.amops_of(o.opno).any(|m| m.amopfamily == fam)
            } else {
                cat.amops_of(o.opno)
                    .any(|m| m.amopfamily == fam && m.amopstrategy == 3)
            };
            if !ok {
                continue;
            }
            known[k1] = true;
            if known.iter().all(|k| *k) {
                return true;
            }
        }
        // keys equivalence classes know equal (exprs_known_equal)
        for (k, kn) in known.iter_mut().enumerate() {
            if *kn {
                continue;
            }
            let fam = key.cols[k].opfamily;
            let eq = self.ec.ecs.iter().zip(&self.ec.keys).any(|(ec, ms)| {
                (key.strategy == b'h' || ec.families.contains(&fam))
                    && pa.keys[k]
                        .iter()
                        .any(|x| ms.iter().any(|&m| same_member(&self.members.0[m].expr, x)))
                    && pb.keys[k]
                        .iter()
                        .any(|x| ms.iter().any(|&m| same_member(&self.members.0[m].expr, x)))
            });
            if !eq || key.cols[k].collation != pa.keys[k][0].collation() {
                return false;
            }
            *kn = true;
        }
        true
    }

    /// `try_partitionwise_join` of `p1` and `p2` (outer side first) into
    /// `j`: each pair of their matching partitions joined by its position's
    /// solver into the child join `j` keeps.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_partitionwise_join(
        &self,
        rels: &mut [JoinRel],
        p1: usize,
        p2: usize,
        j: usize,
        jointype: JoinType,
        masks: &[(usize, Mask)],
        semis: &[(usize, &SemiJoin, Mask)],
        sjs: (&[Sj], &[SjMask]),
    ) {
        let (Some(pj), Some(a), Some(b)) = (&rels[j].pw, &rels[p1].pw, &rels[p2].pw) else {
            return;
        };
        if pj.failed
            || !a.partitioned()
            || !b.partitioned()
            || a.scheme != pj.scheme
            || b.scheme != pj.scheme
        {
            return;
        }
        // the pairs of partitions joined (get_matching_part_pairs: those
        // in each child join, if the bounds are merged)
        let pos: Vec<Pos> = if pj.bounds.is_none() {
            let Some((pos, bounds, merged)) = self.compute_bounds(&rels[p1], &rels[p2], jointype)
            else {
                rels[j].pw.as_mut().unwrap().failed = true;
                return;
            };
            let pj = rels[j].pw.as_mut().unwrap();
            pj.kids = (0..pos.len()).map(|_| None).collect();
            (pj.pos, pj.bounds, pj.merged) = (pos.clone(), Some(bounds), merged);
            pos
        } else if pj.merged {
            let find = |p: &PwJoin, cj: &JoinRel| {
                (p.kids.iter())
                    .position(|c| c.as_ref().is_some_and(|c| c.relids.is_subset(&cj.relids)))
            };
            let mut pos = Vec::new();
            for (i, cj) in pj.kids.iter().enumerate() {
                let k = pj.pos[i].2;
                let Some(cj) = cj else {
                    pos.push((None, None, k));
                    continue;
                };
                match (find(a, cj), find(b, cj)) {
                    (Some(x), Some(y)) => pos.push((Some(x), Some(y), k)),
                    _ => {
                        rels[j].pw.as_mut().unwrap().failed = true;
                        return;
                    }
                }
            }
            pos
        } else {
            let (ba, bb) = (a.bounds.as_ref().unwrap(), b.bounds.as_ref().unwrap());
            if a.merged
                || b.merged
                || a.kids.len() != pj.kids.len()
                || b.kids.len() != pj.kids.len()
                || !bounds_equal(ba, bb)
            {
                return;
            }
            pj.pos.clone()
        };
        for (i, &(x1, x2, k)) in pos.iter().enumerate() {
            let at = |r: usize, x: Option<usize>| {
                let x = x?;
                rels[r].pw.as_ref().unwrap().kids[x].as_ref()
            };
            let empty = |r: usize, x| at(r, x).is_none_or(|c| self.is_dummy(&c.paths));
            let (e1, e2) = (empty(p1, x1), empty(p2, x2));
            let skip = match jointype {
                JoinType::Left | JoinType::Anti => e1,
                _ => e1 || e2,
            };
            if skip {
                continue;
            }
            let (Some(x1), Some(x2)) = (x1, x2) else {
                rels[j].pw.as_mut().unwrap().failed = true;
                return;
            };
            // a pruned partition the join needs
            if at(p1, Some(x1)).is_none() || at(p2, Some(x2)).is_none() {
                rels[j].pw.as_mut().unwrap().failed = true;
                return;
            }
            let kid = &self.kids[k];
            let mut take = |r: usize, x: usize| rels[r].pw.as_mut().unwrap().kids[x].take();
            let (Some(c1), Some(c2)) = (take(p1, x1), take(p2, x2)) else {
                unreachable!("checked above")
            };
            let m = c1.mask | c2.mask;
            let mut tmp = vec![c1, c2];
            let mut by_mask = HashMap::default();
            if let Some(cj) = take(j, i) {
                by_mask.insert(m, 2);
                tmp.push(cj);
            }
            let made = kid.make_join_rel(
                &mut tmp,
                &mut by_mask,
                &mut Vec::new(),
                masks,
                semis,
                sjs,
                0,
                1,
            );
            // the child join's grouped relation (make_grouped_join_rel of
            // the child join)
            if let (Some(st), Some((cj, restrict, kind))) = (kid.eager, made) {
                let mut g: HashMap<Mask, super::eager::Grouped> = HashMap::default();
                for r in tmp.iter_mut() {
                    if let Some(x) = r.grouped.take() {
                        g.insert(r.mask, *x);
                    }
                }
                kid.grouped_join(st, &mut g, &tmp, (cj, 0, 1), &restrict, &kind, sjs.0, semis);
                for r in tmp.iter_mut() {
                    r.grouped = g.remove(&r.mask).map(Box::new);
                }
            }
            let cj = (tmp.len() == 3).then(|| tmp.pop().unwrap());
            let c2 = tmp.pop();
            let c1 = tmp.pop();
            rels[p1].pw.as_mut().unwrap().kids[x1] = c1;
            rels[p2].pw.as_mut().unwrap().kids[x2] = c2;
            rels[j].pw.as_mut().unwrap().kids[i] = cj;
        }
    }

    /// Its positions' solvers' `joininfo` and `kid_param` (and their
    /// sub-positions'), for a problem with relations `prels` and outer
    /// joins `sjs`.
    pub(super) fn set_kid_params(&self, prels: &BTreeSet<usize>, sjs: &[Sj]) {
        for kid in &self.kids {
            let Some(kd) = kid.kid else { continue };
            let (kp, ks) = (kd.child_rels(prels), kd.child_sjs(sjs));
            *kid.joininfo.borrow_mut() = self.joininfo.borrow().clone();
            kid.set_kid_params(&kp, &ks);
            *kid.kid_param.borrow_mut() = Some((kp, Rc::new(ks)));
        }
    }

    /// The parameterized paths of a base relation's partitions, in their
    /// positions' solvers (`kid_param` set), sub-partitions' too.
    pub(super) fn set_kids_param(&self, rel: &mut JoinRel) {
        let Some(pw) = rel.pw.as_deref_mut() else {
            return;
        };
        for (i, c) in pw.kids.iter_mut().enumerate() {
            let (Some(c), Some(kid)) = (c, self.kids.get(pw.pos[i].2)) else {
                continue;
            };
            let kp = kid.kid_param.borrow().clone();
            if let (Some((prels, sjs)), [r]) =
                (kp, &c.relids.iter().copied().collect::<Vec<_>>()[..])
                && (kid.scanrels.contains_key(r) || kid.inh_rels.contains_key(r))
                && !kid.is_dummy(&c.paths)
            {
                c.param.paths = kid.base_ppaths(*r, &prels, &sjs, &c.paths);
            }
            kid.set_kids_param(c);
        }
    }

    /// `setup_simple_grouped_rels` of a base relation's partitions
    /// (`build_simple_grouped_rel` of an other member rel), a
    /// sub-partitioned one's own partitions' too.
    pub(super) fn set_kids_grouped(
        &self,
        rel: &mut JoinRel,
        ojs: &[Sj],
        semis: &[(usize, &SemiJoin, Mask)],
    ) {
        let Some(pw) = rel.pw.as_deref_mut() else {
            return;
        };
        for (i, c) in pw.kids.iter_mut().enumerate() {
            let (Some(c), Some(kid)) = (c, self.kids.get(pw.pos[i].2)) else {
                continue;
            };
            let (Some(st), [r]) = (kid.eager, &c.relids.iter().copied().collect::<Vec<_>>()[..])
            else {
                continue;
            };
            c.grouped =
                (kid.grouped_base(st, *r, (&c.paths, &c.partial), ojs, semis)).map(Box::new);
            kid.set_kids_grouped(c, ojs, semis);
        }
    }

    /// `generate_partitionwise_join_paths`' `generate_grouped_paths` of
    /// each child join's grouped relation (not the topmost join's).
    pub(super) fn grouped_kids_level(&self, rel: &mut JoinRel, top: bool) {
        let Some(PwJoin { kids, pos, .. }) = rel.pw.as_deref_mut().filter(|p| p.partitioned())
        else {
            return;
        };
        for (i, c) in kids.iter_mut().enumerate() {
            let (Some(c), Some(kid)) = (c, self.kids.get(pos[i].2)) else {
                continue;
            };
            // (a partitioned child join's own child joins first)
            kid.grouped_kids_level(c, top);
            if let Some(st) = kid.eager {
                let mut g = c.grouped.take();
                kid.grouped_level(st, g.as_deref_mut(), c, top);
                c.grouped = g;
            }
        }
    }

    /// A FULL (or unflattened LEFT / RIGHT) join item of two partitioned
    /// sides (`sides`: their partitionings and relations): its
    /// partitionwise paths added to `list` (the join's), its partitioning
    /// returned.
    #[allow(clippy::type_complexity)]
    pub(super) fn outer_partitionwise(
        &self,
        oj: &OuterJoin,
        sides: (
            (Option<Box<PwJoin>>, BTreeSet<usize>),
            (Option<Box<PwJoin>>, BTreeSet<usize>),
        ),
        list: &mut Vec<Path>,
    ) -> Result<Option<Box<PwJoin>>> {
        let ((Some(lpw), lrels), (Some(rpw), rrels)) = sides else {
            return Ok(None);
        };
        let wrap = |pw, relids| JoinRel {
            fdw: None,
            fdw_tried: false,
            mask: 0,
            relids,
            rows: 0.0,
            paths: Vec::new(),
            partial: Vec::new(),
            safe: false,
            pw: Some(pw),
            grouped: None,
            param: super::ParamRel::default(),
        };
        let (l, r) = (wrap(lpw, lrels), wrap(rpw, rrels));
        let (a, b, jt) = match oj.jointype {
            JoinType::Right => (&r, &l, JoinType::Left),
            jt => (&l, &r, jt),
        };
        let Some(mut pj) = self.joinrel_pw(a, b, jt, &oj.on) else {
            return Ok(None);
        };
        let (pl, pr) = (l.pw.as_deref().unwrap(), r.pw.as_deref().unwrap());
        match (pl.partitioned() && pr.partitioned())
            .then(|| self.compute_bounds(a, b, jt))
            .flatten()
        {
            Some((pos, bounds, merged)) => {
                pj.kids = (0..pos.len()).map(|_| None).collect();
                (pj.pos, pj.bounds, pj.merged) = (pos, Some(bounds), merged);
            }
            None => {
                pj.failed = true;
                return Ok(Some(pj));
            }
        }
        for i in 0..pj.kids.len() {
            // (positions are outer side first)
            let (xa, xb, k) = pj.pos[i];
            let (xl, xr) = match oj.jointype {
                JoinType::Right => (xb, xa),
                _ => (xa, xb),
            };
            fn at(p: &PwJoin, x: Option<usize>) -> Option<&JoinRel> {
                x.and_then(|x| p.kids[x].as_ref())
            }
            let (kl, kr) = (at(pl, xl), at(pr, xr));
            let empty = |k: Option<&JoinRel>| k.is_none_or(|k| self.is_dummy(&k.paths));
            let (ea, eb) = match oj.jointype {
                JoinType::Right => (empty(kr), empty(kl)),
                _ => (empty(kl), empty(kr)),
            };
            let skip = match jt {
                JoinType::Left => ea,
                _ => ea && eb,
            };
            if skip {
                continue;
            }
            let (Some(kl), Some(kr)) = (kl, kr) else {
                pj.failed = true;
                return Ok(Some(pj));
            };
            let kid = &self.kids[k];
            let side = |k: &JoinRel| (k.paths.clone(), Vec::new(), k.relids.clone());
            let (mut paths, _) = kid.outer_join_paths(oj, side(kl), side(kr))?;
            // a child join of sub-partitioned partitions: partitionwise too
            // ponytail: only of two tables
            let sub_pw = |k: &JoinRel| -> Result<(Option<Box<PwJoin>>, BTreeSet<usize>)> {
                let pw = match k.relids.iter().collect::<Vec<_>>()[..] {
                    [&r] => kid.base_pw(&Item::Rel(r), 0)?,
                    _ => None,
                };
                Ok((pw, k.relids.clone()))
            };
            let pw = kid.outer_partitionwise(oj, (sub_pw(kl)?, sub_pw(kr)?), &mut paths)?;
            pj.kids[i] = Some(JoinRel {
                fdw: None,
                fdw_tried: false,
                mask: 0,
                relids: &kl.relids | &kr.relids,
                rows: cheapest(&paths).est.rows,
                paths,
                partial: Vec::new(),
                safe: false,
                pw,
                grouped: None,
                param: super::ParamRel::default(),
            });
        }
        let mut rel = JoinRel {
            fdw: None,
            fdw_tried: false,
            mask: 0,
            relids: &l.relids | &r.relids,
            rows: 0.0,
            paths: std::mem::take(list),
            partial: Vec::new(),
            safe: false,
            pw: Some(pj),
            grouped: None,
            param: super::ParamRel::default(),
        };
        self.partitionwise_paths(&mut rel);
        *list = rel.paths;
        Ok(rel.pw)
    }

    /// `generate_partitionwise_join_paths`: an Append of the child joins'
    /// cheapest paths (`add_paths_to_append_rel`).
    pub(super) fn partitionwise_paths(&self, rel: &mut JoinRel) {
        // (a base relation's partitions aren't joins)
        if rel.relids.len() < 2 {
            return;
        }
        // child joins partitioned themselves first
        if let Some(pj) = rel.pw.as_deref_mut().filter(|p| p.partitioned()) {
            for (i, k) in pj.kids.iter_mut().enumerate() {
                if let (Some(k), Some(kid)) = (k, self.kids.get(pj.pos[i].2)) {
                    kid.partitionwise_paths(k);
                }
            }
        }
        let Some(pj) = rel.pw.as_deref().filter(|p| p.partitioned()) else {
            return;
        };
        if self.is_dummy(&rel.paths) {
            return;
        }
        let mut live = Vec::new();
        for (i, k) in pj.kids.iter().enumerate() {
            let Some(k) = k else { continue };
            if k.paths.is_empty() {
                rel.pw.as_mut().unwrap().failed = true;
                return;
            }
            if self.is_dummy(&k.paths) {
                continue;
            }
            live.push((pj.pos[i].2, cheapest(&k.paths), &k.paths));
        }
        if live.is_empty() {
            rel.paths = dummy_paths(&rel.paths, &rel.relids);
            rel.rows = 0.0;
            return;
        }
        // planner hooks against joining it partitionwise (`PGS_APPEND`,
        // `PGS_MERGE_APPEND` cleared)
        let off = (self.rel_advice(&rel.relids).1 < 0) as u32;
        let width = cheapest(&rel.paths).est.width;
        let total: Vec<(usize, Path, bool)> = (live.iter())
            .map(|(i, p, _)| (*i, p.clone(), false))
            .collect();
        let mut path = self.pw_append_path(&total, None, rel, width);
        path.disabled += off;
        self.add_path(&mut rel.paths, path);
        // under a LIMIT, each child's cheapest path for its fraction too
        // (add_paths_to_append_rel's startup subpaths,
        // get_cheapest_fractional_path)
        let tuple_fraction = match self.limit {
            Some((off, Some(Some(n)))) if !matches!(off, Some(None)) => {
                Some(n + off.flatten().unwrap_or(0.0))
            }
            Some(_) => Some(0.1),
            None => None,
        };
        let pick = |best: &Path, paths: &mut dyn Iterator<Item = &Path>, t: f64| -> Path {
            let f = match t {
                t if t >= 1.0 && best.est.rows > 0.0 => t / best.est.rows,
                t => t,
            };
            let cost = |p: &Path| match f {
                f if f <= 0.0 || f >= 1.0 => p.est.total,
                f => p.est.startup + f * (p.est.total - p.est.startup),
            };
            let mut b = best.clone();
            for p in paths {
                if (p.disabled, cost(p)) < (b.disabled, cost(&b)) {
                    b = p.clone();
                }
            }
            b
        };
        if let Some(t) = tuple_fraction {
            let frac: Vec<(usize, Path, bool)> = (live.iter())
                .map(|(i, best, paths)| (*i, pick(best, &mut paths.iter(), t), false))
                .collect();
            if (frac.iter().zip(&live)).any(|(f, (_, b, _))| !Rc::ptr_eq(&f.1.shape, &b.shape)) {
                let mut path = self.pw_append_path(&frac, None, rel, width);
                path.disabled += off;
                self.add_path(&mut rel.paths, path);
            }
        }
        // generate_orderedappend_paths: a Merge Append on each ordering a
        // child join has, of each child's cheapest path in that order (the
        // cheapest total, then for a LIMIT the cheapest fractional), else
        // its cheapest path sorted
        // (one child join: an Append of each of its sorted paths, which
        // keeps its order; create_append_path of one child)
        if let [(i, _, paths)] = &live[..] {
            for p in paths.iter().filter(|p| !p.pathkeys.is_empty()) {
                let mut path = self.pw_append_path(&[(*i, p.clone(), false)], None, rel, width);
                path.disabled += off;
                self.add_path(&mut rel.paths, path);
            }
        }
        if live.len() < 2 {
            return;
        }
        let mut orders: Vec<Vec<Pk>> = Vec::new();
        for (_, _, paths) in &live {
            for p in paths.iter() {
                if !p.pathkeys.is_empty() && !orders.contains(&p.pathkeys) {
                    orders.push(p.pathkeys.clone());
                }
            }
        }
        for pk in orders {
            let sorted = |paths: &[Path]| -> Vec<Path> {
                (paths.iter())
                    .filter(|p| contained_in(&pk, &p.pathkeys))
                    .cloned()
                    .collect()
            };
            let kids: Vec<(usize, Path, bool)> = (live.iter())
                .map(|(i, best, paths)| match sorted(paths) {
                    s if s.is_empty() => (*i, best.clone(), true),
                    s => (*i, cheapest(&s), false),
                })
                .collect();
            let mut path = self.pw_append_path(&kids, Some(&pk), rel, width);
            path.disabled += off;
            self.add_path(&mut rel.paths, path);
            if let Some(t) = tuple_fraction {
                let frac: Vec<(usize, Path, bool)> = (live.iter())
                    .map(|(i, best, paths)| match sorted(paths) {
                        s if s.is_empty() => (*i, best.clone(), true),
                        s => (*i, pick(&cheapest(&s), &mut s.iter(), t), false),
                    })
                    .collect();
                if (frac.iter().zip(&kids)).any(|(f, k)| !Rc::ptr_eq(&f.1.shape, &k.1.shape)) {
                    let mut path = self.pw_append_path(&frac, Some(&pk), rel, width);
                    path.disabled += off;
                    self.add_path(&mut rel.paths, path);
                }
            }
        }
    }

    /// The last solved problem's join relation, if partitioned, for
    /// partitionwise aggregation: an Append of its child joins' cheapest
    /// paths, its partition key expressions (`partexprs`) and their
    /// collations.
    /// Also each live child join's grouped paths (eager aggregation:
    /// their solver chain, the paths). A partitioned child join is
    /// replaced by its own child joins (`create_ordinary_grouping_paths`
    /// recursing), their keys added to the join's: grouped fully only if
    /// every level's are grouping keys.
    /// ponytail: a sub-level not grouped by its keys makes the whole
    /// grouping partial (stock finalizes that level's own).
    #[allow(clippy::type_complexity)]
    pub(super) fn pw_input(
        &self,
    ) -> Option<(
        Rc<Shape>,
        Vec<Vec<Expr>>,
        Vec<Oid>,
        Vec<(Vec<usize>, Vec<Path>)>,
    )> {
        let pj = self.top_pw.take()?;
        if !pj.partitioned() {
            return None;
        }
        let mut live = Vec::new();
        let mut grouped = Vec::new();
        let mut relids = BTreeSet::new();
        let mut keys = pj.keys.clone();
        let mut colls: Vec<Oid> = (self.base(&pj).key.cols.iter())
            .map(|c| c.collation)
            .collect();
        for (i, k) in pj.kids.iter().enumerate() {
            let Some(k) = k else { continue };
            if k.paths.is_empty() {
                return None;
            }
            if self.is_dummy(&k.paths) {
                continue;
            }
            let ks = self.kids.get(pj.pos[i].2)?;
            let kd = ks.kid?;
            relids.extend(k.relids.iter().map(|&r| kd.to_parent_rel(r)));
            let mut sub = Vec::new();
            let shape = ks.pw_expand(k, vec![pj.pos[i].2], &mut grouped, &mut sub);
            for (ks2, c) in sub {
                keys.push(ks2.iter().map(|e| kd.to_parent(e)).collect());
                colls.push(c);
            }
            live.push((pj.pos[i].2, shape, false));
        }
        if live.is_empty() || relids.len() < 2 {
            return None;
        }
        Some((
            Rc::new(Shape::PwAppend(live, relids, None)),
            keys,
            colls,
            grouped,
        ))
    }

    /// Child join `k` (this solver's, at position chain `at`) for
    /// partitionwise aggregation: its cheapest path and grouped paths, or
    /// if partitioned itself, a plain Append of its child joins' (which
    /// the parent's flattens, `pw_append`), their grouped paths, and its
    /// key columns (over its relations, each with its collation) added to
    /// `keys`.
    fn pw_expand(
        &self,
        k: &JoinRel,
        at: Vec<usize>,
        out: &mut Vec<(Vec<usize>, Vec<Path>)>,
        keys: &mut Vec<(Vec<Expr>, Oid)>,
    ) -> Rc<Shape> {
        if let Some(pj) = k.pw.as_deref().filter(|p| p.partitioned()) {
            let (mut live, mut leaves, mut ks) = (Vec::new(), Vec::new(), Vec::new());
            let mut ok = true;
            for (x, c) in pj.kids.iter().enumerate() {
                let Some(c) = c else { continue };
                if self.is_dummy(&c.paths) {
                    continue;
                }
                let s = pj.pos[x].2;
                let (Some(sub), false) = (self.kids.get(s), c.paths.is_empty()) else {
                    ok = false;
                    break;
                };
                let Some(kd) = sub.kid else {
                    ok = false;
                    break;
                };
                let mut at = at.clone();
                at.push(s);
                let mut sk = Vec::new();
                live.push((s, sub.pw_expand(c, at, &mut leaves, &mut sk), false));
                ks.extend(sk.into_iter().map(|(es, c)| {
                    let es: Vec<Expr> = es.iter().map(|e| kd.to_parent(e)).collect();
                    (es, c)
                }));
            }
            // (one live child join: no Append to flatten)
            if ok && live.len() > 1 {
                let colls = self.base(pj).key.cols.iter().map(|c| c.collation);
                keys.extend(pj.keys.iter().cloned().zip(colls));
                keys.extend(ks);
                out.extend(leaves);
                return Rc::new(Shape::PwAppend(live, k.relids.clone(), None));
            }
        }
        let gp = (k.grouped.as_ref())
            .filter(|g| !g.paths.is_empty() && !self.is_dummy(&g.paths))
            .map_or(Vec::new(), |g| g.paths.clone());
        out.push((at, gp));
        cheapest(&k.paths).shape.clone()
    }

    /// An Append of child join paths (`create_append_path`, `cost_append`);
    /// with `merge` keys a Merge Append (`create_merge_append_path`,
    /// `cost_merge_append`), the children flagged sorted first.
    fn pw_append_path(
        &self,
        live: &[(usize, Path, bool)],
        merge: Option<&[Pk]>,
        rel: &JoinRel,
        width: i32,
    ) -> Path {
        let shape = |live: &[(usize, Path, bool)]| {
            Rc::new(Shape::PwAppend(
                live.iter()
                    .map(|(i, p, s)| (*i, p.shape.clone(), *s))
                    .collect(),
                rel.relids.clone(),
                merge.map(|k| Rc::new(k.to_vec())),
            ))
        };
        if let Some(keys) = merge {
            let cp = self.est.cp;
            let (mut startup, mut total, mut rows, mut disabled) = (0.0, 0.0, 0.0, 0);
            for (_, p, sort) in live {
                let e = match sort {
                    true => cp.sort(p.est, None),
                    false => p.est,
                };
                disabled += p.disabled + (*sort && !self.en.sort) as u32;
                (startup, total, rows) = (startup + e.startup, total + e.total, rows + e.rows);
            }
            let n = (live.len() as f64).max(2.0);
            let cmp = 2.0 * cp.cpu_operator_cost;
            let heap = cmp * n * n.log2();
            let run = rows * cmp * n.log2() + cp.cpu_tuple_cost * 0.5 * rows;
            return Path {
                par_unsafe: true,
                disabled,
                est: Est {
                    startup: heap + startup,
                    total: heap + run + total,
                    rows,
                    width,
                },
                shape: shape(live),
                pathkeys: keys.to_vec(),
            };
        }
        if let [(_, p, _)] = live {
            // (setrefs.c removes an Append of one child: it costs nothing)
            Path {
                par_unsafe: true,
                est: Est { width, ..p.est },
                shape: shape(live),
                ..p.clone()
            }
        } else {
            // cost_append (a child join's own plain Append is flattened
            // into this one, its per-row charge with it:
            // accumulate_append_subpath)
            let cpu = self.est.cp.cpu_tuple_cost * 0.5;
            let rows: f64 = live.iter().map(|(_, p, _)| p.est.rows).sum();
            let own = |p: &Path| match &*p.shape {
                Shape::PwAppend(kids, _, None) if kids.len() > 1 => cpu * p.est.rows,
                _ => 0.0,
            };
            let total: f64 = (live.iter())
                .map(|(_, p, _)| p.est.total - own(p))
                .sum::<f64>()
                + cpu * rows;
            Path {
                par_unsafe: true,
                disabled: live.iter().map(|(_, p, _)| p.disabled).sum(),
                est: Est {
                    startup: live[0].1.est.startup,
                    total,
                    rows,
                    width,
                },
                shape: shape(live),
                pathkeys: Vec::new(),
            }
        }
    }
}

/// The children of `p`, a partitionwise join's plain Append,
/// each projected to `tlist` (Vars over `p`'s columns) with `layout`
/// instead.
fn flatten(p: &Plan, tlist: &[Expr], layout: &[(usize, i16)]) -> Option<Vec<Plan>> {
    let Plan::Append {
        children,
        apprelid: 0,
        parallel: 0,
        merge,
        ..
    } = p
    else {
        return None;
    };
    if !merge.is_empty() {
        return None;
    }
    (children.iter())
        .map(|c| {
            let Plan::Project {
                tlist: ct,
                layout: cl,
                child,
            } = c
            else {
                return None;
            };
            let tlist = (tlist.iter())
                .map(|e| match e {
                    Expr::Var(v) => {
                        let i = cl.iter().position(|&x| x == (v.varno, v.varattno))?;
                        Some(ct[i].clone())
                    }
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Plan::Project {
                tlist,
                layout: layout.to_vec(),
                child: child.clone(),
            })
        })
        .collect()
}

impl Builder<'_> {
    /// The plan of `shape` at position chain `at` (a position, its
    /// sub-partitioned partitions' position, ...) projected to the top
    /// parent's columns (its own, as over the top parents).
    pub(super) fn pw_child(&self, at: &[usize], shape: &Rc<Shape>) -> Plan {
        let kd = &self.kids[at[0]];
        let b = Builder {
            kid: Some(kd),
            clauses: &kd.clauses,
            kept: &kd.kept,
            members: &kd.members,
            lparams: &kd.lparams,
            phvs: &kd.phvs,
            kids: &kd.sub,
            scoped: &[],
            ..*self
        };
        if at.len() > 1
            && let Plan::Project {
                tlist,
                layout,
                child,
            } = b.pw_child(&at[1..], shape)
        {
            let layout = layout.iter().map(|&(r, a)| kd.back(r, a)).collect();
            return Plan::Project {
                tlist,
                layout,
                child,
            };
        }
        let p = b.build(shape);
        let layout: Vec<(usize, i16)> = p.layout();
        let tlist = (layout.iter())
            .map(|&(r, a)| {
                let att = kd.relid(r).and_then(|o| self.cat.attribute(o, a));
                crate::analyze::var(
                    r,
                    a,
                    att.map_or(0, |a| a.atttypid),
                    att.map_or(-1, |a| a.atttypmod),
                    att.map_or(0, |a| a.attcollation),
                )
            })
            .collect();
        Plan::Project {
            tlist,
            layout: layout.iter().map(|&(r, a)| kd.back(r, a)).collect(),
            child: Box::new(p),
        }
    }

    /// A partitionwise join's Append: each child join projected to the
    /// parent join's columns (child 0's, as the parent's).
    pub(super) fn pw_append(
        &self,
        children: &[(usize, Rc<Shape>, bool)],
        relids: &BTreeSet<usize>,
        merge: Option<&[Pk]>,
    ) -> Plan {
        let built: Vec<(&Kid, Plan)> = (children.iter())
            .map(|(i, s, sort)| {
                let kd = &self.kids[*i];
                let b = Builder {
                    kid: Some(kd),
                    clauses: &kd.clauses,
                    kept: &kd.kept,
                    members: &kd.members,
                    lparams: &kd.lparams,
                    phvs: &kd.phvs,
                    kids: &kd.sub,
                    scoped: &[],
                    ..*self
                };
                let p = b.build(s);
                let p = match (sort, merge) {
                    (true, Some(keys)) => b.sort(p, keys),
                    _ => p,
                };
                (kd, p)
            })
            .collect();
        let mut canon: Vec<(usize, i16)> = (built[0].1.layout().into_iter())
            .map(|(r, a)| built[0].0.back(r, a))
            .collect();
        // (in the parent join's build_joinrel_tlist order: a Merge
        // Append's keys are the first matching columns)
        let order = self.join_order.order(relids, &canon);
        canon = order.into_iter().map(|i| canon[i]).collect();
        // a Merge Append's keys: the first members among the columns
        // needed above, else expressions each child computes after them
        // (prepare_sort_from_pathkeys over the child joins' targets)
        let (sk, kexprs) = match merge {
            Some(keys) => self.sort_keys(&canon, keys, |c| self.needed_above(c, relids)),
            None => (Vec::new(), Vec::new()),
        };
        let computed = merge.is_some_and(|k| sk.len() == k.len());
        let mut out: Vec<Plan> = Vec::new();
        for (kd, p) in built {
            let tlist: Vec<Expr> = (canon.iter())
                .map(|&(r, a)| {
                    let (cr, ca) = kd.fwd(r, a);
                    let att = kd.relid(cr).and_then(|o| self.cat.attribute(o, ca));
                    crate::analyze::var(
                        cr,
                        ca,
                        att.map_or(0, |a| a.atttypid),
                        att.map_or(-1, |a| a.atttypmod),
                        att.map_or(0, |a| a.attcollation),
                    )
                })
                .collect();
            // a child join's own partitionwise Append: its children go
            // into this one (accumulate_append_subpath), projected
            // straight to these columns
            if merge.is_none()
                && let Some(flat) = flatten(&p, &tlist, &canon)
            {
                out.extend(flat);
                continue;
            }
            let mut tlist = tlist;
            if computed {
                for e in &kexprs {
                    let mut e = e.clone();
                    crate::nodes::read::map_vars(&mut e, 0, &mut |v, d| {
                        if d != 0 || v.varlevelsup != 0 {
                            return None;
                        }
                        let (r, a) = kd.fwd(v.varno, v.varattno);
                        Some(Expr::Var(Var {
                            varno: r,
                            varattno: a,
                            ..v.clone()
                        }))
                    });
                    tlist.push(e);
                }
            }
            out.push(Plan::Project {
                tlist,
                layout: canon.clone(),
                child: Box::new(p),
            });
        }
        if out.len() == 1 {
            return out.pop().unwrap();
        }
        let mut append = Plan::Append {
            children: out,
            apprelid: 0,
            relid: 0,
            cols: relids.iter().map(|&r| r as i16).collect(),
            prune: Vec::new(),
            merge: Vec::new(),
            exprs: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        };
        // (the merge keys over the parent join's columns; keys it can't
        // name sort the plain Append instead)
        if computed && let Plan::Append { merge, exprs, .. } = &mut append {
            *merge = sk;
            // (shown over the parent join: its PlaceHolderVars' expressions)
            *exprs = kexprs;
            for e in exprs.iter_mut() {
                self.expand_phvs(e);
            }
        } else if let Some(keys) = merge {
            match self.sort(append.clone(), keys) {
                Plan::Sort {
                    keys: sk, exprs, ..
                } if exprs.is_empty() && sk.len() == keys.len() => {
                    if let Plan::Append { merge, .. } = &mut append {
                        *merge = sk;
                    }
                }
                sorted => return sorted,
            }
        }
        append
    }
}
