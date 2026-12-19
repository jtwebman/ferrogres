//! `text`, `varchar(n)`, `char(n)` (bpchar), `name`, `"char"`; matches
//! src/backend/utils/adt/{varlena.c,varchar.c,name.c,char.c}.
//!
//! Values are byte slices in the server encoding (UTF8). Comparisons use the
//! C collation: plain byte order.
// ponytail: C collation only; libc/ICU collations come with the catalog's pg_collation.

use std::cmp::Ordering;

use crate::{Result, getbyte, getmsgtext};
use errors::{error, sqlstate};

/// `NAMEDATALEN`: a `name` is this many bytes, NUL-padded, max 63 used.
pub const NAMEDATALEN: usize = 64;
/// `MaxAttrSize`: the longest declared char(n)/varchar(n).
pub const MAX_ATTR_SIZE: i32 = 10 * 1024 * 1024;
/// `VARHDRSZ`: typmods of char(n)/varchar(n) are n + 4, for history's sake.
pub const VARHDRSZ: i32 = 4;

/// Number of characters (UTF8 code points) in `s`; bytes if `bytes` (a
/// SQL_ASCII database, P1-350f).
pub fn mbstrlen(s: &[u8], bytes: bool) -> usize {
    if bytes {
        return s.len();
    }
    s.iter().filter(|&&c| c & 0xC0 != 0x80).count()
}

/// `pg_mbcharcliplen`: byte length of the first `limit` characters.
fn mbcharcliplen(s: &[u8], limit: usize, bytes: bool) -> usize {
    if bytes {
        return s.len().min(limit);
    }
    let mut chars = 0;
    for (i, &c) in s.iter().enumerate() {
        if c & 0xC0 != 0x80 {
            if chars == limit {
                return i;
            }
            chars += 1;
        }
    }
    s.len()
}

/// `pg_mbcliplen`: longest prefix of at most `limit` bytes (of the form
/// stored in database encoding `enc`) that ends on a character boundary.
fn mbcliplen(s: &[u8], limit: usize, enc: &str) -> usize {
    if enc == "SQL_ASCII" {
        return s.len().min(limit);
    }
    match std::str::from_utf8(s) {
        Ok(u) => crate::mb::clip_stored(u, limit, enc).0.len(),
        Err(_) => s.len().min(limit),
    }
}

// text

pub fn textin(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

pub fn textout(t: &[u8]) -> String {
    // ponytail: a String can't carry invalid UTF8, which only corrupted text (regress's
    // test_bytea_to_text) has; a NUL ends the string like a C string. Stock sends the raw bytes and psql drops an incomplete
    // trailing character; we drop the bad bytes. Upgrade: output as bytes.
    t[..t.iter().position(|&c| c == 0).unwrap_or(t.len())]
        .utf8_chunks()
        .map(|c| c.valid())
        .collect()
}

pub fn textrecv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    Ok(getmsgtext(buf)?.as_bytes().to_vec())
}

pub fn textsend(t: &[u8]) -> Vec<u8> {
    t.to_vec()
}

/// `||` (`textcat`).
pub fn textcat(a: &[u8], b: &[u8]) -> Vec<u8> {
    [a, b].concat()
}

/// `length(text)` in characters.
pub fn textlen(t: &[u8]) -> Result<i32> {
    Ok(mbstrlen_with_len(t, false)? as i32)
}

