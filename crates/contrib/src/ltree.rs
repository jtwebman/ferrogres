//! contrib/ltree: the `ltree`, `lquery` and `ltxtquery` types (ltree_io.c,
//! ltxtquery_io.c), their operators and functions (ltree_op.c, lquery_op.c,
//! ltxtquery_op.c, _ltree_op.c) and the `gist_ltree_ops` (ltree_gist.c) and
//! `gist__ltree_ops` (_ltree_gist.c) opclasses.
//!
//! Datums are the bytes after the varlena header. An `ltree` is `u16
//! numlevel`, 2 pad bytes, then the levels (`u16 len`, name, padded so each
//! level takes `MAXALIGN(len + 2)` bytes). An `lquery` is `u16 numlevel,
//! firstgood, flag`, 6 pad bytes, then levels (`u16 totallen, flag, numvar,
//! low, high`, 6 pad bytes, then `numvar` variants of `i32 crc, u16 len, u8
//! flag, 1 pad byte, name` padded to 8). An `ltxtquery` is `i32 size`, the
//! 12-byte ITEMs, then the NUL-terminated operands. A GiST key is `u32
//! flag`, the signature (not for ALLTRUE or ONENODE), then the left and
//! right ltrees as 4-byte-header varlenas.

use ext::old::array::{Array, Elem};
use ext::old::gist::{GistOpclass, Split, int_option};
use ext::old::unicode_case::{self, Kind};
use ext::old::util::{hash_bytes, hash_bytes_extended};
use ext::old::{Datum, Function, Library, Oid, Registry, Result, args, error, errors, sqlstate};
use std::sync::Arc;

pub const LIBRARY: Library = Library {
    name: "ltree",
    register,
};

const MAX_LEVELS: usize = u16::MAX as usize;
const LABEL_MAX_CHARS: i32 = 1000;

const LVAR_ANYEND: u8 = 0x01;
const LVAR_INCASE: u8 = 0x02;
const LVAR_SUBLEXEME: u8 = 0x04;
const LQL_NOT: u16 = 0x10;
const LQL_COUNT: u16 = 0x20;
const LQUERY_HASNOT: u16 = 0x01;

const LTG_ONENODE: u32 = 0x01;
const LTG_ALLTRUE: u32 = 0x02;
const LTG_NORIGHT: u32 = 0x04;

pub const SIGLEN_DEFAULT: usize = 8;
pub const ASIGLEN_DEFAULT: usize = 28;

const VAL: i16 = 2;
const OPR: i16 = 3;

fn align8(n: usize) -> usize {
    (n + 7) & !7
}

fn u16_at(b: &[u8], p: usize) -> u16 {
    u16::from_le_bytes([b[p], b[p + 1]])
}

fn i32_at(b: &[u8], p: usize) -> i32 {
    i32::from_le_bytes(b[p..p + 4].try_into().unwrap())
}

// --- label characters and the CRC ---

/// ISLABEL: alphanumerics, `_` and `-`.
fn islabel(c: char) -> bool {
    c == '_' || c == '-' || unicode_case::isalnum(c as u32, true)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn fold(s: &[u8]) -> Vec<u8> {
    match std::str::from_utf8(s) {
        Ok(_) => unicode_case::convert(s, Kind::Fold, false),
        Err(_) => s.to_ascii_lowercase(),
    }
}

/// ltree_crc32_sz (LOWER_NODE): the CRC of the casefolded label.
fn crc32_sz(name: &[u8]) -> u32 {
    crc32(&fold(name))
}

// --- ltree ---

/// A view of an ltree datum, possibly with its level count cut short.
#[derive(Clone, Copy)]
struct Lt<'a> {
    n: usize,
    b: &'a [u8],
}

struct Levels<'a> {
    b: &'a [u8],
    pos: usize,
    left: usize,
}

impl<'a> Iterator for Levels<'a> {
    type Item = &'a [u8];
    fn next(&mut self) -> Option<&'a [u8]> {
        if self.left == 0 {
            return None;
        }
        let len = u16_at(self.b, self.pos) as usize;
        let name = &self.b[self.pos + 2..self.pos + 2 + len];
        self.pos += align8(len + 2);
        self.left -= 1;
        Some(name)
    }
}

impl<'a> Lt<'a> {
    fn new(b: &'a [u8]) -> Lt<'a> {
        Lt {
            n: u16_at(b, 0) as usize,
            b,
        }
    }
    fn levels(&self) -> Levels<'a> {
        Levels {
            b: self.b,
            pos: 4,
            left: self.n,
        }
    }
    fn trunc(&self, n: usize) -> Lt<'a> {
        Lt {
            n: n.min(self.n),
            b: self.b,
        }
    }
}

fn mk_ltree<'a>(levels: impl Iterator<Item = &'a [u8]>, n: usize) -> Datum {
    let mut out = vec![0u8; 4];
    out[0..2].copy_from_slice(&(n as u16).to_le_bytes());
    for name in levels {
        let start = out.len();
        out.extend((name.len() as u16).to_le_bytes());
        out.extend(name);
        out.resize(start + align8(2 + name.len()), 0);
    }
    Datum::from_bytes(out)
}

fn memcmp(a: &[u8], b: &[u8]) -> i32 {
    for (x, y) in a.iter().zip(b) {
        if x != y {
            return *x as i32 - *y as i32;
        }
    }
    0
}

/// matches ltree_op.c ltree_compare.
fn ltree_compare(a: &Lt, b: &Lt) -> i32 {
    let (mut ai, mut bi) = (a.levels(), b.levels());
    while let (Some(x), Some(y)) = (ai.next(), bi.next()) {
        let m = x.len().min(y.len());
        let res = memcmp(&x[..m], &y[..m]);
        if res == 0 {
            if x.len() != y.len() {
                return x.len() as i32 - y.len() as i32;
            }
        } else {
            return res;
        }
    }
    a.n as i32 - b.n as i32
}

/// matches ltree_op.c ltree_compare_distance.
fn ltree_compare_distance(a: &Lt, b: &Lt) -> f32 {
    let (mut ai, mut bi) = (a.levels(), b.levels());
    let mut an = a.n as i32;
    while let (Some(x), Some(y)) = (ai.next(), bi.next()) {
        let m = x.len().min(y.len());
        let res = memcmp(&x[..m], &y[..m]);
        if res == 0 {
            if x.len() != y.len() {
                return ((x.len() as i32 - y.len() as i32) as f32 as f64 * 10.0 * (an + 1) as f64)
                    as f32;
            }
        } else if res < 0 {
            return (-10.0 * (an + 1) as f64) as f32;
        } else {
            return (1.0 * 10.0 * (an + 1) as f64) as f32;
        }
        an -= 1;
    }
    (((a.n as i32 - b.n as i32) as f32) as f64 * 10.0 * (an + 1) as f64) as f32
}

fn inner_isparent(c: &Lt, p: &Lt) -> bool {
    if p.n > c.n {
        return false;
    }
    c.levels().zip(p.levels()).all(|(x, y)| x == y)
}

fn lt_of(d: &Datum) -> Lt<'_> {
    Lt::new(d.as_bytes())
}

// --- ltree input and output ---

struct Node {
    start: usize,
    len: usize,
    flag: u8,
    wlen: i32,
}

/// finish_nodeitem: compute the label's byte length and complain if it is
/// empty or too long.
fn finish_nodeitem(s: &str, n: &mut Node, end: usize, is_lquery: bool, pos: i32) -> Result<()> {
    let (mut end, mut pos) = (end, pos);
    if is_lquery {
        let b = s.as_bytes();
        while end > n.start && matches!(b[end - 1], b'@' | b'*' | b'%') {
            end -= 1;
            n.wlen -= 1;
            pos -= 1;
        }
    }
    n.len = end - n.start;
    if n.len == 0 {
        let e = if is_lquery {
            error!(
                sqlstate::SYNTAX_ERROR,
                "lquery syntax error at character %d", pos
            )
        } else {
            error!(
                sqlstate::SYNTAX_ERROR,
                "ltree syntax error at character %d", pos
            )
        };
        return Err(e.detail("Empty labels are not allowed.", args![]));
    }
    if n.wlen > LABEL_MAX_CHARS {
        return Err(
            error!(sqlstate::NAME_TOO_LONG, "label string is too long").detail(
                "Label length is %d, must be at most %d, at character %d.",
                args![n.wlen, LABEL_MAX_CHARS, pos],
            ),
        );
    }
    Ok(())
}

