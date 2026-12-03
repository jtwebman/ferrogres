//! The minmax-multi opclass's range buffer (matches
//! src/backend/access/brin/brin_minmax_multi.c): adding values, merging
//! the closest ranges when the buffer is full, compacting to the target
//! size on serialization, and union. The opclass's operators come in
//! through [`Ops`]; the serialized form is `types::brin`.

use errors::{PgError, Result};
use std::cell::RefCell;
use types::Datum;
use types::brin::Ranges;

const BUFFER_FACTOR: usize = 10;
const BUFFER_MIN: usize = 256;
const BUFFER_MAX: usize = 8192;
const LOAD_FACTOR: f64 = 0.5;

/// The column type's `<`, `=`, `>` and the distance support function.
pub(crate) trait Ops {
    fn lt(&self, a: &Datum, b: &Datum) -> Result<bool>;
    fn gt(&self, a: &Datum, b: &Datum) -> Result<bool>;
    fn eq(&self, a: &Datum, b: &Datum) -> Result<bool>;
    fn dist(&self, a: &Datum, b: &Datum) -> Result<f64>;
}

#[derive(Clone)]
struct Expanded {
    min: Datum,
    max: Datum,
    collapsed: bool,
}

/// `compare_values`.
fn cmp_values(o: &dyn Ops, a: &Datum, b: &Datum) -> Result<i32> {
    Ok(if o.lt(a, b)? {
        -1
    } else if o.lt(b, a)? {
        1
    } else {
        0
    })
}

/// `compare_expanded_ranges`.
fn cmp_expanded(o: &dyn Ops, a: &Expanded, b: &Expanded) -> Result<i32> {
    let r = cmp_values(o, &a.min, &b.min)?;
    if r != 0 {
        return Ok(r);
    }
    cmp_values(o, &a.max, &b.max)
}

