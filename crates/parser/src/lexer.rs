//! The core SQL lexer. Matches `src/backend/parser/scan.l` (flex's longest-match,
//! first-rule-wins semantics, hand-coded per rule) and `scansup.c`.
//!
//! Assumes the server encoding is UTF8 (the input is a `&str`), so identifiers
//! fold only ASCII `A`-`Z`, like `downcase_identifier` does for multibyte encodings.

use crate::keywords::Keyword;
use errors::{Msg, PgError, Result, args, error, report, sqlstate};

/// Upstream's NAMEDATALEN; identifiers are truncated to `NAMEDATALEN - 1` bytes.
pub const NAMEDATALEN: usize = 64;

/// What a token is, with its semantic value (upstream's token number + `core_YYSTYPE`).
#[derive(Clone, Debug, PartialEq)]
pub enum TokenKind {
    /// Identifier: downcased (unless quoted) and truncated.
    Ident(String),
    /// `U&"..."` before Unicode de-escaping. Only from [`Lexer`]; [`crate::TokenStream`]
    /// turns it into `Ident`.
    UIdent(String),
    /// Numeric literal kept as text: has a `.` or exponent, or doesn't fit in `i32`.
    FConst(String),
    /// String literal, escapes already processed.
    SConst(String),
    /// `U&'...'` before Unicode de-escaping. Only from [`Lexer`]; [`crate::TokenStream`]
    /// turns it into `SConst`.
    UsConst(String),
    /// `B'...'`: the contents prefixed with `b` (as upstream does for bit_in).
    BConst(String),
    /// `X'...'`: the contents prefixed with `x`.
    XConst(String),
    /// Generic multi-character operator.
    Op(String),
    IConst(i32),
    /// `$n`.
    Param(i32),
    /// `::`
    Typecast,
    /// `..`
    DotDot,
    /// `:=`
    ColonEquals,
    /// `=>`
    EqualsGreater,
    /// `<=`
    LessEquals,
    /// `>=`
    GreaterEquals,
    /// `<>` or `!=`
    NotEquals,
    /// A single-character token: one of `,()[].;:+-*/%^<>=`, or any other
    /// character no rule matches (e.g. `{`, `\`, a lone `$`).
    Char(char),
    Keyword(Keyword),
    /// Lookahead tokens made by [`crate::TokenStream`] (parser.c base_yylex).
    FormatLa,
    NotLa,
    NullsLa,
    WithLa,
    WithoutLa,
    /// End of input. `start == end == sql.len()`.
    Eof,
}

/// A token and its byte span in the query. `sql[start..end]` is the token's text
/// (for a merged `U&'...' UESCAPE '!'`, the whole sequence).
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub start: usize,
    pub end: usize,
}

/// The `backslash_quote` GUC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackslashQuote {
    Off,
    On,
    #[default]
    SafeEncoding,
}

/// Session settings the lexer reads. Not here: `standard_conforming_strings`,
/// which Postgres 19 only allows to be on (`check_standard_conforming_strings`
/// rejects off: "non-standard string literals are not supported"), and
/// `escape_string_warning`, which 19 no longer has. scan.l has no code for either.
#[derive(Clone, Copy, Debug, Default)]
pub struct LexerOptions {
    pub backslash_quote: BackslashQuote,
    /// The client encoding is client-only (SJIS, BIG5, GBK, UHC, GB18030):
    /// `PG_ENCODING_IS_CLIENT_ONLY(pg_get_client_encoding())`.
    pub client_only_encoding: bool,
    /// The server encoding, when text is stored in another than UTF8
    /// (P1-346b): escaped bytes (`\xE9`) are its characters, and Unicode
    /// escapes must exist in it (`pg_unicode_to_server`).
    pub server_encoding: Option<ServerEncoding>,
}

/// See [`LexerOptions::server_encoding`].
#[derive(Clone, Copy, Debug)]
pub struct ServerEncoding {
    pub name: &'static str,
    /// Each byte is a character.
    pub single_byte: bool,
    /// Bytes of the encoding to UTF8.
    pub to_utf8: fn(&str, &[u8]) -> Result<Vec<u8>>,
    /// UTF8 to the encoding.
    pub from_utf8: fn(&str, &[u8]) -> Result<Vec<u8>>,
}

impl ServerEncoding {
    /// `pg_unicode_to_server`'s check of the UTF8 character `ch`.
    pub(crate) fn check(enc: Option<ServerEncoding>, ch: char) -> Result<()> {
        match enc {
            Some(e) if !ch.is_ascii() => {
                (e.from_utf8)(e.name, ch.encode_utf8(&mut [0; 4]).as_bytes()).map(drop)
            }
            _ => Ok(()),
        }
    }
}

