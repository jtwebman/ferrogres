//! The selectivity estimators of src/backend/utils/adt/selfuncs.c that
//! use pg_statistic: `var_eq_const`, `var_eq_non_const`,
//! `scalarineqsel` (`mcv_selectivity`, `ineq_histogram_selectivity`,
//! `convert_to_scalar`), `booltestsel`, `eqjoinsel_inner`,
//! `eqjoinsel_semi`, and `get_attstatsslot` to read the rows.
//!
//! ponytail: operators without a built-in implementation fall back on
//! the no-statistics estimates; no collation checks (C collation).

use super::cost::{ColStat, numdistinct_ex};
use crate::analyzestats::{
    STATISTIC_KIND_CORRELATION, STATISTIC_KIND_HISTOGRAM, STATISTIC_KIND_MCV,
};
use crate::nodes::*;
use catalog::{CatalogSnapshot, Tuple};
use std::borrow::Cow;
use storage::Oid;
use types::{Datum, Support, typoid};

/// pg_statistic column positions (Anum_pg_statistic_* - 1).
const STANULLFRAC: usize = 3;
const STAWIDTH: usize = 4;
const STADISTINCT: usize = 5;
const STAKIND1: usize = 6;
const STAOP1: usize = 11;
const STACOLL1: usize = 16;
const STANUMBERS1: usize = 21;
const STAVALUES1: usize = 26;

/// The (stanullfrac, stadistinct) of a column of `relid`, if analyzed
/// (`examine_simple_variable`'s statsTuple): the table's own rows, or
/// with `inh` its inheritance tree's (`stainherit`, an appendrel parent's
/// `rte->inh`).
pub(crate) fn col_stats(
    cat: &CatalogSnapshot,
    relid: Oid,
    attno: i16,
    inh: bool,
) -> Option<(f64, f64)> {
    let t = stats_tuple(cat, relid, attno, inh)?;
    let f = |i: usize| t[i].as_ref().map_or(0.0, |d| d.as_f32() as f64);
    Some((f(STANULLFRAC), f(STADISTINCT)))
}

/// The pg_statistic row of column `attno` of `relid`, or with `relid` an
/// extended statistics object, that of its `attno`-th expression
/// (`statext_expressions_load`).
fn stats_tuple(cat: &CatalogSnapshot, relid: Oid, attno: i16, inh: bool) -> Option<Cow<'_, Tuple>> {
    if relid == 0 || attno <= 0 {
        return None;
    }
    match cat.statistic(relid, attno, inh) {
        Some(t) => Some(Cow::Borrowed(t)),
        None => {
            super::extstats::expression_stats(cat, relid, attno as usize - 1, inh).map(Cow::Owned)
        }
    }
}

/// One `AttStatsSlot`.
pub(crate) struct Slot {
    pub values: Vec<Datum>,
    pub numbers: Vec<f64>,
    pub op: Oid,
}

fn decode(cat: &CatalogSnapshot, d: &Datum) -> Option<Vec<Datum>> {
    let b = d.as_bytes();
    let elem = u32::from_le_bytes(b.get(8..12)?.try_into().ok()?);
    let e = crate::exec::typeio::elem_info(cat, elem).ok()?;
    let a = types::array::Array::decode(b, &e).ok()?;
    a.items.into_iter().collect()
}

/// A `stanumbers` array as floats: a one-dimensional float4[] without
/// nulls (what ANALYZE stores) read in place, others through [`decode`].
fn numbers(cat: &CatalogSnapshot, d: &Datum) -> Option<Vec<f64>> {
    let b = d.as_bytes();
    let w = |i: usize| Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?));
    // (ndim, dataoffset, elemtype, dims[0]; the data at ARR_OVERHEAD_NONULLS(1)
    // = 24 bytes into the array, less the 4-byte length word)
    if (w(0)?, w(4)?, w(8)?) == (1, 0, typoid::FLOAT4)
        && let Some(data) = b.get(20..20 + 4 * w(12)? as usize)
    {
        let f = |c: &[u8]| f32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f64;
        let out: Vec<f64> = data.chunks_exact(4).map(f).collect();
        debug_assert_eq!(Some(&out), numbers_decoded(cat, d).as_ref());
        return Some(out);
    }
    numbers_decoded(cat, d)
}

fn numbers_decoded(cat: &CatalogSnapshot, d: &Datum) -> Option<Vec<f64>> {
    Some(decode(cat, d)?.iter().map(|x| x.as_f32() as f64).collect())
}

/// The whole pg_statistic row of a column, as an extension's estimator
/// sees it (`ext::planner::ColumnStats`).
pub(crate) fn ext_stats(
    cat: &CatalogSnapshot,
    relid: Oid,
    attno: i16,
    inh: bool,
) -> Option<ext::planner::ColumnStats> {
    let t = stats_tuple(cat, relid, attno, inh)?;
    let f = |i: usize| t[i].as_ref().map_or(0.0, |d| d.as_f32() as f64);
    let slots = (0..5)
        .filter_map(|i| {
            let kind = t[STAKIND1 + i].as_ref().map_or(0, |d| d.as_i16());
            if kind == 0 {
                return None;
            }
            let arr = |j: usize| t[j + i].as_ref().and_then(|d| decode(cat, d));
            let oid = |j: usize| t[j + i].as_ref().map_or(0, |d| d.as_oid());
            Some(ext::planner::StatSlot {
                kind,
                op: oid(STAOP1),
                coll: oid(STACOLL1),
                numbers: (arr(STANUMBERS1).unwrap_or_default().iter())
                    .map(|x| x.as_f32() as f64)
                    .collect(),
                values: ext::host::datums(&arr(STAVALUES1).unwrap_or_default()),
                values_type: (t[STAVALUES1 + i].as_ref())
                    .and_then(|d| {
                        Some(u32::from_le_bytes(
                            d.as_bytes().get(8..12)?.try_into().ok()?,
                        ))
                    })
                    .unwrap_or(0),
            })
        })
        .collect();
    Some(ext::planner::ColumnStats {
        nullfrac: f(STANULLFRAC),
        width: t[STAWIDTH].as_ref().map_or(0, |d| d.as_i32()),
        distinct: f(STADISTINCT),
        slots,
    })
}