/// `qsort_arg` with a fallible comparator: the first error wins.
fn sort_by<T>(v: &mut [T], mut cmp: impl FnMut(&T, &T) -> Result<i32>) -> Result<()> {
    let err: RefCell<Option<PgError>> = RefCell::new(None);
    types::tsearch::pg_qsort(v, &mut |a, b| match cmp(a, b) {
        Ok(r) => r,
        Err(e) => {
            err.borrow_mut().get_or_insert(e);
            0
        }
    });
    match err.into_inner() {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// `minmax_multi_init` for a new range of a column with `target` values.
pub(crate) fn new_ranges(target: usize, pages_per_range: u32) -> Ranges {
    let maxvalues = (target * BUFFER_FACTOR)
        .min(types::brin::MAX_HEAP_TUPLES_PER_PAGE as usize * pages_per_range as usize)
        .max(target)
        .max(BUFFER_MIN)
        .min(BUFFER_MAX);
    Ranges {
        nranges: 0,
        nsorted: 0,
        nvalues: 0,
        maxvalues,
        target_maxvalues: target,
        values: Vec::new(),
    }
}

/// The buffer size `brin_minmax_multi_add_value` gives a range read back
/// from a tuple stored with `stored_max` values.
pub(crate) fn buffer_size(stored_max: usize, pages_per_range: u32) -> usize {
    (stored_max * BUFFER_FACTOR)
        .min(types::brin::MAX_HEAP_TUPLES_PER_PAGE as usize * pages_per_range as usize)
        .max(stored_max)
        .max(BUFFER_MIN)
        .min(BUFFER_MAX)
}

/// `range_deduplicate_values`.
fn deduplicate(o: &dyn Ops, r: &mut Ranges) -> Result<()> {
    if r.nsorted == r.nvalues {
        return Ok(());
    }
    let start = 2 * r.nranges;
    sort_by(&mut r.values[start..], |a, b| cmp_values(o, a, b))?;
    let mut out: Vec<Datum> = Vec::with_capacity(r.nvalues);
    for i in 0..r.nvalues {
        if i > 0 && cmp_values(o, &r.values[start + i - 1], &r.values[start + i])? == 0 {
            continue;
        }
        out.push(r.values[start + i].clone());
    }
    r.values.truncate(start);
    r.nvalues = out.len();
    r.nsorted = out.len();
    r.values.extend(out);
    Ok(())
}

/// `has_matching_range`.
fn has_matching_range(o: &dyn Ops, r: &Ranges, v: &Datum) -> Result<bool> {
    if r.nranges == 0 {
        return Ok(false);
    }
    if o.lt(v, &r.values[0])? || o.gt(v, &r.values[2 * r.nranges - 1])? {
        return Ok(false);
    }
    let (mut start, mut end) = (0i64, r.nranges as i64 - 1);
    loop {
        let mid = (start + end) / 2;
        if start > end {
            return Ok(false);
        }
        let (min, max) = (&r.values[2 * mid as usize], &r.values[2 * mid as usize + 1]);
        if o.lt(v, min)? {
            end = mid - 1;
            continue;
        }
        if o.gt(v, max)? {
            start = mid + 1;
            continue;
        }
        return Ok(true);
    }
}

/// `range_contains_value`.
fn contains(o: &dyn Ops, r: &Ranges, v: &Datum, full: bool) -> Result<bool> {
    if has_matching_range(o, r, v)? {
        return Ok(true);
    }
    let base = 2 * r.nranges;
    if r.nsorted >= 16 {
        let (mut lo, mut hi) = (0usize, r.nsorted);
        while lo < hi {
            let mid = (lo + hi) / 2;
            match cmp_values(o, v, &r.values[base + mid])? {
                0 => return Ok(true),
                x if x < 0 => hi = mid,
                _ => lo = mid + 1,
            }
        }
    } else {
        for x in &r.values[base..base + r.nsorted] {
            if o.eq(v, x)? {
                return Ok(true);
            }
        }
    }
    if !full {
        return Ok(false);
    }
    for x in &r.values[base + r.nsorted..base + r.nvalues] {
        if o.eq(v, x)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `fill_expanded_ranges`.
fn fill_expanded(r: &Ranges) -> Vec<Expanded> {
    let mut e = Vec::with_capacity(r.nranges + r.nvalues);
    for i in 0..r.nranges {
        e.push(Expanded {
            min: r.values[2 * i].clone(),
            max: r.values[2 * i + 1].clone(),
            collapsed: false,
        });
    }
    for i in 0..r.nvalues {
        let v = r.values[2 * r.nranges + i].clone();
        e.push(Expanded {
            min: v.clone(),
            max: v,
            collapsed: true,
        });
    }
    e
}

/// `sort_expanded_ranges`: sort and drop duplicates.
fn sort_expanded(o: &dyn Ops, e: &mut Vec<Expanded>) -> Result<()> {
    sort_by(e, |a, b| cmp_expanded(o, a, b))?;
    let mut out: Vec<Expanded> = Vec::with_capacity(e.len());
    for i in 0..e.len() {
        if i > 0 && cmp_expanded(o, &e[i - 1], &e[i])? == 0 {
            continue;
        }
        out.push(e[i].clone());
    }
    *e = out;
    Ok(())
}

/// `merge_overlapping_ranges`.
fn merge_overlapping(o: &dyn Ops, e: &mut Vec<Expanded>) -> Result<()> {
    let mut idx = 0;
    while idx + 1 < e.len() {
        if o.lt(&e[idx].max, &e[idx + 1].min)? {
            idx += 1;
            continue;
        }
        if o.lt(&e[idx].max, &e[idx + 1].max)? {
            e[idx].max = e[idx + 1].max.clone();
        }
        e[idx].collapsed = false;
        e.remove(idx + 1);
    }
    Ok(())
}

/// `build_distances`: gap indexes, largest gap first.
fn build_distances(o: &dyn Ops, e: &[Expanded]) -> Result<Vec<(usize, f64)>> {
    let mut d = Vec::new();
    for i in 0..e.len().saturating_sub(1) {
        d.push((i, o.dist(&e[i].max, &e[i + 1].min)?));
    }
    types::tsearch::pg_qsort(&mut d, &mut |a, b| {
        if a.1 < b.1 {
            1
        } else if a.1 > b.1 {
            -1
        } else {
            0
        }
    });
    Ok(d)
}

/// `build_expanded_ranges`.
fn build_expanded(o: &dyn Ops, r: &Ranges) -> Result<Vec<Expanded>> {
    let mut e = fill_expanded(r);
    sort_expanded(o, &mut e)?;
    Ok(e)
}

/// `reduce_expanded_ranges`: keep the `max_values / 2 - 1` widest gaps.
fn reduce_expanded(
    o: &dyn Ops,
    e: &mut Vec<Expanded>,
    distances: &[(usize, f64)],
    max_values: usize,
) -> Result<()> {
    let ndistances = e.len() as i64 - 1;
    let keep = (max_values / 2) as i64 - 1;
    if keep >= ndistances {
        return Ok(());
    }
    let mut values = vec![e[0].min.clone(), e[e.len() - 1].max.clone()];
    for d in &distances[..keep as usize] {
        values.push(e[d.0].max.clone());
        values.push(e[d.0 + 1].min.clone());
    }
    sort_by(&mut values, |a, b| cmp_values(o, a, b))?;
    let mut out = Vec::new();
    for i in 0..values.len() / 2 {
        out.push(Expanded {
            min: values[2 * i].clone(),
            max: values[2 * i + 1].clone(),
            collapsed: cmp_values(o, &values[2 * i], &values[2 * i + 1])? == 0,
        });
    }
    *e = out;
    Ok(())
}

/// `store_expanded_ranges`.
fn store_expanded(r: &mut Ranges, e: &[Expanded]) {
    r.values.clear();
    r.nranges = 0;
    for x in e.iter().filter(|x| !x.collapsed) {
        r.values.push(x.min.clone());
        r.values.push(x.max.clone());
        r.nranges += 1;
    }
    r.nvalues = 0;
    for x in e.iter().filter(|x| x.collapsed) {
        r.values.push(x.min.clone());
        r.nvalues += 1;
    }
    r.nsorted = r.nvalues;
}

/// `ensure_free_space_in_buffer`: whether the buffer changed.
fn ensure_free_space(o: &dyn Ops, r: &mut Ranges) -> Result<bool> {
    if 2 * r.nranges + r.nvalues < r.maxvalues {
        return Ok(false);
    }
    deduplicate(o, r)?;
    let half = (r.maxvalues as f64 * LOAD_FACTOR) as usize;
    if (2 * r.nranges + r.nvalues) as f64 <= r.maxvalues as f64 * LOAD_FACTOR {
        return Ok(true);
    }
    let mut e = build_expanded(o, r)?;
    let d = build_distances(o, &e)?;
    reduce_expanded(o, &mut e, &d, half)?;
    store_expanded(r, &e);
    Ok(true)
}

/// `range_add_value`: whether the summary changed.
pub(crate) fn add_value(o: &dyn Ops, r: &mut Ranges, v: &Datum) -> Result<bool> {
    let modified = ensure_free_space(o, r)?;
    if contains(o, r, v, false)? {
        return Ok(modified);
    }
    r.values.push(v.clone());
    r.nvalues += 1;
    if r.nvalues == 1 {
        r.nsorted = 1;
    }
    Ok(true)
}

/// `compactify_ranges`.
fn compactify(o: &dyn Ops, r: &mut Ranges, max_values: usize) -> Result<()> {
    if 2 * r.nranges + r.nvalues <= max_values && r.nsorted == r.nvalues {
        return Ok(());
    }
    let mut e = build_expanded(o, r)?;
    let d = build_distances(o, &e)?;
    reduce_expanded(o, &mut e, &d, max_values)?;
    store_expanded(r, &e);
    Ok(())
}

/// `brin_minmax_multi_serialize` + `brin_range_serialize`: the tuple's
/// stored value.
pub(crate) fn serialize(
    o: &dyn Ops,
    r: &mut Ranges,
    typid: u32,
    typlen: i16,
    byval: bool,
) -> Result<Datum> {
    compactify(o, r, r.target_maxvalues)?;
    deduplicate(o, r)?;
    Ok(Datum::from_bytes(types::brin::range_serialize(
        r, typid, typlen, byval,
    )))
}

/// `brin_minmax_multi_consistent`: some range or point satisfies all
/// `keys` (strategy, subtype, argument).
pub(crate) fn consistent(
    ranges: &Ranges,
    keys: &[(i16, u32, &Datum)],
    op: &mut dyn FnMut(i16, u32, &Datum, &Datum) -> Result<bool>,
) -> Result<bool> {
    const LT: i16 = 1;
    const LE: i16 = 2;
    const EQ: i16 = 3;
    const GE: i16 = 4;
    const GT: i16 = 5;
    for i in 0..ranges.nranges {
        let (min, max) = (&ranges.values[2 * i], &ranges.values[2 * i + 1]);
        let mut matching = true;
        for &(s, sub, q) in keys {
            let m = match s {
                LT | LE => op(s, sub, min, q)?,
                EQ => !op(GT, sub, min, q)? && !op(LT, sub, max, q)?,
                GE | GT => op(s, sub, max, q)?,
                _ => return Err(invalid_strategy(s)),
            };
            matching &= m;
            if !matching {
                break;
            }
        }
        if matching {
            return Ok(true);
        }
    }
    for i in 0..ranges.nvalues {
        let val = &ranges.values[2 * ranges.nranges + i];
        let mut matching = true;
        for &(s, sub, q) in keys {
            if !matches!(s, LT | LE | EQ | GE | GT) {
                return Err(invalid_strategy(s));
            }
            matching &= op(s, sub, val, q)?;
            if !matching {
                break;
            }
        }
        if matching {
            return Ok(true);
        }
    }
    Ok(false)
}

fn invalid_strategy(s: i16) -> PgError {
    errors::error!(
        errors::sqlstate::INTERNAL_ERROR,
        "invalid strategy number %d",
        s as i32
    )
}

/// `brin_minmax_multi_union`: fold `b` into `a` (both deserialized).
pub(crate) fn union(o: &dyn Ops, a: &mut Ranges, b: &Ranges) -> Result<()> {
    let mut e = fill_expanded(a);
    e.extend(fill_expanded(b));
    sort_expanded(o, &mut e)?;
    merge_overlapping(o, &mut e)?;
    let d = build_distances(o, &e)?;
    reduce_expanded(o, &mut e, &d, a.maxvalues)?;
    store_expanded(a, &e);
    Ok(())
}
