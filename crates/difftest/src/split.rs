//! Splits a SQL script into statements the way psql would send them.
//!
//! Uses the `parser` lexer, so `;` inside strings, dollar quotes, quoted
//! identifiers and comments doesn't split. psql-isms handled:
//! - backslash meta-commands (`\set`, `\d`, `\if`, ...) are skipped to the
//!   end of the line and counted; `\g`, `\gset`, `\gx`, `\gexec`, `\gdesc`,
//!   `\crosstabview` end the statement (it is sent without them).
//! - `\;` is a semicolon that doesn't end the statement.
//! - `COPY ... FROM STDIN;` takes the following lines up to `\.` as data.
//!   (`\copy ... from stdin` data lines are skipped with the command.)
//!
//! Not handled: `:var` interpolation and `\if` conditionals (both branches
//! run). Lexer errors (`123abc`, `E'\u12'`, `""`) are skipped over by
//! [`skip_bad`] so a bad literal doesn't swallow the rest of the file; the
//! statement is still sent and both servers report the error.

use parser::{Keyword, Lexer, LexerOptions, TokenKind as T};

#[derive(Clone, Debug, PartialEq)]
pub struct Statement {
    pub sql: String,
    /// 1-based line of the statement's first token.
    pub line: usize,
    /// Data for `COPY ... FROM STDIN`.
    pub copy_data: Option<Vec<u8>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Script {
    pub statements: Vec<Statement>,
    /// Lines of psql meta-commands (and `\copy` data) skipped.
    pub skipped_lines: usize,
}

#[derive(Default)]
struct Pending {
    sql: String,
    start: Option<usize>,
    /// Start of the segment not yet copied into `sql`.
    seg: Option<usize>,
    first: Option<Keyword>,
    prev_from: bool,
    copy_stdin: bool,
}

fn line_end(text: &str, from: usize) -> usize {
    text[from..].find('\n').map_or(text.len(), |i| from + i + 1)
}

pub fn split(text: &str) -> Script {
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let line_of = |off: usize| line_starts.partition_point(|&s| s <= off);
    let mut script = Script::default();
    let mut st = Pending::default();
    let mut pos = 0;
    // Returns where to resume (after COPY data, if any).
    let flush = |st: &mut Pending, end: usize, script: &mut Script| -> usize {
        let p = std::mem::take(st);
        let mut sql = p.sql;
        if let Some(s) = p.seg {
            sql.push_str(&text[s..end]);
        }
        let sql = sql.trim_end().to_string();
        let Some(start) = p.start.filter(|_| !sql.is_empty()) else {
            return end;
        };
        let mut resume = end;
        let mut copy_data = None;
        if p.first == Some(Keyword::COPY) && p.copy_stdin {
            // Data starts on the next line and ends at a `\.` line or EOF.
            let mut data = Vec::new();
            let mut i = line_end(text, end);
            while i < text.len() {
                let e = line_end(text, i);
                let l = &text[i..e];
                i = e;
                if l.trim_end_matches(['\n', '\r']) == "\\." {
                    break;
                }
                data.extend_from_slice(l.as_bytes());
                if !l.ends_with('\n') {
                    data.push(b'\n');
                }
            }
            copy_data = Some(data);
            resume = i;
        }
        script.statements.push(Statement {
            sql,
            line: line_of(start),
            copy_data,
        });
        resume
    };
    'restart: while pos < text.len() {
        let mut lx = Lexer::new(&text[pos..], LexerOptions::default());
        let mut last_end = pos;
        loop {
            let tok = match lx.next_token() {
                Ok(t) => t,
                Err(_) => {
                    let bad = skip_ws(text, last_end);
                    st.start.get_or_insert(bad);
                    st.seg.get_or_insert(bad);
                    pos = skip_bad(text, bad);
                    continue 'restart;
                }
            };
            let (s, e) = (pos + tok.start, pos + tok.end);
            last_end = e;
            match tok.kind {
                T::Eof => break 'restart,
                T::Char('\\') => {
                    if let Some(seg) = st.seg.take() {
                        st.sql.push_str(&text[seg..s]);
                    }
                    if text[e..].starts_with(';') {
                        st.sql.push(';');
                        st.seg = Some(e + 1);
                        pos = e + 1;
                        continue 'restart;
                    }
                    let eol = line_end(text, s);
                    let cmd = text[e..eol].trim();
                    let name = cmd.split_whitespace().next().unwrap_or("");
                    script.skipped_lines += 1;
                    pos = eol;
                    if name.starts_with('g') || name == "crosstabview" {
                        flush(&mut st, s, &mut script);
                    } else if name == "copy" && cmd.to_ascii_lowercase().contains("stdin") {
                        // \copy ... from stdin: skip its data too.
                        while pos < text.len() {
                            let e = line_end(text, pos);
                            script.skipped_lines += 1;
                            let done = text[pos..e].trim_end() == "\\.";
                            pos = e;
                            if done {
                                break;
                            }
                        }
                    }
                    // Keep the line break the meta-command line stood for.
                    if st.start.is_some() {
                        st.seg = Some(pos);
                    }
                    continue 'restart;
                }
                T::Char(';') => {
                    if st.start.is_some() {
                        st.seg.get_or_insert(s);
                        let resume = flush(&mut st, e, &mut script);
                        if resume != e {
                            pos = resume;
                            continue 'restart;
                        }
                    }
                }
                ref k => {
                    let kw = match k {
                        T::Keyword(kw) => Some(*kw),
                        _ => None,
                    };
                    if st.start.is_none() {
                        st.first = kw;
                    }
                    st.start.get_or_insert(s);
                    st.seg.get_or_insert(s);
                    if st.prev_from && kw == Some(Keyword::STDIN) {
                        st.copy_stdin = true;
                    }
                    st.prev_from = kw == Some(Keyword::FROM);
                }
            }
        }
    }
    flush(&mut st, text.len(), &mut script);
    script
}

