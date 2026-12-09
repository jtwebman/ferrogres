//! contrib/intarray: `query_int` (_int_bool.c), the int4-array operators and
//! functions (_int_op.c, _int_tool.c), and the `gist__int_ops` (_int_gist.c),
//! `gist__intbig_ops` (_intbig_gist.c) and `gin__int_ops` (_int_gin.c)
//! opclasses.
//!
//! A `query_int` datum is the bytes after the varlena header of
//! `QUERYTYPE`: `int32 size`, then `size` ITEMs (`int16 type`,
//! `int16 left`, `int32 val`). A `gist__int_ops` key is an int4 array (a
//! compressed key holds ranges), a `gist__intbig_ops` key is `GISTTYPE`:
//! `int32 flag`, then the signature unless ALLISTRUE.

use ext::old::gin::{
    GinOpclass, GinQuery, SEARCH_MODE_ALL, SEARCH_MODE_DEFAULT, SEARCH_MODE_INCLUDE_EMPTY,
};
use ext::old::gist::{GistOpclass, Split, int_option};
use ext::old::{Datum, Function, Library, Oid, Registry, Result, error, errors, sqlstate};
use std::sync::Arc;

pub const LIBRARY: Library = Library {
    name: "_int",
    register,
};

// --- int4 arrays (the ARRPTR/CHECKARRVALID/new_intArrayType macros) ---

fn nulls_error() -> errors::PgError {
    error!(
        sqlstate::NULL_VALUE_NOT_ALLOWED,
        "array must not contain nulls"
    )
}

/// The elements of an int4 array, `None` for NULLs (all dimensions
/// flattened, like ARRNELEMS/ARRPTR).
fn elems(d: &Datum) -> Vec<Option<i32>> {
    let b = d.as_bytes();
    let ndim = i32::from_le_bytes(b[0..4].try_into().unwrap()) as usize;
    if ndim == 0 {
        return Vec::new();
    }
    let dataoffset = i32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
    let n: usize = (0..ndim)
        .map(|i| i32::from_le_bytes(b[12 + 4 * i..16 + 4 * i].try_into().unwrap()) as usize)
        .product();
    let bitmap = 12 + 8 * ndim;
    let start = if dataoffset == 0 {
        bitmap
    } else {
        dataoffset - 4
    };
    let mut k = 0;
    (0..n)
        .map(|i| {
            if dataoffset != 0 && b[bitmap + i / 8] & (1 << (i % 8)) == 0 {
                return None;
            }
            // (with a bitmap, NULL elements take no space)
            let o = start + 4 * k;
            k += 1;
            Some(i32::from_le_bytes(b[o..o + 4].try_into().unwrap()))
        })
        .collect()
}

/// `ARRNELEMS` + `CHECKARRVALID` + `ARRPTR`.
fn ints(d: &Datum) -> Result<Vec<i32>> {
    elems(d)
        .into_iter()
        .map(|v| v.ok_or_else(nulls_error))
        .collect()
}

/// `new_intArrayType` filled with `v`: a 1-D array, or an empty
/// (zero-dimensional) one.
fn mk(v: &[i32]) -> Datum {
    let mut b = Vec::with_capacity(20 + 4 * v.len());
    let ndim: i32 = if v.is_empty() { 0 } else { 1 };
    b.extend_from_slice(&ndim.to_le_bytes());
    b.extend_from_slice(&0i32.to_le_bytes());
    b.extend_from_slice(&23i32.to_le_bytes()); // INT4OID
    if !v.is_empty() {
        b.extend_from_slice(&(v.len() as i32).to_le_bytes());
        b.extend_from_slice(&1i32.to_le_bytes());
        for x in v {
            b.extend_from_slice(&x.to_le_bytes());
        }
    }
    Datum::from_bytes(b)
}

/// `resize_intArrayType` after an in-place edit of `orig`'s elements:
/// the same array when the count didn't change.
fn resized(orig: &Datum, v: &[i32]) -> Datum {
    let b = orig.as_bytes();
    let ndim = i32::from_le_bytes(b[0..4].try_into().unwrap()) as usize;
    if ndim == 0 || elems(orig).len() != v.len() {
        return mk(v);
    }
    let dataoffset = i32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
    let start = if dataoffset == 0 {
        12 + 8 * ndim
    } else {
        dataoffset - 4
    };
    let mut out = b.to_vec();
    for (i, x) in v.iter().enumerate() {
        out[start + 4 * i..start + 4 * i + 4].copy_from_slice(&x.to_le_bytes());
    }
    Datum::from_bytes(out)
}

/// PREPAREARR: sort and remove duplicates.
fn prepare(mut v: Vec<i32>) -> Vec<i32> {
    v.sort_unstable();
    v.dedup();
    v
}

fn inner_contains(a: &[i32], b: &[i32]) -> bool {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] < b[j] {
            i += 1;
        } else if a[i] == b[j] {
            n += 1;
            i += 1;
            j += 1;
        } else {
            break;
        }
    }
    n == b.len()
}

fn inner_overlap(a: &[i32], b: &[i32]) -> bool {
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] < b[j] {
            i += 1;
        } else if a[i] == b[j] {
            return true;
        } else {
            j += 1;
        }
    }
    false
}

/// `inner_int_union` of sorted arrays.
fn inner_union(a: &[i32], b: &[i32]) -> Vec<i32> {
    let mut r = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            r.push(a[i]);
            i += 1;
            j += 1;
        } else if a[i] < b[j] {
            r.push(a[i]);
            i += 1;
        } else {
            r.push(b[j]);
            j += 1;
        }
    }
    r.extend_from_slice(&a[i..]);
    r.extend_from_slice(&b[j..]);
    r.dedup();
    r
}

