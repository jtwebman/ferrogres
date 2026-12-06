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
//! ponytail: equal bounds only (no `partition_bounds_merge`), one
//! partitioning level, no FULL joins, no partial or ordered (Merge) Appends
//! of child joins, no LATERAL references or join PlaceHolderVars.

use super::*;
use crate::partition::{Bounds, PartKey};
use crate::plan::indxpath;
use crate::plan::inherit::{MemberScan, child_attno, translate};

/// The partitioned tables of a join search, by range table index.
pub(in crate::plan) struct Setup {
    pub rels: HashMap<usize, Base>,
    /// The most partitions any of them has.
    pub nparts: usize,
    /// `partition_bounds_merge` of two of them with unequal bounds, by
    /// (outer, inner, join class: 0 inner/semi, 1 left/anti, 2 full): the
    /// partitions joined at each position and its solver.
    merges: HashMap<(usize, usize, u8), Vec<Pos>>,
    /// The (parent, partition) maps of the merged positions' solvers
    /// (numbered from `nparts`).
    pub extra: Vec<Vec<(usize, InhChild)>>,
}

/// A position of a partitioned join: its two inputs' partitions (indexes
/// into their `kids`) and the solver of its child join.
type Pos = (Option<usize>, Option<usize>, usize);

/// A partitioned table of the join search (`RelOptInfo`'s partitioning
/// fields).
pub(in crate::plan) struct Base {
    /// Its `PartitionScheme` (equal ids: equal schemes).
    scheme: usize,
    key: PartKey,
    bounds: Bounds,
    /// The partition key expressions, over the table.
    keys: Vec<Expr>,
    /// Per partition (bound order): its member, None if pruned.
    pub kids: Vec<Option<InhChild>>,
}

/// One partition position: the join search's clauses and equivalence
/// members over that position's partitions.
pub(in crate::plan) struct Kid {
    pub clauses: Vec<Expr>,
    pub members: Members,
    pub req: HashMap<usize, BTreeSet<usize>>,
    /// (parent, member) of each partitioned table with a partition here.
    map: Vec<(usize, InhChild)>,
}

impl Kid {
    pub(in crate::plan) fn new(
        setup: &Setup,
        i: usize,
        clauses: &[Expr],
        members: &Members,
        req: &HashMap<usize, BTreeSet<usize>>,
    ) -> Kid {
        let map: Vec<(usize, InhChild)> = (setup.rels.iter())
            .filter_map(|(&r, b)| Some((r, b.kids.get(i)?.clone()?)))
            .collect();
        Kid::with_map(map, clauses, members, req)
    }

    /// A position's solver data for these (parent, partition) pairs.
    pub(in crate::plan) fn with_map(
        map: Vec<(usize, InhChild)>,
        clauses: &[Expr],
        members: &Members,
        req: &HashMap<usize, BTreeSet<usize>>,
    ) -> Kid {
        let tr = |e: &Expr| {
            let mut e = e.clone();
            for (r, c) in &map {
                translate(&mut e, *r, c);
            }
            e
        };
        let rel = |r: usize| map.iter().find(|m| m.0 == r).map_or(r, |m| m.1.rti);
        Kid {
            clauses: clauses.iter().map(tr).collect(),
            members: Members(
                (members.0.iter())
                    .map(|m| {
                        let expr = tr(&m.expr);
                        Member {
                            relids: varnos(&expr),
                            expr,
                            typ: m.typ,
                        }
                    })
                    .collect(),
            ),
            req: (req.iter())
                .map(|(&c, rs)| (c, rs.iter().map(|&r| rel(r)).collect()))
                .collect(),
            map,
        }
    }

