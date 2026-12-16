//! ANALYZE's column statistics: src/backend/commands/analyze.c
//! `do_analyze_rel`, `examine_attribute`, `acquire_sample_rows`,
//! `std_typanalyze`, `compute_trivial_stats`, `compute_distinct_stats`,
//! `compute_scalar_stats`, `analyze_mcv_list` and `build_statistic_tuple`.
//!
//! ponytail: every block is read (stock samples 300 * target blocks),
//! so tables of at most 300 * target rows give stock's exact numbers and
//! bigger ones a reservoir sample of their rows. Not done yet: the
//! element statistics of arrays (`array_typanalyze`).
//! Stored widths assume no compression: a varlena counts its 1- or
//! 4-byte header as `heap_fill_tuple` would pick it.

use crate::QueryCtx;
use crate::exec::funcs::Prng;
use crate::statsimport::{empty_statistic, float4_array, set_slot};
use catalog::{CatalogSnapshot, PgAttribute, Tuple};
use errors::{PgError, Result};
use std::cell::RefCell;
use std::cmp::Ordering;
use storage::Oid;
use types::{Datum, Support};

/// `STATISTIC_KIND_*` (pg_statistic.h).
pub(crate) const STATISTIC_KIND_MCV: i16 = 1;
pub(crate) const STATISTIC_KIND_HISTOGRAM: i16 = 2;
pub(crate) const STATISTIC_KIND_CORRELATION: i16 = 3;
pub(crate) const STATISTIC_KIND_MCELEM: i16 = 4;
pub(crate) const STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM: i16 = 6;
pub(crate) const STATISTIC_KIND_BOUNDS_HISTOGRAM: i16 = 7;
pub(crate) const STATISTIC_KIND_DECHIST: i16 = 5;
const FLOAT8OID: Oid = 701;
/// `TextEqualOperator`.
const TEXT_EQ_OPR: Oid = 98;
/// `Float8LessOperator`.
const FLOAT8_LT_OPR: Oid = 672;

/// `WIDTH_THRESHOLD`: wider values are only counted.
const WIDTH_THRESHOLD: usize = 1024;

/// What ANALYZE of one table found.
pub(crate) struct Analyzed {
    pub pages: i32,
    pub totalrows: f64,
    /// Each index's expected row count (`tupleFract * totalrows`), for
    /// `vac_update_relstats` of the indexes.
    pub index_rows: Vec<(Oid, f64)>,
    /// The dead rows seen (`deadrows`), for the statistics system.
    pub deadrows: f64,
    /// The pg_statistic rows to write (`update_attstats`).
    pub stats: Vec<Tuple>,
    /// The pg_statistic_ext_data rows to write (`statext_store`).
    pub ext: Vec<Tuple>,
    /// WARNINGs of the extended statistics build.
    pub warnings: Vec<PgError>,
}

enum Compute {
    Trivial,
    Distinct(Support),
    Scalar(Support),
    /// `range_typanalyze` / `multirange_typanalyze`: the column's base type.
    Range(Oid),
    /// `ts_typanalyze`.
    Tsvector,
    /// An extension's `typanalyze`.
    Ext(&'static dyn ext::planner::TypAnalyze),
}

/// `VacAttrStats` for one column.
pub(crate) struct Col<'a> {
    pub att: &'a PgAttribute,
    pub target: i32,
    compute: Compute,
    eqopr: Oid,
    ltopr: Oid,
    /// `array_typanalyze`'s element type, when it has equality, comparison
    /// and hashing.
    array: Option<ArrayElem>,
}

/// `ArrayAnalyzeExtraData`.
struct ArrayElem {
    typid: Oid,
    typlen: i16,
    typalign: u8,
    eqopr: Oid,
    cmp: Support,
}

/// The default btree `<` and `=` of `t` as `get_sort_group_operators`
/// takes them from the type cache: an array's only if its element type
/// has them too.
fn std_ops(cat: &CatalogSnapshot, t: Oid) -> Result<(Oid, Oid)> {
    let (mut lt, mut eq, _) = crate::analyze::sort_group_ops(cat, t)?;
    let base = cat.base_type(t);
    if let Some(ty) = cat.typ(base)
        && ty.typelem != 0
        && ty.typlen == -1
        && ty.typsubscript != 0
    {
        let (elt, eleq) = std_ops(cat, ty.typelem)?;
        if elt == 0 {
            lt = 0;
        }
        if eleq == 0 {
            eq = 0;
        }
    }
    Ok((lt, eq))
}

/// `examine_attribute` + `std_typanalyze`: `None` if the column gets no
/// statistics.
fn examine<'a>(
    cat: &CatalogSnapshot,
    att: &'a PgAttribute,
    default_target: i32,
) -> Result<Option<Col<'a>>> {
    if att.attisdropped || att.attgenerated == b'v' {
        return Ok(None);
    }
    let target = match att.attstattarget {
        Some(0) => return Ok(None),
        Some(t) if t > 0 => t as i32,
        _ => default_target,
    };
    examine_target(cat, att, target)
}

/// `examine_attribute` / `examine_expression` once the target is known.
pub(crate) fn examine_target<'a>(
    cat: &CatalogSnapshot,
    att: &'a PgAttribute,
    target: i32,
) -> Result<Option<Col<'a>>> {
    let Some(ty) = cat.typ(att.atttypid) else {
        return Ok(None);
    };
    if ty.typlen == -2 {
        return Ok(None);
    }
    // the function's symbol, never its name
    let custom = match crate::plan::support::sym(cat, ty.typanalyze) {
        _ if ty.typanalyze == 0 => None,
        Some(crate::plan::support::Sym::Internal(s)) => Some(s),
        Some(crate::plan::support::Sym::Ext(ext::Function::TypAnalyze(t))) => {
            return Ok(Some(Col {
                att,
                target,
                compute: Compute::Ext(t),
                eqopr: 0,
                ltopr: 0,
                array: None,
            }));
        }
        _ => Some(""),
    };
    if matches!(custom, Some("range_typanalyze" | "multirange_typanalyze")) {
        return Ok(Some(Col {
            att,
            target,
            compute: Compute::Range(cat.base_type(att.atttypid)),
            eqopr: 0,
            ltopr: 0,
            array: None,
        }));
    }
    if custom == Some("ts_typanalyze") {
        return Ok(Some(Col {
            att,
            target,
            compute: Compute::Tsvector,
            eqopr: 0,
            ltopr: 0,
            array: None,
        }));
    }
    if ty.typanalyze != 0 && custom != Some("array_typanalyze") {
        return Ok(None);
    }
    let (ltopr, eqopr) = std_ops(cat, att.atttypid)?;
    // compare_scalars sorts with the column's collation (an ICU one,
    // nondeterministic ones included, needs its own comparator)
    let collated = || {
        let opc = cat
            .default_opclass(cat.base_type(att.atttypid), crate::analyze::BTREE_AM_OID)
            .ok()??;
        let opc = cat.opclass(opc)?;
        let p = cat.amproc(opc.opcfamily, opc.opcintype, opc.opcintype, 1)?;
        cat.collated_builtin(p.amproc, att.attcollation)
    };
    let compute = if eqopr != 0 && ltopr != 0 {
        match collated().map_or_else(|| cat.type_cmp(att.atttypid), Ok) {
            Ok(s) => Compute::Scalar(s),
            Err(_) => Compute::Trivial,
        }
    } else if eqopr != 0 {
        match cat.oper(eqopr).and_then(|o| cat.support(o.oprcode)) {
            Some(f) => Compute::Distinct(f),
            None => Compute::Trivial,
        }
    } else {
        Compute::Trivial
    };
    let array = if custom == Some("array_typanalyze") {
        array_elem(cat, att.atttypid)?
    } else {
        None
    };
    Ok(Some(Col {
        att,
        target,
        compute,
        eqopr,
        ltopr,
        array,
    }))
}

