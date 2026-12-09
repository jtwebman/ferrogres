//! contrib/seg/seg.c, segparse.y and segscan.l: the `seg` type (12 bytes:
//! float4 lower, float4 upper, then the chars l_sigd, u_sigd, l_ext, u_ext)
//! and its GiST opclass.

use ext::old::gist::{GistOpclass, Split};
use ext::old::{Datum, Function, Library, Oid, Registry, Result, args, error, errors, sqlstate};
use std::sync::Arc;

pub const LIBRARY: Library = Library {
    name: "seg",
    register,
};

const FLT_DIG: i32 = 6;

#[derive(Clone, Copy, Debug)]
struct Seg {
    lower: f32,
    upper: f32,
    l_sigd: u8,
    u_sigd: u8,
    l_ext: u8,
    u_ext: u8,
}

impl Seg {
    fn read(d: &Datum) -> Seg {
        let b = d.as_bytes();
        Seg {
            lower: f32::from_le_bytes(b[0..4].try_into().unwrap()),
            upper: f32::from_le_bytes(b[4..8].try_into().unwrap()),
            l_sigd: b[8],
            u_sigd: b[9],
            l_ext: b[10],
            u_ext: b[11],
        }
    }
    fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(12);
        v.extend_from_slice(&self.lower.to_le_bytes());
        v.extend_from_slice(&self.upper.to_le_bytes());
        v.extend_from_slice(&[self.l_sigd, self.u_sigd, self.l_ext, self.u_ext]);
        Datum::from_bytes(v)
    }
}

// --- input: segparse.y / segscan.l ---

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tok<'a> {
    Float(&'a str),
    Range,
    Plumin,
    /// `<`, `>` or `~`.
    Ext(u8),
    Other(&'a str),
    End,
}

/// `{float}` at the start of `s`: the match length (0 for none).
fn scan_float(s: &[u8]) -> usize {
    let digits = |p: usize| {
        s[p.min(s.len())..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    let p = usize::from(matches!(s.first(), Some(b'+' | b'-')));
    let n = digits(p);
    if n == 0 {
        return 0;
    }
    let mut len = p + n;
    if s.get(len) == Some(&b'.') && digits(len + 1) > 0 {
        len += 1 + digits(len + 1);
    }
    if matches!(s.get(len), Some(b'e' | b'E')) {
        let q = len + 1 + usize::from(matches!(s.get(len + 1), Some(b'+' | b'-')));
        let n = digits(q);
        if n > 0 {
            len = q + n;
        }
    }
    len
}

fn tokens(s: &str) -> Vec<Tok<'_>> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let n = scan_float(&b[i..]);
        if n > 0 {
            out.push(Tok::Float(&s[i..i + n]));
            i += n;
            continue;
        }
        let rest = &s[i..];
        if rest.starts_with("...") {
            out.push(Tok::Range);
            i += 3;
        } else if rest.starts_with("..") {
            out.push(Tok::Range);
            i += 2;
        } else if rest.starts_with("'+-'") || rest.starts_with("(+-)") {
            out.push(Tok::Plumin);
            i += 4;
        } else {
            match b[i] {
                c @ (b'<' | b'>' | b'~') => out.push(Tok::Ext(c)),
                b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b => {}
                _ => {
                    let len = rest.chars().next().map_or(1, char::len_utf8);
                    out.push(Tok::Other(&s[i..i + len]));
                    i += len;
                    continue;
                }
            }
            i += 1;
        }
    }
    out.push(Tok::End);
    out
}

fn syntax_error(t: Tok) -> errors::PgError {
    let e = error!(sqlstate::SYNTAX_ERROR, "bad seg representation");
    let text = match t {
        Tok::End => return e.detail("%s at end of input", args!["syntax error"]),
        Tok::Float(s) | Tok::Other(s) => s.to_string(),
        Tok::Range => "..".to_string(),
        Tok::Plumin => "(+-)".to_string(),
        Tok::Ext(c) => (c as char).to_string(),
    };
    e.detail("%s at or near \"%s\"", args!["syntax error", text.as_str()])
}

struct Bnd {
    val: f32,
    ext: u8,
    sigd: u8,
}

fn sig_digits(v: &str) -> u8 {
    significant_digits(v).min(FLT_DIG) as u8
}

/// seg.c significant_digits.
fn significant_digits(s: &str) -> i32 {
    let b = s.as_bytes();
    let mut p = 0;
    let mut zeroes = 1;
    while p < b.len() && matches!(b[p], b'0' | b'+' | b'-') {
        p += 1;
    }
    while p < b.len() && matches!(b[p], b'0' | b'.') {
        if b[p] != b'.' {
            zeroes += 1;
        }
        p += 1;
    }
    let mut n = 0;
    while p < b.len() && (b[p].is_ascii_digit() || b[p] == b'.') {
        if b[p] != b'.' {
            n += 1;
        }
        p += 1;
    }
    if n == 0 { zeroes } else { n }
}

struct Parser<'a> {
    t: Vec<Tok<'a>>,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Tok<'a> {
        self.t[self.pos]
    }
    fn next(&mut self) -> Tok<'a> {
        let t = self.t[self.pos];
        if self.pos + 1 < self.t.len() {
            self.pos += 1;
        }
        t
    }
    fn float(&mut self, f: &str) -> Result<f32> {
        // seg_atof: float4in_internal
        ext::old::float4in(f)
    }
    /// `boundary: SEGFLOAT | EXTENSION SEGFLOAT`
    fn boundary(&mut self) -> Result<Bnd> {
        let mut ext = 0;
        let mut t = self.next();
        if let Tok::Ext(c) = t {
            ext = c;
            t = self.next();
        }
        match t {
            Tok::Float(f) => Ok(Bnd {
                val: self.float(f)?,
                ext,
                sigd: sig_digits(f),
            }),
            t => Err(syntax_error(t)),
        }
    }
}