    /// A parent's column as this position's partition's.
    fn fwd(&self, r: usize, a: i16) -> (usize, i16) {
        match self.map.iter().find(|m| m.0 == r) {
            Some((_, c)) => (c.rti, child_attno(c, a)),
            None => (r, a),
        }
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
    /// The base table whose bounds it has.
    bounds: usize,
    keys: Vec<Vec<Expr>>,
    nkeys: Vec<Vec<Expr>>,
    /// Per partition: the child join (or child table), None if pruned or
    /// (a join) proven empty.
    pub kids: Vec<Option<JoinRel>>,
    /// Per partition: the inputs' partitions and its solver.
    pos: Vec<Pos>,
    /// A base table's.
    base: bool,
    /// Merged bounds (`partbounds_merged`): its (outer, inner) tables.
    merged: Option<(usize, usize)>,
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
    ) -> Result<Option<Setup>> {
        let Some(env) = self.g.env else {
            return Ok(None);
        };
        // (a representative table of each scheme)
        let mut schemes: Vec<usize> = Vec::new();
        let mut rels: HashMap<usize, Base> = HashMap::new();
        for &r in srels {
            let RteKind::Relation {
                relid,
                relkind: b'p',
                ..
            } = self.q.rte(r).kind
            else {
                continue;
            };
            let (Some((scans, _)), Some(members)) = (param_inh.get(&r), self.inh.get(&r)) else {
                continue;
            };
            // ponytail: no columns computed over the parent's scan (whole
            // rows, PlaceHolderVars)
            if self.virt.contains_key(&r)
                || self.phv_quals.contains_key(&r)
                || self.q.placeholders.iter().any(|p| p.rti == r)
                || (self.upper_needed.get(&r).into_iter().flatten())
                    .any(|&a| a >= PHV_ATTNO || a == 0)
            {
                continue;
            }
            let key = crate::partition::part_key(self.cat, relid)?;
            let desc = crate::partition::part_desc(self.cat, &key, relid)?;
            let Some(bounds) = desc.bounds.clone() else {
                continue;
            };
            // ponytail: one partitioning level
            if desc.is_leaf.iter().any(|l| !l) {
                continue;
            }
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
            let kids: Vec<Option<InhChild>> = (desc.oids.iter())
                .map(|o| members.iter().find(|c| c.relid == *o).cloned())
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
                    merge: want.merge.iter().map(|(e, f)| (tr(e), *f)).collect(),
                    ..Default::default()
                };
                let sr = m.scanrel(self);
                let paths = indxpath::scan_paths(self.cat, env, &w, &sr)?;
                plans.insert(m.c.rti, paths);
                scanrels.insert(m.c.rti, sr);
            }
            let b = Base {
                scheme: 0,
                key,
                bounds,
                keys,
                kids,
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
        let nparts = rels.values().map(|b| b.kids.len()).max().unwrap_or(0);
        // partition_bounds_merge of each two tables of a scheme with
        // unequal bounds, for each join class
        let mut merges = HashMap::new();
        let mut extra: Vec<Vec<(usize, InhChild)>> = Vec::new();
        let mut keys: Vec<usize> = rels.keys().copied().collect();
        keys.sort();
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
                    let Some(pairs) = crate::partition::bounds_merge(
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
                    let pos = (pairs.into_iter())
                        .map(|(x, y)| {
                            let k = match (
                                x.and_then(|x| a.kids[x].clone()),
                                y.and_then(|y| b.kids[y].clone()),
                            ) {
                                (Some(c1), Some(c2)) => {
                                    extra.push(vec![(r1, c1), (r2, c2)]);
                                    nparts + extra.len() - 1
                                }
                                _ => usize::MAX,
                            };
                            (x, y, k)
                        })
                        .collect();
                    merges.insert((r1, r2, class), pos);
                }
            }
        }
        Ok(Some(Setup {
            rels,
            nparts,
            merges,
            extra,
        }))
    }
}

impl<'s, 'a> Solver<'s, 'a> {
    /// The solver of partition position `kd`.
    pub(super) fn kid(&self, kd: &'a Kid) -> Solver<'s, 'a> {
        Solver {
            est: self.est,
            plans: self.plans,
            clauses: &kd.clauses,
            hashop: self.hashop.clone(),
            mclause: self.mclause.clone(),
            members: &kd.members,
            ec: self.ec,
            joinclauses: self.joinclauses.clone(),
            query: self.query.clone(),
            qp: self.qp.clone(),
            unordered: self.unordered.clone(),
            en: self.en,
            env: self.env,
            scanrels: self.scanrels,
            inh_rels: self.inh_rels,
            ppaths: RefCell::default(),
            pvars: self.pvars,
            next_param: self.next_param,
            semi_unique: RefCell::default(),
            lateral: self.lateral,
            lparams: self.lparams,
            phvs: self.phvs,
            distinct: self.distinct,
            req: &kd.req,
            top_partial: RefCell::default(),
            eager: None,
            top_grouped: RefCell::default(),
            limit: self.limit,
            kids: Vec::new(),
            pw: None,
            kid: Some(kd),
            top_pw: RefCell::default(),
        }
    }

