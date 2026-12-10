//! The JSON lexer and recursive-descent parser with semantic callbacks;
//! matches src/common/jsonapi.c (the non-incremental parser) and the error
//! reporting of src/backend/utils/adt/jsonfuncs.c (`json_errsave_error`,
//! `report_json_context`). The server encoding is UTF8.

use crate::{PgError, Result};
use errors::{Msg, args, error, sqlstate};

/// `JsonTokenType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tok {
    Invalid,
    String,
    Number,
    ObjectStart,
    ObjectEnd,
    ArrayStart,
    ArrayEnd,
    Comma,
    Colon,
    True,
    False,
    Null,
    End,
}

/// `JsonParseErrorType` (the ones the non-incremental parser returns).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LexErr {
    EscapingInvalid,
    EscapingRequired,
    ExpectedArrayFirst,
    ExpectedArrayNext,
    ExpectedColon,
    ExpectedEnd,
    ExpectedJson,
    ExpectedMore,
    ExpectedObjectFirst,
    ExpectedObjectNext,
    ExpectedString,
    InvalidToken,
    UnicodeCodePointZero,
    UnicodeEscapeFormat,
    UnicodeHighSurrogate,
    UnicodeLowSurrogate,
}

/// Why a parse stopped: a syntax error (reported with the lexer's
/// position) or an error a semantic action raised.
#[derive(Debug)]
pub enum Fail {
    Lex(LexErr),
    Sem(Box<PgError>),
}

impl From<PgError> for Fail {
    fn from(e: PgError) -> Fail {
        Fail::Sem(Box::new(e))
    }
}

type PResult<T = ()> = std::result::Result<T, Fail>;

/// `JsonLexContext`. Positions are byte offsets into `input`.
pub struct Lexer<'a> {
    pub input: &'a [u8],
    /// `None` at the end of input (C's NULL `token_start`).
    pub token_start: Option<usize>,
    pub token_terminator: usize,
    pub prev_token_terminator: usize,
    pub token_type: Tok,
    pub lex_level: i32,
    pub line_number: i32,
    pub line_start: usize,
    pub need_escapes: bool,
    /// The de-escaped value of the last string token (if `need_escapes`).
    pub strval: Vec<u8>,
    /// Nesting depth at which `check_stack_depth` fails.
    pub max_depth: i32,
    /// `max_stack_depth` in kB, for the error hint.
    pub max_stack_kb: i32,
}

/// `max_stack_depth`'s default (2MB) in kB.
pub const DEFAULT_MAX_STACK_KB: i32 = 2048;

/// Recursion levels allowed per kB of `max_stack_depth`. Stock's parser
/// uses about 110 bytes of C stack per nesting level; nesting deeper than
/// this fails with "stack depth limit exceeded" like `check_stack_depth`.
// ponytail: a depth estimate, not a stack measurement; stock's exact
// cut-off depends on its frame sizes.
pub fn depth_for_kb(kb: i32) -> i32 {
    kb.saturating_mul(8)
}

/// `check_stack_depth`'s error.
pub fn stack_depth_error(kb: i32) -> PgError {
    error!(sqlstate::STATEMENT_TOO_COMPLEX, "stack depth limit exceeded").hint(
        "Increase the configuration parameter \"max_stack_depth\" (currently %dkB), after ensuring the platform's stack depth limit is adequate.",
        args![kb],
    )
}

fn alnum(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c >= 0x80
}

/// UTF8 `pg_mblen` of a lead byte.
pub(crate) fn mblen(c: u8) -> usize {
    match c {
        _ if c & 0x80 == 0 => 1,
        _ if c & 0xe0 == 0xc0 => 2,
        _ if c & 0xf0 == 0xe0 => 3,
        _ if c & 0xf8 == 0xf0 => 4,
        _ => 1,
    }
}

