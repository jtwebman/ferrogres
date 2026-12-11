//! `test_planner`: planner integration on the extension API
//! ([`ext::planner`]), for tests only (the `testpl` feature, which the
//! server's tests turn on). crates/server/tests/sql/test_planner*.sql use
//! it:
//! - `test_support_func`: regress.c's own (SupportRequestSelectivity as
//!   int4eq's, SupportRequestCost, SupportRequestRows of
//!   generate_series_int4), so stock with regress.so gives the same plans;
//!   plus SupportRequestSimplify (`f(x, 0)` is `x`) and
//!   SupportRequestIndexCondition (`f(col, v)` is `col = v`) for int4eq-
//!   and int4pl-like functions.
//! - `test_eqsel`: a restriction estimator computing selfuncs.c's
//!   `var_eq_const` from the column's statistics (MCV list, null
//!   fraction, distinct count), so it estimates as stock's `eqsel` does.
//! - `test_fixedsel` / `test_fixedjoinsel`: 0.0123 / 0.000321, to see
//!   them used.
//! - `test_typanalyze`: a typanalyze for an int4-like type storing the
//!   fraction of even values in a slot of kind [`KIND_EVEN`], which
//!   `test_evensel` reads back.

use ext::planner::{
    AnalyzeColumn, Arg, Call, ColumnStats, Expr, IndexColumn, IndexCondition, OpClause, StatSlot,
    SupportFunction, TypAnalyze, statistic_kind,
};
use ext::{Cx, Datum, Function, Library, Oid, Registry, Result};

pub const LIBRARY: Library = Library {
    name: "test_planner",
    register: |r: &mut Registry| {
        r.add("test_support_func", Function::Support(&TEST_SUPPORT));
        r.add("test_eqsel", Function::RestrictSel(eqsel));
        r.add("test_fixedsel", Function::RestrictSel(|_, _| Ok(0.0123)));
        r.add("test_fixedjoinsel", Function::JoinSel(|_, _| Ok(0.000321)));
        r.add("test_typanalyze", Function::TypAnalyze(&TEST_ANALYZE));
        r.add("test_evensel", Function::RestrictSel(evensel));
    },
};

/// test_typanalyze's slot kind (in the extensions' range).
pub const KIND_EVEN: i16 = 150;

struct TestAnalyze;
static TEST_ANALYZE: TestAnalyze = TestAnalyze;

impl TypAnalyze for TestAnalyze {
    fn compute(
        &self,
        _: &dyn Cx,
        _: &AnalyzeColumn,
        sample: &[Option<Datum>],
        _total_rows: f64,
    ) -> Result<Option<ColumnStats>> {
        let vals: Vec<i32> = sample.iter().flatten().map(Datum::as_i32).collect();
        if vals.is_empty() {
            return Ok(None);
        }
        let even = vals.iter().filter(|v| *v % 2 == 0).count() as f64;
        Ok(Some(ColumnStats {
            nullfrac: 1.0 - vals.len() as f64 / sample.len() as f64,
            width: 4,
            distinct: 0.0,
            slots: vec![StatSlot {
                kind: KIND_EVEN,
                numbers: vec![even / vals.len() as f64],
                ..Default::default()
            }],
        }))
    }
}

/// The fraction of even values test_typanalyze stored.
fn evensel(_: &dyn Cx, c: &OpClause) -> Result<f64> {
    let even = c.args.iter().find_map(|a| match a {
        Arg::Column {
            stats: Some(st), ..
        } => st.slot(KIND_EVEN)?.numbers.first().copied(),
        _ => None,
    });
    Ok(even.unwrap_or(0.5))
}

/// `Int4EqualOperator`.
const INT4EQ: Oid = 96;

struct TestSupport;
static TEST_SUPPORT: TestSupport = TestSupport;

fn int4(a: &Arg) -> Option<i32> {
    match a {
        Arg::Const {
            typ: ext::typoid::INT4,
            value: Some(v),
        } => Some(v.as_i32()),
        _ => None,
    }
}

impl SupportFunction for TestSupport {
    // matches src/test/regress/regress.c test_support_func
    fn selectivity(&self, _: &dyn Cx, call: &Call, _is_join: bool) -> Result<Option<f64>> {
        Ok(Some(call.planner.operator_selectivity(INT4EQ)))
    }
    fn cost(&self, _: &dyn Cx, call: &Call) -> Result<Option<(f64, f64)>> {
        Ok(Some((0.0, 2.0 * call.planner.cpu_operator_cost())))
    }
    fn rows(&self, _: &dyn Cx, call: &Call) -> Result<Option<f64>> {
        Ok(match call.args {
            [a, b] => int4(a).zip(int4(b)).map(|(a, b)| b as f64 - a as f64 + 1.0),
            _ => None,
        })
    }
    // `f(x, 0)` (an int4pl-like function) is `x`
    fn simplify(&self, _: &dyn Cx, call: &Call) -> Result<Option<Expr>> {
        Ok(match call.args {
            [_, b] if int4(b) == Some(0) => Some(Expr::Arg(0)),
            _ => None,
        })
    }
    // `f(col, v)` (an int4eq-like function) is `col = v`
    fn index_condition(
        &self,
        _: &dyn Cx,
        call: &Call,
        index: &IndexColumn,
    ) -> Result<Option<IndexCondition>> {
        if call.args.len() != 2 || index.indexarg > 1 {
            return Ok(None);
        }
        let other = 1 - index.indexarg;
        Ok(Some(IndexCondition {
            quals: vec![Expr::Op {
                opno: INT4EQ,
                args: vec![Expr::Arg(index.indexarg), Expr::Arg(other)],
            }],
            lossy: false,
        }))
    }
}

/// selfuncs.c `var_eq_const` on the column's statistics.
fn eqsel(_: &dyn Cx, c: &OpClause) -> Result<f64> {
    let (col, konst) = match c.args {
        [col @ Arg::Column { .. }, Arg::Const { value, .. }]
        | [Arg::Const { value, .. }, col @ Arg::Column { .. }] => (col, value),
        _ => return Ok(0.005),
    };
    let Some(v) = konst else { return Ok(0.0) };
    let Arg::Column { tuples, stats, .. } = col else {
        unreachable!()
    };
    let Some(st) = stats else {
        return Ok(1.0 / 200.0);
    };
    let ndistinct = if st.distinct < 0.0 {
        -st.distinct * tuples
    } else {
        st.distinct
    };
    let (mcv, freqs) = match st.slot(statistic_kind::MCV) {
        Some(s) => (&s.values[..], &s.numbers[..]),
        None => (&[][..], &[][..]),
    };
    if let Some(i) = mcv.iter().position(|m| m == v) {
        return Ok(freqs[i]);
    }
    let sumcommon: f64 = freqs.iter().sum();
    let mut selec = 1.0 - sumcommon - st.nullfrac;
    let other = ndistinct - mcv.len() as f64;
    if other > 1.0 {
        selec /= other;
    }
    if let Some(min) = freqs.iter().copied().reduce(f64::min)
        && selec > min
    {
        selec = min;
    }
    Ok(selec.clamp(0.0, 1.0))
}
