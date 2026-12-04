//! Character set conversion between UTF8 and the other encodings, and
//! verification of multibyte strings. Matches src/backend/utils/mb/mbutils.c,
//! conv.c and src/common/wchar.c; the maps are generated into mb/*.bin
//! by scripts/gen-unicode-tables.py from upstream's Unicode/*.map.
//!
//! Encodings are named as `pg_encoding_to_char` does ("EUC_KR", "LATIN1").
//! Format of an mb/<ENC>.bin: three big-endian u32 counts (n, nadd, ndel), n
//! (local code, UTF8 bytes) pairs sorted by local code, nadd (UTF8, local)
//! pairs and ndel UTF8 codes; the UTF8 to local map is the inverse of the
//! first part with those differences applied. Codes are the char's bytes as
//! a big-endian integer.
// ponytail: no combined-character maps (EUC_JIS_2004, SHIFT_JIS_2004 pairs
// like U+304B+309A) and no direct conversions between two non-UTF8
// encodings: those go through UTF8.

use crate::Result;
use errors::{error, sqlstate};
use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, OnceLock};

struct Map {
    fwd: Vec<(u32, u32)>,
    rev: Vec<(u32, u32)>,
}

fn load(blob: &[u8]) -> Map {
    let u = |i: usize| u32::from_be_bytes(blob[i * 4..i * 4 + 4].try_into().unwrap());
    let (n, nadd, ndel) = (u(0) as usize, u(1) as usize, u(2) as usize);
    let fwd: Vec<(u32, u32)> = (0..n).map(|i| (u(3 + 2 * i), u(4 + 2 * i))).collect();
    let mut inv = BTreeMap::new();
    for &(x, c) in &fwd {
        inv.insert(c, x);
    }
    let base = 3 + 2 * n;
    for i in 0..nadd {
        inv.insert(u(base + 2 * i), u(base + 2 * i + 1));
    }
    for i in 0..ndel {
        inv.remove(&u(base + 2 * nadd + i));
    }
    Map {
        fwd,
        rev: inv.into_iter().collect(),
    }
}

static MAPS: LazyLock<HashMap<&'static str, OnceLock<Map>>> = LazyLock::new(|| {
    crate::mb_tables::NAMES
        .iter()
        .map(|n| (*n, OnceLock::new()))
        .collect()
});

fn map(enc: &str) -> Option<&'static Map> {
    let cell = MAPS.get(enc)?;
    Some(cell.get_or_init(|| load(crate::mb_tables::table(enc).unwrap())))
}

fn lookup(t: &[(u32, u32)], k: u32) -> Option<u32> {
    t.binary_search_by_key(&k, |e| e.0).ok().map(|i| t[i].1)
}

/// Whether `enc` is converted by this module (or is UTF8/SQL_ASCII/LATIN1).
pub fn supported(enc: &str) -> bool {
    matches!(enc, "UTF8" | "SQL_ASCII" | "LATIN1") || map(enc).is_some()
}

/// `pg_encoding_mblen` for a non-UTF8 encoding.
fn mblen(enc: &str, s: &[u8]) -> usize {
    let c = s[0];
    let hi = c >= 0x80;
    match enc {
        "EUC_JP" | "EUC_KR" | "EUC_JIS_2004" | "JOHAB" => match c {
            0x8e => 2,
            0x8f => 3,
            _ if hi => 2,
            _ => 1,
        },
        "EUC_CN" => match c {
            0x8e | 0x8f => 3,
            _ if hi => 2,
            _ => 1,
        },
        "EUC_TW" => match c {
            0x8e => 4,
            0x8f => 3,
            _ if hi => 2,
            _ => 1,
        },
        "SJIS" | "SHIFT_JIS_2004" => {
            if (0xa1..=0xdf).contains(&c) || !hi {
                1
            } else {
                2
            }
        }
        "BIG5" | "GBK" | "UHC" => {
            if hi {
                2
            } else {
                1
            }
        }
        "GB18030" => {
            if !hi {
                1
            } else if s.get(1).is_some_and(|b| (0x30..=0x39).contains(b)) {
                4
            } else {
                2
            }
        }
        _ => 1,
    }
}

