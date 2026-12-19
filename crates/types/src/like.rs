//! `LIKE`, `ILIKE`, `like_escape` and `similar_to_escape`; matches
//! src/backend/utils/adt/like.c, like_match.c and the SQL-regex translation
//! in regexp.c. Server encoding UTF8, C collation (deterministic).

use crate::Result;
use errors::{error, sqlstate};

#[derive(PartialEq)]
enum Like {
    True,
    False,
    Abort,
}

fn ends_with_escape() -> errors::PgError {
    error!(
        sqlstate::INVALID_ESCAPE_SEQUENCE,
        "LIKE pattern must not end with escape character"
    )
}

/// Advance `t` one character: a byte, or a UTF8 sequence.
fn next_char(t: &[u8], utf8: bool) -> &[u8] {
    let mut i = 1;
    if utf8 {
        while i < t.len() && t[i] & 0xC0 == 0x80 {
            i += 1;
        }
    }
    &t[i..]
}

/// `MatchText`: `utf8` advances wildcards by character (else by byte),
/// `lower` folds ASCII case per byte (`C_IMatchText`).
// ponytail: recursion depth = number of `%` runs in the pattern; upstream's
// check_stack_depth error is not reproduced (add a depth limit if it matters).
fn match_text(t: &[u8], p: &[u8], utf8: bool, lower: bool) -> Result<Like> {
    if !lower && let Some(m) = match_literals(t, p) {
        return Ok(if m { Like::True } else { Like::False });
    }
    match_nd(t, p, utf8, lower, None)
}

/// A pattern of literals between `%`s (no `_`, no escapes), matched by
/// substring search: the first literal a prefix unless a `%` leads, the
/// last a suffix unless one trails, the ones between found leftmost in
/// turn. That is what `MatchText`'s backtracking finds (a leftmost match
/// of each literal leaves the most text for the rest); `None` for other
/// patterns. Byte-wise is character-wise for UTF8: a literal starts with
/// a lead byte, so it only matches at a character boundary.
// matches src/backend/utils/adt/like_match.c MatchText
fn match_literals(mut t: &[u8], p: &[u8]) -> Option<bool> {
    if p.iter().any(|&c| c == b'_' || c == b'\\') {
        return None;
    }
    let mut lits = p.split(|&c| c == b'%');
    let first = lits.next().unwrap_or_default();
    let Some(last) = lits.next_back() else {
        return Some(t == p);
    };
    // (an empty literal: no compare, it is a memcmp call)
    if !first.is_empty() {
        let Some(rest) = t.strip_prefix(first) else {
            return Some(false);
        };
        t = rest;
    }
    if !last.is_empty() {
        let Some(rest) = t.strip_suffix(last) else {
            return Some(false);
        };
        t = rest;
    }
    for lit in lits.filter(|l| !l.is_empty()) {
        match find(t, lit) {
            Some(i) => t = &t[i + lit.len()..],
            None => return Some(false),
        }
    }
    Some(true)
}

/// The bytes of `x` that are zero, as their high bits.
fn zero_bytes(x: u64) -> u64 {
    const LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
    !(((x & LO7) + LO7) | x | LO7)
}

/// The leftmost occurrence of `n` (not empty) in `h`: eight places at a
/// time, those whose first and last bytes both match checked in full.
fn find(h: &[u8], n: &[u8]) -> Option<usize> {
    let k = n.len();
    let ends = h.len().checked_sub(k)? + 1;
    let (f, l) = (
        u64::from_ne_bytes([n[0]; 8]),
        u64::from_ne_bytes([n[k - 1]; 8]),
    );
    let word = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
    let mut i = 0;
    while i + 8 <= ends {
        let mut m = zero_bytes(word(i) ^ f) & zero_bytes(word(i + k - 1) ^ l);
        while m != 0 {
            let j = i + m.trailing_zeros() as usize / 8;
            if &h[j..j + k] == n {
                return Some(j);
            }
            m &= m - 1;
        }
        i += 8;
    }
    (i..ends).find(|&j| &h[j..j + k] == n)
}

/// Equality of two strings under a nondeterministic collation.
pub type CollEq<'a> = &'a dyn Fn(&[u8], &[u8]) -> bool;