/// `inner_int_inter` of sorted arrays.
fn inner_inter(a: &[i32], b: &[i32]) -> Vec<i32> {
    let mut r: Vec<i32> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i] < b[j] {
            i += 1;
        } else if a[i] == b[j] {
            if r.last() != Some(&b[j]) {
                r.push(b[j]);
            }
            i += 1;
            j += 1;
        } else {
            j += 1;
        }
    }
    r
}

/// `internal_size`: elements of a compressed key, -1 on overflow.
fn internal_size(a: &[i32]) -> i64 {
    let mut size = 0i64;
    for i in (0..a.len()).step_by(2) {
        if i == 0 || a[i] != a[i - 1] {
            size += a[i + 1] as i64 - a[i] as i64 + 1;
        }
    }
    if size > i32::MAX as i64 || size < i32::MIN as i64 {
        -1
    } else {
        size
    }
}

// --- query_int (_int_bool.c) ---

const END: i32 = 0;
const ERR: i32 = 1;
const VAL: i32 = 2;
const OPR: i32 = 3;
const OPEN: i32 = 4;
const CLOSE: i32 = 5;

const BOOLEAN_SEARCH_STRATEGY: u16 = 20;
const QUERYTYPEMAXITEMS: usize = (0x3fff_ffff - 8) / 8;

#[derive(Clone, Copy, Debug)]
struct Item {
    ty: i16,
    left: i16,
    val: i32,
}

struct Query(Vec<Item>);

impl Query {
    fn read(d: &Datum) -> Query {
        let b = d.as_bytes();
        let n = i32::from_le_bytes(b[0..4].try_into().unwrap()).max(0) as usize;
        Query(
            (0..n)
                .map(|i| {
                    let o = 4 + 8 * i;
                    Item {
                        ty: i16::from_le_bytes(b[o..o + 2].try_into().unwrap()),
                        left: i16::from_le_bytes(b[o + 2..o + 4].try_into().unwrap()),
                        val: i32::from_le_bytes(b[o + 4..o + 8].try_into().unwrap()),
                    }
                })
                .collect(),
        )
    }
    fn datum(&self) -> Datum {
        let mut b = Vec::with_capacity(4 + 8 * self.0.len());
        b.extend_from_slice(&(self.0.len() as i32).to_le_bytes());
        for it in &self.0 {
            b.extend_from_slice(&it.ty.to_le_bytes());
            b.extend_from_slice(&it.left.to_le_bytes());
            b.extend_from_slice(&it.val.to_le_bytes());
        }
        Datum::from_bytes(b)
    }
    /// `execute` from item `cur`.
    fn execute(&self, cur: isize, calcnot: bool, chk: &dyn Fn(usize, &Item) -> bool) -> bool {
        let it = &self.0[cur as usize];
        if it.ty as i32 == VAL {
            chk(cur as usize, it)
        } else if it.val == b'!' as i32 {
            if calcnot {
                !self.execute(cur - 1, calcnot, chk)
            } else {
                true
            }
        } else if it.val == b'&' as i32 {
            self.execute(cur + it.left as isize, calcnot, chk)
                && self.execute(cur - 1, calcnot, chk)
        } else {
            self.execute(cur + it.left as isize, calcnot, chk)
                || self.execute(cur - 1, calcnot, chk)
        }
    }
    fn run(&self, calcnot: bool, chk: &dyn Fn(usize, &Item) -> bool) -> bool {
        self.execute(self.0.len() as isize - 1, calcnot, chk)
    }
    /// `contains_required_value`
    fn required(&self, cur: isize) -> bool {
        let it = &self.0[cur as usize];
        if it.ty as i32 == VAL {
            true
        } else if it.val == b'!' as i32 {
            false
        } else if it.val == b'&' as i32 {
            self.required(cur + it.left as isize) || self.required(cur - 1)
        } else {
            self.required(cur + it.left as isize) && self.required(cur - 1)
        }
    }
}

/// `execconsistent`: `array` must be sorted.
fn exec_sorted(q: &Query, array: &[i32], calcnot: bool) -> bool {
    q.run(calcnot, &|_, it| array.binary_search(&it.val).is_ok())
}

struct Ws<'a> {
    buf: &'a [u8],
    pos: usize,
    state: i32,
    count: i32,
    str: Vec<(i32, i32)>,
}

const WAITOPERAND: i32 = 1;
const WAITENDOPERAND: i32 = 2;
const WAITOPERATOR: i32 = 3;

