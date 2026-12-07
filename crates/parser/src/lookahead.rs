//! The token filter between lexer and grammar: `src/backend/parser/parser.c`
//! base_yylex. Merges two-token lookahead cases (NOT_LA, NULLS_LA, WITH_LA,
//! WITHOUT_LA, FORMAT_LA) and applies `U&` de-escaping with optional UESCAPE.

use crate::keywords::Keyword;
use crate::lexer::{
    Lexer, LexerOptions, Token, TokenKind, char_position, is_surrogate_first, is_surrogate_second,
    scanner_yyerror, surrogate_pair,
};
use errors::{PgError, Result, args, error, sqlstate};

/// The token stream the grammar reads. Lexes lazily, one token ahead at most
/// (two after `U&...`), so lexer errors surface at the same point as upstream.
pub struct TokenStream<'a> {
    lexer: Lexer<'a>,
    lookahead: Option<Token>,
}

impl<'a> TokenStream<'a> {
    pub fn new(sql: &'a str, opts: LexerOptions) -> TokenStream<'a> {
        TokenStream {
            lexer: Lexer::new(sql, opts),
            lookahead: None,
        }
    }

    /// The query text (cut at the first NUL, if any). Token spans index into it.
    pub fn sql(&self) -> &'a str {
        self.lexer.sql()
    }

    /// NOTICEs raised so far, oldest first. See [`Lexer::take_notices`].
    pub fn take_notices(&mut self) -> Vec<PgError> {
        self.lexer.take_notices()
    }

    /// Next token for the grammar. Never returns `UIdent`/`UsConst`.
    pub fn next_token(&mut self) -> Result<Token> {
        let Token { kind, start, end } = match self.lookahead.take() {
            Some(t) => t,
            None => self.lexer.next_token()?,
        };
        let kw = match kind {
            TokenKind::UIdent(raw) => return self.unicode(raw, true, start, end),
            TokenKind::UsConst(raw) => return self.unicode(raw, false, start, end),
            TokenKind::Keyword(
                kw @ (Keyword::FORMAT
                | Keyword::NOT
                | Keyword::NULLS_P
                | Keyword::WITH
                | Keyword::WITHOUT),
            ) => kw,
            kind => return Ok(Token { kind, start, end }),
        };
        let next = self.lexer.next_token()?;
        let kind = match (kw, &next.kind) {
            (Keyword::FORMAT, TokenKind::Keyword(Keyword::JSON)) => TokenKind::FormatLa,
            (
                Keyword::NOT,
                TokenKind::Keyword(
                    Keyword::BETWEEN
                    | Keyword::IN_P
                    | Keyword::LIKE
                    | Keyword::ILIKE
                    | Keyword::SIMILAR,
                ),
            ) => TokenKind::NotLa,
            (Keyword::NULLS_P, TokenKind::Keyword(Keyword::FIRST_P | Keyword::LAST_P)) => {
                TokenKind::NullsLa
            }
            (Keyword::WITH, TokenKind::Keyword(Keyword::TIME | Keyword::ORDINALITY)) => {
                TokenKind::WithLa
            }
            (Keyword::WITHOUT, TokenKind::Keyword(Keyword::TIME)) => TokenKind::WithoutLa,
            _ => TokenKind::Keyword(kw),
        };
        self.lookahead = Some(next);
        Ok(Token { kind, start, end })
    }

    /// `U&"..."` / `U&'...'`, optionally followed by `UESCAPE 'c'`.
    fn unicode(&mut self, raw: String, ident: bool, start: usize, end: usize) -> Result<Token> {
        let next = self.lexer.next_token()?;
        let (escape, end) = if next.kind == TokenKind::Keyword(Keyword::UESCAPE) {
            let third = self.lexer.next_token()?;
            let sql = self.sql();
            let TokenKind::SConst(esc) = &third.kind else {
                return Err(scanner_yyerror(
                    sql,
                    "UESCAPE must be followed by a simple string literal",
                    third.start,
                    third.end,
                ));
            };
            match esc.as_bytes() {
                // matches parser.c check_uescapechar
                &[c] if !(c.is_ascii_hexdigit()
                    || matches!(c, b'+' | b'\'' | b'"' | b' ' | b'\t'..=b'\r')) =>
                {
                    (c, third.end)
                }
                _ => {
                    return Err(scanner_yyerror(
                        sql,
                        "invalid Unicode escape character",
                        third.start,
                        third.end,
                    ));
                }
            }
        } else {
            self.lookahead = Some(next);
            (b'\\', end)
        };
        let enc = self.lexer.server_encoding();
        let mut s = udeescape(self.sql(), &raw, escape, start, enc)?;
        let kind = if ident {
            self.lexer.truncate_identifier(&mut s);
            TokenKind::Ident(s)
        } else {
            TokenKind::SConst(s)
        };
        Ok(Token { kind, start, end })
    }
}

/// parser.c str_udeescape. `pos` is the byte offset of the `U&` token; error
/// cursors are `pos + 3 + offset in the literal`, exactly as upstream computes them
/// (so they drift after a doubled quote or a string continuation, like upstream).
fn udeescape(
    sql: &str,
    s: &str,
    escape: u8,
    pos: usize,
    enc: Option<crate::lexer::ServerEncoding>,
) -> Result<String> {
    let b = s.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let hex = |from: usize, n: usize| -> Option<u32> {
        (from..from + n).try_fold(0, |v, i| (at(i) as char).to_digit(16).map(|d| v * 16 + d))
    };
    let errpos = |i: usize| char_position(sql, pos + 3 + i);
    let invalid_pair = |i: usize| {
        error!(sqlstate::SYNTAX_ERROR, "invalid Unicode surrogate pair").position(errpos(i))
    };
    let mut out = String::with_capacity(s.len());
    let mut pair_first = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i] != escape {
            if pair_first != 0 {
                return Err(invalid_pair(i));
            }
            let ch = s[i..].chars().next().unwrap_or_default();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let (mut c, len) = if at(i + 1) == escape {
            if pair_first != 0 {
                return Err(invalid_pair(i));
            }
            out.push(escape as char);
            i += 2;
            continue;
        } else if let Some(c) = hex(i + 1, 4) {
            (c, 5)
        } else if let Some(c) = hex(i + 2, 6).filter(|_| at(i + 1) == b'+') {
            (c, 8)
        } else {
            return Err(error!(sqlstate::SYNTAX_ERROR, "invalid Unicode escape")
                .hint("Unicode escapes must be \\XXXX or \\+XXXXXX.", args![])
                .position(errpos(i)));
        };
        if c == 0 || c > 0x10FFFF {
            return Err(
                error!(sqlstate::SYNTAX_ERROR, "invalid Unicode escape value").position(errpos(i)),
            );
        }
        if pair_first != 0 {
            if !is_surrogate_second(c) {
                return Err(invalid_pair(i));
            }
            c = surrogate_pair(pair_first, c);
            pair_first = 0;
        } else if is_surrogate_second(c) {
            return Err(invalid_pair(i));
        }
        if is_surrogate_first(c) {
            pair_first = c;
        } else {
            let ch = char::from_u32(c).ok_or_else(|| invalid_pair(i))?;
            crate::lexer::ServerEncoding::check(enc, ch).map_err(|e| e.position(errpos(i)))?;
            out.push(ch);
        }
        i += len;
    }
    if pair_first != 0 {
        return Err(invalid_pair(i));
    }
    Ok(out)
}