/// `pg_mbstrlen_with_len` for UTF8: stops at a NUL, and a character announced
/// to run past the end is an error (`pg_mblen_with_len`).
pub fn mbstrlen_with_len(t: &[u8], bytes: bool) -> Result<usize> {
    if bytes {
        return Ok(t.iter().position(|&c| c == 0).unwrap_or(t.len()));
    }
    // matches src/backend/utils/mb/mbutils.c pg_mbstrlen_with_len; the lead byte decides the
    // length (no per-character encoding lookup or 4-byte copy).
    let (mut p, mut n) = (0, 0);
    while p < t.len() {
        // eight plain ASCII bytes (no NUL, no high bit) at a time
        while let Some(w) = t.get(p..p + 8) {
            let w = u64::from_le_bytes(w.try_into().unwrap());
            if (w.wrapping_sub(0x0101_0101_0101_0101) | w) & 0x8080_8080_8080_8080 != 0 {
                break;
            }
            p += 8;
            n += 8;
        }
        let Some(&c) = t.get(p) else { break };
        if c == 0 {
            break;
        }
        let l = if c < 0x80 {
            1
        } else {
            crate::mb::utf8_lead_len(c)
        };
        if p + l > t.len() {
            return Err(crate::mb::invalid_encoding("UTF8", &t[p..]));
        }
        p += l;
        n += 1;
    }
    Ok(n)
}

/// `pg_mblen_with_len`/`pg_mblen_range` for UTF8 (`s` is the rest of the string).
pub fn mblen_with_len(s: &[u8], bytes: bool) -> Result<usize> {
    if bytes {
        return Ok(1);
    }
    let l = crate::mb::encoding_mblen("UTF8", s);
    if l > s.len() {
        return Err(crate::mb::invalid_encoding("UTF8", s));
    }
    Ok(l)
}

/// `octet_length(text)`.
pub fn textoctetlen(t: &[u8]) -> i32 {
    t.len() as i32
}

/// `varstr_cmp` under the C collation; also `bttextcmp`, `texteq`, ...
pub fn text_cmp(a: &[u8], b: &[u8]) -> Ordering {
    a.cmp(b)
}

pub fn text_larger<'a>(a: &'a [u8], b: &'a [u8]) -> &'a [u8] {
    if text_cmp(a, b) == Ordering::Greater {
        a
    } else {
        b
    }
}

pub fn text_smaller<'a>(a: &'a [u8], b: &'a [u8]) -> &'a [u8] {
    if text_cmp(a, b) == Ordering::Less {
        a
    } else {
        b
    }
}

// char(n) / varchar(n) typmods

fn typmodin(typmods: &[i32], typname: &str) -> Result<i32> {
    let &[n] = typmods else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid type modifier"
        ));
    };
    if n < 1 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "length for type %s must be at least 1", typname
        ));
    }
    if n > MAX_ATTR_SIZE {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "length for type %s cannot exceed %d", typname, MAX_ATTR_SIZE
        ));
    }
    Ok(VARHDRSZ + n)
}

/// `bpchartypmodin`: `char(n)` -> typmod.
pub fn bpchartypmodin(typmods: &[i32]) -> Result<i32> {
    typmodin(typmods, "char")
}

/// `varchartypmodin`: `varchar(n)` -> typmod.
pub fn varchartypmodin(typmods: &[i32]) -> Result<i32> {
    typmodin(typmods, "varchar")
}

/// `bpchartypmodout` / `varchartypmodout`: `"(n)"`, or `""` for no typmod.
pub fn anychar_typmodout(typmod: i32) -> String {
    if typmod > VARHDRSZ {
        format!("({})", typmod - VARHDRSZ)
    } else {
        String::new()
    }
}

// bpchar

/// `bpchar_input`: pad to n characters; a longer value is an error unless
/// the excess is all spaces, which are cut.
fn bpchar_input(s: &[u8], typmod: i32, bytes: bool) -> Result<Vec<u8>> {
    if typmod < VARHDRSZ {
        return Ok(s.to_vec());
    }
    let maxlen = (typmod - VARHDRSZ) as usize;
    let charlen = mbstrlen(s, bytes);
    if charlen > maxlen {
        let cut = mbcharcliplen(s, maxlen, bytes);
        if s[cut..].iter().any(|&c| c != b' ') {
            return Err(error!(
                sqlstate::STRING_DATA_RIGHT_TRUNCATION,
                "value too long for type character(%zu)", maxlen
            ));
        }
        return Ok(s[..cut].to_vec());
    }
    let mut v = Vec::with_capacity(s.len() + maxlen - charlen);
    v.extend_from_slice(s);
    v.resize(s.len() + maxlen - charlen, b' ');
    Ok(v)
}

