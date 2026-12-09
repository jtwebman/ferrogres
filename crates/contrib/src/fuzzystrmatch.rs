//! contrib/fuzzystrmatch/fuzzystrmatch.c (soundex, difference, metaphone,
//! levenshtein*) with the Levenshtein core of
//! src/backend/utils/adt/levenshtein.c. `dmetaphone` and `daitch_mokotoff`
//! live in their own files. The database encoding is UTF-8.

use ext::old::{Datum, Library, Registry, Result, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "fuzzystrmatch",
    register,
};

const SOUNDEX_LEN: usize = 4;
const SOUNDEX_TABLE: &[u8; 26] = b"01230120022455012623010202";
const MAX_METAPHONE_STRLEN: usize = 255;
const MAX_LEVENSHTEIN_STRLEN: usize = 255;

fn text(d: &str) -> Datum {
    Datum::from_bytes(d.as_bytes())
}

fn soundex_code(c: u8) -> u8 {
    let c = c.to_ascii_uppercase();
    if c.is_ascii_uppercase() {
        SOUNDEX_TABLE[(c - b'A') as usize]
    } else {
        c
    }
}

/// `_soundex`; an empty vec is the all-zeroes buffer.
fn soundex_of(s: &[u8]) -> Vec<u8> {
    // the C reads up to a NUL
    let s = &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())];
    let Some(start) = s.iter().position(|b| b.is_ascii_alphabetic()) else {
        return Vec::new();
    };
    let s = &s[start..];
    let mut out = vec![s[0].to_ascii_uppercase()];
    for i in 1..s.len() {
        if out.len() >= SOUNDEX_LEN {
            break;
        }
        if s[i].is_ascii_alphabetic() && soundex_code(s[i]) != soundex_code(s[i - 1]) {
            let c = soundex_code(s[i]);
            if c != b'0' {
                out.push(c);
            }
        }
    }
    out.resize(SOUNDEX_LEN, b'0');
    out
}

fn soundex(a: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_bytes(soundex_of(a[0].as_bytes())))
}

fn difference(a: &[Datum]) -> Result<Datum> {
    let pad = |mut v: Vec<u8>| {
        v.resize(SOUNDEX_LEN, 0);
        v
    };
    let (x, y) = (
        pad(soundex_of(a[0].as_bytes())),
        pad(soundex_of(a[1].as_bytes())),
    );
    Ok(Datum::from_i32(
        x.iter().zip(&y).filter(|(p, q)| p == q).count() as i32,
    ))
}

// ---- metaphone ----

const CODES: [u8; 26] = [
    1, 16, 4, 16, 9, 2, 4, 16, 9, 2, 0, 2, 2, 2, 1, 4, 0, 2, 4, 4, 1, 0, 0, 0, 8, 0,
];

fn getcode(c: u8) -> u8 {
    let c = c.to_ascii_uppercase();
    if c.is_ascii_uppercase() {
        CODES[(c - b'A') as usize]
    } else {
        0
    }
}
fn isvowel(c: u8) -> bool {
    getcode(c) & 1 != 0
}
fn affecth(c: u8) -> bool {
    getcode(c) & 4 != 0
}
fn makesoft(c: u8) -> bool {
    getcode(c) & 8 != 0
}
fn noghtof(c: u8) -> bool {
    getcode(c) & 16 != 0
}

