//! Geometric types: point, lseg, line, box, path, polygon, circle.
//! Matches src/backend/utils/adt/geo_ops.c and src/include/utils/geo_decls.h
//! (fuzzy `FP*` comparisons with EPSILON), with float.h's checked
//! arithmetic (`float8_pl` ... raise overflow/underflow) and NaN-aware
//! comparisons (`float8_lt` ...).
//!
//! Datum bytes are the C structs minus the varlena header, native
//! (little-endian) float8s:
//! point `x y`; lseg `p0 p1`; line `A B C`; box `high low`; circle
//! `center radius`; path `npts:i32 closed:i32 0:i32 points`; polygon
//! `npts:i32 boundbox points`.
//!
//! Functions are named after their `prosrc`. The ones that can return
//! NULL (`box_intersect`, `close_*`, `path_area` of an open path, ...)
//! return `Option`.

use std::cmp::Ordering;
use std::f64::consts::PI;

use crate::{
    Datum, PgError, Result, float8_cmp, float8in_internal, float8mi as mi, float8mul as mul,
    float8out, float8pl as pl, float8recv, getarray, getbyte, is_space,
};
use errors::{error, sqlstate};

pub const EPSILON: f64 = 1.0E-06;

pub fn fp_zero(a: f64) -> bool {
    a.abs() <= EPSILON
}
pub fn fp_eq(a: f64, b: f64) -> bool {
    a == b || (a - b).abs() <= EPSILON
}
pub fn fp_ne(a: f64, b: f64) -> bool {
    a != b && (a - b).abs() > EPSILON
}
pub fn fp_lt(a: f64, b: f64) -> bool {
    a + EPSILON < b
}
pub fn fp_le(a: f64, b: f64) -> bool {
    a <= b + EPSILON
}
pub fn fp_gt(a: f64, b: f64) -> bool {
    a > b + EPSILON
}
pub fn fp_ge(a: f64, b: f64) -> bool {
    a + EPSILON >= b
}

// float.h's NaN-aware comparisons: NaN equals NaN and sorts above all.
fn f_eq(a: f64, b: f64) -> bool {
    float8_cmp(a, b) == Ordering::Equal
}
fn f_lt(a: f64, b: f64) -> bool {
    float8_cmp(a, b) == Ordering::Less
}
fn f_gt(a: f64, b: f64) -> bool {
    float8_cmp(a, b) == Ordering::Greater
}
fn f_min(a: f64, b: f64) -> f64 {
    if f_lt(a, b) { a } else { b }
}
fn f_max(a: f64, b: f64) -> f64 {
    if f_gt(a, b) { a } else { b }
}
fn div(a: f64, b: f64) -> Result<f64> {
    crate::float8div(a, b)
}

// ---------- types and their bytes ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lseg {
    pub p: [Point; 2],
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub a: f64,
    pub b: f64,
    pub c: f64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeoBox {
    pub high: Point,
    pub low: Point,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    pub closed: bool,
    pub p: Vec<Point>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Polygon {
    pub boundbox: GeoBox,
    pub p: Vec<Point>,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    pub center: Point,
    pub radius: f64,
}

fn f8(b: &[u8], i: usize) -> f64 {
    f64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap())
}
fn i4(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}
fn put(out: &mut Vec<u8>, vs: &[f64]) {
    for v in vs {
        out.extend_from_slice(&v.to_le_bytes());
    }
}
fn points(b: &[u8], n: usize) -> Vec<Point> {
    (0..n)
        .map(|i| Point {
            x: f8(b, 2 * i),
            y: f8(b, 2 * i + 1),
        })
        .collect()
}
fn put_points(out: &mut Vec<u8>, p: &[Point]) {
    for q in p {
        put(out, &[q.x, q.y]);
    }
}

impl Point {
    pub fn from_bytes(b: &[u8]) -> Point {
        Point {
            x: f8(b, 0),
            y: f8(b, 1),
        }
    }
    pub fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(16);
        put(&mut v, &[self.x, self.y]);
        Datum::from_bytes(v)
    }
}
impl Lseg {
    pub fn from_bytes(b: &[u8]) -> Lseg {
        Lseg {
            p: [Point::from_bytes(b), Point::from_bytes(&b[16..])],
        }
    }
    pub fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(32);
        put_points(&mut v, &self.p);
        Datum::from_bytes(v)
    }
}
impl Line {
    pub fn from_bytes(b: &[u8]) -> Line {
        Line {
            a: f8(b, 0),
            b: f8(b, 1),
            c: f8(b, 2),
        }
    }
    pub fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(24);
        put(&mut v, &[self.a, self.b, self.c]);
        Datum::from_bytes(v)
    }
}
impl GeoBox {
    pub fn from_bytes(b: &[u8]) -> GeoBox {
        GeoBox {
            high: Point::from_bytes(b),
            low: Point::from_bytes(&b[16..]),
        }
    }
    fn put(&self, v: &mut Vec<u8>) {
        put_points(v, &[self.high, self.low]);
    }
    pub fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(32);
        self.put(&mut v);
        Datum::from_bytes(v)
    }
}
impl Path {
    pub fn from_bytes(b: &[u8]) -> Path {
        Path {
            closed: i4(b, 4) != 0,
            p: points(&b[12..], i4(b, 0) as usize),
        }
    }
    pub fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(12 + 16 * self.p.len());
        v.extend_from_slice(&(self.p.len() as i32).to_le_bytes());
        v.extend_from_slice(&(self.closed as i32).to_le_bytes());
        v.extend_from_slice(&0i32.to_le_bytes());
        put_points(&mut v, &self.p);
        Datum::from_bytes(v)
    }
}
impl Polygon {
    pub fn from_bytes(b: &[u8]) -> Polygon {
        Polygon {
            boundbox: GeoBox::from_bytes(&b[4..]),
            p: points(&b[36..], i4(b, 0) as usize),
        }
    }
    pub fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(36 + 16 * self.p.len());
        v.extend_from_slice(&(self.p.len() as i32).to_le_bytes());
        self.boundbox.put(&mut v);
        put_points(&mut v, &self.p);
        Datum::from_bytes(v)
    }
    /// A polygon with its bounding box computed (`make_bound_box`).
    fn new(p: Vec<Point>) -> Polygon {
        Polygon {
            boundbox: make_bound_box(&p),
            p,
        }
    }
}
impl Circle {
    pub fn from_bytes(b: &[u8]) -> Circle {
        Circle {
            center: Point::from_bytes(b),
            radius: f8(b, 2),
        }
    }
    pub fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(24);
        put(&mut v, &[self.center.x, self.center.y, self.radius]);
        Datum::from_bytes(v)
    }
}

// ---------- text I/O ----------

fn invalid(type_name: &str, orig: &str) -> PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "invalid input syntax for type %s: \"%s\"", type_name, orig
    )
}

/// A cursor over an input string; reads past the end as NUL like C.
struct Cur<'a> {
    s: &'a str,
    i: usize,
    type_name: &'static str,
}

impl Cur<'_> {
    fn at(&self) -> u8 {
        self.s.as_bytes().get(self.i).copied().unwrap_or(0)
    }
    fn at_end(&self) -> bool {
        self.i >= self.s.len()
    }
    fn skip_ws(&mut self) {
        while is_space(self.at()) {
            self.i += 1;
        }
    }
    fn fail(&self) -> PgError {
        invalid(self.type_name, self.s)
    }
    /// `*s++ != c` → fail.
    fn expect(&mut self, c: u8) -> Result<()> {
        let ok = self.at() == c;
        self.i += 1;
        if ok { Ok(()) } else { Err(self.fail()) }
    }
    /// `single_decode`
    fn single(&mut self) -> Result<f64> {
        let rest = self.s.get(self.i..).unwrap_or("");
        let (v, n) = float8in_internal(rest, self.type_name, self.s)?;
        self.i += n;
        Ok(v)
    }
    /// `pair_decode`; `endptr` false = must end the string.
    fn pair(&mut self, endptr: bool) -> Result<Point> {
        self.skip_ws();
        let has_delim = self.at() == b'(';
        if has_delim {
            self.i += 1;
        }
        let x = self.single()?;
        self.expect(b',')?;
        let y = self.single()?;
        if has_delim {
            self.expect(b')')?;
            self.skip_ws();
        }
        if !endptr && !self.at_end() {
            return Err(self.fail());
        }
        Ok(Point { x, y })
    }
    /// `path_decode`: `npts` points; returns them and `isopen`.
    fn path(&mut self, opentype: bool, npts: usize, endptr: bool) -> Result<(Vec<Point>, bool)> {
        let mut depth = 0;
        self.skip_ws();
        let isopen = self.at() == b'[';
        if isopen {
            if !opentype {
                return Err(self.fail());
            }
            depth += 1;
            self.i += 1;
        } else if self.at() == b'(' {
            let mut cp = self.i + 1;
            while is_space(self.s.as_bytes().get(cp).copied().unwrap_or(0)) {
                cp += 1;
            }
            // "((x,y),...)", or "(x,y,...)" with no other '('
            if self.s.as_bytes().get(cp) == Some(&b'(') || self.s[self.i..].rfind('(') == Some(0) {
                depth += 1;
                self.i = cp;
            }
        }
        let mut p = Vec::new();
        for _ in 0..npts {
            p.push(self.pair(true)?);
            if self.at() == b',' {
                self.i += 1;
            }
        }
        while depth > 0 {
            if self.at() == b')' || (self.at() == b']' && isopen && depth == 1) {
                depth -= 1;
                self.i += 1;
                self.skip_ws();
            } else {
                return Err(self.fail());
            }
        }
        if !endptr && !self.at_end() {
            return Err(self.fail());
        }
        Ok((p, isopen))
    }
}