impl<'a> Lexer<'a> {
    /// `makeJsonLexContextCstringLen`.
    pub fn new(input: &'a str, need_escapes: bool) -> Lexer<'a> {
        Lexer::with_depth(input, need_escapes, DEFAULT_MAX_STACK_KB)
    }

    pub fn with_depth(input: &'a str, need_escapes: bool, max_stack_kb: i32) -> Lexer<'a> {
        Lexer {
            input: input.as_bytes(),
            token_start: Some(0),
            token_terminator: 0,
            prev_token_terminator: 0,
            token_type: Tok::Invalid,
            lex_level: 0,
            line_number: 1,
            line_start: 0,
            need_escapes,
            strval: Vec::new(),
            max_depth: depth_for_kb(max_stack_kb),
            max_stack_kb,
        }
    }

    /// The current token's text.
    pub fn token(&self) -> &'a str {
        let st = self.token_start.unwrap_or(self.token_terminator);
        std::str::from_utf8(&self.input[st..self.token_terminator.max(st)]).unwrap_or("")
    }

    fn strval(&self) -> String {
        String::from_utf8_lossy(&self.strval).into_owned()
    }

    /// `json_lex`: one token.
    pub fn lex(&mut self) -> PResult {
        let inp = self.input;
        let end = inp.len();
        let mut s = self.token_terminator;
        while s < end && matches!(inp[s], b' ' | b'\t' | b'\n' | b'\r') {
            s += 1;
            if inp[s - 1] == b'\n' {
                self.line_number += 1;
                self.line_start = s;
            }
        }
        self.token_start = Some(s);
        if s >= end {
            self.token_start = None;
            self.prev_token_terminator = self.token_terminator;
            self.token_terminator = s;
            self.token_type = Tok::End;
            return Ok(());
        }
        let punct = match inp[s] {
            b'{' => Some(Tok::ObjectStart),
            b'}' => Some(Tok::ObjectEnd),
            b'[' => Some(Tok::ArrayStart),
            b']' => Some(Tok::ArrayEnd),
            b',' => Some(Tok::Comma),
            b':' => Some(Tok::Colon),
            _ => None,
        };
        if let Some(t) = punct {
            self.prev_token_terminator = self.token_terminator;
            self.token_terminator = s + 1;
            self.token_type = t;
            return Ok(());
        }
        match inp[s] {
            b'"' => {
                self.lex_string()?;
                self.token_type = Tok::String;
            }
            b'-' => {
                self.lex_number(s + 1)?;
                self.token_type = Tok::Number;
            }
            b'0'..=b'9' => {
                self.lex_number(s)?;
                self.token_type = Tok::Number;
            }
            _ => {
                let mut p = s;
                while p < end && alnum(inp[p]) {
                    p += 1;
                }
                self.prev_token_terminator = self.token_terminator;
                if p == s {
                    self.token_terminator = s + 1;
                    return Err(Fail::Lex(LexErr::InvalidToken));
                }
                self.token_terminator = p;
                self.token_type = match &inp[s..p] {
                    b"true" => Tok::True,
                    b"null" => Tok::Null,
                    b"false" => Tok::False,
                    _ => return Err(Fail::Lex(LexErr::InvalidToken)),
                };
            }
        }
        Ok(())
    }

    /// `json_lex_string`.
    fn lex_string(&mut self) -> PResult {
        let inp = self.input;
        let end = inp.len();
        let mut hi_surrogate: i32 = -1;
        self.strval.clear();
        let mut s = self.token_start.unwrap();
        // FAIL_AT_CHAR_END
        let at_char_end = |lex: &mut Lexer, s: usize, e: LexErr| -> PResult {
            let n = if s < end { mblen(inp[s]) } else { 0 };
            lex.token_terminator = (s + n).min(end);
            Err(Fail::Lex(e))
        };
        loop {
            s += 1;
            if s >= end {
                self.token_terminator = s;
                return Err(Fail::Lex(LexErr::InvalidToken));
            } else if inp[s] == b'"' {
                break;
            } else if inp[s] == b'\\' {
                s += 1;
                if s >= end {
                    self.token_terminator = s;
                    return Err(Fail::Lex(LexErr::InvalidToken));
                } else if inp[s] == b'u' {
                    let mut ch: i32 = 0;
                    for _ in 1..=4 {
                        s += 1;
                        if s >= end {
                            self.token_terminator = s;
                            return Err(Fail::Lex(LexErr::InvalidToken));
                        }
                        let c = inp[s];
                        ch = ch * 16
                            + match c {
                                b'0'..=b'9' => (c - b'0') as i32,
                                b'a'..=b'f' => (c - b'a') as i32 + 10,
                                b'A'..=b'F' => (c - b'A') as i32 + 10,
                                _ => return at_char_end(self, s, LexErr::UnicodeEscapeFormat),
                            };
                    }
                    if self.need_escapes {
                        if (0xD800..=0xDBFF).contains(&ch) {
                            if hi_surrogate != -1 {
                                return at_char_end(self, s, LexErr::UnicodeHighSurrogate);
                            }
                            hi_surrogate = ch;
                            continue;
                        } else if (0xDC00..=0xDFFF).contains(&ch) {
                            if hi_surrogate == -1 {
                                return at_char_end(self, s, LexErr::UnicodeLowSurrogate);
                            }
                            ch = ((hi_surrogate & 0x3FF) << 10) + (ch & 0x3FF) + 0x10000;
                            hi_surrogate = -1;
                        }
                        if hi_surrogate != -1 {
                            return at_char_end(self, s, LexErr::UnicodeLowSurrogate);
                        }
                        if ch == 0 {
                            return at_char_end(self, s, LexErr::UnicodeCodePointZero);
                        }
                        let c = char::from_u32(ch as u32).unwrap_or('\u{FFFD}');
                        let mut buf = [0u8; 4];
                        self.strval
                            .extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                    }
                } else if self.need_escapes {
                    if hi_surrogate != -1 {
                        return at_char_end(self, s, LexErr::UnicodeLowSurrogate);
                    }
                    let c = match inp[s] {
                        b'"' | b'\\' | b'/' => inp[s],
                        b'b' => 8,
                        b'f' => 12,
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        _ => {
                            self.token_start = Some(s);
                            return at_char_end(self, s, LexErr::EscapingInvalid);
                        }
                    };
                    self.strval.push(c);
                } else if !b"\"\\/bfnrt".contains(&inp[s]) {
                    self.token_start = Some(s);
                    return at_char_end(self, s, LexErr::EscapingInvalid);
                }
            } else {
                if hi_surrogate != -1 {
                    return at_char_end(self, s, LexErr::UnicodeLowSurrogate);
                }
                let mut p = s;
                while p < end {
                    if inp[p] == b'\\' || inp[p] == b'"' {
                        break;
                    } else if inp[p] <= 31 {
                        self.token_terminator = p;
                        return Err(Fail::Lex(LexErr::EscapingRequired));
                    }
                    p += 1;
                }
                if self.need_escapes {
                    self.strval.extend_from_slice(&inp[s..p]);
                }
                s = p - 1;
            }
        }
        if hi_surrogate != -1 {
            self.token_terminator = s + 1;
            return Err(Fail::Lex(LexErr::UnicodeLowSurrogate));
        }
        self.prev_token_terminator = self.token_terminator;
        self.token_terminator = s + 1;
        Ok(())
    }

    /// `json_lex_number`, from `s` (after any leading '-').
    fn lex_number(&mut self, mut s: usize) -> PResult {
        let inp = self.input;
        let n = inp.len();
        let mut error = false;
        let digit = |i: usize| i < n && inp[i].is_ascii_digit();
        if s < n && inp[s] == b'0' {
            s += 1;
        } else if s < n && (b'1'..=b'9').contains(&inp[s]) {
            while digit(s) {
                s += 1;
            }
        } else {
            error = true;
        }
        if s < n && inp[s] == b'.' {
            s += 1;
            if !digit(s) {
                error = true;
            } else {
                while digit(s) {
                    s += 1;
                }
            }
        }
        if s < n && (inp[s] == b'e' || inp[s] == b'E') {
            s += 1;
            if s < n && (inp[s] == b'+' || inp[s] == b'-') {
                s += 1;
            }
            if !digit(s) {
                error = true;
            } else {
                while digit(s) {
                    s += 1;
                }
            }
        }
        while s < n && alnum(inp[s]) {
            s += 1;
            error = true;
        }
        self.prev_token_terminator = self.token_terminator;
        self.token_terminator = s;
        if error {
            return Err(Fail::Lex(LexErr::InvalidToken));
        }
        Ok(())
    }

    fn expect(&mut self, ctx: Ctx, t: Tok) -> PResult {
        if self.token_type == t {
            self.lex()
        } else {
            Err(self.report(ctx))
        }
    }

    /// `report_parse_error`.
    fn report(&self, ctx: Ctx) -> Fail {
        if self.token_start.is_none() || self.token_type == Tok::End {
            return Fail::Lex(LexErr::ExpectedMore);
        }
        Fail::Lex(match ctx {
            Ctx::End => LexErr::ExpectedEnd,
            Ctx::Value => LexErr::ExpectedJson,
            Ctx::String => LexErr::ExpectedString,
            Ctx::ArrayStart => LexErr::ExpectedArrayFirst,
            Ctx::ArrayNext => LexErr::ExpectedArrayNext,
            Ctx::ObjectStart => LexErr::ExpectedObjectFirst,
            Ctx::ObjectLabel => LexErr::ExpectedColon,
            Ctx::ObjectNext => LexErr::ExpectedObjectNext,
        })
    }

    fn check_depth(&self) -> PResult {
        if self.lex_level >= self.max_depth {
            return Err(stack_depth_error(self.max_stack_kb).into());
        }
        Ok(())
    }

    /// `json_errdetail`.
    pub fn errdetail(&self, e: LexErr) -> Msg {
        let st = self.token_start.unwrap_or(self.token_terminator);
        let tok = String::from_utf8_lossy(
            &self.input[st.min(self.token_terminator)..self.token_terminator],
        )
        .into_owned();
        macro_rules! m {
            ($id:literal) => {
                Msg::new($id)
            };
            ($id:literal, $($a:expr),*) => {
                Msg { id: $id, args: args![$($a),*] }
            };
        }
        match e {
            LexErr::EscapingInvalid => m!("Escape sequence \"\\%s\" is invalid.", tok),
            LexErr::EscapingRequired => m!(
                "Character with value 0x%02x must be escaped.",
                self.input[self.token_terminator] as i32
            ),
            LexErr::ExpectedEnd => m!("Expected end of input, but found \"%s\".", tok),
            LexErr::ExpectedArrayFirst => {
                m!("Expected array element or \"]\", but found \"%s\".", tok)
            }
            LexErr::ExpectedArrayNext => m!("Expected \",\" or \"]\", but found \"%s\".", tok),
            LexErr::ExpectedColon => m!("Expected \":\", but found \"%s\".", tok),
            LexErr::ExpectedJson => m!("Expected JSON value, but found \"%s\".", tok),
            LexErr::ExpectedMore => m!("The input string ended unexpectedly."),
            LexErr::ExpectedObjectFirst => m!("Expected string or \"}\", but found \"%s\".", tok),
            LexErr::ExpectedObjectNext => m!("Expected \",\" or \"}\", but found \"%s\".", tok),
            LexErr::ExpectedString => m!("Expected string, but found \"%s\".", tok),
            LexErr::InvalidToken => m!("Token \"%s\" is invalid.", tok),
            LexErr::UnicodeCodePointZero => m!("\\u0000 cannot be converted to text."),
            LexErr::UnicodeEscapeFormat => {
                m!("\"\\u\" must be followed by four hexadecimal digits.")
            }
            LexErr::UnicodeHighSurrogate => {
                m!("Unicode high surrogate must not follow a high surrogate.")
            }
            LexErr::UnicodeLowSurrogate => {
                m!("Unicode low surrogate must follow a high surrogate.")
            }
        }
    }

    /// `report_json_context`: the `JSON data, line %d: %s%s%s` context.
    pub fn context(&self) -> Msg {
        let inp = self.input;
        let line_start = self.line_start;
        let mut cstart = line_start;
        let cend = self.token_terminator;
        while cend - cstart >= 50 {
            cstart += if inp[cstart] >= 0x80 {
                mblen(inp[cstart]).min(cend - cstart)
            } else {
                1
            };
        }
        if cstart - line_start <= 3 {
            cstart = line_start;
        }
        let ctxt = String::from_utf8_lossy(&inp[cstart..cend]).into_owned();
        let prefix = if cstart > line_start { "..." } else { "" };
        let suffix = if self.token_type != Tok::End
            && cend < inp.len()
            && inp[cend] != b'\n'
            && inp[cend] != b'\r'
        {
            "..."
        } else {
            ""
        };
        Msg {
            id: "JSON data, line %d: %s%s%s",
            args: args![self.line_number, prefix, ctxt, suffix],
        }
    }

    /// `json_errsave_error`: the user-facing error of a failed parse.
    pub fn error(&self, f: Fail) -> PgError {
        let e = match f {
            Fail::Sem(e) => return *e,
            Fail::Lex(e) => e,
        };
        let mut err = if e == LexErr::UnicodeCodePointZero {
            error!(
                sqlstate::UNTRANSLATABLE_CHARACTER,
                "unsupported Unicode escape sequence"
            )
        } else {
            error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "invalid input syntax for type %s", "json"
            )
        };
        err.detail = Some(Msg {
            id: "%s",
            args: vec![self.errdetail(e).into()],
        });
        err.context = Some(self.context());
        err
    }
}