/// `array_typanalyze`: the element type's equality, comparison and hash
/// support, if it has all three.
// matches src/backend/utils/adt/array_typanalyze.c array_typanalyze
fn array_elem(cat: &CatalogSnapshot, t: Oid) -> Result<Option<ArrayElem>> {
    let Some(elem) = cat
        .typ(cat.base_type(t))
        .map(|ty| ty.typelem)
        .filter(|&e| e != 0)
    else {
        return Ok(None);
    };
    let (_, eqopr) = std_ops(cat, elem)?;
    let hashable = cat
        .default_opclass(elem, storage::hash::HASH_AM_OID)?
        .is_some();
    let (Some(ty), Ok(cmp)) = (cat.typ(elem), cat.type_cmp(elem)) else {
        return Ok(None);
    };
    if eqopr == 0 || !hashable {
        return Ok(None);
    }
    Ok(Some(ArrayElem {
        typid: elem,
        typlen: ty.typlen,
        typalign: ty.typalign,
        eqopr,
        cmp,
    }))
}

/// A slot: kind, operator, numbers, values.
/// The values' own type (OID, typlen, typalign, collation) when it isn't
/// the column's.
type SlotTy = Option<(Oid, i16, u8, Oid)>;
type Slot = (i16, Oid, Option<Vec<f32>>, Option<Vec<Datum>>, SlotTy);
/// Sampled rows' values.
pub(crate) type Rows = Vec<Vec<Option<Datum>>>;

/// A column statistic as the compute functions leave it.
#[derive(Default)]
pub(crate) struct Stats {
    pub valid: bool,
    nullfrac: f32,
    width: i32,
    distinct: f32,
    /// (kind, operator, numbers, values)
    slots: Vec<Slot>,
}

/// `do_analyze_rel` of a plain table or matview: sample, compute, and the
/// rows to store.
pub(crate) fn analyze_rel(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    va_cols: &[String],
    inh: bool,
    verbose: bool,
) -> Result<Analyzed> {
    // do_analyze_rel: index expressions run as the owner in a
    // security-restricted operation
    // matches src/backend/commands/analyze.c do_analyze_rel
    let (ctx, _restricted) = ctx.restricted_as(cat.rel(relid).map_or(ctx.role, |r| r.relowner));
    let ctx = &ctx;
    let default_target = ctx.guc.guc().int("default_statistics_target");
    let mut cols = Vec::new();
    if va_cols.is_empty() {
        for a in cat.columns(relid) {
            cols.extend(examine(cat, a, default_target)?);
        }
    } else {
        for n in va_cols {
            if let Some(a) = cat.attribute_by_name(relid, n) {
                cols.extend(examine(cat, a, default_target)?);
            }
        }
    }
    // AnlIndexData: indexes with expressions (their columns' statistics,
    // unless only some columns were named) or a predicate
    let mut indexes = Vec::new();
    let mut index_rows = Vec::new();
    for ind in cat.indexes_of(relid).filter(|_| !inh) {
        if ind.indexprs.is_none() && ind.indpred.is_none() {
            continue;
        }
        let mut icols = Vec::new();
        if va_cols.is_empty() && ind.indexprs.is_some() {
            let iatts = cat.columns(ind.indexrelid);
            for (i, &k) in ind.indkey.iter().enumerate().take(ind.indnatts as usize) {
                if k == 0
                    && let Some(a) = iatts.get(i)
                    && let Some(c) = examine(cat, a, default_target)?
                {
                    icols.push((i, c));
                }
            }
        }
        indexes.push((ind, icols));
    }
    let targrows = (cols
        .iter()
        .chain(indexes.iter().flat_map(|i| i.1.iter().map(|c| &c.1))))
    .map(|c| match &c.compute {
        Compute::Ext(t) => t.min_rows(&ext_column(c)) as i32,
        _ => 300 * c.target,
    })
    .fold(100, i32::max) as usize;
    let (ext_entries, ext_rows) =
        crate::extstats_build::entries(cat, relid, &cols, default_target)?;
    let targrows = targrows.max(ext_rows);
    let mut fdw_notices = Vec::new();
    let (pages, rows, totalrows, deadrows) = if inh {
        let (rows, total) = acquire_inherited_sample_rows(ctx, cat, relid, targrows, verbose)?;
        (0, rows, total, 0.0)
    } else if cat.rel(relid).is_some_and(|r| r.relkind == b'f') {
        // the wrapper's AcquireSampleRowsFunc, and AnalyzeForeignTable's pages
        let r = crate::fdw::routine_by_relid(cat, relid)?;
        let cx = crate::copy::bare_cx(ctx);
        let pages = r.analyze_table(&cx, relid)?.unwrap_or(0);
        let (rows, total) = r.acquire_sample_rows(&cx, relid, targrows)?;
        fdw_notices = cx.notices.take();
        (pages as i32, rows, total, 0.0)
    } else {
        acquire_sample_rows(ctx, cat, relid, targrows, verbose)?
    };
    let mut stats = Vec::new();
    let mut ext = Vec::new();
    let mut warnings = fdw_notices;
    if !rows.is_empty() {
        for c in &cols {
            let i = (c.att.attnum - 1) as usize;
            let vals: Vec<Option<&Datum>> = rows
                .iter()
                .map(|r| r.get(i).and_then(|v| v.as_ref()))
                .collect();
            // ponytail: a type whose comparison isn't implemented yet (an
            // array of aclitem) gets the trivial statistics, not an error
            let mut s = compute(cat, c, &vals, totalrows)
                .unwrap_or_else(|_| compute_trivial_stats(c, &vals));
            // (the cached attoptions miss ALTER COLUMN SET's change)
            let opts = cat.attribute_options(ctx.xact, relid, c.att.attnum, "attoptions")?;
            if let Some(nd) = attopt_n_distinct(&opts)
                && nd != 0.0
            {
                s.distinct = nd as f32;
            }
            if s.valid {
                stats.push(statistic_tuple(c, relid, inh, &s)?);
            }
        }
        for (ind, icols) in &indexes {
            let (st, n) = compute_index_stats(ctx, cat, relid, ind, icols, &rows, totalrows)?;
            stats.extend(st);
            index_rows.push((ind.indexrelid, n));
        }
        ext = crate::extstats_build::build(
            ctx,
            cat,
            relid,
            &ext_entries,
            inh,
            &rows,
            totalrows,
            &mut warnings,
        )?;
    }
    // the other indexes hold every row (tupleFract 1.0)
    if !inh {
        for ind in cat.indexes_of(relid) {
            if !index_rows.iter().any(|x| x.0 == ind.indexrelid) {
                index_rows.push((ind.indexrelid, totalrows.ceil()));
            }
        }
    }
    Ok(Analyzed {
        pages,
        totalrows,
        index_rows,
        deadrows,
        stats,
        ext,
        warnings,
    })
}