fn cur<'a>(s: &'a str, type_name: &'static str) -> Cur<'a> {
    Cur { s, i: 0, type_name }
}

/// `pair_count`: points in a string with `,` delimiters (-1 if even).
fn pair_count(s: &str) -> i64 {
    let n = s.bytes().filter(|&c| c == b',').count() as i64;
    if n % 2 == 1 { (n + 1) / 2 } else { -1 }
}

#[derive(Clone, Copy)]
enum Delim {
    None,
    Open,
    Closed,
}

fn pair_encode(out: &mut String, p: &Point, efd: i32) {
    out.push_str(&float8out(p.x, efd));
    out.push(',');
    out.push_str(&float8out(p.y, efd));
}

fn path_encode(d: Delim, pts: &[Point], efd: i32) -> String {
    let mut s = String::new();
    match d {
        Delim::Closed => s.push('('),
        Delim::Open => s.push('['),
        Delim::None => {}
    }
    for (i, p) in pts.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        s.push('(');
        pair_encode(&mut s, p, efd);
        s.push(')');
    }
    match d {
        Delim::Closed => s.push(')'),
        Delim::Open => s.push(']'),
        Delim::None => {}
    }
    s
}

pub fn point_in(s: &str) -> Result<Point> {
    cur(s, "point").pair(false)
}
pub fn point_out(p: &Point, efd: i32) -> String {
    path_encode(Delim::None, &[*p], efd)
}

pub fn lseg_in(s: &str) -> Result<Lseg> {
    let (p, _) = cur(s, "lseg").path(true, 2, false)?;
    Ok(Lseg { p: [p[0], p[1]] })
}
pub fn lseg_out(l: &Lseg, efd: i32) -> String {
    path_encode(Delim::Open, &l.p, efd)
}

fn reorder(mut b: GeoBox) -> GeoBox {
    if f_lt(b.high.x, b.low.x) {
        std::mem::swap(&mut b.high.x, &mut b.low.x);
    }
    if f_lt(b.high.y, b.low.y) {
        std::mem::swap(&mut b.high.y, &mut b.low.y);
    }
    b
}

pub fn box_in(s: &str) -> Result<GeoBox> {
    let (p, _) = cur(s, "box").path(false, 2, false)?;
    Ok(reorder(GeoBox {
        high: p[0],
        low: p[1],
    }))
}
pub fn box_out(b: &GeoBox, efd: i32) -> String {
    path_encode(Delim::None, &[b.high, b.low], efd)
}

pub fn line_in(s: &str) -> Result<Line> {
    let mut c = cur(s, "line");
    c.skip_ws();
    if c.at() == b'{' {
        c.i += 1;
        let a = c.single()?;
        c.expect(b',')?;
        let b = c.single()?;
        c.expect(b',')?;
        let cc = c.single()?;
        c.expect(b'}')?;
        c.skip_ws();
        if !c.at_end() {
            return Err(c.fail());
        }
        if fp_zero(a) && fp_zero(b) {
            return Err(error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "invalid line specification: A and B cannot both be zero"
            ));
        }
        Ok(Line { a, b, c: cc })
    } else {
        let (p, _) = c.path(true, 2, false)?;
        let l = Lseg { p: [p[0], p[1]] };
        if point_eq_point(&l.p[0], &l.p[1]) {
            return Err(error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "invalid line specification: must be two distinct points"
            ));
        }
        line_construct(&l.p[0], lseg_sl(&l)?)
    }
}
pub fn line_out(l: &Line, efd: i32) -> String {
    format!(
        "{{{},{},{}}}",
        float8out(l.a, efd),
        float8out(l.b, efd),
        float8out(l.c, efd)
    )
}

pub fn path_in(s: &str) -> Result<Path> {
    let npts = pair_count(s);
    let mut c = cur(s, "path");
    if npts <= 0 {
        return Err(c.fail());
    }
    c.skip_ws();
    let mut depth = 0;
    if c.at() == b'(' && s[c.i..].rfind('(') == Some(0) {
        c.i += 1;
        depth += 1;
    }
    let (p, isopen) = c.path(true, npts as usize, true)?;
    if depth >= 1 {
        c.expect(b')')?;
        c.skip_ws();
    }
    if !c.at_end() {
        return Err(c.fail());
    }
    Ok(Path { closed: !isopen, p })
}
pub fn path_out(p: &Path, efd: i32) -> String {
    let d = if p.closed { Delim::Closed } else { Delim::Open };
    path_encode(d, &p.p, efd)
}

pub fn poly_in(s: &str) -> Result<Polygon> {
    let npts = pair_count(s);
    let mut c = cur(s, "polygon");
    if npts <= 0 {
        return Err(c.fail());
    }
    let (p, _) = c.path(false, npts as usize, false)?;
    Ok(Polygon::new(p))
}
pub fn poly_out(p: &Polygon, efd: i32) -> String {
    path_encode(Delim::Closed, &p.p, efd)
}

pub fn circle_in(s: &str) -> Result<Circle> {
    let mut c = cur(s, "circle");
    let mut depth = 0;
    c.skip_ws();
    if c.at() == b'<' {
        depth += 1;
        c.i += 1;
    } else if c.at() == b'(' {
        let mut cp = c.i + 1;
        while is_space(s.as_bytes().get(cp).copied().unwrap_or(0)) {
            cp += 1;
        }
        if s.as_bytes().get(cp) == Some(&b'(') {
            depth += 1;
            c.i = cp;
        }
    }
    let center = c.pair(true)?;
    if c.at() == b',' {
        c.i += 1;
    }
    let radius = c.single()?;
    // NaN is accepted
    if radius < 0.0 {
        return Err(c.fail());
    }
    while depth > 0 {
        if c.at() == b')' || (c.at() == b'>' && depth == 1) {
            depth -= 1;
            c.i += 1;
            c.skip_ws();
        } else {
            return Err(c.fail());
        }
    }
    if !c.at_end() {
        return Err(c.fail());
    }
    Ok(Circle { center, radius })
}
pub fn circle_out(c: &Circle, efd: i32) -> String {
    let mut s = String::from("<(");
    pair_encode(&mut s, &c.center, efd);
    s.push_str("),");
    s.push_str(&float8out(c.radius, efd));
    s.push('>');
    s
}

// ---------- binary I/O ----------

fn recv_point(b: &mut &[u8]) -> Result<Point> {
    Ok(Point {
        x: float8recv(b)?,
        y: float8recv(b)?,
    })
}
fn send(vs: &[f64]) -> Vec<u8> {
    vs.iter().flat_map(|v| v.to_be_bytes()).collect()
}
fn send_points(head: Vec<u8>, p: &[Point]) -> Vec<u8> {
    let mut v = head;
    for q in p {
        v.extend(send(&[q.x, q.y]));
    }
    v
}
macro_rules! bad_binary {
    ($m:literal) => {
        error!(sqlstate::INVALID_BINARY_REPRESENTATION, $m)
    };
}

pub fn point_recv(b: &mut &[u8]) -> Result<Point> {
    recv_point(b)
}
pub fn point_send(p: &Point) -> Vec<u8> {
    send(&[p.x, p.y])
}
pub fn lseg_recv(b: &mut &[u8]) -> Result<Lseg> {
    Ok(Lseg {
        p: [recv_point(b)?, recv_point(b)?],
    })
}
pub fn lseg_send(l: &Lseg) -> Vec<u8> {
    send_points(vec![], &l.p)
}
pub fn line_recv(b: &mut &[u8]) -> Result<Line> {
    let l = Line {
        a: float8recv(b)?,
        b: float8recv(b)?,
        c: float8recv(b)?,
    };
    if fp_zero(l.a) && fp_zero(l.b) {
        return Err(bad_binary!(
            "invalid line specification: A and B cannot both be zero"
        ));
    }
    Ok(l)
}
pub fn line_send(l: &Line) -> Vec<u8> {
    send(&[l.a, l.b, l.c])
}
pub fn box_recv(b: &mut &[u8]) -> Result<GeoBox> {
    Ok(reorder(GeoBox {
        high: recv_point(b)?,
        low: recv_point(b)?,
    }))
}
pub fn box_send(b: &GeoBox) -> Vec<u8> {
    send_points(vec![], &[b.high, b.low])
}
fn recv_npts(b: &mut &[u8], header: usize, bad: fn() -> PgError) -> Result<usize> {
    let npts = i32::from_be_bytes(getarray(b)?);
    if npts <= 0 || npts as i64 >= (i32::MAX as i64 - header as i64) / 16 {
        return Err(bad());
    }
    Ok(npts as usize)
}
pub fn path_recv(b: &mut &[u8]) -> Result<Path> {
    let closed = getbyte(b)? != 0;
    let n = recv_npts(b, 16, || {
        bad_binary!("invalid number of points in external \"path\" value")
    })?;
    // ponytail: no up-front allocation of npts points, so a huge npts
    // fails "insufficient data" where stock may fail the palloc first.
    let p = (0..n).map(|_| recv_point(b)).collect::<Result<_>>()?;
    Ok(Path { closed, p })
}
pub fn path_send(p: &Path) -> Vec<u8> {
    let mut h = vec![p.closed as u8];
    h.extend((p.p.len() as i32).to_be_bytes());
    send_points(h, &p.p)
}
pub fn poly_recv(b: &mut &[u8]) -> Result<Polygon> {
    let n = recv_npts(b, 40, || {
        bad_binary!("invalid number of points in external \"polygon\" value")
    })?;
    let p = (0..n).map(|_| recv_point(b)).collect::<Result<_>>()?;
    Ok(Polygon::new(p))
}
pub fn poly_send(p: &Polygon) -> Vec<u8> {
    send_points((p.p.len() as i32).to_be_bytes().to_vec(), &p.p)
}
pub fn circle_recv(b: &mut &[u8]) -> Result<Circle> {
    let c = Circle {
        center: recv_point(b)?,
        radius: float8recv(b)?,
    };
    if c.radius < 0.0 {
        return Err(bad_binary!("invalid radius in external \"circle\" value"));
    }
    Ok(c)
}
pub fn circle_send(c: &Circle) -> Vec<u8> {
    send(&[c.center.x, c.center.y, c.radius])
}

