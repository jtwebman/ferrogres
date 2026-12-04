//! SP-GiST operator class support functions (config, choose, picksplit,
//! inner_consistent, leaf_consistent, compress) of the built-in opclasses:
//! quad_point_ops (src/backend/access/spgist/spgquadtreeproc.c),
//! kd_point_ops (spgkdtreeproc.c) and the ordering helpers of spgproc.c.
//! Their C signatures pass `spgChooseIn`/`spgPickSplitOut`/... structs, so
//! they are a trait here; `storage::spgist` calls them.

use crate::geo::{GeoBox, Point, fp_eq, fp_gt, fp_lt};
use crate::{Datum, Oid, Result};
use errors::{error, sqlstate};

/// How a prefix or node label is stored in an inner tuple
/// (`SpGistTypeDesc`; `memcpyInnerDatum`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpgType {
    /// `attlen`: > 0 fixed, -1 varlena.
    pub len: i16,
    pub byval: bool,
    /// A varlena the opclass builds with a 1-byte header when it fits
    /// (`formTextDatum`).
    pub short: bool,
}

pub const FLOAT8: SpgType = SpgType {
    len: 8,
    byval: true,
    short: false,
};
pub const POINT: SpgType = SpgType {
    len: 16,
    byval: false,
    short: false,
};

/// `spgConfigOut` (`None` types: VOIDOID, never stored).
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub prefix: Option<SpgType>,
    pub label: Option<SpgType>,
    /// `leafType` when it differs from the input type.
    pub leaf_type: Option<Oid>,
    pub can_return: bool,
    pub long_values_ok: bool,
}

/// A scan key or ORDER BY key passed to the consistent functions.
#[derive(Clone, Debug)]
pub struct Key {
    pub strategy: u16,
    pub subtype: Oid,
    pub arg: Datum,
}

/// `spgChooseIn`.
pub struct ChooseIn<'a> {
    pub datum: &'a Datum,
    pub leaf_datum: &'a Datum,
    pub level: u32,
    pub all_the_same: bool,
    pub prefix: Option<&'a Datum>,
    pub n_nodes: usize,
    pub labels: Option<&'a [Datum]>,
}

/// `spgChooseOut`.
#[derive(Clone, Debug)]
pub enum Choose {
    Match {
        node: usize,
        level_add: u32,
        rest: Datum,
    },
    AddNode {
        label: Datum,
        node: usize,
    },
    Split {
        prefix_prefix: Option<Datum>,
        prefix_labels: Option<Vec<Datum>>,
        prefix_nnodes: usize,
        child_node: usize,
        postfix_prefix: Option<Datum>,
    },
}

/// `spgPickSplitOut`.
#[derive(Clone, Debug)]
pub struct PickSplit {
    pub prefix: Option<Datum>,
    pub n_nodes: usize,
    pub labels: Option<Vec<Datum>>,
    pub map: Vec<usize>,
    pub leaf_datums: Vec<Datum>,
}

/// `spgInnerConsistentIn`.
pub struct InnerIn<'a> {
    pub keys: &'a [Key],
    pub orderbys: &'a [Key],
    pub reconstructed: Option<&'a Datum>,
    pub traversal: Option<&'a Datum>,
    pub level: u32,
    pub return_data: bool,
    pub all_the_same: bool,
    pub prefix: Option<&'a Datum>,
    pub n_nodes: usize,
    pub labels: Option<&'a [Datum]>,
}

/// One node to visit (an entry of `spgInnerConsistentOut`).
#[derive(Clone, Debug)]
pub struct InnerNode {
    pub node: usize,
    pub level_add: u32,
    pub reconstructed: Option<Datum>,
    pub traversal: Option<Datum>,
    pub distances: Option<Vec<f64>>,
}

/// `spgLeafConsistentIn`.
pub struct LeafIn<'a> {
    pub keys: &'a [Key],
    pub orderbys: &'a [Key],
    pub reconstructed: Option<&'a Datum>,
    pub traversal: Option<&'a Datum>,
    pub level: u32,
    pub return_data: bool,
    pub leaf: &'a Datum,
}

/// `spgLeafConsistentOut` and the result.
#[derive(Clone, Debug, Default)]
pub struct LeafOut {
    pub matches: bool,
    pub recheck: bool,
    pub leaf_value: Option<Datum>,
    pub distances: Option<Vec<f64>>,
    pub recheck_distances: bool,
}

