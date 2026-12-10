//! GiST operator class support functions (consistent, union, compress,
//! penalty, picksplit, same, distance, fetch, sortsupport) of the
//! built-in opclasses: box/point/polygon/circle (src/backend/access/gist/
//! gistproc.c), range/multirange (utils/adt/rangetypes_gist.c), inet
//! (network_gist.c), tsvector/tsquery (tsgistidx.c, tsquery_gist.c). Their
//! C signatures pass `GISTENTRY`/`GIST_SPLITVEC` pointers, so they are a
//! trait here; `storage::gist` calls them.
//!
//! Keys are the stored (compressed) values. `leaf` is `GIST_LEAF(entry)`:
//! whether the key comes from a leaf page.

use crate::geo::{Circle, GeoBox, Point, Polygon, fp_eq, fp_ge, fp_gt, fp_le, fp_lt};
use crate::range::{self as rg, Bound, Canonical, Range, RangeInfo};
use crate::{Builtin, Datum, Oid, Result, float8_cmp, float8mi, float8pl};
use errors::{error, sqlstate};
use std::cmp::Ordering;

/// What picksplit returns (`GIST_SPLITVEC`): 1-based entry numbers for
/// each side and the union keys.
#[derive(Clone, Debug)]
pub struct Split {
    pub left: Vec<u16>,
    pub right: Vec<u16>,
    pub ldatum: Datum,
    pub rdatum: Datum,
}

/// An opclass's GiST support functions.
pub trait GistOpclass: Send + Sync {
    /// Has a compress proc (support 3): `gistcanreturn` needs to know.
    fn has_compress(&self) -> bool {
        false
    }
    /// compress: the key to store for value `v` (`leaf`: `leafkey`).
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        let _ = leaf;
        Ok(v.clone())
    }
    /// decompress (support 4).
    fn decompress(&self, k: &Datum) -> Result<Datum> {
        Ok(k.clone())
    }
    /// union (support 2) of at least two keys.
    fn union(&self, keys: &[&Datum]) -> Result<Datum>;
    /// penalty (support 5) of adding `add` under `orig`.
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32>;
    /// picksplit (support 6) of `keys` (entry `i + 1` is `keys[i]`).
    fn picksplit(&self, keys: &[Datum]) -> Result<Split>;
    /// same (support 7).
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool>;
    /// consistent (support 1): (may match, recheck).
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)>;
    fn has_distance(&self) -> bool {
        false
    }
    /// distance (support 8): (distance, recheck).
    fn distance(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        subtype: Oid,
        leaf: bool,
    ) -> Result<(f64, bool)> {
        let _ = (key, query, subtype, leaf);
        Err(bad_strategy(strategy))
    }
    fn has_fetch(&self) -> bool {
        false
    }
    /// fetch (support 9): the original value of a leaf key.
    fn fetch(&self, key: &Datum) -> Result<Datum> {
        Ok(key.clone())
    }
    /// Has a sortsupport proc (support 11): CREATE INDEX sorts.
    fn has_sortsupport(&self) -> bool {
        false
    }
    /// The sortsupport comparator (with abbreviation: what decides first).
    fn sort_cmp(&self, a: &Datum, b: &Datum) -> Result<Ordering> {
        let _ = (a, b);
        Ok(Ordering::Equal)
    }
}

fn bad_strategy(s: u16) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized strategy number: %d", s as i32
    )
}

/// The opclass whose consistent proc is `prosrc`, for the geometric
/// opclasses (ranges need [`RangeOps`]).
pub fn opclass(prosrc: &str) -> Option<Box<dyn GistOpclass>> {
    Some(match prosrc {
        "gist_box_consistent" => Box::new(BoxOps),
        "gist_point_consistent" => Box::new(PointOps),
        "gist_poly_consistent" => Box::new(PolyOps),
        "gist_circle_consistent" => Box::new(CircleOps),
        "inet_gist_consistent" => Box::new(InetOps),
        "gtsvector_consistent" | "gtsvector_consistent_oldsig" => Box::new(TsvectorOps {
            siglen: SIGLEN_DEFAULT,
            enc: "UTF8",
        }),
        "gtsquery_consistent" | "gtsquery_consistent_oldsig" => Box::new(TsqueryOps),
        _ => return None,
    })
}

// --- strategy numbers (access/stratnum.h) ---

pub const RT_LEFT: u16 = 1;
pub const RT_OVERLEFT: u16 = 2;
pub const RT_OVERLAP: u16 = 3;
pub const RT_OVERRIGHT: u16 = 4;
pub const RT_RIGHT: u16 = 5;
pub const RT_SAME: u16 = 6;
pub const RT_CONTAINS: u16 = 7;
pub const RT_CONTAINED_BY: u16 = 8;
pub const RT_OVERBELOW: u16 = 9;
pub const RT_BELOW: u16 = 10;
pub const RT_ABOVE: u16 = 11;
pub const RT_OVERABOVE: u16 = 12;
pub const RT_CONTAINS_ELEM: u16 = 16;
pub const RT_EQUAL: u16 = 18;
const RT_OLD_BELOW: u16 = 29;
const RT_OLD_ABOVE: u16 = 30;

// --- boxes (gistproc.c) ---

fn f8_lt(a: f64, b: f64) -> bool {
    float8_cmp(a, b) == Ordering::Less
}
fn f8_gt(a: f64, b: f64) -> bool {
    float8_cmp(a, b) == Ordering::Greater
}
fn f8_le(a: f64, b: f64) -> bool {
    float8_cmp(a, b) != Ordering::Greater
}
fn f8_ge(a: f64, b: f64) -> bool {
    float8_cmp(a, b) != Ordering::Less
}
fn f8_eq(a: f64, b: f64) -> bool {
    float8_cmp(a, b) == Ordering::Equal
}
fn f8_max(a: f64, b: f64) -> f64 {
    if f8_gt(a, b) { a } else { b }
}
fn f8_min(a: f64, b: f64) -> f64 {
    if f8_lt(a, b) { a } else { b }
}

fn gbox(d: &Datum) -> GeoBox {
    GeoBox::from_bytes(d.as_bytes())
}

/// `rt_box_union`.
fn rt_box_union(a: &GeoBox, b: &GeoBox) -> GeoBox {
    GeoBox {
        high: Point {
            x: f8_max(a.high.x, b.high.x),
            y: f8_max(a.high.y, b.high.y),
        },
        low: Point {
            x: f8_min(a.low.x, b.low.x),
            y: f8_min(a.low.y, b.low.y),
        },
    }
}

/// `size_box`.
fn size_box(b: &GeoBox) -> Result<f64> {
    if f8_le(b.high.x, b.low.x) || f8_le(b.high.y, b.low.y) {
        return Ok(0.0);
    }
    if b.high.x.is_nan() || b.high.y.is_nan() {
        return Ok(f64::INFINITY);
    }
    crate::float8mul(float8mi(b.high.x, b.low.x)?, float8mi(b.high.y, b.low.y)?)
}

/// `box_penalty`.
fn box_penalty(orig: &GeoBox, new: &GeoBox) -> Result<f64> {
    float8mi(size_box(&rt_box_union(orig, new))?, size_box(orig)?)
}

/// `adjustBox`.
fn adjust_box(b: &mut GeoBox, add: &GeoBox) {
    if f8_lt(b.high.x, add.high.x) {
        b.high.x = add.high.x;
    }
    if f8_gt(b.low.x, add.low.x) {
        b.low.x = add.low.x;
    }
    if f8_lt(b.high.y, add.high.y) {
        b.high.y = add.high.y;
    }
    if f8_gt(b.low.y, add.low.y) {
        b.low.y = add.low.y;
    }
}

/// `gist_box_union`.
fn box_union(keys: &[&Datum]) -> Datum {
    let mut u = gbox(keys[0]);
    for k in &keys[1..] {
        adjust_box(&mut u, &gbox(k));
    }
    u.datum()
}

/// `gist_box_same`.
fn box_same(a: &Datum, b: &Datum) -> bool {
    let (a, b) = (gbox(a), gbox(b));
    f8_eq(a.low.x, b.low.x)
        && f8_eq(a.low.y, b.low.y)
        && f8_eq(a.high.x, b.high.x)
        && f8_eq(a.high.y, b.high.y)
}

/// `fallbackSplit`.
fn box_fallback_split(boxes: &[GeoBox]) -> Split {
    let maxoff = boxes.len() as u16;
    let mut s = Split {
        left: Vec::new(),
        right: Vec::new(),
        ldatum: Datum::ByVal(0),
        rdatum: Datum::ByVal(0),
    };
    let (mut ul, mut ur): (Option<GeoBox>, Option<GeoBox>) = (None, None);
    for i in 1..=maxoff {
        let cur = &boxes[i as usize - 1];
        let (v, u) = if i <= maxoff / 2 {
            (&mut s.left, &mut ul)
        } else {
            (&mut s.right, &mut ur)
        };
        v.push(i);
        match u {
            None => *u = Some(*cur),
            Some(b) => adjust_box(b, cur),
        }
    }
    s.ldatum = ul.map_or(Datum::ByVal(0), |b| b.datum());
    s.rdatum = ur.map_or(Datum::ByVal(0), |b| b.datum());
    s
}

const LIMIT_RATIO: f64 = 0.3;

/// `ConsiderSplitContext` of the box picksplit.
struct BoxSplitCx {
    entries: i32,
    bbox: GeoBox,
    first: bool,
    left_upper: f64,
    right_lower: f64,
    ratio: f32,
    overlap: f32,
    dim: i32,
    range: f64,
}

