//! SP-GiST range_ops: a quad tree over ranges seen as points (lower bound,
//! upper bound), with a special node for empty ranges
//! (src/backend/utils/adt/rangetypes_spgist.c).

use crate::gist::RangeType;
use crate::range::{self as rg, Bound, Range, RangeInfo};
use crate::spgist::{
    Choose, ChooseIn, Config, InnerIn, InnerNode, Key, LeafIn, LeafOut, PickSplit, SpgOpclass,
    SpgType,
};
use crate::{Datum, Result};
use errors::{error, sqlstate};

// rangetypes.h RANGESTRAT_*
const BEFORE: u16 = 1;
const OVERLEFT: u16 = 2;
const OVERLAPS: u16 = 3;
const OVERRIGHT: u16 = 4;
const AFTER: u16 = 5;
const CONTAINS: u16 = 7;
const CONTAINED_BY: u16 = 8;
const CONTAINS_ELEM: u16 = 16;
const ADJACENT: u16 = 6;
const EQ: u16 = 18;

const ANYRANGE: SpgType = SpgType {
    len: -1,
    byval: false,
    short: false,
};

pub struct RangeQuad {
    pub t: RangeType,
}

fn bad_strategy(s: u16) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "unrecognized range strategy: %d", s as i32
    )
}

fn dec(d: &Datum, i: &RangeInfo) -> Result<Range> {
    Range::decode(d.as_bytes(), i)
}

fn is_empty(d: &Datum) -> bool {
    rg::range_flags(d.as_bytes()) & rg::RANGE_EMPTY != 0
}

/// `getQuadrant`: 1..=4, or 5 for an empty range.
fn quadrant(i: &RangeInfo, centroid: &Range, tst: &Range) -> Result<usize> {
    if tst.empty {
        return Ok(5);
    }
    let l = rg::cmp_bounds(i, &tst.lower, &centroid.lower)? >= 0;
    let u = rg::cmp_bounds(i, &tst.upper, &centroid.upper)? >= 0;
    Ok(match (l, u) {
        (true, true) => 1,
        (true, false) => 2,
        (false, false) => 3,
        (false, true) => 4,
    })
}

/// `adjacent_cmp_bounds`.
fn adjacent_cmp_bounds(i: &RangeInfo, arg: &Bound, centroid: &Bound) -> Result<i32> {
    let cmp = rg::cmp_bounds(i, arg, centroid)?;
    Ok(if centroid.lower {
        if cmp < 0 && !rg::bounds_adjacent(i, arg.clone(), centroid.clone())? {
            -1
        } else {
            1
        }
    } else if cmp <= 0 {
        -1
    } else {
        1
    })
}

/// `adjacent_inner_consistent`.
fn adjacent_inner_consistent(
    i: &RangeInfo,
    arg: &Bound,
    centroid: &Bound,
    prev: Option<&Bound>,
) -> Result<i32> {
    if let Some(prev) = prev {
        let prevcmp = adjacent_cmp_bounds(i, arg, prev)?;
        let cmp = rg::cmp_bounds(i, centroid, prev)?;
        if (prevcmp < 0 && cmp >= 0) || (prevcmp > 0 && cmp < 0) {
            return Ok(0);
        }
    }
    adjacent_cmp_bounds(i, arg, centroid)
}

impl RangeQuad {
    fn inner(&self, i: &RangeInfo, inp: &InnerIn) -> Result<Vec<InnerNode>> {
        let mut need_previous = false;
        let which: u32 = match inp.prefix {
            None => {
                let mut which = 0b110;
                for k in inp.keys {
                    let empty = k.strategy != CONTAINS_ELEM && is_empty(&k.arg);
                    match k.strategy {
                        BEFORE | OVERLEFT | OVERLAPS | OVERRIGHT | AFTER | ADJACENT => {
                            which = if empty { 0 } else { which & 0b100 }
                        }
                        CONTAINS => {
                            if !empty {
                                which &= 0b100;
                            }
                        }
                        CONTAINED_BY => {
                            if empty {
                                which &= 0b010;
                            }
                        }
                        CONTAINS_ELEM => which &= 0b100,
                        EQ => which &= if empty { 0b010 } else { 0b100 },
                        s => return Err(bad_strategy(s)),
                    }
                    if which == 0 {
                        break;
                    }
                }
                which
            }
            Some(p) => {
                let centroid = dec(p, i)?;
                let mut which: u32 = 0b111110;
                for k in inp.keys {
                    which = self.key_which(i, k, p, &centroid, inp, which, &mut need_previous)?;
                    if which == 0 {
                        break;
                    }
                }
                which
            }
        };
        let mut out = Vec::new();
        for n in 1..=inp.n_nodes {
            if which & (1 << n) != 0 {
                out.push(InnerNode {
                    node: n - 1,
                    level_add: 0,
                    reconstructed: None,
                    // the previous centroid, for adjacent searches
                    traversal: if need_previous {
                        inp.prefix.cloned()
                    } else {
                        None
                    },
                    distances: None,
                });
            }
        }
        Ok(out)
    }

