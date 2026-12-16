//! Errors and notices, Postgres style.
//!
//! Every message keeps its English printf-style format string (the gettext
//! msgid, byte-identical to upstream) plus its arguments, and is rendered late.
//! That lets the client and the server log each pick their own language, and
//! lets us reuse upstream's `.po` translations unchanged.

use std::fmt;

pub mod catalog;
pub mod stack;
pub use catalog::{Catalog, catalog_for, message_id};
pub use stack::{check_stack_depth, check_stack_depth_unwind};

/// A five-character SQLSTATE code.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SqlState(pub [u8; 5]);

impl SqlState {
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap()
    }
}

impl fmt::Debug for SqlState {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// SQLSTATE constants, generated from upstream's errcodes.txt.
/// Names drop the `ERRCODE_` prefix: `sqlstate::DIVISION_BY_ZERO`.
pub mod sqlstate {
    use super::SqlState;
    include!(concat!(env!("OUT_DIR"), "/sqlstate.rs"));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Debug5,
    Debug4,
    Debug3,
    Debug2,
    Debug1,
    Log,
    Info,
    Notice,
    Warning,
    Error,
    Fatal,
    Panic,
}

impl Severity {
    /// The untranslated name (the protocol's `V` field).
    pub fn name(self) -> &'static str {
        match self {
            Severity::Debug5
            | Severity::Debug4
            | Severity::Debug3
            | Severity::Debug2
            | Severity::Debug1 => "DEBUG",
            Severity::Log => "LOG",
            Severity::Info => "INFO",
            Severity::Notice => "NOTICE",
            Severity::Warning => "WARNING",
            Severity::Error => "ERROR",
            Severity::Fatal => "FATAL",
            Severity::Panic => "PANIC",
        }
    }
}

/// One printf argument.
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    Str(String),
    Int(i64),
    UInt(u64),
    Float(f64),
    /// A nested message, itself a msgid (e.g. scan.l's `"%s at or near \"%s\""`
    /// takes `"syntax error"`). Rendered with `%s`.
    Msg(Msg),
    /// Last argument of a plural [`Msg`]: (plural msgid, count). Never printed.
    Plural(&'static str, u64),
}

macro_rules! arg_from {
    ($variant:ident, $conv:ty: $($t:ty),*) => {$(
        impl From<$t> for Arg { fn from(v: $t) -> Arg { Arg::$variant(v as $conv) } }
    )*};
}
arg_from!(Int, i64: i8, i16, i32, i64, isize);
arg_from!(UInt, u64: u8, u16, u32, u64, usize);
arg_from!(Float, f64: f32, f64);
impl From<&str> for Arg {
    fn from(v: &str) -> Arg {
        Arg::Str(v.to_owned())
    }
}
impl From<String> for Arg {
    fn from(v: String) -> Arg {
        Arg::Str(v)
    }
}
impl From<&String> for Arg {
    fn from(v: &String) -> Arg {
        Arg::Str(v.clone())
    }
}
impl From<Msg> for Arg {
    fn from(v: Msg) -> Arg {
        Arg::Msg(v)
    }
}
impl From<char> for Arg {
    fn from(v: char) -> Arg {
        Arg::Str(v.to_string())
    }
}

/// A message not yet rendered: msgid plus arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct Msg {
    pub id: &'static str,
    pub args: Vec<Arg>,
}

impl Msg {
    /// A message with no arguments.
    pub fn new(id: &'static str) -> Msg {
        Msg {
            id,
            args: Vec::new(),
        }
    }
    /// A plural message, `ngettext(singular, plural, n)`: `id` is the singular
    /// and `n` selects the form. The plural msgid rides as a trailing
    /// [`Arg::Plural`] (not a field, so `Msg { id, args }` literals elsewhere
    /// keep compiling); `args` are the printf arguments, as usual.
    pub fn plural(id: &'static str, plural: &'static str, n: u64, mut args: Vec<Arg>) -> Msg {
        args.push(Arg::Plural(plural, n));
        Msg { id, args }
    }
    fn plural_form(&self) -> Option<(&'static str, u64)> {
        match self.args.last() {
            Some(Arg::Plural(p, n)) => Some((*p, *n)),
            _ => None,
        }
    }
    /// Render with a translated format string (or `self.id` for English).
    pub fn render_with(&self, fmt: &str) -> String {
        printf(fmt, &self.args)
    }
    pub fn render(&self) -> String {
        self.render_in(None)
    }
    /// Translate the msgid in `cat` (English when `None` or untranslated),
    /// then format with the arguments.
    pub fn render_in(&self, cat: Option<&Catalog>) -> String {
        let fmt = match (cat, self.plural_form()) {
            (Some(c), Some((p, n))) => c.ngettext(self.id, p, n),
            (Some(c), None) => c.gettext(self.id),
            (None, Some((p, n))) => {
                if n == 1 {
                    self.id
                } else {
                    p
                }
            }
            (None, None) => self.id,
        };
        printf_in(fmt, &self.args, cat)
    }
}