pub trait SpgOpclass: Send + Sync {
    fn config(&self) -> Config;
    /// compress (support 6), if the opclass has one.
    fn compress(&self, v: &Datum) -> Result<Option<Datum>> {
        let _ = v;
        Ok(None)
    }
    fn choose(&self, i: &ChooseIn) -> Result<Choose>;
    fn picksplit(&self, datums: &[Datum], level: u32) -> Result<PickSplit>;
    fn inner_consistent(&self, i: &InnerIn) -> Result<Vec<InnerNode>>;
    fn leaf_consistent(&self, i: &LeafIn) -> Result<LeafOut>;
}

/// The opclass whose config proc (support 1) is `prosrc`.
pub fn opclass(prosrc: &str) -> Option<Box<dyn SpgOpclass>> {
    Some(match prosrc {
        "spg_quad_config" => Box::new(QuadPoint),
        "spg_kd_config" => Box::new(KdPoint),
        "spg_text_config" => Box::new(crate::spgist_text::TextOps),
        "spg_box_quad_config" => Box::new(crate::spgist_box::BoxQuad { poly: false }),
        "spg_bbox_quad_config" => Box::new(crate::spgist_box::BoxQuad { poly: true }),
        "inet_spg_config" => Box::new(crate::spgist_inet::InetOps),
        _ => return None,
    })
}

fn bad_strategy(s: u16) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized strategy number: %d", s as i32
    )
}

// stratnum.h
pub const RT_LEFT: u16 = 1;
pub const RT_OVER_LEFT: u16 = 2;
pub const RT_OVERLAP: u16 = 3;
pub const RT_OVER_RIGHT: u16 = 4;
pub const RT_RIGHT: u16 = 5;
pub const RT_SAME: u16 = 6;
pub const RT_CONTAINS: u16 = 7;
pub const RT_CONTAINED_BY: u16 = 8;
pub const RT_OVER_BELOW: u16 = 9;
pub const RT_BELOW: u16 = 10;
pub const RT_ABOVE: u16 = 11;
pub const RT_OVER_ABOVE: u16 = 12;
pub const RT_OLD_CONTAINS: u16 = 13;
pub const RT_OLD_CONTAINED_BY: u16 = 14;
pub const RT_OLD_BELOW: u16 = 29;
pub const RT_OLD_ABOVE: u16 = 30;

fn point(d: &Datum) -> Point {
    Point::from_bytes(d.as_bytes())
}
fn gbox(d: &Datum) -> GeoBox {
    GeoBox::from_bytes(d.as_bytes())
}

/// spgproc.c `point_box_distance`.
fn point_box_distance(p: Point, b: &GeoBox) -> f64 {
    if p.x.is_nan() || b.low.x.is_nan() || p.y.is_nan() || b.low.y.is_nan() {
        return f64::NAN;
    }
    let dx = if p.x < b.low.x {
        b.low.x - p.x
    } else if p.x > b.high.x {
        p.x - b.high.x
    } else {
        0.0
    };
    let dy = if p.y < b.low.y {
        b.low.y - p.y
    } else if p.y > b.high.y {
        p.y - b.high.y
    } else {
        0.0
    };
    dx.hypot(dy)
}

/// spgproc.c `spg_key_orderbys_distances`: leaf keys are points, inner
/// ones boxes.
pub fn key_orderbys_distances(key: &Datum, leaf: bool, orderbys: &[Key]) -> Result<Vec<f64>> {
    orderbys
        .iter()
        .map(|o| {
            let p = point(&o.arg);
            if leaf {
                crate::geo::point_distance(p, point(key))
            } else {
                Ok(point_box_distance(p, &gbox(key)))
            }
        })
        .collect()
}

fn inf_box() -> GeoBox {
    let inf = f64::INFINITY;
    GeoBox {
        high: Point { x: inf, y: inf },
        low: Point { x: -inf, y: -inf },
    }
}

// --- quad_point_ops (spgquadtreeproc.c) ---

pub struct QuadPoint;

