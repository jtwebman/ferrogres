//! String functions on `text`; matches src/backend/utils/adt/oracle_compat.c,
//! varlena.c, quote.c and formatting.c (case mapping) for UTF8 under the C
//! collation and C ctype (case mapping is ASCII-only, comparisons bytewise).

use crate::Result;
use crate::text::mbstrlen;
use errors::{PgError, error, sqlstate};

/// `MaxAllocSize`: largest palloc request.
const MAX_ALLOC_SIZE: i64 = 0x3fff_ffff;
/// `pg_database_encoding_max_length()` for UTF8.
const MAX_ENCODING_LEN: i64 = 4;

fn length_too_large() -> PgError {
    error!(
        sqlstate::PROGRAM_LIMIT_EXCEEDED,
        "requested length too large"
    )
}

/// Fail like palloc's size check would for a `bytes`-long text result.
fn check_alloc(bytes: i64) -> Result<()> {
    if bytes + 4 > MAX_ALLOC_SIZE {
        return Err(length_too_large());
    }
    Ok(())
}

/// Byte offsets of each character start, plus the end; every byte is a
/// character if `bytes` (SQL_ASCII, P1-350f).
fn char_bounds(s: &[u8], bytes: bool) -> impl Iterator<Item = usize> + '_ {
    s.iter()
        .enumerate()
        .filter(move |&(_, &c)| bytes || c & 0xC0 != 0x80)
        .map(|(i, _)| i)
        .chain(std::iter::once(s.len()))
}

/// The characters of `s` as byte slices.
fn chars(s: &[u8], bytes: bool) -> Vec<&[u8]> {
    let b: Vec<usize> = char_bounds(s, bytes).collect();
    b.windows(2).map(|w| &s[w[0]..w[1]]).collect()
}

/// `pg_mbcharcliplen`: byte length of the first `limit` characters
/// (`limit <= 0` is empty).
fn char_clip(s: &[u8], limit: i64, bytes: bool) -> usize {
    if limit <= 0 {
        return 0;
    }
    char_bounds(s, bytes).nth(limit as usize).unwrap_or(s.len())
}

// case mapping (formatting.c, C ctype)

pub fn lower(s: &[u8]) -> Vec<u8> {
    s.to_ascii_lowercase()
}

pub fn upper(s: &[u8]) -> Vec<u8> {
    s.to_ascii_uppercase()
}

/// `asc_initcap`.
pub fn initcap(s: &[u8]) -> Vec<u8> {
    let mut wasalnum = false;
    s.iter()
        .map(|&c| {
            let c = if wasalnum {
                c.to_ascii_lowercase()
            } else {
                c.to_ascii_uppercase()
            };
            wasalnum = c.is_ascii_alphanumeric();
            c
        })
        .collect()
}

// padding and trimming (oracle_compat.c)

fn pad(s: &[u8], len: i32, fill: &[u8], left: bool, bytes: bool) -> Result<Vec<u8>> {
    let mut len = len.max(0) as i64;
    let s1len = (mbstrlen(s, bytes) as i64).min(len);
    if fill.is_empty() {
        len = s1len;
    }
    if MAX_ENCODING_LEN * len + 4 > MAX_ALLOC_SIZE {
        return Err(length_too_large());
    }
    let body = &s[..char_clip(s, s1len, bytes)];
    let fill = chars(fill, bytes);
    let padding = (0..(len - s1len) as usize).flat_map(|i| fill[i % fill.len()].iter().copied());
    Ok(if left {
        padding.chain(body.iter().copied()).collect()
    } else {
        body.iter().copied().chain(padding).collect()
    })
}

/// `lpad`; `bytes`: in a SQL_ASCII database (also below).
pub fn lpad(s: &[u8], len: i32, fill: &[u8], bytes: bool) -> Result<Vec<u8>> {
    pad(s, len, fill, true, bytes)
}

pub fn rpad(s: &[u8], len: i32, fill: &[u8], bytes: bool) -> Result<Vec<u8>> {
    pad(s, len, fill, false, bytes)
}

