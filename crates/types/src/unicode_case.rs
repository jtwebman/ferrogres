//! Unicode case mapping and character properties for the builtin locales
//! (C.UTF-8 and PG_UNICODE_FAST). Matches src/common/unicode_case.c,
//! src/common/unicode_category.c and pg_locale_builtin.c; the tables are generated
//! into unicode_case_tables.rs by scripts/gen-unicode-tables.py.

use crate::unicode_case_tables::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Lower = 0,
    Title = 1,
    Upper = 2,
    Fold = 3,
}

// pg_unicode_category values used below
const LT: u8 = 3;
const MN: u8 = 6;
const ME: u8 = 7;
const MC: u8 = 8;
const ND: u8 = 9;
const ZS: u8 = 12;
const CC: u8 = 15;
const CS: u8 = 18;
const PC: u8 = 22;

fn range_search(t: &[(u32, u32)], c: u32) -> bool {
    t.binary_search_by(|&(lo, hi)| {
        if c > hi {
            std::cmp::Ordering::Less
        } else if c < lo {
            std::cmp::Ordering::Greater
        } else {
            std::cmp::Ordering::Equal
        }
    })
    .is_ok()
}

/// `unicode_category`.
pub fn category(c: u32) -> u8 {
    CATEGORIES
        .binary_search_by(|&(lo, hi, _)| {
            if c > hi {
                std::cmp::Ordering::Less
            } else if c < lo {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .map_or(0, |i| CATEGORIES[i].2)
}

fn is_cat(c: u32, cats: &[u8]) -> bool {
    cats.contains(&category(c))
}

pub fn prop_cased(c: u32) -> bool {
    category(c) == LT || range_search(LOWERCASE, c) || range_search(UPPERCASE, c)
}
pub fn prop_case_ignorable(c: u32) -> bool {
    range_search(CASE_IGNORABLE, c)
}
pub fn isalpha(c: u32) -> bool {
    range_search(ALPHABETIC, c)
}
pub fn isdigit(c: u32, posix: bool) -> bool {
    if posix {
        (0x30..=0x39).contains(&c)
    } else {
        category(c) == ND
    }
}
pub fn isalnum(c: u32, posix: bool) -> bool {
    isalpha(c) || isdigit(c, posix)
}
pub fn isword(c: u32) -> bool {
    is_cat(c, &[MN, ME, MC, ND, PC]) || isalpha(c) || range_search(JOIN_CONTROL, c)
}
pub fn isupper(c: u32) -> bool {
    range_search(UPPERCASE, c)
}
pub fn islower(c: u32) -> bool {
    range_search(LOWERCASE, c)
}
pub fn isblank(c: u32) -> bool {
    c == 9 || category(c) == ZS
}
pub fn iscntrl(c: u32) -> bool {
    category(c) == CC
}
pub fn isspace(c: u32) -> bool {
    range_search(WHITE_SPACE, c)
}
pub fn isgraph(c: u32) -> bool {
    !(is_cat(c, &[CC, CS, 0]) || isspace(c))
}
pub fn isprint(c: u32) -> bool {
    category(c) != CC && (isgraph(c) || isblank(c))
}
pub fn ispunct(c: u32, posix: bool) -> bool {
    let cat = category(c);
    let p = matches!(cat, 19..=23 | 28 | 29);
    if posix {
        !isalpha(c) && (p || matches!(cat, 24..=27))
    } else {
        p
    }
}
pub fn isxdigit(c: u32, posix: bool) -> bool {
    if posix {
        (0x30..=0x39).contains(&c) || (0x41..=0x46).contains(&c) || (0x61..=0x66).contains(&c)
    } else {
        category(c) == ND || range_search(HEX_DIGIT, c)
    }
}

fn entry(c: u32) -> Option<&'static (u32, u32, u32, u32, u32, u8)> {
    CASE_MAP
        .binary_search_by_key(&c, |e| e.0)
        .ok()
        .map(|i| &CASE_MAP[i])
}

fn simple(c: u32, kind: Kind) -> u32 {
    match entry(c) {
        None => c,
        Some(e) => [e.1, e.2, e.3, e.4][kind as usize],
    }
}

/// `unicode_lowercase_simple` and friends.
pub fn lower_simple(c: u32) -> u32 {
    simple(c, Kind::Lower)
}
pub fn upper_simple(c: u32) -> u32 {
    simple(c, Kind::Upper)
}

/// The next character of `s` at `i`: (code point, length), or `None` for invalid UTF8.
pub(crate) fn next(s: &[u8], i: usize) -> Option<(u32, usize)> {
    let b = *s.get(i)?;
    let n = match b {
        0..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return None,
    };
    let t = s.get(i..i + n)?;
    let mut c = if n == 1 {
        b as u32
    } else {
        (b as u32) & (0x7f >> n)
    };
    for &x in &t[1..] {
        c = c << 6 | (x as u32 & 0x3f);
    }
    Some((c, n))
}

pub(crate) fn push(out: &mut Vec<u8>, c: u32) {
    // unicode_to_utf8
    match c {
        0..=0x7f => out.push(c as u8),
        0x80..=0x7ff => out.extend([0xc0 | (c >> 6) as u8, 0x80 | (c & 0x3f) as u8]),
        0x800..=0xffff => out.extend([
            0xe0 | (c >> 12) as u8,
            0x80 | ((c >> 6) & 0x3f) as u8,
            0x80 | (c & 0x3f) as u8,
        ]),
        _ => out.extend([
            0xf0 | (c >> 18) as u8,
            0x80 | ((c >> 12) & 0x3f) as u8,
            0x80 | ((c >> 6) & 0x3f) as u8,
            0x80 | (c & 0x3f) as u8,
        ]),
    }
}

/// `check_final_sigma`: preceded by a Cased and not followed by one, ignoring
/// Case_Ignorable characters.
fn final_sigma(s: &[u8], off: usize, len: usize) -> bool {
    let mut preceded = false;
    let mut i = off;
    while i > 0 {
        i -= 1;
        if s[i] & 0xc0 == 0x80 {
            continue;
        }
        let Some((c, _)) = next(s, i) else {
            return false;
        };
        if !prop_case_ignorable(c) {
            preceded = prop_cased(c);
            break;
        }
    }
    let mut followed = false;
    let mut i = off + len;
    while i < s.len() {
        let Some((c, l)) = next(s, i) else {
            return false;
        };
        if !prop_case_ignorable(c) {
            followed = prop_cased(c);
            break;
        }
        i += l;
    }
    preceded && !followed
}

/// `convert_case`: `kind` for the whole string; for `Title`, `wb` yields the
/// word-start offsets (`initcap_wbnext`: starts of runs of alnum / non-alnum).
pub fn convert(s: &[u8], kind: Kind, full: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    // initcap_wbnext: a boundary wherever alnum-ness changes (and at 0)
    let boundaries: Vec<usize> = if kind == Kind::Title {
        let (mut v, mut i, mut prev) = (Vec::new(), 0, None);
        while let Some((c, l)) = next(s, i) {
            let a = isalnum(c, !full);
            if prev != Some(a) {
                v.push(i);
                prev = Some(a);
            }
            i += l;
        }
        v
    } else {
        Vec::new()
    };
    let mut bi = 0;
    let mut i = 0;
    while let Some((c, l)) = next(s, i) {
        let k = if kind == Kind::Title {
            if boundaries.get(bi) == Some(&i) {
                bi += 1;
                if full { Kind::Title } else { Kind::Upper }
            } else {
                Kind::Lower
            }
        } else {
            kind
        };
        match entry(c) {
            None => out.extend_from_slice(&s[i..i + l]),
            Some(e) => {
                let sp = e.5 as usize;
                let (cond, maps) = &SPECIAL_CASE[sp];
                if full && sp != 0 && (*cond == 0 || final_sigma(s, i, l)) {
                    for &u in maps[k as usize].iter().take_while(|&&u| u != 0) {
                        push(&mut out, u);
                    }
                } else {
                    push(&mut out, [e.1, e.2, e.3, e.4][k as usize]);
                }
            }
        }
        i += l;
    }
    out
}

#[test]
fn case_mapping() {
    let s = |x: &str, k, full| String::from_utf8(convert(x.as_bytes(), k, full)).unwrap();
    assert_eq!(s("ábc sßs", Kind::Upper, true), "ÁBC SSSS");
    assert_eq!(s("ábc sßs", Kind::Upper, false), "ÁBC SßS");
    assert_eq!(s("ΑΣ", Kind::Lower, true), "ας");
    assert_eq!(s("ΑΣ", Kind::Lower, false), "ασ");
    assert_eq!(s("ǆxxǅ ab", Kind::Title, true), "ǅxxǆ Ab");
    assert_eq!(s("ẞ ß", Kind::Fold, true), "ss ss");
}