/// `get_attstatsslot` of the column `v` of `st`'s relation.
pub(crate) fn slot(
    cat: &CatalogSnapshot,
    relid: Oid,
    attno: i16,
    inh: bool,
    kind: i16,
) -> Option<Slot> {
    let t = stats_tuple(cat, relid, attno, inh)?;
    let i = (0..5).find(|&i| t[STAKIND1 + i].as_ref().is_some_and(|d| d.as_i16() == kind))?;
    let values = match &t[STAVALUES1 + i] {
        Some(d) => decode(cat, d)?,
        None => Vec::new(),
    };
    let numbers = match &t[STANUMBERS1 + i] {
        Some(d) => numbers(cat, d)?,
        None => Vec::new(),
    };
    Some(Slot {
        values,
        numbers,
        op: t[STAOP1 + i].as_ref().map_or(0, |d| d.as_oid()),
    })
}

/// [`slot`]'s numbers only (`ATTSTATSSLOT_NUMBERS`: the values aren't
/// decoded).
pub(crate) fn slot_numbers(
    cat: &CatalogSnapshot,
    relid: Oid,
    attno: i16,
    inh: bool,
    kind: i16,
) -> Option<Vec<f64>> {
    let t = stats_tuple(cat, relid, attno, inh)?;
    let i = (0..5).find(|&i| t[STAKIND1 + i].as_ref().is_some_and(|d| d.as_i16() == kind))?;
    Some(match &t[STANUMBERS1 + i] {
        Some(d) => numbers(cat, d)?,
        None => Vec::new(),
    })
}

/// The built-in implementation of operator `opno`.
pub(crate) fn op_fn(cat: &CatalogSnapshot, opno: Oid) -> Option<Support> {
    cat.oper(opno).and_then(|o| cat.support(o.oprcode))
}

/// `statistic_proc_security_check`: `opno`'s function may see the values
/// in `s`'s statistics.
fn proc_ok(cat: &CatalogSnapshot, s: &ColStat, opno: Oid) -> bool {
    !s.acl_denied
        || (cat.oper(opno))
            .and_then(|o| cat.proc(o.oprcode))
            .is_some_and(|p| p.proleakproof)
}

fn call(f: &Support, a: &Datum, b: &Datum) -> bool {
    f.call(&[a.clone(), b.clone()]).is_ok_and(|d| d.as_bool())
}

pub(super) fn nullfrac(st: Option<ColStat>) -> f64 {
    st.and_then(|s| s.stats).map_or(0.0, |s| s.0)
}

/// `var_eq_const`; `None` when there are no statistics to use (the
/// caller's no-statistics estimate applies).
pub(crate) fn var_eq_const(
    cat: &CatalogSnapshot,
    v: &Var,
    st: Option<ColStat>,
    opno: Oid,
    c: &Datum,
    varonleft: bool,
    negate: bool,
) -> Option<f64> {
    let s = st.filter(|s| s.stats.is_some())?;
    let nf = nullfrac(st);
    let mut selec = if s.unique && s.tuples >= 1.0 {
        1.0 / s.tuples
    } else {
        let f = op_fn(cat, opno)?;
        let mcv = (slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_MCV))
            .filter(|_| proc_ok(cat, &s, opno))
            .unwrap_or(Slot {
                values: Vec::new(),
                numbers: Vec::new(),
                op: 0,
            });
        let hit = mcv.values.iter().position(|m| {
            if varonleft {
                call(&f, m, c)
            } else {
                call(&f, c, m)
            }
        });
        match hit {
            Some(i) => mcv.numbers[i],
            None => {
                let sumcommon: f64 = mcv.numbers.iter().sum();
                let mut selec = (1.0 - sumcommon - nf).clamp(0.0, 1.0);
                let otherdistinct = numdistinct_ex(v, st).0 - mcv.numbers.len() as f64;
                if otherdistinct > 1.0 {
                    selec /= otherdistinct;
                }
                if let Some(&last) = mcv.numbers.last()
                    && selec > last
                {
                    selec = last;
                }
                selec
            }
        }
    };
    if negate {
        selec = 1.0 - selec - nf;
    }
    Some(selec.clamp(0.0, 1.0))
}

/// `var_eq_non_const`; `None` without statistics.
pub(crate) fn var_eq_non_const(
    cat: &CatalogSnapshot,
    v: &Var,
    st: Option<ColStat>,
    negate: bool,
) -> Option<f64> {
    let s = st.filter(|s| s.stats.is_some())?;
    let nf = nullfrac(st);
    let mut selec = if s.unique && s.tuples >= 1.0 {
        1.0 / s.tuples
    } else {
        let mut selec = 1.0 - nf;
        let nd = numdistinct_ex(v, st).0;
        if nd > 1.0 {
            selec /= nd;
        }
        if let Some(m) = slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_MCV)
            && let Some(&first) = m.numbers.first()
            && selec > first
        {
            selec = first;
        }
        selec
    };
    if negate {
        selec = 1.0 - selec - nf;
    }
    Some(selec.clamp(0.0, 1.0))
}

/// `scalarineqsel` with statistics, the variable on the left of `opno`
/// (the caller commutes); `None` without statistics.
pub(crate) fn scalarineqsel(
    cat: &CatalogSnapshot,
    v: &Var,
    st: Option<ColStat>,
    opno: Oid,
    isgt: bool,
    iseq: bool,
    c: &Const,
) -> Option<f64> {
    let s = st.filter(|s| s.stats.is_some())?;
    let cv = c.value.as_ref()?;
    let f = op_fn(cat, opno)?;
    // mcv_selectivity
    let (mut mcv_selec, mut sumcommon): (f64, f64) = (0.0, 0.0);
    if let Some(m) =
        slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_MCV).filter(|_| proc_ok(cat, &s, opno))
    {
        for (val, n) in m.values.iter().zip(&m.numbers) {
            if call(&f, val, cv) {
                mcv_selec += n;
            }
            sumcommon += n;
        }
    }
    let hist_selec = ineq_histogram_selectivity(cat, v, &s, opno, &f, isgt, iseq, c);
    let mut selec = 1.0 - nullfrac(st) - sumcommon;
    selec *= if hist_selec >= 0.0 { hist_selec } else { 0.5 };
    selec += mcv_selec;
    Some(selec.clamp(0.0, 1.0))
}