/// matches ltree_io.c parse_ltree.
fn parse_ltree(s: &str) -> Result<Datum> {
    let num = s.bytes().filter(|&c| c == b'.').count();
    if num + 1 > MAX_LEVELS {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "number of ltree labels (%d) exceeds the maximum allowed (%d)",
            (num + 1) as i32,
            MAX_LEVELS as i32
        ));
    }
    let unchar = |pos: i32| {
        error!(
            sqlstate::SYNTAX_ERROR,
            "ltree syntax error at character %d", pos
        )
    };
    let mut list: Vec<Node> = Vec::new();
    let mut waitdelim = false;
    let mut pos = 1i32;
    for (off, c) in s.char_indices() {
        if !waitdelim {
            if islabel(c) {
                list.push(Node {
                    start: off,
                    len: 0,
                    flag: 0,
                    wlen: 0,
                });
                waitdelim = true;
            } else {
                return Err(unchar(pos));
            }
        } else if c == '.' {
            finish_nodeitem(s, list.last_mut().unwrap(), off, false, pos)?;
            waitdelim = false;
        } else if !islabel(c) {
            return Err(unchar(pos));
        }
        if waitdelim {
            list.last_mut().unwrap().wlen += 1;
        }
        pos += 1;
    }
    if waitdelim {
        finish_nodeitem(s, list.last_mut().unwrap(), s.len(), false, pos)?;
    } else if !list.is_empty() {
        return Err(error!(sqlstate::SYNTAX_ERROR, "ltree syntax error")
            .detail("Unexpected end of input.", args![]));
    }
    let b = s.as_bytes();
    Ok(mk_ltree(
        list.iter().map(|n| &b[n.start..n.start + n.len]),
        list.len(),
    ))
}

fn deparse_ltree(l: &Lt) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, name) in l.levels().enumerate() {
        if i != 0 {
            out.push(b'.');
        }
        out.extend(name);
    }
    out
}

// --- lquery ---

struct QVar<'a> {
    val: i32,
    flag: u8,
    name: &'a [u8],
}

struct QLevel<'a> {
    flag: u16,
    low: u16,
    high: u16,
    vars: Vec<QVar<'a>>,
}

struct LQuery<'a> {
    firstgood: usize,
    levels: Vec<QLevel<'a>>,
}

fn read_lquery(b: &[u8]) -> LQuery<'_> {
    let numlevel = u16_at(b, 0) as usize;
    let firstgood = u16_at(b, 2) as usize;
    let mut levels = Vec::with_capacity(numlevel);
    let mut p = 12;
    for _ in 0..numlevel {
        let totallen = u16_at(b, p) as usize;
        let numvar = u16_at(b, p + 4) as usize;
        let mut vars = Vec::with_capacity(numvar);
        let mut v = p + 16;
        for _ in 0..numvar {
            let len = u16_at(b, v + 4) as usize;
            vars.push(QVar {
                val: i32_at(b, v),
                flag: b[v + 6],
                name: &b[v + 8..v + 8 + len],
            });
            v += 8 + align8(len);
        }
        levels.push(QLevel {
            flag: u16_at(b, p + 2),
            low: u16_at(b, p + 6),
            high: u16_at(b, p + 8),
            vars,
        });
        p += align8(totallen);
    }
    LQuery { firstgood, levels }
}

struct QNode {
    vars: Vec<Node>,
    flag: u16,
    low: u16,
    high: u16,
}

fn atoi(s: &str, off: usize) -> i64 {
    let mut v: i64 = 0;
    for c in s[off..].bytes().take_while(|c| c.is_ascii_digit()) {
        v = (v * 10 + (c - b'0') as i64).min(i32::MAX as i64);
    }
    v
}

/// matches ltree_io.c parse_lquery.
fn parse_lquery(s: &str) -> Result<Datum> {
    const WAITLEVEL: u8 = 0;
    const WAITDELIM: u8 = 1;
    const WAITOPEN: u8 = 2;
    const WAITFNUM: u8 = 3;
    const WAITSNUM: u8 = 4;
    const WAITND: u8 = 5;
    const WAITCLOSE: u8 = 6;
    const WAITEND: u8 = 7;
    const WAITVAR: u8 = 8;
    let num = s.bytes().filter(|&c| c == b'.').count() + 1;
    if num > MAX_LEVELS {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "number of lquery items (%d) exceeds the maximum allowed (%d)",
            num as i32,
            MAX_LEVELS as i32
        ));
    }
    let unchar = |pos: i32| {
        error!(
            sqlstate::SYNTAX_ERROR,
            "lquery syntax error at character %d", pos
        )
    };
    let mut levels: Vec<QNode> = (0..num)
        .map(|_| QNode {
            vars: Vec::new(),
            flag: 0,
            low: 0,
            high: 0,
        })
        .collect();
    let mut cur = 0usize;
    let mut state = WAITLEVEL;
    let mut hasnot = false;
    let mut pos = 1i32;
    let newnode = |start: usize, wlen: i32| Node {
        start,
        len: 0,
        flag: 0,
        wlen,
    };
    for (off, c) in s.char_indices() {
        match state {
            WAITLEVEL => {
                if islabel(c) {
                    levels[cur].vars.push(newnode(off, 0));
                    state = WAITDELIM;
                } else if c == '!' {
                    levels[cur].vars.push(newnode(off + 1, -1));
                    state = WAITDELIM;
                    levels[cur].flag |= LQL_NOT;
                    hasnot = true;
                } else if c == '*' {
                    state = WAITOPEN;
                } else {
                    return Err(unchar(pos));
                }
            }
            WAITVAR => {
                if islabel(c) {
                    if levels[cur].vars.len() >= MAX_LEVELS {
                        return Err(error!(
                            sqlstate::PROGRAM_LIMIT_EXCEEDED,
                            "lquery level has too many variants"
                        )
                        .detail(
                            "Number of variants exceeds the maximum allowed (%d).",
                            args![MAX_LEVELS as i32],
                        ));
                    }
                    levels[cur].vars.push(newnode(off, 0));
                    state = WAITDELIM;
                } else {
                    return Err(unchar(pos));
                }
            }
            WAITDELIM => {
                let lvl = &mut levels[cur];
                let last = lvl.vars.last_mut().unwrap();
                match c {
                    '@' => {
                        last.flag |= LVAR_INCASE;
                        lvl.flag |= LVAR_INCASE as u16;
                    }
                    '*' => {
                        last.flag |= LVAR_ANYEND;
                        lvl.flag |= LVAR_ANYEND as u16;
                    }
                    '%' => {
                        last.flag |= LVAR_SUBLEXEME;
                        lvl.flag |= LVAR_SUBLEXEME as u16;
                    }
                    '|' => {
                        finish_nodeitem(s, last, off, true, pos)?;
                        state = WAITVAR;
                    }
                    '{' => {
                        finish_nodeitem(s, last, off, true, pos)?;
                        lvl.flag |= LQL_COUNT;
                        state = WAITFNUM;
                    }
                    '.' => {
                        finish_nodeitem(s, last, off, true, pos)?;
                        state = WAITLEVEL;
                        cur += 1;
                    }
                    c if islabel(c) => {
                        // disallow more chars after a flag
                        if last.flag != 0 {
                            return Err(unchar(pos));
                        }
                    }
                    _ => return Err(unchar(pos)),
                }
            }
            WAITOPEN => {
                if c == '{' {
                    state = WAITFNUM;
                } else if c == '.' {
                    // only for '*', so these are the right defaults
                    levels[cur].low = 0;
                    levels[cur].high = MAX_LEVELS as u16;
                    cur += 1;
                    state = WAITLEVEL;
                } else {
                    return Err(unchar(pos));
                }
            }
            WAITFNUM => {
                if c == ',' {
                    state = WAITSNUM;
                } else if c.is_ascii_digit() {
                    let low = atoi(s, off);
                    if low > MAX_LEVELS as i64 {
                        return Err(error!(
                            sqlstate::PROGRAM_LIMIT_EXCEEDED,
                            "lquery syntax error"
                        )
                        .detail(
                            "Low limit (%d) exceeds the maximum allowed (%d), at character %d.",
                            args![low as i32, MAX_LEVELS as i32, pos],
                        ));
                    }
                    levels[cur].low = low as u16;
                    state = WAITND;
                } else {
                    return Err(unchar(pos));
                }
            }
            WAITSNUM => {
                if c.is_ascii_digit() {
                    let high = atoi(s, off);
                    if high > MAX_LEVELS as i64 {
                        return Err(error!(
                            sqlstate::PROGRAM_LIMIT_EXCEEDED,
                            "lquery syntax error"
                        )
                        .detail(
                            "High limit (%d) exceeds the maximum allowed (%d), at character %d.",
                            args![high as i32, MAX_LEVELS as i32, pos],
                        ));
                    } else if levels[cur].low as i64 > high {
                        return Err(
                            error!(sqlstate::SYNTAX_ERROR, "lquery syntax error").detail(
                                "Low limit (%d) is greater than high limit (%d), at character %d.",
                                args![levels[cur].low as i32, high as i32, pos],
                            ),
                        );
                    }
                    levels[cur].high = high as u16;
                    state = WAITCLOSE;
                } else if c == '}' {
                    levels[cur].high = MAX_LEVELS as u16;
                    state = WAITEND;
                } else {
                    return Err(unchar(pos));
                }
            }
            WAITCLOSE => {
                if c == '}' {
                    state = WAITEND;
                } else if !c.is_ascii_digit() {
                    return Err(unchar(pos));
                }
            }
            WAITND => {
                if c == '}' {
                    levels[cur].high = levels[cur].low;
                    state = WAITEND;
                } else if c == ',' {
                    state = WAITSNUM;
                } else if !c.is_ascii_digit() {
                    return Err(unchar(pos));
                }
            }
            _ => {
                if c == '.' {
                    state = WAITLEVEL;
                    cur += 1;
                } else {
                    return Err(unchar(pos));
                }
            }
        }
        if state == WAITDELIM {
            levels[cur].vars.last_mut().unwrap().wlen += 1;
        }
        pos += 1;
    }
    if state == WAITDELIM {
        finish_nodeitem(s, levels[cur].vars.last_mut().unwrap(), s.len(), true, pos)?;
    } else if state == WAITOPEN {
        levels[cur].high = MAX_LEVELS as u16;
    } else if state != WAITEND {
        return Err(error!(sqlstate::SYNTAX_ERROR, "lquery syntax error")
            .detail("Unexpected end of input.", args![]));
    }

    let b = s.as_bytes();
    let mut out = vec![0u8; 12];
    out[0..2].copy_from_slice(&(num as u16).to_le_bytes());
    if hasnot {
        out[4..6].copy_from_slice(&LQUERY_HASNOT.to_le_bytes());
    }
    let (mut firstgood, mut wasbad) = (0u16, false);
    for lvl in &levels {
        let start = out.len();
        out.resize(start + 16, 0);
        let mut totallen = 16usize;
        for v in &lvl.vars {
            let newlen = totallen + align8(8 + v.len);
            if newlen > u16::MAX as usize {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "lquery level is too large"
                )
                .detail(
                    "Total size of level exceeds the maximum allowed (%d bytes).",
                    args![u16::MAX as i32],
                ));
            }
            totallen = newlen;
            let name = &b[v.start..v.start + v.len];
            let vs = out.len();
            out.resize(vs + align8(8 + v.len), 0);
            out[vs..vs + 4].copy_from_slice(&(crc32_sz(name) as i32).to_le_bytes());
            out[vs + 4..vs + 6].copy_from_slice(&(v.len as u16).to_le_bytes());
            out[vs + 6] = v.flag;
            out[vs + 8..vs + 8 + v.len].copy_from_slice(name);
        }
        out[start..start + 2].copy_from_slice(&(totallen as u16).to_le_bytes());
        out[start + 2..start + 4].copy_from_slice(&lvl.flag.to_le_bytes());
        out[start + 4..start + 6].copy_from_slice(&(lvl.vars.len() as u16).to_le_bytes());
        out[start + 6..start + 8].copy_from_slice(&lvl.low.to_le_bytes());
        out[start + 8..start + 10].copy_from_slice(&lvl.high.to_le_bytes());
        if !lvl.vars.is_empty() {
            if lvl.vars.len() > 1 || lvl.flag != 0 {
                wasbad = true;
            } else if !wasbad {
                firstgood += 1;
            }
        } else {
            wasbad = true;
        }
    }
    out[2..4].copy_from_slice(&firstgood.to_le_bytes());
    Ok(Datum::from_bytes(out))
}

