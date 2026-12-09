//! contrib/cube/cube.c, cubeparse.y and cubescan.l: the `cube` type
//! (`NDBOX`: a 4-byte `header`, then the lower-left coordinates and, unless
//! the point bit is set, the upper-right ones, all float8; the datum is the
//! bytes after the varlena header) and its GiST opclass.

use ext::old::array::{Array, Elem};
use ext::old::gist::{GistOpclass, Split};
use ext::old::{Datum, Function, Library, Oid, Registry, Result, args, error, errors, sqlstate};
use std::cmp::Ordering;
use std::sync::Arc;

pub const LIBRARY: Library = Library {
    name: "cube",
    register,
};

const CUBE_MAX_DIM: usize = 100;
const POINT_BIT: u32 = 0x8000_0000;
const DIM_MASK: u32 = 0x7fff_ffff;

// C's Min/Max macros (they decide NaN cases by the comparison).
fn min(a: f64, b: f64) -> f64 {
    if a < b { a } else { b }
}
fn max(a: f64, b: f64) -> f64 {
    if a > b { a } else { b }
}

#[derive(Clone, Debug)]
struct Cube {
    point: bool,
    /// Stored coordinates: `dim` of them for a point, else `2 * dim`.
    x: Vec<f64>,
    dim: usize,
}

impl Cube {
    fn read(d: &Datum) -> Cube {
        let b = d.as_bytes();
        let header = u32::from_le_bytes(b[..4].try_into().unwrap());
        let dim = (header & DIM_MASK) as usize;
        let point = header & POINT_BIT != 0;
        let n = if point { dim } else { 2 * dim };
        let x = (0..n)
            .map(|i| f64::from_le_bytes(b[4 + 8 * i..12 + 8 * i].try_into().unwrap()))
            .collect();
        Cube { point, x, dim }
    }
    fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(4 + 8 * self.x.len());
        let header = self.dim as u32 | if self.point { POINT_BIT } else { 0 };
        v.extend_from_slice(&header.to_le_bytes());
        for c in &self.x {
            v.extend_from_slice(&c.to_le_bytes());
        }
        Datum::from_bytes(v)
    }
    fn ll(&self, i: usize) -> f64 {
        self.x[i]
    }
    fn ur(&self, i: usize) -> f64 {
        if self.point {
            self.x[i]
        } else {
            self.x[i + self.dim]
        }
    }
    /// A zeroed (non-point) cube of `dim` dimensions.
    fn zero(dim: usize) -> Cube {
        Cube {
            point: false,
            x: vec![0.0; 2 * dim],
            dim,
        }
    }
    fn is_point(&self) -> bool {
        // cube_is_point_internal
        self.point || (0..self.dim).all(|i| self.ll(i) == self.ur(i))
    }
    /// The "was in fact a point" step of union/inter/enlarge: set the flag
    /// and drop the upper-right half.
    fn point_if_point(mut self) -> Cube {
        if self.is_point() {
            self.x.truncate(self.dim);
            self.point = true;
        }
        self
    }
}

fn point(x: Vec<f64>) -> Cube {
    Cube {
        point: true,
        dim: x.len(),
        x,
    }
}

fn too_many_dims() -> errors::PgError {
    error!(sqlstate::PROGRAM_LIMIT_EXCEEDED, "can't extend cube").detail(
        "A cube cannot have more than %d dimensions.",
        args![CUBE_MAX_DIM as i32],
    )
}

fn ret(c: Cube) -> Result<Datum> {
    Ok(c.datum())
}