    /// One scan key's restriction of the quadrants still to visit.
    #[allow(clippy::too_many_arguments)]
    fn key_which(
        &self,
        i: &RangeInfo,
        k: &Key,
        _prefix: &Datum,
        centroid: &Range,
        inp: &InnerIn,
        mut which: u32,
        need_previous: &mut bool,
    ) -> Result<u32> {
        let (cl, cu) = (&centroid.lower, &centroid.upper);
        let mut strategy = k.strategy;
        let (lower, upper, empty, range);
        if strategy == CONTAINS_ELEM {
            lower = Bound {
                val: k.arg.clone(),
                infinite: false,
                inclusive: true,
                lower: true,
            };
            upper = Bound {
                lower: false,
                ..lower.clone()
            };
            empty = false;
            range = None;
            strategy = CONTAINS;
        } else {
            let r = dec(&k.arg, i)?;
            (lower, upper, empty) = (r.lower.clone(), r.upper.clone(), r.empty);
            range = Some(r);
        }
        let (mut min_lower, mut max_lower, mut min_upper, mut max_upper) = (None, None, None, None);
        let mut inclusive = true;
        let mut strict_empty = true;
        match strategy {
            BEFORE => {
                max_upper = Some(&lower);
                inclusive = false;
            }
            OVERLEFT => max_upper = Some(&upper),
            OVERLAPS => {
                max_lower = Some(&upper);
                min_upper = Some(&lower);
            }
            OVERRIGHT => min_lower = Some(&lower),
            AFTER => {
                min_lower = Some(&upper);
                inclusive = false;
            }
            ADJACENT => {
                if !empty {
                    let prev = match inp.traversal {
                        Some(p) => Some(dec(p, i)?),
                        None => None,
                    };
                    let cmp =
                        adjacent_inner_consistent(i, &lower, cu, prev.as_ref().map(|p| &p.upper))?;
                    let which1 = if cmp > 0 {
                        0b10010
                    } else if cmp < 0 {
                        0b01100
                    } else {
                        0
                    };
                    let cmp =
                        adjacent_inner_consistent(i, &upper, cl, prev.as_ref().map(|p| &p.lower))?;
                    let which2 = if cmp > 0 {
                        0b00110
                    } else if cmp < 0 {
                        0b11000
                    } else {
                        0
                    };
                    which &= which1 | which2;
                    *need_previous = true;
                }
            }
            CONTAINS => {
                strict_empty = false;
                if !empty {
                    which &= 0b11110;
                    max_lower = Some(&lower);
                    min_upper = Some(&upper);
                }
            }
            CONTAINED_BY => {
                strict_empty = false;
                if empty {
                    which &= 1 << 5;
                } else {
                    min_lower = Some(&lower);
                    max_upper = Some(&upper);
                }
            }
            EQ => {
                strict_empty = false;
                which &= 1 << quadrant(i, centroid, range.as_ref().unwrap())?;
            }
            s => return Err(bad_strategy(s)),
        }
        if strict_empty {
            if empty {
                return Ok(0);
            }
            which &= 0b11110;
        }
        if let Some(b) = min_lower
            && rg::cmp_bounds(i, cl, b)? <= 0
        {
            which &= 0b100110;
        }
        if let Some(b) = max_lower {
            let cmp = rg::cmp_bounds(i, cl, b)?;
            if cmp > 0 || (!inclusive && cmp == 0) {
                which &= 0b111000;
            }
        }
        if let Some(b) = min_upper
            && rg::cmp_bounds(i, cu, b)? <= 0
        {
            which &= 0b110010;
        }
        if let Some(b) = max_upper {
            let cmp = rg::cmp_bounds(i, cu, b)?;
            if cmp > 0 || (!inclusive && cmp == 0) {
                which &= 0b101100;
            }
        }
        Ok(which)
    }
}

