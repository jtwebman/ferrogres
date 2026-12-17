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
// encodings but EUC_JP/SJIS (mb_jp.rs): those go through UTF8.

use crate::Result;
use errors::{error, sqlstate};
use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, OnceLock};

/// `pg_enc2name_tbl` names by encoding id (src/common/encnames.c); id 7
/// is unused in 19.
pub const ENCODINGS: [&str; 42] = [
    "SQL_ASCII",
    "EUC_JP",
    "EUC_CN",
    "EUC_KR",
    "EUC_TW",
    "EUC_JIS_2004",
    "UTF8",
    "",
    "LATIN1",
    "LATIN2",
    "LATIN3",
    "LATIN4",
    "LATIN5",
    "LATIN6",
    "LATIN7",
    "LATIN8",
    "LATIN9",
    "LATIN10",
    "WIN1256",
    "WIN1258",
    "WIN866",
    "WIN874",
    "KOI8R",
    "WIN1251",
    "WIN1252",
    "ISO_8859_5",
    "ISO_8859_6",
    "ISO_8859_7",
    "ISO_8859_8",
    "WIN1250",
    "WIN1253",
    "WIN1254",
    "WIN1255",
    "WIN1257",
    "KOI8U",
    "SJIS",
    "BIG5",
    "GBK",
    "UHC",
    "GB18030",
    "JOHAB",
    "SHIFT_JIS_2004",
];

/// `PG_ENCODING_BE_LAST` (KOI8U): ids above are client-only.
const ENCODING_BE_LAST: i32 = 34;

/// `PG_VALID_BE_ENCODING`.
pub fn valid_server_encoding(enc: i32) -> bool {
    (0..=ENCODING_BE_LAST).contains(&enc) && enc != 7
}

/// `pg_char_to_encoding` (`pg_encname_tbl` plus `clean_encoding_name`):
/// the encoding id for a name or alias, -1 if unknown.
pub fn encoding_by_name(name: &str) -> i32 {
    const ALIASES: &[(&str, &str)] = &[
        ("abc", "WIN1258"),
        ("alt", "WIN866"),
        ("iso88591", "LATIN1"),
        ("iso885910", "LATIN6"),
        ("iso885913", "LATIN7"),
        ("iso885914", "LATIN8"),
        ("iso885915", "LATIN9"),
        ("iso885916", "LATIN10"),
        ("iso88592", "LATIN2"),
        ("iso88593", "LATIN3"),
        ("iso88594", "LATIN4"),
        ("iso88599", "LATIN5"),
        ("koi8", "KOI8R"),
        ("mskanji", "SJIS"),
        ("shiftjis", "SJIS"),
        ("tcvn", "WIN1258"),
        ("tcvn5712", "WIN1258"),
        ("unicode", "UTF8"),
        ("vscii", "WIN1258"),
        ("win", "WIN1251"),
        ("win932", "SJIS"),
        ("win936", "GBK"),
        ("win949", "UHC"),
        ("win950", "BIG5"),
        ("windows932", "SJIS"),
        ("windows936", "GBK"),
        ("windows949", "UHC"),
        ("windows950", "BIG5"),
    ];
    let clean = |s: &str| -> String {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let key = clean(name);
    let canonical = ALIASES
        .iter()
        .find(|a| a.0 == key)
        .map_or(key.clone(), |a| clean(a.1));
    // "windows1250" etc. are aliases of "win1250".
    let canonical = match canonical.strip_prefix("windows") {
        Some(n) if n.parse::<u32>().is_ok() => format!("win{n}"),
        _ => canonical,
    };
    ENCODINGS
        .iter()
        .position(|e| !e.is_empty() && clean(e) == canonical)
        .map_or(-1, |i| i as i32)
}
/// `pg_encoding_to_char`: "" for an invalid id.
pub fn encoding_name(enc: i32) -> &'static str {
    usize::try_from(enc)
        .ok()
        .and_then(|i| ENCODINGS.get(i))
        .unwrap_or(&"")
}

/// Whether text in server encoding `enc` is stored as other bytes than our
/// in-memory UTF8 (P1-346b): every server encoding but UTF8 and SQL_ASCII.
pub fn stored_differently(enc: &str) -> bool {
    !matches!(enc, "UTF8" | "SQL_ASCII" | "")
}

/// The length of `s` stored in database encoding `enc` (P1-350e; `s.len()`
/// in a UTF8 or SQL_ASCII database), for NAMEDATALEN limits.
pub fn stored_len(s: &str, enc: &str) -> usize {
    clip_stored(s, usize::MAX, enc).1
}