fn deparse_lquery(q: &LQuery) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let max = MAX_LEVELS as u16;
    for (i, lvl) in q.levels.iter().enumerate() {
        if i != 0 {
            out.push(b'.');
        }
        if !lvl.vars.is_empty() {
            if lvl.flag & LQL_NOT != 0 {
                out.push(b'!');
            }
            for (j, v) in lvl.vars.iter().enumerate() {
                if j != 0 {
                    out.push(b'|');
                }
                out.extend(v.name);
                if v.flag & LVAR_SUBLEXEME != 0 {
                    out.push(b'%');
                }
                if v.flag & LVAR_INCASE != 0 {
                    out.push(b'@');
                }
                if v.flag & LVAR_ANYEND != 0 {
                    out.push(b'*');
                }
            }
        } else {
            out.push(b'*');
        }
        if lvl.flag & LQL_COUNT != 0 || lvl.vars.is_empty() {
            let (lo, hi) = (lvl.low, lvl.high);
            let t = if lo == hi {
                format!("{{{lo}}}")
            } else if lo == 0 {
                if hi == max {
                    if lvl.vars.is_empty() {
                        String::new()
                    } else {
                        "{,}".to_string()
                    }
                } else {
                    format!("{{,{hi}}}")
                }
            } else if hi == max {
                format!("{{{lo},}}")
            } else {
                format!("{{{lo},{hi}}}")
            };
            out.extend(t.into_bytes());
        }
    }
    out
}

// --- matching (lquery_op.c) ---

fn getlexeme(s: &[u8], mut start: usize) -> Option<(usize, usize)> {
    while start < s.len() && s[start] == b'_' {
        start += 1;
    }
    if start >= s.len() {
        return None;
    }
    let mut p = start;
    while p < s.len() && s[p] != b'_' {
        p += 1;
    }
    Some((start, p - start))
}

fn compare_subnode(t: &[u8], qn: &[u8], prefix: bool, ci: bool) -> bool {
    let mut q = 0;
    while let Some((qs, ql)) = getlexeme(qn, q) {
        let mut tp = 0;
        let mut isok = false;
        while let Some((ts, tl)) = getlexeme(t, tp) {
            if ltree_label_match(&qn[qs..qs + ql], &t[ts..ts + tl], prefix, ci) {
                isok = true;
                break;
            }
            tp = ts + tl;
        }
        if !isok {
            return false;
        }
        q = qs + ql;
    }
    true
}

/// matches lquery_op.c ltree_label_match.
fn ltree_label_match(pred: &[u8], label: &[u8], prefix: bool, ci: bool) -> bool {
    if (pred.len() == label.len() || (prefix && pred.len() < label.len()))
        && label[..pred.len()] == *pred
    {
        return true;
    } else if !ci {
        return false;
    }
    let (fp, fl) = (fold(pred), fold(label));
    (fp.len() == fl.len() || (prefix && fp.len() < fl.len())) && fl[..fp.len()] == fp[..]
}

fn check_level(q: &QLevel, t: &[u8]) -> bool {
    let success = q.flag & LQL_NOT == 0;
    if q.vars.is_empty() {
        return success;
    }
    for v in &q.vars {
        let prefix = v.flag & LVAR_ANYEND != 0;
        let ci = v.flag & LVAR_INCASE != 0;
        if v.flag & LVAR_SUBLEXEME != 0 {
            if compare_subnode(t, v.name, prefix, ci) {
                return success;
            }
        } else if ltree_label_match(v.name, t, prefix, ci) {
            return success;
        }
    }
    !success
}

fn check_cond(mut q: &[QLevel], mut t: &[&[u8]]) -> Result<bool> {
    errors::stack::check_stack_depth()?;
    while !q.is_empty() {
        let cq = &q[0];
        let (low, mut high) = if cq.flag & LQL_COUNT != 0 || cq.vars.is_empty() {
            (cq.low as usize, cq.high as usize)
        } else {
            (1, 1)
        };
        if high > t.len() {
            high = t.len();
        }
        if high < low {
            return Ok(false);
        }
        let nextq = &q[1..];
        for matchcnt in 0..high {
            if matchcnt >= low && check_cond(nextq, t)? {
                return Ok(true);
            }
            if !check_level(cq, t[0]) {
                return Ok(false);
            }
            t = &t[1..];
        }
        q = nextq;
    }
    Ok(t.is_empty())
}

fn ltq_regex(tree: &Datum, query: &Datum) -> Result<bool> {
    let names: Vec<&[u8]> = lt_of(tree).levels().collect();
    let q = read_lquery(query.as_bytes());
    check_cond(&q.levels, &names)
}

// --- ltxtquery ---

#[derive(Clone, Copy)]
struct Item {
    typ: i16,
    left: i16,
    val: i32,
    flag: u8,
    length: u8,
    distance: u16,
}

struct TxtQ<'a> {
    items: Vec<Item>,
    operand: &'a [u8],
}

fn read_txtq(b: &[u8]) -> TxtQ<'_> {
    let size = i32_at(b, 0) as usize;
    let items = (0..size)
        .map(|i| {
            let p = 4 + 12 * i;
            Item {
                typ: u16_at(b, p) as i16,
                left: u16_at(b, p + 2) as i16,
                val: i32_at(b, p + 4),
                flag: b[p + 8],
                length: b[p + 9],
                distance: u16_at(b, p + 10),
            }
        })
        .collect();
    TxtQ {
        items,
        operand: &b[4 + 12 * size..],
    }
}

/// matches ltxtquery_op.c ltree_execute.
fn ltree_execute(
    items: &[Item],
    cur: usize,
    calcnot: bool,
    chk: &dyn Fn(&Item) -> bool,
) -> Result<bool> {
    errors::stack::check_stack_depth()?;
    let it = &items[cur];
    if it.typ == VAL {
        Ok(chk(it))
    } else if it.val == b'!' as i32 {
        Ok(if calcnot {
            !ltree_execute(items, cur + 1, calcnot, chk)?
        } else {
            true
        })
    } else if it.val == b'&' as i32 {
        if ltree_execute(items, cur + it.left as usize, calcnot, chk)? {
            ltree_execute(items, cur + 1, calcnot, chk)
        } else {
            Ok(false)
        }
    } else if ltree_execute(items, cur + it.left as usize, calcnot, chk)? {
        Ok(true)
    } else {
        ltree_execute(items, cur + 1, calcnot, chk)
    }
}