    /// The partitioning of base item `it` (a partitioned table's), its
    /// partitions as child relations.
    pub(super) fn base_pw(&self, it: &Item, mask: u32) -> Result<Option<Box<PwJoin>>> {
        // (a semi or anti join's RHS of one table: that table)
        let r = match it {
            Item::Rel(r) => r,
            Item::Semi(sj) => match &sj.right.items[..] {
                [Item::Rel(r)] if sj.right.ojs.is_empty() && sj.right.consts.is_empty() => r,
                _ => return Ok(None),
            },
            Item::Outer(_) => return Ok(None),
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
                    Some(JoinRel {
                        mask,
                        rows: cheapest(&paths).est.rows,
                        relids,
                        paths,
                        partial: Vec::new(),
                        safe: false,
                        pw: None,
                    })
                }
                None => None,
            });
        }
        Ok(Some(Box::new(PwJoin {
            scheme: b.scheme,
            bounds: *r,
            keys: b.keys.iter().map(|k| vec![k.clone()]).collect(),
            nkeys: vec![Vec::new(); b.keys.len()],
            pos: (0..kids.len()).map(|i| (Some(i), Some(i), i)).collect(),
            kids,
            base: true,
            merged: None,
        })))
    }

    fn base(&self, pj: &PwJoin) -> &'s Base {
        &self.pw.expect("partitioned").rels[&pj.bounds]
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
        // compute_partition_bounds: equal bounds, else merged ones (of two
        // tables only)
        let (ba, bb) = (self.base(pa), self.base(pb));
        if pa.merged.is_some() || pb.merged.is_some() {
            return None;
        }
        let (pos, merged) =
            if ba.kids.len() == bb.kids.len() && bounds_equal(&ba.bounds, &bb.bounds) {
                let n = ba.kids.len();
                ((0..n).map(|i| (Some(i), Some(i), i)).collect(), None)
            } else {
                if !pa.base || !pb.base {
                    return None;
                }
                let class = match jointype {
                    JoinType::Inner | JoinType::Semi => 0,
                    JoinType::Full => 2,
                    _ => 1,
                };
                let pos = self.pw?.merges.get(&(pa.bounds, pb.bounds, class))?.clone();
                (pos, Some((pa.bounds, pb.bounds)))
            };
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
            bounds: pa.bounds,
            keys,
            nkeys,
            kids: (0..pos.len()).map(|_| None).collect(),
            pos,
            base: false,
            merged,
        }))
    }

    /// `have_partkey_equi_join` (`quals`: an outer join's own clauses).
    fn partkey_equi_join(&self, a: &JoinRel, b: &JoinRel, quals: &[usize]) -> bool {
        let (pa, pb) = (a.pw.as_deref().unwrap(), b.pw.as_deref().unwrap());
        let key = &self.base(pa).key;
        let n = key.cols.len();
        let mut known = vec![false; n];
        let cat = self.est.cat;
        // match_expr_to_partition_keys
        let find = |e: &Expr, p: &PwJoin, strict: bool| {
            let mut e = e;
            while let Expr::Relabel(r) = e {
                e = &r.arg;
            }
            (0..n).find(|&k| {
                p.keys[k].iter().any(|x| same_member(x, e))
                    || strict && p.nkeys[k].iter().any(|x| same_member(x, e))
            })
        };
        for &c in quals {
            if self.mclause[c].is_none() && !self.hashop[c] {
                continue;
            }
            let Expr::Op(o) = &self.clauses[c] else {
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
                self.hashop[c] && cat.amops_of(o.opno).any(|m| m.amopfamily == fam)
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
        masks: &[(usize, u32)],
        semis: &[(usize, &SemiJoin, u32)],
        ext: &BTreeSet<usize>,
        sjs: (&[Sj], &[SjMask]),
    ) {
        let (Some(pj), Some(a), Some(b)) = (&rels[j].pw, &rels[p1].pw, &rels[p2].pw) else {
            return;
        };
        let same = match pj.merged {
            // (the pair the bounds were merged for)
            Some(m) => a.base && b.base && (a.bounds, b.bounds) == m,
            None => {
                a.merged.is_none()
                    && b.merged.is_none()
                    && a.kids.len() == pj.kids.len()
                    && b.kids.len() == pj.kids.len()
                    && bounds_equal(&self.base(a).bounds, &self.base(b).bounds)
            }
        };
        if a.scheme != pj.scheme || b.scheme != pj.scheme || !same {
            return;
        }
        for i in 0..pj.kids.len() {
            let (x1, x2, k) = rels[j].pw.as_ref().unwrap().pos[i];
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
                rels[j].pw = None;
                return;
            };
            let kid = &self.kids[k];
            let mut take = |r: usize, x: usize| rels[r].pw.as_mut().unwrap().kids[x].take();
            let (c1, c2) = (take(p1, x1), take(p2, x2));
            let (Some(c1), Some(c2)) = (c1, c2) else {
                // a pruned partition the join needs
                rels[j].pw = None;
                return;
            };
            let m = c1.mask | c2.mask;
            let mut tmp = vec![c1, c2];
            let mut by_mask = HashMap::new();
            if let Some(cj) = take(j, i) {
                by_mask.insert(m, 2);
                tmp.push(cj);
            }
            kid.make_join_rel(
                &mut tmp,
                &mut by_mask,
                &mut Vec::new(),
                masks,
                semis,
                ext,
                sjs,
                0,
                1,
            );
            let cj = (tmp.len() == 3).then(|| tmp.pop().unwrap());
            let c2 = tmp.pop();
            let c1 = tmp.pop();
            rels[p1].pw.as_mut().unwrap().kids[x1] = c1;
            rels[p2].pw.as_mut().unwrap().kids[x2] = c2;
            rels[j].pw.as_mut().unwrap().kids[i] = cj;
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
            mask: 0,
            relids,
            rows: 0.0,
            paths: Vec::new(),
            partial: Vec::new(),
            safe: false,
            pw: Some(pw),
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
                return Ok(None);
            };
            let kid = &self.kids[k];
            let side = |k: &JoinRel| (k.paths.clone(), Vec::new(), k.relids.clone());
            let (paths, _) = kid.outer_join_paths(oj, side(kl), side(kr))?;
            pj.kids[i] = Some(JoinRel {
                mask: 0,
                relids: &kl.relids | &kr.relids,
                rows: cheapest(&paths).est.rows,
                paths,
                partial: Vec::new(),
                safe: false,
                pw: None,
            });
        }
        let mut rel = JoinRel {
            mask: 0,
            relids: &l.relids | &r.relids,
            rows: 0.0,
            paths: std::mem::take(list),
            partial: Vec::new(),
            safe: false,
            pw: Some(pj),
        };
        self.partitionwise_paths(&mut rel);
        *list = rel.paths;
        Ok(rel.pw)
    }

    /// `generate_partitionwise_join_paths`: an Append of the child joins'
    /// cheapest paths (`add_paths_to_append_rel`).
    pub(super) fn partitionwise_paths(&self, rel: &mut JoinRel) {
        let Some(pj) = rel.pw.as_deref() else {
            return;
        };
        if self.is_dummy(&rel.paths) {
            return;
        }
        let mut live = Vec::new();
        for (i, k) in pj.kids.iter().enumerate() {
            let Some(k) = k else { continue };
            if k.paths.is_empty() {
                rel.pw = None;
                return;
            }
            if self.is_dummy(&k.paths) {
                continue;
            }
            live.push((pj.pos[i].2, cheapest(&k.paths)));
        }
        if live.is_empty() {
            rel.paths = dummy_paths(&rel.paths, &rel.relids);
            rel.rows = 0.0;
            return;
        }
        let width = cheapest(&rel.paths).est.width;
        let path = if let [(_, p)] = &live[..] {
            // (setrefs.c removes an Append of one child: it costs nothing)
            Path {
                par_unsafe: true,
                est: Est { width, ..p.est },
                shape: Rc::new(Shape::PwAppend(
                    vec![(live[0].0, p.shape.clone())],
                    rel.relids.clone(),
                )),
                ..p.clone()
            }
        } else {
            // cost_append
            let rows: f64 = live.iter().map(|(_, p)| p.est.rows).sum();
            let total: f64 = live.iter().map(|(_, p)| p.est.total).sum::<f64>()
                + self.est.cp.cpu_tuple_cost * 0.5 * rows;
            Path {
                par_unsafe: true,
                disabled: live.iter().map(|(_, p)| p.disabled).sum(),
                est: Est {
                    startup: live[0].1.est.startup,
                    total,
                    rows,
                    width,
                },
                shape: Rc::new(Shape::PwAppend(
                    live.iter().map(|(i, p)| (*i, p.shape.clone())).collect(),
                    rel.relids.clone(),
                )),
                pathkeys: Vec::new(),
            }
        };
        self.add_path(&mut rel.paths, path);
    }
}