/// `_metaphone`; letters past the end read as NUL like the C string.
fn metaphone_of(word: &[u8], max: usize) -> Vec<u8> {
    let w = &word[..word.iter().position(|&b| b == 0).unwrap_or(word.len())];
    let at = |i: usize| w.get(i).map_or(0, |c| c.to_ascii_uppercase());
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0usize;
    while !at(i).is_ascii_alphabetic() {
        if at(i) == 0 {
            return out;
        }
        i += 1;
    }
    let next = |i: usize| at(i + 1);
    match at(i) {
        b'A' => {
            if next(i) == b'E' {
                out.push(b'E');
                i += 2;
            } else {
                out.push(b'A');
                i += 1;
            }
        }
        b'G' | b'K' | b'P' => {
            if next(i) == b'N' {
                out.push(b'N');
                i += 2;
            }
        }
        b'W' => {
            if next(i) == b'H' || next(i) == b'R' {
                out.push(next(i));
                i += 2;
            } else if isvowel(next(i)) {
                out.push(b'W');
                i += 2;
            }
        }
        b'X' => {
            out.push(b'S');
            i += 1;
        }
        b'E' | b'I' | b'O' | b'U' => {
            out.push(at(i));
            i += 1;
        }
        _ => {}
    }

    // Look_Ahead_Letter(n): stops at the NUL
    let ahead = |i: usize, n: usize| {
        let mut k = 0;
        while at(i + k) != 0 && k < n {
            k += 1;
        }
        at(i + k)
    };
    let back = |i: usize, n: usize| if i >= n { at(i - n) } else { 0 };
    while at(i) != 0 && (max == 0 || out.len() < max) {
        let mut skip = 0;
        let cur = at(i);
        let prev = back(i, 1);
        let nx = next(i);
        let after = if nx != 0 { at(i + 2) } else { 0 };
        if !cur.is_ascii_alphabetic() || (cur == prev && cur != b'C') {
            i += 1;
            continue;
        }
        match cur {
            b'B' => {
                if prev != b'M' {
                    out.push(b'B');
                }
            }
            b'C' => {
                if makesoft(nx) {
                    if after == b'A' && nx == b'I' {
                        out.push(b'X');
                    } else if prev != b'S' {
                        out.push(b'S');
                    }
                } else if nx == b'H' {
                    if after == b'R' || prev == b'S' {
                        out.push(b'K');
                    } else {
                        out.push(b'X');
                    }
                    skip += 1;
                } else {
                    out.push(b'K');
                }
            }
            b'D' => {
                if nx == b'G' && makesoft(after) {
                    out.push(b'J');
                    skip += 1;
                } else {
                    out.push(b'T');
                }
            }
            b'G' => {
                if nx == b'H' {
                    if !(noghtof(back(i, 3)) || back(i, 4) == b'H') {
                        out.push(b'F');
                        skip += 1;
                    }
                } else if nx == b'N' {
                    if !after.is_ascii_alphabetic() || (after == b'E' && ahead(i, 3) == b'D') {
                        // dropped
                    } else {
                        out.push(b'K');
                    }
                } else if makesoft(nx) && prev != b'G' {
                    out.push(b'J');
                } else {
                    out.push(b'K');
                }
            }
            b'H' => {
                if isvowel(nx) && !affecth(prev) {
                    out.push(b'H');
                }
            }
            b'K' => {
                if prev != b'C' {
                    out.push(b'K');
                }
            }
            b'P' => out.push(if nx == b'H' { b'F' } else { b'P' }),
            b'Q' => out.push(b'K'),
            b'S' => {
                if nx == b'I' && (after == b'O' || after == b'A') {
                    out.push(b'X');
                } else if nx == b'H' {
                    out.push(b'X');
                    skip += 1;
                } else if nx == b'C' && ahead(i, 2) == b'H' && ahead(i, 3) == b'W' {
                    out.push(b'X');
                    skip += 2;
                } else {
                    out.push(b'S');
                }
            }
            b'T' => {
                if nx == b'I' && (after == b'O' || after == b'A') {
                    out.push(b'X');
                } else if nx == b'H' {
                    out.push(b'0');
                    skip += 1;
                } else {
                    out.push(b'T');
                }
            }
            b'V' => out.push(b'F'),
            b'W' => {
                if isvowel(nx) {
                    out.push(b'W');
                }
            }
            b'X' => {
                out.push(b'K');
                if max == 0 || out.len() < max {
                    out.push(b'S');
                }
            }
            b'Y' => {
                if isvowel(nx) {
                    out.push(b'Y');
                }
            }
            b'Z' => out.push(b'S'),
            b'F' | b'J' | b'L' | b'M' | b'N' | b'R' => out.push(cur),
            _ => {}
        }
        i += 1 + skip;
    }
    out
}

