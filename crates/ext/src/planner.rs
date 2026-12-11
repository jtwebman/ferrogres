//! Planner integration: an operator's selectivity estimators (`oprrest`,
//! `oprjoin`; upstream's utils/selfuncs.h) and a function's planner
//! support function (`prosupport`; nodes/supportnodes.h), registered under
//! the C symbol the catalog row names, like any other [`Function`]:
//! [`Function::RestrictSel`], [`Function::JoinSel`],
//! [`Function::Support`]. The server's own estimators and support
//! functions are chosen the same way, by the symbol of their
//! `LANGUAGE internal` row, never by a function's name.
//!
//! An estimator sees the clause's arguments as [`Arg`]s: constants with
//! their value, table columns with their table's row estimate and their
//! pg_statistic row ([`ColumnStats`]: null fraction, distinct count, the
//! MCV list, histogram and any extension-defined slot kinds), and other
//! expressions by type only.
//!
//! [`Function`]: crate::Function
//! [`Function::RestrictSel`]: crate::Function::RestrictSel
//! [`Function::JoinSel`]: crate::Function::JoinSel
//! [`Function::Support`]: crate::Function::Support

use crate::{Cx, Datum, Oid, Result};

/// pg_statistic slot kinds (`STATISTIC_KIND_*`, catalog/pg_statistic.h).
/// Kinds 100-199 are reserved for extensions (PostGIS uses 100-102).
pub mod statistic_kind {
    pub const MCV: i16 = 1;
    pub const HISTOGRAM: i16 = 2;
    pub const CORRELATION: i16 = 3;
    pub const MCELEM: i16 = 4;
    pub const DECHIST: i16 = 5;
    pub const RANGE_LENGTH_HISTOGRAM: i16 = 6;
    pub const BOUNDS_HISTOGRAM: i16 = 7;
}

/// One slot of a pg_statistic row (`AttStatsSlot`).
#[derive(Clone, Debug, Default)]
pub struct StatSlot {
    /// `stakindN`.
    pub kind: i16,
    /// `staopN`: the operator the slot was built with.
    pub op: Oid,
    /// `stacollN`.
    pub coll: Oid,
    /// `stanumbersN` (frequencies, a correlation, ...).
    pub numbers: Vec<f64>,
    /// `stavaluesN`.
    pub values: Vec<Datum>,
    /// The values' type: 0 is the column's (also the element type of
    /// `stavaluesN` as read back).
    pub values_type: Oid,
}

/// A column's pg_statistic row.
#[derive(Clone, Debug, Default)]
pub struct ColumnStats {
    /// `stanullfrac`.
    pub nullfrac: f64,
    /// `stawidth`.
    pub width: i32,
    /// `stadistinct`: > 0 a count, < 0 minus a fraction of the rows,
    /// 0 unknown.
    pub distinct: f64,
    pub slots: Vec<StatSlot>,
}

impl ColumnStats {
    /// The slot of kind `kind`, if any (`get_attstatsslot`).
    pub fn slot(&self, kind: i16) -> Option<&StatSlot> {
        self.slots.iter().find(|s| s.kind == kind)
    }
}

/// An argument of a clause or call, as the planner knows it.
#[derive(Clone, Debug)]
pub enum Arg {
    /// A constant (or a parameter whose value the planner knows).
    Const { typ: Oid, value: Option<Datum> },
    /// A column of a table. `rel` tells the tables of a join clause
    /// apart; `tuples` is the table's row estimate; `stats` its
    /// pg_statistic row if analyzed.
    Column {
        typ: Oid,
        rel: u32,
        tuples: f64,
        stats: Option<ColumnStats>,
    },
    /// Any other expression.
    Expr { typ: Oid },
}

impl Arg {
    pub fn typ(&self) -> Oid {
        match self {
            Arg::Const { typ, .. } | Arg::Column { typ, .. } | Arg::Expr { typ } => *typ,
        }
    }
}

/// An operator clause an estimator is asked about.
pub struct OpClause<'a> {
    pub operator: Oid,
    pub args: &'a [Arg],
    /// The input collation.
    pub collation: Oid,
}

/// A restriction estimator (`oprrest`): the fraction of rows that pass.
pub type RestrictSelFn = fn(&dyn Cx, &OpClause) -> Result<f64>;
/// A join estimator (`oprjoin`): the fraction of the cross product that
/// passes (inner join).
pub type JoinSelFn = fn(&dyn Cx, &OpClause) -> Result<f64>;