// --- input: cubeparse.y / cubescan.l ---

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tok<'a> {
    Float(&'a str),
    OBracket,
    CBracket,
    OParen,
    CParen,
    Comma,
    /// Any other character (the `.` rule).
    Other(&'a str),
    End,
}

/// `{float}`, `{infinity}` and `{NaN}` at the start of `s`: the match length.
fn scan_float(s: &[u8]) -> usize {
    let digits = |p: usize| {
        s[p.min(s.len())..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .count()
    };
    let p = usize::from(matches!(s.first(), Some(b'+' | b'-')));
    let n = digits(p);
    let mut len = 0;
    if n > 0 {
        len = p + n; // integer
        if s.get(len) == Some(&b'.') {
            len += 1 + digits(len + 1); // real: n . n?
        }
    } else if s.get(p) == Some(&b'.') && digits(p + 1) > 0 {
        len = p + 1 + digits(p + 1); // real: . n
    }
    let mut best = len;
    if len > 0 && matches!(s.get(len), Some(b'e' | b'E')) {
        let q = len + 1 + usize::from(matches!(s.get(len + 1), Some(b'+' | b'-')));
        let n = digits(q);
        if n > 0 {
            best = q + n;
        }
    }
    let lower: Vec<u8> = s
        .iter()
        .skip(p)
        .take(8)
        .map(u8::to_ascii_lowercase)
        .collect();
    if lower.starts_with(b"infinity") {
        best = best.max(p + 8);
    } else if lower.starts_with(b"inf") {
        best = best.max(p + 3);
    } else if p == 0 && lower.starts_with(b"nan") {
        best = best.max(3);
    }
    best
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
        let t = match b[i] {
            b'[' => Tok::OBracket,
            b']' => Tok::CBracket,
            b'(' => Tok::OParen,
            b')' => Tok::CParen,
            b',' => Tok::Comma,
            b' ' | b'\t' | b'\n' | b'\r' | 0x0c | 0x0b => {
                i += 1;
                continue;
            }
            _ => {
                // `.` matches one byte; keep whole characters for the message
                let len = s[i..].chars().next().map_or(1, char::len_utf8);
                out.push(Tok::Other(&s[i..i + len]));
                i += len;
                continue;
            }
        };
        out.push(t);
        i += 1;
    }
    out.push(Tok::End);
    out
}

fn syntax_error(t: Tok) -> errors::PgError {
    let e = error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "invalid input syntax for cube"
    );
    let text = match t {
        Tok::End => return e.detail("%s at end of input", args!["syntax error"]),
        Tok::Float(s) | Tok::Other(s) => s,
        Tok::OBracket => "[",
        Tok::CBracket => "]",
        Tok::OParen => "(",
        Tok::CParen => ")",
        Tok::Comma => ",",
    };
    e.detail("%s at or near \"%s\"", args!["syntax error", text])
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
    fn expect(&mut self, want: Tok<'a>) -> Result<()> {
        match self.peek() {
            t if t == want => {
                self.next();
                Ok(())
            }
            t => Err(syntax_error(t)),
        }
    }
    /// `list: CUBEFLOAT | list COMMA CUBEFLOAT`
    fn list(&mut self) -> Result<Vec<&'a str>> {
        let mut v = Vec::new();
        loop {
            match self.next() {
                Tok::Float(f) => v.push(f),
                t => return Err(syntax_error(t)),
            }
            if self.peek() != Tok::Comma {
                return Ok(v);
            }
            self.next();
        }
    }
    /// `paren_list: O_PAREN list C_PAREN | O_PAREN C_PAREN`
    fn paren_list(&mut self) -> Result<Vec<&'a str>> {
        self.expect(Tok::OParen)?;
        if self.peek() == Tok::CParen {
            self.next();
            return Ok(Vec::new());
        }
        let l = self.list()?;
        self.expect(Tok::CParen)?;
        Ok(l)
    }
}

fn check_dim(dim: usize) -> Result<()> {
    if dim > CUBE_MAX_DIM {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for cube"
        )
        .detail(
            "A cube cannot have more than %d dimensions.",
            args![CUBE_MAX_DIM as i32],
        ));
    }
    Ok(())
}

fn floats(l: &[&str]) -> Result<Vec<f64>> {
    // float8in_internal on each element of the comma-joined list
    let joined = l.join(",");
    l.iter()
        .map(|s| ext::old::float8in_internal(s, "cube", &joined).map(|r| r.0))
        .collect()
}

/// `write_box` (two lists) / `write_point_as_box` (one).
fn build(a: &[&str], b: Option<&[&str]>) -> Result<Cube> {
    let dim = a.len();
    let mut x = floats(a)?;
    let Some(b) = b else {
        return Ok(point(x));
    };
    let ur = floats(b)?;
    // code this way to do right thing with NaN
    if x.iter().zip(&ur).all(|(l, u)| l == u) {
        return Ok(point(x));
    }
    x.extend(ur);
    Ok(Cube {
        point: false,
        x,
        dim,
    })
}

