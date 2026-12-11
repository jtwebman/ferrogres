//! The jsonpath type: scanner and parser (jsonpath_scan.l,
//! jsonpath_gram.y), the on-disk format and canonical output
//! (jsonpath.c). Execution is in [`exec`].
//!
//! # On-disk format
//!
//! A `u32` header (version 1 | `JSONPATH_LAX`), then the items. Each item:
//! its type byte, padding to 4, the offset of the next item in the chain
//! (0 = none), then type-specific data; offsets are relative to the
//! item's own start. See [`encode`].

pub mod exec;
pub(crate) mod registry;

use crate::{Datum, PgError, Result, getbyte, getmsgtext};
use errors::{Msg, args, error, sqlstate};

pub const JSONPATH_VERSION: u32 = 0x01;
pub const JSONPATH_LAX: u32 = 0x8000_0000;

pub const JSP_REGEX_ICASE: u32 = 0x01;
pub const JSP_REGEX_DOTALL: u32 = 0x02;
pub const JSP_REGEX_MLINE: u32 = 0x04;
pub const JSP_REGEX_WSPACE: u32 = 0x08;
pub const JSP_REGEX_QUOTE: u32 = 0x10;

/// `JsonPathItemType` codes.
#[allow(non_upper_case_globals)]
pub mod jpi {
    pub const Null: u8 = 0;
    pub const String: u8 = 1;
    pub const Numeric: u8 = 2;
    pub const Bool: u8 = 3;
    pub const And: u8 = 4;
    pub const Or: u8 = 5;
    pub const Not: u8 = 6;
    pub const IsUnknown: u8 = 7;
    pub const Equal: u8 = 8;
    pub const NotEqual: u8 = 9;
    pub const Less: u8 = 10;
    pub const Greater: u8 = 11;
    pub const LessOrEqual: u8 = 12;
    pub const GreaterOrEqual: u8 = 13;
    pub const Add: u8 = 14;
    pub const Sub: u8 = 15;
    pub const Mul: u8 = 16;
    pub const Div: u8 = 17;
    pub const Mod: u8 = 18;
    pub const Plus: u8 = 19;
    pub const Minus: u8 = 20;
    pub const AnyArray: u8 = 21;
    pub const AnyKey: u8 = 22;
    pub const IndexArray: u8 = 23;
    pub const Any: u8 = 24;
    pub const Key: u8 = 25;
    pub const Current: u8 = 26;
    pub const Root: u8 = 27;
    pub const Variable: u8 = 28;
    pub const Filter: u8 = 29;
    pub const Exists: u8 = 30;
    pub const Type: u8 = 31;
    pub const Size: u8 = 32;
    pub const Abs: u8 = 33;
    pub const Floor: u8 = 34;
    pub const Ceiling: u8 = 35;
    pub const Double: u8 = 36;
    pub const Datetime: u8 = 37;
    pub const KeyValue: u8 = 38;
    pub const Subscript: u8 = 39;
    pub const Last: u8 = 40;
    pub const StartsWith: u8 = 41;
    pub const LikeRegex: u8 = 42;
    pub const Bigint: u8 = 43;
    pub const Boolean: u8 = 44;
    pub const Date: u8 = 45;
    pub const Decimal: u8 = 46;
    pub const Integer: u8 = 47;
    pub const Number: u8 = 48;
    pub const StringFunc: u8 = 49;
    pub const Time: u8 = 50;
    pub const TimeTz: u8 = 51;
    pub const Timestamp: u8 = 52;
    pub const TimestampTz: u8 = 53;
    pub const StrReplace: u8 = 54;
    pub const StrLower: u8 = 55;
    pub const StrUpper: u8 = 56;
    pub const StrLtrim: u8 = 57;
    pub const StrRtrim: u8 = 58;
    pub const StrBtrim: u8 = 59;
    pub const StrInitcap: u8 = 60;
    pub const StrSplitPart: u8 = 61;
}

/// A jsonpath item (`JsonPathParseItem` / `JsonPathItem`).
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub t: u8,
    pub v: Val,
    pub next: Option<Box<Item>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    None,
    /// String, Key, Variable.
    Str(String),
    Num(Vec<u8>),
    Bool(bool),
    /// Binary operators, `.decimal(p, s)`, `.replace`, `.split_part`.
    Args(Option<Box<Item>>, Option<Box<Item>>),
    /// Unary operators, filters, `exists`, the datetime methods' optional
    /// argument, the trim methods' optional argument.
    Arg(Option<Box<Item>>),
    /// `[from [to to], ...]`.
    Array(Vec<(Item, Option<Item>)>),
    /// `.**{first to last}`; `u32::MAX` = last.
    Any(u32, u32),
    Regex {
        expr: Box<Item>,
        pattern: String,
        flags: u32,
    },
}

impl Item {
    fn new(t: u8, v: Val) -> Item {
        Item { t, v, next: None }
    }
    fn ty(t: u8) -> Item {
        Item::new(t, Val::None)
    }
    pub fn str(&self) -> &str {
        match &self.v {
            Val::Str(s) => s,
            _ => "",
        }
    }
    pub fn left(&self) -> Option<&Item> {
        match &self.v {
            Val::Args(l, _) => l.as_deref(),
            _ => None,
        }
    }
    pub fn right(&self) -> Option<&Item> {
        match &self.v {
            Val::Args(_, r) => r.as_deref(),
            _ => None,
        }
    }
    pub fn arg(&self) -> Option<&Item> {
        match &self.v {
            Val::Arg(a) => a.as_deref(),
            Val::Regex { expr, .. } => Some(expr),
            _ => None,
        }
    }
    pub fn next(&self) -> Option<&Item> {
        self.next.as_deref()
    }
    /// Appends `n` at the end of this item's chain.
    fn append(&mut self, n: Item) {
        let mut end = self;
        while end.next.is_some() {
            end = end.next.as_mut().unwrap();
        }
        end.next = Some(Box::new(n));
    }
}

/// A parsed jsonpath: the root item and the mode.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonPath {
    pub lax: bool,
    pub expr: Item,
}

/// `JsonPathDatatypeStatus`.
#[derive(Clone, Copy, PartialEq)]
enum Dts {
    NonDateTime,
    Unknown,
    Zoned,
    NonZoned,
}

struct MutCx<'a> {
    /// Passed variables: name and the type's zone status.
    vars: &'a [(String, Option<bool>)],
    current: Dts,
    lax: bool,
    mutable: bool,
}

/// `jspIsMutable`: whether the path's result can depend on the session's
/// time zone. `vars`: each PASSING variable's name and, for a datetime
/// type, whether it is zoned.
pub fn jsp_is_mutable(p: &JsonPath, vars: &[(String, Option<bool>)]) -> bool {
    let mut cx = MutCx {
        vars,
        current: Dts::NonDateTime,
        lax: p.lax,
        mutable: false,
    };
    mut_walk(Some(&p.expr), &mut cx);
    cx.mutable
}

