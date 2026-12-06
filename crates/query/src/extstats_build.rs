//! ANALYZE's extended statistics: src/backend/statistics/extended_stats.c
//! (`BuildRelationExtStatistics`, `ComputeExtStatisticsRows`,
//! `statext_compute_stattarget`, `make_build_data`, `compute_expr_stats`,
//! `serialize_expr_stats`), mvdistinct.c `statext_ndistinct_build`,
//! dependencies.c `statext_dependencies_build`, mcv.c `statext_mcv_build`.
//!
//! ponytail: sorts compare with the type's default btree comparison, not
//! the column collation (right for C-collation data); virtual generated
//! columns in the expressions are not expanded.

use crate::QueryCtx;
use crate::analyzestats::{
    Col, Rows, compute, compute_trivial_stats, examine_target, statistic_tuple,
};
use crate::exec::record;
use catalog::{CatalogSnapshot, PgAttribute, PgStatisticExt, Tuple};
use errors::{PgError, Result, Severity, args, error, sqlstate};
use std::cell::RefCell;
use storage::Oid;
use types::array::{Array, Elem};
use types::pgmcv::{self, McvItem, McvList, McvTypeInfo};
use types::pgstats::{self, DepItem, NDistinctItem};
use types::tsearch::pg_qsort;
use types::{Datum, Support};

/// `WIDTH_THRESHOLD` of analyze.c.
const WIDTH_THRESHOLD: usize = 1024;

/// One `StatExtEntry` that can be built.
pub(crate) struct Entry {
    st: PgStatisticExt,
    exprs: Vec<crate::nodes::Expr>,
    stattarget: i32,
    /// The statistics object could not be built (a column has no
    /// statistics, or an expression can't be analyzed).
    skip: bool,
}

/// A placeholder column for an expression (`examine_expression`).
fn expr_att(
    cat: &CatalogSnapshot,
    base: &PgAttribute,
    e: &crate::nodes::Expr,
) -> Option<PgAttribute> {
    let t = cat.typ(e.typ())?;
    let mut a = base.clone();
    a.attnum = 0;
    a.atttypid = e.typ();
    a.atttypmod = e.typmod();
    a.attcollation = e.collation();
    a.attlen = t.typlen;
    a.attbyval = t.typbyval;
    a.attalign = t.typalign;
    a.attstorage = t.typstorage;
    a.attisdropped = false;
    a.attgenerated = 0;
    a.attstattarget = None;
    a.attoptions = None;
    Some(a)
}

/// `fetch_statentries_for_relation` + `lookup_var_attr_stats` +
/// `statext_compute_stattarget`; also the sample size they ask for
/// (`ComputeExtStatisticsRows`).
pub(crate) fn entries(
    cat: &CatalogSnapshot,
    relid: Oid,
    cols: &[Col],
    default_target: i32,
) -> Result<(Vec<Entry>, usize)> {
    let mut out = Vec::new();
    let mut result = 0;
    if cols.is_empty() {
        return Ok((out, 0));
    }
    let base = &cat.columns(relid)[0];
    for st in cat.statexts_of(relid) {
        let mut exprs = match &st.stxexprs {
            Some(s) => crate::nodes::read::string_to_list(s)?,
            None => vec![],
        };
        // matches extended_stats.c fetch_statentries_for_relation
        for e in &mut exprs {
            crate::generated::expand_in_expr(cat, relid, e);
        }
        let mut skip = false;
        let mut attstats = Vec::new();
        for &k in &st.stxkeys {
            match cols.iter().find(|c| c.att.attnum == k) {
                Some(c) => attstats.push(c.att.attstattarget.map_or(-1, |t| t as i32)),
                None => skip = true,
            }
        }
        for e in &exprs {
            match expr_att(cat, base, e) {
                Some(a) if examine_target(cat, &a, default_target)?.is_some() => {}
                _ => skip = true,
            }
        }
        // statext_compute_stattarget
        let mut stattarget = st.stxstattarget.map_or(-1, |t| t as i32);
        if stattarget < 0 {
            stattarget = attstats.iter().copied().fold(-1, i32::max);
            if stattarget < 0 {
                stattarget = default_target;
            }
        }
        if !skip {
            result = result.max(stattarget);
        }
        out.push(Entry {
            st: st.clone(),
            exprs,
            stattarget,
            skip,
        });
    }
    Ok((out, 300 * result as usize))
}