#[derive(Clone, Copy)]
enum Ctx {
    End,
    Value,
    String,
    ArrayStart,
    ArrayNext,
    ObjectStart,
    ObjectLabel,
    ObjectNext,
}

/// Semantic actions (`JsonSemAction`). Each gets the lexer, positioned as
/// in the C callbacks. Errors abort the parse.
#[allow(unused_variables)]
pub trait Sem: Send {
    fn object_start(&mut self, lex: &Lexer) -> Result<()> {
        Ok(())
    }
    fn object_end(&mut self, lex: &Lexer) -> Result<()> {
        Ok(())
    }
    fn array_start(&mut self, lex: &Lexer) -> Result<()> {
        Ok(())
    }
    fn array_end(&mut self, lex: &Lexer) -> Result<()> {
        Ok(())
    }
    /// `fname` is the de-escaped key (empty unless `need_escapes`).
    fn object_field_start(&mut self, lex: &Lexer, fname: &str, isnull: bool) -> Result<()> {
        Ok(())
    }
    fn object_field_end(&mut self, lex: &Lexer, fname: &str, isnull: bool) -> Result<()> {
        Ok(())
    }
    fn array_element_start(&mut self, lex: &Lexer, isnull: bool) -> Result<()> {
        Ok(())
    }
    fn array_element_end(&mut self, lex: &Lexer, isnull: bool) -> Result<()> {
        Ok(())
    }
    /// Called after the next token has been lexed. `token` is the
    /// de-escaped string (`None` for strings without `need_escapes`) or the
    /// raw lexeme of a number/true/false/null.
    fn scalar(&mut self, lex: &Lexer, token: Option<String>, tt: Tok) -> Result<()> {
        Ok(())
    }
}

