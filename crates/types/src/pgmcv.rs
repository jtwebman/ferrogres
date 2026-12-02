//! `pg_mcv_list`'s stored byte format
//! (src/backend/statistics/mcv.c `statext_mcv_serialize`/`deserialize`).

use crate::pgstats::STATS_MAX_DIMENSIONS;
use crate::{Datum, Oid, PgError, Result};
use errors::{args, sqlstate};
use std::cmp::Ordering;

const MCV_MAGIC: u32 = 0xE1A651C2;
const TYPE_BASIC: u32 = 1;
/// `STATS_MCVLIST_MAX_ITEMS` (`MAX_STATISTICS_TARGET`).
pub const MCVLIST_MAX_ITEMS: usize = 10000;
/// `sizeof(DimensionInfo)`: four ints and a bool, padded.
const DIM_INFO: usize = 20;
/// Bytes before the type OIDs: magic, type, nitems, ndimensions.
const HEADER: usize = 3 * 4 + 2;

#[derive(Clone, Debug)]
pub struct McvItem {
    pub values: Vec<Option<Datum>>,
    pub frequency: f64,
    pub base_frequency: f64,
}

#[derive(Clone, Debug)]
pub struct McvList {
    pub types: Vec<Oid>,
    pub items: Vec<McvItem>,
}

/// What `statext_mcv_serialize` needs to know about each attribute's type.
#[derive(Clone, Copy)]
pub struct McvTypeInfo {
    pub typlen: i32,
    pub typbyval: bool,
}

fn internal(msg: &'static str, a: Vec<errors::Arg>) -> PgError {
    PgError::new(errors::Severity::Error, sqlstate::INTERNAL_ERROR, msg, a)
}

fn u32_at(b: &[u8], p: usize) -> u32 {
    u32::from_le_bytes(b[p..p + 4].try_into().unwrap())
}

fn maxalign(n: usize) -> usize {
    (n + 7) & !7
}

fn item_size(ndims: usize) -> usize {
    ndims * 3 + 16
}