/// `compute_index_stats` for one index: its predicate and expressions
/// over the sampled rows, the expression columns' statistics.
// matches src/backend/commands/analyze.c compute_index_stats
fn compute_index_stats(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    ind: &catalog::PgIndex,
    icols: &[(usize, Col)],
    rows: &Rows,
    totalrows: f64,
) -> Result<(Vec<Tuple>, f64)> {
    use crate::exec::expr::compile;
    let layout = crate::indexcmds::heap_layout(cat, relid);
    let pred = match &ind.indpred {
        Some(s) => Some(compile(
            cat,
            &crate::nodes::read::string_to_node(s)?,
            &layout,
        )?),
        None => None,
    };
    let exprs = match &ind.indexprs {
        Some(s) => crate::nodes::read::string_to_list(s)?
            .iter()
            .map(|e| compile(cat, e, &layout))
            .collect::<Result<Vec<_>>>()?,
        None => Vec::new(),
    };
    let cx = crate::copy::bare_cx(ctx);
    // the expression number of each index column that has one
    let mut expr_no = Vec::new();
    let mut n = 0;
    for &k in &ind.indkey {
        expr_no.push((k == 0).then(|| {
            n += 1;
            n - 1
        }));
    }
    let mut vals: Vec<Vec<Option<Datum>>> = vec![Vec::new(); icols.len()];
    let mut numindexrows = 0usize;
    for row in rows {
        if let Some(p) = &pred
            && !p.eval(row, &cx, None)?.is_some_and(|v| v.as_bool())
        {
            continue;
        }
        numindexrows += 1;
        if icols.is_empty() {
            continue;
        }
        // FormIndexDatum
        let mut v = Vec::with_capacity(exprs.len());
        for e in &exprs {
            v.push(e.eval(row, &cx, None)?);
        }
        for (j, (i, _)) in icols.iter().enumerate() {
            vals[j].push(expr_no[*i].and_then(|x| v[x].clone()));
        }
    }
    let totalindexrows = (numindexrows as f64 / rows.len() as f64 * totalrows).ceil();
    let mut out = Vec::new();
    if numindexrows > 0 {
        for ((_, c), v) in icols.iter().zip(&vals) {
            let refs: Vec<Option<&Datum>> = v.iter().map(Option::as_ref).collect();
            let s = compute(cat, c, &refs, totalindexrows)
                .unwrap_or_else(|_| compute_trivial_stats(c, &refs));
            if s.valid {
                out.push(statistic_tuple(c, ind.indexrelid, false, &s)?);
            }
        }
    }
    Ok((out, totalindexrows))
}

/// `get_attribute_options(...)->n_distinct`.
fn attopt_n_distinct(opts: &[String]) -> Option<f64> {
    opts.iter()
        .find_map(|o| o.strip_prefix("n_distinct=")?.parse().ok())
}

/// `acquire_sample_rows`: the relation's length, the sampled rows in
/// physical order, the live and dead rows in all (extrapolated from the
/// blocks read).
// matches src/backend/commands/analyze.c acquire_sample_rows
fn acquire_sample_rows(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    targrows: usize,
    verbose: bool,
) -> Result<(i32, Rows, f64, f64)> {
    let c = ctx.xact.cluster();
    let loc = cat.locator(c, relid)?;
    let pages = c.nblocks(loc)?;
    c.forget_target_block(loc); // the pg_class update's relcache invalidation
    let desc = cat.tuple_desc(relid);
    let snap = ctx.xact.snapshot();
    let blocks = sample_blocks(pages, targrows, &mut Prng::seed(global_seed()));
    let mut rs = Reservoir::new(targrows);
    let mut rows: Vec<((u32, u16), Tuple)> = Vec::new();
    let (mut samplerows, mut liverows, mut deadrows, mut rowstoskip) = (0.0, 0.0, 0.0, -1.0);
    // one scan per run of consecutive blocks
    let mut i = 0;
    while i < blocks.len() {
        let mut j = i + 1;
        while j < blocks.len() && blocks[j] == blocks[j - 1] + 1 {
            j += 1;
        }
        let mut scan = storage::HeapScan::shared(c.clone(), loc)?;
        scan.set_block_range(blocks[i], blocks[j - 1] + 1);
        i = j;
        for t in scan {
            let t = t?;
            if !storage::heap::satisfies_mvcc(&t, &snap, ctx.xact)? {
                // heapam_scan_analyze_next_tuple: dead, recently dead, or
                // deleted by us
                use storage::heap::VacStatus as V;
                match storage::heap::satisfies_vacuum(&t, c, snap.xmin)? {
                    V::Dead | V::RecentlyDead => deadrows += 1.0,
                    V::DeleteInProgress if ctx.xact.is_current(t.xmax) => deadrows += 1.0,
                    _ => {}
                }
                continue;
            }
            liverows += 1.0;
            if rows.len() < targrows {
                rows.push((t.tid, t.deform(c, cat, &desc)?));
            } else {
                if rowstoskip < 0.0 {
                    rowstoskip = rs.next_s(samplerows, targrows);
                }
                if rowstoskip <= 0.0 {
                    let k = (targrows as f64 * fract(&mut rs.rng)) as usize;
                    rows[k] = (t.tid, t.deform(c, cat, &desc)?);
                }
                rowstoskip -= 1.0;
            }
            samplerows += 1.0;
        }
    }
    if rows.len() == targrows {
        rows.sort_by_key(|r| r.0);
    }
    let m = blocks.len() as f64;
    let extrapolate = |n: f64| match m > 0.0 {
        true => (n / m * pages as f64 + 0.5).floor(),
        false => 0.0,
    };
    let (totalrows, totaldead) = (extrapolate(liverows), extrapolate(deadrows));
    if verbose {
        // matches analyze.c acquire_sample_rows (its ereport(elevel, ...))
        let name = cat.rel(relid).map_or(String::new(), |r| r.relname.clone());
        let m = errors::Msg {
            id: "\"%s\": scanned %d of %u pages, containing %.0f live rows and %.0f dead rows; %d rows in sample, %.0f estimated total rows",
            args: errors::args![
                name,
                blocks.len() as i32,
                pages,
                liverows,
                deadrows,
                rows.len() as i32,
                totalrows
            ],
        };
        ctx.xact.notice(errors::report!(
            Info,
            errors::sqlstate::SUCCESSFUL_COMPLETION,
            "%s",
            m.render()
        ));
    }
    Ok((
        pages as i32,
        rows.into_iter().map(|r| r.1).collect(),
        totalrows,
        totaldead,
    ))
}

/// A seed drawn from `pg_global_prng_state` (`pg_prng_uint32`): random.
fn global_seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let h = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    h >> 32
}

/// `sampler_random_fract`: (0, 1).
fn fract(p: &mut Prng) -> f64 {
    loop {
        let r = p.double();
        if r != 0.0 {
            return r;
        }
    }
}

/// `BlockSampler_Init` + `BlockSampler_Next` (Knuth's Algorithm S): the
/// `n` of `nblocks` blocks to read, in order.
// matches src/backend/utils/misc/sampling.c BlockSampler_Next
fn sample_blocks(nblocks: u32, n: usize, rng: &mut Prng) -> Vec<u32> {
    let (big_n, n) = (nblocks as u64, n as u64);
    let (mut t, mut m) = (0u64, 0u64);
    let mut out = Vec::new();
    while t < big_n && m < n {
        let (mut kk, k) = (big_n - t, n - m);
        if k < kk {
            let v = fract(rng);
            let mut p = 1.0 - k as f64 / kk as f64;
            while v < p {
                t += 1;
                kk -= 1;
                p *= 1.0 - k as f64 / kk as f64;
            }
        }
        m += 1;
        out.push(t as u32);
        t += 1;
    }
    out
}