/// Whether two comparison operators share a btree opfamily
/// (`comparison_ops_are_compatible`).
fn compatible(cat: &CatalogSnapshot, a: Oid, b: Oid) -> bool {
    a == b
        || cat.amops_of(a).filter(|x| x.amopmethod == 403).any(|x| {
            cat.amops_of(b)
                .any(|y| y.amopmethod == 403 && y.amopfamily == x.amopfamily)
        })
}

#[allow(clippy::too_many_arguments)]
fn ineq_histogram_selectivity(
    cat: &CatalogSnapshot,
    v: &Var,
    s: &ColStat,
    opno: Oid,
    f: &Support,
    isgt: bool,
    iseq: bool,
    c: &Const,
) -> f64 {
    let Some(h) = slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_HISTOGRAM)
        .filter(|_| proc_ok(cat, s, opno))
    else {
        return -1.0;
    };
    let cv = c.value.as_ref().unwrap();
    let n = h.values.len();
    if n <= 1 {
        return -1.0;
    }
    let cutoff_clamp = |x: f64| {
        let cutoff = 0.01 / (n - 1) as f64;
        x.clamp(cutoff, 1.0 - cutoff)
    };
    if !compatible(cat, h.op, opno) {
        let nmatch = h.values.iter().filter(|x| call(f, x, cv)).count();
        return cutoff_clamp(nmatch as f64 / n as f64);
    }
    // An end of the histogram the search reaches is replaced by the
    // column's actual least or greatest value (get_actual_variable_range).
    let mut h = h;
    let mut have_end = false;
    if n == 2 {
        let (a, b) = h.values.split_at_mut(1);
        have_end = actual_variable_range(cat, s, h.op, Some(&mut a[0]), Some(&mut b[0]));
    }
    let (mut lo, mut hi) = (0, n);
    while lo < hi {
        let probe = (lo + hi) / 2;
        if probe == 0 && n > 2 {
            have_end = actual_variable_range(cat, s, h.op, Some(&mut h.values[0]), None);
        } else if probe == n - 1 && n > 2 {
            have_end = actual_variable_range(cat, s, h.op, None, Some(&mut h.values[probe]));
        }
        let mut ltcmp = call(f, &h.values[probe], cv);
        if isgt {
            ltcmp = !ltcmp;
        }
        if ltcmp {
            lo = probe + 1;
        } else {
            hi = probe;
        }
    }
    let histfrac = if lo == 0 {
        0.0
    } else if lo >= n {
        1.0
    } else {
        let i = lo;
        let mut eq_selec = 0.0;
        if i == 1 || isgt == iseq {
            let mut otherdistinct = numdistinct_ex(v, Some(*s)).0;
            if let Some(m) = slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_MCV) {
                otherdistinct -= m.numbers.len() as f64;
            }
            if otherdistinct > 1.0 {
                eq_selec = 1.0 / otherdistinct;
            }
        }
        let binfrac = match convert_to_scalar(
            cv,
            c.consttype,
            &h.values[i - 1],
            &h.values[i],
            cat.base_type(v.vartype),
        ) {
            Some((val, low, high)) => {
                if high <= low {
                    0.5
                } else if val <= low {
                    0.0
                } else if val >= high {
                    1.0
                } else {
                    let b = (val - low) / (high - low);
                    if b.is_nan() || !(0.0..=1.0).contains(&b) {
                        0.5
                    } else {
                        b
                    }
                }
            }
            None => 0.5,
        };
        let mut histfrac = ((i - 1) as f64 + binfrac) / (n - 1) as f64;
        if i == 1 {
            histfrac += eq_selec * (1.0 - binfrac);
        }
        if isgt == iseq {
            histfrac -= eq_selec;
        }
        histfrac
    };
    let hist_selec = if isgt { 1.0 - histfrac } else { histfrac };
    match have_end {
        true => hist_selec.clamp(0.0, 1.0),
        false => cutoff_clamp(hist_selec),
    }
}

/// `get_actual_variable_range`: replace `min` and/or `max` with the
/// column's current least and greatest values by `sortop` (a `<`), read
/// from the ends of a btree index leading with it; false (`min` perhaps
/// replaced) if there is none or an end can't be read.
/// ponytail: errors reading the index count as no data (stock raises them).
// matches src/backend/utils/adt/selfuncs.c get_actual_variable_range
fn actual_variable_range(
    cat: &CatalogSnapshot,
    s: &ColStat,
    sortop: Oid,
    min: Option<&mut Datum>,
    max: Option<&mut Datum>,
) -> bool {
    let Some(c) = s.cluster else {
        return false;
    };
    if s.inh || s.relid == 0 || s.attno <= 0 || cat.rel(s.relid).is_none_or(|r| r.relkind == b'p') {
        return false;
    }
    // the first suitable index of rel->indexlist (newest first)
    let found = (cat.indexes_of(s.relid))
        .filter(|ind| {
            ind.indisvalid && ind.indpred.is_none() && ind.indkey.first() == Some(&s.attno)
        })
        .filter_map(|ind| {
            let fam = cat.opclass(*ind.indclass.first()?)?.opcfamily;
            let am = cat
                .amops_of(sortop)
                .find(|a| a.amopmethod == 403 && a.amopfamily == fam)?;
            let desc = ind
                .indoption
                .first()
                .is_some_and(|o| o & catalog::INDOPTION_DESC != 0);
            // the scan direction reaching the least value first
            let backward = match am.amopstrategy {
                1 => desc,
                5 => !desc,
                _ => return None,
            };
            Some((ind.indexrelid, backward))
        })
        .max_by_key(|x| x.0);
    let Some((index, backward)) = found else {
        return false;
    };
    let (Ok(bt), Ok(heap)) = (
        crate::partsupport::btree(cat, c, index),
        cat.locator(c, s.relid),
    ) else {
        return false;
    };
    if let Some(min) = min {
        match actual_variable_endpoint(c, &bt, heap, backward) {
            Some(d) => *min = d,
            None => return false,
        }
    }
    if let Some(max) = max {
        match actual_variable_endpoint(c, &bt, heap, !backward) {
            Some(d) => *max = d,
            None => return false,
        }
    }
    true
}