// ---------- internal routines ----------

fn point_eq_point(p1: &Point, p2: &Point) -> bool {
    if p1.x.is_nan() || p1.y.is_nan() || p2.x.is_nan() || p2.y.is_nan() {
        return f_eq(p1.x, p2.x) && f_eq(p1.y, p2.y);
    }
    fp_eq(p1.x, p2.x) && fp_eq(p1.y, p2.y)
}

fn point_dt(p1: &Point, p2: &Point) -> Result<f64> {
    Ok(mi(p1.x, p2.x)?.hypot(mi(p1.y, p2.y)?))
}

fn point_sl(p1: &Point, p2: &Point) -> Result<f64> {
    if fp_eq(p1.x, p2.x) {
        return Ok(f64::INFINITY);
    }
    if fp_eq(p1.y, p2.y) {
        return Ok(0.0);
    }
    div(mi(p1.y, p2.y)?, mi(p1.x, p2.x)?)
}

fn point_invsl(p1: &Point, p2: &Point) -> Result<f64> {
    if fp_eq(p1.x, p2.x) {
        return Ok(0.0);
    }
    if fp_eq(p1.y, p2.y) {
        return Ok(f64::INFINITY);
    }
    div(mi(p1.x, p2.x)?, mi(p2.y, p1.y)?)
}

fn point_add_point(p1: &Point, p2: &Point) -> Result<Point> {
    Ok(Point {
        x: pl(p1.x, p2.x)?,
        y: pl(p1.y, p2.y)?,
    })
}
fn point_sub_point(p1: &Point, p2: &Point) -> Result<Point> {
    Ok(Point {
        x: mi(p1.x, p2.x)?,
        y: mi(p1.y, p2.y)?,
    })
}
fn point_mul_point(p1: &Point, p2: &Point) -> Result<Point> {
    Ok(Point {
        x: mi(mul(p1.x, p2.x)?, mul(p1.y, p2.y)?)?,
        y: pl(mul(p1.x, p2.y)?, mul(p1.y, p2.x)?)?,
    })
}
fn point_div_point(p1: &Point, p2: &Point) -> Result<Point> {
    let d = pl(mul(p2.x, p2.x)?, mul(p2.y, p2.y)?)?;
    Ok(Point {
        x: div(pl(mul(p1.x, p2.x)?, mul(p1.y, p2.y)?)?, d)?,
        y: div(mi(mul(p1.y, p2.x)?, mul(p1.x, p2.y)?)?, d)?,
    })
}

fn line_construct(pt: &Point, m: f64) -> Result<Line> {
    Ok(if m.is_infinite() {
        Line {
            a: -1.0,
            b: 0.0,
            c: pt.x,
        }
    } else if m == 0.0 {
        Line {
            a: 0.0,
            b: -1.0,
            c: pt.y,
        }
    } else {
        let c = mi(pt.y, mul(m, pt.x)?)?;
        Line {
            a: m,
            b: -1.0,
            c: if c == 0.0 { 0.0 } else { c },
        }
    })
}

fn line_sl(l: &Line) -> Result<f64> {
    if fp_zero(l.a) {
        return Ok(0.0);
    }
    if fp_zero(l.b) {
        return Ok(f64::INFINITY);
    }
    div(l.a, -l.b)
}

fn line_invsl(l: &Line) -> Result<f64> {
    if fp_zero(l.a) {
        return Ok(f64::INFINITY);
    }
    if fp_zero(l.b) {
        return Ok(0.0);
    }
    div(l.b, l.a)
}

fn line_interpt_line(l1: &Line, l2: &Line) -> Result<Option<Point>> {
    let (x, y);
    if !fp_zero(l1.b) {
        if fp_eq(l2.a, mul(l1.a, div(l2.b, l1.b)?)?) {
            return Ok(None);
        }
        x = div(
            mi(mul(l1.b, l2.c)?, mul(l2.b, l1.c)?)?,
            mi(mul(l1.a, l2.b)?, mul(l2.a, l1.b)?)?,
        )?;
        y = div(-pl(mul(l1.a, x)?, l1.c)?, l1.b)?;
    } else if !fp_zero(l2.b) {
        if fp_eq(l1.a, mul(l2.a, div(l1.b, l2.b)?)?) {
            return Ok(None);
        }
        x = div(
            mi(mul(l2.b, l1.c)?, mul(l1.b, l2.c)?)?,
            mi(mul(l2.a, l1.b)?, mul(l1.a, l2.b)?)?,
        )?;
        y = div(-pl(mul(l2.a, x)?, l2.c)?, l2.b)?;
    } else {
        return Ok(None);
    }
    Ok(Some(Point {
        x: if x == 0.0 { 0.0 } else { x },
        y: if y == 0.0 { 0.0 } else { y },
    }))
}

fn line_contain_point(l: &Line, p: &Point) -> Result<bool> {
    Ok(fp_zero(pl(pl(mul(l.a, p.x)?, mul(l.b, p.y)?)?, l.c)?))
}

/// `line_closept_point`: distance and closest point (`point` itself and
/// NaN if the perpendicular doesn't meet the line).
fn line_closept_point(l: &Line, point: &Point) -> Result<(f64, Point)> {
    let tmp = line_construct(point, line_invsl(l)?)?;
    match line_interpt_line(&tmp, l)? {
        None => Ok((f64::NAN, *point)),
        Some(c) => Ok((point_dt(&c, point)?, c)),
    }
}

fn lseg_sl(l: &Lseg) -> Result<f64> {
    point_sl(&l.p[0], &l.p[1])
}
fn lseg_invsl(l: &Lseg) -> Result<f64> {
    point_invsl(&l.p[0], &l.p[1])
}

fn lseg_contain_point(l: &Lseg, pt: &Point) -> Result<bool> {
    Ok(fp_eq(
        point_dt(pt, &l.p[0])? + point_dt(pt, &l.p[1])?,
        point_dt(&l.p[0], &l.p[1])?,
    ))
}

fn lseg_interpt_line(l: &Lseg, line: &Line) -> Result<Option<Point>> {
    let tmp = line_construct(&l.p[0], lseg_sl(l)?)?;
    let Some(interpt) = line_interpt_line(&tmp, line)? else {
        return Ok(None);
    };
    if !lseg_contain_point(l, &interpt)? {
        return Ok(None);
    }
    // snap to matching endpoints (rounding residue)
    Ok(Some(if point_eq_point(&l.p[0], &interpt) {
        l.p[0]
    } else if point_eq_point(&l.p[1], &interpt) {
        l.p[1]
    } else {
        interpt
    }))
}

fn lseg_interpt_lseg(l1: &Lseg, l2: &Lseg) -> Result<Option<Point>> {
    let tmp = line_construct(&l2.p[0], lseg_sl(l2)?)?;
    let Some(interpt) = lseg_interpt_line(l1, &tmp)? else {
        return Ok(None);
    };
    if !lseg_contain_point(l2, &interpt)? {
        return Ok(None);
    }
    Ok(Some(interpt))
}

fn lseg_closept_point(l: &Lseg, pt: &Point) -> Result<(f64, Point)> {
    let tmp = line_construct(pt, point_invsl(&l.p[0], &l.p[1])?)?;
    let (_, closept) = lseg_closept_line(l, &tmp)?;
    Ok((point_dt(&closept, pt)?, closept))
}

fn lseg_closept_line(l: &Lseg, line: &Line) -> Result<(f64, Point)> {
    if let Some(p) = lseg_interpt_line(l, line)? {
        return Ok((0.0, p));
    }
    let d1 = line_closept_point(line, &l.p[0])?.0;
    let d2 = line_closept_point(line, &l.p[1])?.0;
    Ok(if d1 < d2 { (d1, l.p[0]) } else { (d2, l.p[1]) })
}

fn lseg_closept_lseg(on: &Lseg, to: &Lseg) -> Result<(f64, Point)> {
    if let Some(p) = lseg_interpt_lseg(on, to)? {
        return Ok((0.0, p));
    }
    let (mut dist, mut r) = lseg_closept_point(on, &to.p[0])?;
    let (d, point) = lseg_closept_point(on, &to.p[1])?;
    if f_lt(d, dist) {
        dist = d;
        r = point;
    }
    for p in &on.p {
        let d = lseg_closept_point(to, p)?.0;
        if f_lt(d, dist) {
            dist = d;
            r = *p;
        }
    }
    Ok((dist, r))
}

fn box_construct(p1: &Point, p2: &Point) -> GeoBox {
    let (hx, lx) = if f_gt(p1.x, p2.x) {
        (p1.x, p2.x)
    } else {
        (p2.x, p1.x)
    };
    let (hy, ly) = if f_gt(p1.y, p2.y) {
        (p1.y, p2.y)
    } else {
        (p2.y, p1.y)
    };
    GeoBox {
        high: Point { x: hx, y: hy },
        low: Point { x: lx, y: ly },
    }
}

fn box_cn(b: &GeoBox) -> Result<Point> {
    Ok(Point {
        x: div(pl(b.high.x, b.low.x)?, 2.0)?,
        y: div(pl(b.high.y, b.low.y)?, 2.0)?,
    })
}