/// `pg_*_verifychar`: the length of the valid character at the start of `s`.
fn verify_char(enc: &str, s: &[u8]) -> Option<usize> {
    let len = s.len();
    let range = |b: u8| (0xa1..=0xfe).contains(&b);
    match enc {
        "EUC_JP" | "EUC_JIS_2004" => match s[0] {
            0x8e => (len >= 2 && (0xa1..=0xdf).contains(&s[1])).then_some(2),
            0x8f => (len >= 3 && range(s[1]) && range(s[2])).then_some(3),
            c if c >= 0x80 => (len >= 2 && range(c) && range(s[1])).then_some(2),
            _ => Some(1),
        },
        "EUC_KR" | "EUC_CN" => {
            if s[0] >= 0x80 {
                (len >= 2 && range(s[0]) && range(s[1])).then_some(2)
            } else {
                Some(1)
            }
        }
        "EUC_TW" => match s[0] {
            0x8e => (len >= 4 && (0xa1..=0xa7).contains(&s[1]) && range(s[2]) && range(s[3]))
                .then_some(4),
            0x8f => None,
            c if c >= 0x80 => (len >= 2 && range(s[1])).then_some(2),
            _ => Some(1),
        },
        "JOHAB" => {
            let l = mblen(enc, s);
            if len < l {
                return None;
            }
            (s[0] < 0x80 || s[1..l].iter().all(|&b| range(b))).then_some(l)
        }
        "SJIS" | "SHIFT_JIS_2004" => {
            let l = mblen(enc, s);
            if len < l {
                return None;
            }
            if l == 1 {
                return Some(1);
            }
            let head = (0x81..=0x9f).contains(&s[0]) || (0xe0..=0xfc).contains(&s[0]);
            let tail = (0x40..=0x7e).contains(&s[1]) || (0x80..=0xfc).contains(&s[1]);
            (head && tail).then_some(2)
        }
        "BIG5" | "GBK" | "UHC" => {
            let l = mblen(enc, s);
            if len < l || (l == 2 && s[0] == 0x8d && s[1] == 0x20) {
                return None;
            }
            (s[1..l].iter().all(|&b| b != 0)).then_some(l)
        }
        "GB18030" => {
            if s[0] < 0x80 {
                Some(1)
            } else if len >= 4 && (0x30..=0x39).contains(&s[1]) {
                (((0x81..=0xfe).contains(&s[0]))
                    && (0x81..=0xfe).contains(&s[2])
                    && (0x30..=0x39).contains(&s[3]))
                .then_some(4)
            } else if len >= 2 && (0x81..=0xfe).contains(&s[0]) {
                ((0x40..=0x7e).contains(&s[1]) || (0x80..=0xfe).contains(&s[1])).then_some(2)
            } else {
                None
            }
        }
        _ => Some(1),
    }
}