/// `ReservoirStateData`: Vitter's reservoir sampling.
struct Reservoir {
    rng: Prng,
    w: f64,
}

impl Reservoir {
    /// `reservoir_init_selection_state`.
    fn new(n: usize) -> Reservoir {
        let mut rng = Prng::seed(global_seed());
        let w = (-fract(&mut rng).ln() / n as f64).exp();
        Reservoir { rng, w }
    }

    /// `reservoir_get_next_S`: how many records to skip, `t` seen so far.
    // matches src/backend/utils/misc/sampling.c reservoir_get_next_S
    fn next_s(&mut self, mut t: f64, n: usize) -> f64 {
        let nf = n as f64;
        if t <= 22.0 * nf {
            // Algorithm X
            let v = fract(&mut self.rng);
            let mut s = 0.0;
            t += 1.0;
            let mut quot = (t - nf) / t;
            while quot > v {
                s += 1.0;
                t += 1.0;
                quot *= (t - nf) / t;
            }
            return s;
        }
        // Algorithm Z
        let mut w = self.w;
        let term = t - nf + 1.0;
        let s = loop {
            let u = fract(&mut self.rng);
            let x = t * (w - 1.0);
            let s = x.floor();
            let tmp = (t + 1.0) / term;
            let lhs = ((((u * tmp * tmp) * (term + s)) / (t + x)).ln() / nf).exp();
            let rhs = (((t + x) / (term + s)) * term) / t;
            if lhs <= rhs {
                w = rhs / lhs;
                break s;
            }
            let mut y = (((u * (t + 1.0)) / term) * (t + s + 1.0)) / (t + x);
            let (mut denom, numer_lim) = if nf < s {
                (t, term + s)
            } else {
                (t - nf + s, t + 1.0)
            };
            let mut numer = t + s;
            while numer >= numer_lim {
                y *= numer / denom;
                denom -= 1.0;
                numer -= 1.0;
            }
            w = (-fract(&mut self.rng).ln() / nf).exp();
            if (y.ln() / nf).exp() <= (t + x) / t {
                break s;
            }
        };
        self.w = w;
        s
    }
}

/// `acquire_inherited_sample_rows`: the sample of a table and its
/// descendants in the parent's column layout, and their live rows.
// matches src/backend/commands/analyze.c acquire_inherited_sample_rows
// ponytail: every child is sampled in full (stock splits targrows by
// relpages), then the union is cut down at random; no foreign children.
fn acquire_inherited_sample_rows(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    targrows: usize,
    verbose: bool,
) -> Result<(Rows, f64)> {
    let pcols = cat.columns(relid);
    let mut rows: Rows = Vec::new();
    let mut total = 0.0;
    for child in cat.find_all_inheritors(relid) {
        let Some(cr) = cat.rel(child) else { continue };
        // (a foreign child: its wrapper's sample, if it can analyze it)
        let (crows, seen) = if cr.relkind == b'f' {
            let r = crate::fdw::routine_by_relid(cat, child)?;
            let cx = crate::copy::bare_cx(ctx);
            if r.analyze_table(&cx, child)?.is_none() {
                continue;
            }
            r.acquire_sample_rows(&cx, child, targrows)?
        } else if !matches!(cr.relkind, b'r' | b'm')
            || crate::tablecmds::others_temp(cat, ctx, child)
        {
            continue;
        } else {
            let (_, crows, seen, _) = acquire_sample_rows(ctx, cat, child, targrows, verbose)?;
            (crows, seen)
        };
        total += seen;
        // the child's columns by name, in the parent's positions
        let map: Vec<Option<usize>> = pcols
            .iter()
            .map(|p| {
                if p.attisdropped {
                    return None;
                }
                cat.attribute_by_name(child, &p.attname)
                    .filter(|a| !a.attisdropped)
                    .map(|a| (a.attnum - 1) as usize)
            })
            .collect();
        rows.extend(crows.into_iter().map(|r| {
            map.iter()
                .map(|m| m.and_then(|i| r.get(i).cloned().flatten()))
                .collect()
        }));
    }
    if rows.len() > targrows {
        let mut rng = Prng::seed(global_seed());
        let n = rows.len();
        for i in 0..targrows {
            rows.swap(i, rng.uint64_range(i as u64, n as u64 - 1) as usize);
        }
        rows.truncate(targrows);
    }
    Ok((rows, total))
}

/// The width a value takes in a heap tuple (`VARSIZE_ANY`).
fn stored_width(att: &PgAttribute, d: &Datum) -> f64 {
    let n = d.as_bytes().len();
    if att.attstorage != b'p' && n < 127 {
        (n + 1) as f64
    } else {
        (n + 4) as f64
    }
}

pub(crate) fn compute(
    cat: &CatalogSnapshot,
    c: &Col,
    vals: &[Option<&Datum>],
    totalrows: f64,
) -> Result<Stats> {
    let mut st = match &c.compute {
        Compute::Range(t) => compute_range_stats(cat, c, *t, vals)?,
        Compute::Tsvector => compute_tsvector_stats(c, vals),
        Compute::Trivial => compute_trivial_stats(c, vals),
        Compute::Distinct(eq) => compute_distinct_stats(c, eq, vals, totalrows)?,
        Compute::Scalar(cmp) => compute_scalar_stats(c, cmp, vals, totalrows)?,
        Compute::Ext(t) => ext_stats(cat, c, *t, vals, totalrows)?,
    };
    if let Some(ae) = &c.array {
        compute_array_stats(cat, c, ae, vals, &mut st)?;
    }
    Ok(st)
}

/// The column as an extension's `typanalyze` sees it.
fn ext_column(c: &Col) -> ext::planner::AnalyzeColumn {
    ext::planner::AnalyzeColumn {
        typ: c.att.atttypid,
        typmod: c.att.atttypmod,
        collation: c.att.attcollation,
        target: c.target,
    }
}

/// An extension's `compute_stats`.
fn ext_stats(
    cat: &CatalogSnapshot,
    c: &Col,
    t: &dyn ext::planner::TypAnalyze,
    vals: &[Option<&Datum>],
    totalrows: f64,
) -> Result<Stats> {
    let sample: Vec<_> = vals.iter().map(|v| v.map(ext::host::datum)).collect();
    let cx = crate::plan::support::no_cx();
    let st = ext::host::host_result(t.compute(&cx, &ext_column(c), &sample, totalrows))?;
    let Some(st) = st else {
        return Ok(Stats::default());
    };
    let slots = (st.slots.into_iter())
        .map(|s| {
            let ty = (s.values_type != 0).then(|| {
                let ty = cat.typ(s.values_type);
                let (len, align) = ty.map_or((-1, b'i'), |t| (t.typlen, t.typalign));
                (s.values_type, len, align, s.coll)
            });
            let nums =
                (!s.numbers.is_empty()).then(|| s.numbers.iter().map(|n| *n as f32).collect());
            let vals = (!s.values.is_empty())
                .then(|| s.values.into_iter().map(ext::host::host_datum).collect());
            (s.kind, s.op, nums, vals, ty)
        })
        .collect();
    Ok(Stats {
        valid: true,
        nullfrac: st.nullfrac as f32,
        width: st.width,
        distinct: st.distinct as f32,
        slots,
    })
}

