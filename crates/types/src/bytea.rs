//! `bytea` I/O and functions; matches src/backend/utils/adt/bytea.c,
//! encode.c, cryptohashfuncs.c and the bytea parts of oracle_compat.c.

use crate::{Result, digest, strfuncs};
use errors::{PgError, error, sqlstate};

/// The `bytea_output` GUC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ByteaOutput {
    #[default]
    Hex,
    Escape,
}

fn bad_input() -> PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "invalid input syntax for type %s", "bytea"
    )
}

fn is_oct(c: Option<&u8>, hi: u8) -> bool {
    c.is_some_and(|&c| (b'0'..=hi).contains(&c))
}

/// `\###` octal escape at the start of `s` (`s[0]` is the backslash).
fn octal(s: &[u8]) -> Option<u8> {
    if is_oct(s.get(1), b'3') && is_oct(s.get(2), b'7') && is_oct(s.get(3), b'7') {
        Some(((s[1] - b'0') << 6) | ((s[2] - b'0') << 3) | (s[3] - b'0'))
    } else {
        None
    }
}

pub fn byteain(s: &str) -> Result<Vec<u8>> {
    let s = s.as_bytes();
    if let Some(hex) = s.strip_prefix(b"\\x") {
        return hex_decode(hex);
    }
    // Traditional escape format.
    let mut r = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] != b'\\' {
            r.push(s[i]);
            i += 1;
        } else if let Some(v) = octal(&s[i..]) {
            r.push(v);
            i += 4;
        } else if s.get(i + 1) == Some(&b'\\') {
            r.push(b'\\');
            i += 2;
        } else {
            return Err(bad_input());
        }
    }
    Ok(r)
}

pub fn byteaout(b: &[u8], output: ByteaOutput) -> String {
    match output {
        ByteaOutput::Hex => {
            let mut s = String::with_capacity(2 + 2 * b.len());
            s.push_str("\\x");
            s.push_str(&hex_encode(b));
            s
        }
        ByteaOutput::Escape => {
            let mut s = String::with_capacity(b.len());
            for &c in b {
                if c == b'\\' {
                    s.push_str("\\\\");
                } else if !(0x20..=0x7e).contains(&c) {
                    s.push_str(&format!("\\{c:03o}"));
                } else {
                    s.push(c as char);
                }
            }
            s
        }
    }
}

pub fn bytearecv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    Ok(std::mem::take(buf).to_vec())
}

pub fn byteasend(b: &[u8]) -> Vec<u8> {
    b.to_vec()
}

// encode.c

fn hex_encode(b: &[u8]) -> String {
    b.iter().map(|c| format!("{c:02x}")).collect()
}

/// The UTF8 character starting at `s[0]`, for error messages.
fn first_char(s: &[u8]) -> &str {
    let n = s.iter().skip(1).take_while(|&&c| c & 0xC0 == 0x80).count() + 1;
    std::str::from_utf8(&s[..n]).unwrap_or("?")
}

fn hex_decode(s: &[u8]) -> Result<Vec<u8>> {
    let digit = |i: usize| -> Result<u8> {
        (s[i] as char).to_digit(16).map(|d| d as u8).ok_or_else(|| {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid hexadecimal digit: \"%.*s\"",
                first_char(&s[i..]).len() as i32,
                first_char(&s[i..])
            )
        })
    };
    let mut r = Vec::with_capacity(s.len() / 2);
    let mut i = 0;
    while i < s.len() {
        if matches!(s[i], b' ' | b'\n' | b'\t' | b'\r') {
            i += 1;
            continue;
        }
        let hi = digit(i)?;
        i += 1;
        if i >= s.len() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid hexadecimal data: odd number of digits"
            ));
        }
        let lo = digit(i)?;
        i += 1;
        r.push((hi << 4) | lo);
    }
    Ok(r)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64_encode(b: &[u8], url: bool) -> Vec<u8> {
    let abc = if url { B64URL } else { B64 };
    let mut r = Vec::with_capacity(b.len() * 4 / 3 + 4);
    let mut line_start = 0;
    for chunk in b.chunks(3) {
        let n = chunk.len();
        let buf = chunk
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, &c)| a | (c as u32) << (16 - 8 * i));
        r.push(abc[(buf >> 18) as usize & 0x3f]);
        r.push(abc[(buf >> 12) as usize & 0x3f]);
        if n > 1 {
            r.push(abc[(buf >> 6) as usize & 0x3f]);
        } else if !url {
            r.push(b'=');
        }
        if n > 2 {
            r.push(abc[buf as usize & 0x3f]);
            // A newline after each 76 output characters, never at the end
            // of a partial final group.
            if !url && r.len() - line_start >= 76 {
                r.push(b'\n');
                line_start = r.len();
            }
        } else if !url {
            r.push(b'=');
        }
    }
    r
}