fn pair(a: &[&str], b: &[&str]) -> Result<Cube> {
    if a.len() != b.len() {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for cube"
        )
        .detail(
            "Different point dimensions in (%s) and (%s).",
            args![a.join(",").as_str(), b.join(",").as_str()],
        ));
    }
    check_dim(a.len())?;
    build(a, Some(b))
}

fn parse(s: &str) -> Result<Cube> {
    let mut p = Parser {
        t: tokens(s),
        pos: 0,
    };
    match p.peek() {
        Tok::OBracket => {
            p.next();
            let a = p.paren_list()?;
            p.expect(Tok::Comma)?;
            let b = p.paren_list()?;
            p.expect(Tok::CBracket)?;
            // (the reduction's action runs before the next token is read)
            let c = pair(&a, &b)?;
            p.expect(Tok::End)?;
            Ok(c)
        }
        Tok::OParen => {
            let a = p.paren_list()?;
            match p.peek() {
                Tok::Comma => {
                    p.next();
                    let b = p.paren_list()?;
                    p.expect(Tok::End)?;
                    pair(&a, &b)
                }
                Tok::End => {
                    check_dim(a.len())?;
                    build(&a, None)
                }
                t => Err(syntax_error(t)),
            }
        }
        _ => {
            let a = p.list()?;
            p.expect(Tok::End)?;
            check_dim(a.len())?;
            build(&a, None)
        }
    }
}

fn cube_in(a: &[Datum]) -> Result<Datum> {
    ret(parse(ext::old::verify_utf8(a[0].as_bytes())?)?)
}

/// cube_out with `extra_float_digits` (the default, 1, in the plain builtin).
pub fn out(d: &Datum, extra_float_digits: i32) -> String {
    let c = Cube::read(d);
    let list = |ur: bool| {
        (0..c.dim)
            .map(|i| ext::old::float8out(if ur { c.ur(i) } else { c.ll(i) }, extra_float_digits))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut s = format!("({})", list(false));
    if !c.is_point() {
        s += &format!(",({})", list(true));
    }
    s
}

fn cube_out(a: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_bytes(out(&a[0], 1).into_bytes()))
}

// --- array constructors ---

const F8: Elem = Elem {
    typ: 701,
    len: 8,
    byval: true,
    align: b'd',
    delim: b',',
};
const INT4: Elem = Elem {
    typ: 23,
    len: 4,
    byval: true,
    align: b'i',
    delim: b',',
};

fn items(d: &Datum, e: &Elem) -> Result<Vec<Datum>> {
    Array::decode(d.as_bytes(), e)?
        .items
        .into_iter()
        .map(|i| {
            i.ok_or_else(|| {
                error!(
                    sqlstate::ARRAY_ELEMENT_ERROR,
                    "cannot work with arrays containing NULLs"
                )
            })
        })
        .collect()
}

fn f8_items(d: &Datum) -> Result<Vec<f64>> {
    Ok(items(d, &F8)?.iter().map(Datum::as_f64).collect())
}

fn array_too_long() -> errors::PgError {
    error!(sqlstate::PROGRAM_LIMIT_EXCEEDED, "array is too long").detail(
        "A cube cannot have more than %d dimensions.",
        args![CUBE_MAX_DIM as i32],
    )
}

fn cube_a_f8_f8(a: &[Datum]) -> Result<Datum> {
    // (the checks run after both arrays are checked for NULLs)
    let ur = f8_items(&a[0])?;
    let ll = f8_items(&a[1])?;
    let dim = ur.len();
    if dim > CUBE_MAX_DIM {
        return Err(too_many_dims());
    }
    if ll.len() != dim {
        return Err(error!(
            sqlstate::ARRAY_ELEMENT_ERROR,
            "UR and LL arrays must be of same length"
        ));
    }
    if ur == ll {
        return ret(point(ur));
    }
    let mut x = ur;
    x.extend(ll);
    ret(Cube {
        point: false,
        x,
        dim,
    })
}