fn parse(s: &str) -> Result<Seg> {
    let mut p = Parser {
        t: tokens(s),
        pos: 0,
    };
    let r = if p.peek() == Tok::Range {
        p.next();
        let b = p.boundary()?;
        Seg {
            lower: f32::NEG_INFINITY,
            upper: b.val,
            l_sigd: 0,
            u_sigd: b.sigd,
            l_ext: b'-',
            u_ext: b.ext,
        }
    } else {
        let b1 = p.boundary()?;
        match p.peek() {
            Tok::Plumin => {
                p.next();
                let d = match p.next() {
                    Tok::Float(f) => Bnd {
                        val: p.float(f)?,
                        ext: 0,
                        sigd: sig_digits(f),
                    },
                    t => return Err(syntax_error(t)),
                };
                let (lower, upper) = (b1.val - d.val, b1.val + d.val);
                let m = b1.sigd.max(d.sigd);
                Seg {
                    lower,
                    upper,
                    l_sigd: sig_digits(&errors::fmt_g(lower as f64, 6)).max(m),
                    u_sigd: sig_digits(&errors::fmt_g(upper as f64, 6)).max(m),
                    l_ext: 0,
                    u_ext: 0,
                }
            }
            Tok::Range => {
                p.next();
                if matches!(p.peek(), Tok::Float(_) | Tok::Ext(_)) {
                    let b2 = p.boundary()?;
                    if b1.val > b2.val {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "swapped boundaries: %g is greater than %g",
                            b1.val as f64,
                            b2.val as f64
                        ));
                    }
                    Seg {
                        lower: b1.val,
                        upper: b2.val,
                        l_sigd: b1.sigd,
                        u_sigd: b2.sigd,
                        l_ext: b1.ext,
                        u_ext: b2.ext,
                    }
                } else {
                    Seg {
                        lower: b1.val,
                        upper: f32::INFINITY,
                        l_sigd: b1.sigd,
                        u_sigd: 0,
                        l_ext: b1.ext,
                        u_ext: b'-',
                    }
                }
            }
            _ => Seg {
                lower: b1.val,
                upper: b1.val,
                l_sigd: b1.sigd,
                u_sigd: b1.sigd,
                l_ext: b1.ext,
                u_ext: b1.ext,
            },
        }
    };
    match p.peek() {
        Tok::End => Ok(r),
        t => Err(syntax_error(t)),
    }
}

