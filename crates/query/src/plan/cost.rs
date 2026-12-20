//! The cost model: src/backend/optimizer/path/costsize.c's formulas,
//! the size estimates of plancat.c/tableam.c and the no-statistics
//! selectivities of clausesel.c/selfuncs.c. Without ANALYZE (P2-9) every
//! estimate is the one stock makes for a never-analyzed table.
//!
//! ponytail: the planner uses these only to choose table scans (see
//! `indxpath`) and joins (`joinpath`); EXPLAIN costs the rest. Extended statistics,
//! support-function row counts and spill costs of sorts that exceed
//! `work_mem` beyond the run count are not modeled.

use super::support::Rest;
use crate::nodes::*;
use catalog::CatalogSnapshot;
use parser::ast::{BoolExprType, NullTestType};
use storage::Oid;
use types::{Datum, typoid};

/// `DEFAULT_EQ_SEL` and friends (selfuncs.h).
pub const DEFAULT_EQ_SEL: f64 = 0.005;
pub const DEFAULT_INEQ_SEL: f64 = 0.3333333333333333;
pub const DEFAULT_MATCH_SEL: f64 = 0.005;
pub const DEFAULT_UNK_SEL: f64 = 0.005;
pub const DEFAULT_NUM_DISTINCT: f64 = 200.0;
pub const DEFAULT_RANGE_INEQ_SEL: f64 = 0.005;

/// The cost GUCs (`seq_page_cost`, ...).
#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub seq_page_cost: f64,
    pub random_page_cost: f64,
    pub cpu_tuple_cost: f64,
    pub cpu_operator_cost: f64,
    pub cpu_index_tuple_cost: f64,
    /// `work_mem` in kB.
    pub work_mem: f64,
    /// `effective_cache_size` in pages.
    pub effective_cache_size: f64,
    pub hash_mem_multiplier: f64,
    pub parallel_setup_cost: f64,
    pub parallel_tuple_cost: f64,
    pub parallel_leader_participation: bool,
}

impl Default for Params {
    /// The settings' defaults.
    fn default() -> Params {
        Params {
            seq_page_cost: 1.0,
            random_page_cost: 4.0,
            cpu_tuple_cost: 0.01,
            cpu_operator_cost: 0.0025,
            cpu_index_tuple_cost: 0.005,
            work_mem: 4096.0,
            effective_cache_size: 524288.0,
            hash_mem_multiplier: 2.0,
            parallel_setup_cost: 1000.0,
            parallel_tuple_cost: 0.1,
            parallel_leader_participation: true,
        }
    }
}

impl Params {
    pub fn from_guc(g: &guc::Guc) -> Params {
        g.memo(Self::read_guc)
    }

    fn read_guc(g: &guc::Guc) -> Params {
        Params {
            seq_page_cost: g.real("seq_page_cost"),
            random_page_cost: g.real("random_page_cost"),
            cpu_tuple_cost: g.real("cpu_tuple_cost"),
            cpu_operator_cost: g.real("cpu_operator_cost"),
            cpu_index_tuple_cost: g.real("cpu_index_tuple_cost"),
            work_mem: g.int("work_mem") as f64,
            effective_cache_size: g.int("effective_cache_size") as f64,
            hash_mem_multiplier: g.real("hash_mem_multiplier"),
            parallel_setup_cost: g.real("parallel_setup_cost"),
            parallel_tuple_cost: g.real("parallel_tuple_cost"),
            parallel_leader_participation: g.bool("parallel_leader_participation"),
        }
    }

    /// costsize.c `get_parallel_divisor`: the share of a partial path's
    /// work one process does, for `workers` workers.
    pub fn parallel_divisor(&self, workers: u32) -> f64 {
        let mut d = workers as f64;
        if self.parallel_leader_participation {
            let leader = 1.0 - 0.3 * workers as f64;
            if leader > 0.0 {
                d += leader;
            }
        }
        d
    }

    /// The rows of a Gather Merge over a sorted partial path of `rows`
    /// with `workers`, of a relation of `rel_rows`: create_ordered_paths'
    /// (`compute_gather_rows`) beats generate_useful_gather_paths' (the
    /// relation's) when fewer.
    pub fn sorted_gather_rows(&self, rows: f64, workers: u32, rel_rows: f64) -> f64 {
        rel_rows.min(clamp_row_est(rows * self.parallel_divisor(workers)))
    }

    /// costsize.c `cost_gather` over a partial path's estimate; `rows`:
    /// the relation's (else `compute_gather_rows`, generate_gather_paths'
    /// `override_rows`).
    pub fn gather(&self, sub: Est, workers: u32, rows: Option<f64>) -> Est {
        let rows = rows.unwrap_or_else(|| clamp_row_est(sub.rows * self.parallel_divisor(workers)));
        Est {
            startup: sub.startup + self.parallel_setup_cost,
            total: sub.total + self.parallel_setup_cost + self.parallel_tuple_cost * rows,
            rows,
            width: sub.width,
        }
    }