/// The longest prefix of `s` that fits `limit` bytes stored in database
/// encoding `enc` (`pg_mbcliplen` of the stored form, every encoding being
/// stateless) and its stored length.
pub fn clip_stored<'a>(s: &'a str, limit: usize, enc: &str) -> (&'a str, usize) {
    if !stored_differently(enc) || s.is_ascii() {
        let mut n = limit.min(s.len());
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        return (&s[..n], n);
    }
    let mut stored = 0;
    for (i, c) in s.char_indices() {
        let l =
            from_utf8(enc, c.encode_utf8(&mut [0; 4]).as_bytes()).map_or(c.len_utf8(), |b| b.len());
        if stored + l > limit {
            return (&s[..i], stored);
        }
        stored += l;
    }
    (s, stored)
}

/// Whether pg_conversion.dat has a default conversion from `a` to `b`
/// (`FindDefaultConversionProc`): every encoding to and from UTF8, plus
/// these pairs both ways. Not SQL_ASCII, which needs none.
pub fn has_conversion(a: &str, b: &str) -> bool {
    const PAIRS: &[(&str, &str)] = &[
        ("KOI8R", "WIN1251"),
        ("KOI8R", "WIN866"),
        ("WIN866", "WIN1251"),
        ("ISO_8859_5", "KOI8R"),
        ("ISO_8859_5", "WIN1251"),
        ("ISO_8859_5", "WIN866"),
        ("EUC_JP", "SJIS"),
        ("EUC_TW", "BIG5"),
        ("LATIN2", "WIN1250"),
        ("EUC_JIS_2004", "SHIFT_JIS_2004"),
    ];
    a != b
        && a != "SQL_ASCII"
        && b != "SQL_ASCII"
        && (a == "UTF8" || b == "UTF8" || PAIRS.contains(&(a, b)) || PAIRS.contains(&(b, a)))
}

/// Text of the database encoding `enc` from its UTF8 in-memory form.
pub fn to_server(enc: &str, s: &[u8]) -> Result<Vec<u8>> {
    if !stored_differently(enc) || s.is_ascii() {
        return Ok(s.to_vec());
    }
    from_utf8(enc, s)
}