/// `dotrim`: strip characters in `set` from either end.
fn dotrim<'a>(s: &'a [u8], set: &[u8], left: bool, right: bool, bytes: bool) -> &'a [u8] {
    if s.is_empty() || set.is_empty() {
        return s;
    }
    // no allocation: walk characters by their continuation bytes
    let clen = |s: &[u8], i: usize| {
        if bytes { 1 } else { char_len(s, i) }
    };
    let in_set = |c: &[u8]| {
        let mut i = 0;
        while i < set.len() {
            let l = clen(set, i);
            if &set[i..i + l] == c {
                return true;
            }
            i += l;
        }
        false
    };
    let (mut i, mut j) = (0, s.len());
    while left && i < j {
        let l = clen(s, i);
        if !in_set(&s[i..i + l]) {
            break;
        }
        i += l;
    }
    while right && j > i {
        let mut k = j - 1;
        while !bytes && k > i && s[k] & 0xC0 == 0x80 {
            k -= 1;
        }
        if !in_set(&s[k..j]) {
            break;
        }
        j = k;
    }
    &s[i..j]
}

pub fn btrim<'a>(s: &'a [u8], set: &[u8], bytes: bool) -> &'a [u8] {
    dotrim(s, set, true, true, bytes)
}
pub fn btrim1(s: &[u8]) -> &[u8] {
    dotrim(s, b" ", true, true, false)
}
pub fn ltrim<'a>(s: &'a [u8], set: &[u8], bytes: bool) -> &'a [u8] {
    dotrim(s, set, true, false, bytes)
}
pub fn ltrim1(s: &[u8]) -> &[u8] {
    dotrim(s, b" ", true, false, false)
}
pub fn rtrim<'a>(s: &'a [u8], set: &[u8], bytes: bool) -> &'a [u8] {
    dotrim(s, set, false, true, bytes)
}

pub fn translate(s: &[u8], from: &[u8], to: &[u8], bytes: bool) -> Result<Vec<u8>> {
    if s.is_empty() {
        return Ok(Vec::new());
    }
    check_alloc(MAX_ENCODING_LEN * s.len() as i64)?;
    let (from, to) = (chars(from, bytes), chars(to, bytes));
    let mut r = Vec::with_capacity(s.len());
    for c in chars(s, bytes) {
        match from.iter().position(|f| *f == c) {
            Some(i) => {
                if let Some(t) = to.get(i) {
                    r.extend_from_slice(t);
                }
            }
            None => r.extend_from_slice(c),
        }
    }
    Ok(r)
}

/// `ascii` (oracle_compat.c): the first character's code point, 0 for empty.
pub fn ascii(s: &[u8]) -> Result<i32> {
    let bad = || {
        error!(
            sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
            "invalid byte sequence for encoding \"%s\"", "UTF8"
        )
    };
    let Some(&c) = s.first() else { return Ok(0) };
    if c <= 127 {
        return Ok(c as i32);
    }
    let (mut r, tbytes) = match c {
        0xf0.. => (c as i32 & 7, 3),
        0xe0.. => (c as i32 & 0xf, 2),
        0xc1.. => (c as i32 & 0x1f, 1),
        _ => return Err(bad()),
    };
    if tbytes >= s.len() {
        return Err(bad());
    }
    for &b in &s[1..=tbytes] {
        if b & 0xc0 != 0x80 {
            return Err(bad());
        }
        r = (r << 6) + (b & 0x3f) as i32;
    }
    Ok(r)
}

pub fn chr(arg: i32) -> Result<Vec<u8>> {
    if arg < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "character number must be positive"
        ));
    }
    if arg == 0 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "null character not permitted"
        ));
    }
    let v = arg as u32;
    if v > 0x10ffff {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "requested character too large for encoding: %u", v
        ));
    }
    match char::from_u32(v) {
        Some(c) => Ok(c.to_string().into_bytes()),
        None => Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "requested character not valid for encoding: %u", v
        )),
    }
}

pub fn repeat(s: &[u8], count: i32) -> Result<Vec<u8>> {
    repeat_cancel(s, count, &|| false)
}

/// `repeat` (oracle_compat.c `repeat`) that polls `cancel` between copies
/// (`CHECK_FOR_INTERRUPTS`).
pub fn repeat_cancel(s: &[u8], count: i32, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let count = count.max(0);
    check_alloc(count as i64 * s.len() as i64)?;
    let mut out = Vec::with_capacity(count as usize * s.len());
    // poll about every 1 MB copied
    let per_poll = (1 << 20) / s.len().max(1) + 1;
    for i in 0..count as usize {
        if i.is_multiple_of(per_poll) && cancel() {
            return Err(crate::regexp::canceled());
        }
        out.extend_from_slice(s);
    }
    Ok(out)
}