/// `get_actual_variable_endpoint`: the first non-null key of index `bt`
/// in the scan direction whose heap row isn't dead to everyone
/// (`SnapshotNonVacuumable`, checked only on pages not all-visible);
/// `None` past `VISITED_PAGES_LIMIT` heap pages with no such row.
/// ponytail: nulls are skipped one by one (no `IS NOT NULL` scan key).
// matches src/backend/utils/adt/selfuncs.c get_actual_variable_endpoint
fn actual_variable_endpoint(
    c: &storage::Cluster,
    bt: &storage::nbtree::BtIndex,
    heap: storage::RelFileLocator,
    backward: bool,
) -> Option<Datum> {
    const VISITED_PAGES_LIMIT: usize = 100;
    let horizon = c.removable_horizon(heap, 0);
    let (mut last_block, mut visited) = (None, 0);
    let mut scan = storage::nbtree::scan::BtScan::new(c, bt, Vec::new(), backward);
    while let Some(r) = scan.next() {
        let (tid, itup) = r.ok()?;
        let Some(d) = bt.deform(&itup, 1).ok()?.into_iter().next().flatten() else {
            continue;
        };
        if !storage::vacuumlazy::vm_all_visible(c, heap, tid.0) {
            let live = |t: &storage::HeapTuple| {
                Ok(storage::heap::satisfies_vacuum(t, c, horizon)?
                    != storage::heap::VacStatus::Dead)
            };
            if storage::heapam::hot_search(c, heap, tid, live)
                .ok()?
                .is_none()
            {
                // dead to everyone: the entry gets killed (index_fetch_heap)
                scan.kill_prior();
                if last_block != Some(tid.0) {
                    last_block = Some(tid.0);
                    visited += 1;
                    if visited > VISITED_PAGES_LIMIT {
                        return None;
                    }
                }
                continue;
            }
        }
        return Some(d);
    }
    None
}

/// `convert_to_scalar`: the value and the bin's bounds on one scale.
fn convert_to_scalar(
    value: &Datum,
    valtype: Oid,
    lo: &Datum,
    hi: &Datum,
    boundtype: Oid,
) -> Option<(f64, f64, f64)> {
    use typoid::*;
    const REG: [Oid; 12] = [
        24, 2202, 2203, 2204, 2205, 2206, 4191, 3734, 3769, 4096, 4089, 8326,
    ];
    match valtype {
        BOOL | INT2 | INT4 | INT8 | FLOAT4 | FLOAT8 | NUMERIC | OID => {}
        t if REG.contains(&t) => {}
        CHAR | BPCHAR | VARCHAR | TEXT | NAME => {
            let s = |d: &Datum, t: Oid| -> Option<Vec<u8>> {
                Some(match t {
                    CHAR => vec![d.as_i64() as u8],
                    BPCHAR | VARCHAR | TEXT => d.as_bytes().to_vec(),
                    NAME => {
                        let b = d.as_bytes();
                        b[..b.iter().position(|&x| x == 0).unwrap_or(b.len())].to_vec()
                    }
                    _ => return None,
                })
            };
            return Some(convert_string_to_scalar(
                &s(value, valtype)?,
                &s(lo, boundtype)?,
                &s(hi, boundtype)?,
            ));
        }
        BYTEA => {
            if boundtype != BYTEA {
                return None;
            }
            return Some(convert_bytea_to_scalar(
                value.as_bytes(),
                lo.as_bytes(),
                hi.as_bytes(),
            ));
        }
        TIMESTAMP | TIMESTAMPTZ | DATE | INTERVAL | TIME | TIMETZ => {
            return Some((
                timevalue(value, valtype)?,
                timevalue(lo, boundtype)?,
                timevalue(hi, boundtype)?,
            ));
        }
        _ => return None,
    }
    Some((
        numeric_scalar(value, valtype)?,
        numeric_scalar(lo, boundtype)?,
        numeric_scalar(hi, boundtype)?,
    ))
}

/// `convert_numeric_to_scalar`.
fn numeric_scalar(d: &Datum, t: Oid) -> Option<f64> {
    use typoid::*;
    Some(match t {
        BOOL => d.as_bool() as u8 as f64,
        INT2 => d.as_i16() as f64,
        INT4 => d.as_i32() as f64,
        INT8 => d.as_i64() as f64,
        FLOAT4 => d.as_f32() as f64,
        FLOAT8 => d.as_f64(),
        NUMERIC => types::numeric_float8_no_overflow(d.as_bytes()),
        _ => d.as_oid() as f64,
    })
}

/// `convert_timevalue_to_scalar`.
fn timevalue(d: &Datum, t: Oid) -> Option<f64> {
    use typoid::*;
    const USECS_PER_DAY: f64 = 86_400_000_000.0;
    Some(match t {
        TIMESTAMP | TIMESTAMPTZ | TIME => d.as_i64() as f64,
        DATE => match d.as_i32() {
            i32::MIN => f64::NEG_INFINITY,
            i32::MAX => f64::INFINITY,
            v => v as f64 * USECS_PER_DAY,
        },
        INTERVAL => {
            let b = d.as_bytes();
            let time = i64::from_le_bytes(b.get(0..8)?.try_into().ok()?) as f64;
            let day = i32::from_le_bytes(b.get(8..12)?.try_into().ok()?) as f64;
            let month = i32::from_le_bytes(b.get(12..16)?.try_into().ok()?) as f64;
            time + day * USECS_PER_DAY + month * ((365.25 / 12.0) * USECS_PER_DAY)
        }
        TIMETZ => {
            let b = d.as_bytes();
            let time = i64::from_le_bytes(b.get(0..8)?.try_into().ok()?) as f64;
            let zone = i32::from_le_bytes(b.get(8..12)?.try_into().ok()?) as f64;
            time + zone * 1000000.0
        }
        _ => return None,
    })
}