impl SpgOpclass for RangeQuad {
    fn config(&self) -> Config {
        Config {
            prefix: Some(ANYRANGE),
            label: None,
            leaf_type: None,
            can_return: true,
            long_values_ok: false,
        }
    }

    fn choose(&self, i: &ChooseIn) -> Result<Choose> {
        let m = |node, level_add| Choose::Match {
            node,
            level_add,
            rest: i.datum.clone(),
        };
        if i.all_the_same {
            return Ok(m(0, 0));
        }
        let Some(p) = i.prefix else {
            return Ok(m(usize::from(!is_empty(i.datum)), 1));
        };
        let q = self
            .t
            .with(|t| quadrant(t, &dec(p, t)?, &dec(i.datum, t)?))?;
        Ok(m(q - 1, 1))
    }

    fn picksplit(&self, datums: &[Datum], level: u32) -> Result<PickSplit> {
        self.t.with(|t| {
            let (mut lowers, mut uppers) = (Vec::new(), Vec::new());
            for d in datums {
                let r = dec(d, t)?;
                if !r.empty {
                    lowers.push(r.lower);
                    uppers.push(r.upper);
                }
            }
            if lowers.is_empty() {
                return Ok(PickSplit {
                    prefix: None,
                    n_nodes: 2,
                    labels: None,
                    map: vec![0; datums.len()],
                    leaf_datums: datums.to_vec(),
                });
            }
            let mut err = None;
            let mut sort = |v: &mut Vec<Bound>| {
                crate::tsearch::pg_qsort(v, &mut |a, b| {
                    rg::cmp_bounds(t, a, b).unwrap_or_else(|e| {
                        err.get_or_insert(e);
                        0
                    })
                })
            };
            sort(&mut lowers);
            sort(&mut uppers);
            if let Some(e) = err {
                return Err(e);
            }
            let n = lowers.len() / 2;
            let centroid = rg::serialize(t, lowers[n].clone(), uppers[n].clone(), false)?;
            let map = datums
                .iter()
                .map(|d| Ok(quadrant(t, &centroid, &dec(d, t)?)? - 1))
                .collect::<Result<Vec<_>>>()?;
            Ok(PickSplit {
                prefix: Some(centroid.encode(t)),
                n_nodes: if level == 0 { 5 } else { 4 },
                labels: None,
                map,
                leaf_datums: datums.to_vec(),
            })
        })
    }

    fn inner_consistent(&self, i: &InnerIn) -> Result<Vec<InnerNode>> {
        if i.all_the_same {
            return Ok((0..i.n_nodes)
                .map(|node| InnerNode {
                    node,
                    level_add: 0,
                    reconstructed: None,
                    traversal: None,
                    distances: None,
                })
                .collect());
        }
        self.t.with(|t| self.inner(t, i))
    }

    fn leaf_consistent(&self, i: &LeafIn) -> Result<LeafOut> {
        let matches = self.t.with(|t| {
            let leaf = dec(i.leaf, t)?;
            for k in i.keys {
                let res = if k.strategy == CONTAINS_ELEM {
                    rg::range_contains_elem(t, &leaf, &k.arg)?
                } else {
                    let q = dec(&k.arg, t)?;
                    match k.strategy {
                        BEFORE => rg::range_before(t, &leaf, &q)?,
                        OVERLEFT => rg::range_overleft(t, &leaf, &q)?,
                        OVERLAPS => rg::range_overlaps(t, &leaf, &q)?,
                        OVERRIGHT => rg::range_overright(t, &leaf, &q)?,
                        AFTER => rg::range_after(t, &leaf, &q)?,
                        ADJACENT => rg::range_adjacent(t, &leaf, &q)?,
                        CONTAINS => rg::range_contains(t, &leaf, &q)?,
                        CONTAINED_BY => rg::range_contains(t, &q, &leaf)?,
                        EQ => rg::range_eq(t, &leaf, &q)?,
                        s => return Err(bad_strategy(s)),
                    }
                };
                if !res {
                    return Ok(false);
                }
            }
            Ok(true)
        })?;
        Ok(LeafOut {
            matches,
            recheck: false,
            leaf_value: Some(i.leaf.clone()),
            ..Default::default()
        })
    }
}
