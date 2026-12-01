//! The cost model: src/backend/optimizer/path/costsize.c's formulas,
//! the size estimates of plancat.c/tableam.c and the no-statistics
//! selectivities of clausesel.c/selfuncs.c. Without ANALYZE (P2-9) every
//! estimate is the one stock makes for a never-analyzed table.
//!
//! ponytail: only EXPLAIN reads these so far; the planner still picks one
//! fixed plan shape. Range-pair selectivity (`addRangeClause`), extended
//! statistics, support-function row counts and spill costs of sorts that
//! exceed `work_mem` beyond the run count are not modeled.

use crate::nodes::*;
use catalog::CatalogSnapshot;
use parser::ast::{BoolExprType, NullTestType};
use storage::Oid;
use types::typoid;

/// `DEFAULT_EQ_SEL` and friends (selfuncs.h).
pub const DEFAULT_EQ_SEL: f64 = 0.005;
pub const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;
pub const DEFAULT_MATCH_SEL: f64 = 0.005;
pub const DEFAULT_UNK_SEL: f64 = 0.005;
pub const DEFAULT_NUM_DISTINCT: f64 = 200.0;

/// The cost GUCs (`seq_page_cost`, ...).
#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    /// `work_mem` in kB.
    pub work_mem: f64,
}

impl Params {
    pub fn from_guc(g: &guc::Guc) -> Params {
        Params {
            seq_page_cost: g.real("seq_page_cost"),
            random_page_cost: g.real("random_page_cost"),
            cpu_tuple_cost: g.real("cpu_tuple_cost"),
            cpu_operator_cost: g.real("cpu_operator_cost"),
            work_mem: g.int("work_mem") as f64,
        }
    }
}

/// `QualCost`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QualCost {
    pub startup: f64,
    pub per_tuple: f64,
}

/// A node's estimates (`Plan` cost fields).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Est {
    pub startup: f64,
    pub total: f64,
    pub rows: f64,
    pub width: i32,
}

/// `clamp_row_est`.
pub fn clamp_row_est(n: f64) -> f64 {
    if n.is_nan() || n > 1e100 {
        1e100
    } else if n <= 1.0 {
        1.0
    } else {
        n.round_ties_even()
    }
}

/// `type_maximum_size` for the types with a length modifier (UTF8).
fn type_maximum_size(t: Oid, typmod: i32) -> i32 {
    match t {
        typoid::BPCHAR | typoid::VARCHAR if typmod > 4 => (typmod - 4) * 4 + 4,
        // numeric_maximum_size
        1700 if typmod >= 4 => {
            let precision = ((typmod - 4) >> 16) & 0xffff;
            let ndigits = (precision + 3) / 4 + 1;
            ndigits * 2 + 8
        }
        _ => -1,
    }
}

/// `get_typavgwidth` (lsyscache.c).
pub fn typavgwidth(cat: &CatalogSnapshot, t: Oid, typmod: i32) -> i32 {
    let typlen = cat.typ(t).map_or(-1, |t| t.typlen);
    if typlen > 0 {
        return typlen as i32;
    }
    let max = type_maximum_size(t, typmod);
    if max > 0 {
        return if t == typoid::BPCHAR || max <= 32 {
            max
        } else if max < 1000 {
            32 + (max - 32) / 2
        } else {
            32 + (1000 - 32) / 2
        };
    }
    32
}

/// The width of one value of `e` (`get_typavgwidth` of its type; a table
/// column's `get_attavgwidth` has no statistics to use yet).
pub fn expr_width(cat: &CatalogSnapshot, e: &Expr) -> i32 {
    typavgwidth(cat, e.typ(), e.typmod())
}