// varlena.c

fn negative_substring_length() -> PgError {
    error!(
        sqlstate::SUBSTRING_ERROR,
        "negative substring length not allowed"
    )
}

/// `text_substring` / `bytea_substring`: 1-based `start`, `len` units
/// (characters if `utf8`, else bytes); `None` means to the end.
pub(crate) fn substring(s: &[u8], start: i32, len: Option<i32>, utf8: bool) -> Result<&[u8]> {
    let s1 = start.max(1) as i64;
    let end = match len {
        None => None,
        Some(l) if l < 0 => return Err(negative_substring_length()),
        Some(l) => match start.checked_add(l) {
            None => None,
            Some(e) if e <= 1 => return Ok(&[]),
            Some(e) => Some(e as i64),
        },
    };
    if !utf8 {
        let clip = |n: i64| n.clamp(0, s.len() as i64) as usize;
        let from = clip(s1 - 1);
        let to = end.map_or(s.len(), |e| clip(e - 1)).max(from);
        return Ok(&s[from..to]);
    }
    // matches varlena.c text_substring (multibyte), in one pass: walk by lead byte to the
    // end position (a NUL ends the string, a truncated character errors), noting where the
    // start character begins.
    let (mut p, mut n, mut from) = (0, 0i64, None);
    while p < s.len() && s[p] != 0 && end.is_none_or(|e| n < e - 1) {
        if n == s1 - 1 {
            from = Some(p);
        }
        let c = s[p];
        let l = if c < 0x80 {
            1
        } else {
            crate::mb::utf8_lead_len(c)
        };
        if p + l > s.len() {
            return Err(crate::mb::invalid_encoding("UTF8", &s[p..]));
        }
        p += l;
        n += 1;
    }
    Ok(from.map_or(&[][..], |f| &s[f..p]))
}

pub fn text_substr(s: &[u8], start: i32, len: i32, bytes: bool) -> Result<&[u8]> {
    substring(s, start, Some(len), !bytes)
}

pub fn text_substr_no_len(s: &[u8], start: i32, bytes: bool) -> Result<&[u8]> {
    substring(s, start, None, !bytes)
}

/// `text_overlay` / `bytea_overlay`.
pub(crate) fn overlay(s: &[u8], repl: &[u8], sp: i32, sl: i32, utf8: bool) -> Result<Vec<u8>> {
    if sp <= 0 {
        return Err(negative_substring_length());
    }
    let Some(sp_pl_sl) = sp.checked_add(sl) else {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "integer out of range"
        ));
    };
    let head = substring(s, 1, Some(sp - 1), utf8)?;
    let tail = substring(s, sp_pl_sl, None, utf8)?;
    Ok([head, repl, tail].concat())
}

pub fn textoverlay(s: &[u8], repl: &[u8], sp: i32, sl: i32, bytes: bool) -> Result<Vec<u8>> {
    overlay(s, repl, sp, sl, !bytes)
}

/// Overlay length defaults to the replacement's length in characters.
pub fn textoverlay_no_len(s: &[u8], repl: &[u8], sp: i32, bytes: bool) -> Result<Vec<u8>> {
    overlay(s, repl, sp, mbstrlen(repl, bytes) as i32, !bytes)
}