fn ltxtq_exec(tree: &Datum, query: &Datum) -> Result<bool> {
    let q = read_txtq(query.as_bytes());
    let names: Vec<&[u8]> = lt_of(tree).levels().collect();
    let chk = |v: &Item| {
        let op = &q.operand[v.distance as usize..v.distance as usize + v.length as usize];
        let prefix = v.flag & LVAR_ANYEND != 0;
        let ci = v.flag & LVAR_INCASE != 0;
        names.iter().any(|level| {
            if v.flag & LVAR_SUBLEXEME != 0 {
                compare_subnode(level, op, prefix, ci)
            } else {
                ltree_label_match(op, level, prefix, ci)
            }
        })
    };
    ltree_execute(&q.items, 0, true, &chk)
}

// ltxtquery_io.c

struct QNodeT {
    typ: i32,
    val: i32,
    distance: i32,
    length: i32,
    flag: u16,
}

struct QState<'a> {
    s: &'a str,
    pos: usize,
    state: u8,
    count: i32,
    str: Vec<QNodeT>,
    op: Vec<u8>,
}

#[derive(PartialEq, Clone, Copy)]
enum Tok {
    End,
    Err,
    Val,
    Opr,
    Open,
    Close,
}

const WAITOPERAND: u8 = 1;
const INOPERAND: u8 = 2;
const WAITOPERATOR: u8 = 3;

fn is_c_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r')
}

impl QState<'_> {
    fn cur(&self) -> Option<char> {
        self.s[self.pos..].chars().next()
    }

    /// gettoken_query: (token, val, byte range of the operand, flag).
    fn gettoken(&mut self) -> Result<(Tok, i32, usize, usize, u16)> {
        let (mut start, mut len, mut flag) = (0usize, 0usize, 0u16);
        loop {
            let c = self.cur();
            let charlen = c.map_or(0, char::len_utf8);
            match self.state {
                WAITOPERAND => match c {
                    Some('!') => {
                        self.pos += 1;
                        return Ok((Tok::Opr, b'!' as i32, 0, 0, 0));
                    }
                    Some('(') => {
                        self.count += 1;
                        self.pos += 1;
                        return Ok((Tok::Open, 0, 0, 0, 0));
                    }
                    Some(c) if islabel(c) => {
                        self.state = INOPERAND;
                        start = self.pos;
                        len = charlen;
                        flag = 0;
                    }
                    Some(c) if is_c_space(c) => {}
                    _ => {
                        return Err(error!(sqlstate::SYNTAX_ERROR, "operand syntax error"));
                    }
                },
                INOPERAND => match c {
                    Some(c) if islabel(c) => {
                        if flag != 0 {
                            return Err(error!(sqlstate::SYNTAX_ERROR, "modifiers syntax error"));
                        }
                        len += charlen;
                    }
                    Some('%') => flag |= LVAR_SUBLEXEME as u16,
                    Some('@') => flag |= LVAR_INCASE as u16,
                    Some('*') => flag |= LVAR_ANYEND as u16,
                    _ => {
                        self.state = WAITOPERATOR;
                        return Ok((Tok::Val, 0, start, len, flag));
                    }
                },
                WAITOPERATOR => match c {
                    Some(c @ ('&' | '|')) => {
                        self.state = WAITOPERAND;
                        self.pos += 1;
                        return Ok((Tok::Opr, c as i32, 0, 0, 0));
                    }
                    Some(')') => {
                        self.pos += 1;
                        self.count -= 1;
                        return Ok((
                            if self.count < 0 { Tok::Err } else { Tok::Close },
                            0,
                            0,
                            0,
                            0,
                        ));
                    }
                    None => {
                        return Ok((
                            if self.count != 0 { Tok::Err } else { Tok::End },
                            0,
                            0,
                            0,
                            0,
                        ));
                    }
                    Some(' ') => {}
                    _ => return Ok((Tok::Err, 0, 0, 0, 0)),
                },
                _ => return Ok((Tok::Err, 0, 0, 0, 0)),
            }
            self.pos += charlen;
        }
    }

    fn pushquery(
        &mut self,
        typ: i32,
        val: i32,
        distance: i32,
        lenval: i32,
        flag: u16,
    ) -> Result<()> {
        if distance > 0xffff {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "value is too big"
            ));
        }
        if lenval > 0xff {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "operand is too long"
            ));
        }
        self.str.push(QNodeT {
            typ,
            val,
            distance,
            length: lenval,
            flag,
        });
        Ok(())
    }

    fn pushval_asis(&mut self, start: usize, lenval: usize, flag: u16) -> Result<()> {
        if lenval > 0xffff {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "word is too long"
            ));
        }
        let word = &self.s.as_bytes()[start..start + lenval];
        let crc = crc32_sz(word) as i32;
        let dist = self.op.len() as i32;
        self.pushquery(VAL as i32, crc, dist, lenval as i32, flag)?;
        self.op.extend(word);
        self.op.push(0);
        Ok(())
    }

    /// matches ltxtquery_io.c makepol.
    fn makepol(&mut self) -> Result<Tok> {
        const STACKDEPTH: usize = 32;
        errors::stack::check_stack_depth()?;
        let mut stack: Vec<i32> = Vec::new();
        let flush = |me: &mut Self, stack: &mut Vec<i32>| -> Result<()> {
            while let Some(&top) = stack.last() {
                if top == b'&' as i32 || top == b'!' as i32 {
                    stack.pop();
                    me.pushquery(OPR as i32, top, 0, 0, 0)?;
                } else {
                    break;
                }
            }
            Ok(())
        };
        loop {
            let (typ, val, start, len, flag) = self.gettoken()?;
            match typ {
                Tok::End => break,
                Tok::Val => {
                    self.pushval_asis(start, len, flag)?;
                    flush(self, &mut stack)?;
                }
                Tok::Opr => {
                    if !stack.is_empty() && val == b'|' as i32 {
                        self.pushquery(OPR as i32, val, 0, 0, 0)?;
                    } else {
                        if stack.len() >= STACKDEPTH {
                            return Err(error!(
                                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                                "ltxtquery is too complex"
                            ));
                        }
                        stack.push(val);
                    }
                }
                Tok::Open => {
                    if self.makepol()? == Tok::Err {
                        return Ok(Tok::Err);
                    }
                    flush(self, &mut stack)?;
                }
                Tok::Close => {
                    while let Some(top) = stack.pop() {
                        self.pushquery(OPR as i32, top, 0, 0, 0)?;
                    }
                    return Ok(Tok::End);
                }
                Tok::Err => {
                    return Err(error!(sqlstate::SYNTAX_ERROR, "syntax error"));
                }
            }
        }
        while let Some(top) = stack.pop() {
            self.pushquery(OPR as i32, top, 0, 0, 0)?;
        }
        Ok(Tok::End)
    }
}

fn findoprnd(ptr: &mut [Item], pos: &mut usize) -> Result<()> {
    errors::stack::check_stack_depth()?;
    let mypos = *pos;
    *pos += 1;
    if ptr[mypos].typ == VAL {
        ptr[mypos].left = 0;
    } else if ptr[mypos].val == b'!' as i32 {
        ptr[mypos].left = 1;
        findoprnd(ptr, pos)?;
    } else {
        findoprnd(ptr, pos)?;
        let delta = *pos - mypos;
        if delta > i16::MAX as usize {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "ltxtquery is too large"
            ));
        }
        ptr[mypos].left = delta as i16;
        findoprnd(ptr, pos)?;
    }
    Ok(())
}

/// matches ltxtquery_io.c queryin.
fn queryin(s: &str) -> Result<Datum> {
    let mut st = QState {
        s,
        pos: 0,
        state: WAITOPERAND,
        count: 0,
        str: Vec::new(),
        op: Vec::new(),
    };
    st.makepol()?;
    if st.str.is_empty() {
        return Err(error!(sqlstate::SYNTAX_ERROR, "syntax error").detail("Empty query.", args![]));
    }
    let (num, sumlen) = (st.str.len(), st.op.len());
    if num > (0x3fff_ffff - 8 - sumlen) / 12 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "ltxtquery is too large"
        ));
    }
    // the polish notation was pushed in reverse
    let mut items: Vec<Item> = st
        .str
        .iter()
        .rev()
        .map(|n| Item {
            typ: n.typ as i16,
            left: 0,
            val: n.val,
            flag: n.flag as u8,
            length: n.length as u8,
            distance: n.distance as u16,
        })
        .collect();
    let mut pos = 0;
    findoprnd(&mut items, &mut pos)?;
    let mut out = Vec::with_capacity(4 + 12 * num + sumlen);
    out.extend((num as i32).to_le_bytes());
    for it in &items {
        out.extend(it.typ.to_le_bytes());
        out.extend(it.left.to_le_bytes());
        out.extend(it.val.to_le_bytes());
        out.push(it.flag);
        out.push(it.length);
        out.extend(it.distance.to_le_bytes());
    }
    out.extend(&st.op);
    Ok(Datum::from_bytes(out))
}

struct Infix<'a> {
    items: &'a [Item],
    cur: usize,
    buf: Vec<u8>,
    op: &'a [u8],
}

