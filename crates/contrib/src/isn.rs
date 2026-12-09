//! contrib/isn/isn.c: the ISBN/ISMN/ISSN/UPC/EAN13 types. The datum is an
//! int8: the 13-digit EAN shifted left one bit, bit 0 set for "invalid
//! check digit on input". The input functions depend on the session's
//! `isn.weak` GUC, so they are `WithCx` functions.

use crate::isn_tables::{self as t, Index, Range};
use ext::old::{Cx, Datum, Library, Registry, Result, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "isn",
    register,
};

const MAXEAN13LEN: usize = 18;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum IsnType {
    Invalid,
    Any,
    Ean13,
    Isbn,
    Ismn,
    Issn,
    Upc,
}
use IsnType::*;

fn name(t: IsnType) -> &'static str {
    match t {
        Invalid | Any => "EAN13/UPC/ISxN",
        Ean13 => "EAN13",
        Isbn => "ISBN",
        Ismn => "ISMN",
        Issn => "ISSN",
        Upc => "UPC",
    }
}

/// A NUL-padded work buffer standing in for C's `char[]` (pointer
/// arithmetic is offsets into it).
struct Buf([u8; 48]);

impl Buf {
    fn new() -> Buf {
        Buf([0; 48])
    }
    fn at(&self, i: usize) -> u8 {
        self.0.get(i).copied().unwrap_or(0)
    }
    /// The C string at offset `i`.
    fn cstr(&self, i: usize) -> String {
        let s = &self.0[i..];
        let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        String::from_utf8_lossy(&s[..n]).into_owned()
    }
    fn strncmp_eq(&self, lit: &str, n: usize) -> bool {
        let l = lit.as_bytes();
        for i in 0..n {
            let (a, b) = (l.get(i).copied().unwrap_or(0), self.at(i));
            if a != b {
                return false;
            }
            if a == 0 {
                return true;
            }
        }
        true
    }
}

fn digit(c: u8) -> bool {
    c.is_ascii_digit()
}

fn sb(s: &str, i: usize) -> u8 {
    s.as_bytes().get(i).copied().unwrap_or(0)
}

/// `hyphenate`: returns the number of characters hyphenated.
fn hyphenate(buf: &mut Buf, bo: usize, bi: usize, table: Option<(Range, &Index)>) -> u32 {
    let Some((tab, index)) = table else {
        // just compress the string if no further hyphenation is required
        let (mut o, mut i, mut ret) = (bo, bi, 0);
        while buf.at(i) != 0 {
            buf.0[o] = buf.0[i];
            o += 1;
            i += 1;
            ret += 1;
        }
        buf.0[o] = 0;
        return ret + 1;
    };
    let mut search = (buf.at(bi) - b'0') as u32;
    let mut upper = index[search as usize][0];
    let mut lower = upper;
    upper = upper.wrapping_add(index[search as usize][1]);
    lower = lower.wrapping_sub(1);
    let mut step = upper.wrapping_sub(lower) / 2;
    if step == 0 {
        return 0;
    }
    search = lower.wrapping_add(step);
    let mut fd = bi;
    let (mut in1, mut in2) = (false, false);
    let (mut p1, mut p2) = (0usize, 0usize);
    loop {
        let (a1, a2) = tab[search as usize];
        let (c, x1, x2) = (buf.at(fd), sb(a1, p1), sb(a2, p2));
        if (in1 || c >= x1) && (in2 || c <= x2) {
            if c > x1 {
                in1 = true;
            }
            if c < x2 {
                in2 = true;
            }
            if in1 && in2 {
                break;
            }
            fd += 1;
            p1 += 1;
            p2 += 1;
            if !(sb(a1, p1) != 0 && sb(a2, p2) != 0 && buf.at(fd) != 0) {
                break;
            }
            if !digit(sb(a1, p1)) {
                p1 += 1;
                p2 += 1;
            }
        } else {
            if c < x1 && !in1 {
                upper = search;
            } else {
                lower = search;
            }
            step = upper.wrapping_sub(lower) / 2;
            search = lower.wrapping_add(step);
            fd = bi;
            in1 = false;
            in2 = false;
            p1 = 0;
            p2 = 0;
        }
        if step == 0 {
            break;
        }
    }
    if step != 0 {
        let (mut a1, mut a2) = (bo, bi);
        let mut ret = 0;
        let ean_p = tab[search as usize].0.as_bytes();
        let mut k = 0;
        while k < ean_p.len() && buf.at(a2) != 0 {
            let c = ean_p[k];
            k += 1;
            if c != b'-' {
                buf.0[a1] = buf.0[a2];
                a1 += 1;
                a2 += 1;
            } else {
                buf.0[a1] = b'-';
                a1 += 1;
            }
            ret += 1;
        }
        buf.0[a1] = b'-';
        a1 += 1;
        buf.0[a1] = buf.at(a2);
        return ret + 1;
    }
    0
}