// matches src/backend/utils/adt/jsonpath.c jspIsMutableWalker
fn mut_walk(mut jpi: Option<&Item>, cx: &mut MutCx) -> Dts {
    let mut status = Dts::NonDateTime;
    while let Some(i) = jpi {
        if cx.mutable {
            break;
        }
        match i.t {
            jpi::Current => status = cx.current,
            jpi::Filter => {
                let prev = cx.current;
                cx.current = status;
                mut_walk(i.arg(), cx);
                cx.current = prev;
            }
            jpi::Variable => {
                if let Some((_, z)) = cx.vars.iter().find(|(n, _)| n == i.str()) {
                    status = match z {
                        Some(true) => Dts::Zoned,
                        Some(false) => Dts::NonZoned,
                        None => Dts::NonDateTime,
                    };
                }
            }
            jpi::Equal
            | jpi::NotEqual
            | jpi::Less
            | jpi::Greater
            | jpi::LessOrEqual
            | jpi::GreaterOrEqual => {
                let l = mut_walk(i.left(), cx);
                let r = mut_walk(i.right(), cx);
                if l != Dts::NonDateTime
                    && r != Dts::NonDateTime
                    && (l == Dts::Unknown || r == Dts::Unknown || l != r)
                {
                    cx.mutable = true;
                }
            }
            jpi::Not | jpi::IsUnknown | jpi::Exists | jpi::Plus | jpi::Minus | jpi::LikeRegex => {
                mut_walk(i.arg(), cx);
            }
            jpi::And
            | jpi::Or
            | jpi::Add
            | jpi::Sub
            | jpi::Mul
            | jpi::Div
            | jpi::Mod
            | jpi::StartsWith => {
                mut_walk(i.left(), cx);
                mut_walk(i.right(), cx);
            }
            jpi::IndexArray | jpi::AnyArray => {
                if let Val::Array(a) = &i.v {
                    for (from, to) in a {
                        if let Some(t) = to {
                            mut_walk(Some(t), cx);
                        }
                        mut_walk(Some(from), cx);
                    }
                }
                if !cx.lax {
                    status = Dts::NonDateTime;
                }
            }
            jpi::Any => {
                if matches!(i.v, Val::Any(first, _) if first > 0) {
                    status = Dts::NonDateTime;
                }
            }
            jpi::Datetime => {
                status = match i.arg() {
                    None => Dts::Unknown,
                    Some(a) if a.t != jpi::String => Dts::NonDateTime,
                    Some(a) => {
                        if crate::formatting::datetime_format_has_tz(a.str()) {
                            Dts::Zoned
                        } else {
                            Dts::NonZoned
                        }
                    }
                };
            }
            jpi::Time | jpi::Date | jpi::Timestamp | jpi::TimeTz | jpi::TimestampTz => {
                status = Dts::NonZoned;
                cx.mutable = true;
            }
            jpi::Root | jpi::Null | jpi::String | jpi::Numeric | jpi::Bool => {}
            _ => status = Dts::NonDateTime,
        }
        jpi = i.next();
    }
    status
}

// ---- scanner (jsonpath_scan.l) -------------------------------------------

#[derive(Clone, Debug, PartialEq)]
enum T {
    Char(u8),
    And,
    Or,
    Not,
    AnyP,
    Less,
    LessEq,
    Equal,
    NotEqual,
    GreaterEq,
    Greater,
    Variable(String),
    Str(String),
    Numeric(String),
    Int(String),
    Ident(String),
    /// A keyword (`checkKeyword`), with the text it was spelled with.
    Kw(&'static str, String),
    End,
}

/// A token with the `yytext` an error at it reports (`None` = at end).
struct Tok {
    t: T,
    text: Option<String>,
}

fn is_special(c: u8) -> bool {
    b"?%$.[]{}()|&!=<>@#,*:-+/".contains(&c)
}
fn is_blank(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}
fn is_other(c: u8) -> bool {
    !is_special(c) && !is_blank(c) && c != b'\\' && c != b'"'
}

/// The keywords: (spelling, lowercase-only).
const KEYWORDS: &[(&str, bool)] = &[
    ("is", false),
    ("to", false),
    ("abs", false),
    ("lax", false),
    ("date", false),
    ("flag", false),
    ("last", false),
    ("null", true),
    ("size", false),
    ("time", false),
    ("true", true),
    ("type", false),
    ("with", false),
    ("btrim", false),
    ("false", true),
    ("floor", false),
    ("lower", false),
    ("ltrim", false),
    ("rtrim", false),
    ("upper", false),
    ("bigint", false),
    ("double", false),
    ("exists", false),
    ("number", false),
    ("starts", false),
    ("strict", false),
    ("string", false),
    ("boolean", false),
    ("ceiling", false),
    ("decimal", false),
    ("initcap", false),
    ("integer", false),
    ("replace", false),
    ("time_tz", false),
    ("unknown", false),
    ("datetime", false),
    ("keyvalue", false),
    ("timestamp", false),
    ("like_regex", false),
    ("split_part", false),
    ("timestamp_tz", false),
];

/// `checkKeyword`.
fn check_keyword(s: String) -> T {
    for &(kw, lower) in KEYWORDS {
        if kw.len() == s.len() && kw.eq_ignore_ascii_case(&s) {
            if lower && kw != s {
                break;
            }
            return T::Kw(kw, s);
        }
    }
    T::Ident(s)
}

fn syntax(message: &'static str, near: Option<&str>) -> PgError {
    let m = Msg::new(message);
    match near {
        None => error!(sqlstate::SYNTAX_ERROR, "%s at end of jsonpath input", m),
        Some(t) => error!(
            sqlstate::SYNTAX_ERROR,
            "%s at or near \"%s\" of jsonpath input", m, t
        ),
    }
}

fn bad_jsonpath(detail: &'static str) -> PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "invalid input syntax for type %s", "jsonpath"
    )
    .detail(detail, vec![])
}

struct Scanner<'a> {
    s: &'a [u8],
    p: usize,
}

// Pattern matchers: the longest match at `p`, as flex.
fn digits(s: &[u8], p: usize, ok: fn(u8) -> bool) -> Option<usize> {
    // d(_?d)*
    if p >= s.len() || !ok(s[p]) {
        return None;
    }
    let mut q = p + 1;
    loop {
        if q < s.len() && ok(s[q]) {
            q += 1;
        } else if q + 1 < s.len() && s[q] == b'_' && ok(s[q + 1]) {
            q += 2;
        } else {
            return Some(q);
        }
    }
}
fn dec(c: u8) -> bool {
    c.is_ascii_digit()
}
fn decinteger(s: &[u8], p: usize) -> Option<usize> {
    match s.get(p) {
        Some(b'0') => Some(p + 1),
        Some(b'1'..=b'9') => digits(s, p, dec),
        _ => None,
    }
}
fn prefixed(s: &[u8], p: usize, x: u8, ok: fn(u8) -> bool) -> Option<usize> {
    if s.get(p) == Some(&b'0') && s.get(p + 1).map(|c| c.to_ascii_lowercase()) == Some(x) {
        digits(s, p + 2, ok)
    } else {
        None
    }
}
fn decimal(s: &[u8], p: usize) -> Option<usize> {
    if let Some(q) = decinteger(s, p)
        && s.get(q) == Some(&b'.')
    {
        return Some(digits(s, q + 1, dec).unwrap_or(q + 1));
    }
    if s.get(p) == Some(&b'.') {
        return digits(s, p + 1, dec);
    }
    None
}
/// (decinteger|decimal)[Ee][-+]? then `rest`.
fn real_base(s: &[u8], p: usize, sign_required: bool) -> Option<usize> {
    let mut best = None;
    for base in [decinteger(s, p), decimal(s, p)].into_iter().flatten() {
        if !matches!(s.get(base), Some(b'e' | b'E')) {
            continue;
        }
        let mut q = base + 1;
        let signed = matches!(s.get(q), Some(b'-' | b'+'));
        if signed {
            q += 1;
        }
        let end = if sign_required {
            signed.then_some(q)
        } else {
            digits(s, q, dec)
        };
        if let Some(e) = end
            && best.is_none_or(|b| e > b)
        {
            best = Some(e);
        }
    }
    best
}
fn junk(s: &[u8], q: Option<usize>) -> Option<usize> {
    let q = q?;
    (q < s.len() && is_other(s[q])).then_some(q + 1)
}
fn run(s: &[u8], p: usize, ok: fn(u8) -> bool) -> Option<usize> {
    let mut q = p;
    while q < s.len() && ok(s[q]) {
        q += 1;
    }
    (q > p).then_some(q)
}
fn hexd(c: u8) -> bool {
    c.is_ascii_hexdigit()
}
/// `\\u({hex}{4}|\{{hex}{1,6}\})` at p.
fn unicode1(s: &[u8], p: usize) -> Option<usize> {
    if s.get(p) != Some(&b'\\') || s.get(p + 1) != Some(&b'u') {
        return None;
    }
    let q = p + 2;
    if s.get(q) == Some(&b'{') {
        let mut e = q + 1;
        while e < s.len() && e - q - 1 < 6 && hexd(s[e]) {
            e += 1;
        }
        if e > q + 1 && s.get(e) == Some(&b'}') {
            return Some(e + 1);
        }
        return None;
    }
    (q + 4 <= s.len() && s[q..q + 4].iter().all(|&c| hexd(c))).then_some(q + 4)
}
/// `\\u({hex}{0,3}|\{{hex}{0,6})` at p: the longest.
fn unicodefail1(s: &[u8], p: usize) -> Option<usize> {
    if s.get(p) != Some(&b'\\') || s.get(p + 1) != Some(&b'u') {
        return None;
    }
    let q = p + 2;
    let mut a = q;
    while a < s.len() && a - q < 3 && hexd(s[a]) {
        a += 1;
    }
    let mut b = q;
    if s.get(q) == Some(&b'{') {
        b = q + 1;
        while b < s.len() && b - q - 1 < 6 && hexd(s[b]) {
            b += 1;
        }
    }
    Some(a.max(b))
}