fn infix(inf: &mut Infix, first: bool) -> Result<()> {
    errors::stack::check_stack_depth()?;
    let it = inf.items[inf.cur];
    if it.typ == VAL {
        let op = &inf.op[it.distance as usize..];
        let end = op.iter().position(|&c| c == 0).unwrap_or(op.len());
        inf.buf.extend(&op[..end]);
        if it.flag & LVAR_SUBLEXEME != 0 {
            inf.buf.push(b'%');
        }
        if it.flag & LVAR_INCASE != 0 {
            inf.buf.push(b'@');
        }
        if it.flag & LVAR_ANYEND != 0 {
            inf.buf.push(b'*');
        }
        inf.cur += 1;
    } else if it.val == b'!' as i32 {
        inf.buf.push(b'!');
        inf.cur += 1;
        let isopr = inf.items[inf.cur].typ == OPR;
        if isopr {
            inf.buf.extend(b"( ");
        }
        infix(inf, isopr)?;
        if isopr {
            inf.buf.extend(b" )");
        }
    } else {
        let op = it.val as u8;
        inf.cur += 1;
        if op == b'|' && !first {
            inf.buf.extend(b"( ");
        }
        let mut nrm = Infix {
            items: inf.items,
            cur: inf.cur,
            buf: Vec::new(),
            op: inf.op,
        };
        infix(&mut nrm, false)?;
        inf.cur = nrm.cur;
        infix(inf, false)?;
        inf.buf.push(b' ');
        inf.buf.push(op);
        inf.buf.push(b' ');
        inf.buf.extend(&nrm.buf);
        if op == b'|' && !first {
            inf.buf.extend(b" )");
        }
    }
    Ok(())
}

fn ltxtq_out(d: &Datum) -> Result<Datum> {
    let q = read_txtq(d.as_bytes());
    if q.items.is_empty() {
        return Err(error!(sqlstate::SYNTAX_ERROR, "syntax error").detail("Empty query.", args![]));
    }
    let mut inf = Infix {
        items: &q.items,
        cur: 0,
        buf: Vec::new(),
        op: q.operand,
    };
    infix(&mut inf, true)?;
    Ok(Datum::from_bytes(inf.buf))
}

// --- ltree functions (ltree_op.c) ---

fn cmp2(a: &[Datum]) -> i32 {
    ltree_compare(&lt_of(&a[0]), &lt_of(&a[1]))
}

fn hash_ltree(a: &Datum) -> u32 {
    let mut result = 1u32;
    for name in lt_of(a).levels() {
        let h = hash_bytes(name);
        result = (result << 5).wrapping_sub(result).wrapping_add(h);
    }
    result
}

fn hash_ltree_extended(a: &Datum, seed: u64) -> u64 {
    let l = lt_of(a);
    if l.n == 0 {
        return 1u64.wrapping_add(seed);
    }
    let mut result = 1u64;
    for name in l.levels() {
        let h = hash_bytes_extended(name, seed);
        result = (result << 5).wrapping_sub(result).wrapping_add(h);
    }
    result
}

fn inner_subltree(t: &Lt, startpos: i32, mut endpos: i32) -> Result<Datum> {
    if startpos < 0 || endpos < 0 || startpos as usize >= t.n || startpos > endpos {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid positions"
        ));
    }
    if endpos as usize > t.n {
        endpos = t.n as i32;
    }
    let (s, e) = (startpos as usize, endpos as usize);
    Ok(mk_ltree(t.levels().skip(s).take(e - s), e - s))
}

fn subpath(a: &[Datum]) -> Result<Datum> {
    let t = lt_of(&a[0]);
    let mut start = a[1].as_i32();
    let len = if a.len() == 3 { a[2].as_i32() } else { 0 };
    if start < 0 {
        start = (t.n as i32).wrapping_add(start);
    }
    let end = if len < 0 {
        (t.n as i32).wrapping_add(len)
    } else if len == 0 {
        if a.len() == 3 {
            start
        } else {
            MAX_LEVELS as i32
        }
    } else {
        start.wrapping_add(len)
    };
    inner_subltree(&t, start, end)
}

fn ltree_concat(a: &Lt, b: &Lt) -> Result<Datum> {
    let numlevel = a.n + b.n;
    if numlevel > MAX_LEVELS {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "number of ltree levels (%d) exceeds the maximum allowed (%d)",
            numlevel as i32,
            MAX_LEVELS as i32
        ));
    }
    let mut out = vec![0u8; 4];
    out[0..2].copy_from_slice(&(numlevel as u16).to_le_bytes());
    out.extend(&a.b[4..]);
    out.extend(&b.b[4..]);
    Ok(Datum::from_bytes(out))
}

fn text_ltree(d: &Datum) -> Result<Datum> {
    parse_ltree(ext::old::verify_utf8(d.as_bytes())?)
}

fn ltree_index(a: &[Datum]) -> Result<Datum> {
    let (x, y) = (lt_of(&a[0]), lt_of(&a[1]));
    let mut start = if a.len() == 3 { a[2].as_i32() } else { 0 };
    let (an, bn) = (x.n as i32, y.n as i32);
    if start < 0 {
        start = if -(start as i64) >= an as i64 {
            0
        } else {
            an + start
        };
    }
    if an - start < bn || an == 0 || bn == 0 {
        return Ok(Datum::from_i32(-1));
    }
    let xs: Vec<&[u8]> = x.levels().collect();
    let ys: Vec<&[u8]> = y.levels().collect();
    for i in 0..=(an - bn) {
        if i >= start && xs[i as usize..i as usize + ys.len()] == ys[..] {
            return Ok(Datum::from_i32(i));
        }
    }
    Ok(Datum::from_i32(-1))
}

/// lca_inner: the longest common ancestor, `None` if it would be empty.
fn lca_inner(a: &[Lt]) -> Option<Datum> {
    if a.is_empty() || a[0].n == 0 {
        return None;
    }
    let mut num = a[0].n - 1;
    for p in &a[1..] {
        if p.n == 0 {
            return None;
        } else if p.n == 1 {
            num = 0;
        } else {
            let tmp = num.min(p.n - 1);
            num = 0;
            for (i, (x, y)) in a[0].levels().zip(p.levels()).take(tmp).enumerate() {
                if x == y {
                    num = i + 1;
                } else {
                    break;
                }
            }
        }
    }
    Some(mk_ltree(a[0].levels().take(num), num))
}

// --- arrays (_ltree_op.c) ---

const ELEM: Elem = Elem {
    typ: 0,
    len: -1,
    byval: false,
    align: b'i',
    delim: b',',
};

fn array_items(d: &Datum) -> Result<Vec<Datum>> {
    let a = Array::decode(d.as_bytes(), &ELEM)?;
    if a.dims.len() > 1 {
        return Err(error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "array must be one-dimensional"
        ));
    }
    a.items
        .into_iter()
        .map(|x| {
            x.ok_or_else(|| {
                error!(
                    sqlstate::NULL_VALUE_NOT_ALLOWED,
                    "array must not contain nulls"
                )
            })
        })
        .collect()
}

/// array_iterator: the first element for which `f(element)` holds.
fn array_find(la: &Datum, f: &dyn Fn(&Datum) -> Result<bool>) -> Result<Option<Datum>> {
    for it in array_items(la)? {
        if f(&it)? {
            return Ok(Some(it));
        }
    }
    Ok(None)
}

fn isparent(p: &Datum, c: &Datum) -> bool {
    inner_isparent(&lt_of(c), &lt_of(p))
}