impl Ws<'_> {
    fn cur(&self) -> u8 {
        self.buf.get(self.pos).copied().unwrap_or(0)
    }
    fn gettoken(&mut self) -> (i32, i32) {
        let mut nnn: Vec<u8> = Vec::new();
        loop {
            if nnn.len() >= 16 {
                return (ERR, 0);
            }
            let c = self.cur();
            match self.state {
                WAITOPERAND => {
                    nnn.clear();
                    if c.is_ascii_digit() || c == b'-' {
                        self.state = WAITENDOPERAND;
                        nnn.push(c);
                    } else if c == b'!' {
                        self.pos += 1;
                        return (OPR, b'!' as i32);
                    } else if c == b'(' {
                        self.count += 1;
                        self.pos += 1;
                        return (OPEN, 0);
                    } else if c != b' ' {
                        return (ERR, 0);
                    }
                }
                WAITENDOPERAND => {
                    if c.is_ascii_digit() {
                        nnn.push(c);
                    } else {
                        // strtol + range check
                        let s = std::str::from_utf8(&nnn).unwrap();
                        let v = s.parse::<i64>().ok().and_then(|v| i32::try_from(v).ok());
                        let Some(v) = v else { return (ERR, 0) };
                        self.state = WAITOPERATOR;
                        return if self.count != 0 && c == 0 {
                            (ERR, 0)
                        } else {
                            (VAL, v)
                        };
                    }
                }
                WAITOPERATOR => {
                    if c == b'&' || c == b'|' {
                        self.state = WAITOPERAND;
                        self.pos += 1;
                        return (OPR, c as i32);
                    } else if c == b')' {
                        self.pos += 1;
                        self.count -= 1;
                        return (if self.count < 0 { ERR } else { CLOSE }, 0);
                    } else if c == 0 {
                        return (if self.count != 0 { ERR } else { END }, 0);
                    } else if c != b' ' {
                        return (ERR, 0);
                    }
                }
                _ => return (ERR, 0),
            }
            self.pos += 1;
        }
    }
    fn push(&mut self, ty: i32, val: i32) {
        self.str.push((ty, val));
    }
    fn makepol(&mut self) -> Result<()> {
        const STACKDEPTH: usize = 16;
        let mut stack = [0i32; STACKDEPTH];
        let mut lenstack = 0usize;
        loop {
            let (ty, val) = self.gettoken();
            if ty == END {
                break;
            }
            match ty {
                VAL => {
                    self.push(ty, val);
                    while lenstack > 0
                        && (stack[lenstack - 1] == b'&' as i32
                            || stack[lenstack - 1] == b'!' as i32)
                    {
                        lenstack -= 1;
                        self.push(OPR, stack[lenstack]);
                    }
                }
                OPR => {
                    if lenstack > 0 && val == b'|' as i32 {
                        self.push(OPR, val);
                    } else {
                        if lenstack == STACKDEPTH {
                            return Err(error!(
                                sqlstate::STATEMENT_TOO_COMPLEX,
                                "statement too complex"
                            ));
                        }
                        stack[lenstack] = val;
                        lenstack += 1;
                    }
                }
                OPEN => {
                    self.makepol()?;
                    while lenstack > 0
                        && (stack[lenstack - 1] == b'&' as i32
                            || stack[lenstack - 1] == b'!' as i32)
                    {
                        lenstack -= 1;
                        self.push(OPR, stack[lenstack]);
                    }
                }
                CLOSE => {
                    while lenstack > 0 {
                        lenstack -= 1;
                        self.push(OPR, stack[lenstack]);
                    }
                    return Ok(());
                }
                _ => {
                    return Err(error!(sqlstate::SYNTAX_ERROR, "syntax error"));
                }
            }
        }
        while lenstack > 0 {
            lenstack -= 1;
            self.push(OPR, stack[lenstack]);
        }
        Ok(())
    }
}

/// `findoprnd`: fill the "left" fields.
fn findoprnd(ptr: &mut [Item], pos: &mut isize) -> Result<()> {
    let mypos = *pos;
    *pos -= 1;
    let it = ptr[mypos as usize];
    if it.ty as i32 == VAL {
        ptr[mypos as usize].left = 0;
    } else if it.val == b'!' as i32 {
        ptr[mypos as usize].left = -1;
        findoprnd(ptr, pos)?;
    } else {
        findoprnd(ptr, pos)?;
        let delta = *pos - mypos;
        if delta < i16::MIN as isize {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "query_int expression is too complex"
            ));
        }
        ptr[mypos as usize].left = delta as i16;
        findoprnd(ptr, pos)?;
    }
    Ok(())
}

fn bqarr_in(a: &[Datum]) -> Result<Datum> {
    let s = a[0].as_bytes();
    let mut st = Ws {
        buf: s,
        pos: 0,
        state: WAITOPERAND,
        count: 0,
        str: Vec::new(),
    };
    st.makepol()?;
    if st.str.is_empty() {
        return Err(error!(sqlstate::INVALID_PARAMETER_VALUE, "empty query"));
    }
    if st.str.len() > QUERYTYPEMAXITEMS {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "number of query items (%d) exceeds the maximum allowed (%d)",
            st.str.len() as i32,
            QUERYTYPEMAXITEMS as i32
        ));
    }
    let mut items: Vec<Item> = st
        .str
        .iter()
        .map(|&(t, v)| Item {
            ty: t as i16,
            left: 0,
            val: v,
        })
        .collect();
    let mut pos = items.len() as isize - 1;
    findoprnd(&mut items, &mut pos)?;
    Ok(Query(items).datum())
}

fn infix(items: &[Item], cur: &mut isize, buf: &mut String, first: bool) {
    let it = items[*cur as usize];
    if it.ty as i32 == VAL {
        buf.push_str(&it.val.to_string());
        *cur -= 1;
    } else if it.val == b'!' as i32 {
        buf.push('!');
        *cur -= 1;
        let isopr = items[*cur as usize].ty as i32 == OPR;
        if isopr {
            buf.push_str("( ");
        }
        infix(items, cur, buf, isopr);
        if isopr {
            buf.push_str(" )");
        }
    } else {
        let op = it.val as u8 as char;
        *cur -= 1;
        if op == '|' && !first {
            buf.push_str("( ");
        }
        let mut nrm = String::new();
        infix(items, cur, &mut nrm, false);
        infix(items, cur, buf, false);
        buf.push(' ');
        buf.push(op);
        buf.push(' ');
        buf.push_str(&nrm);
        if op == '|' && !first {
            buf.push_str(" )");
        }
    }
}