/// Byte offset of the first `needle` in `hay` at or after `from`.
pub(crate) fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || hay.len() < from + needle.len() {
        return None;
    }
    // skip to each occurrence of the first byte, then compare the rest
    let (first, last_start) = (needle[0], hay.len() - needle.len());
    let mut i = from;
    while i <= last_start {
        i += hay[i..=last_start].iter().position(|&b| b == first)?;
        if hay[i..i + needle.len()] == *needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The byte length of the UTF8 character at `s[i]`.
fn char_len(s: &[u8], i: usize) -> usize {
    1 + s[i + 1..].iter().take_while(|&&b| b & 0xC0 == 0x80).count()
}

/// `text_position_next` (varlena.c): the first match of `needle` in `hay`
/// at or after `from`, as (offset, length). Under a nondeterministic
/// collation (`eq`) a match is any substring the collation finds equal to
/// the needle; `greedy` takes the longest at the first offset with one.
pub fn find_coll(
    hay: &[u8],
    needle: &[u8],
    from: usize,
    eq: Option<crate::CollEq>,
    greedy: bool,
) -> Option<(usize, usize)> {
    let Some(eq) = eq else {
        return find(hay, needle, from).map(|i| (i, needle.len()));
    };
    if needle.is_empty() {
        return None;
    }
    let mut h = from;
    while h < hay.len() {
        if !greedy && hay.len() - h >= needle.len() && eq(&hay[h..h + needle.len()], needle) {
            return Some((h, needle.len()));
        }
        let (mut best, mut e) = (None, h);
        while e < hay.len() {
            e += char_len(hay, e);
            if eq(&hay[h..e], needle) {
                best = Some((h, e - h));
                if !greedy {
                    break;
                }
            }
        }
        if best.is_some() {
            return best;
        }
        h += char_len(hay, h);
    }
    None
}

/// `position(needle in s)`: 1-based character position, 0 if absent.
pub fn textpos(s: &[u8], needle: &[u8]) -> i32 {
    textpos_coll(s, needle, None)
}

/// [`textpos`] under a collation's equality.
pub fn textpos_coll(s: &[u8], needle: &[u8], eq: Option<crate::CollEq>) -> i32 {
    if needle.is_empty() {
        return 1;
    }
    match find_coll(s, needle, 0, eq, false) {
        Some((i, _)) => mbstrlen(&s[..i], false) as i32 + 1,
        None => 0,
    }
}

pub fn replace_text(s: &[u8], from: &[u8], to: &[u8]) -> Result<Vec<u8>> {
    replace_text_coll(s, from, to, None)
}

/// [`replace_text`] under a collation's equality.
pub fn replace_text_coll(
    s: &[u8],
    from: &[u8],
    to: &[u8],
    eq: Option<crate::CollEq>,
) -> Result<Vec<u8>> {
    replace_text_cancel(s, from, to, eq, &|| false)
}

/// [`replace_text_coll`] polling `cancel` every few thousand matches
/// (`CHECK_FOR_INTERRUPTS` in `replace_text`).
pub fn replace_text_cancel(
    s: &[u8],
    from: &[u8],
    to: &[u8],
    eq: Option<crate::CollEq>,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<u8>> {
    if from.is_empty() {
        return Ok(s.to_vec());
    }
    let mut r = Vec::with_capacity(s.len());
    let mut at = 0;
    let mut n_matches = 0u32;
    // enlargeStringInfo's limit on each append
    while let Some((i, n)) = find_coll(s, from, at, eq, true) {
        n_matches = n_matches.wrapping_add(1);
        if n_matches.is_multiple_of(4096) && cancel() {
            return Err(crate::regexp::canceled());
        }
        crate::array::enlarge_string_info(r.len(), i - at)?;
        r.extend_from_slice(&s[at..i]);
        crate::array::enlarge_string_info(r.len(), to.len())?;
        r.extend_from_slice(to);
        at = i + n;
    }
    crate::array::enlarge_string_info(r.len(), s.len() - at)?;
    r.extend_from_slice(&s[at..]);
    Ok(r)
}

pub fn split_part<'a>(s: &'a [u8], sep: &[u8], n: i32) -> Result<&'a [u8]> {
    split_part_coll(s, sep, n, None)
}

/// [`split_part`] under a collation's equality.
pub fn split_part_coll<'a>(
    s: &'a [u8],
    sep: &[u8],
    n: i32,
    eq: Option<crate::CollEq>,
) -> Result<&'a [u8]> {
    if n == 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "field position must not be zero"
        ));
    }
    if s.is_empty() {
        return Ok(&[]);
    }
    // Fields: the bounds between non-overlapping separator matches.
    let mut fields = Vec::new();
    let mut at = 0;
    if !sep.is_empty() {
        while let Some((i, len)) = find_coll(s, sep, at, eq, true) {
            fields.push(&s[at..i]);
            at = i + len;
        }
    }
    fields.push(&s[at..]);
    let nf = fields.len() as i64;
    let idx = if n > 0 { n as i64 - 1 } else { nf + n as i64 };
    Ok(if (0..nf).contains(&idx) {
        fields[idx as usize]
    } else {
        &[]
    })
}