fn lt_q_regex(tree: &Datum, query: &Datum) -> Result<bool> {
    for q in array_items(query)? {
        if ltq_regex(tree, &q)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn _lt_q_regex(tree: &Datum, query: &Datum) -> Result<bool> {
    for q in array_items(query)? {
        if array_find(tree, &|t| ltq_regex(t, &q))?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn b(v: bool) -> Result<Datum> {
    Ok(Datum::from_bool(v))
}

fn stub(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "ltree support function cannot be called directly"
    ))
}

fn register(r: &mut Registry) {
    r.old_strict(&[
        ("ltree_in", |a| text_ltree(&a[0])),
        ("ltree_out", |a| {
            Ok(Datum::from_bytes(deparse_ltree(&lt_of(&a[0]))))
        }),
        ("lquery_in", |a| {
            parse_lquery(ext::old::verify_utf8(a[0].as_bytes())?)
        }),
        ("lquery_out", |a| {
            Ok(Datum::from_bytes(deparse_lquery(&read_lquery(
                a[0].as_bytes(),
            ))))
        }),
        ("ltxtq_in", |a| {
            queryin(ext::old::verify_utf8(a[0].as_bytes())?)
        }),
        ("ltxtq_out", |a| ltxtq_out(&a[0])),
        ("ltree_cmp", |a| Ok(Datum::from_i32(cmp2(a)))),
        ("ltree_lt", |a| b(cmp2(a) < 0)),
        ("ltree_le", |a| b(cmp2(a) <= 0)),
        ("ltree_eq", |a| b(cmp2(a) == 0)),
        ("ltree_ge", |a| b(cmp2(a) >= 0)),
        ("ltree_gt", |a| b(cmp2(a) > 0)),
        ("ltree_ne", |a| b(cmp2(a) != 0)),
        ("hash_ltree", |a| {
            Ok(Datum::from_i32(hash_ltree(&a[0]) as i32))
        }),
        ("hash_ltree_extended", |a| {
            Ok(Datum::from_i64(
                hash_ltree_extended(&a[0], a[1].as_i64() as u64) as i64,
            ))
        }),
        ("nlevel", |a| Ok(Datum::from_i32(lt_of(&a[0]).n as i32))),
        ("ltree_isparent", |a| b(isparent(&a[0], &a[1]))),
        ("ltree_risparent", |a| b(isparent(&a[1], &a[0]))),
        ("subltree", |a| {
            inner_subltree(&lt_of(&a[0]), a[1].as_i32(), a[2].as_i32())
        }),
        ("subpath", subpath),
        ("ltree_index", ltree_index),
        ("ltree_addltree", |a| {
            ltree_concat(&lt_of(&a[0]), &lt_of(&a[1]))
        }),
        ("ltree_addtext", |a| {
            let t = text_ltree(&a[1])?;
            ltree_concat(&lt_of(&a[0]), &lt_of(&t))
        }),
        ("ltree_textadd", |a| {
            let t = text_ltree(&a[0])?;
            ltree_concat(&lt_of(&t), &lt_of(&a[1]))
        }),
        ("ltree2text", |a| {
            Ok(Datum::from_bytes(deparse_ltree(&lt_of(&a[0]))))
        }),
        ("text2ltree", |a| text_ltree(&a[0])),
        ("ltq_regex", |a| b(ltq_regex(&a[0], &a[1])?)),
        ("ltq_rregex", |a| b(ltq_regex(&a[1], &a[0])?)),
        ("lt_q_regex", |a| b(lt_q_regex(&a[0], &a[1])?)),
        ("lt_q_rregex", |a| b(lt_q_regex(&a[1], &a[0])?)),
        ("ltxtq_exec", |a| b(ltxtq_exec(&a[0], &a[1])?)),
        ("ltxtq_rexec", |a| b(ltxtq_exec(&a[1], &a[0])?)),
        ("_ltree_isparent", |a| {
            b(array_find(&a[0], &|t| Ok(isparent(t, &a[1])))?.is_some())
        }),
        ("_ltree_r_isparent", |a| {
            b(array_find(&a[1], &|t| Ok(isparent(t, &a[0])))?.is_some())
        }),
        ("_ltree_risparent", |a| {
            b(array_find(&a[0], &|t| Ok(isparent(&a[1], t)))?.is_some())
        }),
        ("_ltree_r_risparent", |a| {
            b(array_find(&a[1], &|t| Ok(isparent(&a[0], t)))?.is_some())
        }),
        ("_ltq_regex", |a| {
            b(array_find(&a[0], &|t| ltq_regex(t, &a[1]))?.is_some())
        }),
        ("_ltq_rregex", |a| {
            b(array_find(&a[1], &|t| ltq_regex(t, &a[0]))?.is_some())
        }),
        ("_lt_q_regex", |a| b(_lt_q_regex(&a[0], &a[1])?)),
        ("_lt_q_rregex", |a| b(_lt_q_regex(&a[1], &a[0])?)),
        ("_ltxtq_exec", |a| {
            b(array_find(&a[0], &|t| ltxtq_exec(t, &a[1]))?.is_some())
        }),
        ("_ltxtq_rexec", |a| {
            b(array_find(&a[1], &|t| ltxtq_exec(t, &a[0]))?.is_some())
        }),
        ("ltree_gist_in", |_| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot accept a value of type %s", "ltree_gist"
            ))
        }),
        ("ltree_gist_out", |_| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot display a value of type %s", "ltree_gist"
            ))
        }),
        ("ltree_recv", stub),
        ("ltree_send", stub),
        ("lquery_recv", stub),
        ("lquery_send", stub),
        ("ltxtq_recv", stub),
        ("ltxtq_send", stub),
        ("ltreeparentsel", stub),
        ("ltree_compress", stub),
        ("ltree_decompress", stub),
        ("ltree_same", stub),
        ("ltree_union", stub),
        ("ltree_penalty", stub),
        ("ltree_picksplit", stub),
        ("ltree_gist_options", stub),
        ("_ltree_compress", stub),
        ("_ltree_same", stub),
        ("_ltree_union", stub),
        ("_ltree_penalty", stub),
        ("_ltree_picksplit", stub),
        ("_ltree_gist_options", stub),
    ]);
    // all of these are strict and can return NULL
    r.old_with_cx(&[
        ("lca", |_, a| nullable(a, "lca")),
        ("_lca", |_, a| nullable(a, "_lca")),
        ("_ltree_extract_isparent", |_, a| {
            nullable(a, "_ltree_extract_isparent")
        }),
        ("_ltree_extract_risparent", |_, a| {
            nullable(a, "_ltree_extract_risparent")
        }),
        ("_ltq_extract_regex", |_, a| {
            nullable(a, "_ltq_extract_regex")
        }),
        ("_ltxtq_extract_exec", |_, a| {
            nullable(a, "_ltxtq_extract_exec")
        }),
    ]);
    r.add(
        "ltree_consistent",
        Function::Gist(|_, o| {
            Ok(Arc::new(LtreeGist {
                siglen: int_option(o, "siglen").unwrap_or(SIGLEN_DEFAULT),
            }))
        }),
    );
    r.add(
        "_ltree_consistent",
        Function::Gist(|_, o| {
            Ok(Arc::new(ALtreeGist {
                siglen: int_option(o, "siglen").unwrap_or(ASIGLEN_DEFAULT),
            }))
        }),
    );
}

fn nullable(a: &[Option<Datum>], symbol: &str) -> Result<Option<Datum>> {
    let Some(args) = a.iter().cloned().collect::<Option<Vec<_>>>() else {
        return Ok(None);
    };
    (native(symbol).expect("ltree native"))(&args)
}

type NullableFn = fn(&[Datum]) -> Result<Option<Datum>>;

fn native(symbol: &str) -> Option<NullableFn> {
    fn extract(a: &[Datum], f: &dyn Fn(&Datum) -> Result<bool>) -> Result<Option<Datum>> {
        array_find(&a[0], f)
    }
    Some(match symbol {
        "lca" => |a| Ok(lca_inner(&a.iter().map(lt_of).collect::<Vec<_>>())),
        "_lca" => |a| {
            let items = array_items(&a[0])?;
            // _lca hands lca_inner the elements in reverse
            let v: Vec<Lt> = items.iter().rev().map(lt_of).collect();
            Ok(lca_inner(&v))
        },
        "_ltree_extract_isparent" => |a| extract(a, &|t| Ok(isparent(t, &a[1]))),
        "_ltree_extract_risparent" => |a| extract(a, &|t| Ok(isparent(&a[1], t))),
        "_ltq_extract_regex" => |a| extract(a, &|t| ltq_regex(t, &a[1])),
        "_ltxtq_extract_exec" => |a| extract(a, &|t| ltxtq_exec(t, &a[1])),
        _ => return None,
    })
}

// --- GiST (ltree_gist.c, _ltree_gist.c) ---

fn getbit(sign: &[u8], bit: usize) -> bool {
    (sign[bit / 8] >> (bit % 8)) & 1 != 0
}

fn setbit(sign: &mut [u8], bit: usize) {
    sign[bit / 8] |= 1 << (bit % 8);
}

fn hashval(val: i32, siglen: usize) -> usize {
    (val as u32 as usize) % (siglen * 8)
}

fn hashing(sign: &mut [u8], t: &Lt, siglen: usize) {
    for name in t.levels() {
        setbit(sign, hashval(crc32_sz(name) as i32, siglen));
    }
}

/// A view of an `ltree_gist` key.
struct Key<'a> {
    flag: u32,
    b: &'a [u8],
}

impl<'a> Key<'a> {
    fn read(d: &'a Datum) -> Key<'a> {
        let b = d.as_bytes();
        Key {
            flag: u32::from_le_bytes(b[0..4].try_into().unwrap()),
            b,
        }
    }
    fn alltrue(&self) -> bool {
        self.flag & LTG_ALLTRUE != 0
    }
    fn onenode(&self) -> bool {
        self.flag & LTG_ONENODE != 0
    }
    fn sign(&self, siglen: usize) -> &'a [u8] {
        &self.b[4..4 + siglen]
    }
    /// The ltree varlena at `off`: the node and its size with header.
    fn node_at(&self, off: usize) -> (Lt<'a>, usize) {
        let sz = (u32::from_le_bytes(self.b[off..off + 4].try_into().unwrap()) >> 2) as usize;
        (Lt::new(&self.b[off + 4..off + sz]), sz)
    }
    fn lnode_pos(&self, siglen: usize) -> usize {
        4 + if self.alltrue() { 0 } else { siglen }
    }
    fn lnode(&self, siglen: usize) -> Lt<'a> {
        self.node_at(self.lnode_pos(siglen)).0
    }
    fn rnode(&self, siglen: usize) -> Lt<'a> {
        let off = self.lnode_pos(siglen);
        if self.flag & LTG_NORIGHT != 0 {
            self.node_at(off).0
        } else {
            let (_, sz) = self.node_at(off);
            self.node_at(off + sz).0
        }
    }
    fn getl(&self, siglen: usize) -> Lt<'a> {
        if self.onenode() {
            self.node_at(4).0
        } else {
            self.lnode(siglen)
        }
    }
    fn getr(&self, siglen: usize) -> Lt<'a> {
        if self.onenode() {
            self.node_at(4).0
        } else {
            self.rnode(siglen)
        }
    }
}

fn iseq(a: &Lt, b: &Lt) -> bool {
    a.n == b.n && ltree_compare(a, b) == 0
}