fn non_negative(v: f32) -> f32 {
    if v >= 0.0 { v } else { 0.0 }
}

/// `g_box_consider_split`.
fn box_consider_split(
    cx: &mut BoxSplitCx,
    dim: i32,
    right_lower: f64,
    min_left: i32,
    left_upper: f64,
    max_left: i32,
) -> Result<()> {
    let left = if min_left >= (cx.entries + 1) / 2 {
        min_left
    } else if max_left <= cx.entries / 2 {
        max_left
    } else {
        cx.entries / 2
    };
    let right = cx.entries - left;
    let ratio = crate::float4div(left.min(right) as f32, cx.entries as f32)?;
    if ratio as f64 > LIMIT_RATIO {
        let range = if dim == 0 {
            float8mi(cx.bbox.high.x, cx.bbox.low.x)?
        } else {
            float8mi(cx.bbox.high.y, cx.bbox.low.y)?
        };
        let overlap = crate::float8div(float8mi(left_upper, right_lower)?, range)? as f32;
        let select = if cx.first {
            true
        } else if cx.dim == dim {
            overlap < cx.overlap || (overlap == cx.overlap && ratio > cx.ratio)
        } else {
            non_negative(overlap) < non_negative(cx.overlap)
                || (range > cx.range && non_negative(overlap) <= non_negative(cx.overlap))
        };
        if select {
            cx.first = false;
            cx.ratio = ratio;
            cx.range = range;
            cx.overlap = overlap;
            cx.right_lower = right_lower;
            cx.left_upper = left_upper;
            cx.dim = dim;
        }
    }
    Ok(())
}

fn qsort<T>(v: &mut [T], mut cmp: impl FnMut(&T, &T) -> i32) {
    crate::tsearch::pg_qsort(v, &mut cmp);
}

fn ord_i32(o: Ordering) -> i32 {
    o as i32
}

/// `gist_box_picksplit`: Korotkov's double sorting split.
fn box_picksplit(keys: &[Datum]) -> Result<Split> {
    let boxes: Vec<GeoBox> = keys.iter().map(gbox).collect();
    let n = boxes.len();
    let mut bbox = boxes[0];
    for b in &boxes[1..] {
        adjust_box(&mut bbox, b);
    }
    let mut cx = BoxSplitCx {
        entries: n as i32,
        bbox,
        first: true,
        left_upper: 0.0,
        right_lower: 0.0,
        ratio: 0.0,
        overlap: 0.0,
        dim: 0,
        range: 0.0,
    };
    for dim in 0..2 {
        let mut lower: Vec<(f64, f64)> = boxes
            .iter()
            .map(|b| {
                if dim == 0 {
                    (b.low.x, b.high.x)
                } else {
                    (b.low.y, b.high.y)
                }
            })
            .collect();
        let mut upper = lower.clone();
        qsort(&mut lower, |a, b| ord_i32(float8_cmp(a.0, b.0)));
        qsort(&mut upper, |a, b| ord_i32(float8_cmp(a.1, b.1)));
        let nentries = n as i32;
        let (mut i1, mut i2) = (0i32, 0i32);
        let mut right_lower = lower[0].0;
        let mut left_upper = upper[0].0;
        loop {
            while i1 < nentries && f8_eq(right_lower, lower[i1 as usize].0) {
                if f8_lt(left_upper, lower[i1 as usize].1) {
                    left_upper = lower[i1 as usize].1;
                }
                i1 += 1;
            }
            if i1 >= nentries {
                break;
            }
            right_lower = lower[i1 as usize].0;
            while i2 < nentries && f8_le(upper[i2 as usize].1, left_upper) {
                i2 += 1;
            }
            box_consider_split(&mut cx, dim, right_lower, i1, left_upper, i2)?;
        }
        i1 = nentries - 1;
        i2 = nentries - 1;
        right_lower = lower[i1 as usize].1;
        left_upper = upper[i2 as usize].1;
        loop {
            while i2 >= 0 && f8_eq(left_upper, upper[i2 as usize].1) {
                if f8_gt(right_lower, upper[i2 as usize].0) {
                    right_lower = upper[i2 as usize].0;
                }
                i2 -= 1;
            }
            if i2 < 0 {
                break;
            }
            left_upper = upper[i2 as usize].1;
            while i1 >= 0 && f8_ge(lower[i1 as usize].0, right_lower) {
                i1 -= 1;
            }
            box_consider_split(&mut cx, dim, right_lower, i1 + 1, left_upper, i2 + 1)?;
        }
    }
    if cx.first {
        return Ok(box_fallback_split(&boxes));
    }
    let mut left: Vec<u16> = Vec::new();
    let mut right: Vec<u16> = Vec::new();
    let mut lbox = GeoBox::default_zero();
    let mut rbox = GeoBox::default_zero();
    let place = |v: &mut Vec<u16>, u: &mut GeoBox, b: &GeoBox, off: u16| {
        if v.is_empty() {
            *u = *b;
        } else {
            adjust_box(u, b);
        }
        v.push(off);
    };
    let mut common: Vec<(u16, f64)> = Vec::new();
    for (i, b) in boxes.iter().enumerate() {
        let off = i as u16 + 1;
        let (lo, up) = if cx.dim == 0 {
            (b.low.x, b.high.x)
        } else {
            (b.low.y, b.high.y)
        };
        if f8_le(up, cx.left_upper) {
            if f8_ge(lo, cx.right_lower) {
                common.push((off, 0.0));
            } else {
                place(&mut left, &mut lbox, b, off);
            }
        } else {
            place(&mut right, &mut rbox, b, off);
        }
    }
    if !common.is_empty() {
        let m = (LIMIT_RATIO * n as f64).ceil() as usize;
        for c in common.iter_mut() {
            let b = &boxes[c.0 as usize - 1];
            c.1 = float8mi(box_penalty(&lbox, b)?, box_penalty(&rbox, b)?)?.abs();
        }
        qsort(&mut common, |a, b| ord_i32(float8_cmp(a.1, b.1)));
        let cnt = common.len();
        for (i, c) in common.iter().enumerate() {
            let b = &boxes[c.0 as usize - 1];
            if left.len() + (cnt - i) <= m {
                place(&mut left, &mut lbox, b, c.0);
            } else if right.len() + (cnt - i) <= m {
                place(&mut right, &mut rbox, b, c.0);
            } else if box_penalty(&lbox, b)? < box_penalty(&rbox, b)? {
                place(&mut left, &mut lbox, b, c.0);
            } else {
                place(&mut right, &mut rbox, b, c.0);
            }
        }
    }
    Ok(Split {
        left,
        right,
        ldatum: lbox.datum(),
        rdatum: rbox.datum(),
    })
}

impl GeoBox {
    fn default_zero() -> GeoBox {
        let z = Point { x: 0.0, y: 0.0 };
        GeoBox { high: z, low: z }
    }
}

/// `gist_box_leaf_consistent`.
fn box_leaf_consistent(key: GeoBox, q: GeoBox, strategy: u16) -> Result<bool> {
    use crate::geo as g;
    Ok(match strategy {
        RT_LEFT => g::box_left(key, q),
        RT_OVERLEFT => g::box_overleft(key, q),
        RT_OVERLAP => g::box_overlap(key, q),
        RT_OVERRIGHT => g::box_overright(key, q),
        RT_RIGHT => g::box_right(key, q),
        RT_SAME => g::box_same(key, q),
        RT_CONTAINS => g::box_contain(key, q),
        RT_CONTAINED_BY => g::box_contained(key, q),
        RT_OVERBELOW => g::box_overbelow(key, q),
        RT_BELOW => g::box_below(key, q),
        RT_ABOVE => g::box_above(key, q),
        RT_OVERABOVE => g::box_overabove(key, q),
        s => return Err(bad_strategy(s)),
    })
}

/// `rtree_internal_consistent`.
fn rtree_internal_consistent(key: GeoBox, q: GeoBox, strategy: u16) -> Result<bool> {
    use crate::geo as g;
    Ok(match strategy {
        RT_LEFT => !g::box_overright(key, q),
        RT_OVERLEFT => !g::box_right(key, q),
        RT_OVERLAP => g::box_overlap(key, q),
        RT_OVERRIGHT => !g::box_left(key, q),
        RT_RIGHT => !g::box_overleft(key, q),
        RT_SAME | RT_CONTAINS => g::box_contain(key, q),
        RT_CONTAINED_BY => g::box_overlap(key, q),
        RT_OVERBELOW => !g::box_above(key, q),
        RT_BELOW => !g::box_overabove(key, q),
        RT_ABOVE => !g::box_overbelow(key, q),
        RT_OVERABOVE => !g::box_below(key, q),
        s => return Err(bad_strategy(s)),
    })
}