/// The escape rules shared by the xnq/xq/xvq states: Ok(Some((len,
/// action))) for the longest-matching rule.
enum Esc {
    Char(u8),
    Unicode(usize),
    Hex,
    UnicodeFail,
    HexFail,
    Lone,
}

fn escape_rule(s: &[u8], p: usize) -> Option<(usize, Esc)> {
    if s.get(p) != Some(&b'\\') {
        return None;
    }
    let mut best: Option<(usize, Esc)> = None;
    let cand = |len: usize, e: Esc, best: &mut Option<(usize, Esc)>| {
        if best.as_ref().is_none_or(|b| len > b.0) {
            *best = Some((len, e));
        }
    };
    // \\b \\f \\n \\r \\t \\v
    if let Some(&c) = s.get(p + 1) {
        let m = match c {
            b'b' => Some(8),
            b'f' => Some(12),
            b'n' => Some(b'\n'),
            b'r' => Some(b'\r'),
            b't' => Some(b'\t'),
            b'v' => Some(11),
            _ => None,
        };
        if let Some(m) = m {
            cand(2, Esc::Char(m), &mut best);
        }
    }
    // {unicode}+
    let mut q = p;
    while let Some(e) = unicode1(s, q) {
        q = e;
    }
    if q > p {
        cand(q - p, Esc::Unicode(q - p), &mut best);
    }
    // {hex_char}
    if s.get(p + 1) == Some(&b'x') && s.len() >= p + 4 && hexd(s[p + 2]) && hexd(s[p + 3]) {
        cand(4, Esc::Hex, &mut best);
    }
    // {unicode}*{unicodefail}
    {
        let mut q = p;
        let mut ends = vec![p];
        while let Some(e) = unicode1(s, q) {
            q = e;
            ends.push(q);
        }
        let mut m = None;
        for &st in &ends {
            if let Some(e) = unicodefail1(s, st) {
                m = Some(m.map_or(e, |x: usize| x.max(e)));
            }
        }
        if let Some(e) = m {
            cand(e - p, Esc::UnicodeFail, &mut best);
        }
    }
    // {hex_fail}: \\x{hex}{0,1}
    if s.get(p + 1) == Some(&b'x') {
        let n = if s.get(p + 2).is_some_and(|&c| hexd(c)) {
            3
        } else {
            2
        };
        cand(n, Esc::HexFail, &mut best);
    }
    // {unicode}+\\ (gives back the backslash)
    if q > p && s.get(q) == Some(&b'\\') {
        let len = q - p + 1;
        if best.as_ref().is_none_or(|b| len > b.0) {
            best = Some((len, Esc::Unicode(q - p)));
        }
    }
    // \\. (any byte but newline)
    if let Some(&c) = s.get(p + 1)
        && c != b'\n'
    {
        cand(2, Esc::Char(c), &mut best);
    }
    cand(1, Esc::Lone, &mut best);
    best
}

impl<'a> Scanner<'a> {
    fn text(&self, a: usize, b: usize) -> String {
        String::from_utf8_lossy(&self.s[a..b]).into_owned()
    }

    fn add_unicode_char(buf: &mut Vec<u8>, ch: u32) -> Result<()> {
        if ch == 0 {
            return Err(error!(
                sqlstate::UNTRANSLATABLE_CHARACTER,
                "unsupported Unicode escape sequence"
            )
            .detail("\\u0000 cannot be converted to text.", vec![]));
        }
        if !(1..=0x10FFFF).contains(&ch) {
            return Err(error!(sqlstate::SYNTAX_ERROR, "invalid Unicode code point"));
        }
        let c = char::from_u32(ch).unwrap_or('\u{FFFD}');
        let mut b = [0u8; 4];
        buf.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
        Ok(())
    }

    /// `parseUnicode` of `\u` escapes.
    fn parse_unicode(buf: &mut Vec<u8>, s: &[u8]) -> Result<()> {
        let low_err = || bad_jsonpath("Unicode low surrogate must follow a high surrogate.");
        let mut hi: i64 = -1;
        let mut i = 2;
        while i < s.len() {
            let mut ch: u32 = 0;
            if s[i] == b'{' {
                i += 1;
                while i < s.len() && s[i] != b'}' {
                    ch = (ch << 4) | (s[i] as char).to_digit(16).unwrap_or(0);
                    i += 1;
                }
                i += 1;
            } else {
                for _ in 0..4 {
                    if i >= s.len() {
                        break;
                    }
                    ch = (ch << 4) | (s[i] as char).to_digit(16).unwrap_or(0);
                    i += 1;
                }
            }
            if (0xD800..=0xDBFF).contains(&ch) {
                if hi != -1 {
                    return Err(bad_jsonpath(
                        "Unicode high surrogate must not follow a high surrogate.",
                    ));
                }
                hi = ch as i64;
            } else {
                if (0xDC00..=0xDFFF).contains(&ch) {
                    if hi == -1 {
                        return Err(low_err());
                    }
                    ch = (((hi as u32) & 0x3FF) << 10) + (ch & 0x3FF) + 0x10000;
                    hi = -1;
                } else if hi != -1 {
                    return Err(low_err());
                }
                Self::add_unicode_char(buf, ch)?;
            }
            i += 2; // skip the next "\u"
        }
        if hi != -1 {
            return Err(low_err());
        }
        Ok(())
    }

    /// One escape rule in a quoted/unquoted string state.
    fn escape(&mut self, buf: &mut Vec<u8>) -> Result<()> {
        let p = self.p;
        let (len, e) = escape_rule(self.s, p).unwrap();
        let text = self.text(p, p + len);
        match e {
            Esc::Char(c) => buf.push(c),
            Esc::Unicode(n) => {
                Self::parse_unicode(buf, &self.s[p..p + n])?;
                self.p = p + n;
                return Ok(());
            }
            Esc::Hex => {
                let v = u32::from_str_radix(&text[2..4], 16).unwrap();
                Self::add_unicode_char(buf, v)?;
            }
            Esc::UnicodeFail => {
                return Err(syntax("invalid Unicode escape sequence", Some(&text)));
            }
            Esc::HexFail => {
                return Err(syntax(
                    "invalid hexadecimal character sequence",
                    Some(&text),
                ));
            }
            Esc::Lone => {
                return Err(syntax("unexpected end after backslash", Some(&text)));
            }
        }
        self.p = p + len;
        Ok(())
    }

    /// A quoted string body (after the opening quote) up to the closing
    /// quote.
    fn quoted(&mut self) -> Result<String> {
        let mut buf = vec![];
        loop {
            match self.s.get(self.p) {
                None => return Err(syntax("unterminated quoted string", None)),
                Some(b'"') => {
                    self.p += 1;
                    return Ok(String::from_utf8_lossy(&buf).into_owned());
                }
                Some(b'\\') => self.escape(&mut buf)?,
                Some(_) => {
                    let st = self.p;
                    while self.p < self.s.len() && !matches!(self.s[self.p], b'\\' | b'"') {
                        self.p += 1;
                    }
                    buf.extend_from_slice(&self.s[st..self.p]);
                }
            }
        }
    }

    /// The comment body after `/*`.
    fn comment(&mut self) -> Result<()> {
        loop {
            if self.p >= self.s.len() {
                return Err(syntax("unexpected end of comment", None));
            }
            if self.s[self.p] == b'*' && self.s.get(self.p + 1) == Some(&b'/') {
                self.p += 2;
                return Ok(());
            }
            self.p += 1;
        }
    }

    /// The unquoted-string state (xnq) from `self.p`, with `buf` so far.
    fn unquoted(&mut self, mut buf: Vec<u8>) -> Result<Option<Tok>> {
        loop {
            let p = self.p;
            let Some(&c) = self.s.get(p) else {
                let s = String::from_utf8_lossy(&buf).into_owned();
                return Ok(Some(Tok {
                    t: check_keyword(s),
                    text: None,
                }));
            };
            if is_other(c) {
                let e = run(self.s, p, is_other).unwrap();
                buf.extend_from_slice(&self.s[p..e]);
                self.p = e;
            } else if is_blank(c) {
                let e = run(self.s, p, is_blank).unwrap();
                self.p = e;
                let s = String::from_utf8_lossy(&buf).into_owned();
                return Ok(Some(Tok {
                    t: check_keyword(s),
                    text: Some(self.text(p, e)),
                }));
            } else if c == b'/' && self.s.get(p + 1) == Some(&b'*') {
                // stock drops the word here (no return)
                self.p += 2;
                self.comment()?;
                return Ok(None);
            } else if is_special(c) || c == b'"' {
                let s = String::from_utf8_lossy(&buf).into_owned();
                // yyless(0): yytext is empty, reported as "at end"
                return Ok(Some(Tok {
                    t: check_keyword(s),
                    text: None,
                }));
            } else {
                self.escape(&mut buf)?;
            }
        }
    }