/// `convert_string_to_scalar` (C collation: the bytes themselves).
fn convert_string_to_scalar(value: &[u8], lo: &[u8], hi: &[u8]) -> (f64, f64, f64) {
    let mut rangelo = *hi.first().unwrap_or(&0) as i32;
    let mut rangehi = rangelo;
    for &b in lo.iter().chain(hi) {
        rangelo = rangelo.min(b as i32);
        rangehi = rangehi.max(b as i32);
    }
    for (a, z) in [(b'A', b'Z'), (b'a', b'z'), (b'0', b'9')] {
        if rangelo <= z as i32 && rangehi >= a as i32 {
            rangelo = rangelo.min(a as i32);
            rangehi = rangehi.max(z as i32);
        }
    }
    if rangehi - rangelo < 9 {
        rangelo = b' ' as i32;
        rangehi = 127;
    }
    // strip the common prefix
    let mut k = 0;
    while k < lo.len() && k < hi.len() && k < value.len() && lo[k] == hi[k] && lo[k] == value[k] {
        k += 1;
    }
    let one = |s: &[u8]| {
        let s = &s[..s.len().min(12)];
        if s.is_empty() {
            return 0.0;
        }
        let base = (rangehi - rangelo + 1) as f64;
        let (mut num, mut denom) = (0.0, base);
        for &b in s {
            let ch = (b as i32).clamp(rangelo - 1, rangehi + 1);
            num += (ch - rangelo) as f64 / denom;
            denom *= base;
        }
        num
    };
    (one(&value[k..]), one(&lo[k..]), one(&hi[k..]))
}

/// `convert_bytea_to_scalar`.
fn convert_bytea_to_scalar(value: &[u8], lo: &[u8], hi: &[u8]) -> (f64, f64, f64) {
    let minlen = value.len().min(lo.len()).min(hi.len());
    let mut k = 0;
    while k < minlen && lo[k] == hi[k] && lo[k] == value[k] {
        k += 1;
    }
    let one = |s: &[u8]| {
        let s = &s[..s.len().min(10)];
        let (mut num, mut denom) = (0.0, 256.0);
        for &b in s {
            num += b as f64 / denom;
            denom *= 256.0;
        }
        num
    };
    (one(&value[k..]), one(&lo[k..]), one(&hi[k..]))
}

/// `booltestsel` / `boolvarsel` with statistics: the frequencies of
/// (true, null); `None` without statistics.
pub(crate) fn bool_freqs(cat: &CatalogSnapshot, st: Option<ColStat>) -> Option<(Option<f64>, f64)> {
    let s = st.filter(|s| s.stats.is_some())?;
    let freq_null = nullfrac(st);
    let t = slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_MCV)
        .filter(|m| !m.numbers.is_empty())
        .map(|m| {
            if m.values[0].as_bool() {
                m.numbers[0]
            } else {
                1.0 - m.numbers[0] - freq_null
            }
        });
    Some((t, freq_null))
}

/// `eqjoinsel_inner` with statistics on both sides; `None` otherwise.
pub(crate) fn eqjoinsel_inner(
    cat: &CatalogSnapshot,
    opno: Oid,
    (v1, s1): (&Var, Option<ColStat>),
    (v2, s2): (&Var, Option<ColStat>),
) -> Option<f64> {
    let (nf1, nf2) = (nullfrac(s1), nullfrac(s2));
    if s1.and_then(|s| s.stats).is_none() && s2.and_then(|s| s.stats).is_none() {
        return None;
    }
    let nd1 = numdistinct_ex(v1, s1).0;
    let nd2 = numdistinct_ex(v2, s2).0;
    let mcvs = match (
        s1.filter(|s| s.stats.is_some()),
        s2.filter(|s| s.stats.is_some()),
    ) {
        (Some(a), Some(b)) if proc_ok(cat, &a, opno) && proc_ok(cat, &b, opno) => {
            slot(cat, a.relid, a.attno, a.inh, STATISTIC_KIND_MCV)
                .zip(slot(cat, b.relid, b.attno, b.inh, STATISTIC_KIND_MCV))
                .zip(op_fn(cat, opno))
        }
        _ => None,
    };
    let Some(((m1, m2), f)) = mcvs else {
        let selec = (1.0 - nf1) * (1.0 - nf2);
        return Some(selec / nd1.max(nd2));
    };
    let (hm1, hm2, nmatches, mut matchprodfreq) = find_matches(&f, &m1, &m2);
    matchprodfreq = matchprodfreq.clamp(0.0, 1.0);
    let sum = |m: &Slot, hm: &[bool], want: bool| -> f64 {
        let s: f64 = m
            .numbers
            .iter()
            .zip(hm)
            .filter(|x| *x.1 == want)
            .map(|x| x.0)
            .sum();
        s.clamp(0.0, 1.0)
    };
    let (matchfreq1, unmatchfreq1) = (sum(&m1, &hm1, true), sum(&m1, &hm1, false));
    let (matchfreq2, unmatchfreq2) = (sum(&m2, &hm2, true), sum(&m2, &hm2, false));
    let otherfreq1 = (1.0 - nf1 - matchfreq1 - unmatchfreq1).clamp(0.0, 1.0);
    let otherfreq2 = (1.0 - nf2 - matchfreq2 - unmatchfreq2).clamp(0.0, 1.0);
    let (n1, n2, nm) = (
        m1.values.len() as f64,
        m2.values.len() as f64,
        nmatches as f64,
    );
    let mut totalsel1 = matchprodfreq;
    if nd2 > n2 {
        totalsel1 += unmatchfreq1 * otherfreq2 / (nd2 - n2);
    }
    if nd2 > nm {
        totalsel1 += otherfreq1 * (otherfreq2 + unmatchfreq2) / (nd2 - nm);
    }
    let mut totalsel2 = matchprodfreq;
    if nd1 > n1 {
        totalsel2 += unmatchfreq2 * otherfreq1 / (nd1 - n1);
    }
    if nd1 > nm {
        totalsel2 += otherfreq2 * (otherfreq1 + unmatchfreq1) / (nd1 - nm);
    }
    Some(totalsel1.min(totalsel2))
}