/// `computeDistance`.
fn compute_distance(leaf: bool, b: &GeoBox, p: &Point) -> Result<f64> {
    let dist = |a: &Point, b: &Point| crate::geo::point_distance(*a, *b);
    Ok(if leaf {
        dist(p, &b.low)?
    } else if p.x <= b.high.x && p.x >= b.low.x && p.y <= b.high.y && p.y >= b.low.y {
        0.0
    } else if p.x <= b.high.x && p.x >= b.low.x {
        if p.y > b.high.y {
            float8mi(p.y, b.high.y)?
        } else if p.y < b.low.y {
            float8mi(b.low.y, p.y)?
        } else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "inconsistent point values"
            ));
        }
    } else if p.y <= b.high.y && p.y >= b.low.y {
        if p.x > b.high.x {
            float8mi(p.x, b.high.x)?
        } else if p.x < b.low.x {
            float8mi(b.low.x, p.x)?
        } else {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "inconsistent point values"
            ));
        }
    } else {
        let mut r = dist(p, &b.low)?;
        for q in [
            b.high,
            Point {
                x: b.low.x,
                y: b.high.y,
            },
            Point {
                x: b.high.x,
                y: b.low.y,
            },
        ] {
            let s = dist(p, &q)?;
            if r > s {
                r = s;
            }
        }
        r
    })
}

const GEO_STRATEGY_OFFSET: u16 = 20;

/// `gist_bbox_distance`.
fn bbox_distance(key: &Datum, query: &Datum, strategy: u16) -> Result<f64> {
    match strategy / GEO_STRATEGY_OFFSET {
        0 => compute_distance(false, &gbox(key), &Point::from_bytes(query.as_bytes())),
        _ => Err(bad_strategy(strategy)),
    }
}

/// box_ops.
struct BoxOps;

impl GistOpclass for BoxOps {
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        Ok(box_union(keys))
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        Ok(box_penalty(&gbox(orig), &gbox(add))? as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        box_picksplit(keys)
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(box_same(a, b))
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let (k, q) = (gbox(key), gbox(query));
        let r = if leaf {
            box_leaf_consistent(k, q, strategy)?
        } else {
            rtree_internal_consistent(k, q, strategy)?
        };
        Ok((r, false))
    }
    fn has_distance(&self) -> bool {
        true
    }
    fn distance(&self, key: &Datum, q: &Datum, s: u16, _: Oid, _: bool) -> Result<(f64, bool)> {
        Ok((bbox_distance(key, q, s)?, false))
    }
}

/// poly_ops: polygons stored as their bounding boxes.
struct PolyOps;

impl GistOpclass for PolyOps {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        Ok(if leaf {
            Polygon::from_bytes(v.as_bytes()).boundbox.datum()
        } else {
            v.clone()
        })
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        Ok(box_union(keys))
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        Ok(box_penalty(&gbox(orig), &gbox(add))? as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        box_picksplit(keys)
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(box_same(a, b))
    }
    fn consistent(&self, key: &Datum, q: &Datum, s: u16, _: Oid, _: bool) -> Result<(bool, bool)> {
        let bb = Polygon::from_bytes(q.as_bytes()).boundbox;
        Ok((rtree_internal_consistent(gbox(key), bb, s)?, true))
    }
    fn has_distance(&self) -> bool {
        true
    }
    fn distance(&self, key: &Datum, q: &Datum, s: u16, _: Oid, _: bool) -> Result<(f64, bool)> {
        Ok((bbox_distance(key, q, s)?, true))
    }
}

/// The bounding box of a circle (`gist_circle_compress`).
fn circle_bbox(c: &Circle) -> Result<GeoBox> {
    Ok(GeoBox {
        high: Point {
            x: float8pl(c.center.x, c.radius)?,
            y: float8pl(c.center.y, c.radius)?,
        },
        low: Point {
            x: float8mi(c.center.x, c.radius)?,
            y: float8mi(c.center.y, c.radius)?,
        },
    })
}

/// circle_ops: circles stored as their bounding boxes.
struct CircleOps;

impl GistOpclass for CircleOps {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        Ok(if leaf {
            circle_bbox(&Circle::from_bytes(v.as_bytes()))?.datum()
        } else {
            v.clone()
        })
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        Ok(box_union(keys))
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        Ok(box_penalty(&gbox(orig), &gbox(add))? as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        box_picksplit(keys)
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(box_same(a, b))
    }
    fn consistent(&self, key: &Datum, q: &Datum, s: u16, _: Oid, _: bool) -> Result<(bool, bool)> {
        let bb = circle_bbox(&Circle::from_bytes(q.as_bytes()))?;
        Ok((rtree_internal_consistent(gbox(key), bb, s)?, true))
    }
    fn has_distance(&self) -> bool {
        true
    }
    fn distance(&self, key: &Datum, q: &Datum, s: u16, _: Oid, _: bool) -> Result<(f64, bool)> {
        Ok((bbox_distance(key, q, s)?, true))
    }
}