struct Mss {
    cmps: Vec<Support>,
    err: RefCell<Option<PgError>>,
}

type Row<'a> = Vec<Option<&'a Datum>>;

impl Mss {
    /// `ApplySortComparator` on one dimension: NULLs sort last.
    fn dim(&self, d: usize, a: Option<&Datum>, b: Option<&Datum>) -> i32 {
        match (a, b) {
            (None, None) => 0,
            (None, _) => 1,
            (_, None) => -1,
            (Some(x), Some(y)) => match self.cmps[d].compare(x, y) {
                Ok(r) => r.signum(),
                Err(e) => {
                    self.err.borrow_mut().get_or_insert(e);
                    0
                }
            },
        }
    }
    /// `multi_sort_compare_dims`.
    fn dims(&self, from: usize, to: usize, a: &Row, b: &Row) -> i32 {
        for d in from..=to {
            let r = self.dim(d, a[d], b[d]);
            if r != 0 {
                return r;
            }
        }
        0
    }
    fn all(&self, a: &Row, b: &Row) -> i32 {
        self.dims(0, self.cmps.len() - 1, a, b)
    }
    fn check(&self) -> Result<()> {
        match self.err.borrow_mut().take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// `StatsBuildData`.
struct Data<'a> {
    attnums: Vec<i16>,
    typids: Vec<Oid>,
    /// values[column][row]
    values: Vec<Vec<Option<Datum>>>,
    numrows: usize,
    cat: &'a CatalogSnapshot,
}

impl Data<'_> {
    fn mss(&self, dims: &[usize]) -> Result<Mss> {
        let mut cmps = Vec::new();
        for &d in dims {
            cmps.push(self.cat.type_cmp(self.typids[d]).map_err(|_| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for ordering operator for type %u", self.typids[d]
                )
            })?);
        }
        Ok(Mss {
            cmps,
            err: RefCell::new(None),
        })
    }

    /// `build_sorted_items`: rows over `dims`, too-wide ones dropped, sorted.
    fn sorted_items(&self, dims: &[usize], mss: &Mss) -> Result<Vec<Row<'_>>> {
        let wide: Vec<bool> = dims
            .iter()
            .map(|&d| self.cat.typ(self.typids[d]).is_some_and(|t| t.typlen == -1))
            .collect();
        let mut items: Vec<Row> = Vec::new();
        'rows: for r in 0..self.numrows {
            let mut row = Vec::with_capacity(dims.len());
            for (j, &d) in dims.iter().enumerate() {
                let v = self.values[d][r].as_ref();
                if wide[j]
                    && let Some(v) = v
                    && v.as_bytes().len() + 4 > WIDTH_THRESHOLD
                {
                    continue 'rows;
                }
                row.push(v);
            }
            items.push(row);
        }
        pg_qsort(&mut items, &mut |a, b| mss.all(a, b));
        mss.check()?;
        Ok(items)
    }
}

/// Variations/combinations as the generators of mvdistinct.c / dependencies.c.
fn combinations(n: usize, k: usize) -> Vec<Vec<usize>> {
    fn rec(n: usize, k: usize, start: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if cur.len() == k {
            out.push(cur.clone());
            return;
        }
        for i in start..n {
            cur.push(i);
            rec(n, k, i + 1, cur, out);
            cur.pop();
        }
    }
    let mut out = Vec::new();
    rec(n, k, 0, &mut Vec::new(), &mut out);
    out
}