fn hex(s: &[u8]) -> String {
    s.iter()
        .take(8)
        .map(|b| format!("0x{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn invalid(enc: &str, s: &[u8]) -> errors::PgError {
    let l = if enc == "UTF8" {
        utf8_len(s[0]).min(s.len())
    } else {
        mblen(enc, s).min(s.len())
    };
    error!(
        sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
        "invalid byte sequence for encoding \"%s\": %s",
        enc,
        hex(&s[..l])
    )
}

fn utf8_len(c: u8) -> usize {
    match c {
        0xf0..=0xf7 => 4,
        0xe0..=0xef => 3,
        0xc0..=0xdf => 2,
        _ => 1,
    }
}

/// The length of the prefix of `s` made of complete characters.
pub fn complete_prefix(enc: &str, s: &[u8]) -> usize {
    let mut p = 0;
    while p < s.len() {
        let l = match enc {
            "UTF8" => utf8_len(s[p]),
            _ => mblen(enc, &s[p..]),
        };
        if p + l > s.len() {
            break;
        }
        p += l;
    }
    p
}

/// `pg_encoding_mblen`: the length the first byte of `s` announces (`s` may
/// end inside the character; missing bytes read as NUL).
pub fn encoding_mblen(enc: &str, s: &[u8]) -> usize {
    let mut b = [0u8; 4];
    let n = s.len().min(4);
    b[..n].copy_from_slice(&s[..n]);
    if enc == "UTF8" {
        utf8_len(b[0])
    } else {
        mblen(enc, &b)
    }
}

/// `report_invalid_encoding`: the error for the bad character at the start of `s`.
pub fn invalid_encoding(enc: &str, s: &[u8]) -> errors::PgError {
    invalid(enc, s)
}

/// `pg_encoding_verifymbstr`: the length of the valid prefix of `s`.
pub fn valid_prefix(enc: &str, s: &[u8]) -> usize {
    let mut p = 0;
    while p < s.len() {
        let l = if enc == "UTF8" {
            utf8_len(s[p])
        } else {
            mblen(enc, &s[p..])
        };
        let end = (p + l).min(s.len());
        if verify(enc, &s[p..end]).is_err()
            || end - p < l.max(1)
            || (s[p] == 0 && enc != "SQL_ASCII")
        {
            break;
        }
        p = end;
    }
    p
}

/// `pg_verify_mbstr`: Ok if `s` is valid in `enc`.
pub fn verify(enc: &str, s: &[u8]) -> Result<()> {
    match enc {
        "SQL_ASCII" | "LATIN1" => {}
        "UTF8" => {
            crate::verify_utf8(s)?;
        }
        _ if enc.starts_with("EUC")
            || matches!(
                enc,
                "JOHAB" | "SJIS" | "SHIFT_JIS_2004" | "BIG5" | "GBK" | "UHC" | "GB18030"
            ) =>
        {
            let mut p = 0;
            while p < s.len() {
                if s[p] == 0 {
                    return Err(error!(
                        sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
                        "invalid byte sequence for encoding \"%s\": 0x00", enc
                    ));
                }
                match verify_char(enc, &s[p..]) {
                    Some(l) => p += l,
                    None => return Err(invalid(enc, &s[p..])),
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn code_of(b: &[u8]) -> u32 {
    b.iter().fold(0, |a, &x| a << 8 | x as u32)
}

fn push_code(out: &mut Vec<u8>, c: u32) {
    let n = match c {
        0..=0xff => 1,
        0x100..=0xffff => 2,
        0x1_0000..=0xff_ffff => 3,
        _ => 4,
    };
    out.extend_from_slice(&c.to_be_bytes()[4 - n..]);
}

fn untranslatable(src: &str, dst: &str, s: &[u8]) -> errors::PgError {
    let l = if src == "UTF8" {
        utf8_len(s[0])
    } else {
        mblen(src, s)
    };
    error!(
        sqlstate::UNTRANSLATABLE_CHARACTER,
        "character with byte sequence %s in encoding \"%s\" has no equivalent in encoding \"%s\"",
        hex(&s[..l.min(s.len())]),
        src,
        dst
    )
}

/// Local encoding to UTF8 (`LocalToUtf`); the input is verified first.
pub fn to_utf8(enc: &str, s: &[u8]) -> Result<Vec<u8>> {
    match enc {
        "UTF8" | "SQL_ASCII" => {
            verify(enc, s)?;
            return Ok(s.to_vec());
        }
        "LATIN1" => {
            return Ok(s
                .iter()
                .map(|&c| c as char)
                .collect::<String>()
                .into_bytes());
        }
        _ => {}
    }
    let m = map(enc).ok_or_else(|| unsupported(enc, "UTF8"))?;
    verify(enc, s)?;
    let mut out = Vec::with_capacity(s.len() * 2);
    let mut p = 0;
    while p < s.len() {
        if s[p] < 0x80 {
            out.push(s[p]);
            p += 1;
            continue;
        }
        let l = verify_char(enc, &s[p..]).unwrap_or(1);
        match lookup(&m.fwd, code_of(&s[p..p + l])) {
            Some(u) => push_code(&mut out, u),
            None => return Err(untranslatable(enc, "UTF8", &s[p..])),
        }
        p += l;
    }
    Ok(out)
}

/// UTF8 to a local encoding (`UtfToLocal`); the input is verified first.
pub fn from_utf8(enc: &str, s: &[u8]) -> Result<Vec<u8>> {
    match enc {
        "UTF8" | "SQL_ASCII" => {
            verify("UTF8", s)?;
            return Ok(s.to_vec());
        }
        "LATIN1" => {
            let mut out = Vec::with_capacity(s.len());
            for ch in crate::verify_utf8(s)?.chars() {
                match u8::try_from(ch as u32) {
                    Ok(b) => out.push(b),
                    Err(_) => {
                        let mut buf = [0; 4];
                        return Err(untranslatable(
                            "UTF8",
                            enc,
                            ch.encode_utf8(&mut buf).as_bytes(),
                        ));
                    }
                }
            }
            return Ok(out);
        }
        _ => {}
    }
    let m = map(enc).ok_or_else(|| unsupported("UTF8", enc))?;
    let text = crate::verify_utf8(s)?;
    let mut out = Vec::with_capacity(s.len());
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch as u8);
            continue;
        }
        let mut buf = [0; 4];
        let b = ch.encode_utf8(&mut buf).as_bytes();
        match lookup(&m.rev, code_of(b)) {
            Some(x) => push_code(&mut out, x),
            None => return Err(untranslatable("UTF8", enc, b)),
        }
    }
    Ok(out)
}

fn unsupported(src: &str, dst: &str) -> errors::PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "conversion between %s and %s is not supported", src, dst
    )
}

/// `pg_do_encoding_conversion`: `s` from `src` to `dst`. Identical encodings
/// and SQL_ASCII involved mean no conversion (not even verification).
pub fn convert(src: &str, dst: &str, s: &[u8]) -> Result<Vec<u8>> {
    if src == dst || src == "SQL_ASCII" || dst == "SQL_ASCII" || s.is_ascii() {
        return Ok(s.to_vec());
    }
    if !supported(src) || !supported(dst) {
        return Err(unsupported(src, dst));
    }
    from_utf8(dst, &to_utf8(src, s)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn euc_kr_gb18030_latin9() {
        let kr = b"\xbc\xf6\xc7\xd0";
        assert_eq!(to_utf8("EUC_KR", kr).unwrap(), "수학".as_bytes());
        assert_eq!(from_utf8("EUC_KR", "수학".as_bytes()).unwrap(), kr);
        assert_eq!(from_utf8("GB18030", "あ".as_bytes()).unwrap(), b"\xa4\xa2");
        assert!(to_utf8("EUC_JP", "あ".as_bytes()).is_err());
        assert_eq!(from_utf8("LATIN9", "€".as_bytes()).unwrap(), b"\xa4");
    }

    #[test]
    fn normalization() {
        let n = |s: &str, f: &str| {
            crate::unicode_norm::unicode_normalize(s.as_bytes(), f.as_bytes()).unwrap()
        };
        assert_eq!(n("a\u{308}", "NFC"), "\u{e4}".as_bytes());
        assert_eq!(n("\u{ac01}", "NFD"), "\u{1100}\u{1161}\u{11a8}".as_bytes());
        assert_eq!(n("\u{24d1}", "NFKC"), b"b");
    }
}

/// `pg_encoding_mb2wchar_with_len` for the server encodings: UTF8, the EUC family
/// and single-byte ones. Stops at NUL or a character cut short by the end
/// (matches src/common/wchar.c pg_*2wchar_with_len, MB2CHAR_NEED_AT_LEAST).
pub fn mb2wchar(enc: &str, s: &[u8]) -> Vec<u32> {
    let need = |c: u8| -> usize {
        if enc == "UTF8" {
            return match c {
                _ if c & 0x80 == 0 => 1,
                _ if c & 0xe0 == 0xc0 => 2,
                _ if c & 0xf0 == 0xe0 => 3,
                _ if c & 0xf8 == 0xf0 => 4,
                _ => 1,
            };
        }
        if !enc.starts_with("EUC") {
            return 1;
        }
        match (enc, c) {
            ("EUC_TW", 0x8e) => 4,
            ("EUC_TW", 0x8f) | ("EUC_CN", 0x8e | 0x8f) | (_, 0x8f) => 3,
            (_, 0x8e) => 2,
            (_, c) if c >= 0x80 => 2,
            _ => 1,
        }
    };
    let (mut p, mut out) = (0, Vec::new());
    while p < s.len() && s[p] != 0 {
        let n = need(s[p]);
        if s.len() - p < n {
            break;
        }
        let b = &s[p..p + n];
        let c = |i: usize, m: u8| (b[i] & m) as u32;
        out.push(if enc == "UTF8" {
            match n {
                2 => c(0, 0x1f) << 6 | c(1, 0x3f),
                3 => c(0, 0x0f) << 12 | c(1, 0x3f) << 6 | c(2, 0x3f),
                4 => c(0, 0x07) << 18 | c(1, 0x3f) << 12 | c(2, 0x3f) << 6 | c(3, 0x3f),
                _ => b[0] as u32,
            }
        } else {
            code_of(b)
        });
        p += n;
    }
    out
}

/// `pg_encoding_wchar2mb_with_len` (wchar.c pg_wchar2utf_with_len, pg_wchar2euc_with_len,
/// pg_wchar2single_with_len): stops at a zero wchar.
pub fn wchar2mb(enc: &str, w: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    for &c in w.iter().take_while(|&&c| c != 0) {
        if enc == "UTF8" {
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
        } else if enc.starts_with("EUC") {
            let n = match c {
                0x100_0000.. => 4,
                0x1_0000.. => 3,
                0x100.. => 2,
                _ => 1,
            };
            out.extend(&c.to_be_bytes()[4 - n..]);
        } else {
            out.push(c as u8);
        }
    }
    out
}