/// `MatchText` with `nd` the equality of a nondeterministic collation: the
/// pattern's literal runs (between wildcards) match text substrings the
/// collation finds equal.
fn match_nd(
    mut t: &[u8],
    mut p: &[u8],
    utf8: bool,
    lower: bool,
    nd: Option<CollEq>,
) -> Result<Like> {
    let g = |c: u8| if lower { c.to_ascii_lowercase() } else { c };
    if p == b"%" {
        return Ok(Like::True);
    }
    while !t.is_empty() && !p.is_empty() {
        match p[0] {
            b'%' => {
                p = &p[1..];
                while let Some(&c) = p.first() {
                    if c == b'%' {
                        p = &p[1..];
                    } else if c == b'_' {
                        if t.is_empty() {
                            return Ok(Like::Abort);
                        }
                        t = next_char(t, utf8);
                        p = &p[1..];
                    } else {
                        break;
                    }
                }
                if p.is_empty() {
                    return Ok(Like::True);
                }
                let first = if p[0] == b'\\' {
                    if p.len() < 2 {
                        return Err(ends_with_escape());
                    }
                    g(p[1])
                } else {
                    g(p[0])
                };
                // plain bytes: jump to the next possible match (a continuation byte
                // never equals a first byte, so stepping by byte equals stepping by character)
                if nd.is_none() && (!utf8 || first & 0xC0 != 0x80) {
                    while let Some(i) = t.iter().position(|&c| g(c) == first) {
                        t = &t[i..];
                        let m = match_nd(t, p, utf8, lower, nd)?;
                        if m != Like::False {
                            return Ok(m);
                        }
                        t = &t[1..];
                    }
                    return Ok(Like::Abort);
                }
                while !t.is_empty() {
                    if g(t[0]) == first || nd.is_some() {
                        let m = match_nd(t, p, utf8, lower, nd)?;
                        if m != Like::False {
                            return Ok(m);
                        }
                    }
                    t = next_char(t, utf8);
                }
                return Ok(Like::Abort);
            }
            b'_' => {
                t = next_char(t, utf8);
                p = &p[1..];
                continue;
            }
            _ if let Some(eq) = nd => {
                // the literal run up to the next wildcard, de-escaped
                let (mut sub, mut i) = (Vec::new(), 0);
                while i < p.len() && p[i] != b'_' && p[i] != b'%' {
                    if p[i] == b'\\' {
                        i += 1;
                        if i == p.len() {
                            return Err(ends_with_escape());
                        }
                    }
                    sub.push(p[i]);
                    i += 1;
                }
                let rest = &p[i..];
                if rest.is_empty() {
                    return Ok(if eq(&sub, t) { Like::True } else { Like::False });
                }
                // each successively longer text substring, from empty
                let mut n = 0;
                loop {
                    if eq(&sub, &t[..n]) && match_nd(&t[n..], rest, utf8, lower, nd)? == Like::True
                    {
                        return Ok(Like::True);
                    }
                    if n == t.len() {
                        return Ok(Like::False);
                    }
                    n = t.len() - next_char(&t[n..], utf8).len();
                }
            }
            b'\\' => {
                p = &p[1..];
                if p.is_empty() {
                    return Err(ends_with_escape());
                }
                if g(p[0]) != g(t[0]) {
                    return Ok(Like::False);
                }
            }
            c => {
                if g(c) != g(t[0]) {
                    return Ok(Like::False);
                }
            }
        }
        t = &t[1..];
        p = &p[1..];
    }
    if !t.is_empty() {
        return Ok(Like::False);
    }
    while p.first() == Some(&b'%') {
        p = &p[1..];
    }
    Ok(if p.is_empty() {
        Like::True
    } else {
        Like::Abort
    })
}

/// `textlike` (also `bpcharlike`): `s LIKE pat` in UTF8, by bytes if `bytes`
/// (a SQL_ASCII database).
pub fn textlike(s: &[u8], pat: &[u8], bytes: bool) -> Result<bool> {
    Ok(match_text(s, pat, !bytes, false)? == Like::True)
}

/// `textlike` under a nondeterministic collation with equality `eq`.
pub fn textlike_nd(s: &[u8], pat: &[u8], eq: CollEq) -> Result<bool> {
    Ok(match_nd(s, pat, true, false, Some(eq))? == Like::True)
}