/// `getAxisSide`.
fn axis_side(tst: f64, centroid: f64) -> Result<i32> {
    Ok(if fp_eq(tst, centroid) {
        0
    } else if fp_gt(tst, centroid) || tst > centroid {
        1
    } else if fp_lt(tst, centroid) || tst < centroid {
        -1
    } else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "getQuadrant: impossible case"
        ));
    })
}

/// `getQuadrant` (1-based).
fn quadrant(c: Point, t: Point) -> Result<usize> {
    use crate::geo::{point_above, point_below, point_horiz, point_left, point_right, point_vert};
    if (point_above(t, c) || point_horiz(t, c)) && (point_right(t, c) || point_vert(t, c)) {
        return Ok(1);
    }
    if point_below(t, c) && (point_right(t, c) || point_vert(t, c)) {
        return Ok(2);
    }
    if (point_below(t, c) || point_horiz(t, c)) && point_left(t, c) {
        return Ok(3);
    }
    if point_above(t, c) && point_left(t, c) {
        return Ok(4);
    }
    let xside = axis_side(t.x, c.x)?;
    let yside = axis_side(t.y, c.y)?;
    Ok(if xside >= 0 {
        if yside >= 0 { 1 } else { 2 }
    } else if yside <= 0 {
        3
    } else {
        4
    })
}

/// `getQuadrantArea`.
fn quadrant_area(b: &GeoBox, c: Point, q: usize) -> GeoBox {
    match q {
        1 => GeoBox {
            high: b.high,
            low: c,
        },
        2 => GeoBox {
            high: Point {
                x: b.high.x,
                y: c.y,
            },
            low: Point { x: c.x, y: b.low.y },
        },
        3 => GeoBox {
            high: c,
            low: b.low,
        },
        _ => GeoBox {
            high: Point {
                x: c.x,
                y: b.high.y,
            },
            low: Point { x: b.low.x, y: c.y },
        },
    }
}

fn traversal_box(i: &InnerIn) -> GeoBox {
    match i.traversal {
        Some(t) if i.level != 0 => gbox(t),
        _ => inf_box(),
    }
}

impl SpgOpclass for QuadPoint {
    fn config(&self) -> Config {
        Config {
            prefix: Some(POINT),
            label: None,
            leaf_type: None,
            can_return: true,
            long_values_ok: false,
        }
    }

    fn choose(&self, i: &ChooseIn) -> Result<Choose> {
        let node = if i.all_the_same {
            0
        } else {
            quadrant(point(i.prefix.unwrap()), point(i.datum))? - 1
        };
        Ok(Choose::Match {
            node,
            level_add: 0,
            rest: i.datum.clone(),
        })
    }

    fn picksplit(&self, datums: &[Datum], _level: u32) -> Result<PickSplit> {
        let mut c = Point { x: 0.0, y: 0.0 };
        for d in datums {
            let p = point(d);
            c.x += p.x;
            c.y += p.y;
        }
        c.x /= datums.len() as f64;
        c.y /= datums.len() as f64;
        Ok(PickSplit {
            prefix: Some(c.datum()),
            n_nodes: 4,
            labels: None,
            map: (datums.iter())
                .map(|d| Ok(quadrant(c, point(d))? - 1))
                .collect::<Result<_>>()?,
            leaf_datums: datums.to_vec(),
        })
    }