    /// The next token (`yylex` in the INITIAL state).
    fn next(&mut self) -> Result<Tok> {
        loop {
            let s = self.s;
            let p = self.p;
            let Some(&c) = s.get(p) else {
                return Ok(Tok {
                    t: T::End,
                    text: None,
                });
            };
            let at = |n: usize| s.get(p + n).copied();
            // (length, rule index) of each candidate; ties go to the lower
            // rule number, as flex.
            let mut cands: Vec<(usize, u8)> = vec![];
            let two = [c, at(1).unwrap_or(0)];
            let ops: [(&[u8], u8); 11] = [
                (b"&&", 1),
                (b"||", 2),
                (b"!", 3),
                (b"**", 4),
                (b"<", 5),
                (b"<=", 6),
                (b"==", 7),
                (b"<>", 8),
                (b"!=", 9),
                (b">=", 10),
                (b">", 11),
            ];
            for (o, r) in ops {
                if two.starts_with(o) || (o.len() == 1 && c == o[0]) {
                    cands.push((o.len(), r));
                }
            }
            if c == b'$' {
                if let Some(e) = run(s, p + 1, is_other) {
                    cands.push((e - p, 12));
                }
                if at(1) == Some(b'"') {
                    cands.push((2, 13));
                }
            }
            if is_special(c) {
                cands.push((1, 14));
            }
            if is_blank(c) {
                cands.push((run(s, p, is_blank).unwrap() - p, 15));
            }
            if c == b'/' && at(1) == Some(b'*') {
                cands.push((2, 16));
            }
            let num: [(Option<usize>, u8); 10] = [
                (real_base(s, p, false), 17),
                (decimal(s, p), 18),
                (decinteger(s, p), 19),
                (prefixed(s, p, b'x', hexd), 20),
                (prefixed(s, p, b'o', |c| (b'0'..=b'7').contains(&c)), 21),
                (prefixed(s, p, b'b', |c| c == b'0' || c == b'1'), 22),
                (real_base(s, p, true), 23),
                (junk(s, decinteger(s, p)), 24),
                (junk(s, decimal(s, p)), 25),
                (junk(s, real_base(s, p, false)), 26),
            ];
            for (m, r) in num {
                if let Some(e) = m {
                    cands.push((e - p, r));
                }
            }
            if c == b'"' {
                cands.push((1, 27));
            }
            if c == b'\\' {
                cands.push((1, 28));
            }
            if is_other(c) {
                cands.push((run(s, p, is_other).unwrap() - p, 29));
            }
            let (len, rule) = cands
                .into_iter()
                .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)))
                .unwrap();
            let text = self.text(p, p + len);
            self.p = p + len;
            let tok = |t: T| {
                Ok(Tok {
                    t,
                    text: Some(text.clone()),
                })
            };
            match rule {
                1 => return tok(T::And),
                2 => return tok(T::Or),
                3 => return tok(T::Not),
                4 => return tok(T::AnyP),
                5 => return tok(T::Less),
                6 => return tok(T::LessEq),
                7 => return tok(T::Equal),
                8 | 9 => return tok(T::NotEqual),
                10 => return tok(T::GreaterEq),
                11 => return tok(T::Greater),
                12 => return tok(T::Variable(text[1..].to_string())),
                13 => {
                    let v = self.quoted()?;
                    return Ok(Tok {
                        t: T::Variable(v),
                        text: Some("\"".into()),
                    });
                }
                14 => return tok(T::Char(c)),
                15 => continue,
                16 => {
                    self.comment()?;
                    continue;
                }
                17 | 18 => return tok(T::Numeric(text.clone())),
                19..=22 => return tok(T::Int(text.clone())),
                23 => return Err(syntax("invalid numeric literal", Some(&text))),
                24..=26 => {
                    return Err(syntax("trailing junk after numeric literal", Some(&text)));
                }
                27 => {
                    let v = self.quoted()?;
                    return Ok(Tok {
                        t: T::Str(v),
                        text: Some("\"".into()),
                    });
                }
                28 => {
                    self.p = p;
                    match self.unquoted(vec![])? {
                        Some(t) => return Ok(t),
                        None => continue,
                    }
                }
                _ => {
                    let buf = s[p..p + len].to_vec();
                    match self.unquoted(buf)? {
                        Some(t) => return Ok(t),
                        None => continue,
                    }
                }
            }
        }
    }
}

// ---- parser (jsonpath_gram.y) --------------------------------------------

struct Parser<'a> {
    sc: Scanner<'a>,
    look: Option<Tok>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Expr,
    Pred,
}

fn numeric(s: &str) -> Result<Item> {
    Ok(Item::new(jpi::Numeric, Val::Num(crate::numeric_in(s, -1)?)))
}

/// `makeItemUnary`: folds `+num` / `-num`.
fn unary(t: u8, a: Item) -> Item {
    if a.next.is_none() && a.t == jpi::Numeric {
        if t == jpi::Plus {
            return a;
        }
        if t == jpi::Minus
            && let Val::Num(n) = &a.v
        {
            return Item::new(jpi::Numeric, Val::Num(crate::numeric_uminus(n)));
        }
    }
    Item::new(t, Val::Arg(Some(Box::new(a))))
}

fn binary(t: u8, l: Item, r: Option<Item>) -> Item {
    Item::new(t, Val::Args(Some(Box::new(l)), r.map(Box::new)))
}

/// `jspConvertRegexFlags`: the regex library flags for XQuery flags.
pub fn convert_regex_flags(xflags: u32) -> Result<i32> {
    let mut cflags = regex::REG_ADVANCED;
    if xflags & JSP_REGEX_ICASE != 0 {
        cflags |= regex::REG_ICASE;
    }
    if xflags & JSP_REGEX_QUOTE != 0 {
        cflags &= !regex::REG_ADVANCED;
        cflags |= regex::REG_QUOTE;
    } else {
        if xflags & JSP_REGEX_DOTALL == 0 {
            cflags |= regex::REG_NLSTOP;
        }
        if xflags & JSP_REGEX_MLINE != 0 {
            cflags |= regex::REG_NLANCH;
        }
        if xflags & JSP_REGEX_WSPACE != 0 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "XQuery \"x\" flag (expanded regular expressions) is not implemented"
            ));
        }
    }
    Ok(cflags)
}

impl<'a> Parser<'a> {
    fn peek(&mut self) -> Result<&T> {
        if self.look.is_none() {
            self.look = Some(self.sc.next()?);
        }
        Ok(&self.look.as_ref().unwrap().t)
    }
    fn bump(&mut self) -> Result<Tok> {
        self.peek()?;
        Ok(self.look.take().unwrap())
    }
    fn error(&mut self) -> PgError {
        let text = self.look.as_ref().and_then(|t| t.text.clone());
        syntax("syntax error", text.as_deref())
    }
    fn expect_char(&mut self, c: u8) -> Result<()> {
        if *self.peek()? == T::Char(c) {
            self.bump()?;
            Ok(())
        } else {
            Err(self.error())
        }
    }
    fn is_char(&mut self, c: u8) -> Result<bool> {
        Ok(*self.peek()? == T::Char(c))
    }
    fn is_kw(&mut self, kw: &str) -> Result<bool> {
        Ok(matches!(self.peek()?, T::Kw(k, _) if *k == kw))
    }

    /// `result`: mode then expr_or_predicate, or nothing.
    fn result(&mut self) -> Result<Option<JsonPath>> {
        let mut lax = true;
        if *self.peek()? == T::End {
            return Ok(None);
        }
        if self.is_kw("strict")? {
            self.bump()?;
            lax = false;
        } else if self.is_kw("lax")? {
            self.bump()?;
        }
        let (expr, _) = self.expr_or_pred(0)?;
        if *self.peek()? != T::End {
            return Err(self.error());
        }
        Ok(Some(JsonPath { lax, expr }))
    }