fn base64_decode(s: &[u8], url: bool) -> Result<Vec<u8>> {
    let name = if url { "base64url" } else { "base64" };
    let mut r = Vec::with_capacity(s.len() * 3 / 4);
    let (mut buf, mut pos, mut end) = (0u32, 0, 0);
    for (i, &c0) in s.iter().enumerate() {
        if matches!(c0, b' ' | b'\t' | b'\n' | b'\r') {
            continue;
        }
        let c = match (url, c0) {
            (true, b'-') => b'+',
            (true, b'_') => b'/',
            _ => c0,
        };
        let b = if c == b'=' {
            if end == 0 {
                end = match pos {
                    2 => 1,
                    3 => 2,
                    _ => {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "unexpected \"=\" while decoding %s sequence", name
                        ));
                    }
                };
            }
            0
        } else {
            match B64.iter().position(|&x| x == c) {
                Some(v) if c > 0 && c < 127 => v as u32,
                _ => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid symbol \"%.*s\" found while decoding %s sequence",
                        first_char(&s[i..]).len() as i32,
                        first_char(&s[i..]),
                        name
                    ));
                }
            }
        };
        buf = (buf << 6) + b;
        pos += 1;
        if pos == 4 {
            r.push((buf >> 16) as u8);
            if end == 0 || end > 1 {
                r.push((buf >> 8) as u8);
            }
            if end == 0 || end > 2 {
                r.push(buf as u8);
            }
            buf = 0;
            pos = 0;
        }
    }
    match (url, pos) {
        (true, 2) => r.push((buf << 12 >> 16) as u8),
        (true, 3) => {
            buf <<= 6;
            r.push((buf >> 16) as u8);
            r.push((buf >> 8) as u8);
        }
        (_, 0) => {}
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid %s end sequence", name
            )
            .hint(
                "Input data is missing padding, is truncated, or is otherwise corrupted.",
                vec![],
            ));
        }
    }
    Ok(r)
}

const B32HEX: &[u8; 32] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";

fn base32hex_encode(b: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(b.len().div_ceil(5) * 8);
    let (mut buf, mut bits) = (0u32, 0);
    for &c in b {
        buf = (buf << 8) | c as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            r.push(B32HEX[(buf >> bits) as usize & 0x1f]);
            buf &= (1 << bits) - 1;
        }
    }
    if bits > 0 {
        r.push(B32HEX[(buf << (5 - bits)) as usize & 0x1f]);
    }
    while r.len() % 8 != 0 {
        r.push(b'=');
    }
    r
}

fn base32hex_decode(s: &[u8]) -> Result<Vec<u8>> {
    let mut r = Vec::new();
    let (mut buf, mut bits, mut pos, mut end) = (0u32, 0, 0, false);
    let bad = |i: usize| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid symbol \"%.*s\" found while decoding base32hex sequence",
            first_char(&s[i..]).len() as i32,
            first_char(&s[i..])
        )
    };
    for (i, &c) in s.iter().enumerate() {
        if matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
            continue;
        }
        if c == b'=' {
            if !end {
                if ![2, 4, 5, 7].contains(&pos) {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "unexpected \"=\" while decoding base32hex sequence"
                    ));
                }
                end = true;
            }
            pos += 1;
            continue;
        }
        if end {
            return Err(bad(i));
        }
        let v = match c.to_ascii_uppercase() {
            d @ b'0'..=b'9' => d - b'0',
            l @ b'A'..=b'V' => l - b'A' + 10,
            _ => return Err(bad(i)),
        };
        buf = (buf << 5) | v as u32;
        bits += 5;
        pos += 1;
        while bits >= 8 {
            bits -= 8;
            r.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
        if pos == 8 {
            pos = 0;
        }
    }
    Ok(r)
}

fn esc_encode(b: &[u8]) -> Vec<u8> {
    let mut r = Vec::with_capacity(b.len());
    for &c in b {
        if c == 0 || c >= 0x80 {
            r.extend_from_slice(format!("\\{c:03o}").as_bytes());
        } else if c == b'\\' {
            r.extend_from_slice(b"\\\\");
        } else {
            r.push(c);
        }
    }
    r
}