/// `bpcharin`; `bytes`: in a SQL_ASCII database.
pub fn bpcharin(s: &str, typmod: i32, bytes: bool) -> Result<Vec<u8>> {
    bpchar_input(s.as_bytes(), typmod, bytes)
}

pub fn bpcharrecv(buf: &mut &[u8], typmod: i32) -> Result<Vec<u8>> {
    bpchar_input(getmsgtext(buf)?.as_bytes(), typmod, false)
}

/// The `bpchar(bpchar, int4, bool)` length coercion: like input, but an
/// explicit cast silently truncates.
pub fn bpchar(s: &[u8], typmod: i32, is_explicit: bool, bytes: bool) -> Result<Vec<u8>> {
    if typmod < VARHDRSZ {
        return Ok(s.to_vec());
    }
    let maxlen = typmod - VARHDRSZ;
    let charlen = mbstrlen(s, bytes);
    if charlen > maxlen as usize {
        let cut = mbcharcliplen(s, maxlen as usize, bytes);
        if !is_explicit && s[cut..].iter().any(|&c| c != b' ') {
            return Err(error!(
                sqlstate::STRING_DATA_RIGHT_TRUNCATION,
                "value too long for type character(%d)", maxlen
            ));
        }
        return Ok(s[..cut].to_vec());
    }
    let mut v = s.to_vec();
    v.resize(s.len() + maxlen as usize - charlen, b' ');
    Ok(v)
}

/// `bpchartruelen`: length without trailing spaces.
pub fn bpchartruelen(s: &[u8]) -> usize {
    s.iter().rposition(|&c| c != b' ').map_or(0, |i| i + 1)
}

/// `length(bpchar)`: characters, ignoring trailing spaces.
pub fn bpcharlen(s: &[u8]) -> i32 {
    mbstrlen(&s[..bpchartruelen(s)], false) as i32
}

/// `bpcharcmp` and the bpchar operators: trailing spaces don't count.
pub fn bpchar_cmp(a: &[u8], b: &[u8]) -> Ordering {
    a[..bpchartruelen(a)].cmp(&b[..bpchartruelen(b)])
}

/// `bpchareq`: equal ignoring trailing spaces. The common prefix, then
/// the longer one's rest must be all spaces (a mismatch stops at its first
/// byte, no trim of either side).
#[inline]
pub fn bpchar_eq(a: &[u8], b: &[u8]) -> bool {
    // fast path (P5-92): same length, the common case for a char(n) column
    // against a char(n) constant such as `l_returnflag = 'R'`. Short values
    // compare byte by byte inline instead of through a memcmp call.
    if a.len() == b.len() {
        return match a.len() {
            0 => true,
            1 => a[0] == b[0],
            n if n <= 8 => a.iter().zip(b).all(|(x, y)| x == y),
            _ => a == b,
        };
    }
    bpchar_eq_padded(a, b)
}

fn bpchar_eq_padded(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().min(b.len());
    a[..n] == b[..n] && a[n..].iter().chain(&b[n..]).all(|&c| c == b' ')
}

/// `rtrim1`, the bpchar -> text/varchar cast.
pub fn rtrim1(s: &[u8]) -> Vec<u8> {
    s[..bpchartruelen(s)].to_vec()
}

// varchar

/// `varchar_input`: a longer value is an error unless the excess is spaces.
fn varchar_input(s: &[u8], typmod: i32, bytes: bool) -> Result<Vec<u8>> {
    if typmod >= VARHDRSZ {
        let maxlen = (typmod - VARHDRSZ) as usize;
        if s.len() > maxlen {
            let cut = mbcharcliplen(s, maxlen, bytes);
            if s[cut..].iter().any(|&c| c != b' ') {
                return Err(error!(
                    sqlstate::STRING_DATA_RIGHT_TRUNCATION,
                    "value too long for type character varying(%zu)", maxlen
                ));
            }
            return Ok(s[..cut].to_vec());
        }
    }
    Ok(s.to_vec())
}