    /// Binding power of a binary operator token (`None` if not one).
    fn binop(t: &T) -> Option<(u8, u8)> {
        Some(match t {
            T::Or => (1, jpi::Or),
            T::And => (2, jpi::And),
            T::Equal => (3, jpi::Equal),
            T::NotEqual => (3, jpi::NotEqual),
            T::Less => (3, jpi::Less),
            T::Greater => (3, jpi::Greater),
            T::LessEq => (3, jpi::LessOrEqual),
            T::GreaterEq => (3, jpi::GreaterOrEqual),
            T::Kw("starts", _) | T::Kw("like_regex", _) => (3, 0),
            T::Char(b'+') => (4, jpi::Add),
            T::Char(b'-') => (4, jpi::Sub),
            T::Char(b'*') => (5, jpi::Mul),
            T::Char(b'/') => (5, jpi::Div),
            T::Char(b'%') => (5, jpi::Mod),
            _ => return None,
        })
    }

    /// An expr or predicate whose operators bind tighter than `min`.
    fn expr_or_pred(&mut self, min: u8) -> Result<(Item, Kind)> {
        errors::check_stack_depth()?;
        let (mut left, mut kind) = self.prefix()?;
        loop {
            let t = self.peek()?.clone();
            let Some((bp, op)) = Self::binop(&t) else {
                break;
            };
            if bp <= min {
                break;
            }
            // operand kinds: AND/OR join predicates, the rest take exprs
            let need = if bp <= 2 { Kind::Pred } else { Kind::Expr };
            if kind != need {
                return Err(self.error());
            }
            self.bump()?;
            match t {
                T::Kw("starts", _) => {
                    if !self.is_kw("with")? {
                        return Err(self.error());
                    }
                    self.bump()?;
                    let init = match self.peek()?.clone() {
                        T::Str(s) => Item::new(jpi::String, Val::Str(s)),
                        T::Variable(s) => Item::new(jpi::Variable, Val::Str(s)),
                        _ => return Err(self.error()),
                    };
                    self.bump()?;
                    left = binary(jpi::StartsWith, left, Some(init));
                    kind = Kind::Pred;
                }
                T::Kw("like_regex", _) => {
                    let T::Str(pattern) = self.peek()?.clone() else {
                        return Err(self.error());
                    };
                    self.bump()?;
                    let mut flags_s = None;
                    if self.is_kw("flag")? {
                        self.bump()?;
                        let T::Str(f) = self.peek()?.clone() else {
                            return Err(self.error());
                        };
                        self.bump()?;
                        flags_s = Some(f);
                    }
                    left = like_regex(left, pattern, flags_s.as_deref())?;
                    kind = Kind::Pred;
                }
                _ => {
                    let (right, rk) = self.expr_or_pred(bp)?;
                    if rk != need {
                        return Err(self.error());
                    }
                    left = binary(op, left, Some(right));
                    kind = if bp <= 3 { Kind::Pred } else { Kind::Expr };
                }
            }
        }
        Ok((left, kind))
    }

    /// Unary operators and primaries.
    fn prefix(&mut self) -> Result<(Item, Kind)> {
        match self.peek()?.clone() {
            T::Char(c @ (b'+' | b'-')) => {
                self.bump()?;
                // %prec UMINUS: binds tighter than any binary operator
                let (a, k) = self.expr_or_pred(5)?;
                if k != Kind::Expr {
                    return Err(self.error());
                }
                Ok((
                    unary(if c == b'+' { jpi::Plus } else { jpi::Minus }, a),
                    Kind::Expr,
                ))
            }
            T::Not => {
                self.bump()?;
                let p = self.delimited_predicate()?;
                Ok((unary(jpi::Not, p), Kind::Pred))
            }
            T::Kw("exists", _) => {
                let p = self.delimited_predicate()?;
                Ok((p, Kind::Pred))
            }
            T::Char(b'(') => {
                self.bump()?;
                let (inner, k) = self.expr_or_pred(0)?;
                self.expect_char(b')')?;
                if k == Kind::Pred && self.is_kw("is")? {
                    self.bump()?;
                    if !self.is_kw("unknown")? {
                        return Err(self.error());
                    }
                    self.bump()?;
                    return Ok((unary(jpi::IsUnknown, inner), Kind::Pred));
                }
                if self.starts_accessor()? {
                    let mut head = inner;
                    self.accessors(&mut head)?;
                    return Ok((head, Kind::Expr));
                }
                Ok((inner, k))
            }
            _ => {
                let mut head = self.path_primary()?;
                self.accessors(&mut head)?;
                Ok((head, Kind::Expr))
            }
        }
    }

    fn delimited_predicate(&mut self) -> Result<Item> {
        if self.is_kw("exists")? {
            self.bump()?;
            self.expect_char(b'(')?;
            let (e, k) = self.expr_or_pred(0)?;
            if k != Kind::Expr {
                return Err(self.error());
            }
            self.expect_char(b')')?;
            return Ok(unary(jpi::Exists, e));
        }
        self.expect_char(b'(')?;
        let (p, k) = self.expr_or_pred(0)?;
        if k != Kind::Pred {
            return Err(self.error());
        }
        self.expect_char(b')')?;
        Ok(p)
    }

    fn path_primary(&mut self) -> Result<Item> {
        let it = match self.peek()?.clone() {
            T::Str(s) => Item::new(jpi::String, Val::Str(s)),
            T::Kw("null", _) => Item::ty(jpi::Null),
            T::Kw("true", _) => Item::new(jpi::Bool, Val::Bool(true)),
            T::Kw("false", _) => Item::new(jpi::Bool, Val::Bool(false)),
            T::Numeric(s) | T::Int(s) => numeric(&s)?,
            T::Variable(s) => Item::new(jpi::Variable, Val::Str(s)),
            T::Char(b'$') => Item::ty(jpi::Root),
            T::Char(b'@') => Item::ty(jpi::Current),
            T::Kw("last", _) => Item::ty(jpi::Last),
            _ => return Err(self.error()),
        };
        self.bump()?;
        Ok(it)
    }

    fn starts_accessor(&mut self) -> Result<bool> {
        Ok(matches!(
            self.peek()?,
            T::Char(b'.') | T::Char(b'[') | T::Char(b'?')
        ))
    }

    fn accessors(&mut self, head: &mut Item) -> Result<()> {
        while self.starts_accessor()? {
            let a = self.accessor_op()?;
            head.append(a);
        }
        Ok(())
    }

    fn opt_str(&mut self) -> Result<Option<Item>> {
        if let T::Str(s) = self.peek()?.clone() {
            self.bump()?;
            return Ok(Some(Item::new(jpi::String, Val::Str(s))));
        }
        Ok(None)
    }

    fn str_elem(&mut self) -> Result<Item> {
        match self.opt_str()? {
            Some(i) => Ok(i),
            None => Err(self.error()),
        }
    }

    fn int_elem(&mut self) -> Result<Item> {
        let sign = match self.peek()? {
            T::Char(b'+') => Some(jpi::Plus),
            T::Char(b'-') => Some(jpi::Minus),
            _ => None,
        };
        if sign.is_some() {
            self.bump()?;
        }
        let T::Int(s) = self.peek()?.clone() else {
            return Err(self.error());
        };
        self.bump()?;
        let n = numeric(&s)?;
        Ok(match sign {
            Some(t) => unary(t, n),
            None => n,
        })
    }