pub fn text_left(s: &[u8], n: i32, bytes: bool) -> Result<&[u8]> {
    if n < 0 {
        let keep = mbstrlen(s, bytes) as i64 + n as i64;
        Ok(&s[..char_clip(s, keep, bytes)])
    } else {
        text_substr(s, 1, n, bytes)
    }
}

pub fn text_right(s: &[u8], n: i32, bytes: bool) -> &[u8] {
    let skip = if n < 0 {
        -(n as i64)
    } else {
        mbstrlen(s, bytes) as i64 - n as i64
    };
    &s[char_clip(s, skip, bytes)..]
}

pub fn text_reverse(s: &[u8], bytes: bool) -> Result<Vec<u8>> {
    let (mut p, mut pieces) = (0, Vec::new());
    while p < s.len() {
        let l = crate::text::mblen_with_len(&s[p..], bytes)?;
        pieces.push(&s[p..p + l]);
        p += l;
    }
    Ok(pieces.into_iter().rev().flatten().copied().collect())
}

pub fn text_starts_with(s: &[u8], prefix: &[u8]) -> bool {
    s.starts_with(prefix)
}

/// `convert_to_base`, for `to_bin`/`to_oct`/`to_hex`.
fn to_base(mut v: u64, base: u64) -> Vec<u8> {
    let mut r = Vec::new();
    loop {
        r.push(b"0123456789abcdef"[(v % base) as usize]);
        v /= base;
        if v == 0 {
            break;
        }
    }
    r.reverse();
    r
}
pub fn to_bin32(v: i32) -> Vec<u8> {
    to_base(v as u32 as u64, 2)
}
pub fn to_bin64(v: i64) -> Vec<u8> {
    to_base(v as u64, 2)
}
pub fn to_oct32(v: i32) -> Vec<u8> {
    to_base(v as u32 as u64, 8)
}
pub fn to_oct64(v: i64) -> Vec<u8> {
    to_base(v as u64, 8)
}
pub fn to_hex32(v: i32) -> Vec<u8> {
    to_base(v as u32 as u64, 16)
}
pub fn to_hex64(v: i64) -> Vec<u8> {
    to_base(v as u64, 16)
}

// quote.c / ruleutils.c

/// `quote_identifier`: double-quote unless all lower-case/digits/`_`, not
/// starting with a digit, and not a non-unreserved keyword.
// ponytail: ignores the quote_all_identifiers GUC (only pg_dump sets it).
pub fn quote_identifier(ident: &[u8]) -> Vec<u8> {
    let plain = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_';
    let mut safe = ident
        .first()
        .is_some_and(|c| c.is_ascii_lowercase() || *c == b'_')
        && ident.iter().all(plain);
    if safe {
        let s = std::str::from_utf8(ident).unwrap_or_default();
        if parser::Keyword::lookup(s)
            .is_some_and(|k| k.category() != parser::KeywordCategory::Unreserved)
        {
            safe = false;
        }
    }
    if safe {
        return ident.to_vec();
    }
    let mut r = vec![b'"'];
    for &c in ident {
        if c == b'"' {
            r.push(b'"');
        }
        r.push(c);
    }
    r.push(b'"');
    r
}

pub fn quote_ident(s: &[u8]) -> Vec<u8> {
    quote_identifier(s)
}

/// `quote_literal_internal`: `'..'` with `'` and `\` doubled, and an `E`
/// prefix if there was a backslash.
pub fn quote_literal(s: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(s.len() + 3);
    if s.contains(&b'\\') {
        r.push(b'E');
    }
    r.push(b'\'');
    for &c in s {
        if c == b'\'' || c == b'\\' {
            r.push(c);
        }
        r.push(c);
    }
    r.push(b'\'');
    r
}

