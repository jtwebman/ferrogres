//! Unicode normalization and categorization: normalize(), is_normalized(),
//! unicode_assigned(), unicode_version(). Matches src/common/unicode_norm.c and
//! varlena.c (unicode_normalize_func, unicode_is_normalized); the tables are
//! generated into unicode_tables.rs by scripts/gen-unicode-tables.py.

use crate::Result;
use crate::unicode_tables::*;
use errors::{error, sqlstate};

const SBASE: u32 = 0xAC00;
const LBASE: u32 = 0x1100;
const VBASE: u32 = 0x1161;
const TBASE: u32 = 0x11A7;
const LCOUNT: u32 = 19;
const VCOUNT: u32 = 21;
const TCOUNT: u32 = 28;
const NCOUNT: u32 = VCOUNT * TCOUNT;
const SCOUNT: u32 = LCOUNT * NCOUNT;

const DECOMP_NO_COMPOSE: u8 = 0x80;
const DECOMP_INLINE: u8 = 0x40;
const DECOMP_COMPAT: u8 = 0x20;

#[derive(Clone, Copy, PartialEq)]
enum Form {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

fn entry(code: u32) -> Option<&'static (u32, u8, u8, u16)> {
    DECOMP_MAIN
        .binary_search_by_key(&code, |e| e.0)
        .ok()
        .map(|i| &DECOMP_MAIN[i])
}

fn canonical_class(code: u32) -> u8 {
    entry(code).map_or(0, |e| e.1)
}

/// The decomposition of `e` (not for Hangul syllables).
fn decomposition(e: &(u32, u8, u8, u16)) -> Vec<u32> {
    if e.2 & DECOMP_INLINE != 0 {
        return vec![e.3 as u32];
    }
    let (n, i) = ((e.2 & 0x1F) as usize, e.3 as usize);
    DECOMP_CODEPOINTS[i..i + n].to_vec()
}

fn decompose_code(code: u32, compat: bool, out: &mut Vec<u32>) {
    if (SBASE..SBASE + SCOUNT).contains(&code) {
        let s = code - SBASE;
        out.push(LBASE + s / NCOUNT);
        out.push(VBASE + (s % NCOUNT) / TCOUNT);
        if !s.is_multiple_of(TCOUNT) {
            out.push(TBASE + s % TCOUNT);
        }
        return;
    }
    match entry(code) {
        Some(e) if e.2 & 0x1F != 0 && (compat || e.2 & DECOMP_COMPAT == 0) => {
            for c in decomposition(e) {
                decompose_code(c, compat, out);
            }
        }
        _ => out.push(code),
    }
}

fn recompose_code(start: u32, code: u32) -> Option<u32> {
    if (LBASE..LBASE + LCOUNT).contains(&start) && (VBASE..VBASE + VCOUNT).contains(&code) {
        return Some(SBASE + ((start - LBASE) * VCOUNT + (code - VBASE)) * TCOUNT);
    }
    if (SBASE..SBASE + SCOUNT).contains(&start)
        && (start - SBASE).is_multiple_of(TCOUNT)
        && code > TBASE
        && code < TBASE + TCOUNT
    {
        return Some(start + (code - TBASE));
    }
    // ponytail: linear scan like the frontend build of unicode_norm.c; a
    // (start, code) index would make NFC of long non-Latin text faster.
    DECOMP_MAIN.iter().find_map(|e| {
        if e.2 & 0x1F != 2 || e.2 & (DECOMP_NO_COMPOSE | DECOMP_COMPAT) != 0 {
            return None;
        }
        let i = e.3 as usize;
        (DECOMP_CODEPOINTS[i] == start && DECOMP_CODEPOINTS[i + 1] == code).then_some(e.0)
    })
}