/// `generate_dependencies_recurse`: first k-1 ascending, then the implied one.
fn dependencies_gen(n: usize, k: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    for mut c in combinations(n, k - 1) {
        for i in 0..n {
            if !c.contains(&i) {
                c.push(i);
                out.push(c.clone());
                c.pop();
            }
        }
    }
    out
}

/// `statext_ndistinct_build` + serialize.
fn ndistinct_build(d: &Data, totalrows: f64) -> Result<Vec<u8>> {
    let n = d.attnums.len();
    let mut items = Vec::new();
    for k in 2..=n {
        for comb in combinations(n, k) {
            let mss = d.mss(&comb)?;
            let mut rows: Vec<Row> = (0..d.numrows)
                .map(|r| comb.iter().map(|&c| d.values[c][r].as_ref()).collect())
                .collect();
            pg_qsort(&mut rows, &mut |a, b| mss.all(a, b));
            mss.check()?;
            let (mut f1, mut cnt, mut dd) = (0i32, 1, 1i32);
            for i in 1..rows.len() {
                if mss.all(&rows[i], &rows[i - 1]) != 0 {
                    if cnt == 1 {
                        f1 += 1;
                    }
                    dd += 1;
                    cnt = 0;
                }
                cnt += 1;
            }
            if cnt == 1 {
                f1 += 1;
            }
            mss.check()?;
            // estimate_ndistinct
            let numrows = d.numrows as f64;
            let denom = (numrows - f1 as f64) + f1 as f64 * numrows / totalrows;
            let mut nd = numrows * dd as f64 / denom;
            nd = nd.max(dd as f64).min(totalrows);
            items.push(NDistinctItem {
                ndistinct: (nd + 0.5).floor(),
                attrs: comb.iter().map(|&c| d.attnums[c]).collect(),
            });
        }
    }
    Ok(pgstats::ndistinct_serialize(&items))
}

/// `dependency_degree`.
fn dependency_degree(d: &Data, dep: &[usize]) -> Result<f64> {
    let k = dep.len();
    let mss = d.mss(dep)?;
    let items = d.sorted_items(dep, &mss)?;
    let nitems = items.len();
    let (mut group, mut violations, mut supporting) = (1usize, 0, 0usize);
    for i in 1..=nitems {
        if i == nitems || mss.dims(0, k - 2, &items[i - 1], &items[i]) != 0 {
            if violations == 0 {
                supporting += group;
            }
            violations = 0;
            group = 1;
            continue;
        } else if mss.dim(k - 1, items[i - 1][k - 1], items[i][k - 1]) != 0 {
            violations += 1;
        }
        group += 1;
    }
    mss.check()?;
    Ok(supporting as f64 * 1.0 / d.numrows as f64)
}

/// `statext_dependencies_build` + serialize.
fn dependencies_build(d: &Data) -> Result<Option<Vec<u8>>> {
    let mut deps = Vec::new();
    for k in 2..=d.attnums.len() {
        for dep in dependencies_gen(d.attnums.len(), k) {
            let degree = dependency_degree(d, &dep)?;
            if degree == 0.0 {
                continue;
            }
            deps.push(DepItem {
                degree,
                attrs: dep.iter().map(|&i| d.attnums[i]).collect(),
            });
        }
    }
    Ok((!deps.is_empty()).then(|| pgstats::dependencies_serialize(&deps)))
}

/// `get_mincount_for_mcv_list`.
fn mincount(samplerows: usize, totalrows: f64) -> f64 {
    let (n, big_n) = (samplerows as f64, totalrows);
    let denom = big_n - n + 0.04 * n * (big_n - 1.0);
    if denom == 0.0 {
        0.0
    } else {
        n * (big_n - n) / denom
    }
}