fn dehyphenate(buf: &mut Buf, bo: usize, bi: usize) {
    let (mut o, mut i) = (bo, bi);
    while buf.at(i) != 0 {
        if digit(buf.at(i)) {
            buf.0[o] = buf.0[i];
            o += 1;
        }
        i += 1;
    }
    buf.0[o] = 0;
}

fn weight_checkdig(isn: &[u8], mut size: u32) -> u32 {
    let mut weight = 0;
    for &c in isn {
        if c == 0 || size <= 1 {
            break;
        }
        if digit(c) {
            weight += size * (c - b'0') as u32;
            size -= 1;
        }
    }
    weight %= 11;
    if weight != 0 {
        weight = 11 - weight;
    }
    weight
}

fn checkdig(num: &[u8], mut size: u32) -> u32 {
    let (mut check, mut check3, mut pos) = (0u32, 0u32, 0u32);
    let mut start = 0;
    if num.first() == Some(&b'M') {
        check3 = 3;
        pos = 1;
        start = 0;
    }
    for &c in &num[start..] {
        if c == 0 || size <= 1 {
            break;
        }
        if digit(c) {
            if pos % 2 == 1 {
                check3 += (c - b'0') as u32;
            } else {
                check += (c - b'0') as u32;
            }
            pos += 1;
            size -= 1;
        }
    }
    check = (check + 3 * check3) % 10;
    if check != 0 {
        check = 10 - check;
    }
    check
}

fn too_big(ean: u64, ty: IsnType) -> errors::PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "value \"%lu\" is out of range for %s type",
        ean,
        name(ty)
    )
}

/// `ean2isn`: check that `ean` can be a number of type `accept`.
fn ean2isn(ean: u64, accept: IsnType) -> Result<u64> {
    let ret = ean;
    let ean = ean >> 1;
    if ean > 9_999_999_999_999 {
        return Err(too_big(ean, Invalid));
    }
    let buf = format!("{ean:013}");
    let ty = if buf.starts_with("978") {
        Isbn
    } else if buf.starts_with("977") {
        Issn
    } else if buf.starts_with("9790") {
        Ismn
    } else if buf.starts_with("979") {
        Isbn
    } else if buf.starts_with('0') {
        Upc
    } else {
        Ean13
    };
    if accept != Any && accept != Ean13 && accept != ty {
        return Err(if ty != Ean13 {
            error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "cannot cast EAN13(%s) to %s for number: \"%s\"",
                name(ty),
                name(accept),
                buf.as_str()
            )
        } else {
            error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "cannot cast %s to %s for number: \"%s\"",
                name(ty),
                name(accept),
                buf.as_str()
            )
        });
    }
    Ok(ret)
}

fn ean2isbn(b: &mut Buf) {
    if b.strncmp_eq("978-", 4) {
        hyphenate(b, 0, 4, None);
        let check = weight_checkdig(&b.0, 10);
        let mut a = b.cstr(0).len();
        loop {
            a -= 1;
            if digit(b.0[a]) {
                break;
            }
        }
        b.0[a] = if check == 10 {
            b'X'
        } else {
            check as u8 + b'0'
        };
    }
}

fn ean2ismn(b: &mut Buf) {
    hyphenate(b, 0, 4, None);
    b.0[0] = b'M';
}

fn ean2issn(b: &mut Buf) {
    hyphenate(b, 0, 4, None);
    let check = weight_checkdig(&b.0, 8);
    b.0[8] = if check == 10 {
        b'X'
    } else {
        check as u8 + b'0'
    };
    b.0[9] = 0;
}