/// `nullSemAction`: validation only.
pub struct NullSem;
impl Sem for NullSem {}

/// The deepest bracket nesting of JSON text (strings skipped).
pub fn text_depth(s: &[u8]) -> usize {
    let (mut d, mut max, mut i) = (0usize, 0usize, 0);
    while i < s.len() {
        match s[i] {
            b'[' | b'{' => {
                d += 1;
                max = max.max(d);
            }
            b']' | b'}' => d = d.saturating_sub(1),
            b'"' => {
                i += 1;
                while i < s.len() && s[i] != b'"' {
                    i += if s[i] == b'\\' { 2 } else { 1 };
                }
            }
            _ => {}
        }
        i += 1;
    }
    max
}

/// Nesting deeper than this runs on a big stack (see [`on_big_stack`]).
pub(crate) const SHALLOW: usize = 200;

/// Runs `f` on a scoped thread with a 256MB stack (reserved, committed as
/// used). Recursion over nested values goes as deep as `max_stack_depth`
/// allows, which in Rust needs more than a connection thread's stack.
// ponytail: one thread per deep value; iterative walkers would avoid it
// (and are needed for WASM).
pub fn on_big_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    let enc = crate::jsonb::key_encoding();
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn_scoped(s, move || {
                crate::jsonb::set_key_encoding(enc);
                f()
            })
            .expect("spawn json thread")
            .join()
            .unwrap_or_else(|e| std::panic::resume_unwind(e))
    })
}