/// `table_block_relation_estimate_size`: pages and tuples of a table from
/// its current length `curpages` and `pg_class` (relpages, reltuples).
pub fn rel_size(cat: &CatalogSnapshot, relid: Oid, curpages: u32) -> (f64, f64) {
    let (relpages, reltuples, hassub) = cat.rel(relid).map_or((0, -1.0, false), |r| {
        (r.relpages, r.reltuples as f64, r.relhassubclass)
    });
    let mut cur = curpages as f64;
    if cur < 10.0 && reltuples < 0.0 && !hassub {
        cur = 10.0;
    }
    if cur == 0.0 {
        return (0.0, 0.0);
    }
    let density = if reltuples >= 0.0 && relpages > 0 {
        reltuples / relpages as f64
    } else {
        // get_rel_data_width + MAXALIGN(SizeofHeapTupleHeader) + ItemIdData
        let width: i32 = cat
            .columns(relid)
            .iter()
            .filter(|a| a.attnum > 0 && !a.attisdropped)
            .map(|a| typavgwidth(cat, a.atttypid, a.atttypmod))
            .sum::<i32>()
            + 28;
        clamp_row_est(((storage::BLCKSZ as i32 - 24) / width) as f64)
    };
    (cur, (density * cur).round_ties_even())
}

/// `relation_byte_size`.
fn relation_byte_size(tuples: f64, width: i32) -> f64 {
    tuples * (((width + 7) & !7) as f64 + 24.0)
}

impl Params {
    /// `add_function_cost`: `procost` operator costs per call.
    pub fn function_cost(&self, cat: &CatalogSnapshot, f: Oid) -> f64 {
        cat.proc(f).map_or(1.0, |p| p.procost as f64) * self.cpu_operator_cost
    }

    /// `cost_qual_eval_walker` over `e`, added to `c`. SubPlans count as
    /// `subplan(sp)` says (their startup and per-call cost).
    pub fn expr_cost<'e>(
        &self,
        cat: &CatalogSnapshot,
        e: &'e Expr,
        c: &mut QualCost,
        subplan: &dyn Fn(&'e SubPlan) -> QualCost,
    ) {
        match e {
            Expr::Func(f) => c.per_tuple += self.function_cost(cat, f.funcid),
            Expr::Op(o) => c.per_tuple += self.function_cost(cat, o.opfuncid),
            Expr::ScalarArrayOp(s) => {
                let n = match &s.args[1] {
                    Expr::Array(a) => a.elements.len() as f64,
                    _ => 10.0,
                };
                c.per_tuple += self.function_cost(cat, s.opfuncid) * n * 0.5;
            }
            Expr::Aggref(_) | Expr::WindowFunc(_) => return,
            Expr::CoerceViaIO(io) => {
                let tin = cat.typ(io.resulttype).map_or(0, |t| t.typinput);
                let tout = cat.typ(io.arg.typ()).map_or(0, |t| t.typoutput);
                c.per_tuple += self.function_cost(cat, tin) + self.function_cost(cat, tout);
            }
            Expr::MinMax(_)
            | Expr::SqlValueFunction(_)
            | Expr::CoerceToDomain(_)
            | Expr::NextValue(_) => c.per_tuple += self.cpu_operator_cost,
            Expr::SubPlan(sp) => {
                let s = subplan(sp);
                c.startup += s.startup;
                c.per_tuple += s.per_tuple;
                return;
            }
            _ => {}
        }
        for ch in e.children() {
            self.expr_cost(cat, ch, c, subplan);
        }
    }

    /// `cost_qual_eval` over a list.
    pub fn qual_cost<'e>(
        &self,
        cat: &CatalogSnapshot,
        es: impl IntoIterator<Item = &'e Expr>,
        subplan: &dyn Fn(&'e SubPlan) -> QualCost,
    ) -> QualCost {
        let mut c = QualCost::default();
        for e in es {
            self.expr_cost(cat, e, &mut c, subplan);
        }
        c
    }