/// `statext_mcv_build` + `statext_mcv_serialize`.
fn mcv_build(d: &Data, totalrows: f64, stattarget: usize) -> Result<Option<Vec<u8>>> {
    let n = d.attnums.len();
    let dims: Vec<usize> = (0..n).collect();
    let mss = d.mss(&dims)?;
    let items = d.sorted_items(&dims, &mss)?;
    if items.is_empty() {
        return Ok(None);
    }
    // build_distinct_groups, then by count descending
    let mut groups: Vec<(Row, usize)> = Vec::new();
    for it in &items {
        match groups.last_mut() {
            Some((g, c)) if mss.all(g, it) == 0 => *c += 1,
            _ => groups.push((it.clone(), 1)),
        }
    }
    mss.check()?;
    pg_qsort(&mut groups, &mut |a, b| match a.1.cmp(&b.1) {
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => -1,
        _ => 1,
    });
    let numrows = d.numrows;
    let mut nitems = stattarget.min(groups.len());
    let minc = mincount(numrows, totalrows);
    for (i, g) in groups.iter().enumerate().take(nitems) {
        if (g.1 as f64) < minc {
            nitems = i;
            break;
        }
    }
    if nitems == 0 {
        return Ok(None);
    }
    // build_column_frequencies: per column, distinct value -> summed count
    let mut freqs: Vec<Vec<(Option<&Datum>, usize)>> = Vec::new();
    for j in 0..n {
        let mut v: Vec<(Option<&Datum>, usize)> = groups.iter().map(|g| (g.0[j], g.1)).collect();
        v.sort_by(|a, b| mss.dim(j, a.0, b.0).cmp(&0));
        let mut ded: Vec<(Option<&Datum>, usize)> = Vec::new();
        for e in v {
            match ded.last_mut() {
                Some(l) if mss.dim(j, l.0, e.0) == 0 => l.1 += e.1,
                _ => ded.push(e),
            }
        }
        freqs.push(ded);
    }
    mss.check()?;
    let mut list = McvList {
        types: d.typids.clone(),
        items: Vec::new(),
    };
    for g in groups.iter().take(nitems) {
        let mut base = 1.0;
        for (j, fj) in freqs.iter().enumerate() {
            let f = fj
                .binary_search_by(|e| mss.dim(j, e.0, g.0[j]).cmp(&0))
                .map(|i| fj[i].1)
                .unwrap_or(0);
            base *= f as f64 / numrows as f64;
        }
        list.items.push(McvItem {
            values: g.0.iter().map(|v| v.cloned()).collect(),
            frequency: g.1 as f64 / numrows as f64,
            base_frequency: base,
        });
    }
    mss.check()?;
    let info: Vec<McvTypeInfo> = d
        .typids
        .iter()
        .map(|&t| {
            let t = d.cat.typ(t).unwrap();
            McvTypeInfo {
                typlen: t.typlen as i32,
                typbyval: t.typbyval,
            }
        })
        .collect();
    let cmps = &mss.cmps;
    Ok(Some(pgmcv::mcv_serialize(
        &list,
        &info,
        &mut |dim, x, y| Ok(cmps[dim].compare(x, y)?.cmp(&0)),
    )?))
}