fn box_ov(b1: &GeoBox, b2: &GeoBox) -> bool {
    fp_le(b1.low.x, b2.high.x)
        && fp_le(b2.low.x, b1.high.x)
        && fp_le(b1.low.y, b2.high.y)
        && fp_le(b2.low.y, b1.high.y)
}

fn box_wd(b: &GeoBox) -> Result<f64> {
    mi(b.high.x, b.low.x)
}
fn box_ht(b: &GeoBox) -> Result<f64> {
    mi(b.high.y, b.low.y)
}
fn box_ar(b: &GeoBox) -> Result<f64> {
    mul(box_wd(b)?, box_ht(b)?)
}

fn box_contain_box(c: &GeoBox, d: &GeoBox) -> bool {
    fp_ge(c.high.x, d.high.x)
        && fp_le(c.low.x, d.low.x)
        && fp_ge(c.high.y, d.high.y)
        && fp_le(c.low.y, d.low.y)
}

fn box_contain_point(b: &GeoBox, p: &Point) -> bool {
    b.high.x >= p.x && b.low.x <= p.x && b.high.y >= p.y && b.low.y <= p.y
}

fn box_contain_lseg(b: &GeoBox, l: &Lseg) -> bool {
    box_contain_point(b, &l.p[0]) && box_contain_point(b, &l.p[1])
}

/// The box's four sides, in `box_closept_point`'s order.
fn box_sides(b: &GeoBox) -> [Lseg; 4] {
    let ul = Point {
        x: b.low.x,
        y: b.high.y,
    };
    let lr = Point {
        x: b.high.x,
        y: b.low.y,
    };
    [
        Lseg { p: [b.low, ul] },
        Lseg { p: [b.high, ul] },
        Lseg { p: [b.low, lr] },
        Lseg { p: [b.high, lr] },
    ]
}

fn box_closept_point(b: &GeoBox, pt: &Point) -> Result<(f64, Point)> {
    if box_contain_point(b, pt) {
        return Ok((0.0, *pt));
    }
    let sides = box_sides(b);
    let (mut dist, mut r) = lseg_closept_point(&sides[0], pt)?;
    for s in &sides[1..] {
        let (d, c) = lseg_closept_point(s, pt)?;
        if f_lt(d, dist) {
            dist = d;
            r = c;
        }
    }
    Ok((dist, r))
}

/// `box_interpt_lseg`; `want` = the caller passed a result pointer, which
/// makes it compute the closest point to the box center (and its errors).
fn box_interpt_lseg(b: &GeoBox, l: &Lseg, want: bool) -> Result<Option<Point>> {
    let lbox = GeoBox {
        low: Point {
            x: f_min(l.p[0].x, l.p[1].x),
            y: f_min(l.p[0].y, l.p[1].y),
        },
        high: Point {
            x: f_max(l.p[0].x, l.p[1].x),
            y: f_max(l.p[0].y, l.p[1].y),
        },
    };
    if !box_ov(&lbox, b) {
        return Ok(None);
    }
    let r = if want {
        lseg_closept_point(l, &box_cn(b)?)?.1
    } else {
        Point { x: 0.0, y: 0.0 }
    };
    if box_contain_point(b, &l.p[0]) || box_contain_point(b, &l.p[1]) {
        return Ok(Some(r));
    }
    for s in &box_sides(b) {
        if lseg_interpt_lseg(s, l)?.is_some() {
            return Ok(Some(r));
        }
    }
    Ok(None)
}

fn box_closept_lseg(b: &GeoBox, l: &Lseg, want: bool) -> Result<(f64, Point)> {
    if let Some(p) = box_interpt_lseg(b, l, want)? {
        return Ok((0.0, p));
    }
    let sides = box_sides(b);
    let (mut dist, mut r) = lseg_closept_lseg(&sides[0], l)?;
    for s in &sides[1..] {
        let (d, c) = lseg_closept_lseg(s, l)?;
        if f_lt(d, dist) {
            dist = d;
            r = c;
        }
    }
    Ok((dist, r))
}

fn make_bound_box(p: &[Point]) -> GeoBox {
    let (mut x1, mut x2, mut y1, mut y2) = (p[0].x, p[0].x, p[0].y, p[0].y);
    for q in &p[1..] {
        if f_lt(q.x, x1) {
            x1 = q.x;
        }
        if f_gt(q.x, x2) {
            x2 = q.x;
        }
        if f_lt(q.y, y1) {
            y1 = q.y;
        }
        if f_gt(q.y, y2) {
            y2 = q.y;
        }
    }
    GeoBox {
        high: Point { x: x2, y: y2 },
        low: Point { x: x1, y: y1 },
    }
}

const POINT_ON_POLYGON: i32 = i32::MAX;

/// `point_inside`: 0 outside, 1 inside, 2 on the border.
fn point_inside(p: &Point, plist: &[Point]) -> Result<i32> {
    let x0 = mi(plist[0].x, p.x)?;
    let y0 = mi(plist[0].y, p.y)?;
    let (mut prev_x, mut prev_y) = (x0, y0);
    let mut total = 0i32;
    for q in &plist[1..] {
        let x = mi(q.x, p.x)?;
        let y = mi(q.y, p.y)?;
        let cross = lseg_crossing(x, y, prev_x, prev_y)?;
        if cross == POINT_ON_POLYGON {
            return Ok(2);
        }
        total += cross;
        prev_x = x;
        prev_y = y;
    }
    let cross = lseg_crossing(x0, y0, prev_x, prev_y)?;
    if cross == POINT_ON_POLYGON {
        return Ok(2);
    }
    total += cross;
    Ok((total != 0) as i32)
}

fn lseg_crossing(x: f64, y: f64, prev_x: f64, prev_y: f64) -> Result<i32> {
    if fp_zero(y) {
        if fp_zero(x) {
            return Ok(POINT_ON_POLYGON);
        }
        if fp_gt(x, 0.0) {
            if fp_zero(prev_y) {
                return Ok(if fp_gt(prev_x, 0.0) {
                    0
                } else {
                    POINT_ON_POLYGON
                });
            }
            return Ok(if fp_lt(prev_y, 0.0) { 1 } else { -1 });
        }
        if fp_zero(prev_y) {
            return Ok(if fp_lt(prev_x, 0.0) {
                0
            } else {
                POINT_ON_POLYGON
            });
        }
        return Ok(0);
    }
    let y_sign = if fp_gt(y, 0.0) { 1 } else { -1 };
    if fp_zero(prev_y) {
        return Ok(if fp_lt(prev_x, 0.0) { 0 } else { y_sign });
    }
    if (y_sign < 0 && fp_lt(prev_y, 0.0)) || (y_sign > 0 && fp_gt(prev_y, 0.0)) {
        return Ok(0);
    }
    if fp_ge(x, 0.0) && fp_gt(prev_x, 0.0) {
        return Ok(2 * y_sign);
    }
    if fp_lt(x, 0.0) && fp_le(prev_x, 0.0) {
        return Ok(0);
    }
    let z = mi(mul(mi(x, prev_x)?, y)?, mul(mi(y, prev_y)?, x)?)?;
    if fp_zero(z) {
        return Ok(POINT_ON_POLYGON);
    }
    if (y_sign < 0 && fp_lt(z, 0.0)) || (y_sign > 0 && fp_gt(z, 0.0)) {
        return Ok(0);
    }
    Ok(2 * y_sign)
}

fn plist_same(p1: &[Point], p2: &[Point]) -> bool {
    let n = p1.len();
    for i in 0..n {
        if !point_eq_point(&p2[i], &p1[0]) {
            continue;
        }
        // forwards
        if (1..n).all(|ii| point_eq_point(&p2[(i + ii) % n], &p1[ii])) {
            return true;
        }
        // backwards
        if (1..n).all(|ii| point_eq_point(&p2[(i + n - ii % n) % n], &p1[ii])) {
            return true;
        }
    }
    false
}

fn touched_lseg_inside_poly(
    a: &Point,
    b: &Point,
    s: &Lseg,
    poly: &Polygon,
    start: usize,
) -> Result<bool> {
    let t = Lseg { p: [*a, *b] };
    if point_eq_point(a, &s.p[0]) {
        if lseg_contain_point(&t, &s.p[1])? {
            return lseg_inside_poly(b, &s.p[1], poly, start);
        }
    } else if point_eq_point(a, &s.p[1]) {
        if lseg_contain_point(&t, &s.p[0])? {
            return lseg_inside_poly(b, &s.p[0], poly, start);
        }
    } else if lseg_contain_point(&t, &s.p[0])? {
        return lseg_inside_poly(b, &s.p[0], poly, start);
    } else if lseg_contain_point(&t, &s.p[1])? {
        return lseg_inside_poly(b, &s.p[1], poly, start);
    }
    Ok(true)
}

// ponytail: no check_stack_depth; the recursion is bounded by the
// polygon's point count (each level starts further along).
fn lseg_inside_poly(a: &Point, b: &Point, poly: &Polygon, start: usize) -> Result<bool> {
    let n = poly.p.len();
    let t = Lseg { p: [*a, *b] };
    let mut s = Lseg {
        p: [
            poly.p[if start == 0 { n - 1 } else { start - 1 }],
            poly.p[0],
        ],
    };
    let mut res = true;
    let mut intersection = false;
    let mut i = start;
    while i < n && res {
        s.p[1] = poly.p[i];
        if lseg_contain_point(&s, &t.p[0])? {
            if lseg_contain_point(&s, &t.p[1])? {
                return Ok(true);
            }
            res = touched_lseg_inside_poly(&t.p[0], &t.p[1], &s, poly, i + 1)?;
        } else if lseg_contain_point(&s, &t.p[1])? {
            res = touched_lseg_inside_poly(&t.p[1], &t.p[0], &s, poly, i + 1)?;
        } else if let Some(interpt) = lseg_interpt_lseg(&t, &s)? {
            intersection = true;
            res = lseg_inside_poly(&t.p[0], &interpt, poly, i + 1)?;
            if res {
                res = lseg_inside_poly(&t.p[1], &interpt, poly, i + 1)?;
            }
        }
        s.p[0] = s.p[1];
        i += 1;
    }
    if res && !intersection {
        let p = Point {
            x: div(pl(t.p[0].x, t.p[1].x)?, 2.0)?,
            y: div(pl(t.p[0].y, t.p[1].y)?, 2.0)?,
        };
        res = point_inside(&p, &poly.p)? != 0;
    }
    Ok(res)
}