fn cube_a_f8(a: &[Datum]) -> Result<Datum> {
    let x = f8_items(&a[0])?;
    if x.len() > CUBE_MAX_DIM {
        return Err(array_too_long());
    }
    ret(point(x))
}

fn cube_subset(a: &[Datum]) -> Result<Datum> {
    let c = Cube::read(&a[0]);
    let dx: Vec<i32> = items(&a[1], &INT4)?.iter().map(Datum::as_i32).collect();
    let dim = dx.len();
    if dim > CUBE_MAX_DIM {
        return Err(array_too_long());
    }
    let mut r = Cube::zero(dim);
    if c.point {
        r.point = true;
        r.x.truncate(dim);
    }
    for (i, &k) in dx.iter().enumerate() {
        if k <= 0 || k as usize > c.dim {
            return Err(error!(sqlstate::ARRAY_ELEMENT_ERROR, "Index out of bounds"));
        }
        let k = k as usize - 1;
        r.x[i] = c.x[k];
        if !c.point {
            r.x[i + dim] = c.x[k + c.dim];
        }
    }
    ret(r)
}

// --- comparison ---

/// `cube_cmp_v0`
fn cmp_v0(a: &Cube, b: &Cube) -> i32 {
    let dim = a.dim.min(b.dim);
    let lo = |c: &Cube, i| min(c.ll(i), c.ur(i));
    let hi = |c: &Cube, i| max(c.ll(i), c.ur(i));
    for f in [lo, hi] {
        for i in 0..dim {
            if f(a, i) > f(b, i) {
                return 1;
            }
            if f(a, i) < f(b, i) {
                return -1;
            }
        }
    }
    // extra dimensions compare to zero; the cube with more dimensions wins
    let (longer, sign) = match a.dim.cmp(&b.dim) {
        Ordering::Greater => (a, 1),
        Ordering::Less => (b, -1),
        Ordering::Equal => return 0,
    };
    for f in [lo, hi] {
        for i in dim..longer.dim {
            if f(longer, i) > 0.0 {
                return sign;
            }
            if f(longer, i) < 0.0 {
                return -sign;
            }
        }
    }
    sign
}

fn contains_v0(a: &Cube, b: &Cube) -> bool {
    for i in a.dim..b.dim {
        if b.ll(i) != 0.0 || b.ur(i) != 0.0 {
            return false;
        }
    }
    for i in 0..a.dim.min(b.dim) {
        if min(a.ll(i), a.ur(i)) > min(b.ll(i), b.ur(i)) {
            return false;
        }
        if max(a.ll(i), a.ur(i)) < max(b.ll(i), b.ur(i)) {
            return false;
        }
    }
    true
}

fn overlap_v0(a: &Cube, b: &Cube) -> bool {
    let (a, b) = if a.dim < b.dim { (b, a) } else { (a, b) };
    for i in 0..b.dim {
        if min(a.ll(i), a.ur(i)) > max(b.ll(i), b.ur(i)) {
            return false;
        }
        if max(a.ll(i), a.ur(i)) < min(b.ll(i), b.ur(i)) {
            return false;
        }
    }
    for i in b.dim..a.dim {
        if min(a.ll(i), a.ur(i)) > 0.0 || max(a.ll(i), a.ur(i)) < 0.0 {
            return false;
        }
    }
    true
}

fn union_v0(a: &Cube, b: &Cube) -> Cube {
    let (a, b) = if a.dim < b.dim { (b, a) } else { (a, b) };
    let dim = a.dim;
    let mut r = Cube::zero(dim);
    for i in 0..b.dim {
        r.x[i] = min(min(a.ll(i), a.ur(i)), min(b.ll(i), b.ur(i)));
        r.x[i + dim] = max(max(a.ll(i), a.ur(i)), max(b.ll(i), b.ur(i)));
    }
    for i in b.dim..dim {
        r.x[i] = min(0.0, min(a.ll(i), a.ur(i)));
        r.x[i + dim] = max(0.0, max(a.ll(i), a.ur(i)));
    }
    r.point_if_point()
}