fn bqarr_out(a: &[Datum]) -> Result<Datum> {
    let q = Query::read(&a[0]);
    if q.0.is_empty() {
        return Err(error!(sqlstate::INVALID_PARAMETER_VALUE, "empty query"));
    }
    let mut s = String::new();
    infix(&q.0, &mut (q.0.len() as isize - 1), &mut s, true);
    Ok(Datum::from_bytes(s.into_bytes()))
}

fn boolop(a: &Datum, q: &Datum) -> Result<Datum> {
    let v = prepare(ints(a)?);
    let q = Query::read(q);
    Ok(Datum::from_bool(exec_sorted(&q, &v, true)))
}

// --- operators and functions (_int_op.c) ---

fn two(a: &[Datum]) -> Result<(Vec<i32>, Vec<i32>)> {
    Ok((ints(&a[0])?, ints(&a[1])?))
}

fn contains(a: &Datum, b: &Datum) -> Result<Datum> {
    let (x, y) = (prepare(ints(a)?), prepare(ints(b)?));
    Ok(Datum::from_bool(inner_contains(&x, &y)))
}

fn same(a: &Datum, b: &Datum) -> Result<bool> {
    let (mut x, mut y) = (ints(a)?, ints(b)?);
    if x.len() != y.len() {
        return Ok(false);
    }
    x.sort_unstable();
    y.sort_unstable();
    Ok(x == y)
}

fn sorted_dir(a: &Datum, asc: bool) -> Result<Datum> {
    let mut v = ints(a)?;
    if asc {
        v.sort_unstable();
    } else {
        v.sort_unstable_by(|x, y| y.cmp(x));
    }
    Ok(resized(a, &v))
}

fn sort(a: &[Datum]) -> Result<Datum> {
    let v = ints(&a[0])?;
    if v.len() < 2 {
        return Ok(a[0].clone());
    }
    let dir = if a.len() == 2 {
        let d = a[1].as_bytes();
        if d.eq_ignore_ascii_case(b"asc") {
            Some(true)
        } else if d.eq_ignore_ascii_case(b"desc") {
            Some(false)
        } else {
            None
        }
    } else {
        Some(true)
    };
    match dir {
        Some(asc) => sorted_dir(&a[0], asc),
        None => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "second parameter must be \"ASC\" or \"DESC\""
        )),
    }
}

fn uniq(a: &[Datum]) -> Result<Datum> {
    let mut v = ints(&a[0])?;
    if v.len() < 2 {
        return Ok(a[0].clone());
    }
    v.dedup();
    Ok(resized(&a[0], &v))
}

fn idx(a: &[Datum]) -> Result<Datum> {
    let v = ints(&a[0])?;
    let e = a[1].as_i32();
    Ok(Datum::from_i32(
        v.iter().position(|&x| x == e).map_or(0, |i| i as i32 + 1),
    ))
}

fn subarray(a: &[Datum]) -> Result<Datum> {
    let mut start = a[1].as_i32();
    let len = if a.len() == 3 { a[2].as_i32() } else { 0 };
    start = if start > 0 { start - 1 } else { start };
    let v = ints(&a[0])?;
    if v.is_empty() {
        return Ok(mk(&[]));
    }
    let c = v.len() as i32;
    if start < 0 {
        start += c;
    }
    let mut end = if len < 0 {
        c + len
    } else if len == 0 {
        c
    } else {
        start.wrapping_add(len)
    };
    if end > c {
        end = c;
    }
    if start < 0 {
        start = 0;
    }
    if start >= end || end <= 0 {
        return Ok(mk(&[]));
    }
    Ok(mk(&v[start as usize..end as usize]))
}

fn del_elem(a: &[Datum]) -> Result<Datum> {
    let v = ints(&a[0])?;
    let e = a[1].as_i32();
    let r: Vec<i32> = v.iter().copied().filter(|&x| x != e).collect();
    Ok(if v.is_empty() {
        a[0].clone()
    } else {
        resized(&a[0], &r)
    })
}

fn subtract(a: &[Datum]) -> Result<Datum> {
    let (x, y) = (prepare(ints(&a[0])?), prepare(ints(&a[1])?));
    let mut r = Vec::new();
    let (mut i, mut k) = (0, 0);
    while i < x.len() {
        if k == y.len() || x[i] < y[k] {
            r.push(x[i]);
            i += 1;
        } else if x[i] == y[k] {
            i += 1;
            k += 1;
        } else {
            k += 1;
        }
    }
    Ok(mk(&r))
}

fn unsupported(_: &[Datum]) -> Result<Datum> {
    Err(error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "intarray support function cannot be called directly"
    ))
}

