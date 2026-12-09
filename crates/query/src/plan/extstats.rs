//! Extended statistics in estimates: plancat.c `get_relation_statistics`,
//! src/backend/statistics/extended_stats.c (`statext_clauselist_selectivity`,
//! `statext_mcv_clauselist_selectivity`, `choose_best_statistics`,
//! `statext_is_compatible_clause`), dependencies.c
//! (`dependencies_clauselist_selectivity`), mcv.c (`mcv_get_match_bitmap`,
//! `mcv_clauselist_selectivity`, `mcv_clause_selectivity_or`,
//! `mcv_combine_selectivities`) and selfuncs.c
//! `estimate_multivariate_ndistinct`.
//!
//! ponytail: MCV values are compared with the operator's built-in function, without collation (an
//! operator without one matches nothing).

use super::cost::{self, ColInfo};
use crate::nodes::*;
use catalog::{CatalogSnapshot, Tuple};
use parser::ast::{BoolExprType, NullTestType};
use std::collections::BTreeSet;
use storage::Oid;
use types::Datum;
use types::pgmcv::McvList;

/// `STATS_EXT_*` (pg_statistic_ext.h).
pub(crate) const NDISTINCT: u8 = b'd';
pub(crate) const DEPENDENCIES: u8 = b'f';
pub(crate) const MCV: u8 = b'm';
pub(crate) const EXPRESSIONS: u8 = b'e';

/// One `StatisticExtInfo`.
pub(crate) struct StatInfo {
    pub oid: Oid,
    pub kind: u8,
    /// The columns, ascending (a `Bitmapset`).
    pub keys: Vec<i16>,
    pub exprs: Vec<Expr>,
    /// The data is the inheritance tree's (`stxdinherit`).
    pub inh: bool,
}

/// `get_relation_statistics`: the built kinds of `relid`'s statistics
/// objects, their expressions over `varno` (with `inh`, the data of the
/// inheritance tree).
pub(crate) fn statlist(
    cat: &CatalogSnapshot,
    relid: Oid,
    varno: usize,
    inh: bool,
) -> Vec<StatInfo> {
    let mut out = Vec::new();
    for st in cat.statexts_of(relid) {
        let Some(d) = cat.statext_data(st.oid, inh) else {
            continue;
        };
        let mut exprs = match &st.stxexprs {
            Some(s) => crate::nodes::read::string_to_list(s).unwrap_or_default(),
            None => vec![],
        };
        for e in &mut exprs {
            crate::generated::expand_in_expr(cat, relid, e);
            super::indxpath::set_varno(e, varno);
            super::fold_consts(cat, e);
        }
        let mut keys = st.stxkeys.clone();
        keys.sort_unstable();
        // pg_statistic_ext_data: stxdndistinct, stxddependencies, stxdmcv, stxdexpr
        for (kind, i) in [
            (NDISTINCT, 2),
            (DEPENDENCIES, 3),
            (MCV, 4),
            (EXPRESSIONS, 5),
        ] {
            if d.get(i).is_some_and(Option::is_some) {
                out.push(StatInfo {
                    oid: st.oid,
                    kind,
                    keys: keys.clone(),
                    exprs: exprs.clone(),
                    inh,
                });
            }
        }
    }
    out
}

/// `statext_expressions_load`: the pg_statistic row of expression `pos`
/// of statistics object `stxoid`.
pub(crate) fn expression_stats(
    cat: &CatalogSnapshot,
    stxoid: Oid,
    pos: usize,
    inh: bool,
) -> Option<Tuple> {
    cat.statext(stxoid)?;
    let d = cat.statext_data(stxoid, inh)?.get(5)?.as_ref()?;
    let typid = crate::statsext_import::statistic_typid(cat);
    let elem = crate::exec::typeio::elem_info(cat, typid).ok()?;
    let a = types::array::Array::decode(d.as_bytes(), &elem).ok()?;
    let item = a.items.get(pos)?.as_ref()?;
    catalog::record::deform(cat, item).ok().map(|r| r.vals)
}

