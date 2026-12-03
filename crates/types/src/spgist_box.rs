//! SP-GiST box_ops and poly_ops: a quad tree over boxes seen as 4-D points
//! (src/backend/utils/adt/geo_spgist.c). poly_ops indexes each polygon's
//! bounding box. The traversal value is a `RectBox`, 8 float8s.

use crate::geo::{self, GeoBox, Point, Polygon, fp_ge, fp_gt, fp_le, fp_lt};
use crate::spgist::{
    Choose, ChooseIn, Config, InnerIn, InnerNode, Key, LeafIn, LeafOut, PickSplit, SpgOpclass,
    SpgType, key_orderbys_distances,
};
use crate::spgist::{
    RT_ABOVE, RT_BELOW, RT_CONTAINED_BY, RT_CONTAINS, RT_LEFT, RT_OVER_ABOVE, RT_OVER_BELOW,
    RT_OVER_LEFT, RT_OVER_RIGHT, RT_OVERLAP, RT_RIGHT, RT_SAME,
};
use crate::{Datum, Oid, Result};
use errors::{error, sqlstate};

const BOXOID: Oid = 603;
const POLYGONOID: Oid = 604;
const BOX: SpgType = SpgType {
    len: 32,
    byval: false,
    short: false,
};

/// `RangeBox`: [left.low, left.high, right.low, right.high].
type RangeBox = [f64; 4];
/// `RectBox`: the x and y `RangeBox`es.
type RectBox = [RangeBox; 2];

fn gbox(d: &Datum) -> GeoBox {
    GeoBox::from_bytes(d.as_bytes())
}

/// `getQuadrant`.
fn quadrant(c: &GeoBox, b: &GeoBox) -> usize {
    (usize::from(b.low.x > c.low.x) << 3)
        | (usize::from(b.high.x > c.high.x) << 2)
        | (usize::from(b.low.y > c.low.y) << 1)
        | usize::from(b.high.y > c.high.y)
}

/// `getRangeBox`.
fn range_box(b: &GeoBox) -> RangeBox {
    [b.low.x, b.high.x, b.low.y, b.high.y]
}

fn rect_datum(r: &RectBox) -> Datum {
    Datum::from_bytes(
        r.iter()
            .flatten()
            .flat_map(|f| f.to_le_bytes())
            .collect::<Vec<u8>>(),
    )
}

fn rect_of(d: &Datum) -> RectBox {
    let b = d.as_bytes();
    let f = |i: usize| f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
    [[f(0), f(1), f(2), f(3)], [f(4), f(5), f(6), f(7)]]
}

/// `nextRectBox`.
fn next_rect(r: &RectBox, c: &RangeBox, q: usize) -> RectBox {
    let mut n = *r;
    let mut set = |bit: usize, rb: usize, low: usize, v: f64| {
        // bit set: raise the lower bound, else lower the upper one
        n[rb][low + usize::from(q & bit == 0)] = v;
    };
    set(8, 0, 0, c[0]);
    set(4, 0, 2, c[1]);
    set(2, 1, 0, c[2]);
    set(1, 1, 2, c[3]);
    n
}

fn overlap2d(r: &RangeBox, lo: f64, hi: f64) -> bool {
    fp_ge(r[3], lo) && fp_le(r[0], hi)
}
fn contain2d(r: &RangeBox, lo: f64, hi: f64) -> bool {
    fp_ge(r[3], hi) && fp_le(r[0], lo)
}
fn contained2d(r: &RangeBox, lo: f64, hi: f64) -> bool {
    fp_le(r[0], hi) && fp_ge(r[1], lo) && fp_le(r[2], hi) && fp_ge(r[3], lo)
}
fn lower2d(r: &RangeBox, lo: f64) -> bool {
    fp_lt(r[0], lo) && fp_lt(r[2], lo)
}
fn over_lower2d(r: &RangeBox, hi: f64) -> bool {
    fp_le(r[0], hi) && fp_le(r[2], hi)
}
fn higher2d(r: &RangeBox, hi: f64) -> bool {
    fp_gt(r[1], hi) && fp_gt(r[3], hi)
}
fn over_higher2d(r: &RangeBox, lo: f64) -> bool {
    fp_ge(r[1], lo) && fp_ge(r[3], lo)
}