fn ean2upc(b: &mut Buf) {
    dehyphenate(b, 0, 1);
    b.0[12] = 0;
}

fn str2ean(num: &[u8]) -> u64 {
    let mut ean = 0u64;
    for &c in num {
        if c == 0 {
            break;
        }
        if digit(c) {
            ean = 10 * ean + (c - b'0') as u64;
        }
    }
    ean << 1
}

/// `ean2string`: the (hyphenated) text of `ean`.
fn ean2string(ean: u64, short: bool) -> Result<String> {
    let mut r = Buf::new();
    let valid = if ean & 1 != 0 { b'!' } else { 0 };
    let mut ean = ean >> 1;
    if ean > 9_999_999_999_999 {
        return Err(too_big(ean, Invalid));
    }
    let mut search = 0u32;
    let mut aux = MAXEAN13LEN;
    r.0[aux] = 0;
    aux -= 1;
    r.0[aux] = valid;
    loop {
        let d = (ean % 10) as u8;
        ean /= 10;
        aux -= 1;
        r.0[aux] = d + b'0';
        if search == 0 {
            aux -= 1;
            r.0[aux] = b'-';
        }
        let more = ean != 0 && search < 13;
        search += 1;
        if !more {
            break;
        }
    }
    while {
        let c = search < 13;
        search += 1;
        c
    } {
        aux -= 1;
        r.0[aux] = b'0';
    }
    // "???DDDDDDDDDDDD-D"
    let mut ty = Invalid;
    let mut tab: Option<(Range, &Index)> = None;
    let search = hyphenate(&mut r, 0, 3, Some((t::EAN13_RANGE, &t::EAN13_INDEX)));
    let okay = if search == 0 {
        hyphenate(&mut r, 0, 3, None);
        true
    } else {
        let s = search as usize;
        if r.strncmp_eq("978-", s) {
            ty = Isbn;
            tab = Some((t::ISBN_RANGE, &t::ISBN_INDEX));
        } else if r.strncmp_eq("977-", s) {
            ty = Issn;
            tab = Some((t::ISSN_RANGE, &t::ISSN_INDEX));
        } else if r.strncmp_eq("979-0", s + 1) {
            ty = Ismn;
            tab = Some((t::ISMN_RANGE, &t::ISMN_INDEX));
        } else if r.strncmp_eq("979-", s) {
            ty = Isbn;
            tab = Some((t::ISBN_RANGE_NEW, &t::ISBN_INDEX_NEW));
        } else if r.at(0) == b'0' {
            ty = Upc;
            tab = Some((t::UPC_RANGE, &t::UPC_INDEX));
        } else {
            ty = Ean13;
        }
        let digval = s;
        if hyphenate(&mut r, digval, digval + 2, tab) == 0 {
            hyphenate(&mut r, digval, digval + 2, None);
        }
        true
    };
    let _ = okay;
    if short {
        match ty {
            Isbn => ean2isbn(&mut r),
            Ismn => ean2ismn(&mut r),
            Issn => ean2issn(&mut r),
            Upc => ean2upc(&mut r),
            _ => {}
        }
    }
    Ok(r.cstr(0))
}