/// `point_zorder_internal`.
fn point_zorder(x: f32, y: f32) -> u64 {
    fn part_bits32_by2(x: u32) -> u64 {
        let mut n = x as u64;
        n = (n | (n << 16)) & 0x0000_FFFF_0000_FFFF;
        n = (n | (n << 8)) & 0x00FF_00FF_00FF_00FF;
        n = (n | (n << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
        n = (n | (n << 2)) & 0x3333_3333_3333_3333;
        n = (n | (n << 1)) & 0x5555_5555_5555_5555;
        n
    }
    fn ieee(f: f32) -> u32 {
        if f.is_nan() {
            return 0xFFFF_FFFF;
        }
        let i = f.to_bits();
        if i & 0x8000_0000 != 0 {
            i ^ 0xFFFF_FFFF
        } else {
            i | 0x8000_0000
        }
    }
    part_bits32_by2(ieee(x)) | (part_bits32_by2(ieee(y)) << 1)
}

/// `gist_point_consistent_internal`.
fn point_consistent_internal(strategy: u16, leaf: bool, key: &GeoBox, q: &Point) -> Result<bool> {
    Ok(match strategy {
        RT_LEFT => fp_lt(key.low.x, q.x),
        RT_RIGHT => fp_gt(key.high.x, q.x),
        RT_ABOVE => fp_gt(key.high.y, q.y),
        RT_BELOW => fp_lt(key.low.y, q.y),
        RT_SAME => {
            if leaf {
                fp_eq(key.low.x, q.x) && fp_eq(key.low.y, q.y)
            } else {
                fp_le(q.x, key.high.x)
                    && fp_ge(q.x, key.low.x)
                    && fp_le(q.y, key.high.y)
                    && fp_ge(q.y, key.low.y)
            }
        }
        s => return Err(bad_strategy(s)),
    })
}

/// point_ops: points stored as zero-size boxes.
struct PointOps;

impl GistOpclass for PointOps {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        Ok(if leaf {
            let p = Point::from_bytes(v.as_bytes());
            GeoBox { high: p, low: p }.datum()
        } else {
            v.clone()
        })
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        Ok(box_union(keys))
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        Ok(box_penalty(&gbox(orig), &gbox(add))? as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        box_picksplit(keys)
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(box_same(a, b))
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let strategy = match strategy {
            RT_OLD_BELOW => RT_BELOW,
            RT_OLD_ABOVE => RT_ABOVE,
            s => s,
        };
        let k = gbox(key);
        Ok(match strategy / GEO_STRATEGY_OFFSET {
            0 => (
                point_consistent_internal(
                    strategy % GEO_STRATEGY_OFFSET,
                    leaf,
                    &k,
                    &Point::from_bytes(query.as_bytes()),
                )?,
                false,
            ),
            1 => {
                let q = gbox(query);
                (
                    k.high.x >= q.low.x
                        && k.low.x <= q.high.x
                        && k.high.y >= q.low.y
                        && k.low.y <= q.high.y,
                    false,
                )
            }
            2 => {
                let poly = Polygon::from_bytes(query.as_bytes());
                let r = rtree_internal_consistent(k, poly.boundbox, RT_OVERLAP)?;
                if leaf && r {
                    (crate::geo::poly_contain_pt(poly, k.high)?, false)
                } else {
                    (r, true)
                }
            }
            3 => {
                let c = Circle::from_bytes(query.as_bytes());
                let r = rtree_internal_consistent(k, circle_bbox(&c)?, RT_OVERLAP)?;
                if leaf && r {
                    (crate::geo::circle_contain_pt(c, k.high)?, false)
                } else {
                    (r, true)
                }
            }
            _ => return Err(bad_strategy(strategy)),
        })
    }
    fn has_distance(&self) -> bool {
        true
    }
    fn distance(&self, key: &Datum, q: &Datum, s: u16, _: Oid, leaf: bool) -> Result<(f64, bool)> {
        match s / GEO_STRATEGY_OFFSET {
            0 => Ok((
                compute_distance(leaf, &gbox(key), &Point::from_bytes(q.as_bytes()))?,
                false,
            )),
            _ => Err(bad_strategy(s)),
        }
    }
    fn has_fetch(&self) -> bool {
        true
    }
    fn fetch(&self, key: &Datum) -> Result<Datum> {
        Ok(gbox(key).high.datum())
    }
    fn has_sortsupport(&self) -> bool {
        true
    }
    fn sort_cmp(&self, a: &Datum, b: &Datum) -> Result<Ordering> {
        let (p, q) = (gbox(a).low, gbox(b).low);
        Ok(point_zorder(p.x as f32, p.y as f32).cmp(&point_zorder(q.x as f32, q.y as f32)))
    }
}

// --- ranges (rangetypes_gist.c) ---

pub const RANGE_CONTAIN_EMPTY: u8 = 0x80;

/// A range type's typcache entry, owned (see [`RangeInfo`]).
#[derive(Clone)]
pub struct RangeType {
    pub typid: Oid,
    pub elem: crate::array::Elem,
    pub storage: u8,
    pub canonical: Canonical,
    /// The subtype's btree comparison (support 1).
    pub cmp: Builtin,
    /// `rngsubdiff`, if any.
    pub subdiff: Option<Builtin>,
}

impl RangeType {
    pub fn with<R>(&self, f: impl FnOnce(&RangeInfo) -> Result<R>) -> Result<R> {
        let cmp = self.cmp;
        let c = move |a: &Datum, b: &Datum| cmp(&[a.clone(), b.clone()]).map(|d| d.as_i32());
        f(&RangeInfo {
            typid: self.typid,
            elem: self.elem,
            storage: self.storage,
            cmp: &c,
            canonical: self.canonical,
            hash: None,
        })
    }

    /// `call_subtype_diff`.
    fn subdiff(&self, a: &Datum, b: &Datum) -> Result<f64> {
        let v = (self.subdiff.unwrap())(&[a.clone(), b.clone()])?.as_f64();
        Ok(if v >= 0.0 { v } else { 0.0 })
    }
}

/// range_ops (`multi`: multirange_ops, whose leaf keys are the union
/// ranges of the multiranges).
pub struct RangeOps {
    pub t: RangeType,
    pub multi: bool,
}

const CLS_NORMAL: usize = 0;
const CLS_LOWER_INF: usize = 1;
const CLS_UPPER_INF: usize = 2;
const CLS_CONTAIN_EMPTY: usize = 4;
const CLS_EMPTY: usize = 8;
const CLS_COUNT: usize = 9;
const INFINITE_BOUND_PENALTY: f32 = 2.0;
const CONTAIN_EMPTY_PENALTY: f32 = 1.0;
const DEFAULT_SUBTYPE_DIFF_PENALTY: f64 = 1.0;

fn rflags(d: &Datum) -> u8 {
    rg::range_flags(d.as_bytes())
}

/// `RangeIsOrContainsEmpty`.
fn or_contains_empty(d: &Datum) -> bool {
    rflags(d) & (rg::RANGE_EMPTY | RANGE_CONTAIN_EMPTY) != 0
}

fn with_contain_empty(d: &Datum) -> Datum {
    let mut b = d.as_bytes().to_vec();
    *b.last_mut().unwrap() |= RANGE_CONTAIN_EMPTY;
    Datum::from_bytes(b)
}

/// `get_gist_range_class`.
fn range_class(d: &Datum) -> usize {
    let f = rflags(d);
    if f & rg::RANGE_EMPTY != 0 {
        return CLS_EMPTY;
    }
    let mut c = 0;
    if f & rg::RANGE_LB_INF != 0 {
        c |= CLS_LOWER_INF;
    }
    if f & rg::RANGE_UB_INF != 0 {
        c |= CLS_UPPER_INF;
    }
    if f & RANGE_CONTAIN_EMPTY != 0 {
        c |= CLS_CONTAIN_EMPTY;
    }
    c
}

/// `range_super_union`.
fn super_union(i: &RangeInfo, r1: &Datum, r2: &Datum) -> Result<Datum> {
    let (a, b) = (dec(r1, i)?, dec(r2, i)?);
    let (f1, f2) = (rflags(r1), rflags(r2));
    if a.empty {
        if f2 & (rg::RANGE_EMPTY | RANGE_CONTAIN_EMPTY) != 0 {
            return Ok(r2.clone());
        }
        return Ok(with_contain_empty(r2));
    }
    if b.empty {
        if f1 & (rg::RANGE_EMPTY | RANGE_CONTAIN_EMPTY) != 0 {
            return Ok(r1.clone());
        }
        return Ok(with_contain_empty(r1));
    }
    let low1 = rg::cmp_bounds(i, &a.lower, &b.lower)? <= 0;
    let up1 = rg::cmp_bounds(i, &a.upper, &b.upper)? >= 0;
    let ce1 = f1 & RANGE_CONTAIN_EMPTY != 0;
    let ce2 = f2 & RANGE_CONTAIN_EMPTY != 0;
    if low1 && up1 && (ce1 || !ce2) {
        return Ok(r1.clone());
    }
    if !low1 && !up1 && (ce2 || !ce1) {
        return Ok(r2.clone());
    }
    let lower = if low1 { a.lower } else { b.lower };
    let upper = if up1 { a.upper } else { b.upper };
    let r = rg::make_range(i, lower, upper, false)?.encode(i);
    Ok(if ce1 || ce2 {
        with_contain_empty(&r)
    } else {
        r
    })
}

fn dec(d: &Datum, i: &RangeInfo) -> Result<Range> {
    Range::decode(d.as_bytes(), i)
}

impl RangeOps {
    /// `range_gist_consistent_int_range`.
    fn int_range(&self, i: &RangeInfo, s: u16, kd: &Datum, qd: &Datum) -> Result<bool> {
        let (k, q) = (dec(kd, i)?, dec(qd, i)?);
        Ok(match s {
            RT_LEFT => !k.empty && !q.empty && !rg::range_overright(i, &k, &q)?,
            RT_OVERLEFT => !k.empty && !q.empty && !rg::range_after(i, &k, &q)?,
            RT_OVERLAP => rg::range_overlaps(i, &k, &q)?,
            RT_OVERRIGHT => !k.empty && !q.empty && !rg::range_before(i, &k, &q)?,
            RT_RIGHT => !k.empty && !q.empty && !rg::range_overleft(i, &k, &q)?,
            RT_SAME => {
                !k.empty
                    && !q.empty
                    && (rg::range_adjacent(i, &k, &q)? || rg::range_overlaps(i, &k, &q)?)
            }
            RT_CONTAINS => rg::range_contains(i, &k, &q)?,
            RT_CONTAINED_BY => or_contains_empty(kd) || rg::range_overlaps(i, &k, &q)?,
            RT_EQUAL => {
                if q.empty {
                    or_contains_empty(kd)
                } else {
                    rg::range_contains(i, &k, &q)?
                }
            }
            s => return Err(bad_range_strategy(s)),
        })
    }

    /// `range_gist_consistent_leaf_range`.
    fn leaf_range(&self, i: &RangeInfo, s: u16, kd: &Datum, qd: &Datum) -> Result<bool> {
        let (k, q) = (dec(kd, i)?, dec(qd, i)?);
        match s {
            RT_LEFT => rg::range_before(i, &k, &q),
            RT_OVERLEFT => rg::range_overleft(i, &k, &q),
            RT_OVERLAP => rg::range_overlaps(i, &k, &q),
            RT_OVERRIGHT => rg::range_overright(i, &k, &q),
            RT_RIGHT => rg::range_after(i, &k, &q),
            RT_SAME => rg::range_adjacent(i, &k, &q),
            RT_CONTAINS => rg::range_contains(i, &k, &q),
            RT_CONTAINED_BY => rg::range_contains(i, &q, &k),
            RT_EQUAL => rg::range_eq(i, &k, &q),
            s => Err(bad_range_strategy(s)),
        }
    }

    /// `range_gist_consistent_*_element`.
    fn element(&self, i: &RangeInfo, s: u16, kd: &Datum, q: &Datum) -> Result<bool> {
        match s {
            RT_CONTAINS_ELEM => rg::range_contains_elem(i, &dec(kd, i)?, q),
            s => Err(bad_range_strategy(s)),
        }
    }

    /// `range_gist_fallback_split`.
    fn fallback_split(&self, i: &RangeInfo, keys: &[Datum]) -> Result<Split> {
        let maxoff = keys.len() as u16;
        let split_idx = (maxoff - 1) / 2 + 1;
        let mut sp = SplitBuilder::default();
        for (n, k) in keys.iter().enumerate() {
            let off = n as u16 + 1;
            sp.place(i, off < split_idx, k, off)?;
        }
        Ok(sp.done())
    }

    /// `range_gist_class_split`.
    fn class_split(
        &self,
        i: &RangeInfo,
        keys: &[Datum],
        right: &[bool; CLS_COUNT],
    ) -> Result<Split> {
        let mut sp = SplitBuilder::default();
        for (n, k) in keys.iter().enumerate() {
            sp.place(i, !right[range_class(k)], k, n as u16 + 1)?;
        }
        Ok(sp.done())
    }

    /// `range_gist_single_sorting_split`.
    fn single_sorting_split(&self, i: &RangeInfo, keys: &[Datum], upper: bool) -> Result<Split> {
        let mut items: Vec<(u16, Bound)> = Vec::new();
        for (n, k) in keys.iter().enumerate() {
            let r = dec(k, i)?;
            items.push((n as u16 + 1, if upper { r.upper } else { r.lower }));
        }
        let mut err = None;
        qsort(&mut items, |a, b| {
            keep(&mut err, rg::cmp_bounds(i, &a.1, &b.1))
        });
        if let Some(e) = err {
            return Err(e);
        }
        let split_idx = keys.len() / 2;
        let mut sp = SplitBuilder::default();
        for (n, (idx, _)) in items.iter().enumerate() {
            sp.place(i, n < split_idx, &keys[*idx as usize - 1], *idx)?;
        }
        Ok(sp.done())
    }

    /// `range_gist_consider_split`.
    #[allow(clippy::too_many_arguments)]
    fn consider_split(
        &self,
        cx: &mut RangeSplitCx,
        right_lower: &Bound,
        min_left: i32,
        left_upper: &Bound,
        max_left: i32,
    ) -> Result<()> {
        let n = cx.entries;
        let left = if min_left >= (n + 1) / 2 {
            min_left
        } else if max_left <= n / 2 {
            max_left
        } else {
            n / 2
        };
        let right = n - left;
        let ratio = left.min(right) as f32 / n as f32;
        if ratio as f64 > LIMIT_RATIO {
            let overlap = if self.t.subdiff.is_some() {
                self.t.subdiff(&left_upper.val, &right_lower.val)? as f32
            } else {
                (max_left - min_left) as f32
            };
            let select =
                cx.first || overlap < cx.overlap || (overlap == cx.overlap && ratio > cx.ratio);
            if select {
                cx.first = false;
                cx.ratio = ratio;
                cx.overlap = overlap;
                cx.right_lower = Some(right_lower.clone());
                cx.left_upper = Some(left_upper.clone());
                cx.common_left = max_left - left;
            }
        }
        Ok(())
    }

    /// `range_gist_double_sorting_split`.
    fn double_sorting_split(&self, i: &RangeInfo, keys: &[Datum]) -> Result<Split> {
        let n = keys.len();
        let mut cx = RangeSplitCx {
            entries: n as i32,
            first: true,
            left_upper: None,
            right_lower: None,
            ratio: 0.0,
            overlap: 0.0,
            common_left: 0,
        };
        let mut by_lower: Vec<Range> = keys.iter().map(|k| dec(k, i)).collect::<Result<_>>()?;
        let mut by_upper = by_lower.clone();
        let mut err = None;
        qsort(&mut by_lower, |a, b| {
            keep(&mut err, rg::cmp_bounds(i, &a.lower, &b.lower))
        });
        qsort(&mut by_upper, |a, b| {
            keep(&mut err, rg::cmp_bounds(i, &a.upper, &b.upper))
        });
        if let Some(e) = err {
            return Err(e);
        }
        let nn = n as i32;
        let (mut i1, mut i2) = (0i32, 0i32);
        let mut right_lower = by_lower[0].lower.clone();
        let mut left_upper = by_upper[0].lower.clone();
        loop {
            while i1 < nn && rg::cmp_bounds(i, &right_lower, &by_lower[i1 as usize].lower)? == 0 {
                if rg::cmp_bounds(i, &by_lower[i1 as usize].upper, &left_upper)? > 0 {
                    left_upper = by_lower[i1 as usize].upper.clone();
                }
                i1 += 1;
            }
            if i1 >= nn {
                break;
            }
            right_lower = by_lower[i1 as usize].lower.clone();
            while i2 < nn && rg::cmp_bounds(i, &by_upper[i2 as usize].upper, &left_upper)? <= 0 {
                i2 += 1;
            }
            self.consider_split(&mut cx, &right_lower, i1, &left_upper, i2)?;
        }
        i1 = nn - 1;
        i2 = nn - 1;
        let mut right_lower = by_lower[i1 as usize].upper.clone();
        let mut left_upper = by_upper[i2 as usize].upper.clone();
        loop {
            while i2 >= 0 && rg::cmp_bounds(i, &left_upper, &by_upper[i2 as usize].upper)? == 0 {
                if rg::cmp_bounds(i, &by_upper[i2 as usize].lower, &right_lower)? < 0 {
                    right_lower = by_upper[i2 as usize].lower.clone();
                }
                i2 -= 1;
            }
            if i2 < 0 {
                break;
            }
            left_upper = by_upper[i2 as usize].upper.clone();
            while i1 >= 0 && rg::cmp_bounds(i, &by_lower[i1 as usize].lower, &right_lower)? >= 0 {
                i1 -= 1;
            }
            self.consider_split(&mut cx, &right_lower, i1 + 1, &left_upper, i2 + 1)?;
        }
        if cx.first {
            return self.fallback_split(i, keys);
        }
        let (cl, cr) = (cx.left_upper.unwrap(), cx.right_lower.unwrap());
        let mut sp = SplitBuilder::default();
        let mut common: Vec<(u16, f64)> = Vec::new();
        for (n, k) in keys.iter().enumerate() {
            let off = n as u16 + 1;
            let r = dec(k, i)?;
            if rg::cmp_bounds(i, &r.upper, &cl)? <= 0 {
                if rg::cmp_bounds(i, &r.lower, &cr)? >= 0 {
                    let delta = if self.t.subdiff.is_some() {
                        self.t.subdiff(&r.lower.val, &cr.val)?
                            - self.t.subdiff(&cl.val, &r.upper.val)?
                    } else {
                        0.0
                    };
                    common.push((off, delta));
                } else {
                    sp.place(i, true, k, off)?;
                }
            } else {
                sp.place(i, false, k, off)?;
            }
        }
        if !common.is_empty() {
            qsort(&mut common, |a, b| {
                if a.1 < b.1 {
                    -1
                } else if a.1 > b.1 {
                    1
                } else {
                    0
                }
            });
            for (n, (idx, _)) in common.iter().enumerate() {
                sp.place(
                    i,
                    (n as i32) < cx.common_left,
                    &keys[*idx as usize - 1],
                    *idx,
                )?;
            }
        }
        Ok(sp.done())
    }
}

fn keep(err: &mut Option<errors::PgError>, r: Result<i32>) -> i32 {
    match r {
        Ok(v) => v,
        Err(e) => {
            err.get_or_insert(e);
            0
        }
    }
}

fn bad_range_strategy(s: u16) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized range strategy: %d", s as i32
    )
}