/// `pointToRectBoxDistance`.
fn point_rect_distance(p: Point, r: &RectBox) -> f64 {
    let d = |v: f64, rb: &RangeBox| {
        if v < rb[0] {
            rb[0] - v
        } else if v > rb[3] {
            v - rb[3]
        } else {
            0.0
        }
    };
    d(p.x, &r[0]).hypot(d(p.y, &r[1]))
}

fn inf_rect() -> RectBox {
    let i = f64::INFINITY;
    [[-i, i, -i, i]; 2]
}

/// `is_bounding_box_test_exact`.
fn bbox_test_exact(s: u16) -> bool {
    matches!(
        s,
        RT_LEFT
            | RT_OVER_LEFT
            | RT_OVER_RIGHT
            | RT_RIGHT
            | RT_OVER_BELOW
            | RT_BELOW
            | RT_ABOVE
            | RT_OVER_ABOVE
    )
}

/// `spg_box_quad_get_scankey_bbox`.
fn scankey_bbox(k: &Key, recheck: &mut bool) -> Result<GeoBox> {
    match k.subtype {
        BOXOID => Ok(gbox(&k.arg)),
        POLYGONOID => {
            if !bbox_test_exact(k.strategy) {
                *recheck = true;
            }
            Ok(Polygon::from_bytes(k.arg.as_bytes()).boundbox)
        }
        t => Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unrecognized scankey subtype: %d", t as i32
        )),
    }
}

fn bad_strategy(s: u16) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized strategy: %d", s as i32
    )
}

/// box_ops (`spg_box_quad_*`), or poly_ops (`spg_bbox_quad_config`,
/// `spg_poly_quad_compress`) when `poly`.
pub struct BoxQuad {
    pub poly: bool,
}

impl SpgOpclass for BoxQuad {
    fn config(&self) -> Config {
        Config {
            prefix: Some(BOX),
            label: None,
            leaf_type: self.poly.then_some(BOXOID),
            can_return: !self.poly,
            long_values_ok: false,
        }
    }

    fn compress(&self, v: &Datum) -> Result<Option<Datum>> {
        Ok(self
            .poly
            .then(|| Polygon::from_bytes(v.as_bytes()).boundbox.datum()))
    }

    fn choose(&self, i: &ChooseIn) -> Result<Choose> {
        let node = if i.all_the_same {
            0
        } else {
            quadrant(&gbox(i.prefix.unwrap()), &gbox(i.leaf_datum))
        };
        Ok(Choose::Match {
            node,
            level_add: 0,
            rest: i.leaf_datum.clone(),
        })
    }

    fn picksplit(&self, datums: &[Datum], _level: u32) -> Result<PickSplit> {
        let boxes: Vec<GeoBox> = datums.iter().map(gbox).collect();
        let median = |f: &dyn Fn(&GeoBox) -> f64| {
            let mut v: Vec<f64> = boxes.iter().map(f).collect();
            crate::tsearch::pg_qsort(&mut v, &mut |a, b| {
                if a == b {
                    0
                } else if a > b {
                    1
                } else {
                    -1
                }
            });
            v[v.len() / 2]
        };
        let c = GeoBox {
            low: Point {
                x: median(&|b| b.low.x),
                y: median(&|b| b.low.y),
            },
            high: Point {
                x: median(&|b| b.high.x),
                y: median(&|b| b.high.y),
            },
        };
        Ok(PickSplit {
            prefix: Some(c.datum()),
            n_nodes: 16,
            labels: None,
            map: boxes.iter().map(|b| quadrant(&c, b)).collect(),
            leaf_datums: datums.to_vec(),
        })
    }