/// An error or notice report (upstream's ErrorData).
#[derive(Clone, Debug, PartialEq)]
pub struct PgError(Box<ErrorData>);

impl std::ops::Deref for PgError {
    type Target = ErrorData;
    fn deref(&self) -> &ErrorData {
        &self.0
    }
}
impl std::ops::DerefMut for PgError {
    fn deref_mut(&mut self) -> &mut ErrorData {
        &mut self.0
    }
}

/// The payload of a [`PgError`], boxed so `Result<T, PgError>` stays small.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorData {
    pub severity: Severity,
    pub code: SqlState,
    pub message: Msg,
    pub detail: Option<Msg>,
    pub hint: Option<Msg>,
    pub context: Option<Msg>,
    /// 1-based character position in the query text (protocol field `P`).
    pub position: Option<u32>,
    /// A position in `internal_query` (`p`), and that internally generated
    /// query (`q`), e.g. a PL/pgSQL function body or expression.
    pub internal_position: Option<u32>,
    pub internal_query: Option<String>,
    pub schema: Option<String>,
    pub table: Option<String>,
    pub column: Option<String>,
    pub datatype: Option<String>,
    pub constraint: Option<String>,
    /// Where the error was raised (protocol fields `F`, `L`): the Rust
    /// source file and line, for `\errverbose`.
    pub location: Option<(&'static str, u32)>,
}

pub type Result<T, E = PgError> = std::result::Result<T, E>;

impl PgError {
    #[track_caller]
    pub fn new(severity: Severity, code: SqlState, id: &'static str, args: Vec<Arg>) -> PgError {
        let at = std::panic::Location::caller();
        PgError(Box::new(ErrorData {
            location: Some((at.file(), at.line())),
            severity,
            code,
            message: Msg { id, args },
            detail: None,
            hint: None,
            context: None,
            position: None,
            internal_position: None,
            internal_query: None,
            schema: None,
            table: None,
            column: None,
            datatype: None,
            constraint: None,
        }))
    }
    pub fn detail(mut self, id: &'static str, args: Vec<Arg>) -> Self {
        self.detail = Some(Msg { id, args });
        self
    }
    pub fn hint(mut self, id: &'static str, args: Vec<Arg>) -> Self {
        self.hint = Some(Msg { id, args });
        self
    }
    pub fn position(mut self, pos: u32) -> Self {
        self.position = Some(pos);
        self
    }
}

impl fmt::Display for PgError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}:  {}", self.severity.name(), self.message.render())
    }
}

impl std::error::Error for PgError {}

/// `error!(sqlstate::SYNTAX_ERROR, "syntax error at or near \"%s\"", tok)`
/// The format string must be the exact upstream msgid.
#[macro_export]
macro_rules! error {
    ($code:expr, $fmt:literal $(, $arg:expr)* $(,)?) => {
        $crate::PgError::new($crate::Severity::Error, $code, $fmt, vec![$($crate::Arg::from($arg)),*])
    };
}

/// Like `error!` with an explicit severity: `report!(Notice, code, "...")`.
#[macro_export]
macro_rules! report {
    ($sev:ident, $code:expr, $fmt:literal $(, $arg:expr)* $(,)?) => {
        $crate::PgError::new($crate::Severity::$sev, $code, $fmt, vec![$($crate::Arg::from($arg)),*])
    };
}

/// Build the argument vector for `.detail(...)` / `.hint(...)`.
#[macro_export]
macro_rules! args {
    ($($arg:expr),* $(,)?) => { vec![$($crate::Arg::from($arg)),*] };
}