/// `esc_decode`: like escape-format `byteain` (a lone backslash errors).
fn esc_decode(s: &[u8]) -> Result<Vec<u8>> {
    let mut r = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] != b'\\' {
            r.push(s[i]);
            i += 1;
        } else if let Some(v) = octal(&s[i..]) {
            r.push(v);
            i += 4;
        } else if s.get(i + 1) == Some(&b'\\') {
            r.push(b'\\');
            i += 2;
        } else {
            return Err(bad_input());
        }
    }
    Ok(r)
}

fn unrecognized_encoding(name: &[u8]) -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "unrecognized encoding: \"%s\"",
        String::from_utf8_lossy(name).into_owned()
    )
    .hint(
        "Valid encodings are \"%s\", \"%s\", \"%s\", \"%s\", and \"%s\".",
        errors::args!["base32hex", "base64", "base64url", "escape", "hex"],
    )
}

/// `encode(bytea, format)`.
pub fn binary_encode(data: &[u8], name: &[u8]) -> Result<Vec<u8>> {
    // encode.c binary_encode: enc->encode_len against MaxAllocSize
    let n = data.len();
    let resultlen = match name.to_ascii_lowercase().as_slice() {
        b"hex" => 2 * n,
        b"base64" | b"base64url" => n.div_ceil(3) * 4 + n / 57,
        b"base32hex" => n.div_ceil(5) * 8,
        _ => 0,
    };
    if resultlen > crate::array::MAX_ALLOC_SIZE - 4 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "result of encoding conversion is too large"
        ));
    }
    Ok(match name.to_ascii_lowercase().as_slice() {
        b"hex" => hex_encode(data).into_bytes(),
        b"base64" => base64_encode(data, false),
        b"base64url" => base64_encode(data, true),
        b"base32hex" => base32hex_encode(data),
        b"escape" => esc_encode(data),
        _ => return Err(unrecognized_encoding(name)),
    })
}

/// `decode(text, format)`.
pub fn binary_decode(data: &[u8], name: &[u8]) -> Result<Vec<u8>> {
    match name.to_ascii_lowercase().as_slice() {
        b"hex" => hex_decode(data),
        b"base64" => base64_decode(data, false),
        b"base64url" => base64_decode(data, true),
        b"base32hex" => base32hex_decode(data),
        b"escape" => esc_decode(data),
        _ => Err(unrecognized_encoding(name)),
    }
}

// bytea.c functions

pub fn bytea_substr(b: &[u8], start: i32, len: i32) -> Result<&[u8]> {
    strfuncs::substring(b, start, Some(len), false)
}

pub fn bytea_substr_no_len(b: &[u8], start: i32) -> Result<&[u8]> {
    strfuncs::substring(b, start, None, false)
}

pub fn byteaoverlay(b: &[u8], repl: &[u8], sp: i32, sl: i32) -> Result<Vec<u8>> {
    strfuncs::overlay(b, repl, sp, sl, false)
}

pub fn byteaoverlay_no_len(b: &[u8], repl: &[u8], sp: i32) -> Result<Vec<u8>> {
    strfuncs::overlay(b, repl, sp, repl.len() as i32, false)
}

pub fn byteapos(b: &[u8], needle: &[u8]) -> i32 {
    if needle.is_empty() {
        return 1;
    }
    strfuncs::find(b, needle, 0).map_or(0, |i| i as i32 + 1)
}

pub fn bytea_bit_count(b: &[u8]) -> i64 {
    b.iter().map(|c| c.count_ones() as i64).sum()
}

fn index_error_i32(n: i32, len: usize) -> PgError {
    error!(
        sqlstate::ARRAY_SUBSCRIPT_ERROR,
        "index %d out of valid range, 0..%d",
        n,
        len as i32 - 1
    )
}

fn index_error_i64(n: i64, len: usize) -> PgError {
    error!(
        sqlstate::ARRAY_SUBSCRIPT_ERROR,
        "index %lld out of valid range, 0..%lld",
        n,
        len as i64 * 8 - 1
    )
}

pub fn bytea_get_byte(b: &[u8], n: i32) -> Result<i32> {
    if n < 0 || n as usize >= b.len() {
        return Err(index_error_i32(n, b.len()));
    }
    Ok(b[n as usize] as i32)
}

pub fn bytea_get_bit(b: &[u8], n: i64) -> Result<i32> {
    if n < 0 || n >= b.len() as i64 * 8 {
        return Err(index_error_i64(n, b.len()));
    }
    Ok(((b[(n / 8) as usize] >> (n % 8)) & 1) as i32)
}

pub fn bytea_set_byte(b: &[u8], n: i32, v: i32) -> Result<Vec<u8>> {
    if n < 0 || n as usize >= b.len() {
        return Err(index_error_i32(n, b.len()));
    }
    let mut r = b.to_vec();
    r[n as usize] = v as u8;
    Ok(r)
}