/// `compute_array_stats`: after the standard statistics, the most common
/// elements (lossy counting, each element once per array) and the
/// histogram of distinct element counts.
/// ponytail: elements are told apart by their stored value, not the
/// element type's equality (equal values stored differently count apart).
// matches src/backend/utils/adt/array_typanalyze.c compute_array_stats
fn compute_array_stats(
    cat: &CatalogSnapshot,
    c: &Col,
    ae: &ArrayElem,
    vals: &[Option<&Datum>],
    st: &mut Stats,
) -> Result<()> {
    use std::collections::HashMap;
    const ARRAY_WIDTH_THRESHOLD: usize = 0x10000;
    let mut num_mcelem = c.target as usize * 10;
    let bucket_width = num_mcelem * 1000 / 7;
    let elem_info = crate::exec::typeio::elem_info(cat, ae.typid)?;
    // element -> (frequency, delta, last_container)
    let mut tab: HashMap<Datum, (i64, i64, usize)> = HashMap::new();
    // distinct element count -> arrays
    let mut count_tab: HashMap<i64, i64> = HashMap::new();
    let (mut b_current, mut element_no) = (1i64, 0i64);
    let (mut analyzed_rows, mut null_elem_cnt) = (0usize, 0usize);
    for (array_no, v) in vals.iter().enumerate() {
        let Some(value) = *v else { continue };
        if value.as_bytes().len() > ARRAY_WIDTH_THRESHOLD {
            continue;
        }
        analyzed_rows += 1;
        let a = types::array::Array::decode(value.as_bytes(), &elem_info)?;
        let prev_element_no = element_no;
        let mut null_present = false;
        for e in &a.items {
            let Some(e) = e else {
                null_present = true;
                continue;
            };
            match tab.get_mut(e) {
                Some(it) if it.2 == array_no => continue,
                Some(it) => {
                    it.0 += 1;
                    it.2 = array_no;
                }
                None => {
                    tab.insert(e.clone(), (1, b_current - 1, array_no));
                }
            }
            element_no += 1;
            if element_no % bucket_width as i64 == 0 {
                // prune_element_hashtable
                tab.retain(|_, it| it.0 + it.1 > b_current);
                b_current += 1;
            }
        }
        if null_present {
            null_elem_cnt += 1;
        }
        *count_tab.entry(element_no - prev_element_no).or_insert(0) += 1;
    }
    if analyzed_rows == 0 {
        return Ok(());
    }
    let nn = analyzed_rows as f64;
    let cutoff_freq = 9 * element_no / bucket_width as i64;
    // (element, frequency)
    let mut sort_table: Vec<(&Datum, i64)> = (tab.iter())
        .filter(|it| it.1.0 > cutoff_freq)
        .map(|(k, it)| (k, it.0))
        .collect();
    let mut maxfreq = sort_table.iter().map(|it| it.1).max().unwrap_or(0);
    let minfreq;
    if num_mcelem < sort_table.len() {
        sort_table.sort_by_key(|it| std::cmp::Reverse(it.1));
        minfreq = sort_table[num_mcelem - 1].1;
        sort_table.truncate(num_mcelem);
    } else {
        num_mcelem = sort_table.len();
        minfreq = cutoff_freq + 1;
        if num_mcelem == 0 {
            maxfreq = minfreq;
        }
    }
    // trackitem_compare_element
    let mut err = None;
    sort_table.sort_by(|a, b| match ae.cmp.compare(a.0, b.0) {
        Ok(r) => r.cmp(&0),
        Err(e) => {
            err.get_or_insert(e);
            Ordering::Equal
        }
    });
    if let Some(e) = err {
        return Err(e);
    }
    let mut freqs: Vec<f32> = (sort_table.iter())
        .map(|it| (it.1 as f64 / nn) as f32)
        .collect();
    freqs.push((minfreq as f64 / nn) as f32);
    freqs.push((maxfreq as f64 / nn) as f32);
    freqs.push((null_elem_cnt as f64 / nn) as f32);
    let values: Vec<Datum> = sort_table.iter().map(|it| it.0.clone()).collect();
    let ty = Some((ae.typid, ae.typlen, ae.typalign, c.att.attcollation));
    st.slots.push((
        STATISTIC_KIND_MCELEM,
        ae.eqopr,
        Some(freqs),
        Some(values),
        ty,
    ));
    // the distinct element count histogram
    let mut counts: Vec<(i64, i64)> = count_tab.into_iter().collect();
    counts.sort_unstable();
    let num_hist = (c.target as usize).max(2);
    let mut hist = vec![0f32; num_hist + 1];
    hist[num_hist] = (element_no as f64 / nn) as f32;
    let delta = analyzed_rows as i64 - 1;
    let mut j = 0;
    let mut frac = counts[0].1 * (num_hist as i64 - 1);
    for h in hist.iter_mut().take(num_hist) {
        while frac <= 0 {
            j += 1;
            frac += counts[j].1 * (num_hist as i64 - 1);
        }
        *h = counts[j].0 as f32;
        frac -= delta;
    }
    st.slots
        .push((STATISTIC_KIND_DECHIST, ae.eqopr, Some(hist), None, ty));
    Ok(())
}

/// Null fraction and width of the sample: (null count, non-null count,
/// total width, too-wide values).
fn only_nulls(c: &Col) -> Stats {
    Stats {
        valid: true,
        nullfrac: 1.0,
        width: if c.att.attlen < 0 {
            0
        } else {
            c.att.attlen as i32
        },
        distinct: 0.0,
        slots: Vec::new(),
    }
}

fn width_of(c: &Col, total: f64, nonnull: usize) -> i32 {
    if c.att.attlen < 0 {
        (total / nonnull as f64) as i32
    } else {
        c.att.attlen as i32
    }
}

/// `compute_trivial_stats`.
pub(crate) fn compute_trivial_stats(c: &Col, vals: &[Option<&Datum>]) -> Stats {
    let nulls = vals.iter().filter(|v| v.is_none()).count();
    let nonnull = vals.len() - nulls;
    let total: f64 = vals.iter().flatten().map(|d| stored_width(c.att, d)).sum();
    if nonnull > 0 {
        Stats {
            valid: true,
            nullfrac: (nulls as f64 / vals.len() as f64) as f32,
            width: width_of(c, total, nonnull),
            distinct: 0.0,
            slots: Vec::new(),
        }
    } else if nulls > 0 {
        only_nulls(c)
    } else {
        Stats::default()
    }
}

/// The Haas-Stokes Duj1 estimate of the distinct values, clamped and
/// rounded, as both compute functions make it.
fn duj1(f1: i32, d: i32, samplerows: usize, null_cnt: usize, totalrows: f64, nullfrac: f32) -> f32 {
    let n = (samplerows - null_cnt) as f64;
    let big_n = totalrows * (1.0 - nullfrac as f64);
    let mut stadistinct = if big_n > 0.0 {
        (n * d as f64) / ((n - f1 as f64) + f1 as f64 * n / big_n)
    } else {
        0.0
    };
    if stadistinct < d as f64 {
        stadistinct = d as f64;
    }
    if stadistinct > big_n {
        stadistinct = big_n;
    }
    (stadistinct + 0.5).floor() as f32
}