// --- output ---

/// C `%.<prec>e`.
fn fmt_e(v: f64, prec: usize) -> String {
    if v.is_nan() {
        return "nan".into();
    }
    if v.is_infinite() {
        return if v < 0.0 { "-inf" } else { "inf" }.into();
    }
    let s = format!("{:.*e}", prec, v);
    let (m, x) = s.split_once('e').unwrap();
    let x: i32 = x.parse().unwrap();
    format!("{m}e{}{:02}", if x < 0 { '-' } else { '+' }, x.abs())
}

/// seg.c restore: `val` with exactly `n` significant digits.
fn restore(val: f32, n: i32) -> String {
    let mut buf = [b'0'; 25];
    buf[24] = 0;
    let n = if n <= 0 { FLT_DIG } else { n.min(FLT_DIG) } as usize;
    let sign = usize::from(val < 0.0);
    let result = fmt_e(val as f64, n - 1);
    let Some(ep) = result.find('e') else {
        return result;
    };
    let exp: i32 = result[ep + 1..].parse().unwrap();
    if exp == 0 {
        return result[..ep].to_string();
    }
    if exp.abs() > 4 {
        return result;
    }
    let rb = result.as_bytes();
    let (mut i, mut dp) = (10usize, 0usize);
    for &c in &rb[sign..ep] {
        buf[i] = c;
        if c == b'.' {
            dp = i;
            i -= 1;
        }
        i += 1;
    }
    if dp == 0 {
        dp = i;
    }
    let cstr = |from: usize, buf: &[u8; 25]| {
        let end = buf[from..]
            .iter()
            .position(|&c| c == 0)
            .map_or(25, |p| from + p);
        String::from_utf8_lossy(&buf[from..end]).into_owned()
    };
    let put = |buf: &mut [u8; 25], at: usize, s: &str| {
        buf[at..at + s.len()].copy_from_slice(s.as_bytes());
        buf[at + s.len()] = 0;
    };
    let shift = |buf: &mut [u8; 25], dp: usize| {
        let mut i = 23;
        while i > dp {
            buf[i] = buf[i - 1];
            i -= 1;
        }
    };
    if exp > 0 {
        if (dp as i32) - 10 + exp >= n as i32 {
            let e = dp as i32 - 10 + exp - n as i32;
            buf[10 + n] = 0;
            if n > 1 {
                dp = 11;
                shift(&mut buf, dp);
                buf[dp] = b'.';
                put(&mut buf, 11 + n, &format!("e{}", e + n as i32 - 1));
            } else {
                put(&mut buf, 11, &format!("e{}", e + n as i32 - 1));
            }
        } else {
            dp = (dp as i32 + exp) as usize;
            shift(&mut buf, dp);
            buf[11 + n] = 0;
            buf[dp] = b'.';
        }
        if sign == 1 {
            buf[9] = b'-';
            cstr(9, &buf)
        } else {
            cstr(10, &buf)
        }
    } else {
        let dp = (dp as i32 + exp - 1) as usize;
        buf[10 + n] = 0;
        buf[dp] = b'.';
        if sign == 1 {
            buf[dp - 2] = b'-';
            cstr(dp - 2, &buf)
        } else {
            cstr(dp - 1, &buf)
        }
    }
}

fn out(s: &Seg) -> String {
    let mut r = String::new();
    let ext = |c: u8| matches!(c, b'>' | b'<' | b'~');
    if ext(s.l_ext) {
        r.push(s.l_ext as char);
    }
    if s.lower == s.upper && s.l_ext == s.u_ext {
        r += &restore(s.lower, s.l_sigd as i32);
    } else {
        if s.l_ext != b'-' {
            r += &restore(s.lower, s.l_sigd as i32);
            r.push(' ');
        }
        r += "..";
        if s.u_ext != b'-' {
            r.push(' ');
            if ext(s.u_ext) {
                r.push(s.u_ext as char);
            }
            r += &restore(s.upper, s.u_sigd as i32);
        }
    }
    r
}