fn inter(a: &Cube, b: &Cube) -> Cube {
    let (a, b) = if a.dim < b.dim { (b, a) } else { (a, b) };
    let dim = a.dim;
    let mut r = Cube::zero(dim);
    for i in 0..b.dim {
        r.x[i] = max(min(a.ll(i), a.ur(i)), min(b.ll(i), b.ur(i)));
        r.x[i + dim] = min(max(a.ll(i), a.ur(i)), max(b.ll(i), b.ur(i)));
    }
    for i in b.dim..dim {
        r.x[i] = max(0.0, min(a.ll(i), a.ur(i)));
        r.x[i + dim] = min(0.0, max(a.ll(i), a.ur(i)));
    }
    r.point_if_point()
}

/// `rt_cube_size`
fn size(a: &Cube) -> f64 {
    if a.point || a.dim == 0 {
        return 0.0;
    }
    (0..a.dim).fold(1.0, |r, i| r * (a.ur(i) - a.ll(i)).abs())
}

fn distance_1d(a1: f64, a2: f64, b1: f64, b2: f64) -> f64 {
    if a1 <= b1 && a2 <= b1 && a1 <= b2 && a2 <= b2 {
        return min(b1, b2) - max(a1, a2);
    }
    if a1 > b1 && a2 > b1 && a1 > b2 && a2 > b2 {
        return min(a1, a2) - max(b1, b2);
    }
    0.0
}

/// The per-axis 1D distances of two cubes (the shorter one padded with 0).
fn axis_dists(a: &Cube, b: &Cube) -> Vec<f64> {
    let (a, b) = if a.dim < b.dim { (b, a) } else { (a, b) };
    (0..a.dim)
        .map(|i| {
            if i < b.dim {
                distance_1d(a.ll(i), a.ur(i), b.ll(i), b.ur(i))
            } else {
                distance_1d(a.ll(i), a.ur(i), 0.0, 0.0)
            }
        })
        .collect()
}

fn euclid(a: &Cube, b: &Cube) -> f64 {
    axis_dists(a, b).iter().fold(0.0, |s, d| s + d * d).sqrt()
}
fn taxicab(a: &Cube, b: &Cube) -> f64 {
    axis_dists(a, b).iter().fold(0.0, |s, d| s + d.abs())
}
fn chebyshev(a: &Cube, b: &Cube) -> f64 {
    axis_dists(a, b)
        .iter()
        .fold(0.0, |s, d| if d.abs() > s { d.abs() } else { s })
}

fn zero_index() -> errors::PgError {
    error!(
        sqlstate::ARRAY_ELEMENT_ERROR,
        "zero cube index is not defined"
    )
}

/// The coordinate `coord` of `cube_coord_llur` (and `g_cube_distance` for
/// `~>`): `leaf` is whether a non-point key is a leaf's; a non-leaf key
/// returns the lower bound (the upper one for an inverse coordinate).
fn coord_llur(c: &Cube, coord: i32, leaf: bool) -> Result<f64> {
    if coord == 0 {
        return Err(zero_index());
    }
    let inverse = coord < 0;
    let coord = coord.unsigned_abs() as usize;
    let mut r = 0.0;
    if coord <= 2 * c.dim {
        let index = (coord - 1) / 2;
        let upper = (coord - 1) % 2 == 1;
        r = if c.point {
            c.x[index]
        } else {
            let (lo, hi) = (
                min(c.x[index], c.x[index + c.dim]),
                max(c.x[index], c.x[index + c.dim]),
            );
            if leaf {
                if upper { hi } else { lo }
            } else if inverse {
                hi
            } else {
                lo
            }
        };
    }
    Ok(if inverse { -r } else { r })
}

fn enlarge(a: &Cube, r: f64, n: i32) -> Cube {
    let n = n.min(CUBE_MAX_DIM as i32);
    let mut dim = 0;
    if r > 0.0 && n > 0 {
        dim = n as usize;
    }
    dim = dim.max(a.dim);
    let mut res = Cube::zero(dim);
    for i in 0..a.dim {
        let j = dim + i;
        if a.ll(i) >= a.ur(i) {
            res.x[i] = a.ur(i) - r;
            res.x[j] = a.ll(i) + r;
        } else {
            res.x[i] = a.ll(i) - r;
            res.x[j] = a.ur(i) + r;
        }
        if res.x[i] > res.x[j] {
            res.x[i] = (res.x[i] + res.x[j]) / 2.0;
            res.x[j] = res.x[i];
        }
    }
    for i in a.dim..dim {
        res.x[i] = -r;
        res.x[dim + i] = r;
    }
    res.point_if_point()
}