    /// `cost_tuplesort` plus the input cost (`cost_sort`).
    pub fn sort(&self, input: Est, limit: Option<f64>) -> Est {
        let tuples = input.rows.max(2.0);
        let comparison = 2.0 * self.cpu_operator_cost;
        let input_bytes = relation_byte_size(tuples, input.width);
        let (out_tuples, out_bytes) = match limit {
            Some(l) if l > 0.0 && l < tuples => (l, relation_byte_size(l, input.width)),
            _ => (tuples, input_bytes),
        };
        let mem = self.work_mem * 1024.0;
        let startup = if out_bytes > mem {
            let npages = (input_bytes / storage::BLCKSZ as f64).ceil();
            let nruns = input_bytes / mem;
            // tuplesort_merge_order
            let order = (mem / (storage::BLCKSZ as f64 * 33.0))
                .floor()
                .clamp(6.0, 500.0);
            let log_runs = if nruns > order {
                (nruns.ln() / order.ln()).ceil()
            } else {
                1.0
            };
            comparison * tuples * tuples.log2()
                + 2.0
                    * npages
                    * log_runs
                    * (self.seq_page_cost * 0.75 + self.random_page_cost * 0.25)
        } else if tuples > 2.0 * out_tuples || input_bytes > mem {
            comparison * tuples * (2.0 * out_tuples).log2()
        } else {
            comparison * tuples * tuples.log2()
        };
        let startup = startup + input.total;
        Est {
            startup,
            total: startup + self.cpu_operator_cost * tuples,
            rows: input.rows,
            width: input.width,
        }
    }

    /// `cost_rescan`: (startup, total) of running `p` again.
    pub fn rescan(&self, p: &Plan, e: Est) -> (f64, f64) {
        match p {
            Plan::FunctionScan { .. } => (0.0, e.total - e.startup),
            Plan::CteScan { .. } | Plan::WorkTableScan { .. } => {
                (0.0, self.cpu_tuple_cost * e.rows)
            }
            Plan::Sort { .. } => (0.0, self.cpu_operator_cost * e.rows),
            _ => (e.startup, e.total),
        }
    }

    /// `initial_cost_nestloop` + `final_cost_nestloop` (no semi/anti or
    /// unique-inner shortcuts): `rows` is the join's estimate and `qc`
    /// its join quals' cost.
    pub fn nestloop(
        &self,
        outer: Est,
        inner: Est,
        rescan: (f64, f64),
        rows: f64,
        qc: QualCost,
    ) -> Est {
        let orows = outer.rows.max(1.0);
        let mut run = outer.total - outer.startup;
        if orows > 1.0 {
            run += (orows - 1.0) * rescan.0;
        }
        run += inner.total - inner.startup;
        if orows > 1.0 {
            run += (orows - 1.0) * (rescan.1 - rescan.0);
        }
        let startup = outer.startup + inner.startup + qc.startup;
        run += (self.cpu_tuple_cost + qc.per_tuple) * orows * inner.rows.max(1.0);
        Est {
            startup,
            total: startup + run,
            rows,
            width: outer.width + inner.width,
        }
    }

    /// `adjust_limit_rows_costs`: `offset`/`count` are the constant values
    /// (`Some(None)`: not a constant, estimated as 10%).
    pub fn limit(
        &self,
        mut e: Est,
        offset: Option<Option<f64>>,
        count: Option<Option<f64>>,
    ) -> Est {
        let input_rows = e.rows;
        if let Some(o) = offset {
            let mut off = o.unwrap_or_else(|| clamp_row_est(input_rows * 0.10));
            if off > e.rows {
                off = e.rows;
            }
            if e.rows > 0.0 {
                e.startup += (e.total - e.startup) * off / e.rows;
            }
            e.rows = (e.rows - off).max(1.0);
        }
        if let Some(c) = count {
            let mut cnt = c.unwrap_or_else(|| clamp_row_est(input_rows * 0.10));
            if cnt > e.rows {
                cnt = e.rows;
            }
            if input_rows > 0.0 {
                e.total = e.startup + (e.total - e.startup) * cnt / input_rows;
            }
            e.rows = cnt.max(1.0);
        }
        e
    }
}

