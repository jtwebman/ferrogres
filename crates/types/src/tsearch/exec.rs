//! Query evaluation: `TS_execute`, phrase matching and `@@`
//! (tsvector_op.c).

use super::tsquery::{Item, OP_AND, OP_NOT, OP_OR, OP_PHRASE, Operand, TsQuery};
use super::tsvector::TsVectorRef;
use super::*;

/// `TSTernaryValue`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ternary {
    No,
    Yes,
    Maybe,
}

/// `ExecPhraseData`: match positions (raw `WordEntryPos` values; only
/// `WEP_GETPOS` of them is used), whether they are negated, and the match
/// width.
#[derive(Clone, Debug, Default)]
pub struct PhraseData {
    pub pos: Vec<u16>,
    pub negate: bool,
    pub width: i32,
}

/// `TS_EXEC_SKIP_NOT`.
pub const EXEC_SKIP_NOT: u32 = 0x01;
/// `TS_EXEC_PHRASE_NO_POS`.
pub const EXEC_PHRASE_NO_POS: u32 = 0x02;

/// A `TSExecuteCallback`: (item index, operand, position data wanted?).
pub type CheckFn<'a> = dyn FnMut(usize, &Operand, Option<&mut PhraseData>) -> Ternary + 'a;

const L_ONLY: u8 = 1;
const R_ONLY: u8 = 2;
const BOTH: u8 = 4;

/// `TS_phrase_output`.
fn phrase_output(
    data: Option<&mut PhraseData>,
    l: &PhraseData,
    r: &PhraseData,
    emit: u8,
    loff: i32,
    roff: i32,
) -> Ternary {
    let mut data = data;
    let (mut li, mut ri) = (0, 0);
    while li < l.pos.len() || ri < r.pos.len() {
        let lpos = if li < l.pos.len() {
            wep_getpos(l.pos[li]) as i32 + loff
        } else {
            if emit & R_ONLY == 0 {
                break;
            }
            i32::MAX
        };
        let rpos = if ri < r.pos.len() {
            wep_getpos(r.pos[ri]) as i32 + roff
        } else {
            if emit & L_ONLY == 0 {
                break;
            }
            i32::MAX
        };
        let mut out = 0;
        if lpos < rpos {
            if emit & L_ONLY != 0 {
                out = lpos;
            }
            li += 1;
        } else if lpos == rpos {
            if emit & BOTH != 0 {
                out = rpos;
            }
            li += 1;
            ri += 1;
        } else {
            if emit & R_ONLY != 0 {
                out = rpos;
            }
            ri += 1;
        }
        if out > 0 {
            match data.as_deref_mut() {
                Some(d) => d.pos.push(out as u16),
                None => return Ternary::Yes,
            }
        }
    }
    match data {
        Some(d) if !d.pos.is_empty() => Ternary::Yes,
        _ => Ternary::No,
    }
}

/// `TS_phrase_execute`.
fn phrase_execute(
    items: &[Item],
    i: usize,
    flags: u32,
    chk: &mut CheckFn,
    data: Option<&mut PhraseData>,
) -> Ternary {
    let op = match items[i] {
        Item::Val(o) => return chk(i, &o, data),
        Item::Opr(o) => o,
        Item::Stop => return Ternary::No,
    };
    match op.oper {
        OP_NOT => {
            // data is never NULL below a phrase operator
            let data = data.expect("phrase data");
            if flags & EXEC_SKIP_NOT != 0 {
                data.negate = true;
                return Ternary::Yes;
            }
            match phrase_execute(items, i + 1, flags, chk, Some(data)) {
                Ternary::No => {
                    data.negate = true;
                    Ternary::Yes
                }
                Ternary::Yes => {
                    if !data.pos.is_empty() {
                        data.negate = !data.negate;
                        Ternary::Yes
                    } else if data.negate {
                        data.negate = false;
                        Ternary::No
                    } else {
                        Ternary::No
                    }
                }
                Ternary::Maybe => Ternary::Maybe,
            }
        }
        OP_PHRASE | OP_AND => {
            let mut ld = PhraseData::default();
            let mut rd = PhraseData::default();
            let lm = phrase_execute(items, i + op.left as usize, flags, chk, Some(&mut ld));
            if lm == Ternary::No {
                return Ternary::No;
            }
            let rm = phrase_execute(items, i + 1, flags, chk, Some(&mut rd));
            if rm == Ternary::No {
                return Ternary::No;
            }
            if lm == Ternary::Maybe || rm == Ternary::Maybe {
                return Ternary::Maybe;
            }
            let mut data = data;
            let (loff, roff);
            if op.oper == OP_PHRASE {
                loff = op.distance as i32 + rd.width;
                roff = 0;
                if let Some(d) = data.as_deref_mut() {
                    d.width = op.distance as i32 + ld.width + rd.width;
                }
            } else {
                let maxw = ld.width.max(rd.width);
                loff = maxw - ld.width;
                roff = maxw - rd.width;
                if let Some(d) = data.as_deref_mut() {
                    d.width = maxw;
                }
            }
            if ld.negate && rd.negate {
                phrase_output(
                    data.as_deref_mut(),
                    &ld,
                    &rd,
                    BOTH | L_ONLY | R_ONLY,
                    loff,
                    roff,
                );
                if let Some(d) = data {
                    d.negate = true;
                }
                Ternary::Yes
            } else if ld.negate {
                phrase_output(data, &ld, &rd, R_ONLY, loff, roff)
            } else if rd.negate {
                phrase_output(data, &ld, &rd, L_ONLY, loff, roff)
            } else {
                phrase_output(data, &ld, &rd, BOTH, loff, roff)
            }
        }
        OP_OR => {
            let data = data.expect("phrase data");
            let mut ld = PhraseData::default();
            let mut rd = PhraseData::default();
            let lm = phrase_execute(items, i + op.left as usize, flags, chk, Some(&mut ld));
            let rm = phrase_execute(items, i + 1, flags, chk, Some(&mut rd));
            if lm == Ternary::No && rm == Ternary::No {
                return Ternary::No;
            }
            if lm == Ternary::Maybe || rm == Ternary::Maybe {
                return Ternary::Maybe;
            }
            if lm == Ternary::No {
                ld.width = 0;
            }
            if rm == Ternary::No {
                rd.width = 0;
            }
            let maxw = ld.width.max(rd.width);
            let loff = maxw - ld.width;
            let roff = maxw - rd.width;
            data.width = maxw;
            if ld.negate && rd.negate {
                phrase_output(Some(data), &ld, &rd, BOTH, loff, roff);
                data.negate = true;
                Ternary::Yes
            } else if ld.negate {
                phrase_output(Some(data), &ld, &rd, L_ONLY, loff, roff);
                data.negate = true;
                Ternary::Yes
            } else if rd.negate {
                phrase_output(Some(data), &ld, &rd, R_ONLY, loff, roff);
                data.negate = true;
                Ternary::Yes
            } else {
                phrase_output(Some(data), &ld, &rd, BOTH | L_ONLY | R_ONLY, loff, roff)
            }
        }
        _ => Ternary::No,
    }
}

