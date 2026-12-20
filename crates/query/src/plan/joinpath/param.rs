//! Parameterized join paths (path/joinpath.c `add_paths_to_joinrel`'s
//! `param_source_rels`, `try_nestloop_path` / `try_hashjoin_path` with
//! required outer relations, util/relnode.c `get_joinrel_parampathinfo`):
//! a join relation's paths needing rows of relations outside it, so a
//! nested loop's inner side can be a join. A base relation's
//! parameterized paths are its parameterized index scans for each set of
//! outer relations its join clauses read (indxpath.c
//! `consider_index_join_outer_rels`, unions included).
//!
//! ponytail: inner joins, flattened LEFT joins and semi joins (a nested
//! loop over the RHS's parameterized paths) only (no anti joins, FULL
//! joins, LATERAL problems, partitionwise child joins or
//! grouped relations); no parameterized merge joins (an outer
//! parameterized path under a merge join, generate_mergejoin_paths), no
//! parameterized partial paths.

use super::*;

/// A problem's join clauses (`joininfo`): each with the LEFT join whose
/// ON conjunct it is.
pub(super) type JoinInfo = Vec<(usize, Option<usize>)>;

/// One side's candidate path for a parameterized join: the path, its
/// required outer relations and the clauses it enforces.
type Cand<'p> = (&'p Path, &'p Relids, &'p Relids);