/// Skips whitespace and `--` comments (the lexer's error is at the next token).
fn skip_ws(text: &str, mut i: usize) -> usize {
    let b = text.as_bytes();
    loop {
        match b.get(i) {
            Some(c) if c.is_ascii_whitespace() => i += 1,
            Some(b'-') if b.get(i + 1) == Some(&b'-') => i = line_end(text, i),
            _ => return i,
        }
    }
}

/// End of the bad token at `i`, scanned loosely: a quoted string or
/// identifier to its closing quote, a number/parameter/word to the end of
/// its run of word characters, else one character.
fn skip_bad(text: &str, i: usize) -> usize {
    let b = text.as_bytes();
    let at = |k: usize| b.get(k).copied().unwrap_or(0);
    let mut k = i;
    // Literal prefixes: E'', B'', X'', N'', U&'', U&"".
    let escapes = matches!(at(k), b'e' | b'E') && at(k + 1) == b'\'';
    if matches!(at(k), b'e' | b'E' | b'b' | b'B' | b'x' | b'X' | b'n' | b'N') && at(k + 1) == b'\''
    {
        k += 1;
    } else if matches!(at(k), b'u' | b'U') && at(k + 1) == b'&' && matches!(at(k + 2), b'\'' | b'"')
    {
        k += 2;
    }
    let q = at(k);
    if q == b'\'' || q == b'"' {
        k += 1;
        while k < b.len() {
            match at(k) {
                b'\\' if escapes => k += 2,
                c if c == q && at(k + 1) == q => k += 2,
                c if c == q => return k + 1,
                _ => k += 1,
            }
        }
        return b.len();
    }
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'.' || c == b'$';
    if word(q) {
        while k < b.len() && word(at(k)) {
            k += 1;
        }
        return k;
    }
    i + text[i..].chars().next().map_or(1, char::len_utf8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_like_psql() {
        let text = "select 1; select ';' -- x;y\n, $f$a;b$f$ /* c; */;\n\
                    \\set x 1\nselect 2 \\gset\n\
                    select 3 \\; select 4;\n\
                    copy t from stdin;\n1\t2\n\\.\n\
                    select 123abc; select \"\" from t; select E'\\u12;' ;\n\
                    select 5\n\\echo mid-statement\nfrom t\n\\echo eof\n";
        let s = split(text);
        let sql: Vec<&str> = s.statements.iter().map(|s| s.sql.as_str()).collect();
        assert_eq!(
            sql,
            [
                "select 1;",
                "select ';' -- x;y\n, $f$a;b$f$ /* c; */;",
                "select 2",
                "select 3 ; select 4;",
                "copy t from stdin;",
                "select 123abc;",
                "select \"\" from t;",
                "select E'\\u12;' ;",
                "select 5\nfrom t",
            ]
        );
        assert_eq!(s.skipped_lines, 4);
        assert_eq!(s.statements[4].copy_data.as_deref(), Some(&b"1\t2\n"[..]));
        let lines: Vec<usize> = s.statements.iter().map(|s| s.line).collect();
        assert_eq!(lines, [1, 1, 4, 5, 6, 9, 9, 9, 10]);
    }
}