fn register(r: &mut Registry) {
    r.old_strict(&[
        ("bqarr_in", bqarr_in),
        ("bqarr_out", bqarr_out),
        ("querytree", |_| {
            Err(error!(
                sqlstate::INTERNAL_ERROR,
                "querytree is no longer implemented"
            ))
        }),
        ("boolop", |a| boolop(&a[0], &a[1])),
        ("rboolop", |a| boolop(&a[1], &a[0])),
        ("_int_contains", |a| contains(&a[0], &a[1])),
        ("_int_contained", |a| contains(&a[1], &a[0])),
        ("_int_overlap", |a| {
            let (mut x, mut y) = two(a)?;
            if x.is_empty() || y.is_empty() {
                return Ok(Datum::from_bool(false));
            }
            x.sort_unstable();
            y.sort_unstable();
            Ok(Datum::from_bool(inner_overlap(&x, &y)))
        }),
        ("_int_same", |a| Ok(Datum::from_bool(same(&a[0], &a[1])?))),
        ("_int_different", |a| {
            Ok(Datum::from_bool(!same(&a[0], &a[1])?))
        }),
        ("_int_union", |a| {
            let (mut x, mut y) = two(a)?;
            x.sort_unstable();
            y.sort_unstable();
            Ok(mk(&inner_union(&x, &y)))
        }),
        ("_int_inter", |a| {
            let (mut x, mut y) = two(a)?;
            x.sort_unstable();
            y.sort_unstable();
            Ok(mk(&inner_inter(&x, &y)))
        }),
        ("intset", |a| Ok(mk(&[a[0].as_i32()]))),
        ("icount", |a| Ok(Datum::from_i32(elems(&a[0]).len() as i32))),
        ("sort", sort),
        ("sort_asc", |a| sorted_dir(&a[0], true)),
        ("sort_desc", |a| sorted_dir(&a[0], false)),
        ("uniq", uniq),
        ("idx", idx),
        ("subarray", subarray),
        ("intarray_push_elem", |a| {
            let mut v = ints(&a[0])?;
            v.push(a[1].as_i32());
            Ok(mk(&v))
        }),
        ("intset_union_elem", |a| {
            let mut v = ints(&a[0])?;
            v.push(a[1].as_i32());
            Ok(mk(&prepare(v)))
        }),
        ("intarray_push_array", |a| {
            let (mut x, y) = two(a)?;
            x.extend(y);
            Ok(mk(&x))
        }),
        ("intarray_del_elem", del_elem),
        ("intset_subtract", subtract),
        ("_int_matchsel", unsupported),
        ("_int_overlap_sel", unsupported),
        ("_int_contains_sel", unsupported),
        ("_int_contained_sel", unsupported),
        ("_int_overlap_joinsel", unsupported),
        ("_int_contains_joinsel", unsupported),
        ("_int_contained_joinsel", unsupported),
        ("g_int_compress", unsupported),
        ("g_int_decompress", unsupported),
        ("g_int_penalty", unsupported),
        ("g_int_picksplit", unsupported),
        ("g_int_union", unsupported),
        ("g_int_same", unsupported),
        ("g_int_options", unsupported),
        ("g_intbig_compress", unsupported),
        ("g_intbig_decompress", unsupported),
        ("g_intbig_penalty", unsupported),
        ("g_intbig_picksplit", unsupported),
        ("g_intbig_union", unsupported),
        ("g_intbig_same", unsupported),
        ("g_intbig_options", unsupported),
        ("ginint4_consistent", unsupported),
        ("_intbig_in", |_| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot accept a value of type %s", "intbig_gkey"
            ))
        }),
        ("_intbig_out", |_| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot display a value of type %s", "intbig_gkey"
            ))
        }),
    ]);
    r.add(
        "g_int_consistent",
        Function::Gist(|_, o| {
            Ok(Arc::new(IntGist {
                num_ranges: int_option(o, "numranges").unwrap_or(NUMRANGES_DEFAULT),
            }))
        }),
    );
    r.add(
        "g_intbig_consistent",
        Function::Gist(|_, o| {
            Ok(Arc::new(IntBigGist {
                siglen: int_option(o, "siglen").unwrap_or(SIGLEN_DEFAULT),
            }))
        }),
    );
    // the extractValue (support 2) is core's ginarrayextract: registered under extractQuery
    r.add(
        "ginint4_queryextract",
        Function::Gin(|_| Ok(Box::new(IntGin))),
    );
}

// --- gist__int_ops (_int_gist.c) ---

/// `MAXNUMELTS`
const MAXNUMELTS: i64 = 0x3fff_ffff / 8 / 2;

pub const NUMRANGES_DEFAULT: usize = 100;

pub struct IntGist {
    pub num_ranges: usize,
}

const RT_OVERLAP: u16 = 3;
const RT_SAME: u16 = 6;
const RT_CONTAINS: u16 = 7;
const RT_CONTAINED_BY: u16 = 8;
const RT_OLD_CONTAINS: u16 = 13;
const RT_OLD_CONTAINED_BY: u16 = 14;

fn wish_f(a: i32, b: i32, c: f64) -> f64 {
    // (a-b)^3 is computed in int
    let d = a.wrapping_sub(b);
    -(d.wrapping_mul(d).wrapping_mul(d) as f64) * c
}

