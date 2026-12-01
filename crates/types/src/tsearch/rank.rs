//! `ts_rank` and `ts_rank_cd` (tsrank.c). Float arithmetic follows C's
//! promotions exactly (float vs double at each step).

use errors::{error, sqlstate};

use super::exec::{PhraseData, Ternary, ts_execute};
use super::tsquery::{Item, OP_AND, OP_PHRASE, Operand, TsQuery};
use super::tsvector::{Positions, TsVectorRef};
use super::*;
use crate::Result;
use crate::array::{Array, Elem};

/// `default_weights` (D, C, B, A).
pub const DEFAULT_WEIGHTS: [f32; 4] = [0.1, 0.2, 0.4, 1.0];

const NORM_LOGLENGTH: i32 = 0x01;
const NORM_LENGTH: i32 = 0x02;
const NORM_EXTDIST: i32 = 0x04;
const NORM_UNIQ: i32 = 0x08;
const NORM_LOGUNIQ: i32 = 0x10;
const NORM_RDIVRPLUS1: i32 = 0x20;

/// `word_distance`.
fn word_distance(w: i32) -> f32 {
    if w > 100 {
        return 1e-30;
    }
    (1.0 / (1.005 + 0.05 * ((w as f32 as f64) / 1.5 - 2.0).exp())) as f32
}

/// `cnt_length`.
fn cnt_length(t: &TsVectorRef) -> i32 {
    (0..t.size())
        .map(|i| match t.npos(i) {
            0 => 1,
            n => n as i32,
        })
        .sum()
}