fn mcv_load(cat: &CatalogSnapshot, st: &StatInfo) -> Option<McvList> {
    let d = cat.statext_data(st.oid, st.inh)?.get(4)?.as_ref()?;
    types::pgmcv::mcv_deserialize(d.as_bytes()).ok()
}

/// The operator's restriction estimator.
fn oprrest(cat: &CatalogSnapshot, opno: Oid) -> &str {
    (cat.oper(opno))
        .and_then(|o| cat.proc(o.oprrest))
        .map_or("", |p| p.proname.as_str())
}

fn leakproof(cat: &CatalogSnapshot, opno: Oid) -> bool {
    (cat.oper(opno))
        .and_then(|o| cat.proc(o.oprcode))
        .is_some_and(|p| p.proleakproof)
}

const COMPATIBLE_REST: [&str; 6] = [
    "eqsel",
    "neqsel",
    "scalarltsel",
    "scalarlesel",
    "scalargtsel",
    "scalargesel",
];

/// `examine_opclause_args`: the expression side of a binary clause
/// against a Const, the Const, and whether the expression is on the left.
fn opclause_args(args: &[Expr]) -> Option<(&Expr, &Const, bool)> {
    let (l, r) = (cost::strip(&args[0]), cost::strip(&args[1]));
    match (l, r) {
        (_, Expr::Const(c)) => Some((l, c, true)),
        (Expr::Const(c), _) => Some((r, c, false)),
        _ => None,
    }
}

/// The relations a clause's Vars of this level are in.
fn relids(e: &Expr) -> BTreeSet<usize> {
    (e.vars().into_iter())
        .filter(|v| v.varlevelsup == 0)
        .map(|v| v.varno)
        .collect()
}

fn clamp(s: f64) -> f64 {
    s.clamp(0.0, 1.0)
}

fn call(f: &types::Support, a: &Datum, b: &Datum) -> bool {
    f.call(&[a.clone(), b.clone()]).is_ok_and(|d| d.as_bool())
}

/// `mcv_combine_selectivities`.
fn combine(simple: f64, mcv: f64, base: f64, total: f64) -> f64 {
    let other = clamp(simple - base).min(1.0 - total);
    clamp(mcv + other)
}

/// The columns and expressions a clause refers to
/// (`statext_is_compatible_clause`'s `attnums` and `exprs`).
#[derive(Default)]
struct Cover {
    attnums: Vec<i16>,
    exprs: Vec<Expr>,
}

impl Cover {
    fn is_empty(&self) -> bool {
        self.attnums.is_empty() && self.exprs.is_empty()
    }

    /// `bms_is_subset(attnums, keys)` and `stat_covers_expressions`: the
    /// positions of the expressions in the object.
    fn covered_by(&self, st: &StatInfo) -> Option<Vec<usize>> {
        if !self.attnums.iter().all(|a| st.keys.contains(a)) {
            return None;
        }
        (self.exprs.iter())
            .map(|e| st.exprs.iter().position(|x| x == e))
            .collect()
    }
}

/// The extended statistics of the relation clauses are over.
pub(crate) struct ExtRel<'a> {
    pub varno: usize,
    pub stats: Vec<StatInfo>,
    /// The expressions [`cost::selectivity_with_index_exprs`] replaced by
    /// Vars `usize::MAX - k` (they have statistics of their own).
    pub subst: Vec<&'a Expr>,
}