/// `statext_mcv_serialize`: `cmp` orders two (non-NULL) values of the
/// dimension given.
pub fn mcv_serialize(
    list: &McvList,
    info: &[McvTypeInfo],
    cmp: &mut dyn FnMut(usize, &Datum, &Datum) -> Result<Ordering>,
) -> Result<Vec<u8>> {
    let ndims = list.types.len();
    let mut uniq: Vec<Vec<Datum>> = Vec::new();
    let mut dims = Vec::new(); // (nvalues, nbytes, nbytes_aligned)
    for (d, ti) in info.iter().enumerate().take(ndims) {
        let mut vals: Vec<Datum> = list
            .items
            .iter()
            .filter_map(|i| i.values[d].clone())
            .collect();
        let mut err = None;
        vals.sort_by(|a, b| match cmp(d, a, b) {
            Ok(o) => o,
            Err(e) => {
                err.get_or_insert(e);
                Ordering::Equal
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        let mut out: Vec<Datum> = Vec::new();
        for v in vals {
            if let Some(last) = out.last()
                && cmp(d, last, &v)? == Ordering::Equal
            {
                continue;
            }
            out.push(v);
        }
        let ti = *ti;
        let (mut nbytes, mut aligned) = (0usize, 0usize);
        for v in &out {
            if ti.typbyval {
                nbytes += ti.typlen as usize;
            } else if ti.typlen > 0 {
                nbytes += ti.typlen as usize;
                aligned += maxalign(ti.typlen as usize);
            } else {
                let l = v.as_bytes().len();
                nbytes += 4 + l;
                aligned += if ti.typlen == -1 {
                    maxalign(4 + l)
                } else {
                    maxalign(l)
                };
            }
        }
        dims.push((out.len(), nbytes, aligned));
        uniq.push(out);
    }
    let mut o = Vec::new();
    o.extend(MCV_MAGIC.to_le_bytes());
    o.extend(TYPE_BASIC.to_le_bytes());
    o.extend((list.items.len() as u32).to_le_bytes());
    o.extend((ndims as i16).to_le_bytes());
    for t in &list.types {
        o.extend(t.to_le_bytes());
    }
    for (d, &(nv, nb, na)) in dims.iter().enumerate() {
        o.extend((nv as i32).to_le_bytes());
        o.extend((nb as i32).to_le_bytes());
        o.extend((na as i32).to_le_bytes());
        o.extend(info[d].typlen.to_le_bytes());
        o.extend([info[d].typbyval as u8, 0, 0, 0]);
    }
    for (d, vals) in uniq.iter().enumerate() {
        let ti = info[d];
        for v in vals {
            if ti.typbyval {
                o.extend(&v.word().to_le_bytes()[..ti.typlen as usize]);
            } else if ti.typlen > 0 {
                o.extend(&v.as_bytes()[..ti.typlen as usize]);
            } else {
                let b = v.as_bytes();
                o.extend((b.len() as u32).to_le_bytes());
                o.extend(b);
            }
        }
    }
    for it in &list.items {
        for v in &it.values {
            o.push(v.is_none() as u8);
        }
        o.extend(it.frequency.to_le_bytes());
        o.extend(it.base_frequency.to_le_bytes());
        for (d, v) in it.values.iter().enumerate() {
            let mut idx = 0u16;
            if let Some(v) = v {
                let (mut lo, mut hi) = (0, uniq[d].len());
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    match cmp(d, &uniq[d][mid], v)? {
                        Ordering::Less => lo = mid + 1,
                        _ => hi = mid,
                    }
                }
                idx = lo as u16;
            }
            o.extend(idx.to_le_bytes());
        }
    }
    Ok(o)
}

/// `statext_mcv_deserialize`. Sizes are reported with the 4-byte varlena
/// header stock counts.
pub fn mcv_deserialize(b: &[u8]) -> Result<McvList> {
    let total = b.len() + 4;
    let min = HEADER + 4;
    if total < min {
        return Err(internal(
            "invalid MCV size %zu (expected at least %zu)",
            args![total as u64, min as u64],
        ));
    }
    let (magic, ty, nitems) = (u32_at(b, 0), u32_at(b, 4), u32_at(b, 8) as usize);
    let ndims = i16::from_le_bytes([b[12], b[13]]);
    if magic != MCV_MAGIC {
        return Err(internal(
            "invalid MCV magic %u (expected %u)",
            args![magic, MCV_MAGIC],
        ));
    }
    if ty != TYPE_BASIC {
        return Err(internal(
            "invalid MCV type %u (expected %u)",
            args![ty, TYPE_BASIC],
        ));
    }
    if ndims == 0 {
        return Err(internal(
            "invalid zero-length dimension array in MCVList",
            vec![],
        ));
    } else if ndims as i32 > STATS_MAX_DIMENSIONS as i32 || ndims < 0 {
        return Err(internal(
            "invalid length (%d) dimension array in MCVList",
            args![ndims as i32],
        ));
    }
    if nitems == 0 {
        return Err(internal(
            "invalid zero-length item array in MCVList",
            vec![],
        ));
    } else if nitems > MCVLIST_MAX_ITEMS {
        return Err(internal(
            "invalid length (%u) item array in MCVList",
            args![nitems as u32],
        ));
    }
    let nd = ndims as usize;
    let mut expected = 4 + HEADER + 4 * nd + DIM_INFO * nd + nitems * item_size(nd);
    if total < expected {
        return Err(internal(
            "invalid MCV size %zu (expected %zu)",
            args![total as u64, expected as u64],
        ));
    }
    let mut p = HEADER;
    let types: Vec<Oid> = (0..nd).map(|i| u32_at(b, p + 4 * i)).collect();
    p += 4 * nd;
    let mut info = Vec::new();
    for i in 0..nd {
        let q = p + DIM_INFO * i;
        info.push((
            u32_at(b, q) as usize,
            u32_at(b, q + 12) as i32,
            b[q + 16] != 0,
        ));
        expected += u32_at(b, q + 4) as usize;
    }
    p += DIM_INFO * nd;
    if total != expected {
        return Err(internal(
            "invalid MCV size %zu (expected %zu)",
            args![total as u64, expected as u64],
        ));
    }
    let mut map: Vec<Vec<Datum>> = Vec::new();
    for &(nvalues, typlen, byval) in &info {
        let mut m = Vec::new();
        for _ in 0..nvalues {
            if byval {
                let l = typlen as usize;
                let mut w = [0u8; 8];
                w[..l].copy_from_slice(&b[p..p + l]);
                p += l;
                m.push(Datum::ByVal(u64::from_le_bytes(w)));
            } else if typlen > 0 {
                m.push(Datum::from_bytes(b[p..p + typlen as usize].to_vec()));
                p += typlen as usize;
            } else {
                let l = u32_at(b, p) as usize;
                p += 4;
                m.push(Datum::from_bytes(b[p..p + l].to_vec()));
                p += l;
            }
        }
        map.push(m);
    }
    let mut items = Vec::new();
    for _ in 0..nitems {
        let nulls: Vec<bool> = (0..nd).map(|i| b[p + i] != 0).collect();
        p += nd;
        let frequency = f64::from_le_bytes(b[p..p + 8].try_into().unwrap());
        let base_frequency = f64::from_le_bytes(b[p + 8..p + 16].try_into().unwrap());
        p += 16;
        let mut values = Vec::new();
        for (d, &isnull) in nulls.iter().enumerate() {
            let idx = u16::from_le_bytes([b[p], b[p + 1]]) as usize;
            p += 2;
            values.push(if isnull {
                None
            } else {
                map[d].get(idx).cloned()
            });
        }
        items.push(McvItem {
            values,
            frequency,
            base_frequency,
        });
    }
    Ok(McvList { types, items })
}