/// `find_wordentry`: (first entry, count).
fn find_wordentry(t: &TsVectorRef, q: &TsQuery, item: &Operand) -> Option<(usize, usize)> {
    let word = q.word(item);
    let (mut lo, mut hi) = (0usize, t.size());
    let mut mid = hi;
    let mut nitem = 0;
    while lo < hi {
        mid = lo + (hi - lo) / 2;
        let d = ts_compare_string(word, t.lexeme(mid), false);
        if d == 0 {
            hi = mid;
            nitem = 1;
            break;
        } else if d > 0 {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if item.prefix {
        if lo >= hi {
            mid = hi;
        }
        nitem = 0;
        while mid < t.size() && ts_compare_string(word, t.lexeme(mid), true) == 0 {
            nitem += 1;
            mid += 1;
        }
    }
    (nitem > 0).then_some((hi, nitem))
}

/// `SortAndUniqItems`.
fn sort_and_uniq(q: &TsQuery) -> Vec<Operand> {
    let mut v: Vec<Operand> = q
        .items
        .iter()
        .filter_map(|it| match it {
            Item::Val(o) => Some(*o),
            _ => None,
        })
        .collect();
    if v.len() < 2 {
        return v;
    }
    pg_qsort(&mut v, &mut |a, b| {
        ts_compare_string(q.word(a), q.word(b), false)
    });
    v.dedup_by(|b, a| ts_compare_string(q.word(a), q.word(b), false) == 0);
    v
}

#[derive(Clone, Copy)]
enum PosRef<'a> {
    Null,
    Real(Positions<'a>),
}

impl PosRef<'_> {
    fn len(&self) -> usize {
        match self {
            PosRef::Null => 1,
            PosRef::Real(p) => p.len(),
        }
    }
    fn get(&self, j: usize) -> u16 {
        match self {
            // WEP_SETPOS(posnull.pos[0], MAXENTRYPOS - 1)
            PosRef::Null => (MAXENTRYPOS - 1) as u16,
            PosRef::Real(p) => p.get(j),
        }
    }
}

fn calc_rank_and(w: &[f32; 4], t: &TsVectorRef, q: &TsQuery) -> f32 {
    let items = sort_and_uniq(q);
    if items.len() < 2 {
        return calc_rank_or(w, t, q);
    }
    let wpos = |p: u16| w[wep_getweight(p) as usize];
    let mut pos: Vec<Option<PosRef>> = vec![None; items.len()];
    let mut res: f32 = -1.0;
    for i in 0..items.len() {
        let Some((first, n)) = find_wordentry(t, q, &items[i]) else {
            continue;
        };
        for e in first..first + n {
            let cur = if t.entry(e).haspos {
                PosRef::Real(t.positions(e))
            } else {
                PosRef::Null
            };
            pos[i] = Some(cur);
            for k in 0..i {
                let Some(ct) = pos[k] else { continue };
                for l in 0..cur.len() {
                    for p in 0..ct.len() {
                        let mut dist =
                            (wep_getpos(cur.get(l)) as i32 - wep_getpos(ct.get(p)) as i32).abs();
                        if dist != 0 || matches!(cur, PosRef::Null) || matches!(ct, PosRef::Null) {
                            if dist == 0 {
                                dist = MAXENTRYPOS;
                            }
                            let curw = ((wpos(cur.get(l)) * wpos(ct.get(p)) * word_distance(dist))
                                as f64)
                                .sqrt() as f32;
                            res = if res < 0.0 {
                                curw
                            } else {
                                (1.0 - (1.0 - res as f64) * (1.0 - curw as f64)) as f32
                            };
                        }
                    }
                }
            }
        }
    }
    res
}

fn calc_rank_or(w: &[f32; 4], t: &TsVectorRef, q: &TsQuery) -> f32 {
    let items = sort_and_uniq(q);
    let wpos = |p: u16| w[wep_getweight(p) as usize];
    let mut res: f32 = 0.0;
    for it in &items {
        let Some((first, n)) = find_wordentry(t, q, it) else {
            continue;
        };
        for e in first..first + n {
            // posnull: one position 0 (weight D)
            let ps: Vec<u16> = if t.entry(e).haspos {
                t.positions(e).to_vec()
            } else {
                vec![0]
            };
            let mut resj: f32 = 0.0;
            let mut wjm: f32 = -1.0;
            let mut jm: i32 = 0;
            for (j, &p) in ps.iter().enumerate() {
                let j = j as i32;
                resj += wpos(p) / ((j + 1) * (j + 1)) as f32;
                if wpos(p) > wjm {
                    wjm = wpos(p);
                    jm = j;
                }
            }
            let x = resj - wjm / ((jm + 1) * (jm + 1)) as f32 + wjm;
            res = (res as f64 + x as f64 / 1.64493406685) as f32;
        }
    }
    if !items.is_empty() {
        res /= items.len() as f32;
    }
    res
}

/// `calc_rank`.
pub fn calc_rank(w: &[f32; 4], v: &[u8], q: &[u8], method: i32) -> f32 {
    let t = TsVectorRef::new(v);
    let q = TsQuery::from_bytes(q);
    if t.size() == 0 || q.items.is_empty() {
        return 0.0;
    }
    let and = matches!(q.items[0], Item::Opr(o) if o.oper == OP_AND || o.oper == OP_PHRASE);
    let mut res = if and {
        calc_rank_and(w, &t, &q)
    } else {
        calc_rank_or(w, &t, &q)
    };
    if res < 0.0 {
        res = 1e-20;
    }
    let size = t.size() as i32;
    if method & NORM_LOGLENGTH != 0 && size > 0 {
        res = (res as f64 / (((cnt_length(&t) + 1) as f64).ln() / 2f64.ln())) as f32;
    }
    if method & NORM_LENGTH != 0 {
        let len = cnt_length(&t);
        if len > 0 {
            res /= len as f32;
        }
    }
    if method & NORM_UNIQ != 0 && size > 0 {
        res /= size as f32;
    }
    if method & NORM_LOGUNIQ != 0 && size > 0 {
        res = (res as f64 / (((size + 1) as f64).ln() / 2f64.ln())) as f32;
    }
    if method & NORM_RDIVRPLUS1 != 0 {
        res /= res + 1.0;
    }
    res
}

/// `getWeights`: a float4[] of at least four weights (negative = default).
pub fn get_weights(a: &[u8]) -> Result<[f32; 4]> {
    let e = Elem {
        typ: crate::typoid::FLOAT4,
        len: 4,
        byval: true,
        align: b'i',
        delim: b',',
    };
    let arr = Array::decode(a, &e)?;
    if arr.ndim() != 1 {
        return Err(error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "array of weight must be one-dimensional"
        ));
    }
    if arr.items.len() < 4 {
        return Err(error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "array of weight is too short"
        ));
    }
    if arr.items.iter().any(Option::is_none) {
        return Err(error!(
            sqlstate::NULL_VALUE_NOT_ALLOWED,
            "array of weight must not contain nulls"
        ));
    }
    let mut ws = [0f32; 4];
    for i in 0..4 {
        let x = arr.items[i].as_ref().unwrap().as_f32();
        ws[i] = if x >= 0.0 { x } else { DEFAULT_WEIGHTS[i] };
        if ws[i] > 1.0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "weight out of range"
            ));
        }
    }
    Ok(ws)
}

