//! Partition pruning (partitioning/partprune.c): pruning steps generated
//! from a scan's quals on the partition key (`gen_partprune_steps`) and
//! run against the partition bounds (`get_matching_partitions`, with
//! partbounds.c's bound searches), level by level down a partition tree.
//!
//! The planner prunes with constant comparisons only
//! (`PARTTARGET_PLANNER`); quals with stable functions or external
//! Params prune again when the executor starts (`PARTTARGET_INITIAL`,
//! "Subplans Removed").

use crate::analyze::var;
use crate::nodes::*;
use crate::partition::{Bounds, PartKey};
use catalog::CatalogSnapshot;
use errors::Result;
use parser::ast::{BoolExprType, BoolTestType, NullTestType};
use std::collections::BTreeSet;
use storage::Oid;
use types::{Datum, Support};

const BOOLEAN_EQUAL_OPERATOR: Oid = 91;
const BOOL_FAMILIES: [Oid; 2] = [424, 2222];
const BT_LT: i16 = 1;
const BT_LE: i16 = 2;
const BT_EQ: i16 = 3;
const BT_GE: i16 = 4;
const BT_GT: i16 = 5;
const HT_EQ: i16 = 1;
/// `InvalidStrategy`.
const INVALID: i16 = 0;

/// `PartClauseTarget`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    Planner,
    Initial,
    /// `PARTTARGET_EXEC`: also `PARAM_EXEC` values (nested loop
    /// parameters, initplans), pruning again at each (re)scan.
    Exec,
    /// Steps as for `Initial`, only to see what they'd use (over the
    /// levels `Planner` keeps).
    Check,
}

/// `PartClauseInfo`.
#[derive(Clone)]
struct PartClause {
    keyno: usize,
    opno: Oid,
    op_is_ne: bool,
    expr: Expr,
    cmpfn: Support,
    op_strategy: i16,
}

/// `PartitionPruneStep`.
enum Step {
    Op {
        strategy: i16,
        exprs: Vec<Expr>,
        cmpfns: Vec<Support>,
        nullkeys: BTreeSet<usize>,
    },
    Combine {
        union: bool,
        sources: Vec<usize>,
    },
}

/// `PartClauseMatchStatus`.
enum Match {
    NotThisKey,
    Clause(PartClause),
    Nullness(bool),
    Steps(Vec<usize>),
    Contradict,
    Unsupported,
}

/// `GeneratePruningStepsContext` for one partitioned table.
struct Gen<'a> {
    cat: &'a CatalogSnapshot,
    key: &'a PartKey,
    /// The key columns as the quals spell them.
    keys: Vec<Expr>,
    bounds: &'a Bounds,
    /// The table's own partition constraint, if it has a default
    /// partition (`rel->partition_qual`).
    partition_qual: Vec<Expr>,
    target: Target,
    steps: Vec<Step>,
    contradictory: bool,
    mutable: bool,
    exec_param: bool,
    /// The session's date/time settings, for a stable cross-type
    /// comparison function (`timestamp_cmp_timestamptz`); `None` when
    /// planning, which evaluates nothing.
    dt: Option<&'a types::DateTimeConfig>,
}

/// What the scan's quals leave of a partition tree.
#[derive(Default)]
pub(crate) struct Pruned {
    /// The leaf partitions, in bound order, depth first.
    pub leaves: Vec<Oid>,
    /// The sub-partitioned partitions their parent's level keeps.
    pub mids: Vec<Oid>,
    /// Some step used a stable function or an external Param: pruning
    /// again at executor startup can do better.
    pub mutable: bool,
    /// Some qual compares the key with a `PARAM_EXEC` (exec-time pruning).
    pub exec_param: bool,
    /// Some level's quals contradict each other.
    pub contradictory: bool,
}

/// The leaf partitions of `root` (scanned as range table entry `rti`)
/// that can hold rows passing `quals` (`prune_append_rel_partitions` at
/// each level of `expand_partitioned_rtentry`). `eval` computes a
/// non-constant comparison value (only with `Target::Initial`).
pub(crate) fn prune(
    cat: &CatalogSnapshot,
    root: Oid,
    rti: usize,
    quals: &[Expr],
    target: Target,
    eval: &mut dyn FnMut(&Expr) -> Result<Option<Datum>>,
    dt: Option<&types::DateTimeConfig>,
) -> Result<Pruned> {
    let mut out = Pruned {
        leaves: Vec::new(),
        mids: Vec::new(),
        mutable: false,
        exec_param: false,
        contradictory: false,
    };
    level(cat, root, root, rti, quals, target, eval, dt, &mut out)?;
    Ok(out)
}