impl ExtRel<'_> {
    /// `e` with its expressions back in place of their Vars.
    fn orig(&self, e: &Expr) -> Expr {
        fn walk(x: &ExtRel, e: &mut Expr) {
            if let Expr::Var(v) = e
                && v.varno > usize::MAX - x.subst.len()
            {
                *e = x.subst[usize::MAX - v.varno].clone();
                return;
            }
            for c in e.children_mut() {
                walk(x, c);
            }
        }
        let mut e = e.clone();
        walk(self, &mut e);
        e
    }

    fn has(&self, kind: u8) -> bool {
        self.stats.iter().any(|s| s.kind == kind)
    }

    /// `statext_clauselist_selectivity`: the selectivity of the clauses
    /// (ANDed, or ORed with `is_or`) the statistics cover, marked in
    /// `done`.
    pub(crate) fn clauselist_selectivity(
        &self,
        cat: &CatalogSnapshot,
        es: &[&Expr],
        col: ColInfo,
        done: &mut [bool],
        is_or: bool,
    ) -> f64 {
        let none = if is_or { 0.0 } else { 1.0 };
        let origs: Vec<Expr> = es.iter().map(|e| self.orig(e)).collect();
        // find_single_rel_for_clauses
        let mut rels = BTreeSet::new();
        for e in &origs {
            rels.extend(relids(e));
        }
        if rels.len() != 1 || !rels.contains(&self.varno) {
            return none;
        }
        let s = self.mcv_selectivity(cat, es, &origs, col, done, is_or);
        if is_or {
            return s;
        }
        s * self.dependencies_selectivity(cat, es, &origs, col, done)
    }

    /// `statext_is_compatible_clause_internal`.
    fn compatible_internal(
        &self,
        cat: &CatalogSnapshot,
        e: &Expr,
        c: &mut Cover,
        lp: &mut bool,
    ) -> bool {
        let e = cost::strip(e);
        match e {
            Expr::Var(v) => {
                if v.varno != self.varno || v.varlevelsup > 0 || v.varattno <= 0 {
                    return false;
                }
                if !c.attnums.contains(&v.varattno) {
                    c.attnums.push(v.varattno);
                }
                true
            }
            Expr::Op(o) if o.kind == OpKind::Op => {
                if o.args.len() != 2 {
                    return false;
                }
                let Some((x, _, _)) = opclause_args(&o.args) else {
                    return false;
                };
                if !COMPATIBLE_REST.contains(&oprrest(cat, o.opno)) {
                    return false;
                }
                *lp = *lp && leakproof(cat, o.opno);
                if matches!(x, Expr::Var(_)) {
                    return self.compatible_internal(cat, x, c, lp);
                }
                c.exprs.push(x.clone());
                true
            }
            Expr::ScalarArrayOp(s) => {
                if s.args.len() != 2 {
                    return false;
                }
                let Some((x, _, true)) = opclause_args(&s.args) else {
                    return false;
                };
                if !COMPATIBLE_REST.contains(&oprrest(cat, s.opno)) {
                    return false;
                }
                *lp = *lp && leakproof(cat, s.opno);
                if matches!(x, Expr::Var(_)) {
                    return self.compatible_internal(cat, x, c, lp);
                }
                c.exprs.push(x.clone());
                true
            }
            Expr::Bool(b) => b
                .args
                .iter()
                .all(|a| self.compatible_internal(cat, a, c, lp)),
            Expr::NullTest(n) => {
                if matches!(*n.arg, Expr::Var(_)) {
                    return self.compatible_internal(cat, &n.arg, c, lp);
                }
                c.exprs.push((*n.arg).clone());
                true
            }
            _ => {
                c.exprs.push(e.clone());
                true
            }
        }
    }

    /// `statext_is_compatible_clause` of a RestrictInfo (or an AND of
    /// them).
    fn compatible(&self, cat: &CatalogSnapshot, e: &Expr, col: ColInfo, c: &mut Cover) -> bool {
        if let Expr::Bool(b) = e
            && b.boolop == BoolExprType::And
        {
            return b.args.iter().all(|a| self.compatible(cat, a, col, c));
        }
        let r = relids(e);
        if r.len() != 1 || !r.contains(&self.varno) {
            return false;
        }
        let mut lp = true;
        if !self.compatible_internal(cat, e, c, &mut lp) {
            return false;
        }
        // all_rows_selectable
        lp || !(e.vars().into_iter())
            .filter(|v| v.varlevelsup == 0)
            .any(|v| col(v).is_some_and(|s| s.acl_denied))
    }

    /// `choose_best_statistics`.
    fn choose_best(&self, kind: u8, covers: &[Option<Cover>]) -> Option<&StatInfo> {
        let (mut best, mut best_n, mut best_keys) = (None, 2, 9);
        for st in self.stats.iter().filter(|s| s.kind == kind) {
            let (mut atts, mut exprs) = (BTreeSet::new(), BTreeSet::new());
            for c in covers.iter().flatten().filter(|c| !c.is_empty()) {
                let Some(idx) = c.covered_by(st) else {
                    continue;
                };
                atts.extend(c.attnums.iter().copied());
                exprs.extend(idx);
            }
            let n = atts.len() + exprs.len();
            let nkeys = st.keys.len() + st.exprs.len();
            if n > best_n || (n == best_n && nkeys < best_keys) {
                (best, best_n, best_keys) = (Some(st), n, nkeys);
            }
        }
        best
    }

    /// `statext_mcv_clauselist_selectivity`.
    fn mcv_selectivity(
        &self,
        cat: &CatalogSnapshot,
        es: &[&Expr],
        origs: &[Expr],
        col: ColInfo,
        done: &mut [bool],
        is_or: bool,
    ) -> f64 {
        let mut sel = if is_or { 0.0 } else { 1.0 };
        if !self.has(MCV) {
            return sel;
        }
        let mut covers: Vec<Option<Cover>> = (origs.iter().enumerate())
            .map(|(i, e)| {
                let mut c = Cover::default();
                (!done[i] && self.compatible(cat, e, col, &mut c)).then_some(c)
            })
            .collect();
        while let Some(st) = self.choose_best(MCV, &covers) {
            // the clauses it covers, and whether each is on one column or
            // expression
            let mut idx = Vec::new();
            for (i, c) in covers.iter_mut().enumerate() {
                let Some(cv) = c.as_ref().filter(|c| !c.is_empty()) else {
                    continue;
                };
                if cv.covered_by(st).is_none() {
                    continue;
                }
                let simple = (cv.attnums.is_empty() && cv.exprs.len() == 1)
                    || (cv.exprs.is_empty() && cv.attnums.len() == 1);
                idx.push((i, simple));
                done[i] = true;
                *c = None;
            }
            let Some(mcv) = mcv_load(cat, st) else {
                continue;
            };
            let freqs = |m: &[bool]| {
                let (mut s, mut base, mut total) = (0.0, 0.0, 0.0);
                for (it, &hit) in mcv.items.iter().zip(m) {
                    total += it.frequency;
                    if hit {
                        s += it.frequency;
                        base += it.base_frequency;
                    }
                }
                (s, base, total)
            };
            if is_or {
                let mut or_matches = vec![false; mcv.items.len()];
                let (mut simple_or_sel, mut stat_sel) = (0.0, 0.0);
                for &(i, simple) in &idx {
                    let simple_sel = cost::clause_sel(cat, es[i], col, None);
                    let overlap_simple_sel = simple_or_sel * simple_sel;
                    simple_or_sel = clamp(simple_or_sel + simple_sel - overlap_simple_sel);
                    // mcv_clause_selectivity_or
                    let new = self.match_bitmap(cat, st, &mcv, &[&origs[i]], false);
                    let (mcv_sel, base, total) = freqs(&new);
                    let both: Vec<bool> =
                        new.iter().zip(&or_matches).map(|(a, b)| *a && *b).collect();
                    let (overlap_mcv, overlap_base, _) = freqs(&both);
                    for (o, n) in or_matches.iter_mut().zip(&new) {
                        *o |= *n;
                    }
                    let clause_sel = if simple {
                        simple_sel
                    } else {
                        combine(simple_sel, mcv_sel, base, total)
                    };
                    let overlap_sel = combine(overlap_simple_sel, overlap_mcv, overlap_base, total);
                    stat_sel = clamp(stat_sel + clause_sel - overlap_sel);
                }
                sel = sel + stat_sel - sel * stat_sel;
            } else {
                let clauses: Vec<&Expr> = idx.iter().map(|&(i, _)| es[i]).collect();
                let simple_sel = cost::clauselist_sel(cat, &clauses, col, None);
                let oc: Vec<&Expr> = idx.iter().map(|&(i, _)| &origs[i]).collect();
                let m = self.match_bitmap(cat, st, &mcv, &oc, false);
                let (mcv_sel, base, total) = freqs(&m);
                sel *= combine(simple_sel, mcv_sel, base, total);
            }
        }
        sel
    }

    /// `mcv_match_expression`: the MCV item column of `e`.
    fn match_expr(st: &StatInfo, e: &Expr) -> Option<usize> {
        match e {
            Expr::Var(v) => st.keys.iter().position(|k| *k == v.varattno),
            _ => (st.exprs.iter())
                .position(|x| x == e)
                .map(|i| st.keys.len() + i),
        }
    }

    /// `mcv_get_match_bitmap`.
    fn match_bitmap(
        &self,
        cat: &CatalogSnapshot,
        st: &StatInfo,
        mcv: &McvList,
        clauses: &[&Expr],
        is_or: bool,
    ) -> Vec<bool> {
        let merge = |v: bool, is_or: bool, m: bool| if is_or { v || m } else { v && m };
        let fin = |v: bool, is_or: bool| if is_or { v } else { !v };
        let n = mcv.items.len();
        let mut m = vec![!is_or; n];
        let value = |i: usize, idx: Option<usize>| -> Option<&Datum> {
            mcv.items[i].values.get(idx?)?.as_ref()
        };
        for &c in clauses {
            match c {
                Expr::Op(o) if o.kind == OpKind::Op && o.args.len() == 2 => {
                    let Some((x, cst, left)) = opclause_args(&o.args) else {
                        continue;
                    };
                    let idx = Self::match_expr(st, x);
                    let f = super::selfuncs::op_fn(cat, o.opno);
                    for (i, mi) in m.iter_mut().enumerate() {
                        let (Some(v), Some(k)) = (value(i, idx), &cst.value) else {
                            *mi = merge(*mi, is_or, false);
                            continue;
                        };
                        if fin(*mi, is_or) {
                            continue;
                        }
                        let hit = f
                            .as_ref()
                            .is_some_and(|f| if left { call(f, v, k) } else { call(f, k, v) });
                        *mi = merge(*mi, is_or, hit);
                    }
                }
                Expr::ScalarArrayOp(s) if s.args.len() == 2 => {
                    let Some((x, cst, true)) = opclause_args(&s.args) else {
                        continue;
                    };
                    let idx = Self::match_expr(st, x);
                    let f = super::selfuncs::op_fn(cat, s.opno);
                    let elems = cost::const_array_elems(cat, cst).unwrap_or_default();
                    for (i, mi) in m.iter_mut().enumerate() {
                        let (Some(v), Some(_)) = (value(i, idx), &cst.value) else {
                            *mi = merge(*mi, is_or, false);
                            continue;
                        };
                        if fin(*mi, is_or) {
                            continue;
                        }
                        let mut hit = !s.use_or;
                        for el in &elems {
                            let Some(el) = el else {
                                hit = merge(hit, s.use_or, false);
                                continue;
                            };
                            if fin(hit, s.use_or) {
                                break;
                            }
                            hit = merge(hit, s.use_or, f.as_ref().is_some_and(|f| call(f, v, el)));
                        }
                        *mi = merge(*mi, is_or, hit);
                    }
                }
                Expr::NullTest(t) => {
                    let idx = Self::match_expr(st, &t.arg);
                    let want_null = t.nulltesttype == NullTestType::IsNull;
                    for (i, mi) in m.iter_mut().enumerate() {
                        let hit = idx.is_some() && value(i, idx).is_none() == want_null;
                        *mi = merge(*mi, is_or, hit);
                    }
                }
                Expr::Bool(b) if b.boolop == BoolExprType::Not => {
                    let args: Vec<&Expr> = b.args.iter().collect();
                    let sub = self.match_bitmap(cat, st, mcv, &args, false);
                    for (mi, s) in m.iter_mut().zip(sub) {
                        *mi = merge(*mi, is_or, !s);
                    }
                }
                Expr::Bool(b) => {
                    let args: Vec<&Expr> = b.args.iter().collect();
                    let or = b.boolop == BoolExprType::Or;
                    let sub = self.match_bitmap(cat, st, mcv, &args, or);
                    for (mi, s) in m.iter_mut().zip(sub) {
                        *mi = merge(*mi, is_or, s);
                    }
                }
                _ => {
                    // a boolean column or expression
                    let idx = Self::match_expr(st, c);
                    for (i, mi) in m.iter_mut().enumerate() {
                        let hit = value(i, idx).is_some_and(|v| v.as_bool());
                        *mi = merge(*mi, is_or, hit);
                    }
                }
            }
        }
        m
    }

    /// The operand of an equality-like clause `dependency_is_compatible_*`
    /// accept (`None` for an OR, handled by the callers).
    fn dependency_operand<'e>(&self, cat: &CatalogSnapshot, e: &'e Expr) -> Option<&'e Expr> {
        // a RestrictInfo over one relation
        if relids(e).len() != 1 {
            return None;
        }
        let x = match e {
            Expr::Op(o) if o.kind == OpKind::Op => {
                if o.args.len() != 2 {
                    return None;
                }
                let x = if cost::is_pseudo_constant(cat, &o.args[1]) {
                    &o.args[0]
                } else if cost::is_pseudo_constant(cat, &o.args[0]) {
                    &o.args[1]
                } else {
                    return None;
                };
                if oprrest(cat, o.opno) != "eqsel" {
                    return None;
                }
                x
            }
            Expr::ScalarArrayOp(s) => {
                if !s.use_or || s.args.len() != 2 || !cost::is_pseudo_constant(cat, &s.args[1]) {
                    return None;
                }
                if oprrest(cat, s.opno) != "eqsel" {
                    return None;
                }
                &s.args[0]
            }
            Expr::Bool(b) if b.boolop == BoolExprType::Not => &b.args[0],
            _ => e,
        };
        Some(cost::strip(x))
    }

    /// `dependency_is_compatible_clause`.
    fn dependency_attnum(&self, cat: &CatalogSnapshot, e: &Expr) -> Option<i16> {
        if let Expr::Bool(b) = e
            && b.boolop == BoolExprType::Or
        {
            if relids(e).len() != 1 {
                return None;
            }
            let mut att = None;
            for a in &b.args {
                let x = self.dependency_attnum(cat, a)?;
                if *att.get_or_insert(x) != x {
                    return None;
                }
            }
            return att;
        }
        match self.dependency_operand(cat, e)? {
            Expr::Var(v) if v.varno == self.varno && v.varlevelsup == 0 && v.varattno > 0 => {
                Some(v.varattno)
            }
            _ => None,
        }
    }

    /// `dependency_is_compatible_expression`: the statistics expression
    /// the clause is on.
    fn dependency_expr(&self, cat: &CatalogSnapshot, e: &Expr) -> Option<&Expr> {
        if let Expr::Bool(b) = e
            && b.boolop == BoolExprType::Or
        {
            if relids(e).len() != 1 {
                return None;
            }
            let mut found: Option<&Expr> = None;
            for a in &b.args {
                let x = self.dependency_expr(cat, a)?;
                if **found.get_or_insert(x) != *x {
                    return None;
                }
            }
            return found;
        }
        let x = self.dependency_operand(cat, e)?;
        (self.stats.iter())
            .filter(|s| s.kind == DEPENDENCIES)
            .flat_map(|s| &s.exprs)
            .find(|s| *s == x)
    }

    /// `dependencies_clauselist_selectivity`.
    fn dependencies_selectivity(
        &self,
        cat: &CatalogSnapshot,
        es: &[&Expr],
        origs: &[Expr],
        col: ColInfo,
        done: &mut [bool],
    ) -> f64 {
        if !self.has(DEPENDENCIES) {
            return 1.0;
        }
        let mut unique: Vec<&Expr> = Vec::new();
        let mut list: Vec<Option<i32>> = Vec::new();
        for (i, e) in origs.iter().enumerate() {
            if done[i] {
                list.push(None);
            } else if let Some(a) = self.dependency_attnum(cat, e) {
                list.push(Some(a as i32));
            } else if let Some(x) = self.dependency_expr(cat, e) {
                let k = match unique.iter().position(|u| *u == x) {
                    Some(k) => k,
                    None => {
                        unique.push(x);
                        unique.len() - 1
                    }
                };
                list.push(Some(-(k as i32 + 1)));
            } else {
                list.push(None);
            }
        }
        let offset = if unique.is_empty() {
            0
        } else {
            unique.len() as i32 + 1
        };
        for a in list.iter_mut().flatten() {
            *a += offset;
        }
        let mut attnums: BTreeSet<i32> = list.iter().flatten().copied().collect();
        if attnums.len() < 2 {
            return 1.0;
        }
        // the dependencies of each object over at least two of them
        let mut deps_of: Vec<Vec<(f64, Vec<i32>)>> = Vec::new();
        for st in self.stats.iter().filter(|s| s.kind == DEPENDENCIES) {
            let nmatched = (st.keys.iter())
                .filter(|&&k| attnums.contains(&(k as i32 + offset)))
                .count();
            let nexprs: usize = (unique.iter())
                .map(|u| st.exprs.iter().filter(|x| *x == *u).count())
                .sum();
            if nmatched + nexprs < 2 {
                continue;
            }
            let Some(d) = cat.statext_data(st.oid, st.inh).and_then(|d| d[3].as_ref()) else {
                continue;
            };
            let Ok(items) = types::pgstats::dependencies_deserialize(d.as_bytes()) else {
                continue;
            };
            let mut deps = Vec::new();
            'dep: for it in items {
                let mut attrs = Vec::new();
                for &a in &it.attrs {
                    if unique.is_empty() && st.exprs.is_empty() {
                        attrs.push(a as i32);
                    } else if a > 0 {
                        if !attnums.contains(&(a as i32 + offset)) {
                            continue 'dep;
                        }
                        attrs.push(a as i32 + offset);
                    } else {
                        let e = &st.exprs[(-(a as i32) - 1) as usize];
                        let Some(m) = unique.iter().position(|u| *u == e) else {
                            continue 'dep;
                        };
                        attrs.push(-(m as i32 + 1) + offset);
                    }
                }
                deps.push((it.degree, attrs));
            }
            if !deps.is_empty() {
                deps_of.push(deps);
            }
        }
        // find_strongest_dependency, repeatedly
        let mut chosen: Vec<(f64, Vec<i32>)> = Vec::new();
        loop {
            let mut strongest: Option<&(f64, Vec<i32>)> = None;
            for d in deps_of.iter().flatten() {
                if d.1.len() > attnums.len() {
                    continue;
                }
                if let Some(s) = strongest
                    && (d.1.len() < s.1.len() || (s.1.len() == d.1.len() && s.0 > d.0))
                {
                    continue;
                }
                if d.1.iter().all(|a| attnums.contains(a)) {
                    strongest = Some(d);
                }
            }
            let Some(d) = strongest else { break };
            attnums.remove(d.1.last().unwrap());
            chosen.push(d.clone());
        }
        if chosen.is_empty() {
            return 1.0;
        }
        // clauselist_apply_dependencies
        let atts: BTreeSet<i32> = chosen.iter().flat_map(|d| d.1.iter().copied()).collect();
        let atts: Vec<i32> = atts.into_iter().collect();
        let mut attr_sel: Vec<f64> = Vec::new();
        for &a in &atts {
            let mut clauses = Vec::new();
            for (i, l) in list.iter().enumerate() {
                if *l == Some(a) {
                    clauses.push(es[i]);
                    done[i] = true;
                }
            }
            attr_sel.push(cost::clauselist_sel(cat, &clauses, col, None));
        }
        let pos = |a: &i32| atts.binary_search(a).unwrap();
        for (f, attrs) in chosen.iter().rev() {
            let (last, rest) = attrs.split_last().unwrap();
            let s1: f64 = rest.iter().map(|a| attr_sel[pos(a)]).product();
            let s2 = attr_sel[pos(last)];
            attr_sel[pos(last)] = if s1 <= s2 {
                f + (1.0 - f) * s2
            } else {
                f * s2 / s1 + (1.0 - f) * s2
            };
        }
        clamp(attr_sel.iter().product())
    }
}