fn poly_contain_poly(c: &Polygon, d: &Polygon) -> Result<bool> {
    if !box_contain_box(&c.boundbox, &d.boundbox) {
        return Ok(false);
    }
    let mut s0 = d.p[d.p.len() - 1];
    for p in &d.p {
        if !lseg_inside_poly(&s0, p, c, 0)? {
            return Ok(false);
        }
        s0 = *p;
    }
    Ok(true)
}

fn poly_overlap_internal(a: &Polygon, b: &Polygon) -> Result<bool> {
    if !box_ov(&a.boundbox, &b.boundbox) {
        return Ok(false);
    }
    let mut sa = Lseg {
        p: [a.p[a.p.len() - 1], a.p[0]],
    };
    for pa in &a.p {
        sa.p[1] = *pa;
        let mut sb = Lseg {
            p: [b.p[b.p.len() - 1], b.p[0]],
        };
        for pb in &b.p {
            sb.p[1] = *pb;
            if lseg_interpt_lseg(&sa, &sb)?.is_some() {
                return Ok(true);
            }
            sb.p[0] = sb.p[1];
        }
        sa.p[0] = sa.p[1];
    }
    Ok(point_inside(&a.p[0], &b.p)? != 0 || point_inside(&b.p[0], &a.p)? != 0)
}

fn dist_ppoly_internal(pt: &Point, poly: &Polygon) -> Result<f64> {
    if point_inside(pt, &poly.p)? != 0 {
        return Ok(0.0);
    }
    let n = poly.p.len();
    let seg = Lseg {
        p: [poly.p[0], poly.p[n - 1]],
    };
    let mut result = lseg_closept_point(&seg, pt)?.0;
    for w in poly.p.windows(2) {
        let d = lseg_closept_point(&Lseg { p: [w[0], w[1]] }, pt)?.0;
        if f_lt(d, result) {
            result = d;
        }
    }
    Ok(result)
}

/// Each segment of a path, with the closing one first for a closed path
/// (the `iprev` loops of path_length, path_distance, ...).
fn path_segs(p: &Path) -> impl Iterator<Item = Lseg> + '_ {
    let n = p.p.len();
    (0..n).filter_map(move |i| {
        let iprev = if i > 0 {
            i - 1
        } else if p.closed {
            n - 1
        } else {
            return None;
        };
        Some(Lseg {
            p: [p.p[iprev], p.p[i]],
        })
    })
}

fn dist_ppath_internal(pt: &Point, path: &Path) -> Result<f64> {
    let mut result: Option<f64> = None;
    for s in path_segs(path) {
        let d = lseg_closept_point(&s, pt)?.0;
        if result.is_none_or(|r| f_lt(d, r)) {
            result = Some(d);
        }
    }
    Ok(result.unwrap_or(0.0))
}

fn circle_ar(c: &Circle) -> Result<f64> {
    mul(mul(c.radius, c.radius)?, PI)
}

fn poly_to_circle(poly: &Polygon) -> Result<Circle> {
    let n = poly.p.len() as f64;
    let mut center = Point { x: 0.0, y: 0.0 };
    for p in &poly.p {
        center = point_add_point(&center, p)?;
    }
    center.x = div(center.x, n)?;
    center.y = div(center.y, n)?;
    let mut radius = 0.0;
    for p in &poly.p {
        radius = pl(radius, point_dt(p, &center)?)?;
    }
    Ok(Circle {
        center,
        radius: div(radius, n)?,
    })
}

fn circle_poly_internal(npts: i32, c: &Circle) -> Result<Polygon> {
    if fp_zero(c.radius) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot convert circle with radius zero to polygon"
        ));
    }
    if npts < 2 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "must request at least 2 points"
        ));
    }
    // C: base_size = 16 * npts as int overflows past 2^27 points
    if npts as i64 * 16 > i32::MAX as i64 || npts as i64 * 16 + 40 > i32::MAX as i64 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "too many points requested"
        ));
    }
    let size = 40 + 16 * npts as i64;
    if size > 0x3fff_ffff {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "invalid memory alloc request size %zu", size
        ));
    }
    let anglestep = div(2.0 * PI, npts as f64)?;
    let mut p = Vec::with_capacity(npts as usize);
    for i in 0..npts {
        let angle = mul(anglestep, i as f64)?;
        let x = mi(c.center.x, mul(c.radius, angle.cos())?)?;
        let y = pl(c.center.y, mul(c.radius, angle.sin())?)?;
        p.push(Point { x, y });
    }
    Ok(Polygon::new(p))
}

// ---------- SQL functions (by prosrc) ----------

// box
pub fn box_same(a: GeoBox, b: GeoBox) -> bool {
    point_eq_point(&a.high, &b.high) && point_eq_point(&a.low, &b.low)
}
pub fn box_overlap(a: GeoBox, b: GeoBox) -> bool {
    box_ov(&a, &b)
}
pub fn box_left(a: GeoBox, b: GeoBox) -> bool {
    fp_lt(a.high.x, b.low.x)
}
pub fn box_overleft(a: GeoBox, b: GeoBox) -> bool {
    fp_le(a.high.x, b.high.x)
}
pub fn box_right(a: GeoBox, b: GeoBox) -> bool {
    fp_gt(a.low.x, b.high.x)
}
pub fn box_overright(a: GeoBox, b: GeoBox) -> bool {
    fp_ge(a.low.x, b.low.x)
}
pub fn box_below(a: GeoBox, b: GeoBox) -> bool {
    fp_lt(a.high.y, b.low.y)
}
pub fn box_overbelow(a: GeoBox, b: GeoBox) -> bool {
    fp_le(a.high.y, b.high.y)
}
pub fn box_above(a: GeoBox, b: GeoBox) -> bool {
    fp_gt(a.low.y, b.high.y)
}
pub fn box_overabove(a: GeoBox, b: GeoBox) -> bool {
    fp_ge(a.low.y, b.low.y)
}
pub fn box_contained(a: GeoBox, b: GeoBox) -> bool {
    box_contain_box(&b, &a)
}
pub fn box_contain(a: GeoBox, b: GeoBox) -> bool {
    box_contain_box(&a, &b)
}
pub fn box_below_eq(a: GeoBox, b: GeoBox) -> bool {
    fp_le(a.high.y, b.low.y)
}
pub fn box_above_eq(a: GeoBox, b: GeoBox) -> bool {
    fp_ge(a.low.y, b.high.y)
}
pub fn box_lt(a: GeoBox, b: GeoBox) -> Result<bool> {
    Ok(fp_lt(box_ar(&a)?, box_ar(&b)?))
}
pub fn box_gt(a: GeoBox, b: GeoBox) -> Result<bool> {
    Ok(fp_gt(box_ar(&a)?, box_ar(&b)?))
}
pub fn box_eq(a: GeoBox, b: GeoBox) -> Result<bool> {
    Ok(fp_eq(box_ar(&a)?, box_ar(&b)?))
}
pub fn box_le(a: GeoBox, b: GeoBox) -> Result<bool> {
    Ok(fp_le(box_ar(&a)?, box_ar(&b)?))
}
pub fn box_ge(a: GeoBox, b: GeoBox) -> Result<bool> {
    Ok(fp_ge(box_ar(&a)?, box_ar(&b)?))
}
pub fn box_area(b: GeoBox) -> Result<f64> {
    box_ar(&b)
}
pub fn box_width(b: GeoBox) -> Result<f64> {
    box_wd(&b)
}
pub fn box_height(b: GeoBox) -> Result<f64> {
    box_ht(&b)
}
pub fn box_distance(a: GeoBox, b: GeoBox) -> Result<f64> {
    point_dt(&box_cn(&a)?, &box_cn(&b)?)
}
pub fn box_center(b: GeoBox) -> Result<Point> {
    box_cn(&b)
}
pub fn box_intersect(a: GeoBox, b: GeoBox) -> Option<GeoBox> {
    if !box_ov(&a, &b) {
        return None;
    }
    Some(GeoBox {
        high: Point {
            x: f_min(a.high.x, b.high.x),
            y: f_min(a.high.y, b.high.y),
        },
        low: Point {
            x: f_max(a.low.x, b.low.x),
            y: f_max(a.low.y, b.low.y),
        },
    })
}
pub fn box_diagonal(b: GeoBox) -> Lseg {
    Lseg { p: [b.high, b.low] }
}