/// `f` directly, or on a big stack when `deep`.
pub(crate) fn maybe_deep<T: Send>(deep: bool, f: impl FnOnce() -> T + Send) -> T {
    if deep { on_big_stack(f) } else { f() }
}

/// `pg_parse_json`.
pub fn parse(lex: &mut Lexer, sem: &mut dyn Sem) -> std::result::Result<(), Fail> {
    let deep = text_depth(lex.input) > SHALLOW;
    maybe_deep(deep, || parse_shallow(lex, sem))
}

fn parse_shallow(lex: &mut Lexer, sem: &mut dyn Sem) -> std::result::Result<(), Fail> {
    lex.lex()?;
    match lex.token_type {
        Tok::ObjectStart => parse_object(lex, sem)?,
        Tok::ArrayStart => parse_array(lex, sem)?,
        _ => parse_scalar(lex, sem)?,
    }
    lex.expect(Ctx::End, Tok::End)
}

/// `pg_parse_json_or_ereport`.
pub fn parse_or_error(lex: &mut Lexer, sem: &mut dyn Sem) -> Result<()> {
    parse(lex, sem).map_err(|f| lex.error(f))
}

/// Validates `s` as json (`json_in`'s check).
pub fn validate(s: &str, max_stack_kb: i32) -> Result<()> {
    let mut lex = Lexer::with_depth(s, false, max_stack_kb);
    parse_or_error(&mut lex, &mut NullSem)
}