    fn accessor_op(&mut self) -> Result<Item> {
        let t = self.bump()?;
        match t.t {
            T::Char(b'[') => {
                if self.is_char(b'*')? {
                    self.bump()?;
                    self.expect_char(b']')?;
                    return Ok(Item::ty(jpi::AnyArray));
                }
                let mut elems = vec![];
                loop {
                    let (from, k) = self.expr_or_pred(0)?;
                    if k != Kind::Expr {
                        return Err(self.error());
                    }
                    let to = if self.is_kw("to")? {
                        self.bump()?;
                        let (to, k) = self.expr_or_pred(0)?;
                        if k != Kind::Expr {
                            return Err(self.error());
                        }
                        Some(to)
                    } else {
                        None
                    };
                    elems.push((from, to));
                    if self.is_char(b',')? {
                        self.bump()?;
                        continue;
                    }
                    self.expect_char(b']')?;
                    return Ok(Item::new(jpi::IndexArray, Val::Array(elems)));
                }
            }
            T::Char(b'?') => {
                self.expect_char(b'(')?;
                let (p, k) = self.expr_or_pred(0)?;
                if k != Kind::Pred {
                    return Err(self.error());
                }
                self.expect_char(b')')?;
                Ok(Item::new(jpi::Filter, Val::Arg(Some(Box::new(p)))))
            }
            _ => {
                // '.'
                let t = self.bump()?;
                match t.t {
                    T::Char(b'*') => Ok(Item::ty(jpi::AnyKey)),
                    T::AnyP => self.any_path(),
                    T::Ident(s) | T::Str(s) => Ok(Item::new(jpi::Key, Val::Str(s))),
                    T::Kw(kw, s) => {
                        if !self.is_char(b'(')? {
                            return Ok(Item::new(jpi::Key, Val::Str(s)));
                        }
                        let Some(m) = method_of(kw) else {
                            // a keyword key followed by '('
                            return Ok(Item::new(jpi::Key, Val::Str(s)));
                        };
                        self.bump()?;
                        self.method(m)
                    }
                    _ => {
                        self.look = Some(t);
                        Err(self.error())
                    }
                }
            }
        }
    }

    /// The rest of `.method(` ... `)`.
    fn method(&mut self, m: u8) -> Result<Item> {
        let it = match m {
            jpi::Decimal => {
                let mut list = vec![];
                if !self.is_char(b')')? {
                    list.push(self.int_elem()?);
                    while self.is_char(b',')? {
                        self.bump()?;
                        list.push(self.int_elem()?);
                    }
                }
                self.expect_char(b')')?;
                if list.len() > 2 {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "invalid input syntax for type %s", "jsonpath"
                    )
                    .detail(
                        ".decimal() can only have an optional precision[,scale].",
                        vec![],
                    ));
                }
                let mut it = list.into_iter();
                let l = it.next();
                let r = it.next();
                return Ok(Item::new(
                    jpi::Decimal,
                    Val::Args(l.map(Box::new), r.map(Box::new)),
                ));
            }
            jpi::Datetime | jpi::StrLtrim | jpi::StrRtrim | jpi::StrBtrim => {
                let a = self.opt_str()?;
                Item::new(m, Val::Arg(a.map(Box::new)))
            }
            jpi::Time | jpi::TimeTz | jpi::Timestamp | jpi::TimestampTz => {
                let a = if let T::Int(s) = self.peek()?.clone() {
                    self.bump()?;
                    Some(numeric(&s)?)
                } else {
                    None
                };
                Item::new(m, Val::Arg(a.map(Box::new)))
            }
            jpi::StrReplace => {
                let a = self.str_elem()?;
                self.expect_char(b',')?;
                let b = self.str_elem()?;
                Item::new(m, Val::Args(Some(Box::new(a)), Some(Box::new(b))))
            }
            jpi::StrSplitPart => {
                let a = self.str_elem()?;
                self.expect_char(b',')?;
                let b = self.int_elem()?;
                Item::new(m, Val::Args(Some(Box::new(a)), Some(Box::new(b))))
            }
            _ => Item::ty(m),
        };
        self.expect_char(b')')?;
        Ok(it)
    }

    fn any_path(&mut self) -> Result<Item> {
        if !self.is_char(b'{')? {
            return Ok(any(0, -1));
        }
        self.bump()?;
        let first = self.any_level()?;
        let last = if self.is_kw("to")? {
            self.bump()?;
            self.any_level()?
        } else {
            first
        };
        self.expect_char(b'}')?;
        Ok(any(first, last))
    }

    fn any_level(&mut self) -> Result<i64> {
        match self.peek()?.clone() {
            T::Int(s) => {
                self.bump()?;
                Ok(crate::int4in(&s)? as i64)
            }
            T::Kw("last", _) => {
                self.bump()?;
                Ok(-1)
            }
            _ => Err(self.error()),
        }
    }
}

fn any(first: i64, last: i64) -> Item {
    let b = |v: i64| if v >= 0 { v as u32 } else { u32::MAX };
    Item::new(jpi::Any, Val::Any(b(first), b(last)))
}

/// The item type of a method keyword (`method` and the methods with
/// arguments).
fn method_of(kw: &str) -> Option<u8> {
    Some(match kw {
        "abs" => jpi::Abs,
        "size" => jpi::Size,
        "type" => jpi::Type,
        "floor" => jpi::Floor,
        "double" => jpi::Double,
        "ceiling" => jpi::Ceiling,
        "keyvalue" => jpi::KeyValue,
        "bigint" => jpi::Bigint,
        "boolean" => jpi::Boolean,
        "date" => jpi::Date,
        "integer" => jpi::Integer,
        "number" => jpi::Number,
        "string" => jpi::StringFunc,
        "lower" => jpi::StrLower,
        "upper" => jpi::StrUpper,
        "initcap" => jpi::StrInitcap,
        "decimal" => jpi::Decimal,
        "datetime" => jpi::Datetime,
        "time" => jpi::Time,
        "time_tz" => jpi::TimeTz,
        "timestamp" => jpi::Timestamp,
        "timestamp_tz" => jpi::TimestampTz,
        "replace" => jpi::StrReplace,
        "split_part" => jpi::StrSplitPart,
        "ltrim" => jpi::StrLtrim,
        "rtrim" => jpi::StrRtrim,
        "btrim" => jpi::StrBtrim,
        _ => return None,
    })
}

/// `makeItemLikeRegex`: checks the flags and compiles the pattern.
fn like_regex(expr: Item, pattern: String, flags: Option<&str>) -> Result<Item> {
    let mut f = 0;
    if let Some(fl) = flags {
        for c in fl.chars() {
            f |= match c {
                'i' => JSP_REGEX_ICASE,
                's' => JSP_REGEX_DOTALL,
                'm' => JSP_REGEX_MLINE,
                'x' => JSP_REGEX_WSPACE,
                'q' => JSP_REGEX_QUOTE,
                _ => {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "invalid input syntax for type %s", "jsonpath"
                    )
                    .detail(
                        "Unrecognized flag character \"%s\" in LIKE_REGEX predicate.",
                        args![c.to_string()],
                    ));
                }
            };
        }
    }
    let cflags = convert_regex_flags(f)?;
    let (w, _) = crate::regexp::mb2wchar(pattern.as_bytes(), false);
    regex::Regex::new(&w, cflags).map_err(|e| {
        error!(
            sqlstate::INVALID_REGULAR_EXPRESSION,
            "invalid regular expression: %s",
            e.message()
        )
    })?;
    Ok(Item::new(
        jpi::LikeRegex,
        Val::Regex {
            expr: Box::new(expr),
            pattern,
            flags: f,
        },
    ))
}

/// `parsejsonpath`: `None` for empty input.
pub fn parse(s: &str) -> Result<Option<JsonPath>> {
    let mut p = Parser {
        sc: Scanner {
            s: s.as_bytes(),
            p: 0,
        },
        look: None,
    };
    p.result()
}

// ---- encoding (flattenJsonPathParseItem) ---------------------------------