/// `varcharin`; `bytes`: in a SQL_ASCII database.
pub fn varcharin(s: &str, typmod: i32, bytes: bool) -> Result<Vec<u8>> {
    varchar_input(s.as_bytes(), typmod, bytes)
}

pub fn varcharrecv(buf: &mut &[u8], typmod: i32) -> Result<Vec<u8>> {
    varchar_input(getmsgtext(buf)?.as_bytes(), typmod, false)
}

/// The `varchar(varchar, int4, bool)` length coercion.
pub fn varchar(s: &[u8], typmod: i32, is_explicit: bool, bytes: bool) -> Result<Vec<u8>> {
    let maxlen = typmod - VARHDRSZ;
    if maxlen < 0 || s.len() <= maxlen as usize {
        return Ok(s.to_vec());
    }
    let cut = mbcharcliplen(s, maxlen as usize, bytes);
    if !is_explicit && s[cut..].iter().any(|&c| c != b' ') {
        return Err(error!(
            sqlstate::STRING_DATA_RIGHT_TRUNCATION,
            "value too long for type character varying(%d)", maxlen
        ));
    }
    Ok(s[..cut].to_vec())
}

// name

/// The used part of a `name` (up to the first NUL).
pub fn name_str(n: &[u8]) -> &[u8] {
    n.iter().position(|&c| c == 0).map_or(n, |i| &n[..i])
}

/// A `name` datum: `s` clipped to 63 bytes of database encoding `enc` on a
/// character boundary, then NUL-padded to 64 bytes (longer in memory when
/// `enc` makes the UTF8 form longer than 63 bytes, P1-350e).
fn make_name(s: &[u8], enc: &str) -> Vec<u8> {
    let mut v = s[..mbcliplen(s, NAMEDATALEN - 1, enc)].to_vec();
    if v.len() < NAMEDATALEN {
        v.resize(NAMEDATALEN, 0);
    }
    v
}

/// `namein` in a UTF8 database; [`namein_enc`] for others.
pub fn namein(s: &str) -> Vec<u8> {
    namein_enc(s, "UTF8")
}

/// `namein` in a database of encoding `enc`.
pub fn namein_enc(s: &str, enc: &str) -> Vec<u8> {
    make_name(name_str(s.as_bytes()), enc)
}

/// A `name` datum of `s`, already truncated (by the lexer or
/// `truncate_identifier`) in the database encoding: NUL-padded, not clipped,
/// which a UTF8 clip would get wrong in another encoding (P1-350e).
pub fn name_padded(s: &str) -> Vec<u8> {
    let mut v = s.as_bytes().to_vec();
    v.resize(v.len().max(NAMEDATALEN), 0);
    v
}

pub fn nameout(n: &[u8]) -> String {
    textout(name_str(n))
}

pub fn namerecv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    let s = getmsgtext(buf)?;
    // ponytail: recv has no session, so the length is of UTF8 (a non-UTF8
    // database stores some 63-byte names in fewer); add a recv_cx if needed
    if s.len() >= NAMEDATALEN {
        return Err(
            error!(sqlstate::NAME_TOO_LONG, "identifier too long").detail(
                "Identifier must be less than %d characters.",
                errors::args![NAMEDATALEN],
            ),
        );
    }
    Ok(make_name(s.as_bytes(), "UTF8"))
}

pub fn namesend(n: &[u8]) -> Vec<u8> {
    name_str(n).to_vec()
}

/// `namecmp` under the C collation.
pub fn name_cmp(a: &[u8], b: &[u8]) -> Ordering {
    name_str(a).cmp(name_str(b))
}

/// `name(text)`, also `name(varchar)`, in a database of encoding `enc`.
pub fn text_name(t: &[u8], enc: &str) -> Vec<u8> {
    make_name(name_str(t), enc)
}

/// `name(bpchar)`: clip, then drop trailing blanks.
pub fn bpchar_name(s: &[u8], enc: &str) -> Vec<u8> {
    let s = &s[..mbcliplen(s, NAMEDATALEN - 1, enc)];
    make_name(&s[..bpchartruelen(s)], enc)
}