impl Builder<'_> {
    /// A partitionwise join's Append: each child join projected to the
    /// parent join's columns (child 0's, as the parent's).
    pub(super) fn pw_append(
        &self,
        children: &[(usize, Rc<Shape>)],
        relids: &BTreeSet<usize>,
    ) -> Plan {
        let built: Vec<(&Kid, Plan)> = (children.iter())
            .map(|(i, s)| {
                let kd = &self.kids[*i];
                let b = Builder {
                    clauses: &kd.clauses,
                    members: &kd.members,
                    ..*self
                };
                (kd, b.build(s))
            })
            .collect();
        let canon: Vec<(usize, i16)> = (built[0].1.layout().into_iter())
            .map(|(r, a)| built[0].0.back(r, a))
            .collect();
        let mut out: Vec<Plan> = (built.into_iter())
            .map(|(kd, p)| {
                let tlist = (canon.iter())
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
                Plan::Project {
                    tlist,
                    layout: canon.clone(),
                    child: Box::new(p),
                }
            })
            .collect();
        if out.len() == 1 {
            return out.pop().unwrap();
        }
        Plan::Append {
            children: out,
            apprelid: 0,
            relid: 0,
            cols: relids.iter().map(|&r| r as i16).collect(),
            prune: None,
            merge: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        }
    }
}