/// What selectivity estimation knows of a column: its relation's tuple
/// count (`None`: not a plain table column).
pub type ColInfo<'a> = &'a dyn Fn(&Var) -> Option<f64>;

/// `get_variable_numdistinct` without statistics.
pub fn numdistinct(v: &Var, tuples: Option<f64>) -> f64 {
    if v.vartype == typoid::BOOL {
        return 2.0;
    }
    match tuples {
        Some(t) if t < DEFAULT_NUM_DISTINCT => clamp_row_est(t),
        _ => DEFAULT_NUM_DISTINCT,
    }
}

fn strip(e: &Expr) -> &Expr {
    match e {
        Expr::Relabel(r) => strip(&r.arg),
        _ => e,
    }
}

/// `clause_selectivity` with no statistics.
pub fn clause_selectivity(cat: &CatalogSnapshot, e: &Expr, col: ColInfo) -> f64 {
    match e {
        Expr::Const(c) => match &c.value {
            None => 0.0,
            Some(d) if c.consttype == typoid::BOOL => d.as_bool() as u8 as f64,
            Some(_) => 1.0,
        },
        Expr::Var(v) if v.vartype == typoid::BOOL => 0.5,
        Expr::Bool(b) => match b.boolop {
            BoolExprType::And => clauselist_selectivity(cat, &b.args, col),
            BoolExprType::Or => b.args.iter().fold(0.0, |s1, a| {
                let s2 = clause_selectivity(cat, a, col);
                s1 + s2 - s1 * s2
            }),
            BoolExprType::Not => 1.0 - clause_selectivity(cat, &b.args[0], col),
        },
        Expr::NullTest(n) => match n.nulltesttype {
            NullTestType::IsNull => DEFAULT_UNK_SEL,
            NullTestType::IsNotNull => 1.0 - DEFAULT_UNK_SEL,
        },
        Expr::Op(o) if o.kind == OpKind::Op => op_selectivity(cat, o.opno, &o.args, col),
        Expr::Op(o) if o.kind == OpKind::Distinct => {
            1.0 - op_selectivity(cat, o.opno, &o.args, col)
        }
        Expr::ScalarArrayOp(s) => {
            // scalararraysel: per element, combined as OR (ANY) or AND (ALL)
            let s1 = op_selectivity(cat, s.opno, &s.args[..1], col);
            let n = match &s.args[1] {
                Expr::Array(a) => a.elements.len(),
                _ => 10,
            };
            if s.use_or {
                (0..n).fold(0.0, |acc, _| acc + s1 - acc * s1)
            } else {
                s1.powi(n as i32)
            }
        }
        Expr::BooleanTest(_) => DEFAULT_UNK_SEL.max(0.5),
        _ => 0.3333333333333333,
    }
}

/// `clauselist_selectivity`: the product.
pub fn clauselist_selectivity(cat: &CatalogSnapshot, es: &[Expr], col: ColInfo) -> f64 {
    es.iter().map(|e| clause_selectivity(cat, e, col)).product()
}

/// An operator clause by its `oprrest` estimator's no-statistics answer.
fn op_selectivity(cat: &CatalogSnapshot, opno: Oid, args: &[Expr], col: ColInfo) -> f64 {
    let rest = cat
        .oper(opno)
        .and_then(|o| cat.proc(o.oprrest))
        .map_or("", |p| p.proname.as_str());
    let eq = || {
        // var_eq_const / eqjoinsel: 1 / ndistinct of the column(s)
        let vars: Vec<&Var> = args
            .iter()
            .filter_map(|a| match strip(a) {
                Expr::Var(v) => Some(v),
                _ => None,
            })
            .collect();
        match vars.as_slice() {
            [] => DEFAULT_EQ_SEL,
            vs => {
                let nd = vs
                    .iter()
                    .map(|v| numdistinct(v, col(v)))
                    .fold(0.0, f64::max);
                1.0 / nd
            }
        }
    };
    match rest {
        "eqsel" => eq(),
        "neqsel" => 1.0 - eq(),
        "scalarltsel" | "scalarlesel" | "scalargtsel" | "scalargesel" => DEFAULT_INEQ_SEL,
        "likesel" | "iclikesel" | "regexeqsel" | "icregexeqsel" | "prefixsel" => DEFAULT_MATCH_SEL,
        "nlikesel" | "icnlikesel" | "regexnesel" | "icregexnesel" => 1.0 - DEFAULT_MATCH_SEL,
        "matchingsel" => 0.010,
        "areasel" | "contsel" => 0.001,
        "positionsel" => 0.1,
        _ => 0.5,
    }
}