fn metaphone(a: &[Datum]) -> Result<Datum> {
    let s = a[0].as_bytes();
    let s = &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())];
    if s.is_empty() {
        return Ok(text(""));
    }
    if s.len() > MAX_METAPHONE_STRLEN {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "argument exceeds the maximum length of %d bytes", MAX_METAPHONE_STRLEN as i32
        ));
    }
    let req = a[1].as_i32();
    if req > MAX_METAPHONE_STRLEN as i32 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "output exceeds the maximum length of %d bytes", MAX_METAPHONE_STRLEN as i32
        ));
    }
    if req <= 0 {
        return Err(error!(
            sqlstate::ZERO_LENGTH_CHARACTER_STRING,
            "output cannot be empty string"
        ));
    }
    Ok(Datum::from_bytes(metaphone_of(s, req as usize)))
}

// ---- levenshtein ----

fn result(r: i64) -> Result<Datum> {
    i32::try_from(r).map(Datum::from_i32).map_err(|_| {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "levenshtein distance out of range"
        )
    })
}

/// The characters of a UTF-8 string as byte slices (`pg_mblen`).
fn chars(s: &[u8]) -> Vec<&[u8]> {
    let mut v = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let n = match s[i] {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        }
        .min(s.len() - i);
        v.push(&s[i..i + n]);
        i += n;
    }
    v
}

/// `varstr_levenshtein_less_equal` (`max_d < 0`: `varstr_levenshtein`).
fn levenshtein_core(
    source: &[u8],
    target: &[u8],
    ins_c: i32,
    del_c: i32,
    sub_c: i32,
    mut max_d: i32,
) -> Result<Datum> {
    let (xs, ys) = (chars(source), chars(target));
    let (m0, n0) = (xs.len(), ys.len());
    let (ins_c, del_c, mut sub_c) = (ins_c as i64, del_c as i64, sub_c as i64);
    if m0 == 0 {
        return result(n0 as i64 * ins_c);
    }
    if n0 == 0 {
        return result(m0 as i64 * del_c);
    }
    if m0 > MAX_LEVENSHTEIN_STRLEN || n0 > MAX_LEVENSHTEIN_STRLEN {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "levenshtein argument exceeds maximum length of %d characters",
            MAX_LEVENSHTEIN_STRLEN as i32
        ));
    }
    let (m, n) = (m0 as i64 + 1, n0 as i64 + 1);
    let mut start_column: i64 = 0;
    let mut stop_column: i64 = m;
    if max_d >= 0 {
        let net_inserts = n - m;
        let min_theo_d = if net_inserts < 0 {
            -net_inserts * del_c
        } else {
            net_inserts * ins_c
        };
        if min_theo_d > max_d as i64 {
            return result(max_d as i64 + 1);
        }
        if ins_c + del_c < sub_c {
            sub_c = ins_c + del_c;
        }
        let max_theo_d = min_theo_d + sub_c * (m0.min(n0) as i64);
        if max_d as i64 >= max_theo_d {
            max_d = -1;
        } else if ins_c + del_c > 0 {
            let slack_d = max_d as i64 - min_theo_d;
            let best_column = if net_inserts < 0 { -net_inserts } else { 0 };
            stop_column = (best_column + slack_d / (ins_c + del_c) + 1).min(m);
        }
    }
    let mut prev = vec![0i64; m as usize];
    let mut curr = vec![0i64; m as usize];
    for i in start_column..stop_column {
        prev[i as usize] = i * del_c;
    }
    let mut src_off = 0usize; // first source char still in play
    let max_d64 = max_d as i64;
    for j in 1..n {
        if max_d >= 0 && stop_column < m {
            prev[stop_column as usize] = max_d64 + 1;
            stop_column += 1;
        }
        let mut i;
        if start_column == 0 {
            curr[0] = j * ins_c;
            i = 1;
        } else {
            i = start_column;
        }
        let y = ys[(j - 1) as usize];
        let mut xi = src_off;
        while i < stop_column {
            let ins = prev[i as usize] + ins_c;
            let del = curr[(i - 1) as usize] + del_c;
            let sub = prev[(i - 1) as usize] + if xs[xi] == y { 0 } else { sub_c };
            curr[i as usize] = ins.min(del).min(sub);
            xi += 1;
            i += 1;
        }
        std::mem::swap(&mut prev, &mut curr);
        if max_d >= 0 {
            let zp = j - (n - m);
            let extra = |ni: i64| if ni > 0 { ni * ins_c } else { -ni * del_c };
            while stop_column > 0 {
                let ii = stop_column - 1;
                if prev[ii as usize] + extra(ii - zp) <= max_d64 {
                    break;
                }
                stop_column -= 1;
            }
            while start_column < stop_column {
                if prev[start_column as usize] + extra(start_column - zp) <= max_d64 {
                    break;
                }
                prev[start_column as usize] = max_d64 + 1;
                curr[start_column as usize] = max_d64 + 1;
                if start_column != 0 {
                    src_off += 1;
                }
                start_column += 1;
            }
            if start_column >= stop_column {
                return result(max_d64 + 1);
            }
        }
    }
    result(prev[(m - 1) as usize])
}