struct RangeSplitCx {
    entries: i32,
    first: bool,
    left_upper: Option<Bound>,
    right_lower: Option<Bound>,
    ratio: f32,
    overlap: f32,
    common_left: i32,
}

/// The two sides of a range split with their unions (`PLACE_LEFT`,
/// `PLACE_RIGHT`).
#[derive(Default)]
struct SplitBuilder {
    left: Vec<u16>,
    right: Vec<u16>,
    lrange: Option<Datum>,
    rrange: Option<Datum>,
}

impl SplitBuilder {
    fn place(&mut self, i: &RangeInfo, left: bool, k: &Datum, off: u16) -> Result<()> {
        let (v, u) = if left {
            (&mut self.left, &mut self.lrange)
        } else {
            (&mut self.right, &mut self.rrange)
        };
        *u = Some(match u.take() {
            Some(cur) if !v.is_empty() => super_union(i, &cur, k)?,
            _ => k.clone(),
        });
        v.push(off);
        Ok(())
    }
    fn done(self) -> Split {
        Split {
            left: self.left,
            right: self.right,
            ldatum: self.lrange.unwrap_or(Datum::ByVal(0)),
            rdatum: self.rrange.unwrap_or(Datum::ByVal(0)),
        }
    }
}

/// `ANYRANGEOID`, `ANYMULTIRANGEOID`.
const ANYRANGE: Oid = 3831;
const ANYMULTIRANGE: Oid = 4537;