/// `TS_execute_recurse`.
fn execute_recurse(items: &[Item], i: usize, flags: u32, chk: &mut CheckFn) -> Ternary {
    let op = match items[i] {
        Item::Val(o) => return chk(i, &o, None),
        Item::Opr(o) => o,
        Item::Stop => return Ternary::No,
    };
    match op.oper {
        OP_NOT => {
            if flags & EXEC_SKIP_NOT != 0 {
                return Ternary::Yes;
            }
            match execute_recurse(items, i + 1, flags, chk) {
                Ternary::No => Ternary::Yes,
                Ternary::Yes => Ternary::No,
                Ternary::Maybe => Ternary::Maybe,
            }
        }
        OP_AND => {
            let lm = execute_recurse(items, i + op.left as usize, flags, chk);
            if lm == Ternary::No {
                return Ternary::No;
            }
            match execute_recurse(items, i + 1, flags, chk) {
                Ternary::No => Ternary::No,
                Ternary::Yes => lm,
                Ternary::Maybe => Ternary::Maybe,
            }
        }
        OP_OR => {
            let lm = execute_recurse(items, i + op.left as usize, flags, chk);
            if lm == Ternary::Yes {
                return Ternary::Yes;
            }
            match execute_recurse(items, i + 1, flags, chk) {
                Ternary::No => lm,
                Ternary::Yes => Ternary::Yes,
                Ternary::Maybe => Ternary::Maybe,
            }
        }
        OP_PHRASE => match phrase_execute(items, i, flags, chk, None) {
            Ternary::No => Ternary::No,
            Ternary::Yes => Ternary::Yes,
            Ternary::Maybe => {
                if flags & EXEC_PHRASE_NO_POS != 0 {
                    Ternary::Maybe
                } else {
                    Ternary::No
                }
            }
        },
        _ => Ternary::No,
    }
}

/// `TS_execute`.
pub fn ts_execute(items: &[Item], flags: u32, chk: &mut CheckFn) -> bool {
    execute_recurse(items, 0, flags, chk) != Ternary::No
}

/// `TS_execute_ternary`.
pub fn ts_execute_ternary(items: &[Item], flags: u32, chk: &mut CheckFn) -> Ternary {
    execute_recurse(items, 0, flags, chk)
}