    /// costsize.c `cost_gather_merge` (its input already sorted); `rows`
    /// as for [`Params::gather`].
    pub fn gather_merge(&self, sub: Est, workers: u32, rows: Option<f64>) -> Est {
        let rows = rows.unwrap_or_else(|| clamp_row_est(sub.rows * self.parallel_divisor(workers)));
        let n = workers as f64 + 1.0;
        let logn = n.log2();
        let cmp = 2.0 * self.cpu_operator_cost;
        let startup = cmp * n * logn + self.parallel_setup_cost;
        let run = rows * cmp * logn
            + self.cpu_operator_cost * rows
            + self.parallel_tuple_cost * rows * 1.05;
        Est {
            startup: sub.startup + startup,
            total: sub.total + startup + run,
            rows,
            width: sub.width,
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

/// `get_attavgwidth` (pg_statistic's `stawidth`), else `get_typavgwidth`.
pub fn attavgwidth(cat: &CatalogSnapshot, relid: Oid, attno: i16, t: Oid, typmod: i32) -> i32 {
    match cat
        .statistic(relid, attno, false)
        .and_then(|s| s[4].as_ref())
    {
        Some(w) if w.as_i32() > 0 => w.as_i32(),
        _ => typavgwidth(cat, t, typmod),
    }
}

/// The width of one value of `e` (`get_typavgwidth` of its type).
pub fn expr_width(cat: &CatalogSnapshot, e: &Expr) -> i32 {
    typavgwidth(cat, e.typ(), e.typmod())
}

/// `table_block_relation_estimate_size`: pages and tuples of a table from
/// its current length `curpages` and `pg_class` (relpages, reltuples).
pub fn rel_size(cat: &CatalogSnapshot, relid: Oid, curpages: u32) -> (f64, f64) {
    let (relpages, reltuples, hassub, fillfactor) =
        cat.rel(relid).map_or((0, -1.0, false, 100), |r| {
            // RelationGetFillFactor (HEAP_DEFAULT_FILLFACTOR)
            let ff = (r.reloptions.iter().flatten())
                .find_map(|o| o.strip_prefix("fillfactor=")?.parse().ok())
                .unwrap_or(100);
            (r.relpages, r.reltuples as f64, r.relhassubclass, ff)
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
        // matches src/backend/access/table/tableam.c
        // table_block_relation_estimate_size (integer division)
        clamp_row_est(((storage::BLCKSZ as i32 - 24) * fillfactor / 100 / width) as f64)
    };
    (cur, (density * cur).round_ties_even())
}

/// nodeAgg.c `hash_agg_entry_size`: a hash aggregation table entry's
/// bytes for `ntrans` transition states, input rows of `width` and
/// `trans_space` bytes of by-reference transition values.
pub fn hash_agg_entry_size(ntrans: usize, width: i32, trans_space: usize) -> usize {
    let maxalign = |n: usize| (n + 7) & !7;
    // MAXALIGN(SizeofMinimalTupleHeader) + width, MAXALIGNed
    let tuple = maxalign(16 + width.max(0) as usize);
    // sizeof(AggStatePerGroupData)
    let pergroup = ntrans * 16;
    // CHUNKHDRSZ + the power-of-two AllocSet chunk
    let trans = if trans_space > 0 {
        8 + trans_space.next_power_of_two()
    } else {
        0
    };
    // sizeof(TupleHashEntryData)
    16 + tuple + pergroup + trans
}

/// `relation_byte_size`.
pub(crate) fn relation_byte_size(tuples: f64, width: i32) -> f64 {
    tuples * (((width + 7) & !7) as f64 + 24.0)
}

impl Params {
    /// `add_function_cost`: `procost` operator costs per call.
    pub fn function_cost(&self, cat: &CatalogSnapshot, f: Oid) -> f64 {
        cat.proc(f).map_or(1.0, |p| p.procost as f64) * self.cpu_operator_cost
    }

    /// `add_function_cost` of a call of `f` with `args`: the support
    /// function's `SupportRequestCost` (startup, per call), else
    /// [`Self::function_cost`] per call.
    pub fn call_cost(&self, cat: &CatalogSnapshot, f: Oid, args: &[Expr], coll: Oid) -> QualCost {
        let per_call = || QualCost {
            startup: 0.0,
            per_tuple: self.function_cost(cat, f),
        };
        let Some(s) = super::support::ext_support(cat, f) else {
            return per_call();
        };
        let col = &super::support::no_col;
        let ask = |cx: &dyn ext::Cx, c: &ext::planner::Call| s.cost(cx, c);
        match super::support::with_call(cat, f, args, coll, col, self.cpu_operator_cost, ask) {
            Some((startup, per_tuple)) => QualCost { startup, per_tuple },
            None => per_call(),
        }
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
            Expr::Func(f) => {
                let fc = self.call_cost(cat, f.funcid, &f.args, f.inputcollid);
                c.startup += fc.startup;
                c.per_tuple += fc.per_tuple;
            }
            Expr::Op(o) => {
                let fc = self.call_cost(cat, o.opfuncid, &o.args, o.inputcollid);
                c.startup += fc.startup;
                c.per_tuple += fc.per_tuple;
            }
            // matches costsize.c cost_qual_eval_walker: assume all the
            // columns are checked
            Expr::RowCompare(r) => {
                for op in &r.opnos {
                    let f = cat.oper(*op).map_or(0, |o| o.oprcode);
                    c.per_tuple += self.function_cost(cat, f);
                }
            }
            Expr::ScalarArrayOp(s) => {
                let n = estimate_array_length(&s.args[1]);
                c.per_tuple += self.function_cost(cat, s.opfuncid) * n * 0.5;
            }
            Expr::Aggref(_) | Expr::WindowFunc(_) => return,
            // GROUPING(), or the Agg output column computing one: cost 1.
            Expr::GroupingFunc(_) => {
                c.per_tuple += self.cpu_operator_cost;
                return;
            }
            Expr::Var(v) if v.varno == crate::nodes::AGG_VARNO && v.varattno < 0 => {
                c.per_tuple += self.cpu_operator_cost
            }
            Expr::CoerceViaIO(io) => {
                let tin = cat.typ(io.resulttype).map_or(0, |t| t.typinput);
                let tout = cat.typ(io.arg.typ()).map_or(0, |t| t.typoutput);
                c.per_tuple += self.function_cost(cat, tin) + self.function_cost(cat, tout);
            }
            Expr::MinMax(_)
            | Expr::SqlValueFunction(_)
            | Expr::XmlExpr(_)
            | Expr::JsonExpr(_)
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
        self.sort_cmp(input, limit, 0.0)
    }

    /// [`Params::sort`] with `comparison` added to each comparison's cost
    /// (`cost_sort`'s `comparison_cost`).
    pub fn sort_cmp(&self, input: Est, limit: Option<f64>, comparison: f64) -> Est {
        let (startup, run) = self.tuplesort(input.rows, input.width, limit, comparison);
        let startup = startup + input.total;
        Est {
            startup,
            total: startup + run,
            rows: input.rows,
            width: input.width,
        }
    }

    /// `cost_incremental_sort` over input sorted on keys with `groups`
    /// distinct values (`None`: unknown, `DEFAULT_NUM_DISTINCT`).
    pub fn incremental_sort(&self, input: Est, groups: Option<f64>, limit: Option<f64>) -> Est {
        let input_tuples = input.rows.max(2.0);
        let input_groups = groups.unwrap_or(input_tuples.min(200.0));
        let input_run = input.total - input.startup;
        let group_tuples = input_tuples / input_groups;
        let group_input_run = input_run / input_groups;
        let (gs, gr) = self.tuplesort(group_tuples, input.width, limit, 0.0);
        let startup = gs + input.startup + group_input_run;
        let mut run =
            gr + (gr + gs) * (input_groups - 1.0) + group_input_run * (input_groups - 1.0);
        // group detection: one extra copy and comparison per row
        // (comparison_cost 0.0, as create_incremental_sort_path passes it)
        run += self.cpu_tuple_cost * input_tuples;
        // tuplesort_reset per group
        run += 2.0 * self.cpu_tuple_cost * input_groups;
        Est {
            startup,
            total: startup + run,
            rows: input_tuples,
            width: input.width,
        }
    }

    /// `cost_tuplesort`: (startup, run) costs of sorting `rows`.
    fn tuplesort(&self, rows: f64, width: i32, limit: Option<f64>, cmp: f64) -> (f64, f64) {
        let tuples = rows.max(2.0);
        let comparison = cmp + 2.0 * self.cpu_operator_cost;
        let input_bytes = relation_byte_size(tuples, width);
        let (out_tuples, out_bytes) = match limit {
            Some(l) if l > 0.0 && l < tuples => (l, relation_byte_size(l, width)),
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
        (startup, self.cpu_operator_cost * tuples)
    }

    /// `cost_rescan`: (startup, total) of running `p` again.
    ///
    /// ponytail: a hash join is taken to have one batch (true unless its
    /// inner side exceeds `hash_mem`); the planner knows better
    /// ([`Params::rescan_of`]).
    pub fn rescan(&self, p: &Plan, e: Est) -> (f64, f64) {
        let kind = match p {
            Plan::FunctionScan { .. } => Rescan::Function,
            Plan::CteScan { .. } | Plan::WorkTableScan { .. } => Rescan::Tuplestore,
            Plan::Sort { presorted: 0, .. } | Plan::Material { .. } => Rescan::Materialized,
            Plan::Memoize {
                ndistinct,
                entries,
                hit_ratio,
                ..
            } => return self.memoize_rescan(e, *ndistinct, *entries, *hit_ratio),
            Plan::HashJoin { .. } => Rescan::HashJoin { one_batch: true },
            // ponytail: a merge join over a Material or Sort rescans
            // cheaply in stock (ExecReScanMergeJoin); costed as plain here,
            // as cost_rescan does.
            _ => Rescan::Plain,
        };
        self.rescan_of(kind, e)
    }

    /// `cost_rescan` by path type.
    pub fn rescan_of(&self, kind: Rescan, e: Est) -> (f64, f64) {
        let spill = || {
            let nbytes = relation_byte_size(e.rows, e.width);
            if nbytes > self.work_mem * 1024.0 {
                self.seq_page_cost * (nbytes / storage::BLCKSZ as f64).ceil()
            } else {
                0.0
            }
        };
        match kind {
            Rescan::Function => (0.0, e.total - e.startup),
            Rescan::HashJoin { one_batch: true } => (0.0, e.total - e.startup),
            Rescan::Tuplestore => (0.0, self.cpu_tuple_cost * e.rows + spill()),
            Rescan::Materialized => (0.0, self.cpu_operator_cost * e.rows + spill()),
            Rescan::HashJoin { .. } | Rescan::Plain => (e.startup, e.total),
        }
    }

    /// `cost_material` over `input`.
    /// `cost_memoize_rescan`'s estimates for a Memoize over `e` (its own
    /// estimate: the input's plus `cpu_tuple_cost`), `calls` lookups of
    /// `ndistinct` keys `key_width` wide: `est_entries` and `est_hit_ratio`.
    pub fn memoize_estimates(
        &self,
        e: Est,
        calls: f64,
        ndistinct: f64,
        key_width: i32,
    ) -> (u32, f64) {
        let tuples = e.rows;
        // ExecEstimateCacheEntryOverheadBytes: MemoizeEntry + MemoizeKey
        // + a MemoizeTuple per tuple
        let entry_bytes =
            relation_byte_size(tuples, e.width) + 48.0 + 16.0 * tuples + key_width as f64;
        let cache_entries = (self.hash_mem() / entry_bytes).floor();
        let entries = ndistinct.min(cache_entries).min(u32::MAX as f64) as u32;
        let hit_ratio =
            ((calls - ndistinct) / calls) * (cache_entries / ndistinct.max(cache_entries));
        (entries, hit_ratio)
    }

    /// `cost_memoize_rescan` from those estimates.
    pub fn memoize_rescan(
        &self,
        e: Est,
        ndistinct: f64,
        entries: u32,
        hit_ratio: f64,
    ) -> (f64, f64) {
        let (input_startup, input_total) = (
            e.startup - self.cpu_tuple_cost,
            e.total - self.cpu_tuple_cost,
        );
        let tuples = e.rows;
        let evict_ratio = 1.0 - (entries as f64).min(ndistinct) / ndistinct;
        let mut total = input_total * (1.0 - hit_ratio) + self.cpu_operator_cost;
        total += self.cpu_tuple_cost * evict_ratio;
        total += self.cpu_operator_cost / 10.0 * evict_ratio * tuples;
        total += self.cpu_tuple_cost + self.cpu_operator_cost * tuples;
        let startup = input_startup * (1.0 - hit_ratio) + self.cpu_tuple_cost;
        (startup, total)
    }

    pub fn material(&self, input: Est) -> Est {
        let mut run = input.total - input.startup + 2.0 * self.cpu_operator_cost * input.rows;
        let nbytes = relation_byte_size(input.rows, input.width);
        if nbytes > self.work_mem * 1024.0 {
            run += self.seq_page_cost * (nbytes / storage::BLCKSZ as f64).ceil();
        }
        Est {
            total: input.startup + run,
            ..input
        }
    }

    /// nodeAgg.c `hash_agg_set_limits` (no hash bits used yet):
    /// (mem_limit, ngroups_limit, num_partitions) for `input_groups`
    /// entries of `entrysize` bytes.
    pub fn hash_agg_set_limits(&self, entrysize: usize, input_groups: f64) -> (usize, u64, i32) {
        const BUF: f64 = storage::BLCKSZ as f64;
        let hash_mem = self.hash_mem() as usize;
        let e = entrysize as f64;
        if input_groups * e <= hash_mem as f64 {
            return (hash_mem, (hash_mem as f64 / e) as u64, 0);
        }
        // hash_choose_num_partitions
        let partition_limit = (hash_mem as f64 * 0.25 - BUF) / BUF;
        let mem_wanted = 1.5 * input_groups * e;
        let d = (1.0 + mem_wanted / hash_mem as f64)
            .min(partition_limit)
            .clamp(4.0, 1024.0);
        let npartitions = 1i32 << (d as u32).next_power_of_two().trailing_zeros();
        let partition_mem = storage::BLCKSZ + storage::BLCKSZ * npartitions as usize;
        let mem_limit = if hash_mem > 4 * partition_mem {
            hash_mem - partition_mem
        } else {
            (hash_mem as f64 * 0.75) as usize
        };
        let ngroups_limit = if mem_limit > entrysize {
            (mem_limit as f64 / e) as u64
        } else {
            1
        };
        (mem_limit, ngroups_limit, npartitions)
    }

    /// `cost_agg`'s disk costs of a hash aggregation that spills:
    /// (startup, total) to add for `ngroups` groups of `entrysize` bytes
    /// from `input_rows` rows of `width`.
    pub fn hashagg_spill(
        &self,
        entrysize: usize,
        ngroups: f64,
        input_rows: f64,
        width: i32,
    ) -> (f64, f64) {
        let (mem_limit, ngroups_limit, partitions) = self.hash_agg_set_limits(entrysize, ngroups);
        let nbatches = (ngroups * entrysize as f64 / mem_limit as f64)
            .max(ngroups / ngroups_limit as f64)
            .ceil()
            .max(1.0);
        let depth = (nbatches.ln() / (partitions.max(2) as f64).ln()).ceil() as i32 as f64;
        let pages = relation_byte_size(input_rows, width) / storage::BLCKSZ as f64;
        let written = pages * depth * 2.0;
        let read = pages * depth * 2.0;
        let spill = depth * input_rows * 2.0 * self.cpu_tuple_cost;
        let startup = written * self.random_page_cost + spill;
        (startup, startup + read * self.seq_page_cost)
    }

    /// `build_hash_tables` + `BuildTupleHashTable`: the initial size of
    /// a hash aggregation's table for the planned `ngroups` (a long) of
    /// `entrysize` bytes with `ntrans` transition states.
    pub fn hashagg_buckets(&self, entrysize: usize, ngroups: f64, ntrans: usize) -> u32 {
        let (mem_limit, _, _) = self.hash_agg_set_limits(entrysize, ngroups);
        self.hashagg_buckets_in(entrysize, ngroups, ntrans, mem_limit)
    }

    /// [`hashagg_buckets`](Self::hashagg_buckets) within `memory` bytes (one
    /// of several grouping sets' tables).
    pub fn hashagg_buckets_in(
        &self,
        entrysize: usize,
        ngroups: f64,
        ntrans: usize,
        memory: usize,
    ) -> u32 {
        // hash_choose_num_buckets
        let n = ngroups.min(memory as f64 / entrysize as f64 / 2.0);
        if n.is_nan() || n <= 0.0 {
            return 1;
        }
        let n = if n >= u32::MAX as f64 {
            u32::MAX
        } else {
            n as u32
        };
        // sizeof(TupleHashEntryData) + numtrans * sizeof(AggStatePerGroupData)
        let cap = self.hash_mem() as usize / (16 + 16 * ntrans);
        n.min(cap.min(u32::MAX as usize) as u32)
    }

    /// `get_hash_memory_limit` in bytes.
    pub fn hash_mem(&self) -> f64 {
        (self.work_mem * self.hash_mem_multiplier * 1024.0).floor()
    }

    /// `ExecChooseHashTableSize` (nodeHash.c, no parallelism, skew
    /// buckets assumed): (buckets, batches) for `ntuples` of `width`.
    pub fn hash_table_size(&self, ntuples: f64, width: i32) -> (f64, f64) {
        self.hash_table_size_ex(ntuples, width, None)
    }

    /// [`Params::hash_table_size`]; `combined`: a Parallel Hash's outer
    /// workers (`try_combined_hash_mem`: first the hash_mem of every
    /// participant together).
    pub fn hash_table_size_ex(
        &self,
        ntuples: f64,
        width: i32,
        combined: Option<u32>,
    ) -> (f64, f64) {
        let (b, n, _, _) = self.hash_table_dims(ntuples, width, combined, true);
        (b as f64, n as f64)
    }

    /// [`Params::hash_table_size_ex`] as the executor wants it: buckets,
    /// batches, `space_allowed` (bytes) and the skew buckets' MCVs
    /// (`num_skew_mcvs`; `useskew`: there may be skew buckets).
    pub fn hash_table_dims(
        &self,
        ntuples: f64,
        width: i32,
        combined: Option<u32>,
        useskew: bool,
    ) -> (usize, usize, usize, usize) {
        // HJTUPLE_OVERHEAD + MAXALIGN(SizeofMinimalTupleHeader) + MAXALIGN(width)
        const MAX_ALLOC: usize = 0x3fff_ffff;
        const PTR: usize = 8;
        let ntuples = if ntuples <= 0.0 { 1000.0 } else { ntuples };
        let tupsize = 16 + 16 + ((width.max(0) as usize + 7) & !7);
        let inner_rel_bytes = ntuples * tupsize as f64;
        let mut hash_table_bytes = self.hash_mem() as usize;
        if let Some(w) = combined {
            hash_table_bytes =
                (hash_table_bytes as f64 * (w as f64 + 1.0)).min(usize::MAX as f64) as usize;
        }
        let mut space_allowed = hash_table_bytes;
        // skew: tupsize + 8 bucket pointers + an int + SKEW_BUCKET_OVERHEAD,
        // SKEW_HASH_MEM_PERCENT of the memory
        let bytes_per_mcv = tupsize + 8 * PTR + 4 + 16;
        let mut skew_mcvs = match useskew {
            true => (hash_table_bytes / bytes_per_mcv) * 2 / 100,
            false => 0,
        };
        hash_table_bytes -= skew_mcvs * bytes_per_mcv;
        let prev_pow2 = |n: usize| {
            if n == 0 {
                0
            } else {
                1usize << (usize::BITS - 1 - n.leading_zeros())
            }
        };
        let mut max_pointers = (hash_table_bytes / PTR).min(MAX_ALLOC / PTR);
        max_pointers = prev_pow2(max_pointers).min((i32::MAX / 2 + 1) as usize);
        let dbuckets = ntuples.ceil().min(max_pointers as f64);
        let mut nbuckets = (dbuckets as usize).max(1024).next_power_of_two();
        let mut nbatch: usize = 1;
        let bucket_bytes = PTR * nbuckets;
        if inner_rel_bytes + bucket_bytes as f64 > hash_table_bytes as f64 {
            if combined.is_some() {
                return self.hash_table_dims(ntuples, width, None, useskew);
            }
            let bucket_size = tupsize + PTR;
            let sbuckets = if hash_table_bytes <= bucket_size {
                1
            } else {
                (hash_table_bytes / bucket_size).next_power_of_two()
            };
            nbuckets = sbuckets.min(max_pointers).next_power_of_two();
            let bucket_bytes = nbuckets * PTR;
            let dbatch = (inner_rel_bytes / (hash_table_bytes - bucket_bytes) as f64)
                .ceil()
                .min(max_pointers as f64);
            nbatch = (dbatch as usize).max(2).next_power_of_two();
        }
        while nbatch > 1 {
            if nbuckets > MAX_ALLOC / PTR / 2
                || space_allowed > usize::MAX / 2
                || nbatch < space_allowed / storage::BLCKSZ
            {
                break;
            }
            nbuckets *= 2;
            skew_mcvs *= 2;
            space_allowed *= 2;
            nbatch /= 2;
        }
        (nbuckets, nbatch, space_allowed, skew_mcvs)
    }

    /// `initial_cost_hashjoin` + `final_cost_hashjoin` (no semi/anti or
    /// unique-inner shortcuts): `nclauses` hash clauses costing
    /// `hash_qc`, the join's other quals `other_qc`, `bucketsize` the
    /// inner bucket fraction for a number of buckets, `tuples` the rows
    /// passing the hash clauses and `rows` the join's estimate. Also the
    /// number of batches.
    #[allow(clippy::too_many_arguments)]
    pub fn hashjoin(
        &self,
        outer: Est,
        inner: Est,
        nclauses: usize,
        bucketsize: &dyn Fn(f64) -> (f64, f64),
        hash_qc: QualCost,
        other_qc: QualCost,
        tuples: f64,
        rows: f64,
    ) -> (Est, f64) {
        self.hashjoin_ex(
            outer,
            inner,
            nclauses,
            bucketsize,
            hash_qc,
            other_qc,
            tuples,
            rows,
            SemiCost::default(),
        )
    }

    /// [`Params::hashjoin`] with the semi/anti/unique-inner cases of
    /// `final_cost_hashjoin`.
    #[allow(clippy::too_many_arguments)]
    pub fn hashjoin_ex(
        &self,
        outer: Est,
        inner: Est,
        nclauses: usize,
        bucketsize: &dyn Fn(f64) -> (f64, f64),
        hash_qc: QualCost,
        other_qc: QualCost,
        tuples: f64,
        rows: f64,
        sc: SemiCost,
    ) -> (Est, f64) {
        let (mut startup, mut run, nbuckets, nbatch) =
            self.hashjoin_initial(outer, inner, nclauses, sc.parallel);
        let inner_total = sc.parallel.map_or(inner.rows, |p| p.0);
        let virtualbuckets = nbuckets * nbatch;
        // a unique-ified inner side hashes well (RELATION_WAS_MADE_UNIQUE)
        let (bucket, mcvfreq) = if sc.unique_inner_rel {
            (1.0 / virtualbuckets, 1.0 / inner_total)
        } else {
            // (the most common value's frequency is 1.0 if unknown)
            bucketsize(virtualbuckets)
        };
        if relation_byte_size(clamp_row_est(inner.rows * mcvfreq), inner.width) > self.hash_mem() {
            startup += DISABLE_COST;
        }
        startup += hash_qc.startup;
        let tuples = if let Some((frac, count)) = sc.factors {
            let matched = (outer.rows * frac).round_ties_even();
            let scan_frac = 2.0 / (count + 1.0);
            run +=
                hash_qc.per_tuple * matched * clamp_row_est(inner.rows * bucket * scan_frac) * 0.5;
            run += hash_qc.per_tuple
                * (outer.rows - matched)
                * clamp_row_est(inner.rows / virtualbuckets)
                * 0.05;
            if sc.anti {
                outer.rows - matched
            } else {
                matched
            }
        } else {
            run += hash_qc.per_tuple * outer.rows * clamp_row_est(inner.rows * bucket) * 0.5;
            tuples
        };
        startup += other_qc.startup;
        run += (self.cpu_tuple_cost + other_qc.per_tuple) * tuples;
        (
            Est {
                startup,
                total: startup + run,
                rows,
                width: outer.width + inner.width,
            },
            nbatch,
        )
    }

    /// `initial_cost_hashjoin`: startup and run cost, buckets and batches
    /// (`parallel`: a Parallel Hash's shared table rows and the outer
    /// side's workers).
    pub fn hashjoin_initial(
        &self,
        outer: Est,
        inner: Est,
        nclauses: usize,
        parallel: Option<(f64, u32)>,
    ) -> (f64, f64, f64, f64) {
        let n = nclauses as f64;
        let mut startup = outer.startup + inner.total;
        let mut run = outer.total - outer.startup;
        startup += (self.cpu_operator_cost * n + self.cpu_tuple_cost) * inner.rows;
        run += self.cpu_operator_cost * n * outer.rows;
        // a Parallel Hash's shared table holds every participant's rows
        let (inner_total, combined) = match parallel {
            Some((rows, w)) => (rows, Some(w)),
            None => (inner.rows, None),
        };
        let (nbuckets, nbatch) = self.hash_table_size_ex(inner_total, inner.width, combined);
        if nbatch > 1.0 {
            let pages =
                |rows: f64, w: i32| (relation_byte_size(rows, w) / storage::BLCKSZ as f64).ceil();
            let (op, ip) = (
                pages(outer.rows, outer.width),
                pages(inner.rows, inner.width),
            );
            startup += self.seq_page_cost * ip;
            run += self.seq_page_cost * (ip + 2.0 * op);
        }
        (startup, run, nbuckets, nbatch)
    }

    /// `initial_cost_mergejoin`'s startup and total cost of sorted inputs
    /// `outer` and `inner` read through fractions `sel`
    /// ([`Params::mergejoin_ex`]'s).
    pub fn mergejoin_initial(
        &self,
        outer: Est,
        inner: Est,
        sel: (f64, f64, f64, f64),
    ) -> (f64, f64) {
        let outer_path_rows = if outer.rows <= 0.0 { 1.0 } else { outer.rows };
        let inner_path_rows = if inner.rows <= 0.0 { 1.0 } else { inner.rows };
        let outer_skip = (outer_path_rows * sel.0).round_ties_even();
        let inner_skip = (inner_path_rows * sel.2).round_ties_even();
        let outer_rows = clamp_row_est(outer_path_rows * sel.1);
        let inner_rows = clamp_row_est(inner_path_rows * sel.3);
        let (ostart, oend) = (outer_skip / outer_path_rows, outer_rows / outer_path_rows);
        let (istart, iend) = (inner_skip / inner_path_rows, inner_rows / inner_path_rows);
        let startup = outer.startup
            + (outer.total - outer.startup) * ostart
            + inner.startup
            + (inner.total - inner.startup) * istart;
        let run = (outer.total - outer.startup) * (oend - ostart);
        let inner_run = (inner.total - inner.startup) * (iend - istart);
        (startup, startup + run + inner_run)
    }

    /// `initial_cost_nestloop`'s startup and total cost; `semi`: a semi or
    /// anti join or a unique inner side (the inner scans are final_cost's).
    pub fn nestloop_initial(
        &self,
        outer: Est,
        inner: Est,
        rescan: (f64, f64),
        semi: bool,
    ) -> (f64, f64) {
        let orows = outer.rows;
        let startup = outer.startup + inner.startup;
        let mut run = outer.total - outer.startup;
        if orows > 1.0 {
            run += (orows - 1.0) * rescan.0;
        }
        if !semi {
            run += inner.total - inner.startup;
            if orows > 1.0 {
                run += (orows - 1.0) * (rescan.1 - rescan.0);
            }
        }
        (startup, startup + run)
    }

    /// `initial_cost_mergejoin` + `final_cost_mergejoin` without
    /// statistics (`mergejoinscansel` then gives the whole inputs: no
    /// rows skipped at either end), no semi/anti or unique-inner
    /// shortcuts: `outer` and `inner` as joined (sorted), `merge_qc` the
    /// merge clauses' cost, `other_qc` the other join quals', `tuples`
    /// the rows passing the merge clauses, `rows` the join's estimate.
    /// The estimate reading the inner side directly, the one through a
    /// Material (`materialize_inner`), and whether the Material is
    /// cheaper.
    pub fn mergejoin(
        &self,
        outer: Est,
        inner: Est,
        merge_qc: QualCost,
        other_qc: QualCost,
        tuples: f64,
        rows: f64,
    ) -> (Est, Est, bool) {
        let whole = (0.0, 1.0, 0.0, 1.0);
        self.mergejoin_ex(outer, inner, merge_qc, other_qc, tuples, rows, false, whole)
    }

    /// [`Params::mergejoin`]; `no_rescan`: no inner rows are fetched again
    /// (`skip_mark_restore`, or a unique-ified outer side); `sel`: the
    /// fractions of the outer and inner inputs read before the first join
    /// pair and through the last (`mergejoinscansel`: outer start, outer
    /// end, inner start, inner end).
    #[allow(clippy::too_many_arguments)]
    pub fn mergejoin_ex(
        &self,
        outer: Est,
        inner: Est,
        merge_qc: QualCost,
        other_qc: QualCost,
        tuples: f64,
        rows: f64,
        no_rescan: bool,
        sel: (f64, f64, f64, f64),
    ) -> (Est, Est, bool) {
        let outer_path_rows = if outer.rows <= 0.0 { 1.0 } else { outer.rows };
        let inner_path_rows = if inner.rows <= 0.0 { 1.0 } else { inner.rows };
        let outer_skip = (outer_path_rows * sel.0).round_ties_even();
        let inner_skip = (inner_path_rows * sel.2).round_ties_even();
        let outer_rows = clamp_row_est(outer_path_rows * sel.1);
        let inner_rows = clamp_row_est(inner_path_rows * sel.3);
        let (ostart, oend) = (outer_skip / outer_path_rows, outer_rows / outer_path_rows);
        let (istart, iend) = (inner_skip / inner_path_rows, inner_rows / inner_path_rows);
        let mut startup = outer.startup
            + (outer.total - outer.startup) * ostart
            + inner.startup
            + (inner.total - inner.startup) * istart;
        let run = (outer.total - outer.startup) * (oend - ostart);
        let inner_run = (inner.total - inner.startup) * (iend - istart);
        let rescanned = if no_rescan {
            0.0
        } else {
            (tuples - inner_path_rows).max(0.0)
        };
        let ratio = 1.0 + rescanned / inner_rows;
        let bare_inner = inner_run * ratio;
        let mat_inner = inner_run + self.cpu_operator_cost * inner_rows * ratio;
        startup += merge_qc.startup;
        startup += merge_qc.per_tuple * (outer_skip + inner_skip * ratio);
        startup += other_qc.startup;
        let est = |inner_cost: f64| {
            let mut run = run + inner_cost;
            run += merge_qc.per_tuple
                * ((outer_rows - outer_skip) + (inner_rows - inner_skip) * ratio);
            run += (self.cpu_tuple_cost + other_qc.per_tuple) * tuples;
            Est {
                startup,
                total: startup + run,
                rows,
                width: outer.width + inner.width,
            }
        };
        (est(bare_inner), est(mat_inner), mat_inner < bare_inner)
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
        self.nestloop_ex(outer, inner, rescan, rows, qc, None, false)
    }

    /// [`Params::nestloop`]; `factors`: a semi or anti join's (or one
    /// with a unique inner side) (`outer_match_frac`, `match_count`), the
    /// inner scan stopping at the first match; `indexed`:
    /// `has_indexed_join_quals` (the inner side is an index scan
    /// enforcing all the join's quals).
    #[allow(clippy::too_many_arguments)]
    pub fn nestloop_ex(
        &self,
        outer: Est,
        inner: Est,
        rescan: (f64, f64),
        rows: f64,
        qc: QualCost,
        factors: Option<(f64, f64)>,
        indexed: bool,
    ) -> Est {
        let orows = outer.rows.max(1.0);
        let irows = inner.rows.max(1.0);
        let mut run = outer.total - outer.startup;
        if orows > 1.0 {
            run += (orows - 1.0) * rescan.0;
        }
        let inner_run = inner.total - inner.startup;
        let inner_rescan_run = rescan.1 - rescan.0;
        let ntuples = if let Some((frac, count)) = factors {
            let mut matched = (orows * frac).round_ties_even();
            let mut unmatched = orows - matched;
            let scan_frac = 2.0 / (count + 1.0);
            if indexed {
                // an unmatched outer row costs an empty index scan's start
                run += inner_run * scan_frac;
                if matched > 1.0 {
                    run += (matched - 1.0) * inner_rescan_run * scan_frac;
                }
                run += unmatched * inner_rescan_run / irows;
                let startup = outer.startup + inner.startup + qc.startup;
                run += (self.cpu_tuple_cost + qc.per_tuple) * matched * irows * scan_frac;
                return Est {
                    startup,
                    total: startup + run,
                    rows,
                    width: outer.width + inner.width,
                };
            }
            let ntuples = matched * irows * scan_frac + unmatched * irows;
            run += inner_run;
            if unmatched >= 1.0 {
                unmatched -= 1.0;
            } else {
                matched -= 1.0;
            }
            if matched > 0.0 {
                run += matched * inner_rescan_run * scan_frac;
            }
            if unmatched > 0.0 {
                run += unmatched * inner_rescan_run;
            }
            ntuples
        } else {
            run += inner_run;
            if orows > 1.0 {
                run += (orows - 1.0) * inner_rescan_run;
            }
            orows * irows
        };
        let startup = outer.startup + inner.startup + qc.startup;
        run += (self.cpu_tuple_cost + qc.per_tuple) * ntuples;
        Est {
            startup,
            total: startup + run,
            rows,
            width: outer.width + inner.width,
        }
    }

    /// `adjust_limit_rows_costs`: `offset`/`count` are the constant values
    /// (`Some(None)`: not a constant, estimated as 10%; below 1: a
    /// fraction of the rows, a cursor's `tuple_fraction`).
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
            let mut cnt = match c {
                None => clamp_row_est(input_rows * 0.10),
                Some(f) if f < 1.0 => input_rows * f,
                Some(n) => n,
            };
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

/// The semi/anti/unique-inner cases of a hash join's cost.
#[derive(Clone, Copy, Debug, Default)]
pub struct SemiCost {
    /// `SemiAntiJoinFactors` (`outer_match_frac`, `match_count`) of a
    /// SEMI or ANTI join or one with a unique inner side.
    pub factors: Option<(f64, f64)>,
    pub anti: bool,
    /// The inner side is a unique-ified semi join RHS.
    pub unique_inner_rel: bool,
    /// A Parallel Hash: the inner side's total rows (all participants')
    /// and the outer side's workers.
    pub parallel: Option<(f64, u32)>,
}

/// What running a path again costs (`cost_rescan`'s cases).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rescan {
    Plain,
    Function,
    /// CTE and worktable scans (a tuplestore).
    Tuplestore,
    /// Material and Sort.
    Materialized,
    HashJoin {
        one_batch: bool,
    },
}

/// `disable_cost`.
pub const DISABLE_COST: f64 = 1.0e10;

/// A constant LIMIT/OFFSET value: `None` if not a constant
/// (`estimate_expression_value` aside), `Some(None)` for NULL.
pub fn const_count(e: &Expr) -> Option<Option<f64>> {
    let e = match e {
        Expr::Func(f) if f.args.len() == 1 => &f.args[0],
        _ => e,
    };
    match e {
        Expr::Const(c) => Some(c.value.as_ref().map(|d| match c.constlen {
            8 => d.as_i64() as f64,
            _ => d.as_i32() as f64,
        })),
        _ => None,
    }
}

/// OFFSET and LIMIT as [`Params::limit`] takes them.
pub type LimitArgs = (Option<Option<f64>>, Option<Option<f64>>);

/// `preprocess_limit`: OFFSET and LIMIT as [`Params::limit`] takes them
/// (NULL means none; a non-constant is estimated, `Some(None)`).
pub fn limit_args(offset: Option<&Expr>, count: Option<&Expr>) -> LimitArgs {
    let offset_arg = offset.and_then(|e| match const_count(e) {
        None => Some(None),
        Some(Some(v)) if v > 0.0 => Some(Some(v)),
        Some(_) => None,
    });
    let count_arg = count.and_then(|e| match const_count(e) {
        None => Some(None),
        Some(Some(v)) => Some(Some(v.max(1.0))),
        Some(None) => None,
    });
    (offset_arg, count_arg)
}

/// What selectivity estimation knows of a column of a plain table
/// (`examine_variable` without statistics).
#[derive(Clone, Copy, Debug, Default)]
pub struct ColStat<'a> {
    /// The relation's tuple count.
    pub tuples: f64,
    /// A unique single-column index covers it (`has_unique_index`).
    pub unique: bool,
    /// The relation's page count, 0 if not known (only ctid ranges use it).
    pub pages: f64,
    /// The relation, 0 if not known: where its pg_statistic rows are.
    pub relid: Oid,
    /// The column of `relid` (a subquery's Var: the column under it).
    pub attno: i16,
    /// The column's (stanullfrac, stadistinct), if analyzed.
    pub stats: Option<(f64, f64)>,
    /// The user may not read all rows the statistics come from (not
    /// `acl_ok`): only leakproof operators see the values in them
    /// (`statistic_proc_security_check`).
    pub acl_denied: bool,
    /// The statistics are the inheritance tree's (`stainherit`).
    pub inh: bool,
    /// Where `relid`'s indexes can be read, for its column's current
    /// least and greatest values (`get_actual_variable_range`).
    pub cluster: Option<&'a storage::Cluster>,
}

impl<'a> ColStat<'a> {
    /// Column `attno` of `relid` with its statistics, if any.
    pub fn of(cat: &CatalogSnapshot, relid: Oid, attno: i16, tuples: f64, unique: bool) -> Self {
        ColStat {
            tuples,
            unique,
            pages: 0.0,
            relid,
            attno,
            stats: super::selfuncs::col_stats(cat, relid, attno, false),
            acl_denied: false,
            inh: false,
            cluster: None,
        }
    }

    /// The same column with its inheritance tree's statistics.
    pub fn inherited(self, cat: &CatalogSnapshot) -> Self {
        ColStat {
            inh: true,
            stats: super::selfuncs::col_stats(cat, self.relid, self.attno, true),
            ..self
        }
    }

    /// The same relation without the column's statistics (for an
    /// expression over it).
    pub fn expr(self) -> Self {
        ColStat {
            unique: false,
            stats: None,
            ..self
        }
    }
}

/// `None`: not a plain table column.
pub type ColInfo<'a, 'c> = &'a dyn Fn(&Var) -> Option<ColStat<'c>>;

/// `has_unique_index` (plancat.c); partial indexes never count (their
/// predicate isn't proven here).
pub fn has_unique_index(cat: &CatalogSnapshot, relid: Oid, attno: i16) -> bool {
    cat.indexes_of(relid).any(|i| {
        i.indisunique
            && i.indnkeyatts == 1
            && i.indkey.first() == Some(&attno)
            && i.indpred.is_none()
            && i.indexprs.is_none()
    })
}

/// `get_variable_numdistinct`.
pub fn numdistinct(v: &Var, stat: Option<ColStat>) -> f64 {
    numdistinct_ex(v, stat).0
}

/// [`numdistinct`] and whether it is the default guess (`isdefault`).
pub fn numdistinct_ex(v: &Var, stat: Option<ColStat>) -> (f64, bool) {
    const DEFAULT: (f64, bool) = (DEFAULT_NUM_DISTINCT, true);
    let (mut stadistinct, stanullfrac) = match stat.and_then(|s| s.stats) {
        Some((nf, nd)) => (nd, nf),
        None if v.vartype == typoid::BOOL => (2.0, 0.0),
        None if stat.is_none() => (0.0, 0.0),
        // ctid: unique; tableoid: one value
        None => (
            match v.varattno {
                -1 => -1.0,
                -6 => 1.0,
                _ => 0.0,
            },
            0.0,
        ),
    };
    if stat.is_some_and(|s| s.unique) {
        stadistinct = -(1.0 - stanullfrac);
    }
    if stadistinct > 0.0 {
        return (clamp_row_est(stadistinct), false);
    }
    let Some(st) = stat else {
        return DEFAULT;
    };
    if st.tuples <= 0.0 {
        DEFAULT
    } else if stadistinct < 0.0 {
        (clamp_row_est(-stadistinct * st.tuples), false)
    } else if st.tuples < DEFAULT_NUM_DISTINCT {
        (clamp_row_est(st.tuples), false)
    } else {
        DEFAULT
    }
}

/// [`strip`], also of domain coercions (estimate_expression_value's
/// estimation mode assumes they succeed).
pub(crate) fn est_strip(e: &Expr) -> &Expr {
    match e {
        Expr::Relabel(r) => est_strip(&r.arg),
        Expr::CoerceToDomain(d) => est_strip(&d.arg),
        _ => e,
    }
}

pub(crate) fn strip(e: &Expr) -> &Expr {
    match e {
        Expr::Relabel(r) => strip(&r.arg),
        _ => e,
    }
}

/// `estimate_array_length` without statistics.
pub fn estimate_array_length(e: &Expr) -> f64 {
    match strip(e) {
        Expr::Const(c) => match &c.value {
            None => 0.0,
            Some(d) => types::array::cardinality(d.as_bytes()).unwrap_or(0) as f64,
        },
        Expr::Array(a) if !a.multidims => a.elements.len() as f64,
        _ => 10.0,
    }
}

/// The elements of a constant array (`deconstruct_array`).
pub fn const_array_elems(cat: &CatalogSnapshot, c: &Const) -> Option<Vec<Option<Datum>>> {
    let d = c.value.as_ref()?;
    let elem = crate::exec::typeio::elem_info(cat, cat.element_type(c.consttype)).ok()?;
    types::array::Array::decode(d.as_bytes(), &elem)
        .ok()
        .map(|a| a.items)
}

/// Whether `e` has no Vars and no volatile functions
/// (`is_pseudo_constant_clause`).
pub fn is_pseudo_constant(cat: &CatalogSnapshot, e: &Expr) -> bool {
    !e.has_vars() && !func_volatility(cat, e, b'v')
}

/// Whether `e` calls a function that is `v` (`b'v'`: volatile,
/// `contain_volatile_functions`) or at most that stable (`b's'`:
/// `contain_mutable_functions`), sublinks' queries included.
pub fn func_volatility(cat: &CatalogSnapshot, e: &Expr, v: u8) -> bool {
    let rank = |c: u8| match c {
        b'i' => 0,
        b's' => 1,
        _ => 2,
    };
    let mut found = false;
    walk_expr(e, 0, &mut |e, _| {
        let f = match e {
            Expr::Func(f) => f.funcid,
            Expr::Op(o) => o.opfuncid,
            Expr::ScalarArrayOp(o) => o.opfuncid,
            Expr::NextValue(_) => {
                found = true;
                0
            }
            _ => 0,
        };
        found |= f != 0 && cat.proc(f).is_some_and(|p| rank(p.provolatile) >= rank(v));
        !found
    });
    found
}

/// `clause_selectivity` with no statistics.
pub fn clause_selectivity(cat: &CatalogSnapshot, e: &Expr, col: ColInfo) -> f64 {
    clause_sel(cat, e, col, None)
}

/// `clause_selectivity_ext`: [`clause_selectivity`] where `ext` has the
/// extended statistics of the clause's relation.
pub(crate) fn clause_sel(cat: &CatalogSnapshot, e: &Expr, col: ColInfo, ext: Ext) -> f64 {
    match e {
        Expr::Const(c) => match &c.value {
            None => 0.0,
            Some(d) if c.consttype == typoid::BOOL => d.as_bool() as u8 as f64,
            Some(_) => 1.0,
        },
        // boolvarsel
        Expr::Var(v) if v.vartype == typoid::BOOL => {
            let t = Datum::from_bool(true);
            super::selfuncs::var_eq_const(cat, v, col(v), BOOLEAN_EQUAL_OPERATOR, &t, true, false)
                .unwrap_or(0.5)
        }
        Expr::Bool(b) => match b.boolop {
            BoolExprType::And => {
                let refs: Vec<&Expr> = b.args.iter().collect();
                clauselist_sel(cat, &refs, col, ext)
            }
            // clauselist_selectivity_or
            BoolExprType::Or => {
                let refs: Vec<&Expr> = b.args.iter().collect();
                let mut done = vec![false; refs.len()];
                let mut s1 = match ext {
                    Some(x) => x.clauselist_selectivity(cat, &refs, col, &mut done, true),
                    None => 0.0,
                };
                for (a, _) in refs.iter().zip(&done).filter(|(_, d)| !**d) {
                    let s2 = clause_sel(cat, a, col, ext);
                    s1 = s1 + s2 - s1 * s2;
                }
                s1
            }
            // its argument isn't a RestrictInfo: no extended statistics
            BoolExprType::Not => 1.0 - clause_selectivity(cat, &b.args[0], col),
        },
        Expr::NullTest(n) => {
            let null = nulltestsel(&n.arg, col);
            match n.nulltesttype {
                NullTestType::IsNull => null,
                NullTestType::IsNotNull => 1.0 - null,
            }
        }
        Expr::Op(o) if o.kind == OpKind::Op => op_selectivity(cat, o.opno, &o.args, col),
        Expr::Op(o) if o.kind == OpKind::Distinct => {
            1.0 - op_selectivity(cat, o.opno, &o.args, col)
        }
        // function_selectivity: the support function's
        // SupportRequestSelectivity, else the default
        Expr::Func(f) => function_selectivity(cat, f, col),
        Expr::ScalarArrayOp(s) => scalararraysel(cat, s, col),
        // matches selfuncs.c rowcomparesel: the first column's operator
        Expr::RowCompare(r) => op_selectivity(
            cat,
            r.opnos[0],
            &[r.largs[0].clone(), r.rargs[0].clone()],
            col,
        ),
        Expr::BooleanTest(b) => booltestsel(cat, b, col),
        // clause_selectivity_ext: the default for unhandled clause types
        Expr::SubPlan(_) => 0.5,
        _ => 0.3333333333333333,
    }
}

/// `BooleanEqualOperator`.
const BOOLEAN_EQUAL_OPERATOR: Oid = 91;

/// `nulltestsel`'s IS NULL fraction.
fn nulltestsel(arg: &Expr, col: ColInfo) -> f64 {
    match strip(arg) {
        Expr::Var(v) => match col(v).and_then(|s| s.stats) {
            Some((nf, _)) => nf,
            None if v.varattno < 0 => 0.0,
            None => DEFAULT_UNK_SEL,
        },
        _ => DEFAULT_UNK_SEL,
    }
}

/// `booltestsel`.
fn booltestsel(cat: &CatalogSnapshot, b: &BooleanTest, col: ColInfo) -> f64 {
    use parser::ast::BoolTestType as T;
    let freqs = match strip(&b.arg) {
        Expr::Var(v) => super::selfuncs::bool_freqs(cat, col(v)),
        _ => None,
    };
    let selec = match freqs {
        Some((Some(freq_true), freq_null)) => {
            let freq_false = 1.0 - freq_true - freq_null;
            match b.booltesttype {
                T::IsUnknown => freq_null,
                T::IsNotUnknown => 1.0 - freq_null,
                T::IsTrue => freq_true,
                T::IsNotTrue => 1.0 - freq_true,
                T::IsFalse => freq_false,
                T::IsNotFalse => 1.0 - freq_false,
            }
        }
        Some((None, freq_null)) => match b.booltesttype {
            T::IsUnknown => freq_null,
            T::IsNotUnknown => 1.0 - freq_null,
            T::IsTrue | T::IsFalse => (1.0 - freq_null) / 2.0,
            T::IsNotTrue | T::IsNotFalse => (freq_null + 1.0) / 2.0,
        },
        None => match b.booltesttype {
            T::IsUnknown => DEFAULT_UNK_SEL,
            T::IsNotUnknown => 1.0 - DEFAULT_UNK_SEL,
            T::IsTrue | T::IsNotFalse => clause_selectivity(cat, &b.arg, col),
            T::IsFalse | T::IsNotTrue => 1.0 - clause_selectivity(cat, &b.arg, col),
        },
    };
    selec.clamp(0.0, 1.0)
}

/// `scalararraysel` without statistics: per element, combined as OR
/// (ANY) or AND (ALL); disjoint for `= ANY` and `<> ALL`.
fn scalararraysel(cat: &CatalogSnapshot, s: &ScalarArrayOpExpr, col: ColInfo) -> f64 {
    let rest = super::support::rest(cat, s.opno);
    let (eq, neq) = (rest == Rest::Eq, rest == Rest::Neq);
    if let Some(sel) = scalararraysel_containment(cat, s, col) {
        return sel;
    }
    let elems: Vec<Expr> = match strip(&s.args[1]) {
        Expr::Const(c) => {
            if c.value.is_none() {
                return 0.0;
            }
            let Some(items) = const_array_elems(cat, c) else {
                return 0.5;
            };
            if !s.use_or && items.iter().any(|i| i.is_none()) {
                return 0.0;
            }
            let et = cat.element_type(c.consttype);
            let len = cat.typ(et).map_or(-1, |t| t.typlen);
            items
                .into_iter()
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
        Expr::Array(a) if !a.multidims => {
            if !s.use_or
                && a.elements
                    .iter()
                    .any(|e| matches!(e, Expr::Const(c) if c.value.is_none()))
            {
                return 0.0;
            }
            a.elements.clone()
        }
        _ => {
            // a dummy non-constant rightop of the element type
            let dummy = Expr::CaseTest(CaseTestExpr {
                type_id: cat.element_type(s.args[1].typ()),
                type_mod: -1,
                collation: s.inputcollid,
            });
            let s2 = op_selectivity(cat, s.opno, &[s.args[0].clone(), dummy], col);
            let mut s1: f64 = if s.use_or { 0.0 } else { 1.0 };
            for _ in 0..10 {
                s1 = if s.use_or { s1 + s2 - s1 * s2 } else { s1 * s2 };
            }
            return s1.clamp(0.0, 1.0);
        }
    };
    let mut s1: f64 = if s.use_or { 0.0 } else { 1.0 };
    let mut disjoint = s1;
    for el in elems {
        let s2 = op_selectivity(cat, s.opno, &[s.args[0].clone(), el], col);
        if s.use_or {
            s1 = s1 + s2 - s1 * s2;
            if eq {
                disjoint += s2;
            }
        } else {
            s1 *= s2;
            if neq {
                disjoint += s2 - 1.0;
            }
        }
    }
    if (if s.use_or { eq } else { neq }) && (0.0..=1.0).contains(&disjoint) {
        s1 = disjoint;
    }
    s1.clamp(0.0, 1.0)
}

/// `scalararraysel_containment`: `const =/<> ANY/ALL (array column)` as
/// `column @> ARRAY[const]` (`= ANY`, `<> ALL`, the latter inverted), if
/// the operator is the element type's default equality or its negator.
/// ponytail: `= ALL` and `<> ANY` (`mcelem_array_contained_selec`) keep
/// the per-element estimate.
// matches src/backend/utils/adt/array_selfuncs.c scalararraysel_containment
fn scalararraysel_containment(
    cat: &CatalogSnapshot,
    s: &ScalarArrayOpExpr,
    col: ColInfo,
) -> Option<f64> {
    let right = strip(&s.args[1]);
    let rels: std::collections::BTreeSet<usize> = (right.vars().into_iter())
        .filter(|v| v.varlevelsup == 0)
        .map(|v| v.varno)
        .collect();
    if rels.len() != 1 {
        return None;
    }
    let Expr::Const(c) = strip(&s.args[0]) else {
        return None;
    };
    let elemtype = cat.element_type(cat.base_type(right.typ()));
    let (_, eqopr, _) = crate::analyze::sort_group_ops(cat, elemtype).ok()?;
    let is_eq = eqopr != 0 && s.opno == eqopr;
    let is_neq = eqopr != 0 && !is_eq && cat.oper(s.opno).is_some_and(|o| o.oprnegate == eqopr);
    if !is_eq && !is_neq {
        return None;
    }
    let Some(v) = &c.value else { return Some(0.0) };
    // `<>`: ANY and ALL swap, the result inverted
    if s.use_or == is_neq {
        return None;
    }
    let st = match right {
        Expr::Var(v) => col(v),
        _ => None,
    };
    let sel = super::selfuncs::array_contain_overlap(cat, st, elemtype, vec![v.clone()], true)?;
    Some((if is_neq { 1.0 - sel } else { sel }).clamp(0.0, 1.0))
}

/// `clauselist_selectivity`: the product, except that a lower and an
/// upper bound on the same expression count as one range
/// (`addRangeClause`).
pub fn clauselist_selectivity(cat: &CatalogSnapshot, es: &[Expr], col: ColInfo) -> f64 {
    let refs: Vec<&Expr> = es.iter().collect();
    clauselist_selectivity_of(cat, &refs, col)
}

/// [`clauselist_selectivity`] over borrowed clauses.
pub fn clauselist_selectivity_of(cat: &CatalogSnapshot, es: &[&Expr], col: ColInfo) -> f64 {
    clauselist_sel(cat, es, col, None)
}

/// The extended statistics of a relation, for clauses over it.
pub(crate) type Ext<'a, 'b> = Option<&'a super::extstats::ExtRel<'b>>;

/// `clauselist_selectivity_ext`: [`clauselist_selectivity_of`] where
/// `ext` has the extended statistics of the clauses' relation, which
/// estimate the clauses they cover first.
pub(crate) fn clauselist_sel(cat: &CatalogSnapshot, es: &[&Expr], col: ColInfo, ext: Ext) -> f64 {
    if es.len() == 1 {
        return clause_sel(cat, es[0], col, ext);
    }
    let mut done = vec![false; es.len()];
    let mut s1 = match ext {
        Some(x) => x.clauselist_selectivity(cat, es, col, &mut done, false),
        None => 1.0,
    };
    // (expression, low bound, high bound), newest first like rqlist
    let mut ranges: Vec<(&Expr, Option<f64>, Option<f64>)> = Vec::new();
    for (&e, _) in es.iter().zip(&done).filter(|(_, d)| !**d) {
        let s2 = clause_sel(cat, e, col, ext);
        if let Some((var, lo)) = range_clause(cat, e) {
            let i = match ranges.iter().position(|r| r.0 == var) {
                Some(i) => i,
                None => {
                    ranges.insert(0, (var, None, None));
                    0
                }
            };
            let slot = if lo {
                &mut ranges[i].1
            } else {
                &mut ranges[i].2
            };
            *slot = Some(slot.map_or(s2, |old: f64| old.min(s2)));
            continue;
        }
        s1 *= s2;
    }
    for (var, lo, hi) in ranges {
        s1 *= match (lo, hi) {
            (Some(lo), Some(hi)) if hi == DEFAULT_INEQ_SEL || lo == DEFAULT_INEQ_SEL => {
                DEFAULT_RANGE_INEQ_SEL
            }
            (Some(lo), Some(hi)) => {
                // + nulltestsel(IS NULL)
                let unk = nulltestsel(var, col);
                let s2 = hi + lo - 1.0 + unk;
                if s2 > 0.0 {
                    s2
                } else if s2 < -0.01 {
                    DEFAULT_RANGE_INEQ_SEL
                } else {
                    1.0e-10
                }
            }
            (Some(b), None) | (None, Some(b)) => b,
            (None, None) => 1.0,
        };
    }
    s1
}

/// [`clauselist_selectivity_of`] where an expression over one table
/// matching a column of a non-partial index has the statistics ANALYZE
/// kept for that index column (matches selfuncs.c examine_variable's
/// index expression search: the first such index of `indexlist`, which
/// is in descending OID order). `table` gives a Var's table, its tuple
/// count and whether the user may not read all its rows (not
/// `all_rows_selectable`); a matched expression becomes a Var
/// `usize::MAX - k` of the k-th candidate.
pub(crate) fn selectivity_with_index_exprs(
    cat: &CatalogSnapshot,
    es: &[&Expr],
    table: &dyn Fn(usize) -> Option<(Oid, f64, bool)>,
    col: ColInfo,
) -> f64 {
    // (expression, index, column, unique, tuples, acl_denied)
    let mut cands: Vec<(Expr, Oid, i16, bool, f64, bool)> = Vec::new();
    let mut seen: Vec<usize> = Vec::new();
    let mut statlists = Vec::new();
    for v in es.iter().flat_map(|e| e.vars()) {
        if v.varlevelsup != 0 || seen.contains(&v.varno) {
            continue;
        }
        seen.push(v.varno);
        let Some((relid, tuples, denied)) = table(v.varno) else {
            continue;
        };
        // (the expression indexes: usually none, no list then)
        let mut ixs: Vec<_> = (cat.indexes_of(relid))
            .filter(|ix| ix.indexprs.is_some() && ix.indpred.is_none())
            .collect();
        ixs.reverse();
        for ix in ixs {
            let (Some(s), None) = (&ix.indexprs, &ix.indpred) else {
                continue;
            };
            let Ok(exprs) = crate::nodes::read::string_to_list(s) else {
                continue;
            };
            let mut exprs = exprs.into_iter();
            for (c, _) in ix.indkey.iter().enumerate().filter(|(_, k)| **k == 0) {
                let Some(mut e) = exprs.next() else { break };
                let unique = ix.indisunique && ix.indnkeyatts == 1 && c == 0;
                // (a unique index makes the expression unique without
                // statistics: examine_variable's isunique)
                if !unique && cat.statistic(ix.indexrelid, c as i16 + 1, false).is_none() {
                    continue;
                }
                super::fold_consts(cat, &mut e);
                super::indxpath::set_varno(&mut e, v.varno);
                super::reduce_nulltests(cat, relid, v.varno, &mut e);
                cands.push((
                    strip(&e).clone(),
                    ix.indexrelid,
                    c as i16 + 1,
                    unique,
                    tuples,
                    denied,
                ));
            }
        }
        // then the expressions of extended statistics objects (their
        // statistics are the object's, `ColStat::of` the expression's
        // position)
        let stats = super::extstats::statlist(cat, relid, v.varno, false);
        for st in stats
            .iter()
            .filter(|s| s.kind == super::extstats::EXPRESSIONS)
        {
            for (k, e) in st.exprs.iter().enumerate() {
                cands.push((
                    strip(e).clone(),
                    st.oid,
                    k as i16 + 1,
                    false,
                    tuples,
                    denied,
                ));
            }
        }
        // (no list for a table without statistics objects)
        if !stats.is_empty() {
            statlists.push((v.varno, stats));
        }
    }
    // find_single_rel_for_clauses (only for statistics objects)
    let single = (!statlists.is_empty()).then(|| {
        let mut rels = es
            .iter()
            .flat_map(|e| e.vars())
            .filter(|v| v.varlevelsup == 0);
        rels.next()
            .map(|v| v.varno)
            .filter(|&r| rels.all(|v| v.varno == r))
    });
    let ext = single
        .flatten()
        .and_then(|r| statlists.into_iter().find(|s| s.0 == r))
        .map(|(varno, stats)| super::extstats::ExtRel {
            varno,
            stats,
            subst: cands.iter().map(|c| &c.0).collect(),
        });
    if cands.is_empty() {
        return clauselist_sel(cat, es, col, ext.as_ref());
    }
    fn subst(cands: &[(Expr, Oid, i16, bool, f64, bool)], e: &mut Expr) {
        if !matches!(e, Expr::Var(_))
            && let Some(k) = cands.iter().position(|c| c.0 == *strip(e))
        {
            let (typ, typmod) = (e.typ(), e.typmod());
            *e = crate::analyze::var(usize::MAX - k, cands[k].2, typ, typmod, 0);
            return;
        }
        for ch in e.children_mut() {
            subst(cands, ch);
        }
    }
    let owned: Vec<Expr> = es
        .iter()
        .map(|&e| {
            let mut e = e.clone();
            subst(&cands, &mut e);
            e
        })
        .collect();
    let refs: Vec<&Expr> = owned.iter().collect();
    let n = cands.len();
    let col = |v: &Var| {
        if v.varno > usize::MAX - n {
            let (_, ix, attno, unique, tuples, acl_denied) = cands[usize::MAX - v.varno];
            Some(ColStat {
                acl_denied,
                ..ColStat::of(cat, ix, attno, tuples, unique)
            })
        } else {
            col(v)
        }
    };
    clauselist_sel(cat, &refs, &col, ext.as_ref())
}

/// A `<`/`>`-style clause on one relation against a pseudo-constant:
/// its variable side and whether it is a low bound.
fn range_clause<'e>(cat: &CatalogSnapshot, e: &'e Expr) -> Option<(&'e Expr, bool)> {
    let Expr::Op(o) = e else { return None };
    if o.kind != OpKind::Op || o.args.len() != 2 {
        return None;
    }
    let mut rels: Vec<usize> = e.vars().iter().map(|v| v.varno).collect();
    rels.sort_unstable();
    rels.dedup();
    if rels.len() != 1 {
        return None;
    }
    let varonleft = if is_pseudo_constant(cat, &o.args[1]) {
        true
    } else if is_pseudo_constant(cat, &o.args[0]) {
        false
    } else {
        return None;
    };
    let lt = match super::support::rest(cat, o.opno) {
        Rest::ScalarLt | Rest::ScalarLe => true,
        Rest::ScalarGt | Rest::ScalarGe => false,
        _ => return None,
    };
    Some(if varonleft {
        (&o.args[0], !lt)
    } else {
        (&o.args[1], lt)
    })
}

fn is_null_const(e: &Expr) -> bool {
    matches!(strip(e), Expr::Const(c) if c.value.is_none())
}

/// `get_restriction_variable`: one side has Vars, the other none; that
/// side (a column, if it is one) and the other.
fn restriction_var(args: &[Expr]) -> Option<(Option<&Var>, &Expr)> {
    let [l, r] = args else { return None };
    fn col(e: &Expr) -> Option<&Var> {
        match strip(e) {
            Expr::Var(v) => Some(v),
            _ => None,
        }
    }
    match (!l.has_vars(), !r.has_vars()) {
        (false, true) => Some((col(l), r)),
        (true, false) => Some((col(r), l)),
        _ => None,
    }
}

/// The constant other side of a restriction clause, if any: `Err` when
/// there is no single-relation variable side or the other isn't a Const.
fn restriction_const(args: &[Expr]) -> std::result::Result<(&Expr, &Const), ()> {
    let [l, r] = args else { return Err(()) };
    let (var, other) = match (!l.has_vars(), !r.has_vars()) {
        (false, true) => (l, r),
        (true, false) => (r, l),
        _ => return Err(()),
    };
    match strip(other) {
        Expr::Const(c) => Ok((var, c)),
        _ => Err(()),
    }
}

/// The pattern kinds of like_support.c's `Pattern_Type`.
#[derive(Clone, Copy, PartialEq)]
enum Pat {
    Like,
    Regex,
    Prefix,
}

/// like_support.c `patternsel_common` (`negate`: the not-match operator,
/// `opno` its negator): `pattern_fixed_prefix` and the selectivity of
/// the rest, and with statistics the histogram, MCVs and
/// `prefix_selectivity`.
#[allow(clippy::too_many_arguments)]
fn pattern_sel(
    cat: &CatalogSnapshot,
    opno: Oid,
    args: &[Expr],
    pat: Pat,
    ci: bool,
    negate: bool,
    col: ColInfo,
    eq: &dyn Fn() -> f64,
) -> f64 {
    let flip = |s: f64| if negate { 1.0 - s } else { s };
    let Ok((var, c)) = restriction_const(args) else {
        return flip(DEFAULT_MATCH_SEL);
    };
    let Some(v) = &c.value else { return 0.0 };
    if !matches!(
        c.consttype,
        types::typoid::TEXT | types::typoid::BPCHAR | types::typoid::VARCHAR | types::typoid::NAME
    ) {
        return flip(DEFAULT_MATCH_SEL);
    }
    let p = v.as_bytes();
    let p = if c.consttype == types::typoid::NAME {
        &p[..p.iter().position(|&b| b == 0).unwrap_or(p.len())]
    } else {
        p
    };
    let (prefix, exact, rest_selec) = match pat {
        Pat::Like => like_fixed_prefix(p, ci),
        Pat::Prefix => (p.to_vec(), false, 1.0),
        // regex_fixed_prefix
        Pat::Regex => {
            let mut cache = types::regexp::RegexCache::new();
            match types::regexp::regexp_fixed_prefix(&mut cache, p, ci) {
                Err(_) => return flip(DEFAULT_MATCH_SEL),
                Ok(None) => (Vec::new(), false, regex_selectivity(p, 0)),
                Ok(Some((s, true))) => (s, true, 1.0),
                Ok(Some((s, false))) => {
                    let r = regex_selectivity(p, s.len());
                    (s, false, r)
                }
            }
        }
    };
    // (examine_variable's vartype: the exposed type, a varchar column
    // relabeled to text is text)
    if let Expr::Var(sv) = strip(var)
        && args[0].has_vars()
        && let Some(s) = super::selfuncs::patternsel(
            cat,
            opno,
            &Var {
                vartype: var.typ(),
                ..sv.clone()
            },
            col(sv),
            v,
            (&prefix, exact),
            rest_selec,
            negate,
        )
    {
        return s;
    }
    if exact {
        return flip(eq());
    }
    // prefix_selectivity without a histogram
    let prefixsel = if !prefix.is_empty() {
        DEFAULT_MATCH_SEL
    } else {
        1.0
    };
    flip((prefixsel * rest_selec).clamp(0.0001, 0.9999))
}

const FIXED_CHAR_SEL: f64 = 0.20;
const CHAR_RANGE_SEL: f64 = 0.25;
const ANY_CHAR_SEL: f64 = 0.9;
const FULL_WILDCARD_SEL: f64 = 5.0;
const PARTIAL_WILDCARD_SEL: f64 = 2.0;

/// like_support.c `like_fixed_prefix` / `like_fixed_prefix_ci` (C ctype)
/// and `like_selectivity` of the rest: (prefix, exact, rest_selec).
fn like_fixed_prefix(p: &[u8], ci: bool) -> (Vec<u8>, bool, f64) {
    let mut pos = 0;
    let mut prefix = Vec::new();
    while pos < p.len() {
        if p[pos] == b'%' || p[pos] == b'_' {
            break;
        }
        if p[pos] == b'\\' {
            pos += 1;
            if pos >= p.len() {
                break;
            }
        }
        if ci && p[pos].is_ascii_alphabetic() {
            break;
        }
        prefix.push(p[pos]);
        pos += 1;
    }
    let exact = pos == p.len();
    // like_selectivity
    let rest = &p[pos..];
    let mut i = rest.iter().take_while(|&&b| b == b'%' || b == b'_').count();
    let mut sel = 1.0;
    while i < rest.len() {
        match rest[i] {
            b'%' => sel *= FULL_WILDCARD_SEL,
            b'_' => sel *= ANY_CHAR_SEL,
            b'\\' => {
                i += 1;
                if i >= rest.len() {
                    break;
                }
                sel *= FIXED_CHAR_SEL;
            }
            _ => sel *= FIXED_CHAR_SEL,
        }
        i += 1;
    }
    (prefix, exact, f64::min(sel, 1.0))
}

/// like_support.c `regex_selectivity`: a pattern without a trailing `$`
/// has a trailing wildcard; the fixed prefix's characters are discounted.
fn regex_selectivity(p: &[u8], fixed_prefix_len: usize) -> f64 {
    let n = p.len();
    let mut sel = if n > 0 && p[n - 1] == b'$' && (n == 1 || p[n - 2] != b'\\') {
        regex_selectivity_sub(&p[..n - 1])
    } else {
        regex_selectivity_sub(p) * FULL_WILDCARD_SEL
    };
    if fixed_prefix_len > 0 {
        let prefixsel = FIXED_CHAR_SEL.powi(fixed_prefix_len as i32);
        if prefixsel > 0.0 {
            sel /= prefixsel;
        }
    }
    sel.clamp(0.0, 1.0)
}

/// like_support.c `regex_selectivity_sub`.
fn regex_selectivity_sub(p: &[u8]) -> f64 {
    let mut sel = 1.0;
    let (mut depth, mut paren_pos) = (0, 0);
    let mut pos = 0;
    while pos < p.len() {
        let top = depth == 0;
        match p[pos] {
            b'(' => {
                if top {
                    paren_pos = pos;
                }
                depth += 1;
            }
            b')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    sel *= regex_selectivity_sub(&p[paren_pos + 1..pos]);
                }
            }
            b'|' if top => {
                sel += regex_selectivity_sub(&p[pos + 1..]);
                break;
            }
            b'[' => {
                pos += 1;
                let neg = p.get(pos) == Some(&b'^');
                if neg {
                    pos += 1;
                }
                if p.get(pos) == Some(&b']') {
                    pos += 1;
                }
                while pos < p.len() && p[pos] != b']' {
                    pos += 1;
                }
                if top {
                    sel *= if neg {
                        1.0 - CHAR_RANGE_SEL
                    } else {
                        CHAR_RANGE_SEL
                    };
                }
            }
            b'.' if top => sel *= ANY_CHAR_SEL,
            b'*' | b'?' | b'+' if top => sel *= PARTIAL_WILDCARD_SEL,
            b'{' => {
                while pos < p.len() && p[pos] != b'}' {
                    pos += 1;
                }
                if top {
                    sel *= PARTIAL_WILDCARD_SEL;
                }
            }
            b'\\' => {
                pos += 1;
                if pos >= p.len() {
                    break;
                }
                if top {
                    sel *= FIXED_CHAR_SEL;
                }
            }
            _ if top && !matches!(p[pos], b'.' | b'*' | b'?' | b'+') => sel *= FIXED_CHAR_SEL,
            _ => {}
        }
        pos += 1;
    }
    f64::min(sel, 1.0)
}

/// array_selfuncs.c `arraycontsel` (`<@` without statistics).
fn arraycontsel(cat: &CatalogSnapshot, opno: Oid, args: &[Expr], col: ColInfo) -> f64 {
    const OVERLAP: Oid = 2750;
    const CONTAINS: Oid = 2751;
    const CONTAINED: Oid = 2752;
    const DEFAULT_CONTAIN_SEL: f64 = 0.005;
    let default = if opno == OVERLAP {
        0.01
    } else {
        DEFAULT_CONTAIN_SEL
    };
    let Ok((var, c)) = restriction_const(args) else {
        return default;
    };
    if c.value.is_none() {
        return 0.0;
    }
    let varonleft = std::ptr::eq(var, &args[0]);
    let op = match opno {
        CONTAINS if !varonleft => CONTAINED,
        CONTAINED if !varonleft => CONTAINS,
        o => o,
    };
    let et = cat.element_type(cat.base_type(c.consttype));
    if et == 0 || et != cat.element_type(cat.base_type(var.typ())) {
        return default;
    }
    let Some(items) = const_array_elems(cat, c) else {
        return default;
    };
    if op == CONTAINS && items.iter().any(Option::is_none) {
        return 0.0;
    }
    if op == CONTAINED {
        return DEFAULT_CONTAIN_SEL;
    }
    let st = match strip(var) {
        Expr::Var(v) => col(v),
        _ => None,
    };
    let elems: Vec<Datum> = items.iter().flatten().cloned().collect();
    if let Some(s) = super::selfuncs::array_contain_overlap(cat, st, et, elems, op == CONTAINS) {
        return s;
    }
    let mut distinct: Vec<Datum> = Vec::new();
    for d in items.into_iter().flatten() {
        if !distinct.contains(&d) {
            distinct.push(d);
        }
    }
    // mcelem_array_contain_overlap_selec: Min(DEFAULT_CONTAIN_SEL, minfreq / 2)
    // in float4
    let elem = (2.0 * DEFAULT_CONTAIN_SEL as f32 / 2.0) as f64;
    let mut sel = if op == CONTAINS { 1.0 } else { 0.0 };
    for _ in &distinct {
        sel = if op == CONTAINS {
            sel * elem
        } else {
            sel + elem - sel * elem
        };
        sel = f64::clamp(sel, 0.0, 1.0);
    }
    sel
}

/// ts_selfuncs.c `tsmatchsel` without statistics.
fn tsmatchsel(args: &[Expr]) -> f64 {
    use types::tsearch::tsquery::{Item, OP_AND, OP_NOT, OP_OR, OP_PHRASE, TsQuery};
    const DEFAULT_TS_MATCH_SEL: f64 = 0.005;
    let Ok((var, c)) = restriction_const(args) else {
        return DEFAULT_TS_MATCH_SEL;
    };
    let Some(v) = &c.value else { return 0.0 };
    if c.consttype != types::typoid::TSQUERY || var.typ() != types::typoid::TSVECTOR {
        return DEFAULT_TS_MATCH_SEL;
    }
    let q = TsQuery::from_bytes(v.as_bytes());
    if q.size() == 0 {
        return 0.0;
    }
    fn rec(items: &[Item], i: usize) -> f64 {
        let s = match items[i] {
            Item::Val(o) if o.prefix => DEFAULT_TS_MATCH_SEL * 4.0,
            Item::Val(_) => DEFAULT_TS_MATCH_SEL,
            Item::Opr(o) => match o.oper {
                OP_NOT => 1.0 - rec(items, i + 1),
                OP_PHRASE | OP_AND => rec(items, i + 1) * rec(items, i + o.left as usize),
                OP_OR => {
                    let (s1, s2) = (rec(items, i + 1), rec(items, i + o.left as usize));
                    s1 + s2 - s1 * s2
                }
                _ => 0.0,
            },
            Item::Stop => 0.0,
        };
        s.clamp(0.0, 1.0)
    }
    rec(&q.items, 0)
}

/// `scalarineqsel` without statistics on `ctid < const` and friends: the
/// constant's position in the table (selfuncs.c).
fn tid_ineq_sel(rest: Rest, args: &[Expr], col: ColInfo) -> Option<f64> {
    let [l, r] = args else { return None };
    let (v, c, var_left) = match (strip(l), strip(r)) {
        (Expr::Var(v), Expr::Const(c)) => (v, c, true),
        (Expr::Const(c), Expr::Var(v)) => (v, c, false),
        _ => return None,
    };
    if v.varattno != -1 || c.consttype != types::typoid::TID {
        return None;
    }
    let st = col(v).filter(|s| s.pages > 0.0)?;
    let (blk, off) = types::tid::tid_parts(c.value.as_ref()?.as_bytes());
    // the caller commutes the clause so the variable is on the left
    let (mut isgt, iseq) = rest.ineq();
    if !var_left {
        isgt = !isgt;
    }
    let mut block = blk as f64;
    let mut density = st.tuples / (st.pages - 0.5);
    if block >= st.pages - 1.0 {
        density *= 0.5;
    }
    if density > 0.0 {
        block += (off as f64 / density).min(1.0);
    }
    let mut selec = block / (st.pages - 0.5);
    if iseq == isgt && st.tuples >= 1.0 {
        selec -= 1.0 / st.tuples;
    }
    if isgt {
        selec = 1.0 - selec;
    }
    Some(selec.clamp(0.0, 1.0))
}

/// rangetypes_selfuncs.c `rangesel` without statistics.
fn rangesel(cat: &CatalogSnapshot, opno: Oid, args: &[Expr]) -> f64 {
    let default = |op: Oid| match op {
        3888 => 0.01,
        3890 | 3892 => 0.005,
        3889 | 3891 => DEFAULT_RANGE_INEQ_SEL,
        3884..=3887 | 3893..=3896 => DEFAULT_INEQ_SEL,
        _ => 0.01,
    };
    let Ok((var, c)) = restriction_const(args) else {
        return default(opno);
    };
    let Some(v) = &c.value else { return 0.0 };
    let op = if !args[0].has_vars() {
        cat.oper(opno).map_or(0, |o| o.oprcom)
    } else {
        opno
    };
    if op == 0 || op == 3889 || op == 3891 || c.consttype != var.typ() {
        return default(op);
    }
    // calc_rangesel with no stats: only an empty constant range is special
    if types::range::range_flags(v.as_bytes()) & types::range::RANGE_EMPTY == 0 {
        return default(op);
    }
    match op {
        3888 | 3895 | 3896 | 3893 | 3894 | 3884 | 3892 | 3885 => 0.0,
        _ => 1.0,
    }
}

/// `scalarineqsel_wrapper` on an analyzed column against a constant.
fn ineq_sel(
    cat: &CatalogSnapshot,
    rest: Rest,
    opno: Oid,
    args: &[Expr],
    col: ColInfo,
) -> Option<f64> {
    let (Some(v), other) = restriction_var(args)? else {
        return None;
    };
    let Expr::Const(c) = strip(other) else {
        return None;
    };
    let (mut isgt, iseq) = rest.ineq();
    let mut op = opno;
    if !args[0].has_vars() {
        op = cat.oper(opno).map_or(0, |o| o.oprcom);
        if op == 0 {
            return None;
        }
        isgt = !isgt;
    }
    super::selfuncs::scalarineqsel(cat, v, col(v), op, isgt, iseq, c)
}

/// The base relations the Vars of `args` read (this query level).
/// How many relations of this level `args` read: 0, 1, or 2 for two or
/// more (without collecting them).
fn nrels(args: &[Expr]) -> usize {
    fn walk(e: &Expr, first: &mut Option<usize>) -> bool {
        if let Expr::Var(v) = e
            && v.varlevelsup == 0
        {
            match *first {
                None => *first = Some(v.varno),
                Some(f) if f != v.varno => return true,
                _ => {}
            }
        }
        e.children().any(|c| walk(c, first))
    }
    let mut first = None;
    if args.iter().any(|a| walk(a, &mut first)) {
        2
    } else {
        first.is_some() as usize
    }
}

/// `function_selectivity` (plancat.c): the support function's
/// `SupportRequestSelectivity`, else the default.
fn function_selectivity(cat: &CatalogSnapshot, f: &FuncExpr, col: ColInfo) -> f64 {
    const DEFAULT: f64 = 0.3333333333333333;
    let Some(s) = super::support::ext_support(cat, f.funcid) else {
        return DEFAULT;
    };
    let is_join = nrels(&f.args) > 1;
    let cpu = super::support::CPU_OPERATOR_COST;
    let ask = |cx: &dyn ext::Cx, c: &ext::planner::Call| s.selectivity(cx, c, is_join);
    super::support::with_call(cat, f.funcid, &f.args, f.inputcollid, col, cpu, ask)
        .map_or(DEFAULT, |s| s.clamp(0.0, 1.0))
}

/// [`op_selectivity`] for a support function's `restriction_selectivity`.
pub(crate) fn op_clause_selectivity(
    cat: &CatalogSnapshot,
    opno: Oid,
    args: &[Expr],
    col: ColInfo,
) -> f64 {
    op_selectivity(cat, opno, args, col)
}

/// An extension's estimator of `opno` (`oprjoin` for a join clause,
/// else `oprrest`), if it has one.
fn ext_op_selectivity(
    cat: &CatalogSnapshot,
    rest: Rest,
    opno: Oid,
    args: &[Expr],
    col: ColInfo,
) -> Option<f64> {
    use super::support as sp;
    let f = match (nrels(args) > 1, rest) {
        (true, _) => sp::ext_join(cat, opno)?,
        (false, Rest::Ext(f)) => f,
        _ => return None,
    };
    let xargs: Vec<_> = args.iter().map(|a| sp::arg(cat, a, col)).collect();
    let clause = ext::planner::OpClause {
        operator: opno,
        args: &xargs,
        collation: (args.iter().map(|e| e.collation()))
            .find(|c| *c != 0)
            .unwrap_or(0),
    };
    Some(sp::sel(f(&sp::no_cx(), &clause), 0.5))
}

/// An operator clause by its `oprrest` estimator (or an extension's
/// `oprjoin` for a join clause).
fn op_selectivity(cat: &CatalogSnapshot, opno: Oid, args: &[Expr], col: ColInfo) -> f64 {
    let rest = super::support::rest(cat, opno);
    if let Some(s) = ext_op_selectivity(cat, rest, opno, args, col) {
        return s;
    }
    let null_other = restriction_var(args).is_some_and(|(_, o)| is_null_const(o));
    let eqsel = |opno: Oid, negate: bool| {
        // var_eq_const / var_eq_non_const: 1 / ndistinct of the column
        // (of an expression: its relation's size if small)
        let flip = |s: f64| if negate { 1.0 - s } else { s };
        if let Some((v, other)) = restriction_var(args) {
            return match v {
                Some(v) => {
                    let st = col(v);
                    let varonleft = args[0].has_vars();
                    let with_stats = match est_strip(other) {
                        Expr::Const(c) => c.value.as_ref().and_then(|cv| {
                            super::selfuncs::var_eq_const(cat, v, st, opno, cv, varonleft, negate)
                        }),
                        _ => super::selfuncs::var_eq_non_const(cat, v, st, negate),
                    };
                    with_stats.unwrap_or_else(|| flip(1.0 / numdistinct(v, st)))
                }
                None => {
                    let side = if !args[0].has_vars() {
                        &args[1]
                    } else {
                        &args[0]
                    };
                    let vs = side.vars();
                    let st = col(vs[0]).filter(|_| vs.iter().all(|v| v.varno == vs[0].varno));
                    let fake = Var {
                        varattno: 1,
                        vartype: side.typ(),
                        ..vs[0].clone()
                    };
                    flip(1.0 / numdistinct(&fake, st.map(ColStat::expr)))
                }
            };
        }
        // both sides read the one relation: a restriction clause that
        // get_restriction_variable can't split (eqsel_internal's default)
        if nrels(args) == 1 {
            return flip(DEFAULT_EQ_SEL);
        }
        let vars: Vec<&Var> = args
            .iter()
            .filter_map(|a| match strip(a) {
                Expr::Var(v) => Some(v),
                _ => None,
            })
            .collect();
        flip(match vars.as_slice() {
            [] => DEFAULT_EQ_SEL,
            [a, b]
                if a.varno != b.varno
                    && let Some(s) =
                        super::selfuncs::eqjoinsel_inner(cat, opno, (a, col(a)), (b, col(b))) =>
            {
                s
            }
            // var op var of one relation: get_restriction_variable fails
            [a, b] if a.varno == b.varno && a.varlevelsup == b.varlevelsup => DEFAULT_EQ_SEL,
            [v] => {
                // a column = an expression of one relation (eqjoinsel
                // without MCVs): the expression's ndistinct is its
                // relation's size if small (get_variable_numdistinct)
                let other = args.iter().map(strip).find(|a| !matches!(a, Expr::Var(_)));
                let ovs = other.map(|o| o.vars()).unwrap_or_default();
                let nd2 = match ovs.first() {
                    Some(o) if ovs.iter().all(|x| x.varno == o.varno) && o.varno != v.varno => {
                        let fake = Var {
                            varattno: 1,
                            vartype: other.unwrap().typ(),
                            ..(*o).clone()
                        };
                        numdistinct(&fake, col(o).map(ColStat::expr))
                    }
                    // (of several relations: no relation to size it by,
                    // get_variable_numdistinct's default)
                    Some(_) => DEFAULT_NUM_DISTINCT,
                    _ => 0.0,
                };
                let st = col(v);
                let nf = if nd2 > 0.0 {
                    super::selfuncs::nullfrac(st)
                } else {
                    0.0
                };
                (1.0 - nf) / numdistinct(v, st).max(nd2)
            }
            vs => {
                let nd = vs
                    .iter()
                    .map(|v| numdistinct(v, col(v)))
                    .fold(0.0, f64::max);
                1.0 / nd
            }
        })
    };
    let eq = || eqsel(opno, false);
    match rest {
        _ if rest.is_scalar_ineq() && null_other => 0.0,
        Rest::Eq | Rest::Neq if null_other => 0.0,
        Rest::Eq => eq(),
        Rest::Neq => match cat.oper(opno).map_or(0, |o| o.oprnegate) {
            0 => 1.0 - DEFAULT_EQ_SEL,
            neg => eqsel(neg, true),
        },
        Rest::ScalarLt | Rest::ScalarLe | Rest::ScalarGt | Rest::ScalarGe => {
            ineq_sel(cat, rest, opno, args, col)
                .or_else(|| tid_ineq_sel(rest, args, col))
                .unwrap_or(DEFAULT_INEQ_SEL)
        }
        Rest::Like | Rest::ICLike | Rest::RegexEq | Rest::ICRegexEq | Rest::Prefix => {
            let pat = match rest {
                Rest::Like | Rest::ICLike => Pat::Like,
                Rest::Prefix => Pat::Prefix,
                _ => Pat::Regex,
            };
            let ci = matches!(rest, Rest::ICLike | Rest::ICRegexEq);
            pattern_sel(cat, opno, args, pat, ci, false, col, &eq)
        }
        Rest::NLike | Rest::ICNLike | Rest::RegexNe | Rest::ICRegexNe => {
            let pat = if matches!(rest, Rest::NLike | Rest::ICNLike) {
                Pat::Like
            } else {
                Pat::Regex
            };
            let ci = matches!(rest, Rest::ICNLike | Rest::ICRegexNe);
            let neg = cat.oper(opno).map_or(0, |o| o.oprnegate);
            pattern_sel(cat, neg, args, pat, ci, true, col, &eq)
        }
        Rest::ArrayCont => arraycontsel(cat, opno, args, col),
        Rest::TsMatch => tsmatchsel(args),
        Rest::Matching => 0.010,
        Rest::Area => 0.005,
        Rest::Cont => 0.001,
        Rest::Range => rangesel(cat, opno, args),
        // network_selfuncs.c networksel without statistics
        Rest::Network => match restriction_const(args) {
            Ok((_, c)) if c.value.is_none() => 0.0,
            _ if opno == 3552 => 0.01,
            _ => 0.005,
        },
        Rest::Position => 0.1,
        Rest::Ext(_) | Rest::Other => 0.5,
    }
}

/// `clauselist_selectivity` with `JOIN_SEMI`/`JOIN_ANTI` (the same) and no
/// statistics: the fraction of outer rows with a match. `inner` says
/// which Vars are the join's inner (RHS) side, `rel_rows` a Var's base
/// relation rows after its restrictions, `inner_rows` the RHS rows.
pub fn semi_selectivity(
    cat: &CatalogSnapshot,
    es: &[&Expr],
    col: ColInfo,
    inner: &dyn Fn(&Var) -> bool,
    rel_rows: &dyn Fn(&Var) -> Option<f64>,
    inner_rows: f64,
) -> f64 {
    es.iter()
        .map(|e| semi_clause_selectivity(cat, e, col, inner, rel_rows, inner_rows))
        .product()
}

/// `eqjoinsel` → `eqjoinsel_semi` (selfuncs.c) and `neqjoinsel`'s semi
/// case without statistics; other clauses as for an inner join.
fn semi_clause_selectivity(
    cat: &CatalogSnapshot,
    e: &Expr,
    col: ColInfo,
    inner: &dyn Fn(&Var) -> bool,
    rel_rows: &dyn Fn(&Var) -> Option<f64>,
    inner_rows: f64,
) -> f64 {
    let normal = || clause_selectivity(cat, e, col);
    let Expr::Op(o) = e else { return normal() };
    if o.kind != OpKind::Op || o.args.len() != 2 {
        return normal();
    }
    let rest = super::support::rest(cat, o.opno);
    let side_of = |a: &Expr| {
        let vs = a.vars();
        if vs.is_empty() {
            None
        } else if vs.iter().all(|v| inner(v)) {
            Some(true)
        } else if vs.iter().all(|v| !inner(v)) {
            Some(false)
        } else {
            None
        }
    };
    let (l, r) = (side_of(&o.args[0]), side_of(&o.args[1]));
    let (outer_arg, inner_arg) = match (l, r) {
        (Some(false), Some(true)) => (&o.args[0], &o.args[1]),
        (Some(true), Some(false)) => (&o.args[1], &o.args[0]),
        _ => return normal(),
    };
    match rest {
        Rest::Neq => return 1.0,
        Rest::Eq => {}
        _ => return normal(),
    }
    // get_variable_numdistinct of a side, and its base relation's rows
    let nd = |a: &Expr| -> (f64, bool, Option<f64>) {
        let vs = a.vars();
        let one = vs.iter().all(|v| v.varno == vs[0].varno);
        let rows = if one { rel_rows(vs[0]) } else { None };
        let (n, d) = match strip(a) {
            Expr::Var(v) => numdistinct_ex(v, col(v)),
            _ => {
                let fake = Var {
                    varattno: 1,
                    vartype: a.typ(),
                    ..vs[0].clone()
                };
                let st = col(vs[0]).filter(|_| one);
                numdistinct_ex(&fake, st.map(ColStat::expr))
            }
        };
        (n, d, rows)
    };
    let (nd1, d1, _) = nd(outer_arg);
    let (mut nd2, mut d2, rows2) = nd(inner_arg);
    let selec_inner = normal();
    if let Some(r) = rows2
        && nd2 >= r
    {
        nd2 = r;
        d2 = false;
    }
    if nd2 >= inner_rows {
        nd2 = inner_rows;
        d2 = false;
    }
    let var = |a: &Expr| match strip(a) {
        Expr::Var(v) => Some((v.clone(), col(v))),
        _ => None,
    };
    let (v1, v2) = (var(outer_arg), var(inner_arg));
    let selec = super::selfuncs::eqjoinsel_semi(
        cat,
        o.opno,
        v1.as_ref().map(|(v, s)| (v, *s)),
        v2.as_ref().map(|(v, s)| (v, *s)),
        (nd1, d1),
        (nd2, d2),
    );
    selec.min(inner_rows * selec_inner)
}

/// A column's relation: (key, tuples, rows after its restrictions, the
/// column, the table scanned (0: not a table, no extended statistics)).
pub type RelInfo<'a, 'c> = &'a dyn Fn(&Var) -> Option<GroupRelInfo<'c>>;

/// What [`RelInfo`] gives.
pub type GroupRelInfo<'a> = (usize, f64, f64, ColStat<'a>, Oid);

type GroupRel<'a> = Option<GroupRelInfo<'a>>;

/// One `GroupVarInfo`: a Var, or an expression with statistics.
enum GroupItem<'e> {
    Var(&'e Var),
    Expr(&'e Expr),
}

/// `estimate_num_groups`: the Vars of the grouping expressions (an
/// expression an extended statistics object has statistics on counts as
/// one), per relation (`rel` gives its tuples and rows), each
/// `DEFAULT_NUM_DISTINCT` or the relation's size unless analyzed, a
/// relation's several taken together where an extended statistics
/// object has their ndistinct (`estimate_multivariate_ndistinct`),
/// clamped to the input.
pub fn num_groups(cat: &CatalogSnapshot, exprs: &[&Expr], input_rows: f64, rel: RelInfo) -> f64 {
    // (item, its relation, ndistinct)
    let mut vars: Vec<(GroupItem, GroupRel, f64)> = Vec::new();
    // boolean items: 2 groups each, not looked into (selfuncs.c
    // estimate_num_groups' short-circuit)
    let mut n = 1.0f64;
    for &e in exprs {
        if e.typ() == typoid::BOOL {
            n *= 2.0;
            continue;
        }
        // a variable-free volatile item: each row its own group
        if !e.has_vars() && func_volatility(cat, e, b'v') {
            return input_rows;
        }
        if let Some((info, nd)) = expr_numdistinct(cat, e, rel) {
            if !vars
                .iter()
                .any(|x| matches!(x.0, GroupItem::Expr(y) if y == e))
            {
                vars.push((GroupItem::Expr(e), Some(info), nd));
            }
            continue;
        }
        for v in e.vars() {
            let same = |x: &(GroupItem, GroupRel, f64)| matches!(x.0, GroupItem::Var(y) if y.varno == v.varno && y.varattno == v.varattno);
            if !vars.iter().any(same) {
                let info = rel(v);
                vars.push((GroupItem::Var(v), info, numdistinct(v, info.map(|i| i.3))));
            }
        }
    }
    if vars.is_empty() {
        return n.ceil().min(input_rows).max(1.0);
    }
    // group by relation, in order of appearance
    let mut rels: Vec<Vec<usize>> = Vec::new();
    for (i, x) in vars.iter().enumerate() {
        let key = x.1.map(|i| i.0);
        match (rels.iter_mut()).find(|r| key.is_some() && vars[r[0]].1.map(|i| i.0) == key) {
            Some(r) => r.push(i),
            None => rels.push(vec![i]),
        }
    }
    for members in rels {
        let info = vars[members[0]].1;
        let (mut d, mut max, mut cnt) = (1.0f64, 1.0f64, 0);
        let mut rest = members;
        while !rest.is_empty() {
            if let Some((mv, left)) = multivariate_ndistinct(cat, &vars, &rest) {
                d *= mv;
                max = max.max(mv);
                cnt += 1;
                rest = left;
            } else {
                for i in rest {
                    d *= vars[i].2;
                    max = max.max(vars[i].2);
                    cnt += 1;
                }
                break;
            }
        }
        if let Some((_, tuples, rows, _, _)) = info
            && tuples > 0.0
        {
            let clamp = if cnt > 1 {
                let c = tuples * 0.1;
                if c < max { max.min(tuples) } else { c }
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

/// `examine_variable` of a grouping expression over one table that an
/// extended statistics object has statistics on: its relation and
/// `get_variable_numdistinct`.
fn expr_numdistinct<'c>(
    cat: &CatalogSnapshot,
    e: &Expr,
    rel: RelInfo<'_, 'c>,
) -> Option<(GroupRelInfo<'c>, f64)> {
    let e = strip(e);
    if matches!(e, Expr::Var(_)) {
        return None;
    }
    let vars = e.vars();
    let v = *vars.first()?;
    if vars
        .iter()
        .any(|x| x.varlevelsup != 0 || x.varno != v.varno)
    {
        return None;
    }
    let info = rel(v)?;
    if info.4 == 0 {
        return None;
    }
    let inh = info.3.inh;
    let stats = super::extstats::statlist(cat, info.4, v.varno, inh);
    let (oid, pos) = (stats.iter())
        .filter(|s| s.kind == super::extstats::EXPRESSIONS)
        .find_map(|s| Some((s.oid, s.exprs.iter().position(|x| strip(x) == e)?)))?;
    let mut st = ColStat::of(cat, oid, pos as i16 + 1, info.1, false);
    if inh {
        st = st.inherited(cat);
    }
    st.stats?;
    let Expr::Var(dummy) = crate::analyze::var(0, 0, e.typ(), e.typmod(), 0) else {
        return None;
    };
    Some((info, numdistinct(&dummy, Some(st))))
}

/// `estimate_multivariate_bucketsize`: the bucket size of a hash join's
/// inner keys `keys` that a relation's extended statistics have the
/// ndistinct of together (1 if none), and the positions of the other keys
/// (to estimate one by one). `table` gives a relation's table.
pub(crate) fn multivariate_bucketsize(
    cat: &CatalogSnapshot,
    keys: &[&Expr],
    table: &dyn Fn(usize) -> Option<Oid>,
) -> (f64, Vec<usize>) {
    if keys.len() <= 1 {
        return (1.0, (0..keys.len()).collect());
    }
    let mut clauses: Vec<usize> = (0..keys.len()).collect();
    let mut other = Vec::new();
    let mut ndistinct = 1.0f64;
    while !clauses.is_empty() {
        let mut group: Option<(usize, Oid)> = None;
        // (item, relation, ndistinct) and the key each came from
        let mut vars: Vec<(GroupItem, GroupRel, f64)> = Vec::new();
        let mut origin = Vec::new();
        let mut keep = Vec::new();
        for &k in &clauses {
            let e = keys[k];
            let rels: std::collections::BTreeSet<usize> = (e.vars().into_iter())
                .filter(|v| v.varlevelsup == 0)
                .map(|v| v.varno)
                .collect();
            let single = (rels.len() == 1).then(|| *rels.first().unwrap());
            let rel = single.and_then(|r| Some((r, table(r)?)));
            let Some((r, relid)) = rel
                .filter(|&(r, relid)| !super::extstats::statlist(cat, relid, r, false).is_empty())
            else {
                other.push(k);
                continue;
            };
            match group {
                None => group = Some((r, relid)),
                Some((g, _)) if g != r => {
                    keep.push(k);
                    continue;
                }
                _ => {}
            }
            let item = match e {
                Expr::Var(v) => GroupItem::Var(v),
                _ => GroupItem::Expr(e),
            };
            let dup = vars.iter().any(|x| match (&x.0, &item) {
                (GroupItem::Var(a), GroupItem::Var(b)) => a == b,
                (GroupItem::Expr(a), GroupItem::Expr(b)) => a == b,
                _ => false,
            });
            if dup {
                keep.push(k);
                continue;
            }
            vars.push((item, Some((r, 0.0, 0.0, ColStat::default(), relid)), 0.0));
            origin.push(k);
        }
        clauses = keep;
        if vars.len() < 2 {
            other.extend(origin);
            continue;
        }
        let mut rest: Vec<usize> = (0..vars.len()).collect();
        while let Some((mv, left)) = multivariate_ndistinct(cat, &vars, &rest) {
            ndistinct = ndistinct.max(mv);
            rest = left;
        }
        other.extend(rest.into_iter().map(|i| origin[i]));
    }
    (1.0 / ndistinct, other)
}

/// `estimate_multivariate_ndistinct`: the ndistinct of the extended
/// statistics object over most of the items `rest` (of one relation),
/// and the items it doesn't cover.
fn multivariate_ndistinct(
    cat: &CatalogSnapshot,
    vars: &[(GroupItem, GroupRel, f64)],
    rest: &[usize],
) -> Option<(f64, Vec<usize>)> {
    use super::extstats::{NDISTINCT, StatInfo};
    let (varno, _, _, col, relid) = vars[*rest.first()?].1?;
    if relid == 0 {
        return None;
    }
    let stats = super::extstats::statlist(cat, relid, varno, col.inh);
    let in_keys = |st: &StatInfo, i: usize| match vars[i].0 {
        GroupItem::Var(v) => v.varattno > 0 && st.keys.contains(&v.varattno),
        GroupItem::Expr(_) => false,
    };
    let expr_pos = |st: &StatInfo, i: usize| match vars[i].0 {
        GroupItem::Expr(e) => st.exprs.iter().position(|x| x == e),
        GroupItem::Var(_) => None,
    };
    let (mut best, mut nv, mut ne) = (None, 0, 0);
    for st in stats.iter().filter(|s| s.kind == NDISTINCT) {
        let sv = rest.iter().filter(|&&i| in_keys(st, i)).count();
        let se = rest.iter().filter(|&&i| expr_pos(st, i).is_some()).count();
        if sv + se < 2 {
            continue;
        }
        if se > ne || (se == ne && sv > nv) {
            (best, nv, ne) = (Some(st), sv, se);
        }
    }
    let st = best?;
    let d = cat.statext_data(st.oid, st.inh)?.get(2)?.as_ref()?;
    let items = types::pgstats::ndistinct_deserialize(d.as_bytes()).ok()?;
    let offset = if st.exprs.is_empty() {
        0
    } else {
        st.exprs.len() as i32 + 1
    };
    let mut matched = std::collections::BTreeSet::new();
    for &i in rest {
        match vars[i].0 {
            GroupItem::Var(v) if in_keys(st, i) => {
                matched.insert(v.varattno as i32 + offset);
            }
            _ => {
                if let Some(p) = expr_pos(st, i) {
                    matched.insert(-(p as i32 + 1) + offset);
                }
            }
        }
    }
    let item = items.iter().find(|it| {
        it.attrs.len() == matched.len()
            && (it.attrs.iter()).all(|a| matched.contains(&(*a as i32 + offset)))
    })?;
    let left = (rest.iter().copied())
        .filter(|&i| !in_keys(st, i) && expr_pos(st, i).is_none())
        .collect();
    Some((item.ndistinct, left))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regex_selectivity_matches_stock() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
        // 'a1$': two fixed characters, anchored at the end
        assert!(close(regex_selectivity(b"a1$", 0), 0.04));
        // '^abc' with prefix "abc": the prefix's characters discounted
        assert!(close(regex_selectivity(b"^abc", 3), 1.0));
        // 'x(a|b)[^c].*y': alternatives summed in the group
        let want = 0.2 * 0.4 * 0.75 * 0.9 * 2.0 * 0.2 * 5.0;
        assert!(close(regex_selectivity(b"x(a|b)[^c].*y", 0), want));
        assert!(close(regex_selectivity(b"a|b", 0), 1.0));
    }

    // Stock's estimates for `t(a int, b text)`, never analyzed (1270 rows).
    #[test]
    fn sort_and_limit_match_stock() {
        let p = Params {
            seq_page_cost: 1.0,
            random_page_cost: 4.0,
            cpu_tuple_cost: 0.01,
            cpu_operator_cost: 0.0025,
            cpu_index_tuple_cost: 0.005,
            work_mem: 4096.0,
            effective_cache_size: 524288.0,
            hash_mem_multiplier: 2.0,
            ..Params::default()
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

    // `t1 join t2 on t1.a = t2.a`, t2 (2260 rows) probing a hash of t1.
    #[test]
    fn hashjoin_matches_stock() {
        let p = Params::default();
        let outer = Est {
            startup: 0.0,
            total: 32.60,
            rows: 2260.0,
            width: 8,
        };
        let inner = Est {
            startup: 0.0,
            total: 22.70,
            rows: 1270.0,
            width: 36,
        };
        assert_eq!(p.hash_table_size(1270.0, 36), (2048.0, 1.0));
        let hqc = QualCost {
            startup: 0.0,
            per_tuple: 0.0025,
        };
        let (e, batches) = p.hashjoin(
            outer,
            inner,
            1,
            &|_| (0.1, 1.0),
            hqc,
            QualCost::default(),
            14351.0,
            14351.0,
        );
        assert_eq!(format!("{:.2}..{:.2}", e.startup, e.total), "38.58..579.11");
        assert_eq!(batches, 1.0);
        // 1e6 rows of 100 bytes don't fit in 8MB
        assert!(p.hash_table_size(1.0e6, 100).1 > 1.0);
    }

    #[test]
    fn mergejoin_matches_stock() {
        let p = Params::default();
        let input = |rows: f64, total: f64, width: i32| Est {
            startup: 0.0,
            total,
            rows,
            width,
        };
        // two sorted seq scans (stock: Sort 88.17..91.35, 158.51..164.16)
        let outer = p.sort(input(1270.0, 22.70, 36), None);
        let inner = p.sort(input(2260.0, 32.60, 8), None);
        let qc = QualCost {
            startup: 0.0,
            per_tuple: 0.0025,
        };
        let (bare, mat, mat_cheaper) =
            p.mergejoin(outer, inner, qc, QualCost::default(), 14351.0, 14351.0);
        assert_eq!(
            format!("{:.2}..{:.2}", bare.startup, bare.total),
            "246.68..468.29"
        );
        assert!(!mat_cheaper && mat.total > bare.total);
    }
}