fn align4(b: &mut Vec<u8>) {
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
}
fn put_i32(b: &mut [u8], at: usize, v: i32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn reserve(b: &mut Vec<u8>) -> usize {
    let p = b.len();
    b.extend_from_slice(&[0; 4]);
    p
}

/// Flattens `it` at the end of `b` (positions relative to the data
/// start); returns its position.
fn flatten(b: &mut Vec<u8>, it: &Item, nesting: i32, in_subscript: bool) -> Result<usize> {
    let pos = b.len();
    b.push(it.t);
    align4(b);
    let next = reserve(b);
    let mut arg_nesting = 0;
    match &it.v {
        Val::Str(s) => {
            b.extend_from_slice(&(s.len() as u32).to_le_bytes());
            b.extend_from_slice(s.as_bytes());
            b.push(0);
        }
        Val::Num(n) => {
            b.extend_from_slice(&(((n.len() + 4) as u32) << 2).to_le_bytes());
            b.extend_from_slice(n);
        }
        Val::Bool(v) => b.push(*v as u8),
        Val::Args(l, r) => {
            let lp = reserve(b);
            let rp = reserve(b);
            let c = match l {
                None => pos,
                Some(l) => flatten(b, l, nesting, in_subscript)?,
            };
            put_i32(b, lp, (c - pos) as i32);
            let c = match r {
                None => pos,
                Some(r) => flatten(b, r, nesting, in_subscript)?,
            };
            put_i32(b, rp, (c - pos) as i32);
        }
        Val::Regex {
            expr,
            pattern,
            flags,
        } => {
            b.extend_from_slice(&flags.to_le_bytes());
            let offs = reserve(b);
            b.extend_from_slice(&(pattern.len() as u32).to_le_bytes());
            b.extend_from_slice(pattern.as_bytes());
            b.push(0);
            let c = flatten(b, expr, nesting, in_subscript)?;
            put_i32(b, offs, (c - pos) as i32);
        }
        Val::Arg(a) => {
            if it.t == jpi::Filter {
                arg_nesting += 1;
            }
            let ap = reserve(b);
            let c = match a {
                None => pos,
                Some(a) => flatten(b, a, nesting + arg_nesting, in_subscript)?,
            };
            put_i32(b, ap, (c - pos) as i32);
        }
        Val::Array(elems) => {
            b.extend_from_slice(&(elems.len() as i32).to_le_bytes());
            let offset = b.len();
            b.resize(b.len() + 8 * elems.len(), 0);
            for (i, (from, to)) in elems.iter().enumerate() {
                let f = flatten(b, from, nesting, true)? - pos;
                let t = match to {
                    Some(to) => flatten(b, to, nesting, true)? - pos,
                    None => 0,
                };
                put_i32(b, offset + 8 * i, f as i32);
                put_i32(b, offset + 8 * i + 4, t as i32);
            }
        }
        Val::Any(f, l) => {
            b.extend_from_slice(&f.to_le_bytes());
            b.extend_from_slice(&l.to_le_bytes());
        }
        Val::None => match it.t {
            jpi::Current if nesting <= 0 => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "@ is not allowed in root expressions"
                ));
            }
            jpi::Last if !in_subscript => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "LAST is allowed only in array subscripts"
                ));
            }
            _ => {}
        },
    }
    if let Some(n) = &it.next {
        let c = flatten(b, n, nesting, in_subscript)?;
        put_i32(b, next, (c - pos) as i32);
    }
    Ok(pos)
}

/// `jsonPathFromCstring` / the datum bytes of a parsed path.
pub fn encode(p: &JsonPath) -> Result<Vec<u8>> {
    let mut data = vec![];
    flatten(&mut data, &p.expr, 0, false)?;
    let mut header = JSONPATH_VERSION;
    if p.lax {
        header |= JSONPATH_LAX;
    }
    let mut out = header.to_le_bytes().to_vec();
    out.extend_from_slice(&data);
    Ok(out)
}

// ---- decoding (jspInitByBuffer) ------------------------------------------

fn corrupt() -> PgError {
    error!(sqlstate::DATA_CORRUPTED, "invalid jsonpath value")
}

fn rd(b: &[u8], at: usize) -> Result<i32> {
    b.get(at..at + 4)
        .map(|w| i32::from_le_bytes(w.try_into().unwrap()))
        .ok_or_else(corrupt)
}

fn decode_item(b: &[u8], pos: usize, depth: usize) -> Result<Item> {
    if depth > 10_000 {
        return Err(corrupt());
    }
    let t = *b.get(pos).ok_or_else(corrupt)?;
    let mut p = (pos + 1).next_multiple_of(4);
    let next = rd(b, p)?;
    p += 4;
    let sub = |off: i32| -> Result<Option<Box<Item>>> {
        if off == 0 {
            Ok(None)
        } else {
            Ok(Some(Box::new(decode_item(
                b,
                (pos as i64 + off as i64) as usize,
                depth + 1,
            )?)))
        }
    };
    let v = match t {
        jpi::String | jpi::Key | jpi::Variable => {
            let len = rd(b, p)? as usize;
            let s = b.get(p + 4..p + 4 + len).ok_or_else(corrupt)?;
            Val::Str(String::from_utf8_lossy(s).into_owned())
        }
        jpi::Numeric => {
            let len = (rd(b, p)? as u32 >> 2) as usize;
            Val::Num(b.get(p + 4..p + len).ok_or_else(corrupt)?.to_vec())
        }
        jpi::Bool => Val::Bool(*b.get(p).ok_or_else(corrupt)? != 0),
        jpi::And
        | jpi::Or
        | jpi::Equal
        | jpi::NotEqual
        | jpi::Less
        | jpi::Greater
        | jpi::LessOrEqual
        | jpi::GreaterOrEqual
        | jpi::Add
        | jpi::Sub
        | jpi::Mul
        | jpi::Div
        | jpi::Mod
        | jpi::StartsWith
        | jpi::Decimal
        | jpi::StrReplace
        | jpi::StrSplitPart => Val::Args(sub(rd(b, p)?)?, sub(rd(b, p + 4)?)?),
        jpi::Not
        | jpi::IsUnknown
        | jpi::Exists
        | jpi::Plus
        | jpi::Minus
        | jpi::Filter
        | jpi::Datetime
        | jpi::Time
        | jpi::TimeTz
        | jpi::Timestamp
        | jpi::TimestampTz
        | jpi::StrLtrim
        | jpi::StrRtrim
        | jpi::StrBtrim => Val::Arg(sub(rd(b, p)?)?),
        jpi::IndexArray => {
            let n = rd(b, p)? as usize;
            let mut elems = vec![];
            for i in 0..n {
                let f = rd(b, p + 4 + 8 * i)?;
                let to = rd(b, p + 8 + 8 * i)?;
                let from = sub(f)?.ok_or_else(corrupt)?;
                elems.push((*from, sub(to)?.map(|x| *x)));
            }
            Val::Array(elems)
        }
        jpi::Any => Val::Any(rd(b, p)? as u32, rd(b, p + 4)? as u32),
        jpi::LikeRegex => {
            let flags = rd(b, p)? as u32;
            let expr = rd(b, p + 4)?;
            let len = rd(b, p + 8)? as usize;
            let pat = b.get(p + 12..p + 12 + len).ok_or_else(corrupt)?;
            Val::Regex {
                expr: sub(expr)?.ok_or_else(corrupt)?,
                pattern: String::from_utf8_lossy(pat).into_owned(),
                flags,
            }
        }
        jpi::Null
        | jpi::Root
        | jpi::Current
        | jpi::AnyArray
        | jpi::AnyKey
        | jpi::Last
        | jpi::Type
        | jpi::Size
        | jpi::Abs
        | jpi::Floor
        | jpi::Ceiling
        | jpi::Double
        | jpi::KeyValue
        | jpi::Bigint
        | jpi::Boolean
        | jpi::Date
        | jpi::Integer
        | jpi::Number
        | jpi::StringFunc
        | jpi::StrLower
        | jpi::StrUpper
        | jpi::StrInitcap => Val::None,
        _ => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unrecognized jsonpath item type: %d", t as i32
            ));
        }
    };
    Ok(Item {
        t,
        v,
        next: sub(next)?,
    })
}

/// Decodes jsonpath datum bytes.
pub fn decode(b: &[u8]) -> Result<JsonPath> {
    let header = rd(b, 0)? as u32;
    let data = b.get(4..).ok_or_else(corrupt)?;
    Ok(JsonPath {
        lax: header & JSONPATH_LAX != 0,
        expr: decode_item(data, 0, 0)?,
    })
}

// ---- output (printJsonPathItem) ------------------------------------------

/// `jspOperationName`.
pub fn operation_name(t: u8) -> &'static str {
    match t {
        jpi::And => "&&",
        jpi::Or => "||",
        jpi::Equal => "==",
        jpi::NotEqual => "!=",
        jpi::Less => "<",
        jpi::Greater => ">",
        jpi::LessOrEqual => "<=",
        jpi::GreaterOrEqual => ">=",
        jpi::Add | jpi::Plus => "+",
        jpi::Sub | jpi::Minus => "-",
        jpi::Mul => "*",
        jpi::Div => "/",
        jpi::Mod => "%",
        jpi::Type => "type",
        jpi::Size => "size",
        jpi::Abs => "abs",
        jpi::Floor => "floor",
        jpi::Ceiling => "ceiling",
        jpi::Double => "double",
        jpi::Datetime => "datetime",
        jpi::KeyValue => "keyvalue",
        jpi::StartsWith => "starts with",
        jpi::LikeRegex => "like_regex",
        jpi::Bigint => "bigint",
        jpi::Boolean => "boolean",
        jpi::Date => "date",
        jpi::Decimal => "decimal",
        jpi::Integer => "integer",
        jpi::Number => "number",
        jpi::StringFunc => "string",
        jpi::Time => "time",
        jpi::TimeTz => "time_tz",
        jpi::Timestamp => "timestamp",
        jpi::TimestampTz => "timestamp_tz",
        jpi::StrReplace => "replace",
        jpi::StrLower => "lower",
        jpi::StrUpper => "upper",
        jpi::StrLtrim => "ltrim",
        jpi::StrRtrim => "rtrim",
        jpi::StrBtrim => "btrim",
        jpi::StrInitcap => "initcap",
        jpi::StrSplitPart => "split_part",
        _ => "",
    }
}