// --- operators ---

fn contains(a: &Seg, b: &Seg) -> bool {
    a.lower <= b.lower && a.upper >= b.upper
}
fn overlap(a: &Seg, b: &Seg) -> bool {
    (a.upper >= b.upper && a.lower <= b.upper) || (b.upper >= a.upper && b.lower <= a.upper)
}
fn over_left(a: &Seg, b: &Seg) -> bool {
    a.upper <= b.upper
}
fn left(a: &Seg, b: &Seg) -> bool {
    a.upper < b.lower
}
fn right(a: &Seg, b: &Seg) -> bool {
    a.lower > b.upper
}
fn over_right(a: &Seg, b: &Seg) -> bool {
    a.lower >= b.lower
}

fn union(a: &Seg, b: &Seg) -> Seg {
    let mut n = *a;
    if a.upper > b.upper {
        (n.upper, n.u_sigd, n.u_ext) = (a.upper, a.u_sigd, a.u_ext);
    } else {
        (n.upper, n.u_sigd, n.u_ext) = (b.upper, b.u_sigd, b.u_ext);
    }
    if a.lower < b.lower {
        (n.lower, n.l_sigd, n.l_ext) = (a.lower, a.l_sigd, a.l_ext);
    } else {
        (n.lower, n.l_sigd, n.l_ext) = (b.lower, b.l_sigd, b.l_ext);
    }
    n
}

fn inter(a: &Seg, b: &Seg) -> Seg {
    let mut n = *a;
    if a.upper < b.upper {
        (n.upper, n.u_sigd, n.u_ext) = (a.upper, a.u_sigd, a.u_ext);
    } else {
        (n.upper, n.u_sigd, n.u_ext) = (b.upper, b.u_sigd, b.u_ext);
    }
    if a.lower > b.lower {
        (n.lower, n.l_sigd, n.l_ext) = (a.lower, a.l_sigd, a.l_ext);
    } else {
        (n.lower, n.l_sigd, n.l_ext) = (b.lower, b.l_sigd, b.l_ext);
    }
    n
}

fn rt_size(a: &Seg) -> f32 {
    if a.upper <= a.lower {
        0.0
    } else {
        (a.upper - a.lower).abs()
    }
}

fn bogus(what: &str, a: u8, b: u8) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "bogus %s boundary types %d %d", what, a as i32, b as i32
    )
}

fn cmp(a: &Seg, b: &Seg) -> Result<i32> {
    if a.lower < b.lower {
        return Ok(-1);
    }
    if a.lower > b.lower {
        return Ok(1);
    }
    if a.l_ext != b.l_ext {
        if a.l_ext == b'-' {
            return Ok(-1);
        }
        if b.l_ext == b'-' {
            return Ok(1);
        }
        if a.l_ext == b'<' {
            return Ok(-1);
        }
        if b.l_ext == b'<' {
            return Ok(1);
        }
        if a.l_ext == b'>' {
            return Ok(1);
        }
        if b.l_ext == b'>' {
            return Ok(-1);
        }
    }
    if a.l_sigd < b.l_sigd {
        return Ok(-1);
    }
    if a.l_sigd > b.l_sigd {
        return Ok(1);
    }
    if a.l_ext != b.l_ext {
        if a.l_ext == b'~' {
            return Ok(-1);
        }
        if b.l_ext == b'~' {
            return Ok(1);
        }
        return Err(bogus("lower", a.l_ext, b.l_ext));
    }
    if a.upper < b.upper {
        return Ok(-1);
    }
    if a.upper > b.upper {
        return Ok(1);
    }
    if a.u_ext != b.u_ext {
        if a.u_ext == b'-' {
            return Ok(1);
        }
        if b.u_ext == b'-' {
            return Ok(-1);
        }
        if a.u_ext == b'<' {
            return Ok(-1);
        }
        if b.u_ext == b'<' {
            return Ok(1);
        }
        if a.u_ext == b'>' {
            return Ok(1);
        }
        if b.u_ext == b'>' {
            return Ok(-1);
        }
    }
    if a.u_sigd < b.u_sigd {
        return Ok(1);
    }
    if a.u_sigd > b.u_sigd {
        return Ok(-1);
    }
    if a.u_ext != b.u_ext {
        if a.u_ext == b'~' {
            return Ok(1);
        }
        if b.u_ext == b'~' {
            return Ok(-1);
        }
        return Err(bogus("upper", a.u_ext, b.u_ext));
    }
    Ok(0)
}