/// `ts_rank(weights, vector, query, normalization)`.
pub fn ts_rank_wttf(w: &[u8], v: &[u8], q: &[u8], method: i32) -> Result<f32> {
    Ok(calc_rank(&get_weights(w)?, v, q, method))
}

// ---------- ts_rank_cd ----------

struct DocRep {
    pos: u16,
    entry: usize,
    /// Query item indexes (after grouping).
    items: Vec<usize>,
}

/// `QueryRepresentationOperand`: positions in insertion order.
#[derive(Clone, Default)]
struct QrOperand {
    exists: bool,
    reverse: bool,
    pos: Vec<u16>,
}

fn get_docrep(t: &TsVectorRef, q: &TsQuery) -> Vec<DocRep> {
    let mut doc: Vec<DocRep> = Vec::new();
    for (i, it) in q.items.iter().enumerate() {
        let Item::Val(op) = it else { continue };
        let Some((first, n)) = find_wordentry(t, q, op) else {
            continue;
        };
        for e in first..first + n {
            if !t.entry(e).haspos {
                continue;
            }
            for p in t.positions(e).iter() {
                if op.weight == 0 || op.weight & (1 << wep_getweight(p)) != 0 {
                    doc.push(DocRep {
                        pos: p,
                        entry: e,
                        items: vec![i],
                    });
                }
            }
        }
    }
    if doc.is_empty() {
        return doc;
    }
    pg_qsort(&mut doc, &mut |a, b| {
        if wep_getpos(a.pos) == wep_getpos(b.pos) {
            if wep_getweight(a.pos) == wep_getweight(b.pos) {
                if a.entry == b.entry {
                    return 0;
                }
                return if a.entry > b.entry { 1 } else { -1 };
            }
            return if wep_getweight(a.pos) > wep_getweight(b.pos) {
                1
            } else {
                -1
            };
        }
        if wep_getpos(a.pos) > wep_getpos(b.pos) {
            1
        } else {
            -1
        }
    });
    let mut out: Vec<DocRep> = Vec::new();
    for d in doc {
        match out.last_mut() {
            Some(prev) if prev.pos == d.pos && prev.entry == d.entry => {
                if prev.items.len() < q.items.len() {
                    prev.items.push(d.items[0]);
                }
            }
            _ => out.push(d),
        }
    }
    out
}

fn fill_qr(qr: &mut [QrOperand], q: &TsQuery, d: &DocRep) {
    for &i in &d.items {
        if !q.items[i].is_val() {
            continue;
        }
        let o = &mut qr[i];
        o.exists = true;
        match o.pos.last() {
            None => o.pos.push(d.pos),
            Some(&l) if wep_getpos(l) != wep_getpos(d.pos) => o.pos.push(d.pos),
            _ => {}
        }
    }
}

fn qr_execute(q: &TsQuery, qr: &[QrOperand]) -> bool {
    ts_execute(&q.items, 0, &mut |i, _, data: Option<&mut PhraseData>| {
        let o = &qr[i];
        if !o.exists {
            return Ternary::No;
        }
        if let Some(d) = data {
            d.pos = if o.reverse {
                o.pos.iter().rev().copied().collect()
            } else {
                o.pos.clone()
            };
        }
        Ternary::Yes
    })
}

struct CoverExt {
    pos: usize,
    p: i32,
    q: i32,
    begin: usize,
    end: usize,
}

fn reset_qr(qr: &mut [QrOperand], reverse: bool) {
    for o in qr.iter_mut() {
        o.exists = false;
        o.reverse = reverse;
        o.pos.clear();
    }
}