// line
pub fn line_construct_pp(p1: Point, p2: Point) -> Result<Line> {
    if point_eq_point(&p1, &p2) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid line specification: must be two distinct points"
        ));
    }
    line_construct(&p1, point_sl(&p1, &p2)?)
}
pub fn line_intersect(a: Line, b: Line) -> Result<bool> {
    Ok(line_interpt_line(&a, &b)?.is_some())
}
pub fn line_parallel(a: Line, b: Line) -> Result<bool> {
    Ok(line_interpt_line(&a, &b)?.is_none())
}
pub fn line_perp(l1: Line, l2: Line) -> Result<bool> {
    if fp_zero(l1.a) {
        return Ok(fp_zero(l2.b));
    }
    if fp_zero(l2.a) {
        return Ok(fp_zero(l1.b));
    }
    if fp_zero(l1.b) {
        return Ok(fp_zero(l2.a));
    }
    if fp_zero(l2.b) {
        return Ok(fp_zero(l1.a));
    }
    Ok(fp_eq(div(mul(l1.a, l2.a)?, mul(l1.b, l2.b)?)?, -1.0))
}
pub fn line_vertical(l: Line) -> bool {
    fp_zero(l.b)
}
pub fn line_horizontal(l: Line) -> bool {
    fp_zero(l.a)
}
pub fn line_eq(l1: Line, l2: Line) -> Result<bool> {
    if [l1.a, l1.b, l1.c, l2.a, l2.b, l2.c]
        .iter()
        .any(|v| v.is_nan())
    {
        return Ok(f_eq(l1.a, l2.a) && f_eq(l1.b, l2.b) && f_eq(l1.c, l2.c));
    }
    let ratio = if !fp_zero(l2.a) {
        div(l1.a, l2.a)?
    } else if !fp_zero(l2.b) {
        div(l1.b, l2.b)?
    } else if !fp_zero(l2.c) {
        div(l1.c, l2.c)?
    } else {
        1.0
    };
    Ok(fp_eq(l1.a, mul(ratio, l2.a)?)
        && fp_eq(l1.b, mul(ratio, l2.b)?)
        && fp_eq(l1.c, mul(ratio, l2.c)?))
}
pub fn line_distance(l1: Line, l2: Line) -> Result<f64> {
    if line_interpt_line(&l1, &l2)?.is_some() {
        return Ok(0.0);
    }
    let ok = |v: f64| !fp_zero(v) && !v.is_nan();
    let ratio = if ok(l1.a) && ok(l2.a) {
        div(l1.a, l2.a)?
    } else if ok(l1.b) && ok(l2.b) {
        div(l1.b, l2.b)?
    } else {
        1.0
    };
    div(mi(l1.c, mul(ratio, l2.c)?)?.abs(), l1.a.hypot(l1.b))
}
pub fn line_interpt(a: Line, b: Line) -> Result<Option<Point>> {
    line_interpt_line(&a, &b)
}