fn segs(a: &[Datum]) -> (Seg, Seg) {
    (Seg::read(&a[0]), Seg::read(&a[1]))
}

fn unsupported(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "seg support function cannot be called directly"
    ))
}

fn register(r: &mut Registry) {
    macro_rules! pred {
        ($f:expr) => {
            |a| {
                let (x, y) = segs(a);
                Ok(Datum::from_bool($f(&x, &y)))
            }
        };
    }
    macro_rules! cmpop {
        ($op:tt) => {
            |a| {
                let (x, y) = segs(a);
                Ok(Datum::from_bool(cmp(&x, &y)? $op 0))
            }
        };
    }
    r.old_strict(&[
        ("seg_in", |a| {
            Ok(parse(ext::old::verify_utf8(a[0].as_bytes())?)?.datum())
        }),
        ("seg_out", |a| {
            Ok(Datum::from_bytes(out(&Seg::read(&a[0])).into_bytes()))
        }),
        ("seg_center", |a| {
            let s = Seg::read(&a[0]);
            Ok(Datum::from_f32(
                ((s.lower as f64 + s.upper as f64) / 2.0) as f32,
            ))
        }),
        ("seg_lower", |a| Ok(Datum::from_f32(Seg::read(&a[0]).lower))),
        ("seg_upper", |a| Ok(Datum::from_f32(Seg::read(&a[0]).upper))),
        ("seg_size", |a| {
            let s = Seg::read(&a[0]);
            Ok(Datum::from_f32((s.upper - s.lower).abs()))
        }),
        ("seg_same", cmpop!(==)),
        ("seg_different", cmpop!(!=)),
        ("seg_lt", cmpop!(<)),
        ("seg_le", cmpop!(<=)),
        ("seg_gt", cmpop!(>)),
        ("seg_ge", cmpop!(>=)),
        ("seg_cmp", |a| {
            let (x, y) = segs(a);
            Ok(Datum::from_i32(cmp(&x, &y)?))
        }),
        ("seg_contains", pred!(contains)),
        ("seg_contained", |a| {
            let (x, y) = segs(a);
            Ok(Datum::from_bool(contains(&y, &x)))
        }),
        ("seg_overlap", pred!(overlap)),
        ("seg_left", pred!(left)),
        ("seg_over_left", pred!(over_left)),
        ("seg_right", pred!(right)),
        ("seg_over_right", pred!(over_right)),
        ("seg_union", |a| {
            let (x, y) = segs(a);
            Ok(union(&x, &y).datum())
        }),
        ("seg_inter", |a| {
            let (x, y) = segs(a);
            Ok(inter(&x, &y).datum())
        }),
        ("gseg_compress", unsupported),
        ("gseg_decompress", unsupported),
        ("gseg_penalty", unsupported),
        ("gseg_picksplit", unsupported),
        ("gseg_union", unsupported),
        ("gseg_same", unsupported),
    ]);
    r.add(
        "gseg_consistent",
        Function::Gist(|_, _| Ok(Arc::new(SegGist))),
    );
}

// --- GiST ---

pub struct SegGist;