/// The core lexer (upstream's `core_yylex`). Most callers want [`crate::TokenStream`].
pub struct Lexer<'a> {
    sql: &'a str,
    pos: usize,
    opts: LexerOptions,
    notices: Vec<PgError>,
    /// Start in the literal being scanned of a run of byte escapes of a
    /// multibyte server encoding (`usize::MAX`: none), see `flush_raw`.
    raw_run: std::cell::Cell<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Quote {
    Plain,
    Extended,
    Unicode,
    Bit,
    Hex,
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C)
}
fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_' || c >= 0x80
}
fn is_ident_cont(c: u8) -> bool {
    is_ident_start(c) || c.is_ascii_digit() || c == b'$'
}
fn is_dolq_cont(c: u8) -> bool {
    is_ident_start(c) || c.is_ascii_digit()
}
fn is_op_char(c: u8) -> bool {
    // (a match, not `contains`: that is a memchr call per character)
    matches!(
        c,
        b'~' | b'!'
            | b'@'
            | b'#'
            | b'^'
            | b'&'
            | b'|'
            | b'`'
            | b'?'
            | b'+'
            | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'<'
            | b'>'
            | b'='
    )
}
fn is_self(c: u8) -> bool {
    matches!(
        c,
        b',' | b'('
            | b')'
            | b'['
            | b']'
            | b'.'
            | b';'
            | b':'
            | b'+'
            | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'^'
            | b'<'
            | b'>'
            | b'='
    )
}

pub(crate) fn is_surrogate_first(c: u32) -> bool {
    (0xD800..=0xDBFF).contains(&c)
}
pub(crate) fn is_surrogate_second(c: u32) -> bool {
    (0xDC00..=0xDFFF).contains(&c)
}
pub(crate) fn surrogate_pair(first: u32, second: u32) -> u32 {
    ((first & 0x3FF) << 10) + 0x10000 + (second & 0x3FF)
}

/// 1-based character position of byte offset `loc`, as upstream's
/// `scanner_errposition` (`pg_mbstrlen_with_len(scanbuf, loc) + 1`). An offset
/// inside a character counts that character, like pg_mbstrlen_with_len.
pub fn char_position(sql: &str, loc: usize) -> u32 {
    // (`chars().count()` of a prefix is the fast count)
    let n = match sql.get(..loc) {
        Some(head) => head.chars().count(),
        None => sql.char_indices().take_while(|&(i, _)| i < loc).count(),
    };
    (n + 1) as u32
}

/// `scanner_yyerror`: `"<msg> at or near \"<text>\""`, or `"<msg> at end of input"`,
/// with the cursor at `start`. `sql[start..end]` is the text upstream prints: from the
/// error location to the end of the last thing the lexer matched (for a grammar
/// error at a token, that token's `start..end`).
pub fn scanner_yyerror(sql: &str, msg: &'static str, start: usize, end: usize) -> PgError {
    let err = match sql.get(start..end) {
        Some(near) if !near.is_empty() => {
            error!(
                sqlstate::SYNTAX_ERROR,
                "%s at or near \"%s\"",
                Msg::new(msg),
                near
            )
        }
        _ => error!(sqlstate::SYNTAX_ERROR, "%s at end of input", Msg::new(msg)),
    };
    err.position(char_position(sql, start))
}

/// Byte length of a UTF-8 sequence from its first byte (`pg_utf_mblen`).
fn utf8_mblen(c: u8) -> usize {
    match c {
        _ if c & 0x80 == 0 => 1,
        _ if c & 0xE0 == 0xC0 => 2,
        _ if c & 0xF0 == 0xE0 => 3,
        _ if c & 0xF8 == 0xF0 => 4,
        _ => 1,
    }
}

/// `pg_verifymbstr` for UTF8: reject NULs and invalid sequences.
// matches src/backend/utils/mb/mbutils.c pg_verify_mbstr_len / report_invalid_encoding
fn verify_utf8(lit: &[u8], enc: &str) -> Result<()> {
    let nul = lit.iter().position(|&b| b == 0);
    let bad = match std::str::from_utf8(lit) {
        Ok(_) => nul,
        Err(e) => Some(nul.map_or(e.valid_up_to(), |n| n.min(e.valid_up_to()))),
    };
    let Some(i) = bad else { return Ok(()) };
    let rest = &lit[i..];
    let len = utf8_mblen(rest[0]).min(rest.len()).min(8);
    // SQL_ASCII has no check of its own: bytes that are not UTF8 fail in the
    // conversion to the client's
    let enc = if enc == "SQL_ASCII" && rest[0] != 0 {
        "UTF8"
    } else {
        enc
    };
    let bytes: Vec<String> = rest[..len].iter().map(|b| format!("0x{b:02x}")).collect();
    Err(error!(
        sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
        "invalid byte sequence for encoding \"%s\": %s",
        enc,
        bytes.join(" ")
    ))
}