// path
pub fn path_area(p: Path) -> Result<Option<f64>> {
    if !p.closed {
        return Ok(None);
    }
    let n = p.p.len();
    let mut area = 0.0;
    for i in 0..n {
        let j = (i + 1) % n;
        area = pl(area, mul(p.p[i].x, p.p[j].y)?)?;
        area = mi(area, mul(p.p[i].y, p.p[j].x)?)?;
    }
    div(area.abs(), 2.0).map(Some)
}
pub fn path_n_lt(a: Path, b: Path) -> bool {
    a.p.len() < b.p.len()
}
pub fn path_n_gt(a: Path, b: Path) -> bool {
    a.p.len() > b.p.len()
}
pub fn path_n_eq(a: Path, b: Path) -> bool {
    a.p.len() == b.p.len()
}
pub fn path_n_le(a: Path, b: Path) -> bool {
    a.p.len() <= b.p.len()
}
pub fn path_n_ge(a: Path, b: Path) -> bool {
    a.p.len() >= b.p.len()
}
pub fn path_isclosed(p: Path) -> bool {
    p.closed
}
pub fn path_isopen(p: Path) -> bool {
    !p.closed
}
pub fn path_npoints(p: Path) -> i32 {
    p.p.len() as i32
}
pub fn path_close(mut p: Path) -> Path {
    p.closed = true;
    p
}
pub fn path_open(mut p: Path) -> Path {
    p.closed = false;
    p
}
fn path_bbox(p: &Path) -> GeoBox {
    let mut b = GeoBox {
        high: p.p[0],
        low: p.p[0],
    };
    for q in &p.p[1..] {
        b.high.x = f_max(q.x, b.high.x);
        b.high.y = f_max(q.y, b.high.y);
        b.low.x = f_min(q.x, b.low.x);
        b.low.y = f_min(q.y, b.low.y);
    }
    b
}
pub fn path_inter(p1: Path, p2: Path) -> Result<bool> {
    if !box_ov(&path_bbox(&p1), &path_bbox(&p2)) {
        return Ok(false);
    }
    for s1 in path_segs(&p1) {
        for s2 in path_segs(&p2) {
            if lseg_interpt_lseg(&s1, &s2)?.is_some() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub fn path_distance(p1: Path, p2: Path) -> Result<Option<f64>> {
    let mut min: Option<f64> = None;
    for s1 in path_segs(&p1) {
        for s2 in path_segs(&p2) {
            let d = lseg_closept_lseg(&s1, &s2)?.0;
            if min.is_none_or(|m| f_lt(d, m)) {
                min = Some(d);
            }
        }
    }
    Ok(min)
}
pub fn path_length(p: Path) -> Result<f64> {
    let mut r = 0.0;
    for s in path_segs(&p) {
        r = pl(r, point_dt(&s.p[0], &s.p[1])?)?;
    }
    Ok(r)
}

// point
pub fn point_left(a: Point, b: Point) -> bool {
    fp_lt(a.x, b.x)
}
pub fn point_right(a: Point, b: Point) -> bool {
    fp_gt(a.x, b.x)
}
pub fn point_above(a: Point, b: Point) -> bool {
    fp_gt(a.y, b.y)
}
pub fn point_below(a: Point, b: Point) -> bool {
    fp_lt(a.y, b.y)
}
pub fn point_vert(a: Point, b: Point) -> bool {
    fp_eq(a.x, b.x)
}
pub fn point_horiz(a: Point, b: Point) -> bool {
    fp_eq(a.y, b.y)
}
pub fn point_eq(a: Point, b: Point) -> bool {
    point_eq_point(&a, &b)
}
pub fn point_ne(a: Point, b: Point) -> bool {
    !point_eq_point(&a, &b)
}
pub fn point_distance(a: Point, b: Point) -> Result<f64> {
    point_dt(&a, &b)
}
pub fn point_slope(a: Point, b: Point) -> Result<f64> {
    point_sl(&a, &b)
}

// lseg
pub fn lseg_construct(a: Point, b: Point) -> Lseg {
    Lseg { p: [a, b] }
}
pub fn lseg_length(l: Lseg) -> Result<f64> {
    point_dt(&l.p[0], &l.p[1])
}
pub fn lseg_intersect(a: Lseg, b: Lseg) -> Result<bool> {
    Ok(lseg_interpt_lseg(&a, &b)?.is_some())
}
pub fn lseg_parallel(a: Lseg, b: Lseg) -> Result<bool> {
    Ok(fp_eq(lseg_sl(&a)?, lseg_sl(&b)?))
}
pub fn lseg_perp(a: Lseg, b: Lseg) -> Result<bool> {
    Ok(fp_eq(lseg_sl(&a)?, lseg_invsl(&b)?))
}
pub fn lseg_vertical(l: Lseg) -> bool {
    fp_eq(l.p[0].x, l.p[1].x)
}
pub fn lseg_horizontal(l: Lseg) -> bool {
    fp_eq(l.p[0].y, l.p[1].y)
}
pub fn lseg_eq(a: Lseg, b: Lseg) -> bool {
    point_eq_point(&a.p[0], &b.p[0]) && point_eq_point(&a.p[1], &b.p[1])
}
pub fn lseg_ne(a: Lseg, b: Lseg) -> bool {
    !point_eq_point(&a.p[0], &b.p[0]) || !point_eq_point(&a.p[1], &b.p[1])
}
fn lseg_lens(a: &Lseg, b: &Lseg) -> Result<(f64, f64)> {
    Ok((point_dt(&a.p[0], &a.p[1])?, point_dt(&b.p[0], &b.p[1])?))
}
pub fn lseg_lt(a: Lseg, b: Lseg) -> Result<bool> {
    lseg_lens(&a, &b).map(|(x, y)| fp_lt(x, y))
}
pub fn lseg_le(a: Lseg, b: Lseg) -> Result<bool> {
    lseg_lens(&a, &b).map(|(x, y)| fp_le(x, y))
}
pub fn lseg_gt(a: Lseg, b: Lseg) -> Result<bool> {
    lseg_lens(&a, &b).map(|(x, y)| fp_gt(x, y))
}
pub fn lseg_ge(a: Lseg, b: Lseg) -> Result<bool> {
    lseg_lens(&a, &b).map(|(x, y)| fp_ge(x, y))
}
pub fn lseg_distance(a: Lseg, b: Lseg) -> Result<f64> {
    Ok(lseg_closept_lseg(&a, &b)?.0)
}
pub fn lseg_center(l: Lseg) -> Result<Point> {
    Ok(Point {
        x: div(pl(l.p[0].x, l.p[1].x)?, 2.0)?,
        y: div(pl(l.p[0].y, l.p[1].y)?, 2.0)?,
    })
}
pub fn lseg_interpt(a: Lseg, b: Lseg) -> Result<Option<Point>> {
    lseg_interpt_lseg(&a, &b)
}

// distances
pub fn dist_pl(p: Point, l: Line) -> Result<f64> {
    Ok(line_closept_point(&l, &p)?.0)
}
pub fn dist_lp(l: Line, p: Point) -> Result<f64> {
    dist_pl(p, l)
}
pub fn dist_ps(p: Point, l: Lseg) -> Result<f64> {
    Ok(lseg_closept_point(&l, &p)?.0)
}
pub fn dist_sp(l: Lseg, p: Point) -> Result<f64> {
    dist_ps(p, l)
}
pub fn dist_ppath(p: Point, path: Path) -> Result<f64> {
    dist_ppath_internal(&p, &path)
}
pub fn dist_pathp(path: Path, p: Point) -> Result<f64> {
    dist_ppath_internal(&p, &path)
}
pub fn dist_pb(p: Point, b: GeoBox) -> Result<f64> {
    Ok(box_closept_point(&b, &p)?.0)
}
pub fn dist_bp(b: GeoBox, p: Point) -> Result<f64> {
    dist_pb(p, b)
}
pub fn dist_sl(s: Lseg, l: Line) -> Result<f64> {
    Ok(lseg_closept_line(&s, &l)?.0)
}
pub fn dist_ls(l: Line, s: Lseg) -> Result<f64> {
    dist_sl(s, l)
}
pub fn dist_sb(s: Lseg, b: GeoBox) -> Result<f64> {
    Ok(box_closept_lseg(&b, &s, false)?.0)
}
pub fn dist_bs(b: GeoBox, s: Lseg) -> Result<f64> {
    dist_sb(s, b)
}
fn dist_cpoly_internal(c: &Circle, poly: &Polygon) -> Result<f64> {
    let r = mi(dist_ppoly_internal(&c.center, poly)?, c.radius)?;
    Ok(if r < 0.0 { 0.0 } else { r })
}
pub fn dist_cpoly(c: Circle, p: Polygon) -> Result<f64> {
    dist_cpoly_internal(&c, &p)
}
pub fn dist_polyc(p: Polygon, c: Circle) -> Result<f64> {
    dist_cpoly_internal(&c, &p)
}
pub fn dist_ppoly(p: Point, poly: Polygon) -> Result<f64> {
    dist_ppoly_internal(&p, &poly)
}
pub fn dist_polyp(poly: Polygon, p: Point) -> Result<f64> {
    dist_ppoly_internal(&p, &poly)
}

// closest points
fn non_nan((d, p): (f64, Point)) -> Option<Point> {
    (!d.is_nan()).then_some(p)
}
pub fn close_pl(p: Point, l: Line) -> Result<Option<Point>> {
    line_closept_point(&l, &p).map(non_nan)
}
pub fn close_ps(p: Point, l: Lseg) -> Result<Option<Point>> {
    lseg_closept_point(&l, &p).map(non_nan)
}
pub fn close_lseg(l1: Lseg, l2: Lseg) -> Result<Option<Point>> {
    if lseg_sl(&l1)? == lseg_sl(&l2)? {
        return Ok(None);
    }
    lseg_closept_lseg(&l2, &l1).map(non_nan)
}
pub fn close_pb(p: Point, b: GeoBox) -> Result<Option<Point>> {
    box_closept_point(&b, &p).map(non_nan)
}
pub fn close_ls(l: Line, s: Lseg) -> Result<Option<Point>> {
    if lseg_sl(&s)? == line_sl(&l)? {
        return Ok(None);
    }
    lseg_closept_line(&s, &l).map(non_nan)
}
pub fn close_sb(s: Lseg, b: GeoBox) -> Result<Option<Point>> {
    box_closept_lseg(&b, &s, true).map(non_nan)
}

// containment / intersection
pub fn on_pl(p: Point, l: Line) -> Result<bool> {
    line_contain_point(&l, &p)
}
pub fn on_ps(p: Point, l: Lseg) -> Result<bool> {
    lseg_contain_point(&l, &p)
}
pub fn on_pb(p: Point, b: GeoBox) -> bool {
    box_contain_point(&b, &p)
}
pub fn box_contain_pt(b: GeoBox, p: Point) -> bool {
    box_contain_point(&b, &p)
}
pub fn on_ppath(pt: Point, path: Path) -> Result<bool> {
    if !path.closed {
        let mut a = point_dt(&pt, &path.p[0])?;
        for w in path.p.windows(2) {
            let b = point_dt(&pt, &w[1])?;
            if fp_eq(pl(a, b)?, point_dt(&w[0], &w[1])?) {
                return Ok(true);
            }
            a = b;
        }
        return Ok(false);
    }
    Ok(point_inside(&pt, &path.p)? != 0)
}
pub fn on_sl(s: Lseg, l: Line) -> Result<bool> {
    Ok(line_contain_point(&l, &s.p[0])? && line_contain_point(&l, &s.p[1])?)
}
pub fn on_sb(s: Lseg, b: GeoBox) -> bool {
    box_contain_lseg(&b, &s)
}
pub fn inter_sl(s: Lseg, l: Line) -> Result<bool> {
    Ok(lseg_interpt_line(&s, &l)?.is_some())
}
pub fn inter_sb(s: Lseg, b: GeoBox) -> Result<bool> {
    Ok(box_interpt_lseg(&b, &s, false)?.is_some())
}
pub fn inter_lb(l: Line, b: GeoBox) -> Result<bool> {
    let ll = b.low;
    let ul = Point {
        x: b.low.x,
        y: b.high.y,
    };
    let lr = Point {
        x: b.high.x,
        y: b.low.y,
    };
    for s in [[ll, ul], [b.high, ul], [b.high, lr], [ll, lr]] {
        if lseg_interpt_line(&Lseg { p: s }, &l)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

// polygon
pub fn poly_left(a: Polygon, b: Polygon) -> bool {
    a.boundbox.high.x < b.boundbox.low.x
}
pub fn poly_overleft(a: Polygon, b: Polygon) -> bool {
    a.boundbox.high.x <= b.boundbox.high.x
}
pub fn poly_right(a: Polygon, b: Polygon) -> bool {
    a.boundbox.low.x > b.boundbox.high.x
}
pub fn poly_overright(a: Polygon, b: Polygon) -> bool {
    a.boundbox.low.x >= b.boundbox.low.x
}
pub fn poly_below(a: Polygon, b: Polygon) -> bool {
    a.boundbox.high.y < b.boundbox.low.y
}
pub fn poly_overbelow(a: Polygon, b: Polygon) -> bool {
    a.boundbox.high.y <= b.boundbox.high.y
}
pub fn poly_above(a: Polygon, b: Polygon) -> bool {
    a.boundbox.low.y > b.boundbox.high.y
}
pub fn poly_overabove(a: Polygon, b: Polygon) -> bool {
    a.boundbox.low.y >= b.boundbox.low.y
}
pub fn poly_same(a: Polygon, b: Polygon) -> bool {
    a.p.len() == b.p.len() && plist_same(&a.p, &b.p)
}
pub fn poly_overlap(a: Polygon, b: Polygon) -> Result<bool> {
    poly_overlap_internal(&a, &b)
}
pub fn poly_contain(a: Polygon, b: Polygon) -> Result<bool> {
    poly_contain_poly(&a, &b)
}
pub fn poly_contained(a: Polygon, b: Polygon) -> Result<bool> {
    poly_contain_poly(&b, &a)
}
pub fn poly_contain_pt(poly: Polygon, p: Point) -> Result<bool> {
    Ok(point_inside(&p, &poly.p)? != 0)
}
pub fn pt_contained_poly(p: Point, poly: Polygon) -> Result<bool> {
    Ok(point_inside(&p, &poly.p)? != 0)
}
pub fn poly_distance(a: Polygon, b: Polygon) -> Result<f64> {
    if poly_overlap_internal(&a, &b)? {
        return Ok(0.0);
    }
    let (pa, pb) = (
        Path {
            closed: true,
            p: a.p,
        },
        Path {
            closed: true,
            p: b.p,
        },
    );
    Ok(path_distance(pa, pb)?.unwrap_or(0.0))
}

// constructors and arithmetic
pub fn construct_point(x: f64, y: f64) -> Point {
    Point { x, y }
}
pub fn point_add(a: Point, b: Point) -> Result<Point> {
    point_add_point(&a, &b)
}
pub fn point_sub(a: Point, b: Point) -> Result<Point> {
    point_sub_point(&a, &b)
}
pub fn point_mul(a: Point, b: Point) -> Result<Point> {
    point_mul_point(&a, &b)
}
pub fn point_div(a: Point, b: Point) -> Result<Point> {
    point_div_point(&a, &b)
}
pub fn points_box(a: Point, b: Point) -> GeoBox {
    box_construct(&a, &b)
}
pub fn box_add(b: GeoBox, p: Point) -> Result<GeoBox> {
    Ok(GeoBox {
        high: point_add_point(&b.high, &p)?,
        low: point_add_point(&b.low, &p)?,
    })
}
pub fn box_sub(b: GeoBox, p: Point) -> Result<GeoBox> {
    Ok(GeoBox {
        high: point_sub_point(&b.high, &p)?,
        low: point_sub_point(&b.low, &p)?,
    })
}
pub fn box_mul(b: GeoBox, p: Point) -> Result<GeoBox> {
    let high = point_mul_point(&b.high, &p)?;
    let low = point_mul_point(&b.low, &p)?;
    Ok(box_construct(&high, &low))
}
pub fn box_div(b: GeoBox, p: Point) -> Result<GeoBox> {
    let high = point_div_point(&b.high, &p)?;
    let low = point_div_point(&b.low, &p)?;
    Ok(box_construct(&high, &low))
}
pub fn point_box(p: Point) -> GeoBox {
    GeoBox { high: p, low: p }
}
pub fn boxes_bound_box(a: GeoBox, b: GeoBox) -> GeoBox {
    GeoBox {
        high: Point {
            x: f_max(a.high.x, b.high.x),
            y: f_max(a.high.y, b.high.y),
        },
        low: Point {
            x: f_min(a.low.x, b.low.x),
            y: f_min(a.low.y, b.low.y),
        },
    }
}
pub fn path_add(a: Path, b: Path) -> Option<Path> {
    if a.closed || b.closed {
        return None;
    }
    let mut p = a.p;
    p.extend(b.p);
    Some(Path { closed: false, p })
}
fn path_map(mut path: Path, f: impl Fn(&Point) -> Result<Point>) -> Result<Path> {
    for q in &mut path.p {
        *q = f(q)?;
    }
    Ok(path)
}
pub fn path_add_pt(path: Path, p: Point) -> Result<Path> {
    path_map(path, |q| point_add_point(q, &p))
}
pub fn path_sub_pt(path: Path, p: Point) -> Result<Path> {
    path_map(path, |q| point_sub_point(q, &p))
}
pub fn path_mul_pt(path: Path, p: Point) -> Result<Path> {
    path_map(path, |q| point_mul_point(q, &p))
}
pub fn path_div_pt(path: Path, p: Point) -> Result<Path> {
    path_map(path, |q| point_div_point(q, &p))
}
pub fn path_poly(path: Path) -> Result<Polygon> {
    if !path.closed {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "open path cannot be converted to polygon"
        ));
    }
    Ok(Polygon::new(path.p))
}
pub fn poly_npoints(p: Polygon) -> i32 {
    p.p.len() as i32
}
pub fn poly_center(p: Polygon) -> Result<Point> {
    Ok(poly_to_circle(&p)?.center)
}
pub fn poly_box(p: Polygon) -> GeoBox {
    p.boundbox
}
pub fn box_poly(b: GeoBox) -> Polygon {
    Polygon {
        boundbox: box_construct(&b.high, &b.low),
        p: vec![
            b.low,
            Point {
                x: b.low.x,
                y: b.high.y,
            },
            b.high,
            Point {
                x: b.high.x,
                y: b.low.y,
            },
        ],
    }
}
pub fn poly_path(p: Polygon) -> Path {
    Path {
        closed: true,
        p: p.p,
    }
}

// circle
pub fn circle_same(a: Circle, b: Circle) -> bool {
    ((a.radius.is_nan() && b.radius.is_nan()) || fp_eq(a.radius, b.radius))
        && point_eq_point(&a.center, &b.center)
}
pub fn circle_overlap(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_le(
        point_dt(&a.center, &b.center)?,
        pl(a.radius, b.radius)?,
    ))
}
pub fn circle_overleft(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_le(pl(a.center.x, a.radius)?, pl(b.center.x, b.radius)?))
}
pub fn circle_left(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_lt(pl(a.center.x, a.radius)?, mi(b.center.x, b.radius)?))
}
pub fn circle_right(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_gt(mi(a.center.x, a.radius)?, pl(b.center.x, b.radius)?))
}
pub fn circle_overright(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_ge(mi(a.center.x, a.radius)?, mi(b.center.x, b.radius)?))
}
pub fn circle_contained(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_le(
        point_dt(&a.center, &b.center)?,
        mi(b.radius, a.radius)?,
    ))
}
pub fn circle_contain(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_le(
        point_dt(&a.center, &b.center)?,
        mi(a.radius, b.radius)?,
    ))
}
pub fn circle_below(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_lt(pl(a.center.y, a.radius)?, mi(b.center.y, b.radius)?))
}
pub fn circle_above(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_gt(mi(a.center.y, a.radius)?, pl(b.center.y, b.radius)?))
}
pub fn circle_overbelow(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_le(pl(a.center.y, a.radius)?, pl(b.center.y, b.radius)?))
}
pub fn circle_overabove(a: Circle, b: Circle) -> Result<bool> {
    Ok(fp_ge(mi(a.center.y, a.radius)?, mi(b.center.y, b.radius)?))
}
fn circle_areas(a: &Circle, b: &Circle) -> Result<(f64, f64)> {
    Ok((circle_ar(a)?, circle_ar(b)?))
}
pub fn circle_eq(a: Circle, b: Circle) -> Result<bool> {
    circle_areas(&a, &b).map(|(x, y)| fp_eq(x, y))
}
pub fn circle_ne(a: Circle, b: Circle) -> Result<bool> {
    circle_areas(&a, &b).map(|(x, y)| fp_ne(x, y))
}
pub fn circle_lt(a: Circle, b: Circle) -> Result<bool> {
    circle_areas(&a, &b).map(|(x, y)| fp_lt(x, y))
}
pub fn circle_gt(a: Circle, b: Circle) -> Result<bool> {
    circle_areas(&a, &b).map(|(x, y)| fp_gt(x, y))
}
pub fn circle_le(a: Circle, b: Circle) -> Result<bool> {
    circle_areas(&a, &b).map(|(x, y)| fp_le(x, y))
}
pub fn circle_ge(a: Circle, b: Circle) -> Result<bool> {
    circle_areas(&a, &b).map(|(x, y)| fp_ge(x, y))
}
pub fn circle_add_pt(c: Circle, p: Point) -> Result<Circle> {
    Ok(Circle {
        center: point_add_point(&c.center, &p)?,
        radius: c.radius,
    })
}
pub fn circle_sub_pt(c: Circle, p: Point) -> Result<Circle> {
    Ok(Circle {
        center: point_sub_point(&c.center, &p)?,
        radius: c.radius,
    })
}
pub fn circle_mul_pt(c: Circle, p: Point) -> Result<Circle> {
    Ok(Circle {
        center: point_mul_point(&c.center, &p)?,
        radius: mul(c.radius, p.x.hypot(p.y))?,
    })
}
pub fn circle_div_pt(c: Circle, p: Point) -> Result<Circle> {
    Ok(Circle {
        center: point_div_point(&c.center, &p)?,
        radius: div(c.radius, p.x.hypot(p.y))?,
    })
}
pub fn circle_area(c: Circle) -> Result<f64> {
    circle_ar(&c)
}
pub fn circle_diameter(c: Circle) -> Result<f64> {
    mul(c.radius, 2.0)
}
pub fn circle_radius(c: Circle) -> f64 {
    c.radius
}
pub fn circle_distance(a: Circle, b: Circle) -> Result<f64> {
    let r = mi(point_dt(&a.center, &b.center)?, pl(a.radius, b.radius)?)?;
    Ok(if r < 0.0 { 0.0 } else { r })
}
pub fn circle_contain_pt(c: Circle, p: Point) -> Result<bool> {
    Ok(point_dt(&c.center, &p)? <= c.radius)
}
pub fn pt_contained_circle(p: Point, c: Circle) -> Result<bool> {
    circle_contain_pt(c, p)
}
pub fn dist_pc(p: Point, c: Circle) -> Result<f64> {
    let r = mi(point_dt(&p, &c.center)?, c.radius)?;
    Ok(if r < 0.0 { 0.0 } else { r })
}
pub fn dist_cpoint(c: Circle, p: Point) -> Result<f64> {
    dist_pc(p, c)
}
pub fn circle_center(c: Circle) -> Point {
    c.center
}
pub fn cr_circle(center: Point, radius: f64) -> Circle {
    Circle { center, radius }
}
pub fn circle_box(c: Circle) -> Result<GeoBox> {
    let delta = div(c.radius, 2.0f64.sqrt())?;
    Ok(GeoBox {
        high: Point {
            x: pl(c.center.x, delta)?,
            y: pl(c.center.y, delta)?,
        },
        low: Point {
            x: mi(c.center.x, delta)?,
            y: mi(c.center.y, delta)?,
        },
    })
}
pub fn box_circle(b: GeoBox) -> Result<Circle> {
    let center = Point {
        x: div(pl(b.high.x, b.low.x)?, 2.0)?,
        y: div(pl(b.high.y, b.low.y)?, 2.0)?,
    };
    Ok(Circle {
        center,
        radius: point_dt(&center, &b.high)?,
    })
}
pub fn circle_poly(npts: i32, c: Circle) -> Result<Polygon> {
    circle_poly_internal(npts, &c)
}
pub fn circle_to_poly(c: Circle) -> Result<Polygon> {
    circle_poly_internal(12, &c)
}
pub fn poly_circle(p: Polygon) -> Result<Circle> {
    poly_to_circle(&p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_round_trip() {
        let p = point_in(" ( 1 , 2.5 ) ").unwrap();
        assert_eq!(point_out(&p, 1), "(1,2.5)");
        assert_eq!(Point::from_bytes(p.datum().as_bytes()), p);
        let b = box_in("(1,1),(0,2)").unwrap();
        assert_eq!(box_out(&b, 1), "(1,2),(0,1)");
        let path = path_in("[(1,2),(3,4)]").unwrap();
        assert!(!path.closed);
        assert_eq!(path_out(&path, 1), "[(1,2),(3,4)]");
        assert_eq!(Path::from_bytes(path.datum().as_bytes()), path);
        let poly = poly_in("(0,0),(2,0),(0,2)").unwrap();
        assert_eq!(poly_out(&poly, 1), "((0,0),(2,0),(0,2))");
        assert_eq!(Polygon::from_bytes(poly.datum().as_bytes()), poly);
        assert_eq!(circle_out(&circle_in("<(1,2),3>").unwrap(), 1), "<(1,2),3>");
        assert_eq!(line_out(&line_in("{1,2,3}").unwrap(), 1), "{1,2,3}");
        let e = point_in("(1,2").unwrap_err();
        assert_eq!(
            e.message.render(),
            "invalid input syntax for type point: \"(1,2\""
        );
    }

    #[test]
    fn plist_same_backwards() {
        let a = poly_in("(0,0),(1,0),(1,1),(0,1)").unwrap();
        let b = poly_in("(1,1),(1,0),(0,0),(0,1)").unwrap();
        assert!(poly_same(a, b));
    }
}