/// `unistr`: `\XXXX`, `\+XXXXXX`, `\uXXXX`, `\UXXXXXXXX` escapes (UTF-16
/// surrogate pairs combine) and `\\`.
pub fn unistr(s: &[u8]) -> Result<Vec<u8>> {
    let bad_pair = || error!(sqlstate::SYNTAX_ERROR, "invalid Unicode surrogate pair");
    let hex = |b: &[u8], at: usize, n: usize| -> Option<u32> {
        let d = b.get(at..at + n)?;
        d.iter().all(u8::is_ascii_hexdigit).then(|| {
            d.iter()
                .fold(0, |v, &c| v * 16 + (c as char).to_digit(16).unwrap())
        })
    };
    let mut out = Vec::with_capacity(s.len());
    let mut pair_first: Option<u32> = None;
    let mut i = 0;
    while i < s.len() {
        if s[i] != b'\\' {
            if pair_first.is_some() {
                return Err(bad_pair());
            }
            out.push(s[i]);
            i += 1;
            continue;
        }
        if s.get(i + 1) == Some(&b'\\') {
            if pair_first.is_some() {
                return Err(bad_pair());
            }
            out.push(b'\\');
            i += 2;
            continue;
        }
        let (cp, len) = if let Some(v) = hex(s, i + 1, 4) {
            (v, 5)
        } else if let Some(v) = (s.get(i + 1) == Some(&b'u'))
            .then(|| hex(s, i + 2, 4))
            .flatten()
        {
            (v, 6)
        } else if let Some(v) = (s.get(i + 1) == Some(&b'+'))
            .then(|| hex(s, i + 2, 6))
            .flatten()
        {
            (v, 8)
        } else if let Some(v) = (s.get(i + 1) == Some(&b'U'))
            .then(|| hex(s, i + 2, 8))
            .flatten()
        {
            (v, 10)
        } else {
            return Err(
                error!(sqlstate::SYNTAX_ERROR, "invalid Unicode escape").hint(
                    "Unicode escapes must be \\XXXX, \\+XXXXXX, \\uXXXX, or \\UXXXXXXXX.",
                    vec![],
                ),
            );
        };
        if cp == 0 || cp > 0x10FFFF {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid Unicode code point: %04X", cp
            ));
        }
        let second = (0xDC00..=0xDFFF).contains(&cp);
        let cp = match pair_first.take() {
            Some(first) if second => 0x10000 + ((first - 0xD800) << 10) + (cp - 0xDC00),
            Some(_) => return Err(bad_pair()),
            None if second => return Err(bad_pair()),
            None => cp,
        };
        if (0xD800..=0xDBFF).contains(&cp) {
            pair_first = Some(cp);
        } else {
            let mut buf = [0; 4];
            out.extend_from_slice(char::from_u32(cp).unwrap().encode_utf8(&mut buf).as_bytes());
        }
        i += len;
    }
    if pair_first.is_some() {
        return Err(bad_pair());
    }
    Ok(out)
}

// format() (varlena.c text_format)

/// One `format()` argument after the format string: its output-function
/// text (`None` for NULL), and its value when it is int2/int4 (a `*` width
/// uses that directly; other types go through their text).
pub struct FormatArg {
    pub text: Option<Vec<u8>>,
    pub int: Option<i32>,
}