/// `string2ean`: parse `str` as a number of type `accept`; `weak` is the
/// `isn.weak` GUC.
pub fn string2ean(s: &str, accept: IsnType, weak: bool) -> Result<u64> {
    let inp = s.as_bytes();
    let at = |i: usize| inp.get(i).copied().unwrap_or(0);
    let mut buf = [b' '; 17];
    buf[16] = 0;
    let mut a1 = 3usize;
    let mut a2 = 0usize;
    let mut ty = Invalid;
    let check;
    let mut rcheck: Option<u32> = None;
    let mut length = 0u32;
    let (mut magic, mut valid) = (false, true);
    let invalid_syntax = || {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for %s number: \"%s\"",
            name(accept),
            s
        )
    };
    let wrong = |ty: IsnType| {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "cannot cast %s to %s for number: \"%s\"",
            name(ty),
            name(accept),
            s
        )
    };
    while at(a2) != 0 && length <= 13 {
        let c = at(a2);
        let last = at(a2 + 1) == b'!' || at(a2 + 1) == 0;
        let mut dg = digit(c);
        if c == b'?' && last {
            magic = true;
            dg = true;
        }
        let x = c == b'X' || c == b'x';
        if length == 0 && (c == b'M' || c == b'm') {
            if ty != Invalid {
                return Err(invalid_syntax());
            }
            ty = Ismn;
            buf[a1] = b'M';
            a1 += 1;
            length += 1;
        } else if length == 7 && (dg || x) && last {
            if ty != Invalid {
                return Err(invalid_syntax());
            }
            ty = Issn;
            buf[a1] = c.to_ascii_uppercase();
            a1 += 1;
            length += 1;
        } else if length == 9 && (dg || x) && last {
            if ty != Invalid && ty != Ismn {
                return Err(invalid_syntax());
            }
            if ty == Invalid {
                ty = Isbn;
            }
            buf[a1] = c.to_ascii_uppercase();
            a1 += 1;
            length += 1;
        } else if length == 11 && dg && last {
            if ty != Invalid {
                return Err(invalid_syntax());
            }
            ty = Upc;
            buf[a1] = c;
            a1 += 1;
            length += 1;
        } else if c == b'-' || c == b' ' {
        } else if c == b'!' && at(a2 + 1) == 0 {
            if !magic {
                valid = false;
            }
            magic = true;
        } else if !dg {
            return Err(invalid_syntax());
        } else {
            buf[a1] = c;
            a1 += 1;
            length += 1;
            if length > 13 {
                return Err(error!(
                    sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                    "value \"%s\" is out of range for %s type",
                    s,
                    name(accept)
                ));
            }
        }
        a2 += 1;
    }
    buf[a1] = 0;
    let d = |c: u8| (c as u32).wrapping_sub(b'0' as u32);
    match length {
        13 => {
            if ty != Invalid {
                return Err(invalid_syntax());
            }
            ty = Ean13;
            check = d(buf[15]);
        }
        12 => {
            if ty != Upc {
                return Err(invalid_syntax());
            }
            check = d(buf[14]);
        }
        10 => {
            if ty != Isbn && ty != Ismn {
                return Err(invalid_syntax());
            }
            check = if buf[12] == b'X' { 10 } else { d(buf[12]) };
        }
        8 => {
            if ty != Invalid && ty != Issn {
                return Err(invalid_syntax());
            }
            ty = Issn;
            check = if buf[10] == b'X' { 10 } else { d(buf[10]) };
        }
        _ => return Err(invalid_syntax()),
    }
    if ty == Invalid {
        return Err(invalid_syntax());
    }
    if accept == Ean13 && ty != accept {
        return Err(wrong(ty));
    }
    if accept != Any && ty != Ean13 && ty != accept {
        return Err(wrong(ty));
    }
    let chk = |valid: bool, rcheck: &mut Option<u32>, f: u32| {
        if valid {
            *rcheck = Some(f);
        }
        valid && (f == check || magic)
    };
    match ty {
        Ean13 => {
            valid = chk(valid, &mut rcheck, checkdig(&buf[3..], 13));
            if buf[3] == b'0' {
                ty = Upc;
            } else if buf[3..].starts_with(b"977") {
                ty = Issn;
            } else if buf[3..].starts_with(b"978") {
                ty = Isbn;
            } else if buf[3..].starts_with(b"9790") {
                ty = Ismn;
            } else if buf[3..].starts_with(b"979") {
                ty = Isbn;
            }
            if accept != Ean13 && accept != Any && ty != accept {
                return Err(wrong(ty));
            }
        }
        Ismn => {
            buf[..4].copy_from_slice(b"9790");
            valid = chk(valid, &mut rcheck, checkdig(&buf, 13));
        }
        Isbn => {
            buf[..3].copy_from_slice(b"978");
            valid = chk(valid, &mut rcheck, weight_checkdig(&buf[3..], 10));
        }
        Issn => {
            buf[10..12].copy_from_slice(b"00");
            buf[..3].copy_from_slice(b"977");
            valid = chk(valid, &mut rcheck, weight_checkdig(&buf[3..], 8));
        }
        Upc => {
            buf[2] = b'0';
            valid = chk(valid, &mut rcheck, checkdig(&buf[2..], 13));
        }
        _ => {}
    }
    // fix the check digit
    let mut s1 = 0;
    while buf[s1] != 0 && buf[s1] <= b' ' {
        s1 += 1;
    }
    buf[s1 + 12] = checkdig(&buf[s1..], 13) as u8 + b'0';
    buf[s1 + 13] = 0;
    if !valid && !magic {
        if weak {
            return Ok(str2ean(&buf[s1..]) | 1);
        }
        return Err(match rcheck {
            None => error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "invalid %s number: \"%s\"",
                name(accept),
                s
            ),
            Some(r) => error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "invalid check digit for %s number: \"%s\", should be %c",
                name(accept),
                s,
                if r == 10 {
                    'X'
                } else {
                    (r as u8 + b'0') as char
                }
            ),
        });
    }
    Ok(str2ean(&buf[s1..]) | u64::from(!valid))
}

