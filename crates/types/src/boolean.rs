//! `boolean`; matches src/backend/utils/adt/bool.c.

use crate::{Result, getbyte, is_space};
use errors::{error, sqlstate};

/// `parse_bool_with_len`: true/false/yes/no/on/off/1/0 and unique prefixes,
/// case-insensitive.
pub fn parse_bool(s: &str) -> Option<bool> {
    let b = s.as_bytes();
    let prefix_of = |word: &str| {
        !b.is_empty() && b.len() <= word.len() && word.as_bytes()[..b.len()].eq_ignore_ascii_case(b)
    };
    match b.first()?.to_ascii_lowercase() {
        b't' if prefix_of("true") => Some(true),
        b'f' if prefix_of("false") => Some(false),
        b'y' if prefix_of("yes") => Some(true),
        b'n' if prefix_of("no") => Some(false),
        // "o" alone is ambiguous.
        b'o' if b.len() >= 2 && prefix_of("on") => Some(true),
        b'o' if b.len() >= 2 && prefix_of("off") => Some(false),
        b'1' if b.len() == 1 => Some(true),
        b'0' if b.len() == 1 => Some(false),
        _ => None,
    }
}

pub fn boolin(s: &str) -> Result<bool> {
    parse_bool(s.trim_matches(|c: char| c.is_ascii() && is_space(c as u8))).ok_or_else(|| {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "boolean", s
        )
    })
}

pub fn boolout(v: bool) -> String {
    (if v { "t" } else { "f" }).into()
}

/// Any nonzero byte is true.
pub fn boolrecv(buf: &mut &[u8]) -> Result<bool> {
    Ok(getbyte(buf)? != 0)
}

pub fn boolsend(v: bool) -> Vec<u8> {
    vec![v as u8]
}

/// The bool -> text cast (`text(bool)`), unlike `boolout`.
pub fn booltext(v: bool) -> Vec<u8> {
    (if v { "true" } else { "false" }).into()
}

pub fn int4_bool(v: i32) -> bool {
    v != 0
}

pub fn bool_int4(v: bool) -> i32 {
    v as i32
}