fn varlena(l: &Lt, out: &mut Vec<u8>) {
    out.extend((((l.b.len() + 4) as u32) << 2).to_le_bytes());
    out.extend(l.b);
}

/// ltree_gist_alloc: the key's datum. `siglen == 0` makes a ONENODE key.
fn gist_alloc(
    isalltrue: bool,
    sign: Option<&[u8]>,
    siglen: usize,
    left: Option<&Lt>,
    right: Option<&Lt>,
) -> Datum {
    let mut flag = 0u32;
    let mut body = Vec::new();
    if siglen > 0 {
        if isalltrue {
            flag |= LTG_ALLTRUE;
        } else if let Some(s) = sign {
            body.extend(&s[..siglen]);
        } else {
            body.resize(siglen, 0);
        }
        if let Some(l) = left {
            varlena(l, &mut body);
            match right {
                Some(r) if !iseq(l, r) => varlena(r, &mut body),
                _ => flag |= LTG_NORIGHT,
            }
        }
    } else {
        flag = LTG_ONENODE;
        varlena(left.expect("onenode"), &mut body);
    }
    let mut out = flag.to_le_bytes().to_vec();
    out.extend(body);
    Datum::from_bytes(out)
}

fn all_ones(sign: &[u8]) -> bool {
    sign.iter().all(|&b| b == 0xff)
}

fn or_into(dst: &mut [u8], src: &[u8]) {
    for (x, y) in dst.iter_mut().zip(src) {
        *x |= y;
    }
}

pub struct LtreeGist {
    pub siglen: usize,
}

fn gist_isparent(key: &Key, query: &Lt, siglen: usize) -> bool {
    let (l, r) = (key.getl(siglen), key.getr(siglen));
    (0..=query.n).rev().any(|i| {
        let q = query.trunc(i);
        ltree_compare(&q, &l) >= 0 && ltree_compare(&q, &r) <= 0
    })
}

fn gist_ischild(key: &Key, query: &Lt, siglen: usize) -> bool {
    let left = key.getl(siglen).trunc(query.n);
    let right = key.getr(siglen).trunc(query.n);
    ltree_compare(query, &left) >= 0 && ltree_compare(query, &right) <= 0
}

fn can_look_sign(flag: u16) -> bool {
    flag & (LQL_NOT | LVAR_ANYEND as u16 | LVAR_SUBLEXEME as u16) == 0
}

fn gist_qe(key: &Key, q: &LQuery, siglen: usize) -> bool {
    if key.alltrue() {
        return true;
    }
    let sign = key.sign(siglen);
    q.levels.iter().all(|lvl| {
        lvl.vars.is_empty()
            || !can_look_sign(lvl.flag)
            || lvl
                .vars
                .iter()
                .any(|v| getbit(sign, hashval(v.val, siglen)))
    })
}

fn gist_tqcmp(t: &Lt, q: &LQuery) -> i32 {
    for (al, ql) in t.levels().zip(q.levels.iter().take(q.firstgood)) {
        let bl = ql.vars[0].name;
        let m = al.len().min(bl.len());
        let res = memcmp(&al[..m], &bl[..m]);
        if res == 0 {
            if al.len() != bl.len() {
                return al.len() as i32 - bl.len() as i32;
            }
        } else {
            return res;
        }
    }
    t.n.min(q.firstgood) as i32 - q.firstgood as i32
}

fn gist_between(key: &Key, q: &LQuery, siglen: usize) -> bool {
    if q.firstgood == 0 {
        return true;
    }
    if gist_tqcmp(&key.getl(siglen), q) > 0 {
        return false;
    }
    gist_tqcmp(&key.getr(siglen), q) >= 0
}

fn gist_qtxt(key: &Key, query: &Datum, siglen: usize) -> Result<bool> {
    if key.alltrue() {
        return Ok(true);
    }
    let sign = key.sign(siglen);
    let q = read_txtq(query.as_bytes());
    ltree_execute(&q.items, 0, false, &|v| {
        !can_look_sign(v.flag as u16) || getbit(sign, hashval(v.val, siglen))
    })
}

impl GistOpclass for LtreeGist {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if leaf {
            Ok(gist_alloc(false, None, 0, Some(&lt_of(v)), None))
        } else {
            Ok(v.clone())
        }
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let siglen = self.siglen;
        let mut base = vec![0u8; siglen];
        let (mut left, mut right): (Option<Lt>, Option<Lt>) = (None, None);
        let mut isalltrue = false;
        for d in keys {
            let cur = Key::read(d);
            if cur.onenode() {
                let t = cur.getl(siglen);
                hashing(&mut base, &t, siglen);
                if left.is_none_or(|l| ltree_compare(&l, &t) > 0) {
                    left = Some(t);
                }
                if right.is_none_or(|r| ltree_compare(&r, &t) < 0) {
                    right = Some(t);
                }
            } else {
                if isalltrue || cur.alltrue() {
                    isalltrue = true;
                } else {
                    or_into(&mut base, cur.sign(siglen));
                }
                let t = cur.lnode(siglen);
                if left.is_none_or(|l| ltree_compare(&l, &t) > 0) {
                    left = Some(t);
                }
                let t = cur.rnode(siglen);
                if right.is_none_or(|r| ltree_compare(&r, &t) < 0) {
                    right = Some(t);
                }
            }
        }
        if !isalltrue {
            isalltrue = all_ones(&base);
        }
        Ok(gist_alloc(
            isalltrue,
            Some(&base),
            siglen,
            left.as_ref(),
            right.as_ref(),
        ))
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        let (o, n) = (Key::read(orig), Key::read(add));
        let siglen = self.siglen;
        let cmpl = ltree_compare_distance(&o.getl(siglen), &n.getl(siglen));
        let cmpr = ltree_compare_distance(&n.getr(siglen), &o.getr(siglen));
        Ok(cmpl.max(0.0) + cmpr.max(0.0))
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let siglen = self.siglen;
        let maxoff = keys.len();
        let kk: Vec<Key> = keys.iter().map(Key::read).collect();
        let mut arr: Vec<(usize, Lt)> = (1..=maxoff).map(|j| (j, kk[j - 1].getl(siglen))).collect();
        ext::old::util::pg_qsort(&mut arr, &mut |a, b| ltree_compare(&a.1, &b.1));
        let (mut ls, mut rs) = (vec![0u8; siglen], vec![0u8; siglen]);
        let (mut lisat, mut risat) = (false, false);
        let (mut lu_r, mut ru_r): (Option<Lt>, Option<Lt>) = (None, None);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for j in 1..=maxoff {
            let (idx, _) = arr[j - 1];
            let lu = &kk[idx - 1];
            let (side_r, side_s, sat, list) = if j <= maxoff / 2 {
                (&mut lu_r, &mut ls, &mut lisat, &mut left)
            } else {
                (&mut ru_r, &mut rs, &mut risat, &mut right)
            };
            list.push(idx as u16);
            let r = lu.getr(siglen);
            if side_r.is_none_or(|x| ltree_compare(&r, &x) > 0) {
                *side_r = Some(r);
            }
            if lu.onenode() {
                hashing(side_s, &lu.getl(siglen), siglen);
            } else if *sat || lu.alltrue() {
                *sat = true;
            } else {
                or_into(side_s, lu.sign(siglen));
            }
        }
        if !lisat {
            lisat = all_ones(&ls);
        }
        if !risat {
            risat = all_ones(&rs);
        }
        let lu_l = kk[arr[0].0 - 1].getl(siglen);
        let ru_l = kk[arr[maxoff / 2].0 - 1].getl(siglen);
        Ok(Split {
            left,
            right,
            ldatum: gist_alloc(lisat, Some(&ls), siglen, Some(&lu_l), lu_r.as_ref()),
            rdatum: gist_alloc(risat, Some(&rs), siglen, Some(&ru_l), ru_r.as_ref()),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        let (a, b) = (Key::read(a), Key::read(b));
        let siglen = self.siglen;
        if a.onenode() != b.onenode() {
            return Ok(false);
        }
        if a.onenode() {
            return Ok(iseq(&a.getl(siglen), &b.getl(siglen)));
        }
        if a.alltrue() != b.alltrue()
            || !iseq(&a.lnode(siglen), &b.lnode(siglen))
            || !iseq(&a.rnode(siglen), &b.rnode(siglen))
        {
            return Ok(false);
        }
        Ok(a.alltrue() || a.sign(siglen) == b.sign(siglen))
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let siglen = self.siglen;
        let k = Key::read(key);
        let q = || lt_of(query);
        let res = match strategy {
            1 => {
                if leaf {
                    ltree_compare(&q(), &k.getl(siglen)) > 0
                } else {
                    ltree_compare(&q(), &k.getl(siglen)) >= 0
                }
            }
            2 => ltree_compare(&q(), &k.getl(siglen)) >= 0,
            3 => {
                if leaf {
                    ltree_compare(&q(), &k.getl(siglen)) == 0
                } else {
                    ltree_compare(&q(), &k.getl(siglen)) >= 0
                        && ltree_compare(&q(), &k.getr(siglen)) <= 0
                }
            }
            4 => ltree_compare(&q(), &k.getr(siglen)) <= 0,
            5 => {
                if leaf {
                    ltree_compare(&q(), &k.getr(siglen)) < 0
                } else {
                    ltree_compare(&q(), &k.getr(siglen)) <= 0
                }
            }
            10 => {
                if leaf {
                    inner_isparent(&q(), &k.getl(siglen))
                } else {
                    gist_isparent(&k, &q(), siglen)
                }
            }
            11 => {
                if leaf {
                    inner_isparent(&k.getl(siglen), &q())
                } else {
                    gist_ischild(&k, &q(), siglen)
                }
            }
            12 | 13 => {
                if leaf {
                    let names: Vec<&[u8]> = k.getl(siglen).levels().collect();
                    check_cond(&read_lquery(query.as_bytes()).levels, &names)?
                } else {
                    let lq = read_lquery(query.as_bytes());
                    gist_qe(&k, &lq, siglen) && gist_between(&k, &lq, siglen)
                }
            }
            14 | 15 => {
                if leaf {
                    let node = Datum::from_bytes(k.getl(siglen).b.to_vec());
                    ltxtq_exec(&node, query)?
                } else {
                    gist_qtxt(&k, query, siglen)?
                }
            }
            16 | 17 => {
                if leaf {
                    let node = Datum::from_bytes(k.getl(siglen).b.to_vec());
                    lt_q_regex(&node, query)?
                } else {
                    let mut found = false;
                    for qd in array_items(query)? {
                        let lq = read_lquery(qd.as_bytes());
                        if gist_qe(&k, &lq, siglen) && gist_between(&k, &lq, siglen) {
                            found = true;
                            break;
                        }
                    }
                    found
                }
            }
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized StrategyNumber: %d", strategy as i32
                ));
            }
        };
        Ok((res, false))
    }
}