impl<'a> Solver<'_, 'a> {
    /// `join_clause_is_movable_into(c, x, x ∪ o)`. ponytail: no
    /// nullingrels: a clause from above a LEFT join (one reading its
    /// nullable side and more) stays out of that side until the join is
    /// formed.
    pub(super) fn movable(
        &self,
        (c, on): (usize, Option<usize>),
        x: &Relids,
        o: &Relids,
        sjs: &[Sj],
    ) -> bool {
        let e = &self.clauses[c];
        let req = self.req_rels(c);
        // (a join PlaceHolderVar: a parameter, or computed in the scan
        // (setrefs.c fix_scan_expr), or within the join)
        if phv_varnos(e, self.phvs).is_disjoint(x)
            || !req.iter().all(|r| x.contains(r) || o.contains(r))
            || e.vars().iter().any(|v| {
                self.phvs.iter().any(|p| {
                    (p.0, p.1) == (v.varno, v.varattno)
                        && !(p.3.is_subset(o) || p.3.is_subset(x) || x.len() == 1)
                })
            })
        {
            return false;
        }
        // (an outer join clause can't go into the join's outer side)
        if let Some(k) = on
            && !x.is_disjoint(&sjs[k].syn_l)
        {
            return false;
        }
        sjs.iter().enumerate().all(|(k, sj)| {
            on == Some(k)
                || x.is_disjoint(&sj.syn_r)
                || req.is_subset(&sj.syn_r)
                || (sj.min_l.is_subset(x) && sj.min_r.is_subset(x))
        })
    }

    /// The parameterized paths of base relation `r` of a problem with
    /// relations `prels` (create_index_paths' parameterized ones): one per
    /// set of outer relations its join clauses (and equivalence classes)
    /// read, and their unions (`consider_index_join_outer_rels`, at most
    /// ten per clause).
    pub(super) fn base_ppaths(
        &self,
        r: usize,
        prels: &Relids,
        sjs: &[Sj],
        unparam: &[Path],
    ) -> Vec<PPath> {
        let ji = self.joininfo.borrow();
        // (and the ON conjuncts of the semi joins this is the RHS of)
        let ji: Vec<(usize, Option<usize>)> = (ji.iter().flatten().copied())
            .chain(self.semi_on.borrow().iter().map(|&c| (c, None)))
            .collect();
        let rset = Relids::from([r]);
        let mut cands: Vec<Relids> = Vec::new();
        let push = |cands: &mut Vec<Relids>, v: Relids| {
            if !v.is_empty() && v.is_subset(prels) && !v.contains(&r) && !cands.contains(&v) {
                cands.push(v);
            }
        };
        for &(c, on) in ji.iter() {
            if self.ec.of.contains_key(&c) || !phv_varnos(&self.clauses[c], self.phvs).contains(&r)
            {
                continue;
            }
            let mut o = self.req_rels(c);
            o.remove(&r);
            if self.movable((c, on), &rset, &o, sjs) {
                push(&mut cands, o);
            }
        }
        for keys in &self.ec.keys {
            if keys.iter().any(|&m| *self.member_rels(m) == rset) {
                for &m in keys {
                    if self.member_rels(m).is_disjoint(&rset) {
                        push(&mut cands, self.member_rels(m).clone());
                    }
                }
            }
        }
        let limit = 10 * cands.len();
        for k in 0..cands.len() {
            for j in 0..cands.len() {
                if cands.len() >= limit {
                    break;
                }
                let u = &cands[j] | &cands[k];
                push(&mut cands, u);
            }
        }
        let mut out: Vec<PPath> = Vec::new();
        for req in cands {
            let quals: Vec<usize> = (ji.iter())
                .filter(|&&(c, on)| {
                    !self.ec.of.contains_key(&c) && self.movable((c, on), &rset, &req, sjs)
                })
                .map(|&(c, _)| c)
                .collect();
            let Some(pp) = self.param_path(r, req.clone(), &quals) else {
                continue;
            };
            let p = PPath {
                path: Path {
                    par_unsafe: false,
                    disabled: pp.disabled,
                    est: pp.est,
                    shape: Rc::new(Shape::Param(r, pp.clone())),
                    pathkeys: Vec::new(),
                },
                req,
                serials: Rc::new(pp.clauses.iter().copied().collect()),
            };
            add_ppath(&mut out, p, unparam);
        }
        out
    }

    /// `param_source_rels` of join relation `jrels` in a problem with
    /// relations `prels`: a LEFT join with part of its RHS here and none
    /// of its LHS lets this join need the relations outside its RHS.
    pub(super) fn param_source(&self, jrels: &Relids, prels: &Relids, sjs: &[Sj]) -> Relids {
        // (and its residual LATERAL references: no path of it is
        // without them)
        let mut out = self.req(jrels);
        // (a semi join's RHS: the relations outside it)
        out.extend(self.outer_prels.borrow().iter().copied());
        for sj in sjs {
            if !jrels.is_disjoint(&sj.min_r) && jrels.is_disjoint(&sj.min_l) {
                out.extend(prels - &sj.min_r);
            }
        }
        out
    }

    /// The parameterized paths of one direction of a join
    /// (`match_unsorted_outer`'s and `hash_inner_and_outer`'s with
    /// parameterized sides): those still parameterized go to `out`, the
    /// others (an inner join parameterized by the outer side) to `list`.
    /// `op` / `ip`: the sides' parameterized paths; `src`:
    /// `param_source_rels`; `jrows`: the join relation's rows.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn param_join_paths(
        &self,
        out: &mut ParamRel,
        list: &mut Vec<Path>,
        s: &JoinSides,
        op: &[PPath],
        ip: &[PPath],
        src: &Relids,
        sjs: &[Sj],
    ) {
        // (an outer side reading the inner one LATERAL: no nested loop,
        // as add_paths)
        if op.is_empty() && ip.is_empty()
            || !self.req(s.orels).is_disjoint(s.irels)
            || s.grouped_inner
            || !matches!(
                s.jointype,
                JoinType::Inner | JoinType::Left | JoinType::Right | JoinType::Semi
            )
        {
            return;
        }
        let cp = self.est.cp;
        let none = Relids::new();
        let ci = cheapest(s.inner);
        // match_unsorted_outer (no nested loop does RIGHT)
        if s.jointype != JoinType::Right {
            let pps = self.param_paths(s);
            let pp_paths: Vec<(Path, Relids, Relids)> = (pps.iter())
                .map(|(r, req, pp)| {
                    let p = Path {
                        par_unsafe: false,
                        disabled: pp.disabled,
                        est: pp.est,
                        shape: Rc::new(Shape::Param(*r, pp.clone())),
                        pathkeys: Vec::new(),
                    };
                    (p, req.clone(), pp.clauses.iter().copied().collect())
                })
                .collect();
            let matpath = (self.en.nestloop
                && self.en.material
                && self.adv_allows(s, ext::hooks::pgs::NESTLOOP_MATERIALIZE)
                && !self.materializes(&ci)
                && self.req(s.irels).is_disjoint(s.orels))
            .then(|| cp.material(ci.est));
            let outers: Vec<Cand> = (s.outer.iter().map(|o| (o, &none, &none)))
                .chain(op.iter().map(|p| (&p.path, &p.req, &*p.serials)))
                .collect();
            for &(o, oreq, oser) in &outers {
                if !oreq.is_disjoint(s.irels) {
                    continue;
                }
                let pathkeys = self.join_pathkeys(s, &o.pathkeys);
                // (an unparameterized outer side with the inner side's
                // cheapest, materialized or own parameterized paths is
                // add_paths's)
                let mut inners: Vec<(Cand, bool)> = Vec::new();
                if !oreq.is_empty() {
                    inners.push(((&ci, &none, &none), false));
                    inners.extend(pp_paths.iter().map(|(p, r, c)| ((p, r, c), false)));
                }
                for p in ip {
                    // (a table's paths by outer relations within the outer
                    // side: param_paths' unless it has no such set)
                    let own = s.irels.len() == 1
                        && p.req.is_subset(s.orels)
                        && pps.iter().any(|x| x.1 == p.req);
                    if oreq.is_empty() && own {
                        continue;
                    }
                    inners.push(((&p.path, &p.req, &p.serials), false));
                }
                if !oreq.is_empty() && matpath.is_some() {
                    inners.push(((&ci, &none, &none), true));
                }
                for ((i, ireq, iser), mat) in inners {
                    self.try_param_nestloop(
                        out,
                        list,
                        s,
                        (o, oreq, oser),
                        (i, ireq, iser),
                        mat.then(|| matpath.expect("material path")),
                        &pathkeys,
                        src,
                        sjs,
                    );
                }
            }
        }
        // hash_inner_and_outer: every pair of the sides' cheapest
        // parameterized paths (cheapest total ones included)
        if self.en.hashjoin
            && self.adv_allows(s, ext::hooks::pgs::HASHJOIN)
            && let Some(h) = self.hash_parts(s)
        {
            let co = cheapest(s.outer);
            let outers: Vec<Cand> = std::iter::once((&co, &none, &none))
                .chain(op.iter().map(|p| (&p.path, &p.req, &*p.serials)))
                .collect();
            let inners: Vec<Cand> = std::iter::once((&ci, &none, &none))
                .chain(ip.iter().map(|p| (&p.path, &p.req, &*p.serials)))
                .collect();
            for &(o, oreq, oser) in &outers {
                for &(i, ireq, iser) in &inners {
                    if oreq.is_empty() && ireq.is_empty()
                        || !oreq.is_disjoint(s.irels)
                        || !ireq.is_disjoint(s.orels)
                    {
                        continue;
                    }
                    let required: Relids = oreq | ireq;
                    if required.is_disjoint(src) {
                        continue;
                    }
                    let pcl = self.pclauses(s, (oreq, ireq), &required, sjs);
                    let rows = self.ppi_rows(out, s, o, i, s.quals, &pcl, &required);
                    let (hash, keys, others, sc) = &h;
                    let hc: Vec<&'a Expr> = hash.iter().map(|h| &self.clauses[h.0]).collect();
                    let others: Vec<&'a Expr> =
                        others.iter().copied().chain(self.exprs(&pcl)).collect();
                    let sel = self.clause_sels(hash.iter().map(|h| h.0));
                    let bucket = |k: usize, nb: f64| self.bucket_stats(hash[k], keys[k], nb);
                    let (e, batches) = (self.est).hashjoin_est(
                        o.est,
                        i.est,
                        &hc,
                        &others,
                        keys,
                        rows,
                        *sc,
                        sel,
                        LVL,
                        Some(&bucket),
                    );
                    let used: Vec<usize> = hash.iter().map(|h| h.0).collect();
                    let rest: Vec<usize> = (s.quals.iter().copied())
                        .filter(|q| !used.contains(q))
                        .collect();
                    let method = Method::Hash {
                        batches,
                        parallel: false,
                        size: (i.est.rows, i.est.width, 0),
                    };
                    let p = self.pjoin_path(
                        s,
                        method,
                        (o, i),
                        hash.clone(),
                        &rest,
                        &pcl,
                        (e, !self.en.hashjoin as u32),
                        Vec::new(),
                        &required,
                    );
                    let serials = (oser.iter().chain(iser).chain(s.quals).chain(s.filter))
                        .chain(&pcl)
                        .copied()
                        .collect();
                    let new = PPath {
                        path: p,
                        req: required,
                        serials: Rc::new(serials),
                    };
                    add_ppath(&mut out.paths, new, list);
                }
            }
        }
    }

    /// `try_nestloop_path` of outer path `o` and inner path `i` (`mat`:
    /// the inner side's cheapest path materialized, with these
    /// estimates).
    #[allow(clippy::too_many_arguments)]
    fn try_param_nestloop(
        &self,
        out: &mut ParamRel,
        list: &mut Vec<Path>,
        s: &JoinSides,
        (o, oreq, oser): Cand,
        (i, ireq, iser): Cand,
        mat: Option<Est>,
        pathkeys: &[Pk],
        src: &Relids,
        sjs: &[Sj],
    ) {
        let cp = self.est.cp;
        // calc_nestloop_required_outer (a LATERAL inner side's paths
        // need its references)
        let ireq = &(ireq | &self.req(s.irels));
        let required: Relids = &(oreq | ireq) - s.orels;
        // allow_star_schema_join: the outer side gives part of the inner
        // side's parameters
        let star = !ireq.is_disjoint(s.orels) && !ireq.is_subset(s.orels);
        if !required.is_empty() && required.is_disjoint(src) && !star {
            return;
        }
        // create_nestloop_path: the clauses the inner side enforces leave
        // the join
        let by_outer = !ireq.is_disjoint(s.orels);
        let rest: Vec<usize> = (s.quals.iter().copied())
            .filter(|c| !by_outer || !iser.contains(c))
            .collect();
        let pcl = match required.is_empty() {
            true => Vec::new(),
            false => self.pclauses(s, (oreq, ireq), &required, sjs),
        };
        let rows = match required.is_empty() {
            true => s.rows,
            false => self.ppi_rows(out, s, o, i, &rest, &pcl, &required),
        };
        let qc = self.est.qual_cost(
            (self.exprs(&rest).into_iter())
                .chain(self.exprs(s.filter))
                .chain(self.exprs(&pcl)),
        );
        let (ie, rescan) = match mat {
            Some(m) => (m, cp.rescan_of(Rescan::Materialized, m)),
            None => (i.est, self.rescan(i)),
        };
        // has_indexed_join_quals
        let indexed = by_outer
            && rest.is_empty()
            && s.filter.is_empty()
            && pcl.is_empty()
            && matches!(&*i.shape, Shape::Param(_, pp) if super::super::indxpath::is_simple_index_scan(&pp.plan));
        let e = cp.nestloop_ex(o.est, ie, rescan, rows, qc, s.factors, indexed);
        let method = match (mat.is_some(), by_outer) {
            (true, _) => Method::NestMat,
            (false, true) => Method::NestParam { rows },
            (false, false) => Method::Nest,
        };
        let off = !self.en.nestloop as u32;
        let p = self.pjoin_path(
            s,
            method.clone(),
            (o, i),
            Vec::new(),
            &rest,
            &pcl,
            (e, off),
            pathkeys.to_vec(),
            &required,
        );
        let serials = || -> Rc<Relids> {
            Rc::new(
                (oser.iter().chain(iser).chain(&rest).chain(s.filter))
                    .chain(&pcl)
                    .copied()
                    .collect(),
            )
        };
        let add = |out: &mut ParamRel, list: &mut Vec<Path>, p: Path| match required.is_empty() {
            true => self.add_path(list, p),
            false => {
                let new = PPath {
                    path: p,
                    req: required.clone(),
                    serials: serials(),
                };
                add_ppath(&mut out.paths, new, list);
            }
        };
        add(out, list, p);
        // get_memoize_path: over a table's parameterized scan by the outer
        // side, every join qual the scan's
        if let Shape::Param(_, pp) = &*i.shape
            && by_outer
            && mat.is_none()
            && !((!rest.is_empty() || !s.filter.is_empty()) && s.unique)
            && let Some((keys, binary)) = self.clause_keys(&pp.clauses, s)
            && let Some(mp) = self.memoize_path(s, o, i, keys, binary)
        {
            let e = cp.nestloop_ex(o.est, mp.est, self.rescan(&mp), rows, qc, s.factors, false);
            let p = self.pjoin_path(
                s,
                method,
                (o, &mp),
                Vec::new(),
                &rest,
                &pcl,
                (e, off),
                pathkeys.to_vec(),
                &required,
            );
            add(out, list, p);
        }
    }

    /// A join path whose clauses are `rest` (less the hash or merge
    /// clauses `conds`) and the clauses moved into it `pcl` (a filter of
    /// an outer join: pushed down).
    #[allow(clippy::too_many_arguments)]
    fn pjoin_path(
        &self,
        s: &JoinSides,
        method: Method,
        (o, i): (&Path, &Path),
        conds: Vec<(usize, bool)>,
        rest: &[usize],
        pcl: &[usize],
        (est, disabled): (Est, u32),
        pathkeys: Vec<Pk>,
        req: &Relids,
    ) -> Path {
        let used: Vec<usize> = conds.iter().map(|h| h.0).collect();
        let disabled = disabled + self.advice_off(s, &method, o, i);
        let mut joinqual: Vec<usize> = (rest.iter().copied())
            .filter(|q| !used.contains(q))
            .collect();
        let mut qual = s.filter.to_vec();
        match s.jointype {
            JoinType::Inner | JoinType::Semi => joinqual.extend(pcl),
            _ => qual.extend(pcl),
        }
        let est = self.join_width(est, s);
        let size = Some((est.rows, est.width));
        Path {
            par_unsafe: o.par_unsafe || i.par_unsafe || !s.safe,
            disabled: o.disabled + i.disabled + disabled,
            est,
            pathkeys,
            shape: Rc::new(Shape::Join {
                method,
                jointype: s.jointype,
                outer: o.shape.clone(),
                inner: i.shape.clone(),
                conds,
                joinqual,
                qual,
                unique: if s.unique { s.factors } else { None },
                req: req.clone(),
                size,
            }),
        }
    }

    /// `get_joinrel_parampathinfo`'s moved-down clauses: the join clauses
    /// movable into this join given `required`, but not into either side
    /// (`oreq` / `ireq`: the sides' outer relations; none: it takes no
    /// parameters); per equivalence class one clause between `required`
    /// and the join, or the outer side when the inner side made the class's.
    fn pclauses(
        &self,
        s: &JoinSides,
        (oreq, ireq): (&Relids, &Relids),
        required: &Relids,
        sjs: &[Sj],
    ) -> Vec<usize> {
        let into_outer =
            |c: (usize, Option<usize>)| !oreq.is_empty() && self.movable(c, s.orels, oreq, sjs);
        let into_inner =
            |c: (usize, Option<usize>)| !ireq.is_empty() && self.movable(c, s.irels, ireq, sjs);
        let mut out: Vec<usize> = Vec::new();
        for &(c, on) in self.joininfo.borrow().iter().flatten() {
            // (the joinrel's joininfo: not its own join clauses)
            if self.ec.of.contains_key(&c)
                || self.req_rels(c).is_subset(s.jrels)
                || !self.movable((c, on), s.jrels, required, sjs)
                || into_outer((c, on))
                || into_inner((c, on))
            {
                continue;
            }
            out.push(c);
        }
        let mut dropped = Vec::new();
        for k in 0..self.ec.keys.len() {
            let Some(c) = self.ec.join_clause(
                &self.hashop,
                self.members,
                k,
                |v| self.member_rels(v).is_subset(required),
                |v| self.member_rels(v).is_subset(s.jrels),
            ) else {
                continue;
            };
            if into_outer((c, None)) {
                continue;
            }
            if into_inner((c, None)) {
                dropped.push(k);
                continue;
            }
            self.made(c, required);
            out.push(c);
        }
        for k in dropped {
            if let Some(c) = self.ec.join_clause(
                &self.hashop,
                self.members,
                k,
                |v| self.member_rels(v).is_subset(required),
                |v| self.member_rels(v).is_subset(s.orels),
            ) && !into_outer((c, None))
                && !out.contains(&c)
            {
                self.made(c, required);
                out.push(c);
            }
        }
        out
    }

    /// Class-made clause `c` made here unless a join or another
    /// parameterized join made it before: the member of `required` first.
    fn made(&self, c: usize, required: &Relids) {
        let mut m = self.ec_made.borrow_mut();
        if !m.joins.contains(&c) && !m.first.contains_key(&c) && !m.index.contains_key(&c) {
            m.first.insert(c, required.clone());
        }
    }

    /// `get_parameterized_joinrel_size` (once per parameterization: the
    /// first pair of paths making it decides): the sides' rows with the
    /// join's clauses `rest` and those moved into it `pcl`, at most the
    /// join relation's rows.
    #[allow(clippy::too_many_arguments)]
    fn ppi_rows(
        &self,
        out: &mut ParamRel,
        s: &JoinSides,
        o: &Path,
        i: &Path,
        rest: &[usize],
        pcl: &[usize],
        required: &Relids,
    ) -> f64 {
        if let Some((_, n)) = out.ppi.iter().find(|(r, _)| r == required) {
            return *n;
        }
        let n = match s.jointype {
            JoinType::Inner => {
                let all: Vec<&Expr> = (self.exprs(rest).into_iter())
                    .chain(self.exprs(pcl))
                    .collect();
                clamp_row_est(o.est.rows * i.est.rows * self.est.selectivity(&all, LVL))
            }
            jt => {
                let pushed: Vec<&Expr> = (self.exprs(s.filter).into_iter())
                    .chain(self.exprs(pcl))
                    .collect();
                (self.est).join_rows(
                    jt,
                    o.est.rows,
                    i.est.rows,
                    &self.exprs(rest),
                    &pushed,
                    &Default::default(),
                    0.0,
                    LVL,
                )
            }
        };
        let n = n.min(s.rows);
        out.ppi.push((required.clone(), n));
        n
    }
}