/// `bytealike`: byte-wise.
pub fn bytealike(s: &[u8], pat: &[u8]) -> Result<bool> {
    Ok(match_text(s, pat, false, false)? == Like::True)
}

/// `texticlike`: in the C locale with a multibyte encoding both sides are
/// lowered (ASCII only) and matched as UTF8.
pub fn texticlike(s: &[u8], pat: &[u8], bytes: bool) -> Result<bool> {
    let lo = |x: &[u8]| x.to_ascii_lowercase();
    Ok(match_text(&lo(s), &lo(pat), !bytes, false)? == Like::True)
}

fn invalid_escape_string() -> errors::PgError {
    error!(sqlstate::INVALID_ESCAPE_SEQUENCE, "invalid escape string")
        .hint("Escape string must be empty or one character.", vec![])
}

/// `do_like_escape`: rewrite `pat` to use backslash as its escape.
fn do_like_escape(pat: &[u8], esc: &[u8], utf8: bool) -> Result<Vec<u8>> {
    let mut r = Vec::with_capacity(pat.len() * 2);
    let char_len = |p: &[u8]| p.len() - next_char(p, utf8).len();
    let mut p = pat;
    if esc.is_empty() {
        while !p.is_empty() {
            if p[0] == b'\\' {
                r.push(b'\\');
            }
            let n = char_len(p);
            r.extend_from_slice(&p[..n]);
            p = &p[n..];
        }
        return Ok(r);
    }
    if !next_char(esc, utf8).is_empty() {
        return Err(invalid_escape_string());
    }
    if esc[0] == b'\\' {
        return Ok(pat.to_vec());
    }
    let mut after = false;
    while !p.is_empty() {
        let n = char_len(p);
        if &p[..n] == esc && !after {
            r.push(b'\\');
            after = true;
        } else if p[0] == b'\\' {
            r.push(b'\\');
            if !after {
                r.push(b'\\');
            }
            after = false;
        } else {
            r.extend_from_slice(&p[..n]);
            after = false;
        }
        p = &p[n..];
    }
    Ok(r)
}

/// `like_escape(pattern, escape)`.
pub fn like_escape(pat: &[u8], esc: &[u8], bytes: bool) -> Result<Vec<u8>> {
    do_like_escape(pat, esc, !bytes)
}

/// `like_escape(bytea, bytea)`.
pub fn like_escape_bytea(pat: &[u8], esc: &[u8]) -> Result<Vec<u8>> {
    do_like_escape(pat, esc, false)
}