/// `format(fmt, args...)`: `%s`, `%I`, `%L`, `%%`, argument positions
/// `n$`, `-` flag, widths and `*` widths. The executor evaluates the
/// variadic "any" arguments to [`FormatArg`]s.
/// `text_format`; `bytes`: in a SQL_ASCII database.
pub fn text_format(fmt: &[u8], args: &[FormatArg], bytes: bool) -> Result<Vec<u8>> {
    let unterminated = || {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "unterminated format() type specifier"
        )
        .hint("For a single \"%%\" use \"%%%%\".", vec![])
    };
    let out_of_range = || {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "number is out of range"
        )
    };
    let arg0 = || {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "format specifies argument 0, but arguments are numbered from 1"
        )
    };
    let too_few = || {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "too few arguments for format()"
        )
    };
    let mut out = Vec::with_capacity(fmt.len());
    let mut i = 0;
    let mut next_arg = 1usize;
    // Advance past the current char; error if that runs off the end.
    let adv = |i: &mut usize| {
        *i += 1;
        if *i >= fmt.len() {
            Err(unterminated())
        } else {
            Ok(())
        }
    };
    let digits = |i: &mut usize| -> Result<Option<i32>> {
        let mut found = None;
        while fmt[*i].is_ascii_digit() {
            let v = found
                .unwrap_or(0i32)
                .checked_mul(10)
                .and_then(|v| v.checked_add((fmt[*i] - b'0') as i32))
                .ok_or_else(out_of_range)?;
            found = Some(v);
            adv(i)?;
        }
        Ok(found)
    };
    while i < fmt.len() {
        if fmt[i] != b'%' {
            out.push(fmt[i]);
            i += 1;
            continue;
        }
        adv(&mut i)?;
        if fmt[i] == b'%' {
            out.push(b'%');
            i += 1;
            continue;
        }
        // text_format_parse_format
        let (mut argpos, mut widthpos, mut minus, mut width) = (None, None, false, 0i32);
        let mut direct = false;
        if let Some(n) = digits(&mut i)? {
            if fmt[i] != b'$' {
                width = n;
                direct = true;
            } else {
                if n == 0 {
                    return Err(arg0());
                }
                argpos = Some(n as usize);
                adv(&mut i)?;
            }
        }
        if !direct {
            while fmt[i] == b'-' {
                minus = true;
                adv(&mut i)?;
            }
            if fmt[i] == b'*' {
                adv(&mut i)?;
                match digits(&mut i)? {
                    Some(n) => {
                        if fmt[i] != b'$' {
                            return Err(error!(
                                sqlstate::INVALID_PARAMETER_VALUE,
                                "width argument position must be ended by \"$\""
                            ));
                        }
                        if n == 0 {
                            return Err(arg0());
                        }
                        widthpos = Some(n as usize);
                        adv(&mut i)?;
                    }
                    None => widthpos = Some(0),
                }
            } else if let Some(n) = digits(&mut i)? {
                width = n;
            }
        }
        let conv = fmt[i];
        if !matches!(conv, b's' | b'I' | b'L') {
            let c =
                String::from_utf8_lossy(&fmt[i..i + next_char_len(&fmt[i..], bytes)]).into_owned();
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized format() type specifier \"%.*s\"",
                c.len() as i32,
                c
            )
            .hint("For a single \"%%\" use \"%%%%\".", vec![]));
        }
        if let Some(wp) = widthpos {
            if wp > 0 {
                next_arg = wp;
            }
            let a = args.get(next_arg - 1).ok_or_else(too_few)?;
            next_arg += 1;
            width = match (&a.text, a.int) {
                (None, _) => 0,
                (_, Some(v)) => v,
                (Some(t), None) => crate::int4in(&String::from_utf8_lossy(t))?,
            };
        }
        if let Some(p) = argpos {
            next_arg = p;
        }
        let a = args.get(next_arg - 1).ok_or_else(too_few)?;
        next_arg += 1;
        let s: Vec<u8> = match (&a.text, conv) {
            (None, b's') => Vec::new(),
            (None, b'L') => b"NULL".to_vec(),
            (None, _) => {
                return Err(error!(
                    sqlstate::NULL_VALUE_NOT_ALLOWED,
                    "null values cannot be formatted as an SQL identifier"
                ));
            }
            (Some(t), b'I') => quote_identifier(t),
            (Some(t), b'L') => quote_literal(t),
            (Some(t), _) => t.clone(),
        };
        // text_format_append_string
        let mut left = minus;
        if width < 0 {
            if width == i32::MIN {
                return Err(out_of_range());
            }
            left = true;
            width = -width;
        }
        let pad = (width as usize).saturating_sub(mbstrlen(&s, bytes));
        // appendStringInfoSpaces / appendBinaryStringInfo: enlargeStringInfo's limit
        if left {
            crate::array::enlarge_string_info(out.len(), s.len())?;
            out.extend_from_slice(&s);
            crate::array::enlarge_string_info(out.len(), pad)?;
            out.resize(out.len() + pad, b' ');
        } else {
            crate::array::enlarge_string_info(out.len(), pad)?;
            out.resize(out.len() + pad, b' ');
            crate::array::enlarge_string_info(out.len(), s.len())?;
            out.extend_from_slice(&s);
        }
        i += 1;
    }
    Ok(out)
}

fn next_char_len(s: &[u8], bytes: bool) -> usize {
    if bytes {
        return 1;
    }
    1 + s[1..].iter().take_while(|&&c| c & 0xC0 == 0x80).count()
}

// pattern (C-collation) comparisons: plain byte order, bpchar without
// trailing blanks.

/// `memcmp` over the common prefix, then shorter-is-less, as an int the way
/// macOS libc reports it (difference of the first differing bytes).
pub fn memcmp(a: &[u8], b: &[u8]) -> i32 {
    match a.iter().zip(b).find(|(x, y)| x != y) {
        // glibc's aarch64 memcmp returns just the sign
        Some((&x, &y)) if cfg!(all(target_os = "linux", target_arch = "aarch64")) => {
            (x as i32 - y as i32).signum()
        }
        Some((&x, &y)) => x as i32 - y as i32,
        None => (a.len() as i32 - b.len() as i32).signum(),
    }
}