/// `TS_execute_locations`: per AND'ed term or phrase, its match positions.
pub fn ts_execute_locations(items: &[Item], chk: &mut CheckFn) -> Vec<PhraseData> {
    fn rec(items: &[Item], i: usize, chk: &mut CheckFn, locs: &mut Vec<PhraseData>) -> bool {
        locs.clear();
        let op = match items[i] {
            Item::Val(o) => {
                let mut d = PhraseData::default();
                if chk(i, &o, Some(&mut d)) == Ternary::Yes {
                    locs.push(d);
                    return true;
                }
                return false;
            }
            Item::Opr(o) => o,
            Item::Stop => return false,
        };
        match op.oper {
            OP_NOT => {
                let mut l = Vec::new();
                !rec(items, i + 1, chk, &mut l)
            }
            OP_AND => {
                let mut l = Vec::new();
                if !rec(items, i + op.left as usize, chk, &mut l) {
                    return false;
                }
                let mut r = Vec::new();
                if !rec(items, i + 1, chk, &mut r) {
                    return false;
                }
                l.extend(r);
                *locs = l;
                true
            }
            OP_OR => {
                let mut l = Vec::new();
                let lm = rec(items, i + op.left as usize, chk, &mut l);
                let mut r = Vec::new();
                let rm = rec(items, i + 1, chk, &mut r);
                if lm || rm {
                    if l.is_empty() {
                        *locs = r;
                    } else if r.is_empty() {
                        *locs = l;
                    } else {
                        for ld in &l {
                            for rd in &r {
                                let mut d = PhraseData::default();
                                phrase_output(Some(&mut d), ld, rd, BOTH | L_ONLY | R_ONLY, 0, 0);
                                d.width = ld.width.max(rd.width);
                                locs.push(d);
                            }
                        }
                    }
                    return true;
                }
                false
            }
            OP_PHRASE => {
                let mut d = PhraseData::default();
                if phrase_execute(items, i, 0, chk, Some(&mut d)) == Ternary::Yes {
                    if !d.negate {
                        locs.push(d);
                    }
                    return true;
                }
                false
            }
            _ => false,
        }
    }
    let mut locs = Vec::new();
    if rec(items, 0, chk, &mut locs) {
        locs
    } else {
        Vec::new()
    }
}

/// `checkclass_str`.
fn checkclass_str(
    tv: &TsVectorRef,
    e: usize,
    val: &Operand,
    data: Option<&mut PhraseData>,
) -> Ternary {
    let entry = tv.entry(e);
    if entry.haspos {
        let ps = tv.positions(e);
        match data {
            Some(d) if val.weight != 0 => {
                d.pos = ps
                    .iter()
                    .filter(|p| val.weight & (1 << wep_getweight(*p)) != 0)
                    .map(wep_getpos)
                    .collect();
                if d.pos.is_empty() {
                    Ternary::No
                } else {
                    Ternary::Yes
                }
            }
            None if val.weight != 0 => {
                if ps.iter().any(|p| val.weight & (1 << wep_getweight(p)) != 0) {
                    Ternary::Yes
                } else {
                    Ternary::No
                }
            }
            Some(d) => {
                d.pos = ps.to_vec();
                Ternary::Yes
            }
            None => Ternary::Yes,
        }
    } else if data.is_some() {
        Ternary::Maybe
    } else {
        Ternary::Yes
    }
}

/// `checkcondition_str`: does the tsvector contain the operand?
pub fn checkcondition_str(
    tv: &TsVectorRef,
    q: &TsQuery,
    val: &Operand,
    mut data: Option<&mut PhraseData>,
) -> Ternary {
    let word = q.word(val);
    let (mut lo, mut hi) = (0usize, tv.size());
    let mut mid = hi;
    let mut res = Ternary::No;
    while lo < hi {
        mid = lo + (hi - lo) / 2;
        let d = ts_compare_string(word, tv.lexeme(mid), false);
        if d == 0 {
            res = checkclass_str(tv, mid, val, data.as_deref_mut());
            break;
        } else if d > 0 {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if val.prefix && (res != Ternary::Yes || data.is_some()) {
        if lo >= hi {
            mid = hi;
        }
        if let Some(d) = data.as_deref_mut() {
            d.pos.clear();
        }
        res = Ternary::No;
        let mut allpos: Vec<u16> = Vec::new();
        while (res != Ternary::Yes || data.is_some())
            && mid < tv.size()
            && ts_compare_string(word, tv.lexeme(mid), true) == 0
        {
            let sub = checkclass_str(tv, mid, val, data.as_deref_mut());
            if sub != Ternary::No {
                if let Some(d) = data.as_deref_mut() {
                    if sub == Ternary::Maybe {
                        res = Ternary::Maybe;
                        allpos.clear();
                        break;
                    }
                    allpos.extend_from_slice(&d.pos);
                    d.pos.clear();
                } else if sub == Ternary::Yes || res == Ternary::No {
                    res = sub;
                }
            }
            mid += 1;
        }
        if let Some(d) = data
            && !allpos.is_empty()
        {
            pg_qsort(&mut allpos, &mut |a, b| {
                (wep_getpos(*a) as i32).cmp(&(wep_getpos(*b) as i32)) as i32
            });
            allpos.dedup_by(|b, a| wep_getpos(*a) == wep_getpos(*b));
            d.pos = allpos;
            res = Ternary::Yes;
        }
    }
    res
}

/// `ts_match_vq` (`tsvector @@ tsquery`).
pub fn ts_match_vq(v: &[u8], q: &[u8]) -> bool {
    let q = TsQuery::from_bytes(q);
    if q.items.is_empty() {
        return false;
    }
    let tv = TsVectorRef::new(v);
    ts_execute(&q.items, 0, &mut |_, op, data| {
        checkcondition_str(&tv, &q, op, data)
    })
}