/// `compute_distinct_stats`.
fn compute_distinct_stats(
    c: &Col,
    eq: &Support,
    vals: &[Option<&Datum>],
    totalrows: f64,
) -> Result<Stats> {
    let samplerows = vals.len();
    let (mut null_cnt, mut nonnull_cnt, mut toowide_cnt) = (0usize, 0usize, 0usize);
    let mut total_width = 0.0;
    let mut num_mcv = c.target as usize;
    let track_max = (2 * num_mcv).max(10);
    let mut track: Vec<(&Datum, i32)> = Vec::with_capacity(track_max);
    for v in vals {
        let Some(value) = *v else {
            null_cnt += 1;
            continue;
        };
        nonnull_cnt += 1;
        if c.att.attlen == -1 {
            total_width += stored_width(c.att, value);
            if value.as_bytes().len() + 4 > WIDTH_THRESHOLD {
                toowide_cnt += 1;
                continue;
            }
        }
        let mut matched = None;
        let mut firstcount1 = track.len();
        for (j, t) in track.iter().enumerate() {
            if eq.call(&[value.clone(), t.0.clone()])?.as_bool() {
                matched = Some(j);
                break;
            }
            if j < firstcount1 && t.1 == 1 {
                firstcount1 = j;
            }
        }
        if let Some(mut j) = matched {
            track[j].1 += 1;
            while j > 0 && track[j].1 > track[j - 1].1 {
                track.swap(j, j - 1);
                j -= 1;
            }
        } else if track.len() < track_max {
            track.insert(firstcount1, (value, 1));
        } else if firstcount1 < track_max {
            // the oldest singly-seen value drops off the end
            track.pop();
            track.insert(firstcount1, (value, 1));
        }
    }
    if nonnull_cnt == 0 {
        return Ok(if null_cnt > 0 {
            only_nulls(c)
        } else {
            Stats::default()
        });
    }
    let track_cnt = track.len();
    let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
    let width = width_of(c, total_width, nonnull_cnt);
    let mut nmultiple = 0;
    let mut summultiple = 0;
    while nmultiple < track_cnt && track[nmultiple].1 != 1 {
        summultiple += track[nmultiple].1;
        nmultiple += 1;
    }
    let mut distinct: f32 = if nmultiple == 0 {
        (-(1.0 - nullfrac as f64)) as f32
    } else if track_cnt < track_max && toowide_cnt == 0 && nmultiple == track_cnt {
        track_cnt as f32
    } else {
        let f1 = nonnull_cnt as i32 - summultiple;
        let d = f1 + nmultiple as i32;
        duj1(f1, d, samplerows, null_cnt, totalrows, nullfrac)
    };
    if distinct as f64 > 0.1 * totalrows {
        distinct = (-(distinct as f64 / totalrows)) as f32;
    }
    if track_cnt < track_max && toowide_cnt == 0 && distinct > 0.0 && track_cnt <= num_mcv {
        num_mcv = track_cnt;
    } else {
        num_mcv = num_mcv.min(track_cnt);
        if num_mcv > 0 {
            let counts: Vec<i32> = track[..num_mcv].iter().map(|t| t.1).collect();
            num_mcv = analyze_mcv_list(
                &counts,
                distinct as f64,
                nullfrac as f64,
                samplerows,
                totalrows,
            );
        }
    }
    let mut slots = Vec::new();
    if num_mcv > 0 {
        let freqs = track[..num_mcv]
            .iter()
            .map(|t| (t.1 as f64 / samplerows as f64) as f32)
            .collect();
        let values = track[..num_mcv].iter().map(|t| t.0.clone()).collect();
        slots.push((STATISTIC_KIND_MCV, c.eqopr, Some(freqs), Some(values), None));
    }
    Ok(Stats {
        valid: true,
        nullfrac,
        width,
        distinct,
        slots,
    })
}

/// `compute_scalar_stats`.
fn compute_scalar_stats(
    c: &Col,
    cmp: &Support,
    vals: &[Option<&Datum>],
    totalrows: f64,
) -> Result<Stats> {
    let samplerows = vals.len();
    let (mut null_cnt, mut nonnull_cnt, mut toowide_cnt) = (0usize, 0usize, 0usize);
    let mut total_width = 0.0;
    let num_bins = c.target as usize;
    let mut num_mcv = c.target as usize;
    // (value, tupno)
    let mut values: Vec<(&Datum, usize)> = Vec::with_capacity(samplerows);
    for v in vals {
        let Some(value) = *v else {
            null_cnt += 1;
            continue;
        };
        nonnull_cnt += 1;
        if c.att.attlen == -1 {
            total_width += stored_width(c.att, value);
            if value.as_bytes().len() + 4 > WIDTH_THRESHOLD {
                toowide_cnt += 1;
                continue;
            }
        }
        let n = values.len();
        values.push((value, n));
    }
    let values_cnt = values.len();
    if values_cnt == 0 {
        if nonnull_cnt > 0 {
            let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
            return Ok(Stats {
                valid: true,
                nullfrac,
                width: width_of(c, total_width, nonnull_cnt),
                distinct: (-(1.0 - nullfrac as f64)) as f32,
                slots: Vec::new(),
            });
        }
        return Ok(if null_cnt > 0 {
            only_nulls(c)
        } else {
            Stats::default()
        });
    }
    // compare_scalars: by value, then by tupno (so a stable sort)
    let err: RefCell<Option<PgError>> = RefCell::new(None);
    let order = |a: &Datum, b: &Datum| -> Ordering {
        match cmp.compare(a, b) {
            Ok(r) => r.cmp(&0),
            Err(e) => {
                err.borrow_mut().get_or_insert(e);
                Ordering::Equal
            }
        }
    };
    values.sort_by(|a, b| order(a.0, b.0));
    let last_of_group: Vec<bool> = (0..values_cnt)
        .map(|i| i + 1 == values_cnt || order(values[i].0, values[i + 1].0) != Ordering::Equal)
        .collect();
    if let Some(e) = err.into_inner() {
        return Err(e);
    }
    let mut corr_xysum = 0.0f64;
    let (mut ndistinct, mut nmultiple, mut dups_cnt) = (0usize, 0usize, 0i32);
    // (count, first)
    let mut track: Vec<(i32, usize)> = Vec::with_capacity(num_mcv);
    for i in 0..values_cnt {
        corr_xysum += i as f64 * values[i].1 as f64;
        dups_cnt += 1;
        if last_of_group[i] {
            ndistinct += 1;
            if dups_cnt > 1 {
                nmultiple += 1;
                if track.len() < num_mcv || dups_cnt > track[track.len() - 1].0 {
                    if track.len() < num_mcv {
                        track.push((0, 0));
                    }
                    let mut j = track.len() - 1;
                    while j > 0 {
                        if dups_cnt <= track[j - 1].0 {
                            break;
                        }
                        track[j] = track[j - 1];
                        j -= 1;
                    }
                    track[j] = (dups_cnt, i + 1 - dups_cnt as usize);
                }
            }
            dups_cnt = 0;
        }
    }
    let track_cnt = track.len();
    let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
    let width = width_of(c, total_width, nonnull_cnt);
    let mut distinct: f32 = if nmultiple == 0 {
        (-(1.0 - nullfrac as f64)) as f32
    } else if toowide_cnt == 0 && nmultiple == ndistinct {
        ndistinct as f32
    } else {
        let f1 = (ndistinct - nmultiple + toowide_cnt) as i32;
        let d = f1 + nmultiple as i32;
        duj1(f1, d, samplerows, null_cnt, totalrows, nullfrac)
    };
    if distinct as f64 > 0.1 * totalrows {
        distinct = (-(distinct as f64 / totalrows)) as f32;
    }
    if track_cnt == ndistinct && toowide_cnt == 0 && distinct > 0.0 && track_cnt <= num_mcv {
        num_mcv = track_cnt;
    } else {
        num_mcv = num_mcv.min(track_cnt);
        if num_mcv > 0 {
            let counts: Vec<i32> = track[..num_mcv].iter().map(|t| t.0).collect();
            num_mcv = analyze_mcv_list(
                &counts,
                distinct as f64,
                nullfrac as f64,
                samplerows,
                totalrows,
            );
        }
    }
    let mut slots = Vec::new();
    if num_mcv > 0 {
        let freqs = track[..num_mcv]
            .iter()
            .map(|t| (t.0 as f64 / samplerows as f64) as f32)
            .collect();
        let vals = track[..num_mcv]
            .iter()
            .map(|t| values[t.1].0.clone())
            .collect();
        slots.push((STATISTIC_KIND_MCV, c.eqopr, Some(freqs), Some(vals), None));
    }
    let mut num_hist = ndistinct - num_mcv;
    if num_hist > num_bins {
        num_hist = num_bins + 1;
    }
    if num_hist >= 2 {
        // the values minus the MCVs' groups
        let mut mcvs: Vec<(i32, usize)> = track[..num_mcv].to_vec();
        mcvs.sort_by_key(|t| t.1);
        let mut rest: Vec<&Datum> = Vec::with_capacity(values_cnt);
        let mut j = 0;
        let mut src = 0;
        while src < values_cnt {
            if j < mcvs.len() && src >= mcvs[j].1 {
                src = mcvs[j].1 + mcvs[j].0 as usize;
                j += 1;
                continue;
            }
            rest.push(values[src].0);
            src += 1;
        }
        let nvals = rest.len();
        let delta = (nvals - 1) / (num_hist - 1);
        let deltafrac = (nvals - 1) % (num_hist - 1);
        let (mut pos, mut posfrac) = (0, 0);
        let mut hist = Vec::with_capacity(num_hist);
        for _ in 0..num_hist {
            hist.push(rest[pos].clone());
            pos += delta;
            posfrac += deltafrac;
            if posfrac >= num_hist - 1 {
                pos += 1;
                posfrac -= num_hist - 1;
            }
        }
        slots.push((STATISTIC_KIND_HISTOGRAM, c.ltopr, None, Some(hist), None));
    }
    if values_cnt > 1 {
        let n = values_cnt as f64;
        let corr_xsum = (n - 1.0) * n / 2.0;
        let corr_x2sum = (n - 1.0) * n * (2.0 * n - 1.0) / 6.0;
        let corr =
            (n * corr_xysum - corr_xsum * corr_xsum) / (n * corr_x2sum - corr_xsum * corr_xsum);
        slots.push((
            STATISTIC_KIND_CORRELATION,
            c.ltopr,
            Some(vec![corr as f32]),
            None,
            None,
        ));
    }
    Ok(Stats {
        valid: true,
        nullfrac,
        width,
        distinct,
        slots,
    })
}