fn cube_f8_f8(a: &[Datum]) -> Result<Datum> {
    let (x0, x1) = (a[0].as_f64(), a[1].as_f64());
    ret(if x0 == x1 {
        point(vec![x0])
    } else {
        Cube {
            point: false,
            x: vec![x0, x1],
            dim: 1,
        }
    })
}

fn cube_c_f8(a: &[Datum]) -> Result<Datum> {
    let c = Cube::read(&a[0]);
    let x = a[1].as_f64();
    if c.dim + 1 > CUBE_MAX_DIM {
        return Err(too_many_dims());
    }
    if c.point {
        let mut v = c.x;
        v.push(x);
        return ret(point(v));
    }
    let mut v = c.x[..c.dim].to_vec();
    v.push(x);
    v.extend_from_slice(&c.x[c.dim..]);
    v.push(x);
    ret(Cube {
        point: false,
        x: v,
        dim: c.dim + 1,
    })
}

fn cube_c_f8_f8(a: &[Datum]) -> Result<Datum> {
    let c = Cube::read(&a[0]);
    let (x1, x2) = (a[1].as_f64(), a[2].as_f64());
    if c.dim + 1 > CUBE_MAX_DIM {
        return Err(too_many_dims());
    }
    if c.point && x1 == x2 {
        let mut v = c.x;
        v.push(x1);
        return ret(point(v));
    }
    let mut v: Vec<f64> = (0..c.dim).map(|i| c.ll(i)).collect();
    v.push(x1);
    v.extend((0..c.dim).map(|i| c.ur(i)));
    v.push(x2);
    ret(Cube {
        point: false,
        x: v,
        dim: c.dim + 1,
    })
}

// --- symbol table ---

fn cubes(a: &[Datum]) -> (Cube, Cube) {
    (Cube::read(&a[0]), Cube::read(&a[1]))
}

fn cmp(a: &[Datum]) -> i32 {
    let (x, y) = cubes(a);
    cmp_v0(&x, &y)
}

fn ll_ur(a: &[Datum], f: fn(f64, f64) -> f64) -> Result<Datum> {
    let (c, n) = (Cube::read(&a[0]), a[1].as_i32());
    Ok(Datum::from_f64(if n > 0 && c.dim as i64 >= n as i64 {
        f(c.ll(n as usize - 1), c.ur(n as usize - 1))
    } else {
        0.0
    }))
}