// gist__ltree_ops

pub struct ALtreeGist {
    pub siglen: usize,
}

/// A signature-only key: `u32 flag`, then the signature unless ALLTRUE.
struct AKey {
    alltrue: bool,
    sign: Vec<u8>,
}

impl AKey {
    fn read(d: &Datum, siglen: usize) -> AKey {
        let k = Key::read(d);
        if k.alltrue() {
            AKey {
                alltrue: true,
                sign: Vec::new(),
            }
        } else {
            AKey {
                alltrue: false,
                sign: k.sign(siglen).to_vec(),
            }
        }
    }
    fn datum(&self) -> Datum {
        let mut out = (if self.alltrue { LTG_ALLTRUE } else { 0 })
            .to_le_bytes()
            .to_vec();
        out.extend(&self.sign);
        Datum::from_bytes(out)
    }
}

fn hemdist(a: &AKey, b: &AKey, siglen: usize) -> i32 {
    let ones = |s: &[u8]| s.iter().map(|x| x.count_ones() as i32).sum::<i32>();
    match (a.alltrue, b.alltrue) {
        (true, true) => 0,
        (true, false) => (siglen * 8) as i32 - ones(&b.sign),
        (false, true) => (siglen * 8) as i32 - ones(&a.sign),
        _ => a
            .sign
            .iter()
            .zip(&b.sign)
            .map(|(x, y)| (x ^ y).count_ones() as i32)
            .sum(),
    }
}

fn wish_f(a: i32, b: i32, c: f64) -> f64 {
    let d = a.wrapping_sub(b);
    -(d.wrapping_mul(d).wrapping_mul(d) as f64) * c
}

impl GistOpclass for ALtreeGist {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        let siglen = self.siglen;
        if leaf {
            let mut sign = vec![0u8; siglen];
            for it in array_items(v)? {
                hashing(&mut sign, &lt_of(&it), siglen);
            }
            return Ok(AKey {
                alltrue: false,
                sign,
            }
            .datum());
        }
        let k = AKey::read(v, siglen);
        if !k.alltrue && all_ones(&k.sign) {
            return Ok(AKey {
                alltrue: true,
                sign: Vec::new(),
            }
            .datum());
        }
        Ok(v.clone())
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut sign = vec![0u8; self.siglen];
        for d in keys {
            let k = AKey::read(d, self.siglen);
            if k.alltrue {
                return Ok(AKey {
                    alltrue: true,
                    sign: Vec::new(),
                }
                .datum());
            }
            or_into(&mut sign, &k.sign);
        }
        Ok(AKey {
            alltrue: false,
            sign,
        }
        .datum())
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        let siglen = self.siglen;
        Ok(hemdist(&AKey::read(orig, siglen), &AKey::read(add, siglen), siglen) as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let siglen = self.siglen;
        let k: Vec<AKey> = keys.iter().map(|d| AKey::read(d, siglen)).collect();
        let mut maxoff = k.len() - 1;
        let (mut seed_1, mut seed_2) = (0usize, 0usize);
        let mut waste = -1;
        for i in 1..maxoff {
            for j in i + 1..=maxoff {
                let w = hemdist(&k[i - 1], &k[j - 1], siglen);
                if w > waste {
                    waste = w;
                    seed_1 = i;
                    seed_2 = j;
                }
            }
        }
        if seed_1 == 0 || seed_2 == 0 {
            seed_1 = 1;
            seed_2 = 2;
        }
        let dup = |b: &AKey| AKey {
            alltrue: b.alltrue,
            sign: b.sign.clone(),
        };
        let mut datum_l = dup(&k[seed_1 - 1]);
        let mut datum_r = dup(&k[seed_2 - 1]);
        maxoff += 1;
        let mut cost: Vec<(usize, i32)> = (1..=maxoff)
            .map(|j| {
                let a = hemdist(&datum_l, &k[j - 1], siglen);
                let b = hemdist(&datum_r, &k[j - 1], siglen);
                (j, (a - b).abs())
            })
            .collect();
        ext::old::util::pg_qsort(&mut cost, &mut |a, b| a.1.wrapping_sub(b.1));
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for (j, _) in cost {
            if j == seed_1 {
                left.push(j as u16);
                continue;
            } else if j == seed_2 {
                right.push(j as u16);
                continue;
            }
            let kj = &k[j - 1];
            let a = hemdist(&datum_l, kj, siglen);
            let b = hemdist(&datum_r, kj, siglen);
            let wish = wish_f(left.len() as i32, right.len() as i32, 0.00001);
            let (side, list) = if (a as f64) < b as f64 + wish {
                (&mut datum_l, &mut left)
            } else {
                (&mut datum_r, &mut right)
            };
            if side.alltrue || kj.alltrue {
                if !side.alltrue {
                    side.sign.fill(0xff);
                }
            } else {
                or_into(&mut side.sign, &kj.sign);
            }
            list.push(j as u16);
        }
        Ok(Split {
            left,
            right,
            ldatum: datum_l.datum(),
            rdatum: datum_r.datum(),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        let (a, b) = (AKey::read(a, self.siglen), AKey::read(b, self.siglen));
        Ok(match (a.alltrue, b.alltrue) {
            (true, true) => true,
            (false, false) => a.sign == b.sign,
            _ => false,
        })
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        _leaf: bool,
    ) -> Result<(bool, bool)> {
        let siglen = self.siglen;
        let k = Key::read(key);
        let res = match strategy {
            10 | 11 => {
                k.alltrue()
                    || lt_of(query)
                        .levels()
                        .all(|n| getbit(k.sign(siglen), hashval(crc32_sz(n) as i32, siglen)))
            }
            12 | 13 => gist_qe(&k, &read_lquery(query.as_bytes()), siglen),
            14 | 15 => gist_qtxt(&k, query, siglen)?,
            16 | 17 => {
                let mut found = false;
                for qd in array_items(query)? {
                    if gist_qe(&k, &read_lquery(qd.as_bytes()), siglen) {
                        found = true;
                        break;
                    }
                }
                found
            }
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized StrategyNumber: %d", strategy as i32
                ));
            }
        };
        Ok((res, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lq(s: &str) -> String {
        let d = parse_lquery(s).unwrap();
        String::from_utf8(deparse_lquery(&read_lquery(d.as_bytes()))).unwrap()
    }

    #[test]
    fn ltree_roundtrip_and_cmp() {
        let a = parse_ltree("Top.Child1.Child2").unwrap();
        assert_eq!(deparse_ltree(&lt_of(&a)), b"Top.Child1.Child2");
        let b = parse_ltree("Top.Child1").unwrap();
        assert!(ltree_compare(&lt_of(&a), &lt_of(&b)) > 0);
        assert!(inner_isparent(&lt_of(&a), &lt_of(&b)));
        assert!(parse_ltree("1..3").is_err());
    }

    #[test]
    fn lquery_roundtrip_and_match() {
        assert_eq!(lq("*.1|2@*.!3{1,2}.*{,5}"), "*.1|2@*.!3{1,2}.*{,5}");
        assert_eq!(lq("*{0,}"), "*");
        let t = parse_ltree("1.2.3").unwrap();
        let q = parse_lquery("*.2.*").unwrap();
        assert!(ltq_regex(&t, &q).unwrap());
        let q = parse_lquery("*.4.*").unwrap();
        assert!(!ltq_regex(&t, &q).unwrap());
    }

    #[test]
    fn ltxtquery_roundtrip() {
        let q = queryin("a & (b | !c)").unwrap();
        let s = ltxtq_out(&q).unwrap();
        assert_eq!(s.as_bytes(), b"a & ( b | !c )");
        let t = parse_ltree("a.b").unwrap();
        assert!(ltxtq_exec(&t, &q).unwrap());
    }
}