/// The UTF8 in-memory form of text stored in the database encoding `enc`.
pub fn from_server(enc: &str, s: &[u8]) -> Result<Vec<u8>> {
    if !stored_differently(enc) || s.is_ascii() {
        return Ok(s.to_vec());
    }
    to_utf8(enc, s)
}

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
pub(crate) fn verify_char(enc: &str, s: &[u8]) -> Option<usize> {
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

pub(crate) fn invalid(enc: &str, s: &[u8]) -> errors::PgError {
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

pub(crate) fn utf8_lead_len(c: u8) -> usize {
    utf8_len(c)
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
    if enc == "UTF8" {
        return utf8_len(s.first().copied().unwrap_or(0));
    }
    let mut b = [0u8; 4];
    let n = s.len().min(4);
    b[..n].copy_from_slice(&s[..n]);
    mblen(enc, &b)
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
        // pg_verify_mbstr for a single-byte encoding: only NUL is invalid
        _ if s.contains(&0) => {
            return Err(error!(
                sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
                "invalid byte sequence for encoding \"%s\": 0x00", enc
            ));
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
    match local_to_utf8_core(enc, m, s) {
        (_, out, None) => Ok(out),
        (_, _, Some(e)) => Err(e),
    }
}

/// `LocalToUtf` (conv.c): the bytes consumed, the output so far and the error
/// raised without noError, if the input stopped early.
fn local_to_utf8_core(enc: &str, m: &Map, s: &[u8]) -> (usize, Vec<u8>, Option<errors::PgError>) {
    let combined = crate::mb_tables::combined(enc);
    let mut out = Vec::with_capacity(s.len() * 2);
    let mut p = 0;
    while p < s.len() {
        if s[p] == 0 {
            return (p, out, Some(invalid(enc, &s[p..])));
        }
        if s[p] < 0x80 {
            out.push(s[p]);
            p += 1;
            continue;
        }
        let Some(l) = verify_char(enc, &s[p..]) else {
            return (p, out, Some(invalid(enc, &s[p..])));
        };
        let code = code_of(&s[p..p + l]);
        if let Some(u) = lookup(&m.fwd, code) {
            push_code(&mut out, u);
        } else if let Some(&(_, u1, u2)) = combined.iter().find(|c| c.0 == code) {
            push_code(&mut out, u1);
            push_code(&mut out, u2);
        } else if let Some(u) = (enc == "GB18030")
            .then(|| conv_18030_to_utf8(code))
            .flatten()
        {
            push_code(&mut out, u);
        } else {
            return (p, out, Some(untranslatable(enc, "UTF8", &s[p..])));
        }
        p += l;
    }
    (p, out, None)
}

/// `UtfToLocal` (conv.c), including its combined-character lookahead: the bytes
/// consumed, the output so far and the error raised without noError.
fn utf8_to_local_core(
    enc: &str,
    m: Option<&Map>,
    s: &[u8],
) -> (usize, Vec<u8>, Option<errors::PgError>) {
    let combined = crate::mb_tables::combined(enc);
    let legal = |c: &[u8]| crate::verify_utf8(c).is_ok();
    let mut out = Vec::with_capacity(s.len());
    let mut p = 0;
    while p < s.len() {
        let rest = &s[p..];
        let l = utf8_len(rest[0]);
        if rest[0] == 0 || rest.len() < l || !legal(&rest[..l]) {
            return (p, out, Some(invalid("UTF8", rest)));
        }
        if l == 1 {
            out.push(rest[0]);
            p += 1;
            continue;
        }
        let first = code_of(&rest[..l]);
        if !combined.is_empty() && rest.len() > l {
            let next = &rest[l..];
            let l2 = utf8_len(next[0]);
            if next.len() < l2 {
                // "need more data to decide": upstream's len stays decremented
                return (p, out, Some(invalid("UTF8", &rest[..next.len()])));
            }
            if !legal(&next[..l2]) {
                return (p, out, Some(invalid("UTF8", next)));
            }
            if l2 > 1 {
                let second = code_of(&next[..l2]);
                if let Some(&(local, _, _)) =
                    combined.iter().find(|c| c.1 == first && c.2 == second)
                {
                    push_code(&mut out, local);
                    p += l + l2;
                    continue;
                }
            }
        }
        // LATIN1 (no map): the code point itself when it fits a byte
        let x = match m {
            Some(m) => lookup(&m.rev, first),
            None => Some(utf8word_to_unicode(first)).filter(|&u| u <= 0xff),
        };
        if let Some(x) = x {
            push_code(&mut out, x);
        } else if let Some(x) = (enc == "GB18030")
            .then(|| conv_utf8_to_18030(first))
            .flatten()
        {
            push_code(&mut out, x);
        } else {
            return (p, out, Some(untranslatable("UTF8", enc, rest)));
        }
        p += l;
    }
    (p, out, None)
}

fn gb_linear(gb: u32) -> u32 {
    (gb >> 24) * 12600 + ((gb >> 16) & 0xff) * 1260 + ((gb >> 8) & 0xff) * 10 + (gb & 0xff)
        - (0x81 * 12600 + 0x30 * 1260 + 0x81 * 10 + 0x30)
}

fn gb_unlinear(lin: u32) -> u32 {
    (0x81 + lin / 12600) << 24
        | (0x30 + (lin / 1260) % 10) << 16
        | (0x81 + (lin / 10) % 126) << 8
        | (0x30 + lin % 10)
}

/// The UTF8 bytes of a code point as one big-endian word (`unicode_to_utf8word`).
fn unicode_to_utf8word(c: u32) -> u32 {
    let mut b = Vec::new();
    push_code_point(&mut b, c);
    code_of(&b)
}

fn push_code_point(out: &mut Vec<u8>, c: u32) {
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

/// `utf8word_to_unicode`.
fn utf8word_to_unicode(c: u32) -> u32 {
    if c <= 0x7f {
        c
    } else if c <= 0xffff {
        ((c >> 8) & 0x1f) << 6 | (c & 0x3f)
    } else if c <= 0xff_ffff {
        ((c >> 16) & 0x0f) << 12 | ((c >> 8) & 0x3f) << 6 | (c & 0x3f)
    } else {
        ((c >> 24) & 0x07) << 18 | ((c >> 16) & 0x3f) << 12 | ((c >> 8) & 0x3f) << 6 | (c & 0x3f)
    }
}

/// GB18030 4-byte code ranges mapped algorithmically: (first code point, first
/// GB18030 code, last GB18030 code) (utf8_and_gb18030.c conv_18030_to_utf8).
const GB18030_RANGES: [(u32, u32, u32); 13] = [
    (0x0452, 0x8130D330, 0x8136A531),
    (0x2643, 0x8137A839, 0x8138FD38),
    (0x361B, 0x8230A633, 0x8230F237),
    (0x3CE1, 0x8231D438, 0x8232AF32),
    (0x4160, 0x8232C937, 0x8232F837),
    (0x44D7, 0x8233A339, 0x8233C931),
    (0x478E, 0x8233E838, 0x82349638),
    (0x49B8, 0x8234A131, 0x8234E733),
    (0x9FA6, 0x82358F33, 0x8336C738),
    (0xE865, 0x8336D030, 0x84308534),
    (0xFA2A, 0x84309C38, 0x84318537),
    (0xFFE6, 0x8431A234, 0x8431A439),
    (0x10000, 0x90308130, 0xE3329A35),
];

/// matches utf8_and_gb18030.c conv_18030_to_utf8.
fn conv_18030_to_utf8(code: u32) -> Option<u32> {
    GB18030_RANGES
        .iter()
        .find(|r| (r.1..=r.2).contains(&code))
        .map(|r| unicode_to_utf8word(gb_linear(code) - gb_linear(r.1) + r.0))
}

/// matches utf8_and_gb18030.c conv_utf8_to_18030.
fn conv_utf8_to_18030(code: u32) -> Option<u32> {
    let ucs = utf8word_to_unicode(code);
    // the last code point each range covers, see the upstream's convutf8 calls
    const MAX: [u32; 13] = [
        0x200F, 0x2E80, 0x3917, 0x4055, 0x4336, 0x464B, 0x4946, 0x4C76, 0xD7FF, 0xF92B, 0xFE2F,
        0xFFFF, 0x10FFFF,
    ];
    GB18030_RANGES
        .iter()
        .zip(MAX)
        .find(|(r, max)| (r.0..=*max).contains(&ucs))
        .map(|(r, _)| gb_unlinear(ucs - r.0 + gb_linear(r.1)))
}

/// `pg_do_encoding_conversion_buf` of regress.c's test_enc_conversion: `s` from
/// `src` to `dst` (both known, different, supported), stopping at the first
/// bad character with `no_error`, else failing. Returns the bytes converted and
/// the output.
pub fn convert_buf(src: &str, dst: &str, s: &[u8], no_error: bool) -> Result<(usize, Vec<u8>)> {
    let fin = |(n, out, e): (usize, Vec<u8>, Option<errors::PgError>)| match e {
        Some(e) if !no_error => Err(e),
        _ => Ok((n, out)),
    };
    if dst == "UTF8" {
        return match src {
            "LATIN1" => Ok((s.len(), to_utf8(src, s)?)),
            _ => fin(local_to_utf8_core(
                src,
                map(src).ok_or_else(|| unsupported(src, dst))?,
                s,
            )),
        };
    }
    if src == "UTF8" {
        return match dst {
            "LATIN1" => fin(utf8_to_local_core(dst, None, s)),
            _ => fin(utf8_to_local_core(
                dst,
                Some(map(dst).ok_or_else(|| unsupported(src, dst))?),
                s,
            )),
        };
    }
    if let Some(direct) = match (src, dst) {
        ("EUC_JP", "SJIS") => Some(crate::mb_jp::euc_jp_to_sjis(s)),
        ("SJIS", "EUC_JP") => Some(crate::mb_jp::sjis_to_euc_jp(s)),
        _ => None,
    } {
        return fin(direct);
    }
    // two local encodings: character by character through UTF8
    let (mut p, mut out) = (0, Vec::new());
    while p < s.len() {
        let l = encoding_mblen(src, &s[p..]).max(1).min(s.len() - p);
        let ch = &s[p..p + l];
        let step = to_utf8(src, ch).and_then(|u| from_utf8(dst, &u));
        match step {
            Ok(v) => out.extend(v),
            Err(_) if no_error => break,
            Err(e) => return Err(e),
        }
        p += l;
    }
    Ok((p, out))
}

/// UTF8 to a local encoding (`UtfToLocal`); the input is verified first.
pub fn from_utf8(enc: &str, s: &[u8]) -> Result<Vec<u8>> {
    match enc {
        "UTF8" | "SQL_ASCII" => {
            verify("UTF8", s)?;
            return Ok(s.to_vec());
        }
        "LATIN1" => {
            return match utf8_to_local_core(enc, None, s) {
                (_, out, None) => Ok(out),
                (_, _, Some(e)) => Err(e),
            };
        }
        _ => {}
    }
    let m = map(enc).ok_or_else(|| unsupported("UTF8", enc))?;
    match utf8_to_local_core(enc, Some(m), s) {
        (_, out, None) => Ok(out),
        (_, _, Some(e)) => Err(e),
    }
}

fn unsupported(src: &str, dst: &str) -> errors::PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "conversion between %s and %s is not supported", src, dst
    )
}

/// Whether `a` and `b` convert directly rather than through UTF8.
pub fn has_direct(a: &str, b: &str) -> bool {
    matches!((a, b), ("EUC_JP", "SJIS") | ("SJIS", "EUC_JP"))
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
    if has_direct(src, dst) {
        return Ok(convert_buf(src, dst, s, false)?.1);
    }
    from_utf8(dst, &to_utf8(src, s)?)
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