/// `unicode_normalize`
fn normalize_chars(form: Form, input: &[u32]) -> Vec<u32> {
    let compat = matches!(form, Form::Nfkc | Form::Nfkd);
    let recompose = matches!(form, Form::Nfc | Form::Nfkc);
    let mut d = Vec::with_capacity(input.len());
    for &c in input {
        decompose_code(c, compat, &mut d);
    }
    if d.is_empty() {
        return d;
    }
    // canonical ordering
    let mut count = 1;
    while count < d.len() {
        let (pc, nc) = (canonical_class(d[count - 1]), canonical_class(d[count]));
        if pc != 0 && nc != 0 && pc > nc {
            d.swap(count - 1, count);
            if count > 1 {
                count -= 2;
            }
        }
        count += 1;
    }
    if !recompose {
        return d;
    }
    let mut r = vec![d[0]];
    let mut starter_pos = 0;
    let mut starter = d[0];
    let mut last_class: i32 = -1;
    for &ch in &d[1..] {
        let class = canonical_class(ch) as i32;
        let composite = if last_class < class {
            recompose_code(starter, ch)
        } else {
            None
        };
        if let Some(c) = composite {
            r[starter_pos] = c;
            starter = c;
        } else if class == 0 {
            starter_pos = r.len();
            starter = ch;
            last_class = -1;
            r.push(ch);
        } else {
            last_class = class;
            r.push(ch);
        }
    }
    r
}

/// `unicode_is_normalized_quickcheck`: Some(true) yes, Some(false) no, None maybe.
fn quickcheck(form: Form, input: &[u32]) -> Option<bool> {
    let table = match form {
        Form::Nfc => NFC_QC,
        Form::Nfkc => NFKC_QC,
        _ => return None,
    };
    let mut last = 0;
    let mut result = Some(true);
    for &ch in input {
        let class = canonical_class(ch);
        if last > class && class != 0 {
            return Some(false);
        }
        if let Ok(i) = table.binary_search_by_key(&ch, |e| e.0) {
            if table[i].1 == 0 {
                return Some(false);
            }
            result = None;
        }
        last = class;
    }
    result
}

/// `unicode_norm_form_from_string`
fn form_from_string(f: &[u8]) -> Result<Form> {
    let f = String::from_utf8_lossy(f);
    Ok(match f.to_ascii_uppercase().as_str() {
        "NFC" => Form::Nfc,
        "NFD" => Form::Nfd,
        "NFKC" => Form::Nfkc,
        "NFKD" => Form::Nfkd,
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid normalization form: %s",
                f.as_ref()
            ));
        }
    })
}

fn to_chars(s: &[u8]) -> Result<Vec<u32>> {
    Ok(crate::verify_utf8(s)?.chars().map(|c| c as u32).collect())
}

/// `unicode_normalize_func`: normalize(text, form)
pub fn unicode_normalize(s: &[u8], form: &[u8]) -> Result<Vec<u8>> {
    let form = form_from_string(form)?;
    let out = normalize_chars(form, &to_chars(s)?);
    Ok(out
        .into_iter()
        .filter_map(char::from_u32)
        .collect::<String>()
        .into_bytes())
}

/// `unicode_is_normalized`: is_normalized(text, form)
pub fn unicode_is_normalized(s: &[u8], form: &[u8]) -> Result<bool> {
    let form = form_from_string(form)?;
    let chars = to_chars(s)?;
    if let Some(r) = quickcheck(form, &chars) {
        return Ok(r);
    }
    Ok(normalize_chars(form, &chars) == chars)
}

/// `unicode_assigned`
pub fn unicode_assigned(s: &[u8]) -> Result<bool> {
    Ok(to_chars(s)?.iter().all(|&c| {
        ASSIGNED
            .binary_search_by(|&(a, b)| {
                if c < a {
                    std::cmp::Ordering::Greater
                } else if c > b {
                    std::cmp::Ordering::Less
                } else {
                    std::cmp::Ordering::Equal
                }
            })
            .is_ok()
    }))
}

pub fn unicode_version() -> &'static str {
    UNICODE_VERSION
}