/// C printf subset used by upstream messages: `%%`, `%N$` positions, flags
/// `-0+ #`, width and precision (incl. `*`), length modifiers (ignored), and
/// conversions `s d i u ld lld zu x X o c f g e`. `%m` (strerror) takes its text
/// as the next argument, like `%s`.
pub fn printf(fmt: &str, args: &[Arg]) -> String {
    printf_in(fmt, args, None)
}

/// [`printf`], rendering nested `Arg::Msg` messages in `cat`.
pub fn printf_in(fmt: &str, args: &[Arg], cat: Option<&Catalog>) -> String {
    let mut out = String::with_capacity(fmt.len() + 16);
    let mut next = 0usize;
    let mut take = |pos: Option<usize>| -> Option<&Arg> {
        let i = pos.unwrap_or_else(|| {
            next += 1;
            next - 1
        });
        args.get(i)
    };
    let b = fmt.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            let start = i;
            while i < b.len() && b[i] != b'%' {
                i += 1;
            }
            out.push_str(&fmt[start..i]);
            continue;
        }
        i += 1;
        if i < b.len() && b[i] == b'%' {
            out.push('%');
            i += 1;
            continue;
        }
        let num = |i: &mut usize| {
            let s = *i;
            while *i < b.len() && b[*i].is_ascii_digit() {
                *i += 1;
            }
            fmt[s..*i].parse::<usize>().ok()
        };
        // Positional "%N$".
        let save = i;
        let mut pos = None;
        if let Some(n) = num(&mut i) {
            if i < b.len() && b[i] == b'$' {
                pos = Some(n - 1);
                i += 1;
            } else {
                i = save;
            }
        }
        let (mut left, mut zero, mut plus) = (false, false, false);
        while i < b.len() && matches!(b[i], b'-' | b'0' | b'+' | b' ' | b'#') {
            match b[i] {
                b'-' => left = true,
                b'0' => zero = true,
                b'+' => plus = true,
                _ => {}
            }
            i += 1;
        }
        let width = if i < b.len() && b[i] == b'*' {
            i += 1;
            match take(None) {
                Some(Arg::Int(w)) => {
                    if *w < 0 {
                        left = true;
                    }
                    Some(w.unsigned_abs() as usize)
                }
                Some(Arg::UInt(w)) => Some(*w as usize),
                _ => None,
            }
        } else {
            num(&mut i)
        };
        let mut prec = None;
        if i < b.len() && b[i] == b'.' {
            i += 1;
            prec = if i < b.len() && b[i] == b'*' {
                i += 1;
                match take(None) {
                    Some(Arg::Int(p)) if *p >= 0 => Some(*p as usize),
                    Some(Arg::UInt(p)) => Some(*p as usize),
                    _ => None,
                }
            } else {
                Some(num(&mut i).unwrap_or(0))
            };
        }
        while i < b.len() && matches!(b[i], b'l' | b'h' | b'z' | b'j' | b't' | b'L' | b'q') {
            i += 1;
        }
        let Some(&conv) = b.get(i) else { break };
        i += 1;
        let arg = take(pos);
        let int = |a: Option<&Arg>| -> i128 {
            match a {
                Some(Arg::Int(v)) => *v as i128,
                Some(Arg::UInt(v)) => *v as i128,
                Some(Arg::Float(v)) => *v as i128,
                Some(Arg::Str(s)) => s.parse().unwrap_or(0),
                Some(Arg::Msg(_) | Arg::Plural(..)) | None => 0,
            }
        };
        let mut s = match conv {
            b's' | b'm' => {
                let mut s = match arg {
                    Some(Arg::Str(s)) => s.clone(),
                    Some(Arg::Int(v)) => v.to_string(),
                    Some(Arg::UInt(v)) => v.to_string(),
                    Some(Arg::Float(v)) => v.to_string(),
                    Some(Arg::Msg(m)) => m.render_in(cat),
                    Some(Arg::Plural(..)) => String::new(),
                    None => "(null)".into(),
                };
                if let Some(p) = prec {
                    // Precision counts bytes in C; cut on a char boundary.
                    let mut end = p.min(s.len());
                    while !s.is_char_boundary(end) {
                        end -= 1;
                    }
                    s.truncate(end);
                }
                s
            }
            b'd' | b'i' | b'u' => {
                let v = int(arg);
                if plus && v >= 0 {
                    format!("+{v}")
                } else {
                    v.to_string()
                }
            }
            b'x' => format!("{:x}", int(arg)),
            b'X' => format!("{:X}", int(arg)),
            b'o' => format!("{:o}", int(arg)),
            b'c' => match arg {
                Some(Arg::Str(s)) => s.chars().next().map(String::from).unwrap_or_default(),
                a => char::from_u32(int(a) as u32)
                    .map(String::from)
                    .unwrap_or_default(),
            },
            b'f' | b'g' | b'e' => {
                let v = match arg {
                    Some(Arg::Float(v)) => *v,
                    a => int(a) as f64,
                };
                match conv {
                    b'f' => format!("{:.*}", prec.unwrap_or(6), v),
                    b'e' => format!("{:.*e}", prec.unwrap_or(6), v),
                    _ => fmt_g(v, prec.unwrap_or(6)),
                }
            }
            _ => String::new(),
        };
        if let Some(w) = width {
            let len = s.chars().count();
            if len < w {
                let pad = w - len;
                if left {
                    s.extend(std::iter::repeat_n(' ', pad));
                } else if zero && conv != b's' {
                    let neg = s.starts_with(['-', '+']) as usize;
                    s.insert_str(neg, &"0".repeat(pad));
                } else {
                    s.insert_str(0, &" ".repeat(pad));
                }
            }
        }
        out.push_str(&s);
    }
    out
}