fn register(r: &mut Registry) {
    r.old_strict(&[
        ("cube_in", cube_in),
        ("cube_out", cube_out),
        ("cube_a_f8_f8", cube_a_f8_f8),
        ("cube_a_f8", cube_a_f8),
        ("cube_subset", cube_subset),
        ("cube_eq", |a| Ok(Datum::from_bool(cmp(a) == 0))),
        ("cube_ne", |a| Ok(Datum::from_bool(cmp(a) != 0))),
        ("cube_lt", |a| Ok(Datum::from_bool(cmp(a) < 0))),
        ("cube_gt", |a| Ok(Datum::from_bool(cmp(a) > 0))),
        ("cube_le", |a| Ok(Datum::from_bool(cmp(a) <= 0))),
        ("cube_ge", |a| Ok(Datum::from_bool(cmp(a) >= 0))),
        ("cube_cmp", |a| Ok(Datum::from_i32(cmp(a)))),
        ("cube_contains", |a| {
            let (x, y) = cubes(a);
            Ok(Datum::from_bool(contains_v0(&x, &y)))
        }),
        ("cube_contained", |a| {
            let (x, y) = cubes(a);
            Ok(Datum::from_bool(contains_v0(&y, &x)))
        }),
        ("cube_overlap", |a| {
            let (x, y) = cubes(a);
            Ok(Datum::from_bool(overlap_v0(&x, &y)))
        }),
        ("cube_union", |a| {
            let (x, y) = cubes(a);
            ret(union_v0(&x, &y))
        }),
        ("cube_inter", |a| {
            let (x, y) = cubes(a);
            ret(inter(&x, &y))
        }),
        ("cube_size", |a| {
            Ok(Datum::from_f64(size(&Cube::read(&a[0]))))
        }),
        ("cube_distance", |a| {
            let (x, y) = cubes(a);
            Ok(Datum::from_f64(euclid(&x, &y)))
        }),
        ("distance_taxicab", |a| {
            let (x, y) = cubes(a);
            Ok(Datum::from_f64(taxicab(&x, &y)))
        }),
        ("distance_chebyshev", |a| {
            let (x, y) = cubes(a);
            Ok(Datum::from_f64(chebyshev(&x, &y)))
        }),
        ("cube_is_point", |a| {
            Ok(Datum::from_bool(Cube::read(&a[0]).is_point()))
        }),
        ("cube_dim", |a| {
            Ok(Datum::from_i32(Cube::read(&a[0]).dim as i32))
        }),
        ("cube_ll_coord", |a| ll_ur(a, min)),
        ("cube_ur_coord", |a| ll_ur(a, max)),
        ("cube_coord", |a| {
            let (c, n) = (Cube::read(&a[0]), a[1].as_i32());
            if n <= 0 || n as i64 > 2 * c.dim as i64 {
                return Err(error!(
                    sqlstate::ARRAY_ELEMENT_ERROR,
                    "cube index %d is out of bounds", n
                ));
            }
            let n = n as usize - 1;
            Ok(Datum::from_f64(if c.point {
                c.x[n % c.dim]
            } else {
                c.x[n]
            }))
        }),
        ("cube_coord_llur", {
            |a| coord_llur(&Cube::read(&a[0]), a[1].as_i32(), true).map(Datum::from_f64)
        }),
        ("cube_f8", |a| ret(point(vec![a[0].as_f64()]))),
        ("cube_f8_f8", cube_f8_f8),
        ("cube_c_f8", cube_c_f8),
        ("cube_c_f8_f8", cube_c_f8_f8),
        ("cube_enlarge", |a| {
            ret(enlarge(&Cube::read(&a[0]), a[1].as_f64(), a[2].as_i32()))
        }),
        // the GiST support functions are the trait below; cube_send/recv
        // have no binary-protocol caller yet
        ("g_cube_compress", unsupported),
        ("g_cube_decompress", unsupported),
        ("g_cube_penalty", unsupported),
        ("g_cube_picksplit", unsupported),
        ("g_cube_union", unsupported),
        ("g_cube_same", unsupported),
        ("g_cube_distance", unsupported),
        ("cube_recv", unsupported),
        ("cube_send", unsupported),
    ]);
    r.add(
        "g_cube_consistent",
        Function::Gist(|_, _| Ok(Arc::new(CubeGist))),
    );
}

fn unsupported(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "cube support function cannot be called directly"
    ))
}

// --- GiST ---

pub struct CubeGist;

const RT_OVERLAP: u16 = 3;
const RT_SAME: u16 = 6;
const RT_CONTAINS: u16 = 7;
const RT_CONTAINED_BY: u16 = 8;
const RT_OLD_CONTAINS: u16 = 13;
const RT_OLD_CONTAINED_BY: u16 = 14;