fn parse_scalar(lex: &mut Lexer, sem: &mut dyn Sem) -> PResult {
    let tok = lex.token_type;
    if !matches!(
        tok,
        Tok::String | Tok::Number | Tok::True | Tok::False | Tok::Null
    ) {
        return Err(lex.report(Ctx::Value));
    }
    let val = if tok == Tok::String {
        lex.need_escapes.then(|| lex.strval())
    } else {
        Some(lex.token().to_string())
    };
    lex.lex()?;
    sem.scalar(lex, val, tok)?;
    Ok(())
}

fn parse_object_field(lex: &mut Lexer, sem: &mut dyn Sem) -> PResult {
    if lex.token_type != Tok::String {
        return Err(lex.report(Ctx::String));
    }
    let fname = if lex.need_escapes {
        lex.strval()
    } else {
        String::new()
    };
    lex.lex()?;
    lex.expect(Ctx::ObjectLabel, Tok::Colon)?;
    let tok = lex.token_type;
    let isnull = tok == Tok::Null;
    sem.object_field_start(lex, &fname, isnull)?;
    match tok {
        Tok::ObjectStart => parse_object(lex, sem)?,
        Tok::ArrayStart => parse_array(lex, sem)?,
        _ => parse_scalar(lex, sem)?,
    }
    sem.object_field_end(lex, &fname, isnull)?;
    Ok(())
}