fn into_string(v: Vec<u8>) -> String {
    // Always valid by construction (or verified); lossy only to stay panic-free.
    String::from_utf8(v).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

impl<'a> Lexer<'a> {
    pub fn new(sql: &'a str, opts: LexerOptions) -> Lexer<'a> {
        // Upstream scans a C string: it ends at the first NUL.
        let sql = &sql[..sql.find('\0').unwrap_or(sql.len())];
        Lexer {
            sql,
            pos: 0,
            opts,
            notices: Vec::new(),
            raw_run: std::cell::Cell::new(usize::MAX),
        }
    }

    /// The query text being scanned (cut at the first NUL, if any).
    pub fn sql(&self) -> &'a str {
        self.sql
    }

    /// NOTICEs raised so far (identifier truncation), oldest first. Upstream sends
    /// these as they happen, so callers should send them even if lexing later fails.
    pub fn take_notices(&mut self) -> Vec<PgError> {
        std::mem::take(&mut self.notices)
    }

    fn at(&self, i: usize) -> u8 {
        self.sql.as_bytes().get(i).copied().unwrap_or(0)
    }

    fn yyerror(&self, msg: &'static str, start: usize, end: usize) -> PgError {
        scanner_yyerror(self.sql, msg, start, end)
    }

    fn find(&self, from: usize, pred: impl Fn(u8) -> bool) -> usize {
        let b = self.sql.as_bytes();
        b[from..]
            .iter()
            .position(|&c| pred(c))
            .map_or(b.len(), |i| from + i)
    }

    /// Next token. Returns `Eof` at the end, repeatedly.
    pub fn next_token(&mut self) -> Result<Token> {
        self.skip_whitespace()?;
        let start = self.pos;
        if start >= self.sql.len() {
            return Ok(Token {
                kind: TokenKind::Eof,
                start,
                end: start,
            });
        }
        let (c, c1) = (self.at(start), self.at(start + 1));
        let (kind, len) = match c {
            b'b' | b'B' if c1 == b'\'' => return self.quoted(start, Quote::Bit),
            b'x' | b'X' if c1 == b'\'' => return self.quoted(start, Quote::Hex),
            // {xnstart}: return NCHAR for the "n" only; the string is lexed next.
            b'n' | b'N' if c1 == b'\'' => (TokenKind::Keyword(Keyword::NCHAR), 1),
            b'e' | b'E' if c1 == b'\'' => return self.quoted(start, Quote::Extended),
            b'u' | b'U' if c1 == b'&' => match self.at(start + 2) {
                b'\'' => return self.quoted(start, Quote::Unicode),
                b'"' => return self.quoted_ident(start, true),
                // {xufailed}: the "u" alone is an identifier.
                _ => (TokenKind::Ident("u".into()), 1),
            },
            b'\'' => return self.quoted(start, Quote::Plain),
            b'"' => return self.quoted_ident(start, false),
            b'$' => return self.dollar(start),
            b'0'..=b'9' => return self.number(start),
            b'.' if c1.is_ascii_digit() => return self.number(start),
            b'.' if c1 == b'.' => (TokenKind::DotDot, 2),
            b':' if c1 == b':' => (TokenKind::Typecast, 2),
            b':' if c1 == b'=' => (TokenKind::ColonEquals, 2),
            _ if is_op_char(c) => return self.operator(start),
            _ if is_ident_start(c) => return self.identifier(start),
            // {self} and {other}. Non-ASCII bytes always start identifiers.
            _ => (TokenKind::Char(c as char), 1),
        };
        self.pos = start + len;
        Ok(Token {
            kind,
            start,
            end: self.pos,
        })
    }

    /// {whitespace}: spaces, `--` comments, and `/* */` comments (which nest).
    fn skip_whitespace(&mut self) -> Result<()> {
        loop {
            match self.at(self.pos) {
                c if is_space(c) => self.pos += 1,
                b'-' if self.at(self.pos + 1) == b'-' => {
                    self.pos = self.find(self.pos, |c| c == b'\n' || c == b'\r')
                }
                b'/' if self.at(self.pos + 1) == b'*' => self.comment()?,
                _ => return Ok(()),
            }
        }
    }

    /// <xc>: C-style comment, nested.
    fn comment(&mut self) -> Result<()> {
        let start = self.pos;
        let mut depth = 0;
        let mut i = start + 2;
        loop {
            match self.at(i) {
                0 => return Err(self.yyerror("unterminated /* comment", start, self.sql.len())),
                b'/' if self.at(i + 1) == b'*' => {
                    depth += 1;
                    i += 2;
                }
                b'*' => {
                    while self.at(i) == b'*' {
                        i += 1;
                    }
                    if self.at(i) == b'/' {
                        i += 1;
                        if depth == 0 {
                            self.pos = i;
                            return Ok(());
                        }
                        depth -= 1;
                    }
                }
                _ => i += 1,
            }
        }
    }

    /// <xq>, <xe>, <xus>, <xb>, <xh> and the <xqs> continuation lookahead.
    fn quoted(&mut self, start: usize, q: Quote) -> Result<Token> {
        let mut lit: Vec<u8> = match q {
            Quote::Bit => vec![b'b'],
            Quote::Hex => vec![b'x'],
            _ => Vec::new(),
        };
        let mut saw_non_ascii = false;
        self.pos = start
            + match q {
                Quote::Plain => 1,
                Quote::Unicode => 3,
                _ => 2,
            };
        let end = loop {
            match q {
                Quote::Bit | Quote::Hex => {
                    let close = self.find(self.pos, |c| c == b'\'');
                    if close == self.sql.len() {
                        let msg = if q == Quote::Bit {
                            "unterminated bit string literal"
                        } else {
                            "unterminated hexadecimal string literal"
                        };
                        return Err(self.yyerror(msg, start, close));
                    }
                    lit.extend_from_slice(&self.sql.as_bytes()[self.pos..close]);
                    self.pos = close + 1;
                }
                _ => self.quoted_body(start, &mut lit, q == Quote::Extended, &mut saw_non_ascii)?,
            }
            let end = self.pos;
            match self.quote_continue(end) {
                Some(p) => self.pos = p,
                None => break end,
            }
        };
        if saw_non_ascii {
            verify_utf8(&lit, self.opts.server_encoding.map_or("UTF8", |e| e.name))?;
        }
        let s = into_string(lit);
        let kind = match q {
            Quote::Bit => TokenKind::BConst(s),
            Quote::Hex => TokenKind::XConst(s),
            Quote::Unicode => TokenKind::UsConst(s),
            Quote::Plain | Quote::Extended => TokenKind::SConst(s),
        };
        Ok(Token { kind, start, end })
    }

    /// Scan up to and including the closing quote. `extended`: an E'' string, which
    /// processes backslash escapes.
    fn quoted_body(
        &mut self,
        start: usize,
        lit: &mut Vec<u8>,
        extended: bool,
        saw_non_ascii: &mut bool,
    ) -> Result<()> {
        loop {
            let p = self.pos;
            let byte_escape = extended
                && self.at(p) == b'\\'
                && (matches!(self.at(p + 1), b'0'..=b'7')
                    || (self.at(p + 1) == b'x' && self.at(p + 2).is_ascii_hexdigit()));
            if !byte_escape {
                self.flush_raw(lit)?;
            }
            match self.at(p) {
                0 => return Err(self.yyerror("unterminated quoted string", start, self.sql.len())),
                b'\'' if self.at(p + 1) == b'\'' => {
                    lit.push(b'\'');
                    self.pos = p + 2;
                }
                b'\'' => {
                    self.pos = p + 1;
                    return Ok(());
                }
                b'\\' if extended => self.escape(start, lit, saw_non_ascii)?,
                _ => {
                    self.pos = self.find(p, |c| c == b'\'' || (extended && c == b'\\'));
                    lit.extend_from_slice(&self.sql.as_bytes()[p..self.pos]);
                }
            }
        }
    }

    /// One backslash escape in an E'' string (self.pos is at the backslash).
    fn escape(&mut self, start: usize, lit: &mut Vec<u8>, saw_non_ascii: &mut bool) -> Result<()> {
        let p = self.pos;
        let n = self.at(p + 1);
        match n {
            // <xe>. : a backslash just before the end of input.
            0 => {
                lit.push(b'\\');
                self.pos = p + 1;
            }
            b'u' | b'U' => {
                let c = self.unicode_escape(p)?;
                if is_surrogate_first(c) {
                    // <xeu>: the next thing must be the second half of the pair.
                    let q = self.pos;
                    if self.at(q) == b'\\' && matches!(self.at(q + 1), b'u' | b'U') {
                        let c2 = self.unicode_escape(q)?;
                        if !is_surrogate_second(c2) {
                            return Err(self.yyerror(
                                "invalid Unicode surrogate pair",
                                q,
                                self.pos,
                            ));
                        }
                        self.add_unicode(lit, surrogate_pair(c, c2), q)?;
                    } else {
                        // <xeu>. | <xeu>\n | <xeu><<EOF>>. Upstream's "near" text is the
                        // one byte; we take the whole character to keep it valid UTF-8.
                        let end = self.sql[q..]
                            .chars()
                            .next()
                            .map_or(q, |ch| q + ch.len_utf8());
                        return Err(self.yyerror("invalid Unicode surrogate pair", q, end));
                    }
                } else if is_surrogate_second(c) {
                    return Err(self.yyerror("invalid Unicode surrogate pair", p, self.pos));
                } else {
                    self.add_unicode(lit, c, p)?;
                }
            }
            // {xeoctesc}: up to 3 octal digits, value truncated to a byte.
            b'0'..=b'7' => {
                let mut i = p + 1;
                let mut v: u32 = 0;
                while i < p + 4 && matches!(self.at(i), b'0'..=b'7') {
                    v = v * 8 + (self.at(i) - b'0') as u32;
                    i += 1;
                }
                self.push_byte_escape(lit, v as u8, saw_non_ascii);
                self.pos = i;
            }
            // {xehexesc}: \x and 1 or 2 hex digits.
            b'x' if self.at(p + 2).is_ascii_hexdigit() => {
                let mut i = p + 2;
                let mut v: u32 = 0;
                while i < p + 4 && self.at(i).is_ascii_hexdigit() {
                    v = v * 16 + (self.at(i) as char).to_digit(16).unwrap_or(0);
                    i += 1;
                }
                self.push_byte_escape(lit, v as u8, saw_non_ascii);
                self.pos = i;
            }
            // {xeescape}: backslash and any one byte.
            _ => {
                if n == b'\''
                    && (self.opts.backslash_quote == BackslashQuote::Off
                        || (self.opts.backslash_quote == BackslashQuote::SafeEncoding
                            && self.opts.client_only_encoding))
                {
                    return Err(error!(
                        sqlstate::NONSTANDARD_USE_OF_ESCAPE_CHARACTER,
                        "unsafe use of \\' in a string literal"
                    )
                    .hint("Use '' to write quotes in strings. \\' is insecure in client-only encodings.", args![])
                    .position(char_position(self.sql, start)));
                }
                // matches scan.l unescape_single_char
                lit.push(match n {
                    b'b' => 0x08,
                    b'f' => 0x0C,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'v' => 0x0B,
                    _ => {
                        if n >= 0x80 {
                            *saw_non_ascii = true;
                        }
                        n
                    }
                });
                self.pos = p + 2;
            }
        }
        Ok(())
    }

    pub(crate) fn server_encoding(&self) -> Option<ServerEncoding> {
        self.opts.server_encoding
    }

    /// The run of escaped bytes of a multibyte server encoding at the end of
    /// `lit` as UTF8 (stock's pg_verifymbstr on the literal).
    fn flush_raw(&self, lit: &mut Vec<u8>) -> Result<()> {
        let from = self.raw_run.replace(usize::MAX);
        if let (true, Some(e)) = (from != usize::MAX, self.opts.server_encoding) {
            let u = (e.to_utf8)(e.name, &lit[from..])?;
            lit.truncate(from);
            lit.extend_from_slice(&u);
        }
        Ok(())
    }

    fn push_byte_escape(&self, lit: &mut Vec<u8>, v: u8, saw_non_ascii: &mut bool) {
        // ponytail: bytes undefined in a single-byte server encoding stay raw
        if v >= 0x80
            && self
                .opts
                .server_encoding
                .is_some_and(|e| !e.single_byte && e.name != "SQL_ASCII")
        {
            if self.raw_run.get() == usize::MAX {
                self.raw_run.set(lit.len());
            }
            lit.push(v);
            *saw_non_ascii = true;
            return;
        }
        if let Some(e) = self
            .opts
            .server_encoding
            .filter(|e| e.single_byte && v >= 0x80)
            && let Ok(u) = (e.to_utf8)(e.name, &[v])
        {
            lit.extend_from_slice(&u);
            *saw_non_ascii = true;
            return;
        }
        lit.push(v);
        if v == 0 || v >= 0x80 {
            *saw_non_ascii = true;
        }
    }

    /// {xeunicode} `\uXXXX` / `\UXXXXXXXX` at `p`, or the {xeunicodefail} error.
    fn unicode_escape(&mut self, p: usize) -> Result<u32> {
        let want = if self.at(p + 1) == b'u' { 4 } else { 8 };
        let digits = &self.sql.as_bytes()[p + 2..];
        if digits.len() < want || !digits[..want].iter().all(u8::is_ascii_hexdigit) {
            return Err(
                error!(sqlstate::INVALID_ESCAPE_SEQUENCE, "invalid Unicode escape")
                    .hint("Unicode escapes must be \\uXXXX or \\UXXXXXXXX.", args![])
                    .position(char_position(self.sql, p)),
            );
        }
        self.pos = p + 2 + want;
        Ok(digits[..want]
            .iter()
            .fold(0, |v, &d| v * 16 + (d as char).to_digit(16).unwrap_or(0)))
    }

    /// scan.l addunicode; `p` is the escape's start (the error cursor).
    fn add_unicode(&self, lit: &mut Vec<u8>, c: u32, p: usize) -> Result<()> {
        match char::from_u32(c).filter(|_| c != 0) {
            Some(ch) => {
                ServerEncoding::check(self.opts.server_encoding, ch)?;
                lit.extend_from_slice(ch.encode_utf8(&mut [0; 4]).as_bytes());
                Ok(())
            }
            None => Err(self.yyerror("invalid Unicode escape value", p, self.pos)),
        }
    }

    /// <xqs>{quotecontinue}: whitespace containing a newline, then a quote. Returns the
    /// position after that quote.
    fn quote_continue(&self, mut i: usize) -> Option<usize> {
        let mut newline = false;
        loop {
            match self.at(i) {
                b' ' | b'\t' | 0x0B | 0x0C => i += 1,
                b'\n' | b'\r' => {
                    newline = true;
                    i += 1;
                }
                b'-' if self.at(i + 1) == b'-' => i = self.find(i, |c| c == b'\n' || c == b'\r'),
                b'\'' if newline => return Some(i + 1),
                _ => return None,
            }
        }
    }

    /// <xd> / <xui>: `"..."` or `U&"..."`.
    fn quoted_ident(&mut self, start: usize, unicode: bool) -> Result<Token> {
        let mut s = String::new();
        let mut p = start + if unicode { 3 } else { 1 };
        loop {
            match self.at(p) {
                0 => {
                    return Err(self.yyerror(
                        "unterminated quoted identifier",
                        start,
                        self.sql.len(),
                    ));
                }
                b'"' if self.at(p + 1) == b'"' => {
                    s.push('"');
                    p += 2;
                }
                b'"' => {
                    p += 1;
                    break;
                }
                _ => {
                    let e = self.find(p, |c| c == b'"');
                    s.push_str(&self.sql[p..e]);
                    p = e;
                }
            }
        }
        self.pos = p;
        if s.is_empty() {
            return Err(self.yyerror("zero-length delimited identifier", start, p));
        }
        let kind = if unicode {
            // Truncated after de-escaping, in TokenStream.
            TokenKind::UIdent(s)
        } else {
            self.truncate_identifier(&mut s);
            TokenKind::Ident(s)
        };
        Ok(Token {
            kind,
            start,
            end: p,
        })
    }

    /// `$`: {param}, {param_junk}, {dolqdelim} (dollar quoting), {dolqfailed}, {other}.
    fn dollar(&mut self, start: usize) -> Result<Token> {
        if self.at(start + 1).is_ascii_digit() {
            let d = self.find(start + 1, |c| !c.is_ascii_digit());
            if is_ident_start(self.at(d)) {
                let e = self.find(d, |c| !is_ident_cont(c));
                return Err(self.yyerror("trailing junk after parameter", start, e));
            }
            let n = self.sql[start + 1..d]
                .parse::<i32>()
                .map_err(|_| self.yyerror("parameter number too large", start, d))?;
            self.pos = d;
            return Ok(Token {
                kind: TokenKind::Param(n),
                start,
                end: d,
            });
        }
        let Some(open_end) = self.dolq_delim(start) else {
            // {dolqfailed} or {other}: just the "$".
            self.pos = start + 1;
            return Ok(Token {
                kind: TokenKind::Char('$'),
                start,
                end: start + 1,
            });
        };
        let delim = &self.sql[start..open_end];
        let mut lit = String::new();
        let mut p = open_end;
        loop {
            let q = self.find(p, |c| c == b'$');
            if q == self.sql.len() {
                return Err(self.yyerror("unterminated dollar-quoted string", start, q));
            }
            lit.push_str(&self.sql[p..q]);
            match self.dolq_delim(q) {
                Some(e) if &self.sql[q..e] == delim => {
                    self.pos = e;
                    return Ok(Token {
                        kind: TokenKind::SConst(lit),
                        start,
                        end: e,
                    });
                }
                // Another delimiter: keep all but its last "$", which may open the real one.
                Some(e) => p = e - 1,
                None if is_ident_start(self.at(q + 1)) => {
                    p = self.find(q + 2, |c| !is_dolq_cont(c))
                }
                None => p = q + 1,
            }
            lit.push_str(&self.sql[q..p]);
        }
    }

    /// {dolqdelim} at `p` (which holds a `$`): end of `$tag$`, if it is one.
    fn dolq_delim(&self, p: usize) -> Option<usize> {
        match self.at(p + 1) {
            b'$' => Some(p + 2),
            c if is_ident_start(c) => {
                let e = self.find(p + 2, |c| !is_dolq_cont(c));
                (self.at(e) == b'$').then_some(e + 1)
            }
            _ => None,
        }
    }

    /// {operator} and the operator-like tokens.
    fn operator(&mut self, start: usize) -> Result<Token> {
        let b = self.sql.as_bytes();
        let full = self.find(start, |c| !is_op_char(c)) - start;
        let text = &b[start..start + full];
        // Stop at an embedded comment start ("/*" or "--" at the first char is a comment).
        let mut n = text
            .windows(2)
            .position(|w| w == b"/*" || w == b"--")
            .unwrap_or(full);
        // A multi-char operator can't end in + or - unless it has a char that isn't
        // in any SQL operator, so "=-" lexes as "=" "-" but "?-" stays one operator.
        if n > 1
            && matches!(text[n - 1], b'+' | b'-')
            && !text[..n - 1].iter().any(|c| b"~!@#^&|`?%".contains(c))
        {
            n -= 1;
            while n > 1 && matches!(text[n - 1], b'+' | b'-') {
                n -= 1;
            }
        }
        let kind = match &text[..n] {
            [c] if is_self(*c) => TokenKind::Char(*c as char),
            b"=>" => TokenKind::EqualsGreater,
            b">=" => TokenKind::GreaterEquals,
            b"<=" => TokenKind::LessEquals,
            b"<>" | b"!=" => TokenKind::NotEquals,
            _ => {
                if n >= NAMEDATALEN {
                    return Err(self.yyerror("operator too long", start, start + n));
                }
                TokenKind::Op(self.sql[start..start + n].to_owned())
            }
        };
        self.pos = start + n;
        Ok(Token {
            kind,
            start,
            end: self.pos,
        })
    }

    /// {identifier}: keyword, or downcased and truncated identifier.
    fn identifier(&mut self, start: usize) -> Result<Token> {
        let end = self.find(start, |c| !is_ident_cont(c));
        let word = &self.sql[start..end];
        self.pos = end;
        let kind = match Keyword::lookup(word) {
            Some(kw) => TokenKind::Keyword(kw),
            None => {
                let mut s = word.to_ascii_lowercase();
                self.truncate_identifier(&mut s);
                TokenKind::Ident(s)
            }
        };
        Ok(Token { kind, start, end })
    }

    /// scansup.c truncate_identifier, with the NOTICE.
    pub(crate) fn truncate_identifier(&mut self, s: &mut String) {
        // P1-350e: the limit counts bytes of the database encoding (stored
        // text), a character at a time (every supported encoding is stateless)
        let stored = |c: char| match self.opts.server_encoding {
            Some(e) if e.name != "SQL_ASCII" && !c.is_ascii() => {
                (e.from_utf8)(e.name, c.encode_utf8(&mut [0; 4]).as_bytes())
                    .map_or(c.len_utf8(), |b| b.len())
            }
            _ => c.len_utf8(),
        };
        if s.is_ascii() && s.len() < NAMEDATALEN {
            return;
        }
        let (mut n, mut total) = (s.len(), 0);
        for (i, c) in s.char_indices() {
            total += stored(c);
            if total > NAMEDATALEN - 1 && n == s.len() {
                n = i;
            }
        }
        if total < NAMEDATALEN {
            return;
        }
        self.notices.push(report!(
            Notice,
            sqlstate::NAME_TOO_LONG,
            "identifier \"%s\" will be truncated to \"%.*s\"",
            s.as_str(),
            n,
            s.as_str()
        ));
        s.truncate(n);
    }

    /// The number rules: {decinteger} {hexinteger} {octinteger} {bininteger}
    /// {hexfail} {octfail} {binfail} {numeric} {numericfail} {real} {realfail}
    /// and the *_junk rules. Longest match wins; ties go to the earlier rule.
    fn number(&mut self, start: usize) -> Result<Token> {
        #[derive(Clone, Copy)]
        enum R {
            Int(u32),
            PrefixFail(&'static str),
            Numeric,
            NumericFail(usize),
            Real,
            RealFail,
        }
        let at = |i| self.at(i);
        let digit = |i| at(i).is_ascii_digit();
        // {decinteger} = digit(_?digit)*, greedy.
        let decint = |i: usize| -> Option<usize> {
            if !digit(i) {
                return None;
            }
            let mut j = i + 1;
            loop {
                if digit(j) {
                    j += 1;
                } else if at(j) == b'_' && digit(j + 1) {
                    j += 2;
                } else {
                    return Some(j);
                }
            }
        };
        let mut best: Option<(usize, R)> = None;
        let mut cand = |end: usize, r: R| {
            if best.is_none_or(|(e, _)| end > e) {
                best = Some((end, r));
            }
        };

        let int_end = decint(start);
        if let Some(e) = int_end {
            cand(e, R::Int(10));
        }
        if at(start) == b'0' {
            let prefixed = match at(start + 1) {
                b'x' | b'X' => Some((16, "invalid hexadecimal integer")),
                b'o' | b'O' => Some((8, "invalid octal integer")),
                b'b' | b'B' => Some((2, "invalid binary integer")),
                _ => None,
            };
            if let Some((base, fail)) = prefixed {
                let ok = |c: u8| (c as char).is_digit(base);
                let mut j = start + 2;
                loop {
                    if ok(at(j)) {
                        j += 1;
                    } else if at(j) == b'_' && ok(at(j + 1)) {
                        j += 2;
                    } else {
                        break;
                    }
                }
                if j > start + 2 {
                    cand(j, R::Int(base));
                }
                cand(
                    start + 2 + (at(start + 2) == b'_') as usize,
                    R::PrefixFail(fail),
                );
            }
        }
        // {numeric}, {numericfail}
        let frac = match int_end {
            Some(ie) if at(ie) == b'.' && at(ie + 1) == b'.' => {
                cand(ie + 2, R::NumericFail(ie));
                None
            }
            Some(ie) if at(ie) == b'.' => Some(ie + 1),
            Some(_) => None,
            None => Some(start + 1), // ".digits"
        };
        let num_end = frac.map(|f| decint(f).unwrap_or(f));
        if let Some(e) = num_end {
            cand(e, R::Numeric);
        }
        // {real}, {realfail}
        let mut exp = None;
        if let Some(be) = num_end.or(int_end)
            && matches!(at(be), b'e' | b'E')
        {
            let signed = matches!(at(be + 1), b'+' | b'-');
            let x = be + 1 + signed as usize;
            match decint(x) {
                Some(e) => {
                    cand(e, R::Real);
                    exp = Some(x);
                }
                None if signed => cand(x, R::RealFail),
                None => {}
            }
        }
        let (end, rule) = best.expect("a number rule always matches");
        // {integer_junk} {numeric_junk} {real_junk}: a prefix ending in digits, then an
        // identifier (which runs over digits and "_" too).
        let junk = [int_end.map(|_| start), frac, exp]
            .into_iter()
            .flatten()
            .filter_map(|x| {
                let d = self.find(x, |c| !c.is_ascii_digit());
                is_ident_start(at(d)).then(|| self.find(d, |c| !is_ident_cont(c)))
            })
            .max();
        if let Some(j) = junk
            && j > end
        {
            return Err(self.yyerror("trailing junk after numeric literal", start, j));
        }
        let (kind, end) = match rule {
            R::Int(base) => (self.integer(start, end, base), end),
            R::NumericFail(ie) => (self.integer(start, ie, 10), ie),
            R::Numeric | R::Real => (TokenKind::FConst(self.sql[start..end].to_owned()), end),
            R::PrefixFail(msg) => return Err(self.yyerror(msg, start, end)),
            R::RealFail => {
                return Err(self.yyerror("trailing junk after numeric literal", start, end));
            }
        };
        self.pos = end;
        Ok(Token { kind, start, end })
    }

    /// scan.l process_integer_literal: ICONST if it fits in int4, else FCONST.
    fn integer(&self, start: usize, end: usize, base: u32) -> TokenKind {
        let text = &self.sql[start..end];
        let digits = &text[if base == 10 { 0 } else { 2 }..];
        // (a String only with `_` separators to drop)
        let v = match digits.contains('_') {
            false => i32::from_str_radix(digits, base),
            true => i32::from_str_radix(&digits.replace('_', ""), base),
        };
        match v {
            Ok(v) => TokenKind::IConst(v),
            Err(_) => TokenKind::FConst(text.to_owned()),
        }
    }
}