    fn inner_consistent(&self, i: &InnerIn) -> Result<Vec<InnerNode>> {
        use crate::geo::{box_contain_pt, point_above, point_below, point_left, point_right};
        let c = point(i.prefix.unwrap());
        let ordered = !i.orderbys.is_empty();
        let bbox = if ordered { traversal_box(i) } else { inf_box() };
        let node = |n: usize, level_add: u32, area: Option<GeoBox>| -> Result<InnerNode> {
            let (traversal, distances) = match area {
                Some(b) => {
                    let d = b.datum();
                    let dist = key_orderbys_distances(&d, false, i.orderbys)?;
                    (Some(d), Some(dist))
                }
                None => (None, None),
            };
            Ok(InnerNode {
                node: n,
                level_add,
                reconstructed: None,
                traversal,
                distances,
            })
        };
        if i.all_the_same {
            return (0..i.n_nodes)
                .map(|n| node(n, 0, ordered.then_some(bbox)))
                .collect();
        }
        let mut which: u32 = 0b11110;
        for k in i.keys {
            let q = &k.arg;
            match k.strategy {
                RT_LEFT => {
                    if point_right(c, point(q)) {
                        which &= (1 << 3) | (1 << 4);
                    }
                }
                RT_RIGHT => {
                    if point_left(c, point(q)) {
                        which &= (1 << 1) | (1 << 2);
                    }
                }
                RT_SAME => which &= 1 << quadrant(c, point(q))?,
                RT_BELOW | RT_OLD_BELOW => {
                    if point_above(c, point(q)) {
                        which &= (1 << 2) | (1 << 3);
                    }
                }
                RT_ABOVE | RT_OLD_ABOVE => {
                    if point_below(c, point(q)) {
                        which &= (1 << 1) | (1 << 4);
                    }
                }
                RT_CONTAINED_BY => {
                    let b = gbox(q);
                    if !box_contain_pt(b, c) {
                        let mut r = 0;
                        let mut p = b.low;
                        r |= 1 << quadrant(c, p)?;
                        p.y = b.high.y;
                        r |= 1 << quadrant(c, p)?;
                        p = b.high;
                        r |= 1 << quadrant(c, p)?;
                        p.y = b.low.y;
                        r |= 1 << quadrant(c, p)?;
                        which &= r;
                    }
                }
                s => return Err(bad_strategy(s)),
            }
            if which == 0 {
                break;
            }
        }
        (1..=4)
            .filter(|q| which & (1 << q) != 0)
            .map(|q| node(q - 1, 1, ordered.then(|| quadrant_area(&bbox, c, q))))
            .collect()
    }

    fn leaf_consistent(&self, i: &LeafIn) -> Result<LeafOut> {
        point_leaf_consistent(i)
    }
}

/// `spg_quad_leaf_consistent` (kd_point_ops uses it too).
fn point_leaf_consistent(i: &LeafIn) -> Result<LeafOut> {
    use crate::geo::{box_contain_pt, point_above, point_below, point_eq, point_left, point_right};
    let d = point(i.leaf);
    let mut res = true;
    for k in i.keys {
        let q = &k.arg;
        res = match k.strategy {
            RT_LEFT => point_left(d, point(q)),
            RT_RIGHT => point_right(d, point(q)),
            RT_SAME => point_eq(d, point(q)),
            RT_BELOW | RT_OLD_BELOW => point_below(d, point(q)),
            RT_ABOVE | RT_OLD_ABOVE => point_above(d, point(q)),
            RT_CONTAINED_BY => box_contain_pt(gbox(q), d),
            s => return Err(bad_strategy(s)),
        };
        if !res {
            break;
        }
    }
    let distances = if res && !i.orderbys.is_empty() {
        Some(key_orderbys_distances(i.leaf, true, i.orderbys)?)
    } else {
        None
    };
    Ok(LeafOut {
        matches: res,
        recheck: false,
        leaf_value: Some(i.leaf.clone()),
        distances,
        recheck_distances: false,
    })
}

// --- kd_point_ops (spgkdtreeproc.c) ---

pub struct KdPoint;

fn kd_all_the_same() -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "allTheSame should not occur for k-d trees"
    )
}

impl SpgOpclass for KdPoint {
    fn config(&self) -> Config {
        Config {
            prefix: Some(FLOAT8),
            label: None,
            leaf_type: None,
            can_return: true,
            long_values_ok: false,
        }
    }

    fn choose(&self, i: &ChooseIn) -> Result<Choose> {
        if i.all_the_same {
            return Err(kd_all_the_same());
        }
        let coord = i.prefix.unwrap().as_f64();
        let p = point(i.datum);
        let tst = if !i.level.is_multiple_of(2) { p.x } else { p.y };
        // getSide > 0: coord > tstcoord
        Ok(Choose::Match {
            node: if coord > tst { 0 } else { 1 },
            level_add: 1,
            rest: i.datum.clone(),
        })
    }