/// The Append's children run-time pruning keeps (`groups`: one per
/// partitioned table, each pruning its own children), None if it prunes
/// nothing. `explain`: initial pruning only (`ExecDoInitialPruning`),
/// else also exec-time pruning with the `PARAM_EXEC` values
/// (`ExecFindMatchingSubPlans` at each (re)scan).
pub(crate) fn append_mask(
    cx: &crate::exec::ExecCx,
    groups: &[AppendPrune],
    explain: bool,
) -> Result<Option<Vec<bool>>> {
    use crate::exec::expr::{Layout, compile};
    let cat = cx.io.cat;
    let mut out: Option<Vec<bool>> = None;
    for p in groups {
        let target = match (p.exec, p.initial) {
            (true, _) if !explain => Target::Exec,
            (_, true) => Target::Initial,
            _ => continue,
        };
        let mut eval = |e: &Expr| compile(cat, e, &Layout::new())?.eval(&[], cx, None);
        let pr = prune(
            cat,
            p.relid,
            p.rti,
            &p.quals,
            target,
            &mut eval,
            Some(cx.io.dt),
        )?;
        let keep = out.get_or_insert_with(|| vec![true; p.parts.len()]);
        for (k, o) in keep.iter_mut().zip(&p.parts) {
            *k &= *o == 0 || pr.leaves.contains(o);
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn level(
    cat: &CatalogSnapshot,
    root: Oid,
    rel: Oid,
    rti: usize,
    quals: &[Expr],
    target: Target,
    eval: &mut dyn FnMut(&Expr) -> Result<Option<Datum>>,
    dt: Option<&types::DateTimeConfig>,
    out: &mut Pruned,
) -> Result<()> {
    let key = crate::partition::part_key(cat, rel)?;
    let desc = crate::partition::part_desc(cat, &key, rel)?;
    let Some(bounds) = &desc.bounds else {
        return Ok(());
    };
    // rel's columns as the root's (the quals are over the root's).
    let tmap = crate::plan::inherit::translation(cat, root, rel)?;
    let to_root = |e: &mut Expr| map_to_root(e, &tmap, rti);
    let keys: Vec<Expr> = key
        .cols
        .iter()
        .map(|k| {
            let mut e = match &k.expr {
                Some(e) => e.clone(),
                None => var(1, k.attnum, k.typid, k.typmod, k.typcoll),
            };
            to_root(&mut e);
            e
        })
        .collect();
    let mut partition_qual = Vec::new();
    if bounds.default_index != -1 {
        partition_qual = crate::partition::partition_qual(cat, rel)?;
        partition_qual.iter_mut().for_each(to_root);
    }
    let mut g = Gen {
        cat,
        key: &key,
        keys,
        bounds,
        partition_qual,
        target,
        steps: Vec::new(),
        contradictory: false,
        mutable: false,
        exec_param: false,
        dt,
    };
    let nparts = desc.oids.len();
    let parts: Vec<usize> = if quals.is_empty() {
        (0..nparts).collect()
    } else {
        // gen_partprune_steps
        let mut clauses = quals.to_vec();
        clauses.extend(g.partition_qual.iter().cloned());
        g.steps_for(&clauses);
        out.mutable |= g.mutable;
        out.exec_param |= g.exec_param;
        out.contradictory |= g.contradictory;
        if target == Target::Check {
            // Only the levels plan-time pruning kept count.
            g.target = Target::Planner;
            g.steps.clear();
            g.contradictory = false;
            g.steps_for(&clauses);
        }
        if g.contradictory {
            Vec::new()
        } else if g.steps.is_empty() {
            (0..nparts).collect()
        } else {
            matching_partitions(&key, bounds, &g.steps, eval)?
        }
    };
    for p in parts {
        if desc.is_leaf[p] {
            out.leaves.push(desc.oids[p]);
        } else {
            out.mids.push(desc.oids[p]);
            level(cat, root, desc.oids[p], rti, quals, target, eval, dt, out)?;
        }
    }
    Ok(())
}

/// Vars of table 1 over a partition's columns, as Vars of `rti` over the
/// root's (`tmap`: per root column, the partition's attnum).
fn map_to_root(e: &mut Expr, tmap: &[i16], rti: usize) {
    if let Expr::Var(v) = e
        && v.varno == 1
        && v.varlevelsup == 0
    {
        v.varno = rti;
        if v.varattno > 0 {
            v.varattno = tmap
                .iter()
                .position(|&a| a == v.varattno)
                .map_or(0, |i| i as i16 + 1);
        }
    }
    for c in e.children_mut() {
        map_to_root(c, tmap, rti);
    }
}

/// Look through RelabelTypes.
fn strip(e: &Expr) -> &Expr {
    crate::plan::cost::strip(e)
}

/// `equal()` against a partition key: Vars by their column.
fn same(e: &Expr, key: &Expr) -> bool {
    match (strip(e), key) {
        (Expr::Var(x), Expr::Var(y)) => {
            x.varno == y.varno && x.varattno == y.varattno && x.varlevelsup == y.varlevelsup
        }
        (x, y) => x == y,
    }
}

impl Gen<'_> {
    fn add(&mut self, s: Step) -> usize {
        self.steps.push(s);
        self.steps.len() - 1
    }

    fn combine(&mut self, sources: Vec<usize>, union: bool) -> usize {
        self.add(Step::Combine { union, sources })
    }

    /// `gen_partprune_steps_internal`.
    #[allow(clippy::needless_range_loop)]
    fn steps_for(&mut self, clauses: &[Expr]) -> Vec<usize> {
        let nkeys = self.key.cols.len();
        if self.bounds.default_index != -1
            && !self.partition_qual.is_empty()
            && refuted_by(self.cat, &self.partition_qual, clauses)
        {
            self.contradictory = true;
            return Vec::new();
        }
        let mut keyclauses: Vec<Vec<PartClause>> = vec![Vec::new(); nkeys];
        let mut nullkeys = BTreeSet::new();
        let mut notnullkeys = BTreeSet::new();
        let mut generate_opsteps = false;
        let mut result = Vec::new();
        for clause in clauses {
            if let Expr::Const(c) = clause
                && !c.value.as_ref().is_some_and(|d| d.as_bool())
            {
                self.contradictory = true;
                return Vec::new();
            }
            if let Expr::Bool(b) = clause {
                match b.boolop {
                    BoolExprType::Or => {
                        let mut arg_stepids = Vec::new();
                        let mut all_contradictory = true;
                        for arg in &b.args {
                            let argsteps = self.steps_for(std::slice::from_ref(arg));
                            let contra = std::mem::take(&mut self.contradictory);
                            if contra {
                                continue;
                            }
                            all_contradictory = false;
                            match argsteps.last() {
                                Some(&last) => arg_stepids.push(last),
                                None => {
                                    let s = self.combine(Vec::new(), true);
                                    arg_stepids.push(s);
                                }
                            }
                        }
                        if all_contradictory {
                            self.contradictory = true;
                            return Vec::new();
                        }
                        if !arg_stepids.is_empty() {
                            result.push(self.combine(arg_stepids, true));
                        }
                        continue;
                    }
                    BoolExprType::And => {
                        let argsteps = self.steps_for(&b.args);
                        if self.contradictory {
                            return Vec::new();
                        }
                        if let Some(&last) = argsteps.last() {
                            result.push(last);
                        }
                        continue;
                    }
                    BoolExprType::Not => {}
                }
            }
            for i in 0..nkeys {
                match self.match_clause(clause, i) {
                    Match::Clause(pc) => {
                        if nullkeys.contains(&i) {
                            self.contradictory = true;
                            return Vec::new();
                        }
                        generate_opsteps = true;
                        keyclauses[i].push(pc);
                    }
                    Match::Nullness(false) => {
                        if notnullkeys.contains(&i) || !keyclauses[i].is_empty() {
                            self.contradictory = true;
                            return Vec::new();
                        }
                        nullkeys.insert(i);
                    }
                    Match::Nullness(true) => {
                        if nullkeys.contains(&i) {
                            self.contradictory = true;
                            return Vec::new();
                        }
                        notnullkeys.insert(i);
                    }
                    Match::Steps(s) => result.extend(s),
                    Match::Contradict => {
                        self.contradictory = true;
                        return Vec::new();
                    }
                    Match::NotThisKey => continue,
                    Match::Unsupported => {}
                }
                break;
            }
        }
        let strategy = self.key.strategy;
        if !nullkeys.is_empty() && (strategy == b'l' || strategy == b'r' || nullkeys.len() == nkeys)
        {
            let s = self.add(Step::Op {
                strategy: INVALID,
                exprs: Vec::new(),
                cmpfns: Vec::new(),
                nullkeys,
            });
            result.push(s);
        } else if generate_opsteps {
            let s = self.opexp_steps(&mut keyclauses, &nullkeys);
            result.extend(s);
        } else if notnullkeys.len() == nkeys {
            let s = self.add(Step::Op {
                strategy: INVALID,
                exprs: Vec::new(),
                cmpfns: Vec::new(),
                nullkeys: BTreeSet::new(),
            });
            result.push(s);
        }
        if result.len() > 1 {
            let s = self.combine(result.clone(), false);
            result.push(s);
        }
        result
    }

    /// `get_op_opfamily_properties`: (strategy, lefttype, righttype).
    fn op_props(&self, opno: Oid, fam: Oid) -> Option<(i16, Oid, Oid)> {
        self.cat
            .amops_of(opno)
            .find(|a| a.amopfamily == fam)
            .map(|a| (a.amopstrategy, a.amoplefttype, a.amoprighttype))
    }

    /// `gen_prune_steps_opexp_steps`.
    fn opexp_steps(
        &mut self,
        keyclauses: &mut [Vec<PartClause>],
        nullkeys: &BTreeSet<usize>,
    ) -> Vec<usize> {
        let strategy = self.key.strategy;
        let mut btree: Vec<Vec<PartClause>> = vec![Vec::new(); 6];
        let mut hash: Vec<PartClause> = Vec::new();
        for (i, list) in keyclauses.iter_mut().enumerate() {
            if strategy == b'r' && list.is_empty() {
                break;
            }
            if strategy == b'h' && list.is_empty() && !nullkeys.contains(&i) {
                return Vec::new();
            }
            let mut consider_next = true;
            for pc in list.iter_mut() {
                if pc.op_strategy == INVALID {
                    pc.op_strategy = self
                        .op_props(pc.opno, self.key.cols[i].opfamily)
                        .map_or(INVALID, |p| p.0);
                }
                if strategy == b'h' {
                    hash.push(pc.clone());
                } else {
                    btree[pc.op_strategy as usize].push(pc.clone());
                    if pc.op_strategy == BT_LT || pc.op_strategy == BT_GT {
                        consider_next = false;
                    }
                }
            }
            if !consider_next {
                break;
            }
        }
        let mut opsteps = Vec::new();
        if strategy == b'h' {
            let Some(last) = hash.last() else {
                return opsteps;
            };
            let last_keyno = last.keyno;
            let first = hash.iter().position(|pc| pc.keyno == last_keyno).unwrap();
            let prefix = hash[..first].to_vec();
            for pc in &hash[first..] {
                let s = self.steps_using_prefix(HT_EQ, false, pc, nullkeys, &prefix);
                opsteps.extend(s);
            }
            return opsteps;
        }
        let none = BTreeSet::new();
        for strat in 1..=5i16 {
            for pc in btree[strat as usize].clone() {
                if pc.keyno == 0 {
                    let s = self.steps_using_prefix(strat, pc.op_is_ne, &pc, &none, &[]);
                    opsteps.extend(s);
                    continue;
                }
                // Earlier keys' inclusive clauses, by key.
                let mut prefix = Vec::new();
                let mut valid = true;
                for keyno in 0..pc.keyno {
                    let mut has = false;
                    let mut take = |list: &[PartClause], prefix: &mut Vec<PartClause>| {
                        for c in list.iter().filter(|c| c.keyno == keyno) {
                            prefix.push(c.clone());
                            has = true;
                        }
                    };
                    take(&btree[BT_EQ as usize], &mut prefix);
                    if strat == BT_LT || strat == BT_LE {
                        take(&btree[BT_LE as usize], &mut prefix);
                    }
                    if strat == BT_GT || strat == BT_GE {
                        take(&btree[BT_GE as usize], &mut prefix);
                    }
                    if !has {
                        valid = false;
                        break;
                    }
                }
                if !valid {
                    break;
                }
                let s = self.steps_using_prefix(strat, pc.op_is_ne, &pc, &none, &prefix);
                opsteps.extend(s);
            }
        }
        opsteps
    }

    /// `get_steps_using_prefix`: a step per combination of one prefix
    /// clause per earlier key, then `last`.
    fn steps_using_prefix(
        &mut self,
        strategy: i16,
        op_is_ne: bool,
        last: &PartClause,
        nullkeys: &BTreeSet<usize>,
        prefix: &[PartClause],
    ) -> Vec<usize> {
        let strategy = if op_is_ne { INVALID } else { strategy };
        let mut combos: Vec<Vec<&PartClause>> = vec![Vec::new()];
        let mut i = 0;
        while i < prefix.len() {
            let k = prefix[i].keyno;
            let group: Vec<&PartClause> = prefix[i..].iter().take_while(|c| c.keyno == k).collect();
            i += group.len();
            combos = combos
                .into_iter()
                .flat_map(|c| {
                    group.iter().map(move |g| {
                        let mut c = c.clone();
                        c.push(g);
                        c
                    })
                })
                .collect();
        }
        let mut out = Vec::new();
        for c in combos {
            let mut exprs: Vec<Expr> = c.iter().map(|p| p.expr.clone()).collect();
            let mut cmpfns: Vec<Support> = c.iter().map(|p| p.cmpfn.clone()).collect();
            exprs.push(last.expr.clone());
            cmpfns.push(last.cmpfn.clone());
            out.push(self.add(Step::Op {
                strategy,
                exprs,
                cmpfns,
                nullkeys: nullkeys.clone(),
            }));
        }
        out
    }

    /// Whether a comparison value can be used, given the target
    /// (the non-Const checks of `match_clause_to_partition_key`).
    fn usable_arg(&mut self, e: &Expr) -> bool {
        if matches!(e, Expr::Const(_)) {
            return true;
        }
        if self.target == Target::Planner {
            return false;
        }
        let (mut vars, mut volatile, mut exec, mut subplan) = (false, false, false, false);
        walk(e, &mut |x| match x {
            Expr::Var(_) => vars = true,
            Expr::NextValue(_) => volatile = true,
            Expr::Func(f) if self.volatility(f.funcid) == b'v' => volatile = true,
            Expr::Op(o) if self.volatility(o.opfuncid) == b'v' => volatile = true,
            Expr::Param(p) if p.paramkind != ParamKind::Extern => exec = true,
            // an initplan (its output is a PARAM_EXEC upstream)
            Expr::SubPlan(sp) if crate::explain::is_init_plan(sp) && sp.args.is_empty() => {
                exec = true
            }
            Expr::SubPlan(_) | Expr::SubLink(_) => subplan = true,
            _ => {}
        });
        if vars || volatile {
            return false;
        }
        // (a SubPlan needs the parent node's state: exec-time pruning only,
        // which needs PARAM_EXEC values to wait for: make_partitionedrel_
        // pruneinfo drops exec steps without get_partkey_exec_paramids)
        if subplan && !exec {
            return false;
        }
        if exec {
            // usable only by exec-time pruning
            self.exec_param = true;
            return self.target == Target::Exec;
        }
        self.mutable = true;
        true
    }

    /// A comparison function that reads the session's date/time settings
    /// (`timestamp_cmp_timestamptz`: stable, so only for run-time pruning).
    fn session_support(&self, f: Oid) -> Option<Support> {
        let dt = self.dt?.clone();
        let cx = types::builtin_cx(&self.cat.proc(f)?.prosrc)?;
        Some(Support::new(move |a| cx(a, &dt)))
    }

    fn volatility(&self, f: Oid) -> u8 {
        self.cat.proc(f).map_or(b'v', |p| p.provolatile)
    }

    /// Whether operator `opno` is usable (immutable; strict checked by
    /// the caller).
    fn usable_op(&mut self, opno: Oid) -> bool {
        let f = self.cat.oper(opno).map_or(0, |o| o.oprcode);
        if self.volatility(f) != b'i' {
            if self.target == Target::Planner {
                return false;
            }
            self.mutable = true;
        }
        true
    }

    fn op_strict(&self, opno: Oid) -> bool {
        self.cat
            .oper(opno)
            .and_then(|o| self.cat.proc(o.oprcode))
            .is_some_and(|p| p.proisstrict)
    }

    fn negator(&self, opno: Oid) -> Oid {
        self.cat.oper(opno).map_or(0, |o| o.oprnegate)
    }

    /// `match_clause_to_partition_key`.
    fn match_clause(&mut self, clause: &Expr, i: usize) -> Match {
        let k = &self.key.cols[i];
        let (fam, coll, opcintype) = (k.opfamily, k.collation, k.opcintype);
        let key = self.keys[i].clone();
        let coll_ok = |c: Oid| coll == 0 || coll == c;
        let fallback = match self.match_boolean(clause, &key, fam) {
            Bool::Clause(val, true) => {
                // partkey IS NOT true → partkey IS false OR partkey IS NULL
                let Expr::BooleanTest(mut bt) = clause.clone() else {
                    unreachable!()
                };
                bt.booltesttype = if val {
                    BoolTestType::IsFalse
                } else {
                    BoolTestType::IsTrue
                };
                let nt = Expr::NullTest(NullTest {
                    arg: Box::new(key.clone()),
                    nulltesttype: NullTestType::IsNull,
                    argisrow: false,
                    location: Loc(-1),
                });
                let or = Expr::Bool(BoolExpr {
                    boolop: BoolExprType::Or,
                    args: vec![Expr::BooleanTest(bt), nt],
                    location: Loc(-1),
                });
                let steps = self.steps_for(&[or]);
                return if self.contradictory {
                    Match::Contradict
                } else if steps.is_empty() {
                    Match::Unsupported
                } else {
                    Match::Steps(steps)
                };
            }
            Bool::Clause(val, false) => {
                return Match::Clause(PartClause {
                    keyno: i,
                    opno: BOOLEAN_EQUAL_OPERATOR,
                    op_is_ne: false,
                    expr: bool_const(val),
                    cmpfn: k.sup.clone(),
                    op_strategy: INVALID,
                });
            }
            Bool::Nullness(n) => return Match::Nullness(n),
            Bool::NoMatch => Match::NotThisKey,
            Bool::Unsupported => Match::Unsupported,
        };
        let strategy = self.key.strategy;
        match clause {
            Expr::Op(o) if o.kind == OpKind::Op && o.args.len() == 2 => {
                let (l, r) = (strip(&o.args[0]), strip(&o.args[1]));
                let mut opno = o.opno;
                let expr = if same(l, &key) {
                    r.clone()
                } else if same(r, &key) {
                    opno = self.cat.oper(opno).map_or(0, |x| x.oprcom);
                    if opno == 0 {
                        return Match::Unsupported;
                    }
                    l.clone()
                } else {
                    return Match::NotThisKey;
                };
                if !coll_ok(o.inputcollid) {
                    return Match::NotThisKey;
                }
                let mut negator = 0;
                let mut is_opne_listp = false;
                let (op_strategy, op_righttype) = match self.op_props(opno, fam) {
                    Some((s, _, rt)) => (s, rt),
                    None => {
                        if strategy != b'l' {
                            return Match::Unsupported;
                        }
                        negator = self.negator(opno);
                        let p = (negator != 0)
                            .then(|| self.op_props(negator, fam))
                            .flatten();
                        match p {
                            Some((s, _, rt)) if s == BT_EQ => {
                                is_opne_listp = true;
                                (s, rt)
                            }
                            _ => return Match::NotThisKey,
                        }
                    }
                };
                if !self.op_strict(opno) {
                    return Match::Unsupported;
                }
                if !self.usable_arg(&expr) {
                    return Match::Unsupported;
                }
                if !self.usable_op(opno) {
                    return Match::Unsupported;
                }
                let cmpfn = if op_righttype == opcintype {
                    Some(k.sup.clone())
                } else {
                    let p = if strategy == b'h' {
                        self.cat.amproc(fam, op_righttype, op_righttype, 2)
                    } else {
                        self.cat.amproc(fam, opcintype, op_righttype, 1)
                    };
                    p.and_then(|p| {
                        let f = if strategy == b'h' {
                            self.cat.hash_support(p.amproc, op_righttype)
                        } else {
                            self.cat.cmp_support(p.amproc, op_righttype)
                        };
                        f.ok().flatten().or_else(|| self.session_support(p.amproc))
                    })
                };
                let Some(cmpfn) = cmpfn else {
                    return Match::NotThisKey;
                };
                Match::Clause(if is_opne_listp {
                    PartClause {
                        keyno: i,
                        opno: negator,
                        op_is_ne: true,
                        expr,
                        cmpfn,
                        op_strategy: INVALID,
                    }
                } else {
                    PartClause {
                        keyno: i,
                        opno,
                        op_is_ne: false,
                        expr,
                        cmpfn,
                        op_strategy,
                    }
                })
            }
            Expr::ScalarArrayOp(s) => {
                let l = strip(&s.args[0]);
                let r = strip(&s.args[1]);
                if !same(l, &key) || !coll_ok(s.inputcollid) {
                    return Match::NotThisKey;
                }
                if self.op_props(s.opno, fam).is_none() {
                    if strategy != b'l' {
                        return Match::NotThisKey;
                    }
                    let n = self.negator(s.opno);
                    match (n != 0).then(|| self.op_props(n, fam)).flatten() {
                        Some((BT_EQ, _, _)) => {}
                        _ => return Match::NotThisKey,
                    }
                }
                if !self.op_strict(s.opno) {
                    return Match::Unsupported;
                }
                if !matches!(r, Expr::Const(_)) && !self.usable_arg(r) {
                    return Match::Unsupported;
                }
                if !self.usable_op(s.opno) {
                    return Match::Unsupported;
                }
                let elems: Vec<Expr> = match r {
                    Expr::Const(c) => {
                        if c.value.is_none() {
                            return Match::Contradict;
                        }
                        let Some(items) = crate::plan::cost::const_array_elems(self.cat, c) else {
                            return Match::Unsupported;
                        };
                        let et = self.cat.element_type(c.consttype);
                        let len = self.cat.typ(et).map_or(-1, |t| t.typlen);
                        let mut v = Vec::new();
                        for it in items {
                            match it {
                                None if s.use_or => continue,
                                None => return Match::Contradict,
                                Some(d) => v.push(Expr::Const(Const {
                                    consttype: et,
                                    consttypmod: -1,
                                    constcollid: c.constcollid,
                                    constlen: len,
                                    value: Some(d),
                                    location: Loc(-1),
                                })),
                            }
                        }
                        v
                    }
                    Expr::Array(a) if !a.multidims => a.elements.clone(),
                    _ => return Match::Unsupported,
                };
                let opfuncid = self.cat.oper(s.opno).map_or(0, |o| o.oprcode);
                let mut elem_clauses: Vec<Expr> = elems
                    .into_iter()
                    .map(|e| {
                        Expr::Op(OpExpr {
                            kind: OpKind::Op,
                            opno: s.opno,
                            opfuncid,
                            opresulttype: types::typoid::BOOL,
                            opretset: false,
                            opcollid: 0,
                            inputcollid: s.inputcollid,
                            args: vec![l.clone(), e],
                            location: Loc(-1),
                        })
                    })
                    .collect();
                if s.use_or && elem_clauses.len() > 1 {
                    elem_clauses = vec![Expr::Bool(BoolExpr {
                        boolop: BoolExprType::Or,
                        args: elem_clauses,
                        location: Loc(-1),
                    })];
                }
                let steps = self.steps_for(&elem_clauses);
                if self.contradictory {
                    Match::Contradict
                } else if steps.is_empty() {
                    Match::Unsupported
                } else {
                    Match::Steps(steps)
                }
            }
            Expr::NullTest(n) => {
                if !same(&n.arg, &key) {
                    return Match::NotThisKey;
                }
                Match::Nullness(n.nulltesttype == NullTestType::IsNotNull)
            }
            _ => fallback,
        }
    }

    /// `match_boolean_partition_clause`.
    fn match_boolean(&self, clause: &Expr, key: &Expr, fam: Oid) -> Bool {
        if !BOOL_FAMILIES.contains(&fam) {
            return Bool::Unsupported;
        }
        if let Expr::BooleanTest(b) = clause {
            if !same(&b.arg, key) {
                return Bool::NoMatch;
            }
            return match b.booltesttype {
                BoolTestType::IsTrue => Bool::Clause(true, false),
                BoolTestType::IsNotTrue => Bool::Clause(true, true),
                BoolTestType::IsFalse => Bool::Clause(false, false),
                BoolTestType::IsNotFalse => Bool::Clause(false, true),
                BoolTestType::IsUnknown => Bool::Nullness(false),
                BoolTestType::IsNotUnknown => Bool::Nullness(true),
            };
        }
        let (leftop, is_not) = match clause {
            Expr::Bool(b) if b.boolop == BoolExprType::Not => (&b.args[0], true),
            e => (e, false),
        };
        if same(leftop, key) {
            Bool::Clause(!is_not, false)
        } else if same(
            &crate::plan::clauses::negate(self.cat, strip(leftop).clone()),
            key,
        ) {
            Bool::Clause(is_not, false)
        } else {
            Bool::NoMatch
        }
    }
}

/// What `match_boolean_partition_clause` found: `Clause(value, notclause)`.
enum Bool {
    NoMatch,
    Clause(bool, bool),
    Nullness(bool),
    Unsupported,
}

fn bool_const(v: bool) -> Expr {
    Expr::Const(Const {
        consttype: types::typoid::BOOL,
        consttypmod: -1,
        constcollid: 0,
        constlen: 1,
        value: Some(Datum::from_bool(v)),
        location: Loc(-1),
    })
}

fn walk(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    for c in e.children() {
        walk(c, f);
    }
}

/// `predicate_refuted_by(preds, clauses, false)`: the AND of `clauses`
/// being true makes the AND of `preds` false (predtest.c, a subset:
/// AND/OR structure, NULL tests and btree comparisons with constants).
fn refuted_by(cat: &CatalogSnapshot, preds: &[Expr], clauses: &[Expr]) -> bool {
    clauses
        .iter()
        .any(|c| preds.iter().any(|p| refutes(cat, c, p)))
}

fn bool_args(e: &Expr, op: BoolExprType) -> Option<&[Expr]> {
    match e {
        Expr::Bool(b) if b.boolop == op => Some(&b.args),
        _ => None,
    }
}

/// `predicate_refuted_by_recurse`: `c` true makes `p` false.
fn refutes(cat: &CatalogSnapshot, c: &Expr, p: &Expr) -> bool {
    use BoolExprType::{And, Or};
    let (c2, p2);
    let c = match saop_arms(cat, c) {
        Some(e) => {
            c2 = e;
            &c2
        }
        None => c,
    };
    let p = match saop_arms(cat, p) {
        Some(e) => {
            p2 = e;
            &p2
        }
        None => p,
    };
    if let Some(cs) = bool_args(c, And) {
        return cs.iter().any(|x| refutes(cat, x, p))
            || bool_args(p, And).is_some_and(|ps| ps.iter().any(|x| refutes(cat, c, x)))
            || bool_args(p, Or).is_some_and(|ps| ps.iter().all(|x| refutes(cat, c, x)));
    }
    if let Some(cs) = bool_args(c, Or) {
        return cs.iter().all(|x| refutes(cat, x, p));
    }
    if let Some(ps) = bool_args(p, And) {
        return ps.iter().any(|x| refutes(cat, c, x));
    }
    if let Some(ps) = bool_args(p, Or) {
        return ps.iter().all(|x| refutes(cat, c, x));
    }
    atom_refutes(cat, c, p)
}

/// A ScalarArrayOp over a constant array or an ARRAY[] of at most 100
/// elements as the OR (ANY) or AND (ALL) of its comparisons
/// (`predicate_classify`).
fn saop_arms(cat: &CatalogSnapshot, e: &Expr) -> Option<Expr> {
    let Expr::ScalarArrayOp(s) = e else {
        return None;
    };
    let elems: Vec<Expr> = match strip(&s.args[1]) {
        Expr::Const(c) => {
            let items = crate::plan::cost::const_array_elems(cat, c)?;
            let et = cat.element_type(c.consttype);
            let len = cat.typ(et).map_or(-1, |t| t.typlen);
            (items.into_iter())
                .map(|value| {
                    Expr::Const(Const {
                        consttype: et,
                        consttypmod: -1,
                        constcollid: c.constcollid,
                        constlen: len,
                        value,
                        location: Loc(-1),
                    })
                })
                .collect()
        }
        Expr::Array(a) if !a.multidims => a.elements.clone(),
        _ => return None,
    };
    if elems.len() > 100 {
        return None;
    }
    let args = elems
        .into_iter()
        .map(|el| {
            Expr::Op(OpExpr {
                kind: OpKind::Op,
                opno: s.opno,
                opfuncid: s.opfuncid,
                opresulttype: types::typoid::BOOL,
                opretset: false,
                opcollid: 0,
                inputcollid: s.inputcollid,
                args: vec![s.args[0].clone(), el],
                location: Loc(-1),
            })
        })
        .collect();
    Some(Expr::Bool(BoolExpr {
        boolop: if s.use_or {
            BoolExprType::Or
        } else {
            BoolExprType::And
        },
        args,
        location: Loc(-1),
    }))
}

/// A comparison `expr op constant` (commuted if the constant is first):
/// the expression, the operator, its collation, the constant.
fn cmp_clause<'e>(cat: &CatalogSnapshot, e: &'e Expr) -> Option<(&'e Expr, Oid, Oid, &'e Const)> {
    let Expr::Op(o) = e else { return None };
    if o.kind != OpKind::Op || o.args.len() != 2 {
        return None;
    }
    match (strip(&o.args[0]), strip(&o.args[1])) {
        (Expr::Const(_), Expr::Const(_)) => None,
        (x, Expr::Const(k)) => Some((x, o.opno, o.inputcollid, k)),
        (Expr::Const(k), x) => {
            let com = cat.oper(o.opno).map_or(0, |op| op.oprcom);
            (com != 0).then_some((x, com, o.inputcollid, k))
        }
        _ => None,
    }
}

/// `predicate_refuted_by_simple_clause` with `operator_predicate_proof`.
fn atom_refutes(cat: &CatalogSnapshot, c: &Expr, p: &Expr) -> bool {
    const NE: i16 = 6;
    let strict_on = |e: &Expr, x: &Expr| match e {
        Expr::Op(o) => {
            o.args.iter().any(|a| same(a, x))
                && cat
                    .oper(o.opno)
                    .and_then(|op| cat.proc(op.oprcode))
                    .is_some_and(|f| f.proisstrict)
        }
        Expr::NullTest(n) => n.nulltesttype == NullTestType::IsNotNull && same(&n.arg, x),
        _ => false,
    };
    if let Expr::NullTest(n) = p
        && !n.argisrow
    {
        return match n.nulltesttype {
            NullTestType::IsNotNull => matches!(c, Expr::NullTest(m)
                if m.nulltesttype == NullTestType::IsNull && !m.argisrow && same(&m.arg, &n.arg)),
            NullTestType::IsNull => strict_on(c, &n.arg),
        };
    }
    let (Some((cx, cop, ccoll, cc)), Some((px, pop, pcoll, pc))) =
        (cmp_clause(cat, c), cmp_clause(cat, p))
    else {
        return false;
    };
    if !same(cx, px) || ccoll != pcoll {
        return false;
    }
    let (Some(cv), Some(pv)) = (&cc.value, &pc.value) else {
        return false;
    };
    // (family, strategy, righttype) per btree family `op` (or, for `<>`,
    // its negator) is in.
    let fams = |op: Oid| -> Vec<(Oid, i16, Oid)> {
        let direct: Vec<_> = (cat.amops_of(op))
            .filter(|a| a.amopmethod == crate::partition::BTREE_AM)
            .map(|a| (a.amopfamily, a.amopstrategy, a.amoprighttype))
            .collect();
        if !direct.is_empty() {
            return direct;
        }
        let neg = cat.oper(op).map_or(0, |o| o.oprnegate);
        (cat.amops_of(neg))
            .filter(|a| a.amopmethod == crate::partition::BTREE_AM && a.amopstrategy == BT_EQ)
            .map(|a| (a.amopfamily, NE, a.amoprighttype))
            .collect()
    };
    let holds = |s: i16, r: i32| match s {
        BT_LT => r < 0,
        BT_LE => r <= 0,
        BT_EQ => r == 0,
        BT_GE => r >= 0,
        BT_GT => r > 0,
        _ => r != 0,
    };
    let pf = fams(pop);
    for (fam, cs, ct) in fams(cop) {
        let Some(&(_, ps, pt)) = pf.iter().find(|f| f.0 == fam) else {
            continue;
        };
        let Some(cmp) = cat
            .amproc(fam, ct, pt, 1)
            .and_then(|f| cat.support(f.amproc))
        else {
            continue;
        };
        let Ok(r) = cmp.call(&[cv.clone(), pv.clone()]) else {
            return false;
        };
        let r = r.as_i32().signum();
        return match (cs, ps) {
            (BT_EQ, _) => !holds(ps, r),
            (_, BT_EQ) => !holds(cs, -r),
            (NE, _) | (_, NE) => false,
            (BT_LT | BT_LE, BT_GT | BT_GE) => r < 0 || (r == 0 && (cs == BT_LT || ps == BT_GT)),
            (BT_GT | BT_GE, BT_LT | BT_LE) => r > 0 || (r == 0 && (cs == BT_GT || ps == BT_LT)),
            _ => false,
        };
    }
    false
}

/// `relation_excluded_by_constraints` for member `child` of inheritance
/// parent `parent` (scanned as `rti`): the scan's quals contradict each
/// other or the child's CHECK and NOT NULL constraints.
pub(crate) fn excluded_by_constraints(
    cat: &CatalogSnapshot,
    parent: Oid,
    child: Oid,
    rti: usize,
    quals: &[Expr],
    partition: bool,
) -> Result<bool> {
    let immutable = |e: &Expr| {
        let mut ok = true;
        walk(e, &mut |x| {
            let f = match x {
                Expr::Func(f) => f.funcid,
                Expr::Op(o) => o.opfuncid,
                _ => 0,
            };
            if f != 0 && cat.proc(f).is_none_or(|p| p.provolatile != b'i') {
                ok = false;
            }
        });
        ok
    };
    let safe: Vec<Expr> = quals.iter().filter(|q| immutable(q)).cloned().collect();
    if refuted_by(cat, &safe, &safe) {
        return Ok(true);
    }
    let tmap = crate::plan::inherit::translation(cat, parent, child)?;
    let mut preds = Vec::new();
    for con in cat.constraints_of(child) {
        if con.contype != b'c' || !con.convalidated {
            continue;
        }
        let mut e = crate::nodes::read::string_to_node(con.conbin.as_deref().unwrap_or_default())?;
        // get_relation_constraints: eval_const_expressions knows the NOT
        // NULL columns (expr_is_nonnullable)
        fn notnull_tests(cat: &CatalogSnapshot, child: Oid, e: &mut Expr) {
            if let Expr::NullTest(n) = e
                && !n.argisrow
                && let Expr::Var(v) = &*n.arg
                && v.varattno > 0
                && cat
                    .attribute(child, v.varattno)
                    .is_some_and(|a| cat.att_not_null_valid(a))
            {
                *e = super::clauses::bool_const(Some(n.nulltesttype == NullTestType::IsNotNull));
                return;
            }
            e.children_mut()
                .into_iter()
                .for_each(|c| notnull_tests(cat, child, c));
        }
        // (after expanding its VIRTUAL columns)
        if let Some(virt) = crate::generated::virtual_columns(cat, child) {
            fn expand(e: &mut Expr, virt: &[(i16, Expr)]) {
                if let Expr::Var(v) = e
                    && let Some((_, g)) = virt.iter().find(|(a, _)| *a == v.varattno)
                {
                    *e = g.clone();
                    return;
                }
                e.children_mut().into_iter().for_each(|c| expand(c, virt));
            }
            expand(&mut e, &virt);
        }
        notnull_tests(cat, child, &mut e);
        let mut e = super::clauses::canonicalize(e);
        map_to_root(&mut e, &tmap, rti);
        if !immutable(&e) {
            continue;
        }
        match e {
            Expr::Bool(b) if b.boolop == BoolExprType::And => preds.extend(b.args),
            e => preds.push(e),
        }
    }
    // include_partition: a partition scanned directly
    if partition {
        for mut e in crate::partition::partition_qual(cat, child)? {
            map_to_root(&mut e, &tmap, rti);
            preds.push(e);
        }
    }
    let virt = crate::generated::virtual_columns(cat, child).unwrap_or_default();
    for a in cat.columns(child) {
        if cat.att_not_null_valid(a) && !a.attisdropped {
            let arg = match virt.iter().find(|(n, _)| *n == a.attnum) {
                Some((_, g)) => g.clone(),
                None => var(1, a.attnum, a.atttypid, a.atttypmod, a.attcollation),
            };
            let mut e = Expr::NullTest(NullTest {
                arg: Box::new(arg),
                nulltesttype: NullTestType::IsNotNull,
                argisrow: false,
                location: Loc(-1),
            });
            map_to_root(&mut e, &tmap, rti);
            preds.push(e);
        }
    }
    Ok(refuted_by(cat, &preds, quals))
}

/// `PruneStepResult`.
#[derive(Clone, Default)]
struct StepResult {
    offsets: BTreeSet<usize>,
    scan_null: bool,
    scan_default: bool,
}

/// `get_matching_partitions`: the surviving partitions' indexes.
fn matching_partitions(
    key: &PartKey,
    b: &Bounds,
    steps: &[Step],
    eval: &mut dyn FnMut(&Expr) -> Result<Option<Datum>>,
) -> Result<Vec<usize>> {
    let mut results: Vec<StepResult> = Vec::with_capacity(steps.len());
    for s in steps {
        let r = match s {
            Step::Op {
                strategy,
                exprs,
                cmpfns,
                nullkeys,
            } => base_step(key, b, *strategy, exprs, cmpfns, nullkeys, eval)?,
            Step::Combine { union, sources } => combine_step(b, *union, sources, &results),
        };
        results.push(r);
    }
    let fin = results.pop().unwrap();
    let mut out = BTreeSet::new();
    let has_default = b.default_index != -1;
    let mut scan_default = fin.scan_default;
    for &i in &fin.offsets {
        let p = b.indexes[i];
        if p < 0 {
            scan_default |= has_default;
            continue;
        }
        out.insert(p as usize);
    }
    if fin.scan_null {
        out.insert(b.null_index as usize);
    }
    if scan_default {
        out.insert(b.default_index as usize);
    }
    Ok(out.into_iter().collect())
}

/// `perform_pruning_base_step`.
#[allow(clippy::needless_range_loop)]
fn base_step(
    key: &PartKey,
    b: &Bounds,
    strategy: i16,
    exprs: &[Expr],
    cmpfns: &[Support],
    nullkeys: &BTreeSet<usize>,
    eval: &mut dyn FnMut(&Expr) -> Result<Option<Datum>>,
) -> Result<StepResult> {
    // The step's comparison functions in place of the key's.
    let mut k = key.clone();
    let mut values: Vec<Option<Datum>> = vec![None; key.cols.len()];
    let mut nvalues = 0;
    let mut next = exprs.iter().zip(cmpfns);
    for keyno in 0..key.cols.len() {
        if nullkeys.contains(&keyno) {
            continue;
        }
        if keyno > nvalues && key.strategy == b'r' {
            break;
        }
        if let Some((e, f)) = next.next() {
            let v = match e {
                Expr::Const(c) => c.value.clone(),
                e => eval(e)?,
            };
            let Some(v) = v else {
                return Ok(StepResult::default());
            };
            k.cols[keyno].sup = f.clone();
            values[keyno] = Some(v);
            nvalues += 1;
        }
    }
    Ok(match key.strategy {
        b'h' => hash_bounds(&k, b, &values, nvalues, nullkeys)?,
        b'l' => list_bounds(&k, b, strategy, values[0].as_ref(), nvalues, nullkeys)?,
        _ => {
            let v: Vec<Datum> = values.into_iter().take(nvalues).flatten().collect();
            range_bounds(&k, b, strategy, &v, nullkeys)?
        }
    })
}

/// `perform_pruning_combine_step`.
fn combine_step(b: &Bounds, union: bool, sources: &[usize], results: &[StepResult]) -> StepResult {
    if sources.is_empty() {
        return StepResult {
            offsets: (0..b.indexes.len()).collect(),
            scan_default: b.default_index != -1,
            scan_null: b.null_index != -1,
        };
    }
    let mut r = StepResult::default();
    for (n, &s) in sources.iter().enumerate() {
        let sr = &results[s];
        if union {
            r.offsets.extend(sr.offsets.iter().copied());
            r.scan_null |= sr.scan_null;
            r.scan_default |= sr.scan_default;
        } else if n == 0 {
            r = sr.clone();
        } else {
            r.offsets = r.offsets.intersection(&sr.offsets).copied().collect();
            r.scan_null &= sr.scan_null;
            r.scan_default &= sr.scan_default;
        }
    }
    r
}

/// `get_matching_hash_bounds`.
fn hash_bounds(
    key: &PartKey,
    b: &Bounds,
    values: &[Option<Datum>],
    nvalues: usize,
    nullkeys: &BTreeSet<usize>,
) -> Result<StepResult> {
    let mut r = StepResult::default();
    let n = b.indexes.len();
    if nvalues + nullkeys.len() == key.cols.len() {
        let h = crate::partition::hash_value(key, None, values)?;
        let off = (h % n as u64) as usize;
        if b.indexes[off] >= 0 {
            r.offsets.insert(off);
        }
    } else {
        r.offsets = (0..n).collect();
    }
    Ok(r)
}

/// `get_matching_list_bounds`.
fn list_bounds(
    key: &PartKey,
    b: &Bounds,
    strategy: i16,
    value: Option<&Datum>,
    nvalues: usize,
    nullkeys: &BTreeSet<usize>,
) -> Result<StepResult> {
    let mut r = StepResult::default();
    let has_default = b.default_index != -1;
    if !nullkeys.is_empty() {
        if b.null_index != -1 {
            r.scan_null = true;
        } else {
            r.scan_default = has_default;
        }
        return Ok(r);
    }
    let ndatums = b.datums.len();
    if ndatums == 0 {
        r.scan_default = has_default;
        return Ok(r);
    }
    let (mut minoff, mut maxoff) = (0usize, ndatums - 1);
    let Some(value) = value.filter(|_| nvalues > 0) else {
        r.offsets = (0..ndatums).collect();
        r.scan_default = has_default;
        return Ok(r);
    };
    let (off, is_equal) = crate::partition::list_bsearch(key, b, value)?;
    if strategy == INVALID {
        r.offsets = (0..ndatums).collect();
        if off >= 0 && is_equal {
            r.offsets.remove(&(off as usize));
        }
        r.scan_default = has_default;
        return Ok(r);
    }
    if strategy != BT_EQ {
        r.scan_default = has_default;
    }
    match strategy {
        BT_EQ => {
            if off >= 0 && is_equal {
                r.offsets.insert(off as usize);
            } else {
                r.scan_default = has_default;
            }
            return Ok(r);
        }
        BT_GE | BT_GT => {
            let inclusive = strategy == BT_GE;
            let mut off = off;
            if off >= 0 {
                if !is_equal || !inclusive {
                    off += 1;
                }
            } else {
                off = 0;
            }
            if off as usize > ndatums - 1 {
                return Ok(r);
            }
            minoff = off as usize;
        }
        _ => {
            let inclusive = strategy == BT_LE;
            let mut off = off;
            if off >= 0 && is_equal && !inclusive {
                off -= 1;
            }
            if off < 0 {
                return Ok(r);
            }
            maxoff = off as usize;
        }
    }
    r.offsets = (minoff..=maxoff).collect();
    Ok(r)
}

/// `get_matching_range_bounds`.
fn range_bounds(
    key: &PartKey,
    b: &Bounds,
    strategy: i16,
    values: &[Datum],
    nullkeys: &BTreeSet<usize>,
) -> Result<StepResult> {
    use crate::partition::{range_datum_bsearch, rbound_datum_cmp};
    let mut r = StepResult::default();
    let has_default = b.default_index != -1;
    let ndatums = b.datums.len();
    let partnatts = key.cols.len();
    let nvalues = values.len();
    if ndatums == 0 || !nullkeys.is_empty() {
        r.scan_default = has_default;
        return Ok(r);
    }
    let mut minoff: i32 = 0;
    let mut maxoff: i32 = ndatums as i32;
    if nvalues == 0 {
        r.scan_default = has_default;
        r.offsets = (0..=ndatums).collect();
        return Ok(r);
    }
    if nvalues < partnatts {
        r.scan_default = has_default;
    }
    let cmp_at = |off: i32| -> Result<i32> {
        let o = off as usize;
        rbound_datum_cmp(key, &b.datums[o], &b.kind[o], values)
    };
    let (off, is_equal) = range_datum_bsearch(key, b, values)?;
    match strategy {
        BT_EQ => {
            if off >= 0 && is_equal {
                if nvalues == partnatts {
                    r.offsets.insert(off as usize + 1);
                    return Ok(r);
                }
                let saved = off;
                let mut off = off;
                while off >= 1 && cmp_at(off - 1)? == 0 {
                    off -= 1;
                }
                if b.kind[off as usize][nvalues] == RANGE_MINVALUE {
                    off += 1;
                }
                minoff = off;
                off = saved;
                while off < ndatums as i32 - 1 && cmp_at(off + 1)? == 0 {
                    off += 1;
                }
                maxoff = if b.kind[off as usize][nvalues] == RANGE_MAXVALUE {
                    off
                } else {
                    off + 1
                };
                r.offsets = (minoff as usize..=maxoff as usize).collect();
            } else {
                r.offsets.insert((off + 1) as usize);
            }
            return Ok(r);
        }
        BT_GE | BT_GT => {
            let inclusive = strategy == BT_GE;
            if off < 0 {
                minoff = 0;
            } else if is_equal && nvalues < partnatts {
                let mut off = off;
                loop {
                    let next = if inclusive { off - 1 } else { off + 1 };
                    if next < 0 || next >= ndatums as i32 || cmp_at(next)? != 0 {
                        break;
                    }
                    off = next;
                }
                minoff = if inclusive { off } else { off + 1 };
            } else {
                minoff = off + 1;
            }
        }
        _ => {
            let inclusive = strategy == BT_LE;
            if off >= 0 {
                if is_equal && nvalues < partnatts {
                    let mut off = off;
                    loop {
                        let next = if inclusive { off + 1 } else { off - 1 };
                        if next < 0 || next >= ndatums as i32 || cmp_at(next)? != 0 {
                            break;
                        }
                        off = next;
                    }
                    maxoff = if inclusive { off + 1 } else { off };
                } else if !is_equal || inclusive {
                    maxoff = off + 1;
                } else {
                    maxoff = off;
                }
            } else {
                maxoff = off + 1;
            }
        }
    }
    if nvalues == 1 {
        if (minoff as usize) < ndatums
            && b.indexes[minoff as usize] < 0
            && b.kind[minoff as usize][0] == RANGE_MINVALUE
        {
            minoff += 1;
        }
        if maxoff >= 1
            && b.indexes[maxoff as usize] < 0
            && b.kind[maxoff as usize - 1][0] == RANGE_MAXVALUE
        {
            maxoff -= 1;
        }
    }
    if minoff <= maxoff {
        r.offsets = (minoff as usize..=maxoff as usize).collect();
    }
    Ok(r)
}