pub fn bytea_set_bit(b: &[u8], n: i64, bit: i32) -> Result<Vec<u8>> {
    if n < 0 || n >= b.len() as i64 * 8 {
        return Err(index_error_i64(n, b.len()));
    }
    if bit != 0 && bit != 1 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "new bit must be 0 or 1"
        ));
    }
    let mut r = b.to_vec();
    let (byte, mask) = ((n / 8) as usize, 1u8 << (n % 8));
    if bit == 0 {
        r[byte] &= !mask;
    } else {
        r[byte] |= mask;
    }
    Ok(r)
}

pub fn bytea_reverse(b: &[u8]) -> Vec<u8> {
    b.iter().rev().copied().collect()
}

/// `dobyteatrim`: bytewise trim.
fn byteatrim_internal<'a>(s: &'a [u8], set: &[u8], left: bool, right: bool) -> &'a [u8] {
    if s.is_empty() || set.is_empty() {
        return s;
    }
    let (mut i, mut j) = (0, s.len());
    while left && i < j && set.contains(&s[i]) {
        i += 1;
    }
    while right && j > i && set.contains(&s[j - 1]) {
        j -= 1;
    }
    &s[i..j]
}
pub fn byteatrim<'a>(s: &'a [u8], set: &[u8]) -> &'a [u8] {
    byteatrim_internal(s, set, true, true)
}
pub fn bytealtrim<'a>(s: &'a [u8], set: &[u8]) -> &'a [u8] {
    byteatrim_internal(s, set, true, false)
}
pub fn byteartrim<'a>(s: &'a [u8], set: &[u8]) -> &'a [u8] {
    byteatrim_internal(s, set, false, true)
}

/// `bytea_int2/4/8`: big-endian bytes to an integer of `n` bytes.
fn bytea_int(b: &[u8], n: usize) -> Option<u64> {
    (b.len() <= n).then(|| b.iter().fold(0u64, |a, &c| (a << 8) | c as u64))
}
fn out_of_range(v: Option<u64>, e: fn() -> PgError) -> Result<u64> {
    v.ok_or_else(e)
}
pub fn bytea_int2(b: &[u8]) -> Result<i16> {
    out_of_range(bytea_int(b, 2), || {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "smallint out of range"
        )
    })
    .map(|v| v as i16)
}
pub fn bytea_int4(b: &[u8]) -> Result<i32> {
    out_of_range(bytea_int(b, 4), || {
        error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range")
    })
    .map(|v| v as i32)
}
pub fn bytea_int8(b: &[u8]) -> Result<i64> {
    out_of_range(bytea_int(b, 8), || {
        error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range")
    })
    .map(|v| v as i64)
}

// cryptohashfuncs.c

pub fn md5_hex(b: &[u8]) -> Vec<u8> {
    hex_encode(&digest::md5(b)).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io() {
        assert_eq!(byteain("\\x DEad").unwrap(), [0xde, 0xad]);
        assert_eq!(byteain("a\\\\b\\001").unwrap(), b"a\\b\x01");
        assert_eq!(
            byteain("\\x1").unwrap_err().message.render(),
            "invalid hexadecimal data: odd number of digits"
        );
        assert_eq!(
            byteain("\\xzz").unwrap_err().message.render(),
            "invalid hexadecimal digit: \"z\""
        );
        assert_eq!(
            byteain("a\\9").unwrap_err().message.render(),
            "invalid input syntax for type bytea"
        );
        assert_eq!(byteaout(b"\x01\\a", ByteaOutput::Hex), "\\x015c61");
        assert_eq!(
            byteaout(b"\x01\\a\xff", ByteaOutput::Escape),
            "\\001\\\\a\\377"
        );
        let enc = |d: &[u8], f: &str| String::from_utf8(binary_encode(d, f.as_bytes()).unwrap());
        assert_eq!(enc(b"abc", "base64").unwrap(), "YWJj");
        assert_eq!(enc(b"ab", "base64").unwrap(), "YWI=");
        assert_eq!(enc(b"\xfb\xff", "base64url").unwrap(), "-_8");
        assert_eq!(enc(b"f", "base32hex").unwrap(), "CO======");
        for f in ["hex", "base64", "base64url", "base32hex", "escape"] {
            let d: Vec<u8> = (0..=255).collect();
            let e = binary_encode(&d, f.as_bytes()).unwrap();
            assert_eq!(binary_decode(&e, f.as_bytes()).unwrap(), d, "{f}");
        }
    }
}