impl GistOpclass for CubeGist {
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut out = Cube::read(keys[0]);
        for k in &keys[1..] {
            out = union_v0(&out, &Cube::read(k));
        }
        ret(out)
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        let (o, n) = (Cube::read(orig), Cube::read(add));
        Ok((size(&union_v0(&o, &n)) - size(&o)) as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let k: Vec<Cube> = keys.iter().map(Cube::read).collect();
        // entryvec->n counts the dummy entry 0, so maxoff = keys.len() - 1
        let mut maxoff = k.len() - 1;
        let (mut seed_1, mut seed_2) = (1usize, 2usize);
        let mut firsttime = true;
        let mut waste = 0.0;
        for i in 1..maxoff {
            for j in i + 1..=maxoff {
                let size_union = size(&union_v0(&k[i - 1], &k[j - 1]));
                let size_inter = size(&inter(&k[i - 1], &k[j - 1]));
                let size_waste = size_union - size_inter;
                if size_waste > waste || firsttime {
                    waste = size_waste;
                    seed_1 = i;
                    seed_2 = j;
                    firsttime = false;
                }
            }
        }
        let (mut left, mut right) = (Vec::new(), Vec::new());
        // cube_union_v0(a, a) is a itself
        let mut datum_l = k[seed_1 - 1].clone();
        let mut size_l = size(&datum_l);
        let mut datum_r = k[seed_2 - 1].clone();
        let mut size_r = size(&datum_r);
        maxoff += 1;
        for i in 1..=maxoff {
            if i == seed_1 {
                left.push(i as u16);
                continue;
            } else if i == seed_2 {
                right.push(i as u16);
                continue;
            }
            let union_dl = union_v0(&datum_l, &k[i - 1]);
            let union_dr = union_v0(&datum_r, &k[i - 1]);
            let size_alpha = size(&union_dl);
            let size_beta = size(&union_dr);
            if size_alpha - size_l < size_beta - size_r {
                datum_l = union_dl;
                size_l = size_alpha;
                left.push(i as u16);
            } else {
                datum_r = union_dr;
                size_r = size_beta;
                right.push(i as u16);
            }
        }
        Ok(Split {
            left,
            right,
            ldatum: datum_l.datum(),
            rdatum: datum_r.datum(),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(cmp_v0(&Cube::read(a), &Cube::read(b)) == 0)
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let (key, q) = (Cube::read(key), Cube::read(query));
        let r = match (strategy, leaf) {
            (RT_OVERLAP, _) => overlap_v0(&key, &q),
            (RT_SAME, true) => cmp_v0(&key, &q) == 0,
            (RT_SAME, false) => contains_v0(&key, &q),
            (RT_CONTAINS | RT_OLD_CONTAINS, _) => contains_v0(&key, &q),
            (RT_CONTAINED_BY | RT_OLD_CONTAINED_BY, true) => contains_v0(&q, &key),
            (RT_CONTAINED_BY | RT_OLD_CONTAINED_BY, false) => overlap_v0(&key, &q),
            _ => false,
        };
        Ok((r, false))
    }
    fn has_distance(&self) -> bool {
        true
    }
    fn distance(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(f64, bool)> {
        let cube = Cube::read(key);
        let r = match strategy {
            // CubeKNNDistanceCoord: `query` is the int4 coordinate
            15 => coord_llur(&cube, query.as_i32(), leaf)?,
            16 => taxicab(&cube, &Cube::read(query)),
            17 => euclid(&cube, &Cube::read(query)),
            18 => chebyshev(&cube, &Cube::read(query)),
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "unrecognized cube strategy number: %d", strategy as i32
                ));
            }
        };
        Ok((r, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Datum {
        Datum::from_bytes(s.as_bytes())
    }

    fn roundtrip(s: &str) -> String {
        out(&cube_in(&[t(s)]).unwrap(), 1)
    }

    #[test]
    fn io() {
        assert_eq!(roundtrip("1,2"), "(1, 2)");
        assert_eq!(roundtrip("[(1),(2)]"), "(1),(2)");
        assert_eq!(roundtrip("(1,2),(1,2)"), "(1, 2)");
        assert_eq!(roundtrip("()"), "()");
        let e = cube_in(&[t("(1,2),(1)")]).unwrap_err();
        assert!(e.message.render().contains("invalid input syntax for cube"));
        assert!(cube_in(&[t("1e")]).is_err());
    }

    #[test]
    fn ops() {
        let a = cube_in(&[t("(0,0),(2,2)")]).unwrap();
        let b = cube_in(&[t("(1,1)")]).unwrap();
        let lookup =
            |sym| match ext::old::lookup(&[LIBRARY], ext::old::Database::default(), "cube", sym) {
                Some(ext::Function::Old(Function::Strict(f))) => f,
                _ => panic!("{sym}"),
            };
        assert!(
            lookup("cube_contains")(&[a.clone(), b.clone()])
                .unwrap()
                .as_bool()
        );
        assert_eq!(lookup("cube_cmp")(&[a, b]).unwrap().as_i32(), -1);
    }
}