/// `analyze_mcv_list`: how many of the candidate MCVs (`counts`, most
/// common first) are worth keeping.
fn analyze_mcv_list(
    counts: &[i32],
    stadistinct: f64,
    stanullfrac: f64,
    samplerows: usize,
    totalrows: f64,
) -> usize {
    let mut num_mcv = counts.len();
    if samplerows as f64 == totalrows || totalrows <= 1.0 {
        return num_mcv;
    }
    let mut ndistinct_table = stadistinct;
    if ndistinct_table < 0.0 {
        ndistinct_table = -ndistinct_table * totalrows;
    }
    let mut sumcount: f64 = counts[..num_mcv - 1].iter().map(|&c| c as f64).sum();
    while num_mcv > 0 {
        let mut selec = (1.0 - sumcount / samplerows as f64 - stanullfrac).clamp(0.0, 1.0);
        let otherdistinct = ndistinct_table - (num_mcv - 1) as f64;
        if otherdistinct > 1.0 {
            selec /= otherdistinct;
        }
        let big_n = totalrows;
        let n = samplerows as f64;
        let k = big_n * counts[num_mcv - 1] as f64 / n;
        let variance = n * k * (big_n - k) * (big_n - n) / (big_n * big_n * (big_n - 1.0));
        let stddev = variance.sqrt();
        if counts[num_mcv - 1] as f64 > selec * samplerows as f64 + 2.0 * stddev + 0.5 {
            break;
        }
        num_mcv -= 1;
        if num_mcv == 0 {
            break;
        }
        sumcount -= counts[num_mcv - 1] as f64;
    }
    num_mcv
}

/// `build_statistic_tuple`.
pub(crate) fn statistic_tuple(c: &Col, relid: Oid, inh: bool, s: &Stats) -> Result<Tuple> {
    let a = c.att;
    let mut t = empty_statistic(relid, a.attnum, inh);
    t[crate::statsimport::STANULLFRAC] = Some(Datum::from_f32(s.nullfrac));
    t[crate::statsimport::STAWIDTH] = Some(Datum::from_i32(s.width));
    t[crate::statsimport::STADISTINCT] = Some(Datum::from_f32(s.distinct));
    for (kind, op, nums, vals, ty) in &s.slots {
        let nums = nums.as_ref().map(|n| float4_array(n));
        let (typ, len, align, coll) = match ty {
            Some((t, l, al, co)) => (*t, *l, *al, *co),
            None => (a.atttypid, a.attlen, a.attalign, a.attcollation),
        };
        let vals = vals
            .as_ref()
            .map(|v| catalog::make_array(typ, 1, v, len, align));
        set_slot(&mut t, *kind, *op, coll, nums, vals)?;
    }
    Ok(t)
}