/// `text(name)`, also `bpchar(name)` and `varchar(name)`.
pub fn name_text(n: &[u8]) -> Vec<u8> {
    name_str(n).to_vec()
}

// "char"

fn octal_escape(s: &[u8]) -> Option<u8> {
    match s {
        [b'\\', a @ b'0'..=b'7', b @ b'0'..=b'7', c @ b'0'..=b'7'] => Some(
            ((a - b'0') << 6)
                .wrapping_add((b - b'0') << 3)
                .wrapping_add(c - b'0'),
        ),
        _ => None,
    }
}

/// `charin`: the first byte, or a `\ooo` octal escape; "" is 0.
pub fn charin(s: &str) -> Result<u8> {
    let b = s.as_bytes();
    Ok(octal_escape(b).unwrap_or(b.first().copied().unwrap_or(0)))
}

/// `charout`: high-bit bytes come out as `\ooo`; 0 is "".
pub fn charout(c: u8) -> String {
    textout(&char_text(c))
}

pub fn charrecv(buf: &mut &[u8]) -> Result<u8> {
    getbyte(buf)
}

pub fn charsend(c: u8) -> Vec<u8> {
    vec![c]
}

/// `text(char)` / `varchar(char)`.
pub fn char_text(c: u8) -> Vec<u8> {
    match c {
        0 => vec![],
        c if c & 0x80 != 0 => vec![
            b'\\',
            b'0' + (c >> 6),
            b'0' + ((c >> 3) & 7),
            b'0' + (c & 7),
        ],
        c => vec![c],
    }
}

/// `char(text)`.
pub fn text_char(t: &[u8]) -> u8 {
    octal_escape(t).unwrap_or(t.first().copied().unwrap_or(0))
}

/// `bpchar(char)`: always one byte, even for 0.
pub fn char_bpchar(c: u8) -> Vec<u8> {
    vec![c]
}

/// `int4(char)`: the byte as a signed value.
pub fn chartoi4(c: u8) -> i32 {
    c as i8 as i32
}