pub fn text_pattern_cmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    a.cmp(b)
}

pub fn bpchar_pattern_cmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let (la, lb) = (crate::text::bpchartruelen(a), crate::text::bpchartruelen(b));
    a[..la].cmp(&b[..lb])
}

/// `nameconcatoid`: `name || '_' || oid`, clipped to fit NAMEDATALEN.
pub fn nameconcatoid(n: &[u8], oid: u32) -> Vec<u8> {
    let n = crate::text::name_str(n);
    let suffix = format!("_{oid}");
    let room = crate::text::NAMEDATALEN - 1 - suffix.len();
    let keep = if n.len() > room {
        let mut k = room;
        while k > 0 && n[k] & 0xC0 == 0x80 {
            k -= 1;
        }
        k
    } else {
        n.len()
    };
    let mut r = [&n[..keep], suffix.as_bytes()].concat();
    r.resize(crate::text::NAMEDATALEN, 0);
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multibyte_fast_paths() {
        let s = "h\u{e9}llo \u{65e5}\u{672c}".as_bytes();
        assert_eq!(crate::text::textlen(s).unwrap(), 8);
        assert_eq!(crate::text::textlen(b"abcdefghijkl\0zz").unwrap(), 12);
        assert!(crate::text::textlen(b"abcdefghi\xe6\x97").is_err());
        assert_eq!(text_substr(s, 2, 3, false).unwrap(), "\u{e9}ll".as_bytes());
        assert_eq!(
            text_substr(s, 7, 9, false).unwrap(),
            "\u{65e5}\u{672c}".as_bytes()
        );
        assert_eq!(text_substr_no_len(s, 9, false).unwrap(), b"");
        assert_eq!(
            btrim("\u{65e5}x\u{65e5}".as_bytes(), "\u{65e5}".as_bytes(), false),
            b"x"
        );
        assert_eq!(textpos(s, "\u{672c}".as_bytes()), 8);
        assert_eq!(textpos(b"aaab", b"ab"), 3);
        assert!(crate::like::textlike(s, "%\u{65e5}_".as_bytes(), false).unwrap());
    }

    #[test]
    fn basics() {
        assert_eq!(lpad(b"hi", 5, b"xy", false).unwrap(), b"xyxhi");
        assert_eq!(rpad(b"hello", 2, b"xy", false).unwrap(), b"he");
        assert_eq!(btrim(b"xyxtrimyyx", b"xy", false), b"trim");
        assert_eq!(ltrim(b"zzzytrim", b"xyz", false), b"trim");
        assert_eq!(rtrim(b"trimxxxx", b"x", false), b"trim");
        assert_eq!(translate(b"12345", b"143", b"ax", false).unwrap(), b"a2x5");
        assert_eq!(text_substr(b"hello", 0, 3, false).unwrap(), b"he");
        assert_eq!(text_substr(b"hello", -5, 3, false).unwrap(), b"");
        assert_eq!(textpos(b"h\xc3\xa9llo", b"l"), 3);
        assert_eq!(split_part(b"a,b,c", b",", -1).unwrap(), b"c");
        assert_eq!(split_part(b"a,b,c", b",", 4).unwrap(), b"");
        assert_eq!(text_left(b"abcde", -2, false).unwrap(), b"abc");
        assert_eq!(text_right(b"abcde", 2, false), b"de");
        assert_eq!(text_right(b"abcde", -2, false), b"cde");
        assert_eq!(
            text_reverse("aé".as_bytes(), false).unwrap(),
            "éa".as_bytes()
        );
        assert_eq!(to_hex32(-1), b"ffffffff");
        assert_eq!(quote_ident(b"select"), b"\"select\"");
        assert_eq!(quote_ident(b"abort"), b"abort");
        assert_eq!(quote_ident(b"Foo\"bar"), b"\"Foo\"\"bar\"");
        assert_eq!(quote_literal(b"O'R\\"), b"E'O''R\\\\'");
        assert_eq!(initcap(b"hi THOMAS1a b"), b"Hi Thomas1a B");
        assert_eq!(
            textoverlay(b"Txxxxas", b"hom", 2, 4, false).unwrap(),
            b"Thomas"
        );
    }
}