/// `compute_range_stats` (also for multiranges: the smallest range that
/// covers each one).
// matches src/backend/utils/adt/rangetypes_typanalyze.c compute_range_stats
fn compute_range_stats(
    cat: &CatalogSnapshot,
    c: &Col,
    typ: Oid,
    vals: &[Option<&Datum>],
) -> Result<Stats> {
    use types::range::{self as rg, Bound, Range};
    let multi = cat.typ(typ).is_some_and(|t| t.typtype == b'm');
    let rngtyp = if multi {
        cat.get_multirange_range(typ)
    } else {
        typ
    };
    let rc = crate::exec::rangefuncs::range_cx(cat, rngtyp)?;
    let info = rc.info();
    let subdiff = match cat.range(rngtyp).map(|r| r.rngsubdiff) {
        Some(f) if f != 0 => Some(cat.builtin(f).ok_or_else(|| {
            errors::error!(
                errors::sqlstate::FEATURE_NOT_SUPPORTED,
                "subtype_diff function is not built in"
            )
        })?),
        _ => None,
    };
    let samplerows = vals.len();
    let (mut null_cnt, mut non_null_cnt, mut empty_cnt) = (0usize, 0usize, 0usize);
    let mut total_width = 0.0;
    let (mut lowers, mut uppers, mut lengths): (Vec<Bound>, Vec<Bound>, Vec<f64>) =
        (vec![], vec![], vec![]);
    for v in vals {
        let Some(value) = *v else {
            null_cnt += 1;
            continue;
        };
        total_width += stored_width(c.att, value);
        let r: Option<Range> = if multi {
            let m = types::multirange::decode(value.as_bytes(), &info)?;
            match (m.first(), m.last()) {
                (Some(f), Some(l)) => Some(Range {
                    empty: false,
                    lower: f.lower.clone(),
                    upper: l.upper.clone(),
                }),
                _ => None,
            }
        } else {
            Some(Range::decode(value.as_bytes(), &info)?).filter(|r| !r.empty)
        };
        match r {
            Some(r) => {
                let length = if r.lower.infinite || r.upper.infinite {
                    f64::INFINITY
                } else if let Some(f) = subdiff {
                    f(&[r.upper.val.clone(), r.lower.val.clone()])?.as_f64()
                } else {
                    1.0
                };
                lowers.push(r.lower);
                uppers.push(r.upper);
                lengths.push(length);
            }
            None => empty_cnt += 1,
        }
        non_null_cnt += 1;
    }
    if non_null_cnt == 0 {
        return Ok(if null_cnt > 0 {
            Stats {
                valid: true,
                nullfrac: 1.0,
                ..Stats::default()
            }
        } else {
            Stats::default()
        });
    }
    let non_empty = lowers.len();
    let num_bins = c.target as usize;
    let mut slots: Vec<Slot> = Vec::new();
    // the num_hist evenly spaced positions of 0..nvals
    let spaced = |nvals: usize| -> Vec<usize> {
        let num_hist = nvals.min(num_bins + 1);
        let delta = (nvals - 1) / (num_hist - 1);
        let deltafrac = (nvals - 1) % (num_hist - 1);
        let (mut pos, mut posfrac) = (0, 0);
        (0..num_hist)
            .map(|_| {
                let p = pos;
                pos += delta;
                posfrac += deltafrac;
                if posfrac >= num_hist - 1 {
                    pos += 1;
                    posfrac -= num_hist - 1;
                }
                p
            })
            .collect()
    };
    let err: RefCell<Option<PgError>> = RefCell::new(None);
    let order = |a: &Bound, b: &Bound| -> Ordering {
        match rg::cmp_bounds(&info, a, b) {
            Ok(r) => r.cmp(&0),
            Err(e) => {
                err.borrow_mut().get_or_insert(e);
                Ordering::Equal
            }
        }
    };
    let length_hist = if non_empty >= 2 {
        lowers.sort_by(|a, b| order(a, b));
        uppers.sort_by(|a, b| order(a, b));
        if let Some(e) = err.into_inner() {
            return Err(e);
        }
        let hist = spaced(non_empty)
            .into_iter()
            .map(|p| {
                Ok(
                    rg::serialize(&info, lowers[p].clone(), uppers[p].clone(), false)?
                        .encode(&info),
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let rt = cat.typ(rngtyp).unwrap();
        slots.push((
            STATISTIC_KIND_BOUNDS_HISTOGRAM,
            0,
            None,
            Some(hist),
            Some((rngtyp, rt.typlen, rt.typalign, 0)),
        ));
        lengths.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
        spaced(non_empty)
            .into_iter()
            .map(|p| Datum::from_f64(lengths[p]))
            .collect()
    } else {
        Vec::new()
    };
    slots.push((
        STATISTIC_KIND_RANGE_LENGTH_HISTOGRAM,
        FLOAT8_LT_OPR,
        Some(vec![(empty_cnt as f64 / non_null_cnt as f64) as f32]),
        Some(length_hist),
        Some((FLOAT8OID, 8, b'd', 0)),
    ));
    let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
    Ok(Stats {
        valid: true,
        nullfrac,
        width: (total_width / non_null_cnt as f64) as i32,
        distinct: (-(1.0 - nullfrac as f64)) as f32,
        slots,
    })
}

/// `compute_tsvector_stats`: Lossy Counting of the lexemes.
// matches src/backend/tsearch/ts_typanalyze.c compute_tsvector_stats
fn compute_tsvector_stats(c: &Col, vals: &[Option<&Datum>]) -> Stats {
    use std::collections::HashMap;
    let samplerows = vals.len();
    let mut null_cnt = 0usize;
    let mut total_width = 0.0;
    let mut num_mcelem = c.target as usize * 10;
    let bucket_width = (num_mcelem + 10) * 1000 / 7;
    // lexeme -> (frequency, delta)
    let mut tab: HashMap<Vec<u8>, (i32, i32)> = HashMap::new();
    let (mut b_current, mut lexeme_no) = (1i32, 0usize);
    for v in vals {
        let Some(value) = *v else {
            null_cnt += 1;
            continue;
        };
        total_width += stored_width(c.att, value);
        let vec = types::tsearch::tsvector::TsVectorRef::new(value.as_bytes());
        for j in 0..vec.size() {
            tab.entry(vec.lexeme(j).to_vec())
                .and_modify(|e| e.0 += 1)
                .or_insert((1, b_current - 1));
            lexeme_no += 1;
            if lexeme_no % bucket_width == 0 {
                tab.retain(|_, e| e.0 + e.1 > b_current);
                b_current += 1;
            }
        }
    }
    if null_cnt >= samplerows {
        return if null_cnt > 0 {
            Stats {
                valid: true,
                nullfrac: 1.0,
                ..Stats::default()
            }
        } else {
            Stats::default()
        };
    }
    let nonnull_cnt = samplerows - null_cnt;
    let nullfrac = (null_cnt as f64 / samplerows as f64) as f32;
    let cutoff_freq = (9 * lexeme_no / bucket_width) as i32;
    let mut sort_table: Vec<(&Vec<u8>, i32)> = tab
        .iter()
        .filter(|(_, e)| e.0 > cutoff_freq)
        .map(|(k, e)| (k, e.0))
        .collect();
    let mut maxfreq = sort_table.iter().map(|t| t.1).max().unwrap_or(0);
    let track_len = sort_table.len();
    let minfreq;
    if num_mcelem < track_len {
        sort_table.sort_by_key(|t| std::cmp::Reverse(t.1));
        minfreq = sort_table[num_mcelem - 1].1;
        sort_table.truncate(num_mcelem);
    } else {
        num_mcelem = track_len;
        minfreq = cutoff_freq + 1;
        if track_len == 0 {
            maxfreq = minfreq;
        }
    }
    // by length, then bytes
    sort_table.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(b.0)));
    let nn = nonnull_cnt as f64;
    let mut freqs: Vec<f32> = sort_table
        .iter()
        .map(|t| (t.1 as f64 / nn) as f32)
        .collect();
    freqs.push((minfreq as f64 / nn) as f32);
    freqs.push((maxfreq as f64 / nn) as f32);
    let values: Vec<Datum> = sort_table
        .iter()
        .map(|t| Datum::from_bytes(t.0.clone()))
        .collect();
    debug_assert_eq!(values.len(), num_mcelem);
    Stats {
        valid: true,
        nullfrac,
        width: (total_width / nn) as i32,
        distinct: (-(1.0 - nullfrac as f64)) as f32,
        slots: vec![(
            STATISTIC_KIND_MCELEM,
            TEXT_EQ_OPR,
            Some(freqs),
            Some(values),
            Some((25, -1, b'i', 100)),
        )],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Small tables are read whole; big ones give `n` distinct blocks in
    /// order, and the reservoir replaces about n ln(N/n) rows.
    #[test]
    fn samplers() {
        let mut p = Prng::seed(1);
        assert_eq!(sample_blocks(5, 10, &mut p), vec![0, 1, 2, 3, 4]);
        let b = sample_blocks(1000, 30, &mut p);
        assert_eq!(b.len(), 30);
        assert!(b.windows(2).all(|w| w[0] < w[1]) && b[29] < 1000);
        let (n, total) = (100, 100_000.0);
        let mut rs = Reservoir::new(n);
        let (mut t, mut picked) = (n as f64, 0);
        while t < total {
            t += rs.next_s(t, n) + 1.0;
            picked += 1;
        }
        // expected 100 * ln(1000) ~ 690
        assert!((500..900).contains(&picked), "{picked}");
    }
}