/// A column's relation: (key, tuples, rows after its restrictions).
pub type RelInfo<'a> = &'a dyn Fn(&Var) -> Option<(usize, f64, f64)>;

/// `estimate_num_groups` without statistics: the Vars of the grouping
/// expressions, per relation (`rel` gives its tuples and rows), each
/// `DEFAULT_NUM_DISTINCT` or the relation's size, clamped to the input.
pub fn num_groups(exprs: &[&Expr], input_rows: f64, rel: RelInfo) -> f64 {
    let mut vars: Vec<&Var> = Vec::new();
    for e in exprs {
        for v in e.vars() {
            if !vars
                .iter()
                .any(|x| x.varno == v.varno && x.varattno == v.varattno)
            {
                vars.push(v);
            }
        }
    }
    if vars.is_empty() {
        return 1.0;
    }
    // group by relation: (key, tuples, rows, product, count)
    let mut rels: Vec<(Option<usize>, f64, f64, f64, usize)> = Vec::new();
    for v in vars {
        let info = rel(v);
        let nd = numdistinct(v, info.map(|i| i.1));
        let key = info.map(|i| i.0);
        match rels.iter_mut().find(|r| r.0.is_some() && r.0 == key) {
            Some(r) => {
                r.3 *= nd;
                r.4 += 1;
            }
            None => rels.push((
                key,
                info.map_or(0.0, |i| i.1),
                info.map_or(0.0, |i| i.2),
                nd,
                1,
            )),
        }
    }
    let mut n = 1.0;
    for (key, tuples, rows, mut d, cnt) in rels {
        if key.is_some() && tuples > 0.0 {
            let clamp = if cnt > 1 {
                (tuples / 10.0).max(d.min(tuples))
            } else {
                tuples
            };
            d = d.min(clamp);
            if rows < tuples {
                d *= 1.0 - ((tuples - rows) / tuples).powf(tuples / d);
            }
            d = clamp_row_est(d);
        }
        n *= d;
    }
    n.ceil().min(input_rows).max(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Stock's estimates for `t(a int, b text)`, never analyzed (1270 rows).
    #[test]
    fn sort_and_limit_match_stock() {
        let p = Params {
            seq_page_cost: 1.0,
            random_page_cost: 4.0,
            cpu_tuple_cost: 0.01,
            cpu_operator_cost: 0.0025,
            work_mem: 4096.0,
        };
        let scan = Est {
            startup: 0.0,
            total: 22.70,
            rows: 1270.0,
            width: 36,
        };
        let f = |e: Est| format!("{:.2}..{:.2} rows={:.0}", e.startup, e.total, e.rows);
        assert_eq!(f(p.sort(scan, None)), "88.17..91.35 rows=1270");
        let top3 = p.sort(scan, Some(3.0));
        assert_eq!(f(top3), "39.11..42.29 rows=1270");
        assert_eq!(
            f(p.limit(top3, None, Some(Some(3.0)))),
            "39.11..39.12 rows=3"
        );
        assert_eq!(clamp_row_est(1270.0 * DEFAULT_EQ_SEL), 6.0);
    }
}