/// C `%.<prec>g` (glibc spelling of inf/nan).
pub fn fmt_g(v: f64, prec: usize) -> String {
    if v.is_nan() {
        return "nan".into();
    }
    let sign = if v.is_sign_negative() { "-" } else { "" };
    let a = v.abs();
    if a.is_infinite() {
        return format!("{sign}inf");
    }
    let p = prec.max(1) as i32;
    let e = format!("{:.*e}", (p - 1) as usize, a);
    let (mant, x) = e.split_once('e').unwrap();
    let x: i32 = x.parse().unwrap();
    let trim = |s: &str| {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_string()
        } else {
            s.to_string()
        }
    };
    if x < -4 || x >= p {
        let sgn = if x < 0 { '-' } else { '+' };
        format!("{sign}{}e{sgn}{:02}", trim(mant), x.abs())
    } else {
        format!("{sign}{}", trim(&format!("{:.*}", (p - 1 - x) as usize, a)))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn pgerror_is_pointer_sized() {
        assert_eq!(
            std::mem::size_of::<super::PgError>(),
            std::mem::size_of::<usize>()
        );
    }

    use super::*;

    #[test]
    fn printf_subset() {
        let a = |v: Vec<Arg>| v;
        assert_eq!(printf("100%%", &[]), "100%");
        assert_eq!(
            printf(
                "invalid input syntax for type %s: \"%s\"",
                &a(args!["integer", "abc"])
            ),
            "invalid input syntax for type integer: \"abc\""
        );
        assert_eq!(printf("%2$s then %1$s", &a(args!["a", "b"])), "b then a");
        assert_eq!(
            printf("[%5d|%-5d|%05d]", &a(args![42, 42, -42])),
            "[   42|42   |-0042]"
        );
        assert_eq!(printf("%.*s!", &a(args![3, "abcdef"])), "abc!");
        assert_eq!(
            printf("%lu %lld %zu %x", &a(args![1u64, -2i64, 3usize, 255])),
            "1 -2 3 ff"
        );
        assert_eq!(printf("%.2f", &a(args![1.005f64])), "1.00");
        assert_eq!(
            printf(
                "%g %g %g %g %g",
                &a(args![10000.0, 1e-5, 1.5e300, 0.1, 123456789.0])
            ),
            "10000 1e-05 1.5e+300 0.1 1.23457e+08"
        );
        assert_eq!(printf("%g", &a(args![f64::MAX])), "1.79769e+308");
        assert_eq!(
            printf("x: %m", &a(args!["No such file"])),
            "x: No such file"
        );
        assert_eq!(
            printf("%s at end of input", &a(args![Msg::new("syntax error")])),
            "syntax error at end of input"
        );
    }

    #[test]
    fn german_and_english_from_one_error() {
        let de = catalog_for("de_DE.UTF-8").expect("de.po");
        let e = error!(
            sqlstate::UNDEFINED_TABLE,
            "relation \"%s\" does not exist", "t"
        )
        .detail(
            "Returned type %s does not match expected type %s in column \"%s\" (position %d).",
            args!["integer", "text", "c", 4],
        );
        assert_eq!(e.message.render(), "relation \"t\" does not exist");
        assert_eq!(
            e.message.render_in(Some(&de)),
            "Relation »t« existiert nicht"
        );
        // translation reorders arguments with %N$
        let d = e.detail.as_ref().unwrap();
        assert_eq!(
            d.render_in(Some(&de)),
            "Zurückgegebener Typ integer stimmt in Spalte »c« (Position 4) nicht mit erwartetem Typ text überein."
        );
        assert!(d.render().ends_with("(position 4)."));
        // nested messages are translated too
        let n = Msg {
            id: "%s at or near \"%s\"",
            args: args![Msg::new("syntax error"), "x"],
        };
        assert_eq!(n.render_in(Some(&de)), "Syntaxfehler bei »x«");
        assert_eq!(catalog_for("C").map(|_| ()), None);
        assert_eq!(catalog_for("xx_XX").map(|_| ()), None);
        assert_eq!(message_id("a"), "af63dc4c8601ec8c");
    }

    #[test]
    fn plural_forms() {
        let one = "database \"%s\" must be vacuumed before %u more MultiXactId is used";
        let many = "database \"%s\" must be vacuumed before %u more MultiXactIds are used";
        let m = |n| Msg::plural(one, many, n, args!["d", n]);
        let de = catalog_for("de").unwrap();
        assert_eq!(m(1).render(), one.replace("%s", "d").replace("%u", "1"));
        assert_eq!(m(2).render(), many.replace("%s", "d").replace("%u", "2"));
        assert!(
            m(1).render_in(Some(&de))
                .ends_with("weitere MultiXactId aufgebraucht ist")
        );
        assert!(
            m(5).render_in(Some(&de))
                .ends_with("weitere MultiXactIds aufgebraucht sind")
        );
        // Polish: three forms, n%10 rules
        let pl = Catalog::parse(
            "msgid \"\"\nmsgstr \"\"\n\"Plural-Forms: nplurals=3; plural=(n==1 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);\\n\"\n\n\
             msgid \"%d file\"\nmsgid_plural \"%d files\"\nmsgstr[0] \"a\"\nmsgstr[1] \"b\"\nmsgstr[2] \"c\"\n",
        );
        let f = |n| pl.ngettext("%d file", "%d files", n);
        assert_eq!((f(1), f(2), f(5), f(22), f(12)), ("a", "b", "c", "b", "c"));
    }

    #[test]
    fn po_parser() {
        let c = Catalog::parse(
            "#, fuzzy\nmsgid \"skipped\"\nmsgstr \"x\"\n\n\
             msgid \"empty\"\nmsgstr \"\"\n\n\
             msgctxt \"ctx\"\nmsgid \"m\"\nmsgstr \"ctx-m\"\n\n\
             #, c-format\nmsgid \"multi\"\nmsgstr \"\"\n\"a\\n\"\n\"b \\\"q\\\"\"\n",
        );
        assert_eq!(c.gettext("skipped"), "skipped");
        assert_eq!(c.gettext("empty"), "empty");
        assert_eq!(c.gettext("m"), "m");
        assert_eq!(c.pgettext("ctx", "m"), "ctx-m");
        assert_eq!(c.gettext("multi"), "a\nb \"q\"");
    }

    #[test]
    fn sqlstate_generated() {
        assert_eq!(sqlstate::DIVISION_BY_ZERO.as_str(), "22012");
        assert_eq!(sqlstate::SYNTAX_ERROR.as_str(), "42601");
        let e = error!(
            sqlstate::SYNTAX_ERROR,
            "syntax error at or near \"%s\"", "FROM"
        )
        .position(8);
        assert_eq!(e.to_string(), "ERROR:  syntax error at or near \"FROM\"");
        assert_eq!(e.position, Some(8));
    }
}