const RT_LEFT: u16 = 1;
const RT_OVERLEFT: u16 = 2;
const RT_OVERLAP: u16 = 3;
const RT_OVERRIGHT: u16 = 4;
const RT_RIGHT: u16 = 5;
const RT_SAME: u16 = 6;
const RT_CONTAINS: u16 = 7;
const RT_CONTAINED_BY: u16 = 8;
const RT_OLD_CONTAINS: u16 = 13;
const RT_OLD_CONTAINED_BY: u16 = 14;

impl GistOpclass for SegGist {
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut out = Seg::read(keys[0]);
        for k in &keys[1..] {
            out = union(&out, &Seg::read(k));
        }
        Ok(out.datum())
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        let (o, n) = (Seg::read(orig), Seg::read(add));
        Ok(rt_size(&union(&o, &n)) - rt_size(&o))
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let maxoff = keys.len();
        let mut items: Vec<(f32, u16, Seg)> = keys
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let s = Seg::read(k);
                (s.lower * 0.5f32 + s.upper * 0.5f32, i as u16 + 1, s)
            })
            .collect();
        // qsort by center; ties/NaN compare as "greater"/equal like the C
        // comparator (stable sort is a legal qsort outcome)
        items.sort_by(|a, b| {
            if a.0 < b.0 {
                std::cmp::Ordering::Less
            } else if a.0 == b.0 {
                std::cmp::Ordering::Equal
            } else {
                std::cmp::Ordering::Greater
            }
        });
        let firstright = maxoff / 2;
        let side = |r: std::ops::Range<usize>| {
            let mut s = items[r.start].2;
            let mut ix = vec![items[r.start].1];
            for it in &items[r.start + 1..r.end] {
                s = union(&s, &it.2);
                ix.push(it.1);
            }
            (ix, s)
        };
        let (left, l) = side(0..firstright);
        let (right, r) = side(firstright..maxoff);
        Ok(Split {
            left,
            right,
            ldatum: l.datum(),
            rdatum: r.datum(),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(cmp(&Seg::read(a), &Seg::read(b))? == 0)
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let (k, q) = (Seg::read(key), Seg::read(query));
        let r = if leaf {
            match strategy {
                RT_LEFT => left(&k, &q),
                RT_OVERLEFT => over_left(&k, &q),
                RT_OVERLAP => overlap(&k, &q),
                RT_OVERRIGHT => over_right(&k, &q),
                RT_RIGHT => right(&k, &q),
                RT_SAME => cmp(&k, &q)? == 0,
                RT_CONTAINS | RT_OLD_CONTAINS => contains(&k, &q),
                RT_CONTAINED_BY | RT_OLD_CONTAINED_BY => contains(&q, &k),
                _ => false,
            }
        } else {
            match strategy {
                RT_LEFT => !over_right(&k, &q),
                RT_OVERLEFT => !right(&k, &q),
                RT_OVERLAP => overlap(&k, &q),
                RT_OVERRIGHT => !left(&k, &q),
                RT_RIGHT => !over_left(&k, &q),
                RT_SAME | RT_CONTAINS | RT_OLD_CONTAINS => contains(&k, &q),
                RT_CONTAINED_BY | RT_OLD_CONTAINED_BY => overlap(&k, &q),
                _ => false,
            }
        };
        Ok((r, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(s: &str) -> String {
        out(&parse(s).unwrap())
    }

    #[test]
    fn roundtrip() {
        assert_eq!(rt("1"), "1");
        assert_eq!(rt("1.50"), "1.50");
        assert_eq!(rt("~5.0 .. >7"), "~5.0 .. >7");
        assert_eq!(rt("1(+-)0.5"), "0.5 .. 1.5");
        assert_eq!(rt("..3"), ".. 3");
        assert_eq!(rt("0.0001"), "0.0001");
        assert_eq!(rt("1e7"), "1e+07");
        assert_eq!(rt("-1.5e-3"), "-0.0015");
        assert!(parse("2 .. 1").is_err());
        assert!(parse("1 2").is_err());
    }
}