/// `eqjoinsel_semi`: the fraction of the outer side (1) with a match in
/// the inner (2); `nd` after the caller's clamping to the inner rows,
/// with their `isdefault`.
pub(crate) fn eqjoinsel_semi(
    cat: &CatalogSnapshot,
    opno: Oid,
    side1: Option<(&Var, Option<ColStat>)>,
    side2: Option<(&Var, Option<ColStat>)>,
    (mut nd1, isdefault1): (f64, bool),
    (mut nd2, isdefault2): (f64, bool),
) -> f64 {
    fn analyzed<'v, 'c>(
        s: Option<(&'v Var, Option<ColStat<'c>>)>,
    ) -> Option<(&'v Var, ColStat<'c>)> {
        let (v, st) = s?;
        Some((v, st.filter(|x| x.stats.is_some())?))
    }
    let (a1, a2) = (analyzed(side1), analyzed(side2));
    let nullfrac1 = a1.map_or(0.0, |(_, s)| nullfrac(Some(s)));
    let mcvs = match (a1, a2) {
        (Some((_, s1)), Some((_, s2))) if proc_ok(cat, &s1, opno) && proc_ok(cat, &s2, opno) => {
            slot(cat, s1.relid, s1.attno, s1.inh, STATISTIC_KIND_MCV)
                .zip(slot(cat, s2.relid, s2.attno, s2.inh, STATISTIC_KIND_MCV))
                .zip(op_fn(cat, opno))
        }
        _ => None,
    };
    let Some(((m1, mut m2), f)) = mcvs else {
        return if !isdefault1 && !isdefault2 {
            if nd1 <= nd2 || nd2 < 0.0 {
                1.0 - nullfrac1
            } else {
                (nd2 / nd1) * (1.0 - nullfrac1)
            }
        } else {
            0.5 * (1.0 - nullfrac1)
        };
    };
    let clamped = (m2.values.len() as f64).min(nd2).max(0.0) as usize;
    m2.values.truncate(clamped);
    m2.numbers.truncate(clamped);
    let (hm1, _, nmatches, _) = find_matches(&f, &m1, &m2);
    let matchfreq1: f64 = m1
        .numbers
        .iter()
        .zip(&hm1)
        .filter(|x| *x.1)
        .map(|x| x.0)
        .sum();
    let matchfreq1 = matchfreq1.clamp(0.0, 1.0);
    let uncertainfrac = if !isdefault1 && !isdefault2 {
        nd1 -= nmatches as f64;
        nd2 -= nmatches as f64;
        if nd1 <= nd2 || nd2 < 0.0 {
            1.0
        } else {
            nd2 / nd1
        }
    } else {
        0.5
    };
    let uncertain = (1.0 - matchfreq1 - nullfrac1).clamp(0.0, 1.0);
    matchfreq1 + uncertainfrac * uncertain
}

/// `eqjoinsel_find_matches`: which MCVs of each side match one of the
/// other's, how many pairs, and the pairs' frequency.
fn find_matches(f: &Support, m1: &Slot, m2: &Slot) -> (Vec<bool>, Vec<bool>, usize, f64) {
    let mut hm1 = vec![false; m1.values.len()];
    let mut hm2 = vec![false; m2.values.len()];
    let (mut n, mut freq) = (0, 0.0);
    for (i, a) in m1.values.iter().enumerate() {
        for (j, b) in m2.values.iter().enumerate() {
            if hm2[j] {
                continue;
            }
            if call(f, a, b) {
                hm1[i] = true;
                hm2[j] = true;
                freq += m1.numbers[i] * m2.numbers[j];
                n += 1;
                break;
            }
        }
    }
    (hm1, hm2, n, freq)
}

/// The correlation of an analyzed column (`btcost_correlation`'s
/// STATISTIC_KIND_CORRELATION slot): (operator, correlation).
pub(crate) fn correlation(cat: &CatalogSnapshot, relid: Oid, attno: i16) -> Option<(Oid, f64)> {
    let s = slot(cat, relid, attno, false, STATISTIC_KIND_CORRELATION)?;
    Some((s.op, *s.numbers.first()?))
}