fn lev(a: &[Datum]) -> Result<Datum> {
    levenshtein_core(a[0].as_bytes(), a[1].as_bytes(), 1, 1, 1, -1)
}
fn lev_costs(a: &[Datum]) -> Result<Datum> {
    levenshtein_core(
        a[0].as_bytes(),
        a[1].as_bytes(),
        a[2].as_i32(),
        a[3].as_i32(),
        a[4].as_i32(),
        -1,
    )
}
fn lev_le(a: &[Datum]) -> Result<Datum> {
    levenshtein_core(a[0].as_bytes(), a[1].as_bytes(), 1, 1, 1, a[2].as_i32())
}
fn lev_le_costs(a: &[Datum]) -> Result<Datum> {
    levenshtein_core(
        a[0].as_bytes(),
        a[1].as_bytes(),
        a[2].as_i32(),
        a[3].as_i32(),
        a[4].as_i32(),
        a[5].as_i32(),
    )
}

fn register(r: &mut Registry) {
    r.old_strict(&[
        ("soundex", soundex),
        ("difference", difference),
        ("metaphone", metaphone),
        ("levenshtein", lev),
        ("levenshtein_with_costs", lev_costs),
        ("levenshtein_less_equal", lev_le),
        ("levenshtein_less_equal_with_costs", lev_le_costs),
        ("dmetaphone", crate::dmetaphone::dmetaphone),
        ("dmetaphone_alt", crate::dmetaphone::dmetaphone_alt),
    ]);
    r.old_with_cx(&[("daitch_mokotoff", crate::daitch_mokotoff::daitch_mokotoff)]);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Datum {
        text(s)
    }

    #[test]
    fn basics() {
        assert_eq!(soundex(&[t("Anne")]).unwrap().as_bytes(), b"A500");
        assert_eq!(soundex(&[t("")]).unwrap().as_bytes(), b"");
        assert_eq!(lev(&[t("GUMBO"), t("GAMBOL")]).unwrap().as_i32(), 2);
        assert_eq!(
            lev_le(&[t("extensive"), t("exhaustive"), Datum::from_i32(2)])
                .unwrap()
                .as_i32(),
            3
        );
        assert_eq!(
            metaphone(&[t("GUMBO"), Datum::from_i32(4)])
                .unwrap()
                .as_bytes(),
            b"KM"
        );
    }
}