/// The planner's side of a support request.
pub trait Planner {
    /// `restriction_selectivity` / `join_selectivity` of operator `opno`
    /// applied to the call's arguments.
    fn operator_selectivity(&self, opno: Oid) -> f64;
    /// The `cpu_operator_cost` setting.
    fn cpu_operator_cost(&self) -> f64;
}

/// A call of the function a support function serves.
pub struct Call<'a> {
    pub funcid: Oid,
    pub args: &'a [Arg],
    /// The input collation.
    pub collation: Oid,
    pub planner: &'a dyn Planner,
}

/// An expression a support function builds: the host types it from the
/// catalogs (an operator's or function's result type).
#[derive(Clone, Debug)]
pub enum Expr {
    /// The call's argument `i`, as is.
    Arg(usize),
    Const {
        typ: Oid,
        value: Option<Datum>,
    },
    Op {
        opno: Oid,
        args: Vec<Expr>,
    },
    Func {
        funcid: Oid,
        args: Vec<Expr>,
    },
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

/// The index column of a `SupportRequestIndexCondition`.
pub struct IndexColumn {
    /// The call's argument that is the index column.
    pub indexarg: usize,
    pub opfamily: Oid,
    pub collation: Oid,
}

/// What a `SupportRequestIndexCondition` gives: index quals (operator
/// clauses of the column's opfamily, the column as [`Expr::Arg`]) and
/// whether they are lossy (the call is checked again).
pub struct IndexCondition {
    pub quals: Vec<Expr>,
    pub lossy: bool,
}

/// A planner support function (`prosupport`), registered as
/// [`Function::Support`](crate::Function::Support) under its symbol. Each
/// method is one `SupportRequest*`; `None` is "no help" (the planner's
/// default).
pub trait SupportFunction: Sync {
    /// `SupportRequestSimplify`: an equivalent expression.
    fn simplify(&self, cx: &dyn Cx, call: &Call) -> Result<Option<Expr>> {
        let _ = (cx, call);
        Ok(None)
    }
    /// `SupportRequestSelectivity` of a boolean function used as a
    /// qual (`is_join`: a join clause).
    fn selectivity(&self, cx: &dyn Cx, call: &Call, is_join: bool) -> Result<Option<f64>> {
        let _ = (cx, call, is_join);
        Ok(None)
    }
    /// `SupportRequestCost`: (startup, per call) cost.
    fn cost(&self, cx: &dyn Cx, call: &Call) -> Result<Option<(f64, f64)>> {
        let _ = (cx, call);
        Ok(None)
    }
    /// `SupportRequestRows`: the rows a set-returning call returns.
    fn rows(&self, cx: &dyn Cx, call: &Call) -> Result<Option<f64>> {
        let _ = (cx, call);
        Ok(None)
    }
    /// `SupportRequestInlineInFrom`: the SQL of a `SELECT` replacing the
    /// call in FROM, analyzed as an SQL function's body would be (the
    /// call's arguments are `$1`...; the result is not checked against the
    /// function's). `None`: not inlined.
    fn inline_in_from(&self, cx: &dyn Cx, call: &Call) -> Result<Option<String>> {
        let _ = (cx, call);
        Ok(None)
    }
    /// `SupportRequestIndexCondition`: index quals for the call.
    fn index_condition(
        &self,
        cx: &dyn Cx,
        call: &Call,
        index: &IndexColumn,
    ) -> Result<Option<IndexCondition>> {
        let _ = (cx, call, index);
        Ok(None)
    }
}

/// The column ANALYZE computes statistics for.
pub struct AnalyzeColumn {
    pub typ: Oid,
    pub typmod: i32,
    pub collation: Oid,
    /// The statistics target (`attstattarget`, else
    /// `default_statistics_target`).
    pub target: i32,
}

/// A type's ANALYZE function (`typanalyze`), registered as
/// [`Function::TypAnalyze`](crate::Function::TypAnalyze) under its
/// symbol: `CREATE TYPE ... (ANALYZE = f)` makes ANALYZE compute that
/// type's columns' statistics with it instead of the standard ones.
pub trait TypAnalyze: Sync {
    /// The sample rows wanted (`minrows`).
    fn min_rows(&self, column: &AnalyzeColumn) -> usize {
        300 * column.target.max(1) as usize
    }
    /// `compute_stats`: the statistics of `sample` (`None`: NULL) of a
    /// table of about `total_rows` rows; `None` stores none. A slot's
    /// values are of the column's type unless its `values_type` says.
    fn compute(
        &self,
        cx: &dyn Cx,
        column: &AnalyzeColumn,
        sample: &[Option<Datum>],
        total_rows: f64,
    ) -> Result<Option<ColumnStats>>;
}