/// `char(int4)`.
pub fn i4tochar(v: i32) -> Result<u8> {
    i8::try_from(v).map(|v| v as u8).map_err(|_| {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "\"char\" out of range"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(r: Result<impl std::fmt::Debug>) -> String {
        r.unwrap_err().message.render()
    }

    #[test]
    fn bpchar_rules() {
        assert_eq!(bpcharin("ab", 4 + 4, false).unwrap(), b"ab  ");
        assert_eq!(bpcharin("abcd   ", 4 + 4, false).unwrap(), b"abcd");
        assert_eq!(
            msg(bpcharin("abcde", 4 + 4, false)),
            "value too long for type character(4)"
        );
        assert_eq!(bpcharin("ab ", -1, false).unwrap(), b"ab ");
        assert_eq!(bpcharin("é", 2 + 4, false).unwrap(), "é ".as_bytes());
        assert_eq!(
            msg(bpchar(b"abcde", 4 + 4, false, false)),
            "value too long for type character(4)"
        );
        assert_eq!(bpchar(b"abcde", 4 + 4, true, false).unwrap(), b"abcd");
        assert_eq!(bpchar_cmp(b"a  ", b"a"), Ordering::Equal);
        assert!(bpchar_eq(b"a  ", b"a") && bpchar_eq(b"", b"  ") && bpchar_eq(b"ab", b"ab"));
        assert!(
            !bpchar_eq(b"a ", b"ab") && !bpchar_eq(b"a\t", b"a") && !bpchar_eq(b"MAIL  ", b"SHIP")
        );
        // the same-length fast path agrees with the padded compare
        for (a, b) in [
            (&b"R"[..], &b"R"[..]),
            (b"R", b"A"),
            (b"", b""),
            (b"ab  ", b"ab  "),
            (b"MAIL      ", b"MAIL      "),
            (b"MAIL      ", b"MAIL     x"),
            (b"ab ", b"abc"),
        ] {
            assert_eq!(bpchar_eq(a, b), bpchar_eq_padded(a, b), "{a:?} {b:?}");
        }
        assert_eq!(bpcharlen(b"ab  "), 2);
        assert_eq!(rtrim1(b"ab  "), b"ab");
    }

    #[test]
    fn varchar_rules() {
        assert_eq!(varcharin("ab", 4 + 4, false).unwrap(), b"ab");
        assert_eq!(varcharin("abcd  ", 4 + 4, false).unwrap(), b"abcd");
        assert_eq!(
            msg(varcharin("abcde", 4 + 4, false)),
            "value too long for type character varying(4)"
        );
        assert_eq!(varcharin("éééé", 4 + 4, false).unwrap(), "éééé".as_bytes());
        assert_eq!(varchar(b"abcde", 4 + 4, true, false).unwrap(), b"abcd");
        assert_eq!(
            msg(varchar(b"abcde", 4 + 4, false, false)),
            "value too long for type character varying(4)"
        );
        assert_eq!(
            msg(varchartypmodin(&[0])),
            "length for type varchar must be at least 1"
        );
        assert_eq!(
            msg(bpchartypmodin(&[10485761])),
            "length for type char cannot exceed 10485760"
        );
        assert_eq!(anychar_typmodout(8), "(4)");
    }

    #[test]
    fn names() {
        let long = "a".repeat(70);
        let n = namein(&long);
        assert_eq!(n.len(), 64);
        assert_eq!(nameout(&n), "a".repeat(63));
        // Clipped on a character boundary.
        let s = format!("{}é", "a".repeat(62));
        assert_eq!(nameout(&namein(&s)), "a".repeat(62));
        assert_eq!(name_cmp(&namein("ab"), &namein("abc")), Ordering::Less);
        // P1-350e: 63 bytes of the database encoding, not of UTF8
        let e = "é".repeat(70);
        let n = namein_enc(&e, "LATIN1");
        assert_eq!(nameout(&n), "é".repeat(63));
        assert_eq!(
            nameout(&namein_enc(&"é".repeat(40), "LATIN1")),
            "é".repeat(40)
        );
        let n = namein_enc(&"é".repeat(40), "EUC_JP");
        assert_eq!(nameout(&n), "é".repeat(21)); // 3 bytes each
        let mut buf: &[u8] = long.as_bytes();
        let e = namerecv(&mut buf).unwrap_err();
        assert_eq!(e.message.render(), "identifier too long");
        assert_eq!(
            e.detail.clone().unwrap().render(),
            "Identifier must be less than 64 characters."
        );
        assert_eq!(bpchar_name(b"ab   ", "UTF8"), namein("ab"));
    }

    #[test]
    fn chars() {
        assert_eq!(charin("a").unwrap(), b'a');
        assert_eq!(charin("ab").unwrap(), b'a');
        assert_eq!(charin("").unwrap(), 0);
        assert_eq!(charin("\\377").unwrap(), 0xff);
        assert_eq!(charout(0xff), "\\377");
        assert_eq!(charout(0), "");
        assert_eq!(chartoi4(0xff), -1);
        assert_eq!(msg(i4tochar(128)), "\"char\" out of range");
        assert_eq!(i4tochar(-1).unwrap(), 0xff);
    }

    #[test]
    fn recv_validates_encoding() {
        let mut buf: &[u8] = b"ab\xc3\x28";
        assert_eq!(
            msg(textrecv(&mut buf)),
            "invalid byte sequence for encoding \"UTF8\": 0xc3 0x28"
        );
        let mut buf: &[u8] = b"a\0b";
        assert_eq!(
            msg(textrecv(&mut buf)),
            "invalid byte sequence for encoding \"UTF8\": 0x00"
        );
        let mut buf: &[u8] = b"ab\xe2\x82";
        assert_eq!(
            msg(textrecv(&mut buf)),
            "invalid byte sequence for encoding \"UTF8\": 0xe2 0x82"
        );
        let mut buf: &[u8] = "héllo".as_bytes();
        assert_eq!(textrecv(&mut buf).unwrap(), "héllo".as_bytes());
        assert!(buf.is_empty());
    }
}