    fn inner_consistent(&self, i: &InnerIn) -> Result<Vec<InnerNode>> {
        let rect = i.traversal.map_or_else(inf_rect, rect_of);
        let dists = |r: &RectBox| -> Option<Vec<f64>> {
            (!i.orderbys.is_empty()).then(|| {
                (i.orderbys.iter())
                    .map(|o| point_rect_distance(Point::from_bytes(o.arg.as_bytes()), r))
                    .collect()
            })
        };
        if i.all_the_same {
            // no traversal values: the children start from the whole plane
            return Ok((0..i.n_nodes)
                .map(|n| InnerNode {
                    node: n,
                    level_add: 0,
                    reconstructed: None,
                    traversal: None,
                    distances: dists(&rect),
                })
                .collect());
        }
        let c = range_box(&gbox(i.prefix.unwrap()));
        let mut ignore = false;
        let queries = (i.keys.iter())
            .map(|k| scankey_bbox(k, &mut ignore).map(|b| range_box(&b)))
            .collect::<Result<Vec<_>>>()?;
        let mut out = Vec::new();
        for q in 0..i.n_nodes {
            let n = next_rect(&rect, &c, q);
            let mut flag = true;
            for (k, qb) in i.keys.iter().zip(&queries) {
                let [x, y] = &n;
                flag = match k.strategy {
                    RT_OVERLAP => overlap2d(x, qb[0], qb[1]) && overlap2d(y, qb[2], qb[3]),
                    RT_CONTAINS => contain2d(x, qb[0], qb[1]) && contain2d(y, qb[2], qb[3]),
                    RT_SAME | RT_CONTAINED_BY => {
                        contained2d(x, qb[0], qb[1]) && contained2d(y, qb[2], qb[3])
                    }
                    RT_LEFT => lower2d(x, qb[0]),
                    RT_OVER_LEFT => over_lower2d(x, qb[1]),
                    RT_RIGHT => higher2d(x, qb[1]),
                    RT_OVER_RIGHT => over_higher2d(x, qb[0]),
                    RT_ABOVE => higher2d(y, qb[3]),
                    RT_OVER_ABOVE => over_higher2d(y, qb[2]),
                    RT_BELOW => lower2d(y, qb[2]),
                    RT_OVER_BELOW => over_lower2d(y, qb[3]),
                    s => return Err(bad_strategy(s)),
                };
                if !flag {
                    break;
                }
            }
            if flag {
                out.push(InnerNode {
                    node: q,
                    level_add: 0,
                    reconstructed: None,
                    traversal: Some(rect_datum(&n)),
                    distances: dists(&n),
                });
            }
        }
        Ok(out)
    }

    fn leaf_consistent(&self, i: &LeafIn) -> Result<LeafOut> {
        let leaf = gbox(i.leaf);
        let mut recheck = false;
        let mut flag = true;
        for k in i.keys {
            let q = scankey_bbox(k, &mut recheck)?;
            flag = match k.strategy {
                RT_OVERLAP => geo::box_overlap(leaf, q),
                RT_CONTAINS => geo::box_contain(leaf, q),
                RT_CONTAINED_BY => geo::box_contained(leaf, q),
                RT_SAME => geo::box_same(leaf, q),
                RT_LEFT => geo::box_left(leaf, q),
                RT_OVER_LEFT => geo::box_overleft(leaf, q),
                RT_RIGHT => geo::box_right(leaf, q),
                RT_OVER_RIGHT => geo::box_overright(leaf, q),
                RT_ABOVE => geo::box_above(leaf, q),
                RT_OVER_ABOVE => geo::box_overabove(leaf, q),
                RT_BELOW => geo::box_below(leaf, q),
                RT_OVER_BELOW => geo::box_overbelow(leaf, q),
                s => return Err(bad_strategy(s)),
            };
            if !flag {
                break;
            }
        }
        let distances = if flag && !i.orderbys.is_empty() {
            Some(key_orderbys_distances(i.leaf, false, i.orderbys)?)
        } else {
            None
        };
        Ok(LeafOut {
            matches: flag,
            recheck,
            leaf_value: i.return_data.then(|| i.leaf.clone()),
            // poly_ops orders by dist_polyp from the bounding box
            recheck_distances: distances.is_some() && self.poly,
            distances,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_rect_bounds() {
        let r = next_rect(&inf_rect(), &[1.0, 2.0, 3.0, 4.0], 0b1010);
        let i = f64::INFINITY;
        assert_eq!(r, [[1.0, i, -i, 2.0], [3.0, i, -i, 4.0]]);
        assert_eq!(rect_of(&rect_datum(&r)), r);
        let c = GeoBox {
            low: Point { x: 0.0, y: 0.0 },
            high: Point { x: 1.0, y: 1.0 },
        };
        let b = GeoBox {
            low: Point { x: 0.5, y: -1.0 },
            high: Point { x: 2.0, y: 0.5 },
        };
        assert_eq!(quadrant(&c, &b), 0b1100);
    }
}
