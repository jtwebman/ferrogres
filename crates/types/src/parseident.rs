//! `parse_ident` (matches src/backend/utils/adt/misc.c): the parts of a
//! qualified identifier as `text[]`.

use crate::Result;
use errors::{PgError, error, sqlstate};

fn bad(qualname: &[u8], detail: Option<&'static str>) -> PgError {
    let e = error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "string is not a valid identifier: \"%s\"",
        String::from_utf8_lossy(qualname).as_ref()
    );
    match detail {
        Some(d) => e.detail(d, vec![]),
        None => e,
    }
}

pub fn parse_ident(s: &[u8], strict: bool) -> Result<crate::Datum> {
    // scanner_isspace
    let space = |c: u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c);
    let at = |i: usize| s.get(i).copied().unwrap_or(0);
    let mut i = 0;
    while space(at(i)) {
        i += 1;
    }
    let mut parts: Vec<Option<Vec<u8>>> = Vec::new();
    let mut after_dot = false;
    loop {
        let c = at(i);
        if c == b'"' {
            let mut cur = Vec::new();
            i += 1;
            loop {
                let Some(p) = s[i.min(s.len())..].iter().position(|&b| b == b'"') else {
                    return Err(bad(s, Some("String has unclosed double quotes.")));
                };
                cur.extend_from_slice(&s[i..i + p]);
                i += p + 1;
                if at(i) != b'"' {
                    break;
                }
                cur.push(b'"');
                i += 1;
            }
            if cur.is_empty() {
                return Err(bad(s, Some("Quoted identifier must not be empty.")));
            }
            parts.push(Some(cur));
        } else if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 {
            let start = i;
            i += 1;
            while at(i).is_ascii_alphanumeric() || matches!(at(i), b'_' | b'$') || at(i) >= 0x80 {
                i += 1;
            }
            parts.push(Some(s[start..i].to_ascii_lowercase()));
        } else if c == b'.' {
            return Err(bad(s, Some("No valid identifier before \".\".")));
        } else if after_dot {
            return Err(bad(s, Some("No valid identifier after \".\".")));
        } else {
            return Err(bad(s, None));
        }
        while space(at(i)) {
            i += 1;
        }
        if at(i) == b'.' {
            after_dot = true;
            i += 1;
            while space(at(i)) {
                i += 1;
            }
        } else if i >= s.len() {
            break;
        } else {
            if strict {
                return Err(bad(s, None));
            }
            break;
        }
    }
    crate::regexp::text_array(parts)
}