impl GistOpclass for IntGist {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        let nr = self.num_ranges;
        if leaf {
            let r = prepare(ints(v)?);
            if r.len() >= 2 * nr {
                return Err(error!(
                    sqlstate::PROGRAM_LIMIT_EXCEEDED,
                    "input array is too big (%d maximum allowed, %d current), use gist__intbig_ops opclass instead",
                    (2 * nr - 1) as i32,
                    r.len() as i32
                ));
            }
            return Ok(mk(&r));
        }
        let r = ints(v)?;
        if r.is_empty() {
            return Ok(v.clone());
        }
        let mut len = r.len();
        if len < 2 * nr {
            return Ok(v.clone());
        }
        let mut dr = r;
        dr.resize(2 * len, 0);
        let mut lenr = (len - nr) as i64;
        let mut i = len as isize - 1;
        let mut j = i;
        while i > 0 && lenr > 0 {
            let r_end = dr[i as usize];
            let mut r_start = r_end;
            while i > 0 && lenr > 0 && dr[i as usize - 1] == r_start.wrapping_sub(1) {
                r_start -= 1;
                i -= 1;
                lenr -= 1;
            }
            dr[2 * j as usize] = r_start;
            dr[2 * j as usize + 1] = r_end;
            i -= 1;
            j -= 1;
        }
        while i >= 0 {
            dr[2 * j as usize] = dr[i as usize];
            dr[2 * j as usize + 1] = dr[i as usize];
            i -= 1;
            j -= 1;
        }
        j += 1;
        if j != 0 {
            let j = j as usize;
            dr.copy_within(2 * j..2 * j + 2 * (len - j), 0);
        }
        len = 2 * (len - j as usize);
        let mut cand = 1usize;
        while len > nr * 2 {
            let mut min = i64::MAX;
            for i in (2..len).step_by(2) {
                if min > dr[i] as i64 - dr[i - 1] as i64 {
                    min = dr[i] as i64 - dr[i - 1] as i64;
                    cand = i;
                }
            }
            dr.copy_within(cand + 1..len, cand - 1);
            len -= 2;
        }
        let lenr = internal_size(&dr[..len]);
        if !(0..=MAXNUMELTS).contains(&lenr) {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "data is too sparse, recreate index using gist__intbig_ops opclass instead"
            ));
        }
        Ok(mk(&dr[..len]))
    }
    fn decompress(&self, k: &Datum) -> Result<Datum> {
        let din = ints(k)?;
        if din.is_empty() || din.len() < 2 * self.num_ranges {
            return Ok(k.clone());
        }
        let lenr = internal_size(&din);
        if !(0..=MAXNUMELTS).contains(&lenr) {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "compressed array is too big, recreate index using gist__intbig_ops opclass instead"
            ));
        }
        let mut r: Vec<i32> = Vec::with_capacity(lenr as usize);
        for i in (0..din.len()).step_by(2) {
            for j in din[i] as i64..=din[i + 1] as i64 {
                if i == 0 || r.last().map(|&x| x as i64) != Some(j) {
                    r.push(j as i32);
                }
            }
        }
        Ok(mk(&r))
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut all = Vec::new();
        for k in keys {
            all.extend(ints(k)?);
        }
        Ok(mk(&prepare(all)))
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        let (o, n) = (ints(orig)?, ints(add)?);
        let ud = inner_union(&o, &n);
        Ok(ud.len() as f32 - o.len() as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let k: Vec<Vec<i32>> = keys.iter().map(ints).collect::<Result<_>>()?;
        let mut maxoff = k.len() - 1;
        let (mut seed_1, mut seed_2) = (0usize, 0usize);
        let mut firsttime = true;
        let mut waste = 0.0f32;
        for i in 1..maxoff {
            for j in i + 1..=maxoff {
                let size_union = inner_union(&k[i - 1], &k[j - 1]).len() as f32;
                let size_inter = inner_inter(&k[i - 1], &k[j - 1]).len() as f32;
                let size_waste = size_union - size_inter;
                if size_waste > waste || firsttime {
                    waste = size_waste;
                    seed_1 = i;
                    seed_2 = j;
                    firsttime = false;
                }
            }
        }
        if seed_1 == 0 || seed_2 == 0 {
            seed_1 = 1;
            seed_2 = 2;
        }
        let mut datum_l = k[seed_1 - 1].clone();
        let mut size_l = datum_l.len() as f32;
        let mut datum_r = k[seed_2 - 1].clone();
        let mut size_r = datum_r.len() as f32;
        maxoff += 1;
        let mut cost: Vec<(usize, f32)> = (1..=maxoff)
            .map(|i| {
                let a = inner_union(&datum_l, &k[i - 1]).len() as f32;
                let b = inner_union(&datum_r, &k[i - 1]).len() as f32;
                (i, ((a - size_l) - (b - size_r)).abs())
            })
            .collect();
        ext::old::util::pg_qsort(&mut cost, &mut |a, b| {
            if a.1 == b.1 {
                0
            } else if a.1 > b.1 {
                1
            } else {
                -1
            }
        });
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for (i, _) in cost {
            if i == seed_1 {
                left.push(i as u16);
                continue;
            } else if i == seed_2 {
                right.push(i as u16);
                continue;
            }
            let union_dl = inner_union(&datum_l, &k[i - 1]);
            let union_dr = inner_union(&datum_r, &k[i - 1]);
            let size_alpha = union_dl.len() as f32;
            let size_beta = union_dr.len() as f32;
            let wish = wish_f(left.len() as i32, right.len() as i32, 0.01);
            if ((size_alpha - size_l) as f64) < (size_beta - size_r) as f64 + wish {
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
            ldatum: mk(&datum_l),
            rdatum: mk(&datum_r),
        })
    }
    fn same(&self, a: &Datum, b: &Datum) -> Result<bool> {
        Ok(ints(a)? == ints(b)?)
    }
    fn consistent(
        &self,
        key: &Datum,
        query: &Datum,
        strategy: u16,
        _subtype: Oid,
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let recheck = strategy == RT_SAME;
        let key = ints(key)?;
        if strategy == BOOLEAN_SEARCH_STRATEGY {
            return Ok((exec_sorted(&Query::read(query), &key, leaf), recheck));
        }
        let q = prepare(ints(query)?);
        let r = match strategy {
            RT_OVERLAP => inner_overlap(&key, &q),
            RT_SAME if leaf => key == q,
            RT_SAME | RT_CONTAINS | RT_OLD_CONTAINS => inner_contains(&key, &q),
            RT_CONTAINED_BY | RT_OLD_CONTAINED_BY => !leaf || inner_contains(&q, &key),
            _ => false,
        };
        Ok((r, recheck))
    }
}

// --- gist__intbig_ops (_intbig_gist.c) ---

pub const SIGLEN_DEFAULT: usize = 63 * 4;
const ALLISTRUE: i32 = 0x04;

pub struct IntBigGist {
    pub siglen: usize,
}