impl GistOpclass for RangeOps {
    fn has_compress(&self) -> bool {
        self.multi
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if !self.multi || !leaf {
            return Ok(v.clone());
        }
        // multirange_gist_compress: multirange_get_union_range
        self.t.with(|i| {
            let m = crate::multirange::decode(v.as_bytes(), i)?;
            Ok(match (m.first(), m.last()) {
                (Some(a), Some(b)) => {
                    rg::make_range(i, a.lower.clone(), b.upper.clone(), false)?.encode(i)
                }
                _ => Range::empty().encode(i),
            })
        })
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        self.t.with(|i| {
            let mut r = keys[0].clone();
            for k in &keys[1..] {
                r = super_union(i, &r, k)?;
            }
            Ok(r)
        })
    }
    fn penalty(&self, orig: &Datum, new: &Datum) -> Result<f32> {
        self.t.with(|i| {
            let (o, n) = (dec(orig, i)?, dec(new, i)?);
            let has_diff = self.t.subdiff.is_some();
            let diff = |a: &Datum, b: &Datum| -> Result<f64> {
                if has_diff {
                    self.t.subdiff(a, b)
                } else {
                    Ok(DEFAULT_SUBTYPE_DIFF_PENALTY)
                }
            };
            Ok(if n.empty {
                if o.empty {
                    0.0
                } else if or_contains_empty(orig) {
                    CONTAIN_EMPTY_PENALTY
                } else if o.lower.infinite && o.upper.infinite {
                    2.0 * CONTAIN_EMPTY_PENALTY
                } else if o.lower.infinite || o.upper.infinite {
                    3.0 * CONTAIN_EMPTY_PENALTY
                } else {
                    4.0 * CONTAIN_EMPTY_PENALTY
                }
            } else if n.lower.infinite && n.upper.infinite {
                let mut p = if o.lower.infinite && o.upper.infinite {
                    0.0
                } else if o.lower.infinite || o.upper.infinite {
                    INFINITE_BOUND_PENALTY
                } else {
                    2.0 * INFINITE_BOUND_PENALTY
                };
                if or_contains_empty(orig) {
                    p += CONTAIN_EMPTY_PENALTY;
                }
                p
            } else if n.lower.infinite {
                if !o.empty && o.lower.infinite {
                    if o.upper.infinite {
                        0.0
                    } else if rg::cmp_bounds(i, &n.upper, &o.upper)? > 0 {
                        diff(&n.upper.val, &o.upper.val)? as f32
                    } else {
                        0.0
                    }
                } else {
                    f32::INFINITY
                }
            } else if n.upper.infinite {
                if !o.empty && o.upper.infinite {
                    if o.lower.infinite {
                        0.0
                    } else if rg::cmp_bounds(i, &n.lower, &o.lower)? < 0 {
                        diff(&o.lower.val, &n.lower.val)? as f32
                    } else {
                        0.0
                    }
                } else {
                    f32::INFINITY
                }
            } else if o.empty || o.lower.infinite || o.upper.infinite {
                f32::INFINITY
            } else {
                let mut d = 0.0f64;
                if rg::cmp_bounds(i, &n.lower, &o.lower)? < 0 {
                    d += diff(&o.lower.val, &n.lower.val)?;
                }
                if rg::cmp_bounds(i, &n.upper, &o.upper)? > 0 {
                    d += diff(&n.upper.val, &o.upper.val)?;
                }
                d as f32
            })
        })
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        self.t.with(|i| {
            let mut count = [0usize; CLS_COUNT];
            for k in keys {
                count[range_class(k)] += 1;
            }
            let total = keys.len() as i64;
            let (mut biggest, mut biggest_count, mut nonempty) = (0usize, 0usize, 0);
            for (j, &c) in count.iter().enumerate() {
                if c > 0 {
                    if c > biggest_count {
                        biggest_count = c;
                        biggest = j;
                    }
                    nonempty += 1;
                }
            }
            if nonempty == 1 {
                return match biggest & !CLS_CONTAIN_EMPTY {
                    CLS_NORMAL => self.double_sorting_split(i, keys),
                    CLS_LOWER_INF => self.single_sorting_split(i, keys, true),
                    CLS_UPPER_INF => self.single_sorting_split(i, keys, false),
                    _ => self.fallback_split(i, keys),
                };
            }
            let mut right = [false; CLS_COUNT];
            if count[CLS_NORMAL] > 0 {
                right[CLS_NORMAL] = true;
            } else {
                let non_inf =
                    (count[CLS_NORMAL] + count[CLS_CONTAIN_EMPTY] + count[CLS_EMPTY]) as i64;
                let inf = total - non_inf;
                let non_empty = (count[CLS_NORMAL]
                    + count[CLS_LOWER_INF]
                    + count[CLS_UPPER_INF]
                    + count[CLS_LOWER_INF | CLS_UPPER_INF]) as i64;
                let empty = total - non_empty;
                if inf > 0 && non_inf > 0 && (inf - non_inf).abs() <= (empty - non_empty).abs() {
                    right[CLS_NORMAL] = true;
                    right[CLS_CONTAIN_EMPTY] = true;
                    right[CLS_EMPTY] = true;
                } else if empty > 0 && non_empty > 0 {
                    right[CLS_NORMAL] = true;
                    right[CLS_LOWER_INF] = true;
                    right[CLS_UPPER_INF] = true;
                    right[CLS_LOWER_INF | CLS_UPPER_INF] = true;
                } else {
                    right[biggest] = true;
                }
            }
            self.class_split(i, keys, &right)
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        if rflags(a) != rflags(b) {
            return Ok(false);
        }
        self.t.with(|i| rg::range_eq(i, &dec(a, i)?, &dec(b, i)?))
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        self.t.with(|i| {
            // ponytail: multirange queries (and multirange_ops) compare
            // with the query's union range, rechecked.
            let (q, recheck) = if subtype == ANYMULTIRANGE || (self.multi && (subtype == 0)) {
                (self.compress_multi(i, query)?, true)
            } else {
                (query.clone(), self.multi)
            };
            let is_range = subtype == 0 || subtype == ANYRANGE || subtype == ANYMULTIRANGE;
            let r = if !is_range {
                self.element(i, strategy, key, &q)?
            } else if leaf && !recheck {
                self.leaf_range(i, strategy, key, &q)?
            } else {
                self.int_range(i, strategy, key, &q)?
            };
            Ok((r, recheck))
        })
    }
    fn has_sortsupport(&self) -> bool {
        !self.multi
    }
    fn sort_cmp(&self, a: &Datum, b: &Datum) -> Result<Ordering> {
        self.t
            .with(|i| Ok(rg::range_cmp(i, &dec(a, i)?, &dec(b, i)?)?.cmp(&0)))
    }
}

impl RangeOps {
    fn compress_multi(&self, i: &RangeInfo, m: &Datum) -> Result<Datum> {
        let m = crate::multirange::decode(m.as_bytes(), i)?;
        Ok(match (m.first(), m.last()) {
            (Some(a), Some(b)) => {
                rg::make_range(i, a.lower.clone(), b.upper.clone(), false)?.encode(i)
            }
            _ => Range::empty().encode(i),
        })
    }
}

// --- inet (utils/adt/network_gist.c) ---

/// `GistInetKey` (without its 1-byte varlena header): family, minbits,
/// commonbits, the address bytes of the family.
#[derive(Clone, Copy)]
struct InetKey {
    family: u8,
    minbits: u8,
    commonbits: u8,
    addr: [u8; 16],
}

const INETSTRAT_EQ: u16 = 18;
const INETSTRAT_NE: u16 = 19;
const INETSTRAT_LT: u16 = 20;
const INETSTRAT_LE: u16 = 21;
const INETSTRAT_GT: u16 = 22;
const INETSTRAT_GE: u16 = 23;
const INETSTRAT_SUB: u16 = 24;
const INETSTRAT_SUBEQ: u16 = 25;
const INETSTRAT_SUP: u16 = 26;
const INETSTRAT_SUPEQ: u16 = 27;

fn family_maxbits(f: u8) -> i32 {
    if f == crate::network::PGSQL_AF_INET6 {
        128
    } else {
        32
    }
}

impl InetKey {
    fn from(d: &Datum) -> InetKey {
        let b = d.as_bytes();
        let mut addr = [0u8; 16];
        let n = b.len().saturating_sub(3).min(16);
        addr[..n].copy_from_slice(&b[3..3 + n]);
        InetKey {
            family: b[0],
            minbits: b[1],
            commonbits: b[2],
            addr,
        }
    }
    fn size(&self) -> usize {
        if self.family == crate::network::PGSQL_AF_INET6 {
            16
        } else {
            4
        }
    }
    fn datum(&self) -> Datum {
        let mut v = vec![self.family, self.minbits, self.commonbits];
        v.extend_from_slice(&self.addr[..self.size()]);
        Datum::from_bytes(v)
    }
}

/// `calc_inet_union_params(_indexed)`: (minfamily, maxfamily, minbits,
/// commonbits).
fn inet_union_params(keys: &[InetKey]) -> (u8, u8, i32, i32) {
    let t = &keys[0];
    let (mut minf, mut maxf) = (t.family, t.family);
    let mut minbits = t.minbits as i32;
    let mut commonbits = t.commonbits as i32;
    for k in &keys[1..] {
        minf = minf.min(k.family);
        maxf = maxf.max(k.family);
        minbits = minbits.min(k.minbits as i32);
        commonbits = commonbits.min(k.commonbits as i32);
        if commonbits > 0 {
            commonbits = crate::network::bitncommon(&t.addr, &k.addr, commonbits);
        }
    }
    if minf != maxf {
        minbits = 0;
        commonbits = 0;
    }
    (minf, maxf, minbits, commonbits)
}

/// `build_inet_union_key`.
fn inet_union_key(family: u8, minbits: i32, commonbits: i32, addr: &[u8; 16]) -> InetKey {
    let mut k = InetKey {
        family,
        minbits: minbits as u8,
        commonbits: commonbits as u8,
        addr: [0; 16],
    };
    if commonbits > 0 {
        let n = (commonbits as usize).div_ceil(8);
        k.addr[..n].copy_from_slice(&addr[..n]);
    }
    if commonbits % 8 != 0 {
        k.addr[commonbits as usize / 8] &= !(0xFFu8 >> (commonbits % 8));
    }
    k
}

fn inet_union_of(keys: &[InetKey]) -> InetKey {
    let (minf, maxf, minbits, commonbits) = inet_union_params(keys);
    let f = if minf != maxf { 0 } else { minf };
    inet_union_key(f, minbits, commonbits, &keys[0].addr)
}

/// inet_ops.
struct InetOps;

impl GistOpclass for InetOps {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if !leaf {
            return Ok(v.clone());
        }
        let i = crate::network::Inet::from_bytes(v.as_bytes());
        Ok(InetKey {
            family: i.family,
            minbits: i.bits,
            commonbits: family_maxbits(i.family) as u8,
            addr: i.addr,
        }
        .datum())
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let k: Vec<InetKey> = keys.iter().map(|d| InetKey::from(d)).collect();
        Ok(inet_union_of(&k).datum())
    }
    fn penalty(&self, orig: &Datum, new: &Datum) -> Result<f32> {
        let (o, n) = (InetKey::from(orig), InetKey::from(new));
        Ok(if o.family == n.family {
            if o.minbits <= n.minbits {
                let c = crate::network::bitncommon(
                    &o.addr,
                    &n.addr,
                    o.commonbits.min(n.commonbits) as i32,
                );
                if c > 0 { 1.0f32 / c as f32 } else { 2.0 }
            } else {
                3.0
            }
        } else {
            4.0
        })
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let k: Vec<InetKey> = keys.iter().map(InetKey::from).collect();
        let maxoff = k.len() as u16;
        let (minf, maxf, _, mut commonbits) = inet_union_params(&k);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        if minf != maxf {
            for i in 1..=maxoff {
                if k[i as usize - 1].family != maxf {
                    left.push(i);
                } else {
                    right.push(i);
                }
            }
        } else {
            let maxbits = family_maxbits(minf);
            while commonbits < maxbits {
                let (byte, mask) = (commonbits as usize / 8, 0x80u8 >> (commonbits % 8));
                left.clear();
                right.clear();
                for i in 1..=maxoff {
                    if k[i as usize - 1].addr[byte] & mask == 0 {
                        left.push(i);
                    } else {
                        right.push(i);
                    }
                }
                if !left.is_empty() && !right.is_empty() {
                    break;
                }
                commonbits += 1;
            }
            if commonbits >= maxbits {
                left = (1..=maxoff / 2).collect();
                right = (maxoff / 2 + 1..=maxoff).collect();
            }
        }
        let side = |v: &[u16]| {
            let ks: Vec<InetKey> = v.iter().map(|&i| k[i as usize - 1]).collect();
            inet_union_of(&ks).datum()
        };
        Ok(Split {
            ldatum: side(&left),
            rdatum: side(&right),
            left,
            right,
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        let (l, r) = (InetKey::from(a), InetKey::from(b));
        Ok(l.family == r.family
            && l.minbits == r.minbits
            && l.commonbits == r.commonbits
            && l.addr[..l.size()] == r.addr[..l.size()])
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let k = InetKey::from(key);
        let q = crate::network::Inet::from_bytes(query.as_bytes());
        let qbits = q.bits as i32;
        let kmin = k.minbits as i32;
        let r = (|| {
            if k.family == 0 {
                return true;
            }
            if k.family != q.family {
                return match strategy {
                    INETSTRAT_LT | INETSTRAT_LE => k.family < q.family,
                    INETSTRAT_GE | INETSTRAT_GT => k.family > q.family,
                    INETSTRAT_NE => true,
                    _ => false,
                };
            }
            match strategy {
                INETSTRAT_SUB if leaf && kmin <= qbits => return false,
                INETSTRAT_SUBEQ if leaf && kmin < qbits => return false,
                INETSTRAT_SUPEQ | INETSTRAT_EQ if kmin > qbits => return false,
                INETSTRAT_SUP if kmin >= qbits => return false,
                _ => {}
            }
            let minbits = (k.commonbits as i32).min(kmin).min(qbits);
            let order = crate::network::bitncmp(&k.addr, &q.addr, minbits);
            match strategy {
                INETSTRAT_SUB | INETSTRAT_SUBEQ | RT_OVERLAP | INETSTRAT_SUPEQ | INETSTRAT_SUP => {
                    return order == 0;
                }
                INETSTRAT_LT | INETSTRAT_LE => {
                    if order > 0 {
                        return false;
                    }
                    if order < 0 || !leaf {
                        return true;
                    }
                }
                INETSTRAT_EQ => {
                    if order != 0 {
                        return false;
                    }
                    if !leaf {
                        return true;
                    }
                }
                INETSTRAT_GE | INETSTRAT_GT => {
                    if order < 0 {
                        return false;
                    }
                    if order > 0 || !leaf {
                        return true;
                    }
                }
                INETSTRAT_NE if order != 0 || !leaf => return true,
                _ => {}
            }
            match strategy {
                INETSTRAT_LT | INETSTRAT_LE => {
                    if kmin < qbits {
                        return true;
                    }
                    if kmin > qbits {
                        return false;
                    }
                }
                INETSTRAT_EQ => {
                    if kmin != qbits {
                        return false;
                    }
                }
                INETSTRAT_GE | INETSTRAT_GT => {
                    if kmin > qbits {
                        return true;
                    }
                    if kmin < qbits {
                        return false;
                    }
                }
                INETSTRAT_NE if kmin != qbits => return true,
                _ => {}
            }
            let order = crate::network::bitncmp(&k.addr, &q.addr, family_maxbits(k.family));
            match strategy {
                INETSTRAT_LT => order < 0,
                INETSTRAT_LE => order <= 0,
                INETSTRAT_EQ => order == 0,
                INETSTRAT_GE => order >= 0,
                INETSTRAT_GT => order > 0,
                INETSTRAT_NE => order != 0,
                _ => false,
            }
        })();
        Ok((r, false))
    }
    fn has_fetch(&self) -> bool {
        true
    }
    fn fetch(&self, key: &Datum) -> Result<Datum> {
        let k = InetKey::from(key);
        let i = crate::network::Inet {
            family: k.family,
            bits: k.minbits,
            addr: k.addr,
        };
        Ok(Datum::from_bytes(i.to_bytes()))
    }
}

// --- tsvector_ops (utils/adt/tsgistidx.c) ---

/// `SIGLEN_DEFAULT`.
pub const SIGLEN_DEFAULT: usize = 31 * 4;
const ARRKEY: i32 = 0x01;
const SIGNKEY: i32 = 0x02;
const ALLISTRUE: i32 = 0x04;
/// `TOAST_INDEX_TARGET` (`MaxHeapTupleSize / 16`).
const TOAST_INDEX_TARGET: usize = 8160 / 16;

/// tsvector_ops with signatures of `siglen` bytes.
pub struct TsvectorOps {
    pub siglen: usize,
    /// The encoding lexemes are stored (and their CRCs taken) in (P1-350d).
    pub enc: &'static str,
}

impl TsvectorOps {
    /// `crc32` of a lexeme as the database stores it.
    fn crc(&self, w: &[u8]) -> i32 {
        match crate::mb::to_server(self.enc, w) {
            Ok(b) => crate::tsearch::legacy_crc32(&b) as i32,
            Err(_) => crate::tsearch::legacy_crc32(w) as i32,
        }
    }
}

/// A decoded `SignTSVector` (payload: flag, then CRCs or signature).
enum TsKey {
    Arr(Vec<i32>),
    Sign(Vec<u8>),
    AllTrue,
}

fn tskey(d: &Datum) -> TsKey {
    let b = d.as_bytes();
    let flag = i32::from_le_bytes(b[..4].try_into().unwrap());
    if flag & ARRKEY != 0 {
        TsKey::Arr(
            b[4..]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| i32::from_le_bytes(*c))
                .collect(),
        )
    } else if flag & ALLISTRUE != 0 {
        TsKey::AllTrue
    } else {
        TsKey::Sign(b[4..].to_vec())
    }
}

fn tsdatum(k: &TsKey) -> Datum {
    let mut v = Vec::new();
    match k {
        TsKey::Arr(a) => {
            v.extend_from_slice(&ARRKEY.to_le_bytes());
            for x in a {
                v.extend_from_slice(&x.to_le_bytes());
            }
        }
        TsKey::Sign(s) => {
            v.extend_from_slice(&SIGNKEY.to_le_bytes());
            v.extend_from_slice(s);
        }
        TsKey::AllTrue => v.extend_from_slice(&(SIGNKEY | ALLISTRUE).to_le_bytes()),
    }
    Datum::from_bytes(v)
}

fn hashval(v: i32, siglen: usize) -> usize {
    (v as u32 as usize) % (siglen * 8)
}
fn setbit(s: &mut [u8], i: usize) {
    s[i / 8] |= 1 << (i % 8);
}
fn getbit(s: &[u8], i: usize) -> bool {
    s[i / 8] >> (i % 8) & 1 != 0
}
/// `makesign`.
fn makesign(a: &[i32], siglen: usize) -> Vec<u8> {
    let mut s = vec![0u8; siglen];
    for &x in a {
        setbit(&mut s, hashval(x, siglen));
    }
    s
}
fn popcount(s: &[u8]) -> i32 {
    s.iter().map(|b| b.count_ones() as i32).sum()
}
fn hemdistsign(a: &[u8], b: &[u8]) -> i32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x ^ y).count_ones() as i32)
        .sum()
}

