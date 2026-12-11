//! `synchronous_standby_names` (src/backend/replication/syncrep_gram.y,
//! syncrep_scanner.l): `[FIRST] n (name, ...)`, `ANY n (name, ...)` or a
//! plain list (priority, one standby).

/// A parsed `synchronous_standby_names` (`SyncRepConfigData`).
#[derive(Clone, Debug, PartialEq)]
pub struct SyncRepConfig {
    pub num_sync: i32,
    /// `SYNC_REP_QUORUM` (ANY), else `SYNC_REP_PRIORITY`.
    pub quorum: bool,
    pub members: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tok {
    Any,
    First,
    Name,
    Num,
    Comma,
    Open,
    Close,
    Junk,
}

fn ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c >= 0x80 || c == b'_'
}

/// The tokens with their text; Err: the scanner's error message.
fn lex(s: &str) -> Result<Vec<(Tok, String)>, String> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            i += 1;
        } else if c == b'"' {
            let mut name = Vec::new();
            i += 1;
            loop {
                match (b.get(i), b.get(i + 1)) {
                    (None, _) => {
                        return Err("unterminated quoted identifier at end of input".into());
                    }
                    (Some(b'"'), Some(b'"')) => {
                        name.push(b'"');
                        i += 2;
                    }
                    (Some(b'"'), _) => {
                        i += 1;
                        break;
                    }
                    (Some(&x), _) => {
                        name.push(x);
                        i += 1;
                    }
                }
            }
            out.push((Tok::Name, String::from_utf8_lossy(&name).into_owned()));
        } else if ident_start(c) {
            let st = i;
            while i < b.len() && (ident_start(b[i]) || b[i].is_ascii_digit() || b[i] == b'$') {
                i += 1;
            }
            let w = &s[st..i];
            let t = if w.eq_ignore_ascii_case("any") {
                Tok::Any
            } else if w.eq_ignore_ascii_case("first") {
                Tok::First
            } else {
                Tok::Name
            };
            out.push((t, w.to_string()));
        } else if c.is_ascii_digit() {
            let st = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            out.push((Tok::Num, s[st..i].to_string()));
        } else {
            let t = match c {
                b'*' => Tok::Name,
                b',' => Tok::Comma,
                b'(' => Tok::Open,
                b')' => Tok::Close,
                _ => Tok::Junk,
            };
            let len = s[i..].chars().next().map_or(1, char::len_utf8);
            out.push((t, s[i..i + len].to_string()));
            i += len;
        }
    }
    Ok(out)
}

/// `syncrep_yyparse`; Err: the detail of the syntax error.
pub fn parse(s: &str) -> Result<SyncRepConfig, String> {
    let toks = lex(s)?;
    let at = |i: usize| match toks.get(i) {
        Some((_, t)) => format!("syntax error at or near \"{t}\""),
        None => "syntax error at end of input".into(),
    };
    let tok = |i: usize| toks.get(i).map(|t| t.0);
    let (mut i, num, quorum) = match (tok(0), tok(1)) {
        (Some(Tok::Any | Tok::First), Some(Tok::Num)) => {
            (2, Some(&toks[1].1), tok(0) == Some(Tok::Any))
        }
        (Some(Tok::Any | Tok::First), _) => return Err(at(1)),
        (Some(Tok::Num), Some(Tok::Open)) => (1, Some(&toks[0].1), false),
        _ => (0, None, false),
    };
    if num.is_some() {
        if tok(i) != Some(Tok::Open) {
            return Err(at(i));
        }
        i += 1;
    }
    let mut members = Vec::new();
    loop {
        match tok(i) {
            Some(Tok::Name | Tok::Num) => members.push(toks[i].1.clone()),
            _ => return Err(at(i)),
        }
        i += 1;
        if tok(i) != Some(Tok::Comma) {
            break;
        }
        i += 1;
    }
    if num.is_some() {
        if tok(i) != Some(Tok::Close) {
            return Err(at(i));
        }
        i += 1;
    }
    if i < toks.len() {
        return Err(at(i));
    }
    Ok(SyncRepConfig {
        // atoi
        num_sync: num.map_or(1, |n| n.parse().unwrap_or(i32::MAX)),
        quorum,
        members,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syncrep_grammar() {
        let ok = |s: &str| parse(s).map(|c| (c.num_sync, c.quorum, c.members.join("|")));
        assert_eq!(ok("s1, s2"), Ok((1, false, "s1|s2".into())));
        assert_eq!(ok("2(s1, \"S 2\", *)"), Ok((2, false, "s1|S 2|*".into())));
        assert_eq!(ok("FIRST 1 (s1)"), Ok((1, false, "s1".into())));
        assert_eq!(ok("any 2 (a,b,c)"), Ok((2, true, "a|b|c".into())));
        assert_eq!(ok("anyone"), Ok((1, false, "anyone".into())));
        assert_eq!(ok("0 (s1)").map(|c| c.0), Ok(0));
        assert_eq!(ok("1 2"), Err("syntax error at or near \"2\"".into()));
        assert_eq!(ok("FIRST (a)"), Err("syntax error at or near \"(\"".into()));
        assert_eq!(ok("2 (a"), Err("syntax error at end of input".into()));
        assert_eq!(ok("a;"), Err("syntax error at or near \";\"".into()));
        assert_eq!(
            ok("\"a"),
            Err("unterminated quoted identifier at end of input".into())
        );
    }
}