fn val(a: &[Datum]) -> u64 {
    a[0].as_i64() as u64
}

fn ret(v: Result<u64>) -> Result<Datum> {
    v.map(|v| Datum::from_i64(v as i64))
}

const GUC: &str = "isn.weak";

/// `weak_input_status`: the `isn.weak` placeholder GUC (unset: off).
fn weak(cx: &dyn Cx) -> Result<bool> {
    Ok(cx.guc(GUC)?.is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "on" | "true" | "yes" | "1" | "t" | "y"
        )
    }))
}

fn input(cx: &dyn Cx, a: &[Option<Datum>], ty: IsnType) -> Result<Option<Datum>> {
    let Some(d) = &a[0] else { return Ok(None) };
    let s = ext::old::verify_utf8(d.as_bytes())?;
    let v = string2ean(s, ty, weak(cx)?)?;
    Ok(Some(Datum::from_i64(v as i64)))
}

fn register(r: &mut Registry) {
    r.old_strict(&[
        ("isn_out", |a| {
            Ok(Datum::from_bytes(ean2string(val(a), true)?.into_bytes()))
        }),
        ("ean13_out", |a| {
            Ok(Datum::from_bytes(ean2string(val(a), false)?.into_bytes()))
        }),
        ("isbn_cast_from_ean13", |a| ret(ean2isn(val(a), Isbn))),
        ("ismn_cast_from_ean13", |a| ret(ean2isn(val(a), Ismn))),
        ("issn_cast_from_ean13", |a| ret(ean2isn(val(a), Issn))),
        ("upc_cast_from_ean13", |a| ret(ean2isn(val(a), Upc))),
        ("is_valid", |a| Ok(Datum::from_bool(val(a) & 1 == 0))),
        ("make_valid", |a| Ok(Datum::from_i64((val(a) & !1) as i64))),
    ]);
    r.old_with_cx(&[
        ("ean13_in", |cx, a| input(cx, a, Ean13)),
        ("isbn_in", |cx, a| input(cx, a, Isbn)),
        ("ismn_in", |cx, a| input(cx, a, Ismn)),
        ("issn_in", |cx, a| input(cx, a, Issn)),
        ("upc_in", |cx, a| input(cx, a, Upc)),
        ("accept_weak_input", |cx, a| {
            let Some(v) = &a[0] else { return Ok(None) };
            cx.set_guc(GUC, if v.as_bool() { "on" } else { "off" })?;
            Ok(Some(Datum::from_bool(weak(cx)?)))
        }),
        ("weak_input_status", |cx, _| {
            Ok(Some(Datum::from_bool(weak(cx)?)))
        }),
    ]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rt(s: &str, t: IsnType, short: bool) -> String {
        ean2string(string2ean(s, t, false).unwrap(), short).unwrap()
    }

    #[test]
    fn roundtrip() {
        assert_eq!(rt("978-0-393-04002-9", Isbn, true), "0-393-04002-X");
        assert_eq!(rt("978-0-393-04002-9", Isbn, false), "978-0-393-04002-9");
        assert_eq!(rt("9780393040029", Ean13, false), "978-0-393-04002-9");
        assert!(string2ean("978-0-393-04002-8", Isbn, false).is_err());
        assert_eq!(rt("1-84356-028-?", Isbn, true), "1-84356-028-3");
    }
}