/// `similar_escape_internal`: translate a SQL `SIMILAR TO` pattern into a
/// POSIX ARE. `esc` is `None` for the default escape `\\`, `Some(b"")` for
/// no escape.
pub fn similar_escape(pat: &[u8], esc: Option<&[u8]>) -> Result<Vec<u8>> {
    let e: Option<&[u8]> = match esc {
        None => Some(b"\\"),
        Some(b"") => None,
        Some(e) => {
            // ponytail: UTF8 characters even in SQL_ASCII (no caller has it)
            if crate::text::mbstrlen(e, false) > 1 {
                return Err(invalid_escape_string());
            }
            Some(e)
        }
    };
    let elen = e.map_or(0, |e| e.len());
    let mut r = Vec::with_capacity(23 + 3 * pat.len());
    r.extend_from_slice(b"^(?:");
    let (mut afterescape, mut nquotes) = (false, 0);
    let (mut bracket_depth, mut charclass_pos) = (0, 0);
    let mut p = pat;
    while let Some(&pchar) = p.first() {
        // Both the escape and this character multibyte: whole characters.
        if elen > 1 {
            let n = p.len() - next_char(p, true).len();
            if n > 1 {
                let ch = &p[..n];
                if afterescape {
                    r.push(b'\\');
                    r.extend_from_slice(ch);
                    afterescape = false;
                } else if e == Some(ch) {
                    afterescape = true;
                } else {
                    r.extend_from_slice(ch);
                }
                p = &p[n..];
                continue;
            }
        }
        if afterescape {
            if pchar == b'"' && bracket_depth < 1 {
                match nquotes {
                    0 => r.extend_from_slice(b"){1,1}?("),
                    1 => r.extend_from_slice(b"){1,1}(?:"),
                    _ => {
                        return Err(error!(
                            sqlstate::INVALID_USE_OF_ESCAPE_CHARACTER,
                            "SQL regular expression may not contain more than two escape-double-quote separators"
                        ));
                    }
                }
                nquotes += 1;
            } else {
                r.extend_from_slice(&[b'\\', pchar]);
                charclass_pos = 3;
            }
            afterescape = false;
        } else if e.is_some_and(|e| e[0] == pchar) {
            afterescape = true;
        } else if bracket_depth > 0 {
            if pchar == b'\\' {
                r.push(b'\\');
            }
            r.push(pchar);
            if pchar == b']' && charclass_pos > 2 {
                bracket_depth -= 1;
            } else if pchar == b'[' {
                bracket_depth += 1;
                charclass_pos = 3;
            } else if pchar == b'^' {
                charclass_pos += 1;
            } else {
                charclass_pos = 3;
            }
        } else {
            match pchar {
                b'[' => {
                    r.push(b'[');
                    bracket_depth = 1;
                    charclass_pos = 1;
                }
                b'%' => r.extend_from_slice(b".*"),
                b'_' => r.push(b'.'),
                b'(' => r.extend_from_slice(b"(?:"),
                b'\\' | b'.' | b'^' | b'$' => r.extend_from_slice(&[b'\\', pchar]),
                _ => r.push(pchar),
            }
        }
        p = &p[1..];
    }
    r.extend_from_slice(b")$");
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like() {
        let l = |s: &str, p: &str| textlike(s.as_bytes(), p.as_bytes(), false).unwrap();
        assert!(l("hawkeye", "h%"));
        assert!(!l("hawkeye", "H%"));
        assert!(l("indio", "_ndio"));
        assert!(l("h%", "h\\%"));
        assert!(!l("ha", "h\\%"));
        assert!(l("é", "_"));
        assert!(l("aéb", "a_b"));
        assert!(l("", "%"));
        assert!(!l("", "_"));
        assert!(!textlike(b"a", b"a\\", false).unwrap());
        let e = textlike(b"ab", b"a\\", false).unwrap_err();
        assert_eq!(
            e.message.render(),
            "LIKE pattern must not end with escape character"
        );
        assert!(texticlike(b"HAWKeye", b"h%E", false).unwrap());
        assert_eq!(like_escape(b"a#%b\\", b"#", false).unwrap(), b"a\\%b\\\\");
        assert_eq!(like_escape(b"a\\b", b"", false).unwrap(), b"a\\\\b");
        assert!(like_escape(b"a", b"ab", false).is_err());
    }

    /// The literal-run search answers as `MatchText` does.
    #[test]
    fn literals_match_text() {
        let texts = [
            "",
            "a",
            "ab",
            "aab",
            "abab",
            "special requests",
            "xspecialyrequestsz",
            "requests special",
            "specialrequests",
            "spec ial requests",
            "ééa",
            "aéé",
            "carefully final deposits detect slyly agai",
            "special special special requests requests special",
        ];
        let pats = [
            "%",
            "%%",
            "a",
            "a%",
            "%a",
            "%a%",
            "a%b",
            "%a%b%",
            "ab%ab",
            "%ab%ab%",
            "%special%requests%",
            "special%",
            "%requests",
            "%é%",
            "é%a",
            "%éa",
            "%%a%%b%%",
            "a%%",
            "%b%a",
            "aab",
            "%x%",
            "%s%s%s%s%s%s%",
            "%requests%special%",
        ];
        for t in texts {
            for p in pats {
                let (t, p) = (t.as_bytes(), p.as_bytes());
                let want = match_nd(t, p, true, false, None).unwrap() == Like::True;
                assert_eq!(match_literals(t, p), Some(want), "{t:?} {p:?}");
            }
        }
        // a longer text: every place in an eight-byte step
        let long = b"0123456789abcdefghijklmnopqrstuvwxyz";
        for i in 0..long.len() {
            for k in 1..=long.len() - i {
                assert_eq!(find(long, &long[i..i + k]), Some(i));
            }
        }
        assert_eq!(find(b"aaab", b"ab"), Some(2));
        assert_eq!(find(b"abc", b"abcd"), None);
    }
}