/// like_support.c `patternsel_common` for LIKE/ILIKE on an analyzed
/// column (`opno` the matching operator, the negator for NOT LIKE):
/// `None` without statistics or for other types.
#[allow(clippy::too_many_arguments)]
pub(crate) fn patternsel(
    cat: &CatalogSnapshot,
    opno: Oid,
    v: &Var,
    st: Option<ColStat>,
    pattern: &Datum,
    (prefix, exact): (&[u8], bool),
    rest_selec: f64,
    negate: bool,
) -> Option<f64> {
    let s = st.filter(|s| s.stats.is_some())?;
    // (=, <, >=) and the prefix's type
    let (eqopr, ltopr, geopr, rtype) = match cat.base_type(v.vartype) {
        typoid::TEXT => (98, 664, 667, typoid::TEXT),
        typoid::NAME => (254, 255, 257, typoid::TEXT),
        typoid::BPCHAR => (1054, 1058, 1061, typoid::BPCHAR),
        typoid::BYTEA => (1955, 1957, 1960, typoid::BYTEA),
        _ => return None,
    };
    let nf = nullfrac(st);
    let konst = |b: &[u8]| Const {
        consttype: rtype,
        consttypmod: -1,
        constcollid: 0,
        constlen: -1,
        value: Some(Datum::from_bytes(b)),
        location: Loc(-1),
    };
    let eq_sel = |b: &[u8]| var_eq_const(cat, v, st, eqopr, &Datum::from_bytes(b), true, false);
    let result = if exact {
        eq_sel(prefix)?
    } else {
        let f = op_fn(cat, opno)?;
        // histogram_selectivity(min_hist_size 10, n_skip 1)
        let hist = slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_HISTOGRAM)
            .filter(|_| proc_ok(cat, &s, opno));
        let hist_size = hist.as_ref().map_or(0, |h| h.values.len());
        let mut selec = match &hist {
            Some(h) if h.values.len() >= 10 => {
                let n = h.values.len();
                let m = h.values[1..n - 1]
                    .iter()
                    .filter(|x| call(&f, x, pattern))
                    .count();
                m as f64 / (n - 2) as f64
            }
            _ => -1.0,
        };
        if hist_size < 100 {
            let prefixsel = if prefix.is_empty() {
                1.0
            } else {
                // prefix_selectivity
                let ge = op_fn(cat, geopr)?;
                let p =
                    ineq_histogram_selectivity(cat, v, &s, geopr, &ge, true, true, &konst(prefix));
                if p < 0.0 {
                    super::cost::DEFAULT_MATCH_SEL
                } else {
                    let mut p = p;
                    if let Some(g) = make_greater_string(prefix) {
                        let lt = op_fn(cat, ltopr)?;
                        let top = ineq_histogram_selectivity(
                            cat,
                            v,
                            &s,
                            ltopr,
                            &lt,
                            false,
                            false,
                            &konst(&g),
                        );
                        p = top + p - 1.0;
                    }
                    p.max(eq_sel(prefix)?)
                }
            };
            let heursel = prefixsel * rest_selec;
            selec = if selec < 0.0 {
                heursel
            } else {
                let w = hist_size as f64 / 100.0;
                selec * w + heursel * (1.0 - w)
            };
        }
        selec = selec.clamp(0.0001, 0.9999);
        let (mut mcv_selec, mut sumcommon) = (0.0, 0.0);
        if let Some(m) = slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_MCV)
            .filter(|_| proc_ok(cat, &s, opno))
        {
            for (val, n) in m.values.iter().zip(&m.numbers) {
                if call(&f, val, pattern) {
                    mcv_selec += n;
                }
                sumcommon += n;
            }
        }
        selec * (1.0 - nf - sumcommon) + mcv_selec
    };
    let result = if negate { 1.0 - result - nf } else { result };
    Some(result.clamp(0.0, 1.0))
}

/// `make_greater_string` in the C collation: the prefix with its last
/// byte incremented (dropping bytes that can't be).
/// ponytail: ASCII only; a multibyte last character is dropped instead
/// of incremented.
fn make_greater_string(p: &[u8]) -> Option<Vec<u8>> {
    let mut v = p.to_vec();
    while let Some(&last) = v.last() {
        if last < 0x7f {
            *v.last_mut().unwrap() = last + 1;
            return Some(v);
        }
        v.pop();
    }
    None
}

/// `get_variable_range`: the least and greatest values of a column by
/// `sortop` (a `<`), from the histogram's ends (one sorted by `sortop`,
/// else scanned) and the MCVs (alone only if they cover the table).
fn variable_range(
    cat: &CatalogSnapshot,
    st: Option<ColStat>,
    sortop: Oid,
) -> Option<(Datum, Datum)> {
    let s = st.filter(|s| s.stats.is_some())?;
    let f = op_fn(cat, sortop)?;
    let mut range: Option<(Datum, Datum)> = None;
    let scan = |range: &mut Option<(Datum, Datum)>, values: &[Datum]| {
        for v in values {
            match range {
                None => *range = Some((v.clone(), v.clone())),
                Some((lo, hi)) => {
                    if call(&f, v, lo) {
                        *lo = v.clone();
                    }
                    if call(&f, hi, v) {
                        *hi = v.clone();
                    }
                }
            }
        }
    };
    if let Some(h) = slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_HISTOGRAM) {
        if h.op == sortop {
            if let (Some(lo), Some(hi)) = (h.values.first(), h.values.last()) {
                range = Some((lo.clone(), hi.clone()));
            }
        } else {
            scan(&mut range, &h.values);
        }
    }
    if let Some(m) = slot(cat, s.relid, s.attno, s.inh, STATISTIC_KIND_MCV)
        && (range.is_some() || m.numbers.iter().sum::<f64>() + nullfrac(st) > 0.99999)
    {
        scan(&mut range, &m.values);
    }
    range
}