/// `Cover`.
fn cover(doc: &[DocRep], q: &TsQuery, qr: &mut [QrOperand], ext: &mut CoverExt) -> bool {
    loop {
        let mut lastpos = ext.pos;
        let mut found = false;
        reset_qr(qr, false);
        ext.p = i32::MAX;
        ext.q = 0;
        let mut ptr = ext.pos;
        while ptr < doc.len() {
            fill_qr(qr, q, &doc[ptr]);
            if qr_execute(q, qr) {
                if wep_getpos(doc[ptr].pos) as i32 > ext.q {
                    ext.q = wep_getpos(doc[ptr].pos) as i32;
                    ext.end = ptr;
                    lastpos = ptr;
                    found = true;
                }
                break;
            }
            ptr += 1;
        }
        if !found {
            return false;
        }
        reset_qr(qr, true);
        let mut ptr = lastpos as isize;
        while ptr >= ext.pos as isize {
            fill_qr(qr, q, &doc[ptr as usize]);
            if qr_execute(q, qr) {
                let p = wep_getpos(doc[ptr as usize].pos) as i32;
                if p < ext.p {
                    ext.begin = ptr as usize;
                    ext.p = p;
                }
                break;
            }
            ptr -= 1;
        }
        if ext.p <= ext.q {
            ext.pos = (ptr + 1) as usize;
            return true;
        }
        ext.pos += 1;
    }
}

/// `calc_rank_cd`.
pub fn calc_rank_cd(w: &[f32; 4], v: &[u8], qb: &[u8], method: i32) -> Result<f32> {
    let mut invws = [0f64; 4];
    for i in 0..4 {
        invws[i] = (if w[i] >= 0.0 {
            w[i]
        } else {
            DEFAULT_WEIGHTS[i]
        }) as f64;
        if invws[i] > 1.0 {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "weight out of range"
            ));
        }
        invws[i] = 1.0 / invws[i];
    }
    let t = TsVectorRef::new(v);
    let q = TsQuery::from_bytes(qb);
    let mut qr = vec![QrOperand::default(); q.items.len()];
    let doc = get_docrep(&t, &q);
    if doc.is_empty() {
        return Ok(0.0);
    }
    let mut ext = CoverExt {
        pos: 0,
        p: 0,
        q: 0,
        begin: 0,
        end: 0,
    };
    let mut wdoc = 0.0f64;
    let mut sum_dist = 0.0f64;
    let mut prev_ext_pos = 0.0f64;
    let mut n_extent = 0;
    while cover(&doc, &q, &mut qr, &mut ext) {
        let mut inv_sum = 0.0f64;
        for d in &doc[ext.begin..=ext.end] {
            inv_sum += invws[wep_getweight(d.pos) as usize];
        }
        let span = ext.end as i32 - ext.begin as i32;
        let cpos = (span + 1) as f64 / inv_sum;
        let mut n_noise = (ext.q - ext.p) - span;
        if n_noise < 0 {
            n_noise = span / 2;
        }
        wdoc += cpos / (1 + n_noise) as f64;
        let cur_ext_pos = (ext.q + ext.p) as f64 / 2.0;
        if n_extent > 0 && cur_ext_pos > prev_ext_pos {
            sum_dist += 1.0 / (cur_ext_pos - prev_ext_pos);
        }
        prev_ext_pos = cur_ext_pos;
        n_extent += 1;
    }
    let size = t.size();
    if method & NORM_LOGLENGTH != 0 && size > 0 {
        wdoc /= ((cnt_length(&t) + 1) as f64).ln();
    }
    if method & NORM_LENGTH != 0 {
        let len = cnt_length(&t);
        if len > 0 {
            wdoc /= len as f64;
        }
    }
    if method & NORM_EXTDIST != 0 && n_extent > 0 && sum_dist > 0.0 {
        wdoc /= n_extent as f64 / sum_dist;
    }
    if method & NORM_UNIQ != 0 && size > 0 {
        wdoc /= size as f64;
    }
    if method & NORM_LOGUNIQ != 0 && size > 0 {
        wdoc /= ((size + 1) as f64).ln() / 2f64.ln();
    }
    if method & NORM_RDIVRPLUS1 != 0 {
        wdoc /= wdoc + 1.0;
    }
    Ok(wdoc as f32)
}

/// `ts_rank_cd(weights, vector, query, normalization)`.
pub fn ts_rankcd_wttf(w: &[u8], v: &[u8], q: &[u8], method: i32) -> Result<f32> {
    calc_rank_cd(&get_weights(w)?, v, q, method)
}