fn parse_object(lex: &mut Lexer, sem: &mut dyn Sem) -> PResult {
    lex.check_depth()?;
    sem.object_start(lex)?;
    lex.lex_level += 1;
    lex.lex()?;
    match lex.token_type {
        Tok::String => {
            parse_object_field(lex, sem)?;
            while lex.token_type == Tok::Comma {
                lex.lex()?;
                parse_object_field(lex, sem)?;
            }
        }
        Tok::ObjectEnd => {}
        _ => return Err(lex.report(Ctx::ObjectStart)),
    }
    lex.expect(Ctx::ObjectNext, Tok::ObjectEnd)?;
    lex.lex_level -= 1;
    sem.object_end(lex)?;
    Ok(())
}

fn parse_array_element(lex: &mut Lexer, sem: &mut dyn Sem) -> PResult {
    let tok = lex.token_type;
    let isnull = tok == Tok::Null;
    sem.array_element_start(lex, isnull)?;
    match tok {
        Tok::ObjectStart => parse_object(lex, sem)?,
        Tok::ArrayStart => parse_array(lex, sem)?,
        _ => parse_scalar(lex, sem)?,
    }
    sem.array_element_end(lex, isnull)?;
    Ok(())
}

fn parse_array(lex: &mut Lexer, sem: &mut dyn Sem) -> PResult {
    lex.check_depth()?;
    sem.array_start(lex)?;
    lex.lex_level += 1;
    lex.expect(Ctx::ArrayStart, Tok::ArrayStart)?;
    if lex.token_type != Tok::ArrayEnd {
        parse_array_element(lex, sem)?;
        while lex.token_type == Tok::Comma {
            lex.lex()?;
            parse_array_element(lex, sem)?;
        }
    }
    lex.expect(Ctx::ArrayNext, Tok::ArrayEnd)?;
    lex.lex_level -= 1;
    sem.array_end(lex)?;
    Ok(())
}

/// `json_count_array_elements`: elements of the array at the lexer's
/// current token, without moving the lexer.
pub fn count_array_elements(lex: &Lexer) -> std::result::Result<i32, Fail> {
    let mut copy = Lexer {
        input: lex.input,
        token_start: lex.token_start,
        token_terminator: lex.token_terminator,
        prev_token_terminator: lex.prev_token_terminator,
        token_type: lex.token_type,
        lex_level: lex.lex_level + 1,
        line_number: lex.line_number,
        line_start: lex.line_start,
        need_escapes: false,
        strval: Vec::new(),
        max_depth: lex.max_depth,
        max_stack_kb: lex.max_stack_kb,
    };
    let mut count = 0;
    copy.expect(Ctx::ArrayStart, Tok::ArrayStart)?;
    if copy.token_type != Tok::ArrayEnd {
        loop {
            count += 1;
            parse_array_element(&mut copy, &mut NullSem)?;
            if copy.token_type != Tok::Comma {
                break;
            }
            copy.lex()?;
        }
    }
    copy.expect(Ctx::ArrayNext, Tok::ArrayEnd)?;
    Ok(count)
}

/// `IsValidJsonNumber`.
pub fn is_valid_json_number(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let b = s.as_bytes();
    let mut lex = Lexer::new(s, false);
    let start = if b[0] == b'-' {
        if b.len() == 1 {
            return false;
        }
        1
    } else {
        0
    };
    lex.token_start = Some(0);
    lex.lex_number(start).is_ok() && lex.token_terminator == b.len()
}

/// `escape_json`: `s` as a JSON string literal, appended to `out`.
pub fn escape_json(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}