/// `mergejoinscansel`: the fractions of the left and right inputs of
/// merge clause `op` (`left = right`, sorted by btree `family`, descending
/// if `reverse`) read before the first join pair and through the last:
/// (leftstart, leftend, rightstart, rightend). `col`: a Var's statistics.
pub(crate) fn mergejoinscansel<'c>(
    cat: &CatalogSnapshot,
    op: &OpExpr,
    family: Oid,
    reverse: bool,
    nulls_first: bool,
    col: &dyn Fn(&Var) -> Option<ColStat<'c>>,
) -> (f64, f64, f64, f64) {
    use super::cost::{DEFAULT_INEQ_SEL, strip};
    let mut sel = (0.0, 1.0, 0.0, 1.0);
    let (Some(Expr::Var(lv)), Some(Expr::Var(rv))) =
        (op.args.first().map(strip), op.args.get(1).map(strip))
    else {
        return sel;
    };
    let (lst, rst) = (col(lv), col(rv));
    let Some(am) = cat.amops_of(op.opno).find(|a| a.amopfamily == family) else {
        return sel;
    };
    let (lt, rt) = (am.amoplefttype, am.amoprighttype);
    let member =
        |l: Oid, r: Oid, strategy: i16| cat.amop(family, l, r, strategy).map(|a| a.amopopr);
    // btree strategies: < 1, <= 2, >= 4, > 5
    let (less, lesseq) = if reverse { (5, 4) } else { (1, 2) };
    let ops = (|| {
        let ltop = member(lt, rt, less)?;
        let leop = member(lt, rt, lesseq)?;
        let (lstatop, rstatop, revltop, revleop) = if lt == rt {
            let stat = if reverse { member(lt, lt, 1)? } else { ltop };
            (stat, stat, ltop, leop)
        } else {
            member(lt, lt, less)?;
            member(rt, rt, less)?;
            (
                member(lt, lt, 1)?,
                member(rt, rt, 1)?,
                member(rt, lt, less)?,
                member(rt, lt, lesseq)?,
            )
        };
        Some((ltop, leop, lstatop, rstatop, revltop, revleop))
    })();
    let Some((ltop, leop, lstatop, rstatop, revltop, revleop)) = ops else {
        return sel;
    };
    let (Some(lrange), Some(rrange)) = (
        variable_range(cat, lst, lstatop),
        variable_range(cat, rst, rstatop),
    ) else {
        return sel;
    };
    // (descending: the "min" is the greatest value)
    let ((lmin, lmax), (rmin, rmax)) = if reverse {
        ((lrange.1, lrange.0), (rrange.1, rrange.0))
    } else {
        (lrange, rrange)
    };
    let ineq = |v: &Var, st: Option<ColStat>, opno: Oid, iseq: bool, d: &Datum, typ: Oid| {
        let c = Const {
            consttype: typ,
            consttypmod: -1,
            constcollid: 0,
            constlen: cat.typ(typ).map_or(-1, |t| t.typlen),
            value: Some(d.clone()),
            location: Loc(-1),
        };
        scalarineqsel(cat, v, st, opno, reverse, iseq, &c).filter(|&s| s != DEFAULT_INEQ_SEL)
    };
    if let Some(s) = ineq(lv, lst, leop, true, &rmax, rt) {
        sel.1 = s;
    }
    if let Some(s) = ineq(rv, rst, revleop, true, &lmax, lt) {
        sel.3 = s;
    }
    // only the smaller end fraction is believed (neither if equal)
    if sel.1 > sel.3 {
        sel.1 = 1.0;
    } else if sel.1 < sel.3 {
        sel.3 = 1.0;
    } else {
        (sel.1, sel.3) = (1.0, 1.0);
    }
    if let Some(s) = ineq(lv, lst, ltop, false, &rmin, rt) {
        sel.0 = s;
    }
    if let Some(s) = ineq(rv, rst, revltop, false, &lmin, lt) {
        sel.2 = s;
    }
    if sel.0 < sel.2 {
        sel.0 = 0.0;
    } else if sel.0 > sel.2 {
        sel.2 = 0.0;
    } else {
        (sel.0, sel.2) = (0.0, 0.0);
    }
    if nulls_first {
        if lst.is_some_and(|s| s.stats.is_some()) {
            sel.0 = (sel.0 + nullfrac(lst)).clamp(0.0, 1.0);
            sel.1 = (sel.1 + nullfrac(lst)).clamp(0.0, 1.0);
        }
        if rst.is_some_and(|s| s.stats.is_some()) {
            sel.2 = (sel.2 + nullfrac(rst)).clamp(0.0, 1.0);
            sel.3 = (sel.3 + nullfrac(rst)).clamp(0.0, 1.0);
        }
    }
    // (start >= end is disbelieved)
    if sel.0 >= sel.1 {
        (sel.0, sel.1) = (0.0, 1.0);
    }
    if sel.2 >= sel.3 {
        (sel.2, sel.3) = (0.0, 1.0);
    }
    sel
}

/// `mcelem_array_contain_overlap_selec` of `elems` (an array constant's
/// non-null elements) against the most common elements of the array
/// column of `st` (`contains`: `@>`, else `&&`), times its non-null
/// fraction when it has statistics (`calc_arraycontsel`,
/// `scalararraysel_containment`). `None` if the element type has no
/// comparison function.
/// ponytail: statistics the user may not read all rows of are not used
/// (`statistic_proc_security_check` of the comparison function).
// matches src/backend/utils/adt/array_selfuncs.c mcelem_array_contain_overlap_selec
pub(crate) fn array_contain_overlap(
    cat: &CatalogSnapshot,
    st: Option<ColStat>,
    elemtype: Oid,
    mut elems: Vec<Datum>,
    contains: bool,
) -> Option<f64> {
    const DEFAULT_CONTAIN_SEL: f64 = 0.005;
    let cmp = cat.type_cmp(elemtype).ok()?;
    let order = |a: &Datum, b: &Datum| cmp.compare(a, b).unwrap_or(0);
    elems.sort_by(|a, b| order(a, b).cmp(&0));
    let st = st.filter(|s| s.stats.is_some() && !s.acl_denied);
    let slot = st.and_then(|s| {
        slot(
            cat,
            s.relid,
            s.attno,
            s.inh,
            crate::analyzestats::STATISTIC_KIND_MCELEM,
        )
    });
    let (mcelem, numbers) = match &slot {
        Some(s) if s.numbers.len() == s.values.len() + 3 => (&s.values[..], Some(&s.numbers[..])),
        Some(s) => (&s.values[..], None),
        None => (&[][..], None),
    };
    let minfreq = numbers.map_or(2.0 * DEFAULT_CONTAIN_SEL as f32, |n| n[mcelem.len()] as f32);
    let mut selec: f64 = if contains { 1.0 } else { 0.0 };
    let mut idx = 0;
    for (i, e) in elems.iter().enumerate() {
        if i > 0 && order(&elems[i - 1], e) == 0 {
            continue;
        }
        let mut found = false;
        while idx < mcelem.len() {
            let c = order(&mcelem[idx], e);
            if c < 0 {
                idx += 1;
            } else {
                found = c == 0;
                break;
            }
        }
        let elem_selec = match numbers {
            Some(n) if found => {
                idx += 1;
                n[idx - 1]
            }
            _ => DEFAULT_CONTAIN_SEL.min((minfreq / 2.0) as f64),
        };
        selec = if contains {
            selec * elem_selec
        } else {
            selec + elem_selec - selec * elem_selec
        };
        selec = selec.clamp(0.0, 1.0);
    }
    Some(match st {
        Some(s) => selec * (1.0 - s.stats.map_or(0.0, |x| x.0)),
        None => selec,
    })
}
