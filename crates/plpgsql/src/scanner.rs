//! The PL/pgSQL scanner (pl_scanner.c): the core lexer with PL/pgSQL's
//! reserved keywords, `<<`, `>>` and `#` split out of operators, a
//! pushback stack, and line numbers. Identifier classification (variable,
//! unreserved keyword, word) needs the compiler's namespace, so it is in
//! [`crate::gram`] (`plpgsql_yylex`).

use errors::PgError;
use parser::{Keyword, Lexer, TokenKind};

macro_rules! keywords {
    ($($kw:ident = $text:literal),* $(,)?) => {
        /// PL/pgSQL keywords (pl_reserved_kwlist.h, pl_unreserved_kwlist.h).
        #[allow(non_camel_case_types, clippy::upper_case_acronyms)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Kw { $($kw),* }
        impl Kw {
            pub fn text(self) -> &'static str {
                match self { $(Kw::$kw => $text),* }
            }
            fn lookup(s: &str) -> Option<Kw> {
                match s { $($text => Some(Kw::$kw),)* _ => None }
            }
        }
    };
}

keywords! {
    // reserved
    ALL = "all", BEGIN = "begin", BY = "by", CASE = "case", DECLARE = "declare",
    ELSE = "else", END = "end", FOR = "for", FOREACH = "foreach", FROM = "from",
    IF = "if", IN = "in", INTO = "into", LOOP = "loop", NOT = "not", NULL = "null",
    OR = "or", THEN = "then", TO = "to", USING = "using", WHEN = "when", WHILE = "while",
    // unreserved
    ABSOLUTE = "absolute", ALIAS = "alias", AND = "and", ARRAY = "array", ASSERT = "assert",
    BACKWARD = "backward", CALL = "call", CHAIN = "chain", CLOSE = "close",
    COLLATE = "collate", COLUMN = "column", COLUMN_NAME = "column_name", COMMIT = "commit",
    CONSTANT = "constant", CONSTRAINT = "constraint", CONSTRAINT_NAME = "constraint_name",
    CONTINUE = "continue", CURRENT = "current", CURSOR = "cursor", DATATYPE = "datatype",
    DEBUG = "debug", DEFAULT = "default", DETAIL = "detail", DIAGNOSTICS = "diagnostics",
    DO = "do", DUMP = "dump", ELSEIF = "elseif", ELSIF = "elsif", ERRCODE = "errcode",
    ERROR = "error", EXCEPTION = "exception", EXECUTE = "execute", EXIT = "exit",
    FETCH = "fetch", FIRST = "first", FORWARD = "forward", GET = "get", HINT = "hint",
    IMPORT = "import", INFO = "info", INSERT = "insert", IS = "is", LAST = "last",
    LOG = "log", MERGE = "merge", MESSAGE = "message", MESSAGE_TEXT = "message_text",
    MOVE = "move", NEXT = "next", NO = "no", NOTICE = "notice", OPEN = "open",
    OPTION = "option", PERFORM = "perform", PG_CONTEXT = "pg_context",
    PG_DATATYPE_NAME = "pg_datatype_name", PG_EXCEPTION_CONTEXT = "pg_exception_context",
    PG_EXCEPTION_DETAIL = "pg_exception_detail", PG_EXCEPTION_HINT = "pg_exception_hint",
    PG_ROUTINE_OID = "pg_routine_oid", PRINT_STRICT_PARAMS = "print_strict_params",
    PRIOR = "prior", QUERY = "query", RAISE = "raise", RELATIVE = "relative",
    RETURN = "return", RETURNED_SQLSTATE = "returned_sqlstate", REVERSE = "reverse",
    ROLLBACK = "rollback", ROW_COUNT = "row_count", ROWTYPE = "rowtype", SCHEMA = "schema",
    SCHEMA_NAME = "schema_name", SCROLL = "scroll", SLICE = "slice", SQLSTATE = "sqlstate",
    STACKED = "stacked", STRICT = "strict", TABLE = "table", TABLE_NAME = "table_name",
    TYPE = "type", USE_COLUMN = "use_column", USE_VARIABLE = "use_variable",
    VARIABLE_CONFLICT = "variable_conflict", WARNING = "warning",
}

impl Kw {
    pub fn reserved(self) -> bool {
        (self as u8) <= Kw::WHILE as u8
    }

    /// `plpgsql_token_is_unreserved_keyword`.
    pub fn unreserved(self) -> bool {
        !self.reserved()
    }

    /// A reserved keyword (the core lexer's keyword list in PL/pgSQL).
    pub fn reserved_lookup(s: &str) -> Option<Kw> {
        Kw::lookup(s).filter(|k| k.reserved())
    }

    /// An unreserved keyword.
    pub fn unreserved_lookup(s: &str) -> Option<Kw> {
        Kw::lookup(s).filter(|k| k.unreserved()).map(|k| match k {
            Kw::ELSEIF => Kw::ELSIF,
            k => k,
        })
    }
}