/// `BuildRelationExtStatistics`: the pg_statistic_ext_data rows (not
/// inherited) and the WARNINGs.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    entries: &[Entry],
    inh: bool,
    rows: &Rows,
    totalrows: f64,
    warnings: &mut Vec<PgError>,
) -> Result<Vec<Tuple>> {
    use crate::exec::expr::compile;
    let mut out = Vec::new();
    let rel = cat.rel(relid).unwrap();
    let relns = cat.namespace(rel.relnamespace).map(|n| n.nspname.clone());
    let not_computed = |st: &PgStatisticExt| {
        let mut e = PgError::new(
            Severity::Warning,
            sqlstate::INVALID_OBJECT_DEFINITION,
            "statistics object \"%s.%s\" could not be computed for relation \"%s.%s\"",
            args![
                cat.namespace(st.stxnamespace)
                    .map_or(String::new(), |n| n.nspname.clone()),
                st.stxname.clone(),
                cat.namespace(rel.relnamespace)
                    .map_or(String::new(), |n| n.nspname.clone()),
                rel.relname.clone()
            ],
        );
        // errtable(onerel)
        e.schema = relns.clone();
        e.table = Some(rel.relname.clone());
        e
    };
    if rows.is_empty() {
        return Ok(out);
    }
    let layout = crate::indexcmds::heap_layout(cat, relid);
    let cx = crate::copy::bare_cx(ctx);
    // a zero-column table has no statistics objects, hence no entries
    let Some(base) = cat.columns(relid).first() else {
        return Ok(out);
    };
    for e in entries {
        let st = &e.st;
        if e.skip {
            warnings.push(not_computed(st));
            continue;
        }
        if e.stattarget == 0 {
            continue;
        }
        // make_build_data
        let mut attnums: Vec<i16> = st.stxkeys.clone();
        let mut typids = Vec::new();
        let mut values: Vec<Vec<Option<Datum>>> = Vec::new();
        for &k in &st.stxkeys {
            let a = cat.attribute(relid, k).unwrap();
            typids.push(a.atttypid);
            let i = (k - 1) as usize;
            values.push(rows.iter().map(|r| r.get(i).cloned().flatten()).collect());
        }
        let mut eatts = Vec::new();
        for (i, ex) in e.exprs.iter().enumerate() {
            attnums.push(-1 - i as i16);
            typids.push(ex.typ());
            let c = compile(cat, ex, &layout)?;
            let mut v = Vec::with_capacity(rows.len());
            for r in rows {
                v.push(c.eval(r, &cx, None)?);
            }
            values.push(v);
            eatts.push(expr_att(cat, base, ex).unwrap());
        }
        let d = Data {
            attnums,
            typids,
            values,
            numrows: rows.len(),
            cat,
        };
        let n = d.attnums.len();
        let mut t: Tuple = vec![
            Some(Datum::from_oid(st.oid)),
            Some(Datum::from_bool(inh)),
            None,
            None,
            None,
            None,
        ];
        for &kind in &st.stxkind {
            match kind {
                b'd' if n >= 2 => {
                    t[2] = Some(Datum::from_bytes(ndistinct_build(&d, totalrows)?));
                }
                b'f' if n >= 2 => {
                    t[3] = dependencies_build(&d)?.map(Datum::from_bytes);
                }
                b'm' => {
                    t[4] = mcv_build(&d, totalrows, e.stattarget as usize)?.map(Datum::from_bytes);
                }
                b'e' => {
                    if e.exprs.is_empty() {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "requested expression stats, but there are no expressions"
                        ));
                    }
                    t[5] = Some(expr_stats(cat, &eatts, &d, st.stxkeys.len(), e.stattarget)?);
                }
                _ => {}
            }
        }
        out.push(t);
    }
    Ok(out)
}

/// `compute_expr_stats` + `serialize_expr_stats`.
fn expr_stats(
    cat: &CatalogSnapshot,
    atts: &[PgAttribute],
    d: &Data,
    nkeys: usize,
    target: i32,
) -> Result<Datum> {
    let typid = crate::statsext_import::statistic_typid(cat);
    let desc = record::named_desc(cat, typid)?;
    let stamp = record::stamp(cat, typid, &desc)?;
    let mut out = Vec::new();
    for (i, a) in atts.iter().enumerate() {
        let col = examine_target(cat, a, target)?
            .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "expression is not analyzable"))?;
        let vals: Vec<Option<&Datum>> = d.values[nkeys + i].iter().map(Option::as_ref).collect();
        // the sample is its own population here (tcnt, tcnt)
        let s = compute(cat, &col, &vals, d.numrows as f64)
            .unwrap_or_else(|_| compute_trivial_stats(&col, &vals));
        if s.valid {
            let t = statistic_tuple(&col, 0, false, &s)?;
            out.push(Some(record::form(&stamp, &desc, &t)?));
        } else {
            out.push(None);
        }
    }
    let elem = Elem {
        typ: typid,
        len: -1,
        byval: false,
        align: b'd',
        delim: b',',
    };
    Ok(Array::from_items(typid, out).encode(&elem))
}