    fn picksplit(&self, datums: &[Datum], level: u32) -> Result<PickSplit> {
        let xs = !level.is_multiple_of(2);
        let mut sorted: Vec<(Point, usize)> = datums
            .iter()
            .enumerate()
            .map(|(i, d)| (point(d), i))
            .collect();
        let key = |p: &Point| if xs { p.x } else { p.y };
        crate::tsearch::pg_qsort(&mut sorted, &mut |a, b| {
            let (a, b) = (key(&a.0), key(&b.0));
            if a == b {
                0
            } else if a > b {
                1
            } else {
                -1
            }
        });
        let middle = datums.len() >> 1;
        let coord = key(&sorted[middle].0);
        let mut map = vec![0; datums.len()];
        for (i, (_, n)) in sorted.iter().enumerate() {
            map[*n] = if i < middle { 0 } else { 1 };
        }
        Ok(PickSplit {
            prefix: Some(Datum::from_f64(coord)),
            n_nodes: 2,
            labels: None,
            map,
            leaf_datums: datums.to_vec(),
        })
    }

    fn inner_consistent(&self, i: &InnerIn) -> Result<Vec<InnerNode>> {
        let coord = i.prefix.unwrap().as_f64();
        if i.all_the_same {
            return Err(kd_all_the_same());
        }
        let xs = !i.level.is_multiple_of(2);
        let mut which: u32 = 0b110;
        for k in i.keys {
            let q = &k.arg;
            match k.strategy {
                RT_LEFT => {
                    if xs && fp_lt(point(q).x, coord) {
                        which &= 1 << 1;
                    }
                }
                RT_RIGHT => {
                    if xs && fp_gt(point(q).x, coord) {
                        which &= 1 << 2;
                    }
                }
                RT_SAME => {
                    let p = point(q);
                    let v = if xs { p.x } else { p.y };
                    if fp_lt(v, coord) {
                        which &= 1 << 1;
                    } else if fp_gt(v, coord) {
                        which &= 1 << 2;
                    }
                }
                RT_BELOW | RT_OLD_BELOW => {
                    if !xs && fp_lt(point(q).y, coord) {
                        which &= 1 << 1;
                    }
                }
                RT_ABOVE | RT_OLD_ABOVE => {
                    if !xs && fp_gt(point(q).y, coord) {
                        which &= 1 << 2;
                    }
                }
                RT_CONTAINED_BY => {
                    let b = gbox(q);
                    let (hi, lo) = if xs {
                        (b.high.x, b.low.x)
                    } else {
                        (b.high.y, b.low.y)
                    };
                    if fp_lt(hi, coord) {
                        which &= 1 << 1;
                    } else if fp_gt(lo, coord) {
                        which &= 1 << 2;
                    }
                }
                s => return Err(bad_strategy(s)),
            }
            if which == 0 {
                break;
            }
        }
        let mut boxes = None;
        if which != 0 && !i.orderbys.is_empty() {
            let area = traversal_box(i);
            let (mut b0, mut b1) = (area, area);
            if xs {
                b0.high.x = coord;
                b1.low.x = coord;
            } else {
                b0.high.y = coord;
                b1.low.y = coord;
            }
            boxes = Some([b0, b1]);
        }
        let mut out = Vec::new();
        for n in 1..=2 {
            if which & (1 << n) == 0 {
                continue;
            }
            let (traversal, distances) = match &boxes {
                Some(bs) => {
                    let d = bs[n - 1].datum();
                    let dist = key_orderbys_distances(&d, false, i.orderbys)?;
                    (Some(d), Some(dist))
                }
                None => (None, None),
            };
            out.push(InnerNode {
                node: n - 1,
                level_add: 1,
                reconstructed: None,
                traversal,
                distances,
            });
        }
        Ok(out)
    }

    fn leaf_consistent(&self, i: &LeafIn) -> Result<LeafOut> {
        point_leaf_consistent(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, y: f64) -> Datum {
        Point { x, y }.datum()
    }

    #[test]
    fn quad_picksplit_quadrants() {
        let d = [p(0.0, 0.0), p(10.0, 10.0), p(10.0, 0.0), p(0.0, 10.0)];
        let s = QuadPoint.picksplit(&d, 0).unwrap();
        assert_eq!(point(s.prefix.as_ref().unwrap()), Point { x: 5.0, y: 5.0 });
        assert_eq!(s.map, vec![2, 0, 1, 3]);
    }

    #[test]
    fn kd_picksplit_median() {
        let d = [p(3.0, 1.0), p(1.0, 2.0), p(2.0, 3.0)];
        let s = KdPoint.picksplit(&d, 1).unwrap();
        assert_eq!(s.prefix.unwrap().as_f64(), 2.0);
        assert_eq!(s.map, vec![1, 0, 1]);
    }
}