/// A PL/pgSQL token.
#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Eof,
    /// The core's IDENT, before classification.
    Ident(String),
    /// `$n`, as its text.
    Param(String),
    SConst(String),
    IConst(i32),
    /// Other core tokens that only matter as text (FCONST, BCONST, XCONST,
    /// USCONST, UIDENT).
    Other,
    Op(String),
    Typecast,
    DotDot,
    ColonEquals,
    EqualsGreater,
    LessEquals,
    GreaterEquals,
    NotEquals,
    Char(char),
    LessLess,
    GreaterGreater,
    Kw(Kw),
    /// T_WORD: an identifier that is no variable.
    Word {
        ident: String,
        quoted: bool,
    },
    /// T_CWORD: a qualified name that is no variable.
    CWord(Vec<String>),
    /// T_DATUM: a variable (or record field).
    Datum {
        dno: usize,
        ident: Option<String>,
        quoted: bool,
        idents: Vec<String>,
    },
}

impl Tok {
    /// The unreserved keyword this token is, if any.
    pub fn unreserved_kw(&self) -> Option<Kw> {
        match self {
            Tok::Kw(k) if k.unreserved() => Some(*k),
            _ => None,
        }
    }
}

/// A token and where it is (`TokenAuxData`).
#[derive(Clone, Debug)]
pub struct TokInfo {
    pub tok: Tok,
    pub loc: usize,
    pub len: usize,
}

/// `IdentifierLookup`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lookup {
    Normal,
    Declare,
    Expr,
}

pub struct Scanner<'a> {
    lexer: Lexer<'a>,
    pub src: &'a str,
    pushback: Vec<TokInfo>,
    pub notices: Vec<PgError>,
    /// `plpgsql_latest_lineno`.
    pub latest_lineno: std::cell::Cell<i32>,
}

impl<'a> Scanner<'a> {
    pub fn new(src: &'a str) -> Scanner<'a> {
        Scanner {
            lexer: Lexer::new(src, Default::default()),
            src,
            pushback: Vec::new(),
            notices: Vec::new(),
            latest_lineno: std::cell::Cell::new(1),
        }
    }

    /// `internal_yylex`.
    pub fn internal(&mut self) -> errors::Result<TokInfo> {
        if let Some(t) = self.pushback.pop() {
            return Ok(t);
        }
        let t = self.lexer.next_token();
        self.notices.extend(self.lexer.take_notices());
        let t = t?;
        let text = &self.src[t.start..t.end];
        let tok = match t.kind {
            TokenKind::Eof => Tok::Eof,
            // "n" before a quote is NCHAR only if that is a keyword.
            TokenKind::Keyword(Keyword::NCHAR) if t.end - t.start == 1 => Tok::Ident("n".into()),
            TokenKind::Keyword(k) => match Kw::reserved_lookup(k.text()) {
                Some(kw) => Tok::Kw(kw),
                None => Tok::Ident(k.text().into()),
            },
            TokenKind::Ident(s) => match Kw::reserved_lookup(&s) {
                Some(kw) if !text.starts_with('"') => Tok::Kw(kw),
                _ => Tok::Ident(s),
            },
            TokenKind::Param(_) => Tok::Param(text.into()),
            TokenKind::SConst(s) => Tok::SConst(s),
            TokenKind::IConst(i) => Tok::IConst(i),
            TokenKind::Op(s) => match s.as_str() {
                "<<" => Tok::LessLess,
                ">>" => Tok::GreaterGreater,
                "#" => Tok::Char('#'),
                _ => Tok::Op(s),
            },
            TokenKind::Typecast => Tok::Typecast,
            TokenKind::DotDot => Tok::DotDot,
            TokenKind::ColonEquals => Tok::ColonEquals,
            TokenKind::EqualsGreater => Tok::EqualsGreater,
            TokenKind::LessEquals => Tok::LessEquals,
            TokenKind::GreaterEquals => Tok::GreaterEquals,
            TokenKind::NotEquals => Tok::NotEquals,
            TokenKind::Char(c) => Tok::Char(c),
            _ => Tok::Other,
        };
        Ok(TokInfo {
            tok,
            loc: t.start,
            len: t.end - t.start,
        })
    }

    pub fn push_back(&mut self, t: TokInfo) {
        self.pushback.push(t);
    }

    /// `plpgsql_location_to_lineno`.
    pub fn lineno(&self, loc: usize) -> i32 {
        let n = self.src.as_bytes()[..loc.min(self.src.len())]
            .iter()
            .filter(|&&c| c == b'\n')
            .count() as i32
            + 1;
        self.latest_lineno.set(n);
        n
    }

    /// The 1-based character position of byte offset `loc`.
    pub fn char_pos(&self, loc: usize) -> u32 {
        parser::char_position(self.src, loc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        let mut s = Scanner::new("begin <<l>> x := $1 # y; \"End\" SELECT");
        let mut toks = Vec::new();
        loop {
            let t = s.internal().unwrap();
            if t.tok == Tok::Eof {
                break;
            }
            toks.push(t.tok);
        }
        assert_eq!(toks[0], Tok::Kw(Kw::BEGIN));
        assert_eq!(toks[1], Tok::LessLess);
        assert_eq!(toks[3], Tok::GreaterGreater);
        assert_eq!(toks[5], Tok::ColonEquals);
        assert_eq!(toks[6], Tok::Param("$1".into()));
        assert_eq!(toks[7], Tok::Char('#'));
        assert_eq!(toks[10], Tok::Ident("End".into()));
        assert_eq!(toks[11], Tok::Ident("select".into()));
        assert_eq!(Kw::unreserved_lookup("elseif"), Some(Kw::ELSIF));
        assert_eq!(s.lineno(5), 1);
    }
}