/// A decoded `GISTTYPE`.
struct Big {
    allistrue: bool,
    sign: Vec<u8>,
}

impl Big {
    fn read(d: &Datum, siglen: usize) -> Big {
        let b = d.as_bytes();
        let flag = i32::from_le_bytes(b[0..4].try_into().unwrap());
        if flag & ALLISTRUE != 0 {
            Big {
                allistrue: true,
                sign: vec![0; siglen],
            }
        } else {
            Big {
                allistrue: false,
                sign: b[4..4 + siglen].to_vec(),
            }
        }
    }
    fn alloc(allistrue: bool, sign: Vec<u8>) -> Big {
        Big { allistrue, sign }
    }
    fn datum(&self) -> Datum {
        let mut v = Vec::with_capacity(4 + self.sign.len());
        v.extend_from_slice(&(if self.allistrue { ALLISTRUE } else { 0 }).to_le_bytes());
        if !self.allistrue {
            v.extend_from_slice(&self.sign);
        }
        Datum::from_bytes(v)
    }
}

impl IntBigGist {
    fn hashval(&self, v: i32) -> usize {
        (v as u32 as usize) % (self.siglen * 8)
    }
    fn getbit(&self, sign: &[u8], i: usize) -> bool {
        sign[i / 8] >> (i % 8) & 1 != 0
    }
    fn sig_of(&self, v: &[i32]) -> Vec<u8> {
        let mut s = vec![0u8; self.siglen];
        for &x in v {
            let h = self.hashval(x);
            s[h / 8] |= 1 << (h % 8);
        }
        s
    }
    fn sizebitvec(&self, s: &[u8]) -> i32 {
        s.iter().map(|b| b.count_ones() as i32).sum()
    }
    fn hemdist(&self, a: &Big, b: &Big) -> i32 {
        let bits = (self.siglen * 8) as i32;
        match (a.allistrue, b.allistrue) {
            (true, true) => 0,
            (true, false) => bits - self.sizebitvec(&b.sign),
            (false, true) => bits - self.sizebitvec(&a.sign),
            _ => a
                .sign
                .iter()
                .zip(&b.sign)
                .map(|(x, y)| (x ^ y).count_ones() as i32)
                .sum(),
        }
    }
}