fn priority(t: u8) -> u8 {
    match t {
        jpi::Or => 0,
        jpi::And => 1,
        jpi::Equal
        | jpi::NotEqual
        | jpi::Less
        | jpi::Greater
        | jpi::LessOrEqual
        | jpi::GreaterOrEqual
        | jpi::StartsWith => 2,
        jpi::Add | jpi::Sub => 3,
        jpi::Mul | jpi::Div | jpi::Mod => 4,
        jpi::Plus | jpi::Minus => 5,
        _ => 6,
    }
}

fn print(out: &mut String, v: &Item, in_key: bool, brackets: bool) {
    use crate::json::escape_json;
    let sub = |out: &mut String, e: &Item| print(out, e, false, priority(e.t) <= priority(v.t));
    match v.t {
        jpi::Null => out.push_str("null"),
        jpi::String => escape_json(out, v.str()),
        jpi::Numeric => {
            let Val::Num(n) = &v.v else { unreachable!() };
            let has_next = v.next.is_some();
            if has_next {
                out.push('(');
            }
            out.push_str(&crate::numeric_out(n));
            if has_next {
                out.push(')');
            }
        }
        jpi::Bool => out.push_str(if v.v == Val::Bool(true) {
            "true"
        } else {
            "false"
        }),
        jpi::And
        | jpi::Or
        | jpi::Equal
        | jpi::NotEqual
        | jpi::Less
        | jpi::Greater
        | jpi::LessOrEqual
        | jpi::GreaterOrEqual
        | jpi::Add
        | jpi::Sub
        | jpi::Mul
        | jpi::Div
        | jpi::Mod
        | jpi::StartsWith => {
            if brackets {
                out.push('(');
            }
            sub(out, v.left().unwrap());
            out.push(' ');
            out.push_str(operation_name(v.t));
            out.push(' ');
            sub(out, v.right().unwrap());
            if brackets {
                out.push(')');
            }
        }
        jpi::Not => {
            out.push_str("!(");
            print(out, v.arg().unwrap(), false, false);
            out.push(')');
        }
        jpi::IsUnknown => {
            out.push('(');
            print(out, v.arg().unwrap(), false, false);
            out.push_str(") is unknown");
        }
        jpi::Plus | jpi::Minus => {
            if brackets {
                out.push('(');
            }
            out.push(if v.t == jpi::Plus { '+' } else { '-' });
            sub(out, v.arg().unwrap());
            if brackets {
                out.push(')');
            }
        }
        jpi::AnyArray => out.push_str("[*]"),
        jpi::AnyKey => {
            if in_key {
                out.push('.');
            }
            out.push('*');
        }
        jpi::IndexArray => {
            let Val::Array(elems) = &v.v else {
                unreachable!()
            };
            out.push('[');
            for (i, (from, to)) in elems.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                print(out, from, false, false);
                if let Some(to) = to {
                    out.push_str(" to ");
                    print(out, to, false, false);
                }
            }
            out.push(']');
        }
        jpi::Any => {
            let Val::Any(f, l) = v.v else { unreachable!() };
            if in_key {
                out.push('.');
            }
            const M: u32 = u32::MAX;
            out.push_str(&if f == 0 && l == M {
                "**".to_string()
            } else if f == l {
                if f == M {
                    "**{last}".to_string()
                } else {
                    format!("**{{{f}}}")
                }
            } else if f == M {
                format!("**{{last to {l}}}")
            } else if l == M {
                format!("**{{{f} to last}}")
            } else {
                format!("**{{{f} to {l}}}")
            });
        }
        jpi::Key => {
            if in_key {
                out.push('.');
            }
            escape_json(out, v.str());
        }
        jpi::Current => out.push('@'),
        jpi::Root => out.push('$'),
        jpi::Variable => {
            out.push('$');
            escape_json(out, v.str());
        }
        jpi::Filter => {
            out.push_str("?(");
            print(out, v.arg().unwrap(), false, false);
            out.push(')');
        }
        jpi::Exists => {
            out.push_str("exists (");
            print(out, v.arg().unwrap(), false, false);
            out.push(')');
        }
        jpi::Last => out.push_str("last"),
        jpi::LikeRegex => {
            let Val::Regex {
                expr,
                pattern,
                flags,
            } = &v.v
            else {
                unreachable!()
            };
            if brackets {
                out.push('(');
            }
            sub(out, expr);
            out.push_str(" like_regex ");
            escape_json(out, pattern);
            if *flags != 0 {
                out.push_str(" flag \"");
                for (bit, c) in [
                    (JSP_REGEX_ICASE, 'i'),
                    (JSP_REGEX_DOTALL, 's'),
                    (JSP_REGEX_MLINE, 'm'),
                    (JSP_REGEX_WSPACE, 'x'),
                    (JSP_REGEX_QUOTE, 'q'),
                ] {
                    if flags & bit != 0 {
                        out.push(c);
                    }
                }
                out.push('"');
            }
            if brackets {
                out.push(')');
            }
        }
        jpi::Decimal => {
            out.push_str(".decimal(");
            if let Some(l) = v.left() {
                print(out, l, false, false);
            }
            if let Some(r) = v.right() {
                out.push(',');
                print(out, r, false, false);
            }
            out.push(')');
        }
        jpi::StrReplace | jpi::StrSplitPart => {
            out.push('.');
            out.push_str(operation_name(v.t));
            out.push('(');
            print(out, v.left().unwrap(), false, false);
            out.push(',');
            print(out, v.right().unwrap(), false, false);
            out.push(')');
        }
        jpi::Datetime
        | jpi::Time
        | jpi::TimeTz
        | jpi::Timestamp
        | jpi::TimestampTz
        | jpi::StrLtrim
        | jpi::StrRtrim
        | jpi::StrBtrim => {
            out.push('.');
            out.push_str(operation_name(v.t));
            out.push('(');
            if let Some(a) = v.arg() {
                print(out, a, false, false);
            }
            out.push(')');
        }
        t => {
            out.push('.');
            out.push_str(operation_name(t));
            out.push_str("()");
        }
    }
    if let Some(n) = &v.next {
        print(out, n, true, true);
    }
}

/// `jsonPathToCstring`.
pub fn to_string(p: &JsonPath) -> String {
    let mut out = String::new();
    if !p.lax {
        out.push_str("strict ");
    }
    print(&mut out, &p.expr, false, true);
    out
}

// ---- type I/O ------------------------------------------------------------

/// `jsonpath_in`.
pub fn jsonpath_in(s: &str) -> Result<Vec<u8>> {
    match parse(s)? {
        None => Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "jsonpath", s
        )),
        Some(p) => encode(&p),
    }
}

/// `jsonpath_out`.
pub fn jsonpath_out(b: &[u8]) -> String {
    decode(b).map_or_else(|e| e.message.render(), |p| to_string(&p))
}

/// `jsonpath_send`: version 1, then the text.
pub fn jsonpath_send(b: &[u8]) -> Vec<u8> {
    let mut out = vec![JSONPATH_VERSION as u8];
    out.extend_from_slice(jsonpath_out(b).as_bytes());
    out
}

/// `jsonpath_recv`.
pub fn jsonpath_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    let version = getbyte(buf)?;
    if version as u32 != JSONPATH_VERSION {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unsupported jsonpath version number: %d", version as i32
        ));
    }
    jsonpath_in(getmsgtext(buf)?)
}

/// jsonpath's [`crate::TypeIo`].
pub(crate) fn type_io() -> Option<crate::TypeIo> {
    Some(crate::TypeIo {
        input: |s, _| jsonpath_in(s).map(Datum::from_bytes),
        output: |d, _| jsonpath_out(d.as_bytes()),
        recv: |b, _| jsonpath_recv(b).map(Datum::from_bytes),
        send: |d| jsonpath_send(d.as_bytes()),
        input_cx: None,
        output_cx: None,
    })
}
