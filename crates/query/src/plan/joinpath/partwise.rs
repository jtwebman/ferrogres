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
}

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
    kids: Vec<Option<JoinRel>>,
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
        Ok(Some(Setup { rels, nparts }))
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
            limit: self.limit,
            kids: Vec::new(),
            pw: None,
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
            kids,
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
        // compute_partition_bounds: equal bounds (ponytail: no merging)
        let (ba, bb) = (self.base(pa), self.base(pb));
        if ba.kids.len() != bb.kids.len() || !bounds_equal(&ba.bounds, &bb.bounds) {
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
                // ponytail: no COALESCE(outer, inner) key
                JoinType::Full => {
                    keys.push(Vec::new());
                    nkeys.push(cat2(&cat2(ok, ik), &cat2(on, inn)));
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
            kids: (0..ba.kids.len()).map(|_| None).collect(),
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
        if a.scheme != pj.scheme
            || b.scheme != pj.scheme
            || a.kids.len() != pj.kids.len()
            || b.kids.len() != pj.kids.len()
            || !bounds_equal(&self.base(a).bounds, &self.base(b).bounds)
        {
            return;
        }
        for i in 0..pj.kids.len() {
            let kid = &self.kids[i];
            let empty = |r: usize| {
                let k = &rels[r].pw.as_ref().unwrap().kids[i];
                k.as_ref().is_none_or(|k| kid.is_dummy(&k.paths))
            };
            let (e1, e2) = (empty(p1), empty(p2));
            let skip = match jointype {
                JoinType::Left | JoinType::Anti => e1,
                _ => e1 || e2,
            };
            if skip {
                continue;
            }
            let mut take = |r: usize| rels[r].pw.as_mut().unwrap().kids[i].take();
            let (c1, c2) = (take(p1), take(p2));
            let (Some(c1), Some(c2)) = (c1, c2) else {
                // a pruned partition the join needs
                rels[j].pw = None;
                return;
            };
            let m = c1.mask | c2.mask;
            let mut tmp = vec![c1, c2];
            let mut by_mask = HashMap::new();
            if let Some(cj) = take(j) {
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
            rels[p1].pw.as_mut().unwrap().kids[i] = c1;
            rels[p2].pw.as_mut().unwrap().kids[i] = c2;
            rels[j].pw.as_mut().unwrap().kids[i] = cj;
        }
    }

    /// A FULL (or unflattened LEFT / RIGHT) join item of two partitioned
    /// tables: its partitionwise paths added to `list` (the join's).
    pub(super) fn outer_partitionwise(&self, oj: &OuterJoin, list: &mut Vec<Path>) -> Result<()> {
        fn one(p: &Problem) -> Option<(&Item, usize)> {
            match &p.items[..] {
                [it @ Item::Rel(r)] if p.ojs.is_empty() && p.consts.is_empty() => Some((it, *r)),
                _ => None,
            }
        }
        let (Some((li, lr)), Some((ri, rr))) = (one(&oj.left), one(&oj.right)) else {
            return Ok(());
        };
        let wrap = |pw, r| JoinRel {
            mask: 0,
            relids: BTreeSet::from([r]),
            rows: 0.0,
            paths: Vec::new(),
            partial: Vec::new(),
            safe: false,
            pw,
        };
        let (l, r) = (
            wrap(self.base_pw(li, 1)?, lr),
            wrap(self.base_pw(ri, 2)?, rr),
        );
        if l.pw.is_none() || r.pw.is_none() {
            return Ok(());
        }
        let (a, b, jt) = match oj.jointype {
            JoinType::Right => (&r, &l, JoinType::Left),
            jt => (&l, &r, jt),
        };
        let Some(mut pj) = self.joinrel_pw(a, b, jt, &oj.on) else {
            return Ok(());
        };
        let (pl, pr) = (l.pw.as_deref().unwrap(), r.pw.as_deref().unwrap());
        for i in 0..pj.kids.len() {
            let kid = &self.kids[i];
            let (kl, kr) = (&pl.kids[i], &pr.kids[i]);
            let empty = |k: &Option<JoinRel>| k.as_ref().is_none_or(|k| kid.is_dummy(&k.paths));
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
                return Ok(());
            };
            let side = |k: &JoinRel| (k.paths.clone(), Vec::new(), k.relids.clone());
            let (paths, _) = kid.outer_join_paths(oj, side(kl), side(kr))?;
            pj.kids[i] = Some(JoinRel {
                mask: 0,
                relids: &kl.relids | &kr.relids,
                rows: 0.0,
                paths,
                partial: Vec::new(),
                safe: false,
                pw: None,
            });
        }
        let mut rel = JoinRel {
            mask: 0,
            relids: BTreeSet::from([lr, rr]),
            rows: 0.0,
            paths: std::mem::take(list),
            partial: Vec::new(),
            safe: false,
            pw: Some(pj),
        };
        self.partitionwise_paths(&mut rel);
        *list = rel.paths;
        Ok(())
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
            if self.kids[i].is_dummy(&k.paths) {
                continue;
            }
            live.push((i, cheapest(&k.paths)));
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
            cols: relids.iter().map(|&r| r as i16).collect(),
            prune: None,
            merge: Vec::new(),
            ordered: false,
            parallel: 0,
            aware: None,
        }
    }
}