impl GistOpclass for IntBigGist {
    fn has_compress(&self) -> bool {
        true
    }
    fn compress(&self, v: &Datum, leaf: bool) -> Result<Datum> {
        if leaf {
            let a = ints(v)?;
            return Ok(Big::alloc(false, self.sig_of(&a)).datum());
        }
        let k = Big::read(v, self.siglen);
        if !k.allistrue && k.sign.iter().all(|&b| b == 0xff) {
            return Ok(Big::alloc(true, Vec::new()).datum());
        }
        Ok(v.clone())
    }
    fn union(&self, keys: &[&Datum]) -> Result<Datum> {
        let mut sign = vec![0u8; self.siglen];
        for k in keys {
            let add = Big::read(k, self.siglen);
            if add.allistrue {
                return Ok(Big::alloc(true, Vec::new()).datum());
            }
            for (x, y) in sign.iter_mut().zip(&add.sign) {
                *x |= y;
            }
        }
        Ok(Big::alloc(false, sign).datum())
    }
    fn penalty(&self, orig: &Datum, add: &Datum) -> Result<f32> {
        Ok(self.hemdist(&Big::read(orig, self.siglen), &Big::read(add, self.siglen)) as f32)
    }
    fn picksplit(&self, keys: &[Datum]) -> Result<Split> {
        let k: Vec<Big> = keys.iter().map(|d| Big::read(d, self.siglen)).collect();
        let mut maxoff = k.len() - 1;
        let (mut seed_1, mut seed_2) = (0usize, 0usize);
        let mut waste = -1;
        for i in 1..maxoff {
            for j in i + 1..=maxoff {
                let w = self.hemdist(&k[i - 1], &k[j - 1]);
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
        let dup = |b: &Big| Big {
            allistrue: b.allistrue,
            sign: b.sign.clone(),
        };
        let mut datum_l = dup(&k[seed_1 - 1]);
        let mut datum_r = dup(&k[seed_2 - 1]);
        maxoff += 1;
        let mut cost: Vec<(usize, i32)> = (1..=maxoff)
            .map(|j| {
                let a = self.hemdist(&datum_l, &k[j - 1]);
                let b = self.hemdist(&datum_r, &k[j - 1]);
                (j, (a - b).abs())
            })
            .collect();
        ext::old::util::pg_qsort(&mut cost, &mut |a, b| a.1.cmp(&b.1) as i32);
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
            let a = self.hemdist(&datum_l, kj);
            let b = self.hemdist(&datum_r, kj);
            let wish = wish_f(left.len() as i32, right.len() as i32, 0.00001);
            let (side, list) = if (a as f64) < b as f64 + wish {
                (&mut datum_l, &mut left)
            } else {
                (&mut datum_r, &mut right)
            };
            if side.allistrue || kj.allistrue {
                if !side.allistrue {
                    side.sign.fill(0xff);
                }
            } else {
                for (x, y) in side.sign.iter_mut().zip(&kj.sign) {
                    *x |= y;
                }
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
        let (a, b) = (Big::read(a, self.siglen), Big::read(b, self.siglen));
        Ok(match (a.allistrue, b.allistrue) {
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
        leaf: bool,
    ) -> Result<(bool, bool)> {
        let k = Big::read(key, self.siglen);
        if k.allistrue {
            return Ok((true, true));
        }
        if strategy == BOOLEAN_SEARCH_STRATEGY {
            let q = Query::read(query);
            let r = q.run(false, &|_, it| self.getbit(&k.sign, self.hashval(it.val)));
            return Ok((r, true));
        }
        let q = ints(query)?;
        let r = match strategy {
            RT_OVERLAP => q.iter().any(|&x| self.getbit(&k.sign, self.hashval(x))),
            RT_SAME if leaf => k.sign == self.sig_of(&q),
            RT_SAME | RT_CONTAINS | RT_OLD_CONTAINS => {
                q.iter().all(|&x| self.getbit(&k.sign, self.hashval(x)))
            }
            RT_CONTAINED_BY | RT_OLD_CONTAINED_BY => {
                !leaf || {
                    let dq = self.sig_of(&q);
                    k.sign.iter().zip(&dq).all(|(de, dq)| de & !dq == 0)
                }
            }
            _ => false,
        };
        Ok((r, true))
    }
}

// --- gin__int_ops (_int_gin.c) ---

pub struct IntGin;

fn key(v: i32) -> Option<Datum> {
    Some(Datum::from_i32(v))
}

impl GinOpclass for IntGin {
    fn extract_value(&self, v: &Datum) -> Result<Vec<Option<Datum>>> {
        // ginarrayextract
        Ok(elems(v).into_iter().map(|e| e.and_then(key)).collect())
    }
    fn extract_query(&self, q: &Datum, strategy: u16) -> Result<GinQuery> {
        let (entries, mode): (Vec<Option<Datum>>, i32) = if strategy == BOOLEAN_SEARCH_STRATEGY {
            let query = Query::read(q);
            if query.0.is_empty() {
                (Vec::new(), SEARCH_MODE_DEFAULT)
            } else {
                let mode = if query.required(query.0.len() as isize - 1) {
                    SEARCH_MODE_DEFAULT
                } else {
                    SEARCH_MODE_ALL
                };
                (
                    query
                        .0
                        .iter()
                        .filter(|it| it.ty as i32 == VAL)
                        .map(|it| key(it.val))
                        .collect(),
                    mode,
                )
            }
        } else {
            let v = ints(q)?;
            let n = v.len();
            let mode = match strategy {
                RT_OVERLAP => SEARCH_MODE_DEFAULT,
                RT_CONTAINED_BY | RT_OLD_CONTAINED_BY => SEARCH_MODE_INCLUDE_EMPTY,
                RT_SAME if n > 0 => SEARCH_MODE_DEFAULT,
                RT_SAME => SEARCH_MODE_INCLUDE_EMPTY,
                RT_CONTAINS | RT_OLD_CONTAINS if n > 0 => SEARCH_MODE_DEFAULT,
                RT_CONTAINS | RT_OLD_CONTAINS => SEARCH_MODE_ALL,
                s => {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "ginint4_queryextract: unknown strategy number: %d", s as i32
                    ));
                }
            };
            (v.into_iter().map(key).collect(), mode)
        };
        // the query's own tree is what consistent needs for `@@`
        let extra: Box<dyn std::any::Any + Send + Sync> = if strategy == BOOLEAN_SEARCH_STRATEGY {
            Box::new(
                Query::read(q)
                    .0
                    .iter()
                    .map(|it| (it.ty, it.left, it.val))
                    .collect::<Vec<_>>(),
            )
        } else {
            Box::new(())
        };
        Ok(GinQuery {
            partial: vec![false; entries.len()],
            entries,
            search_mode: mode,
            extra,
        })
    }
    fn consistent(&self, q: &GinQuery, strategy: u16, check: &[bool]) -> Result<bool> {
        Ok(match strategy {
            RT_OVERLAP | RT_CONTAINED_BY | RT_OLD_CONTAINED_BY => true,
            RT_SAME | RT_CONTAINS | RT_OLD_CONTAINS => check.iter().all(|&c| c),
            BOOLEAN_SEARCH_STRATEGY => {
                let items: Vec<Item> = q
                    .extra
                    .downcast_ref::<Vec<(i16, i16, i32)>>()
                    .map(|v| {
                        v.iter()
                            .map(|&(ty, left, val)| Item { ty, left, val })
                            .collect()
                    })
                    .unwrap_or_default();
                if items.is_empty() {
                    return Ok(false);
                }
                // gin_bool_consistent: check[] is per VAL item, in order
                let mut mapped = vec![false; items.len()];
                let mut j = 0;
                for (i, it) in items.iter().enumerate() {
                    if it.ty as i32 == VAL {
                        mapped[i] = check[j];
                        j += 1;
                    }
                }
                Query(items).run(true, &|i, _| mapped[i])
            }
            s => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "ginint4_consistent: unknown strategy number: %d", s as i32
                ));
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(s: &str) -> String {
        let q = bqarr_in(&[Datum::from_bytes(s.as_bytes().to_vec())]).unwrap();
        String::from_utf8(bqarr_out(&[q]).unwrap().as_bytes().to_vec()).unwrap()
    }

    #[test]
    fn query_roundtrip() {
        assert_eq!(rt("1&2"), "1 & 2");
        assert_eq!(rt("!(1|2)"), "!( 1 | 2 )");
        assert_eq!(rt("1|2&3"), "1 | 2 & 3");
        assert_eq!(rt("(1|2)&3"), "( 1 | 2 ) & 3");
        assert_eq!(rt("010"), "10");
    }

    #[test]
    fn arrays() {
        let a = mk(&[3, 1, 2, 1]);
        assert_eq!(ints(&a).unwrap(), vec![3, 1, 2, 1]);
        assert_eq!(elems(&mk(&[])), vec![]);
    }
}