/// `CACHESIGN`: a key as a signature (`None`: all true).
fn cachesign(k: &TsKey, siglen: usize) -> Option<Vec<u8>> {
    match k {
        TsKey::Arr(a) => Some(makesign(a, siglen)),
        TsKey::AllTrue => None,
        TsKey::Sign(s) => Some(s.clone()),
    }
}

fn hemdistcache(a: &Option<Vec<u8>>, b: &Option<Vec<u8>>, siglen: usize) -> i32 {
    let bits = (siglen * 8) as i32;
    match (a, b) {
        (None, None) => 0,
        (None, Some(s)) | (Some(s), None) => bits - popcount(s),
        (Some(x), Some(y)) => hemdistsign(x, y),
    }
}

/// `WISH_F`.
fn wish_f(a: usize, b: usize, c: f64) -> f64 {
    let d = a as i32 - b as i32;
    -((d * d * d) as f64) * c
}

impl GistOpclass for TsvectorOps {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if leaf {
            let tv = crate::tsearch::tsvector::TsVectorRef::new(v.as_bytes());
            let mut arr: Vec<i32> = (0..tv.size()).map(|i| self.crc(tv.lexeme(i))).collect();
            arr.sort_unstable();
            arr.dedup();
            // VARSIZE: header, flag, the CRCs
            if 8 + 4 * arr.len() > TOAST_INDEX_TARGET {
                return Ok(tsdatum(&TsKey::Sign(makesign(&arr, self.siglen))));
            }
            return Ok(tsdatum(&TsKey::Arr(arr)));
        }
        if let TsKey::Sign(s) = tskey(v)
            && s.iter().take(self.siglen).all(|&b| b == 0xff)
        {
            return Ok(tsdatum(&TsKey::AllTrue));
        }
        Ok(v.clone())
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut base = vec![0u8; self.siglen];
        for k in keys {
            match tskey(k) {
                TsKey::AllTrue => return Ok(tsdatum(&TsKey::AllTrue)),
                TsKey::Sign(s) => {
                    for (b, x) in base.iter_mut().zip(&s) {
                        *b |= x;
                    }
                }
                TsKey::Arr(a) => {
                    for x in a {
                        setbit(&mut base, hashval(x, self.siglen));
                    }
                }
            }
        }
        Ok(tsdatum(&TsKey::Sign(base)))
    }
    fn penalty(&self, orig: &Datum, new: &Datum) -> Result<f32> {
        let bits = self.siglen * 8;
        let o = tskey(orig);
        Ok(match tskey(new) {
            TsKey::Arr(a) => {
                let sign = makesign(&a, self.siglen);
                match o {
                    TsKey::AllTrue => {
                        (bits as i32 - popcount(&sign)) as f32 / (bits as i32 + 1) as f32
                    }
                    TsKey::Sign(s) => hemdistsign(&sign, &s) as f32,
                    // an array key as the original only happens on leaves
                    TsKey::Arr(oa) => hemdistsign(&sign, &makesign(&oa, self.siglen)) as f32,
                }
            }
            n => {
                let (a, b) = (cachesign(&o, self.siglen), cachesign(&n, self.siglen));
                hemdistcache(&a, &b, self.siglen) as f32
            }
        })
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let siglen = self.siglen;
        let bits = (siglen * 8) as i32;
        let n = keys.len();
        // cache[j] for entry j (1-based); slot 0 unused
        let mut cache: Vec<Option<Vec<u8>>> = vec![None; n + 1];
        for j in 1..=n {
            cache[j] = cachesign(&tskey(&keys[j - 1]), siglen);
        }
        let maxoff = n - 1;
        let (mut seed1, mut seed2, mut waste) = (0usize, 0usize, -1);
        for k in 1..maxoff {
            for j in k + 1..=maxoff {
                let w = hemdistcache(&cache[j], &cache[k], siglen);
                if w > waste {
                    waste = w;
                    seed1 = k;
                    seed2 = j;
                }
            }
        }
        if seed1 == 0 || seed2 == 0 {
            seed1 = 1;
            seed2 = 2;
        }
        let maxoff = n;
        // union signatures; `None` = all true
        let mut ul = cache[seed1].clone();
        let mut ur = cache[seed2].clone();
        let mut cost: Vec<(u16, i32)> = (1..=maxoff)
            .map(|j| {
                let a = hemdistcache(&cache[seed1], &cache[j], siglen);
                let b = hemdistcache(&cache[seed2], &cache[j], siglen);
                (j as u16, (a - b).abs())
            })
            .collect();
        qsort(&mut cost, |a, b| a.1.cmp(&b.1) as i32);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let size = |u: &Option<Vec<u8>>, c: &Option<Vec<u8>>| -> i32 {
            match (u, c) {
                (None, None) => 0,
                (None, Some(s)) => bits - popcount(s),
                (Some(s), None) => bits - popcount(s),
                (Some(x), Some(y)) => hemdistsign(y, x),
            }
        };
        let add = |u: &mut Option<Vec<u8>>, c: &Option<Vec<u8>>| match (u.as_mut(), c) {
            (None, _) => {}
            (Some(s), None) => s.fill(0xff),
            (Some(s), Some(x)) => {
                for (a, b) in s.iter_mut().zip(x) {
                    *a |= b;
                }
            }
        };
        for &(j, _) in &cost {
            let j = j as usize;
            if j == seed1 {
                left.push(j as u16);
                continue;
            } else if j == seed2 {
                right.push(j as u16);
                continue;
            }
            let a = size(&ul, &cache[j]);
            let b = size(&ur, &cache[j]);
            if (a as f64) < b as f64 + wish_f(left.len(), right.len(), 0.1) {
                add(&mut ul, &cache[j]);
                left.push(j as u16);
            } else {
                add(&mut ur, &cache[j]);
                right.push(j as u16);
            }
        }
        let d = |u: Option<Vec<u8>>| tsdatum(&u.map_or(TsKey::AllTrue, TsKey::Sign));
        Ok(Split {
            left,
            right,
            ldatum: d(ul),
            rdatum: d(ur),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(match (tskey(a), tskey(b)) {
            (TsKey::AllTrue, TsKey::AllTrue) => true,
            (TsKey::AllTrue, _) | (TsKey::Sign(_), TsKey::AllTrue) => false,
            (TsKey::Sign(x), TsKey::Sign(y)) => x[..self.siglen] == y[..self.siglen],
            (TsKey::Arr(x), TsKey::Arr(y)) => x == y,
            _ => false,
        })
    }
    fn consistent(&self, key: &Datum, q: &Datum, _: u16, _: Oid, _: bool) -> Result<(bool, bool)> {
        use crate::tsearch::exec::{EXEC_PHRASE_NO_POS, Ternary, ts_execute_ternary};
        let query = crate::tsearch::tsquery::TsQuery::from_bytes(q.as_bytes());
        if query.size() == 0 {
            return Ok((false, true));
        }
        let k = tskey(key);
        let r = match &k {
            TsKey::AllTrue => true,
            TsKey::Sign(s) => {
                let sl = s.len();
                let mut chk =
                    |_i: usize, o: &crate::tsearch::tsquery::Operand, _d: Option<&mut _>| {
                        if o.prefix || getbit(s, hashval(self.crc(query.word(o)), sl)) {
                            Ternary::Maybe
                        } else {
                            Ternary::No
                        }
                    };
                ts_execute_ternary(&query.items, EXEC_PHRASE_NO_POS, &mut chk) != Ternary::No
            }
            TsKey::Arr(a) => {
                let mut chk =
                    |_i: usize, o: &crate::tsearch::tsquery::Operand, _d: Option<&mut _>| {
                        if o.prefix || a.binary_search(&self.crc(query.word(o))).is_ok() {
                            Ternary::Maybe
                        } else {
                            Ternary::No
                        }
                    };
                ts_execute_ternary(&query.items, EXEC_PHRASE_NO_POS, &mut chk) != Ternary::No
            }
        };
        Ok((r, true))
    }
}

// --- tsquery_ops (utils/adt/tsquery_gist.c) ---

/// tsquery_ops: 64-bit signatures stored as int8.
struct TsqueryOps;

fn tq(d: &Datum) -> u64 {
    d.as_i64() as u64
}

impl GistOpclass for TsqueryOps {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        Ok(if leaf {
            Datum::from_i64(crate::tsearch::tsquery::tsquery_sign(v.as_bytes()) as i64)
        } else {
            v.clone()
        })
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        Ok(Datum::from_i64(
            keys.iter().fold(0u64, |s, k| s | tq(k)) as i64
        ))
    }
    fn penalty(&self, a: &Datum, b: &Datum) -> Result<f32> {
        Ok((tq(a) ^ tq(b)).count_ones() as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let e = |j: usize| tq(&keys[j - 1]);
        let hem = |a: u64, b: u64| (a ^ b).count_ones() as i32;
        let n = keys.len();
        let maxoff = n - 1;
        let (mut seed1, mut seed2, mut waste) = (0usize, 0usize, -1);
        for k in 1..maxoff {
            for j in k + 1..=maxoff {
                let w = hem(e(j), e(k));
                if w > waste {
                    waste = w;
                    seed1 = k;
                    seed2 = j;
                }
            }
        }
        if seed1 == 0 || seed2 == 0 {
            seed1 = 1;
            seed2 = 2;
        }
        let (mut dl, mut dr) = (e(seed1), e(seed2));
        let mut cost: Vec<(u16, i32)> = (1..=n)
            .map(|j| (j as u16, (hem(e(seed1), e(j)) - hem(e(seed2), e(j))).abs()))
            .collect();
        qsort(&mut cost, |a, b| a.1.cmp(&b.1) as i32);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for &(j, _) in &cost {
            let ju = j as usize;
            if ju == seed1 {
                left.push(j);
                continue;
            } else if ju == seed2 {
                right.push(j);
                continue;
            }
            let (a, b) = (hem(dl, e(ju)), hem(dr, e(ju)));
            if (a as f64) < b as f64 + wish_f(left.len(), right.len(), 0.05) {
                dl |= e(ju);
                left.push(j);
            } else {
                dr |= e(ju);
                right.push(j);
            }
        }
        Ok(Split {
            left,
            right,
            ldatum: Datum::from_i64(dl as i64),
            rdatum: Datum::from_i64(dr as i64),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(tq(a) == tq(b))
    }
    fn consistent(
        &self,
        key: &Datum,
        q: &Datum,
        s: u16,
        _: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let k = tq(key);
        let sq = crate::tsearch::tsquery::tsquery_sign(q.as_bytes());
        let r = match s {
            RT_CONTAINS if leaf => k & sq == sq,
            RT_CONTAINED_BY if leaf => k & sq == k,
            RT_CONTAINS | RT_CONTAINED_BY => k & sq != 0,
            _ => false,
        };
        Ok((r, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zorder_interleaves() {
        assert!(point_zorder(0.0, 0.0) < point_zorder(1.0, 0.0));
        assert!(point_zorder(-1.0, 0.0) < point_zorder(0.0, 0.0));
        assert_eq!(point_zorder(f32::NAN, f32::NAN), u64::MAX);
    }

    #[test]
    fn box_split_halves() {
        let keys: Vec<Datum> = (0..10)
            .map(|i| {
                let p = Point {
                    x: i as f64,
                    y: 0.0,
                };
                GeoBox { high: p, low: p }.datum()
            })
            .collect();
        let s = box_picksplit(&keys).unwrap();
        assert_eq!(s.left.len() + s.right.len(), 10);
        assert!(!s.left.is_empty() && !s.right.is_empty());
    }
}
