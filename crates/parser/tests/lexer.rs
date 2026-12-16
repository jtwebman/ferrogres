//! Lexer tests: one per scan.l rule group, and every lexer error message.
//! Expected text and cursor positions come from upstream's regression files
//! (strings.out, numerology.out, create_am.out, create_view.out) where they exist,
//! otherwise from reading scan.l / parser.c.
#![allow(clippy::result_large_err)]

use TokenKind::*;
use errors::{PgError, Severity};
use parser::Keyword;
use parser::*;

fn opts() -> LexerOptions {
    LexerOptions::default()
}

fn stream(sql: &str, opts: LexerOptions) -> Result<(Vec<Token>, Vec<PgError>), PgError> {
    let mut ts = TokenStream::new(sql, opts);
    let mut v = Vec::new();
    loop {
        let t = ts.next_token()?;
        if t.kind == Eof {
            assert_eq!((t.start, t.end), (ts.sql().len(), ts.sql().len()));
            return Ok((v, ts.take_notices()));
        }
        v.push(t);
    }
}

fn toks_with(sql: &str, o: LexerOptions) -> Vec<TokenKind> {
    match stream(sql, o) {
        Ok((v, _)) => v.into_iter().map(|t| t.kind).collect(),
        Err(e) => panic!("{sql:?}: {e}"),
    }
}

fn toks(sql: &str) -> Vec<TokenKind> {
    toks_with(sql, opts())
}

fn error_with(sql: &str, o: LexerOptions) -> PgError {
    match stream(sql, o) {
        Ok((v, _)) => panic!("{sql:?}: expected an error, got {v:?}"),
        Err(e) => e,
    }
}

/// (message, cursor position)
fn err(sql: &str) -> (String, Option<u32>) {
    let e = error_with(sql, opts());
    assert_eq!(e.severity, Severity::Error);
    (e.message.render(), e.position)
}

/// (message, position, sqlstate, hint)
fn err_full(sql: &str) -> (String, Option<u32>, String, Option<String>) {
    let e = error_with(sql, opts());
    (
        e.message.render(),
        e.position,
        e.code.as_str().to_owned(),
        e.hint.clone().map(|h| h.render()),
    )
}

fn syntax(msg: &str, pos: u32) -> (String, Option<u32>) {
    (msg.to_owned(), Some(pos))
}

fn id(s: &str) -> TokenKind {
    Ident(s.into())
}
fn s(v: &str) -> TokenKind {
    SConst(v.into())
}
fn f(v: &str) -> TokenKind {
    FConst(v.into())
}
fn op(v: &str) -> TokenKind {
    Op(v.into())
}
fn kw(k: Keyword) -> TokenKind {
    TokenKind::Keyword(k)
}

#[test]
fn whitespace_and_comments() {
    assert_eq!(
        toks("-- c\n1 /* a /* b */ c */ 2\t\r\x0b\x0c3"),
        [IConst(1), IConst(2), IConst(3)]
    );
    assert_eq!(toks("1 -- no newline at end"), [IConst(1)]);
    assert_eq!(toks("1--x\r2"), [IConst(1), IConst(2)]);
    assert_eq!(
        toks("/**/1/***/2/*/ */3"),
        [IConst(1), IConst(2), IConst(3)]
    );
    assert_eq!(toks("/* a */* */"), [Char('*'), Op("*/".into())]);
    // A comment start ends an operator.
    assert_eq!(toks("+/*x*/1"), [Char('+'), IConst(1)]);
    assert_eq!(toks("@--x\n!=/**/"), [op("@"), NotEquals]);
    assert_eq!(
        err("select /* a /* b */"),
        syntax("unterminated /* comment at or near \"/* a /* b */\"", 8)
    );
    assert_eq!(
        err("/*/"),
        syntax("unterminated /* comment at or near \"/*/\"", 1)
    );
}

#[test]
fn identifiers_and_keywords() {
    assert_eq!(
        toks("SELECT Foo, fOO_$1, _x, été, ÉTÉ, Add"),
        [
            kw(Keyword::SELECT),
            id("foo"),
            Char(','),
            id("foo_$1"),
            Char(','),
            id("_x"),
            Char(','),
            id("été"),
            Char(','),
            id("ÉtÉ"), // only ASCII is downcased
            Char(','),
            kw(Keyword::ADD_P),
        ]
    );
    assert_eq!(toks("foo$$bar$$"), [id("foo$$bar$$")]);
    assert_eq!(Keyword::ADD_P.text(), "add");
    // Byte offsets.
    let (t, _) = stream("é  x", opts()).unwrap();
    assert_eq!((t[0].start, t[0].end, t[1].start, t[1].end), (0, 2, 4, 5));
}

#[test]
fn identifier_truncation_notice() {
    // create_view.out
    let long = format!("{}y", "x".repeat(63));
    let (t, notices) = stream(&long.to_uppercase(), opts()).unwrap();
    assert_eq!(t[0].kind, id(&"x".repeat(63)));
    assert_eq!(notices.len(), 1);
    let n = &notices[0];
    assert_eq!(n.severity, Severity::Notice);
    assert_eq!(n.code.as_str(), "42622");
    assert_eq!(n.position, None);
    assert_eq!(
        n.message.render(),
        format!(
            "identifier \"{}y\" will be truncated to \"{}\"",
            "x".repeat(63),
            "x".repeat(63)
        )
    );
    // Truncation stops on a character boundary: 32 x "é" is 64 bytes, keep 31.
    let (t, notices) = stream(&"é".repeat(32), opts()).unwrap();
    assert_eq!(t[0].kind, id(&"é".repeat(31)));
    assert_eq!(
        notices[0].message.render(),
        format!(
            "identifier \"{}\" will be truncated to \"{}\"",
            "é".repeat(32),
            "é".repeat(31)
        )
    );
    // 63 bytes is fine.
    let (_, notices) = stream(&"x".repeat(63), opts()).unwrap();
    assert!(notices.is_empty());
    // Quoted identifiers keep case and are truncated too.
    let (t, notices) = stream(&format!("\"{}\"", "Ab".repeat(40)), opts()).unwrap();
    assert_eq!(t[0].kind, id(&"Ab".repeat(40)[..63]));
    assert_eq!(notices.len(), 1);
}

#[test]
fn quoted_identifiers() {
    assert_eq!(
        toks(r#""Foo""Bar" "select""#),
        [id("Foo\"Bar"), id("select")]
    );
    // create_am.out
    assert_eq!(
        err(r#"CREATE TABLE i_am_a_failure() USING "";"#),
        syntax(r#"zero-length delimited identifier at or near """""#, 37)
    );
    assert_eq!(
        err("select \"abc"),
        syntax("unterminated quoted identifier at or near \"\"abc\"", 8)
    );
    // U&"..." (strings.out)
    assert_eq!(toks(r#"U&"d\0061t\+000061""#), [id("data")]);
    assert_eq!(
        toks(r#"U&"d*0061t\+000061" UESCAPE '*'"#),
        [id("dat\\+000061")]
    );
    assert_eq!(
        toks(r#"'tricky' AS U&"\" UESCAPE '!'"#),
        [s("tricky"), kw(Keyword::AS), id("\\")]
    );
    assert_eq!(
        err(r#"select U&"""#),
        syntax("zero-length delimited identifier at or near \"U&\"\"\"", 8)
    );
    assert_eq!(
        err("select u&\"x"),
        syntax("unterminated quoted identifier at or near \"u&\"x\"", 8)
    );
    // Truncated after de-escaping.
    let (t, notices) = stream(&format!("U&\"\\0041{}\"", "b".repeat(70)), opts()).unwrap();
    assert_eq!(t[0].kind, id(&format!("A{}", "b".repeat(62))));
    assert_eq!(notices.len(), 1);
    // {xufailed}: "u&" not followed by a quote.
    assert_eq!(toks("U&x"), [id("u"), op("&"), id("x")]);
}

#[test]
fn plain_strings() {
    assert_eq!(toks("'a''b' ''"), [s("a'b"), s("")]);
    // Continuation needs a newline in between; comments are allowed, /* */ is not.
    assert_eq!(toks("'a'\n'b'"), [s("ab")]);
    assert_eq!(toks("'a'\r'b'"), [s("ab")]);
    assert_eq!(toks("'a' \t-- c\n -- d\n  'b'\n\n'c'"), [s("abc")]);
    assert_eq!(toks("'a' 'b'"), [s("a"), s("b")]);
    assert_eq!(toks("'a'\n"), [s("a")]);
    assert_eq!(toks("'a'-1"), [s("a"), Char('-'), IConst(1)]);
    assert_eq!(toks("'a'\n-1"), [s("a"), Char('-'), IConst(1)]);
    assert_eq!(toks(r"'a\n'"), [s("a\\n")]); // standard_conforming_strings is always on in 19
    // strings.out: the third line is a separate token, and the grammar's error
    // text is exactly its span.
    let sql = "SELECT 'first line'\n' - next line' /* this comment is not allowed here */\n' - third line'\n\tAS \"Illegal comment within continuation\";";
    let (t, _) = stream(sql, opts()).unwrap();
    assert_eq!(t[1].kind, s("first line - next line"));
    assert_eq!(t[2].kind, s(" - third line"));
    let e = scanner_yyerror(sql, "syntax error", t[2].start, t[2].end);
    assert_eq!(
        e.message.render(),
        "syntax error at or near \"' - third line'\""
    );
    assert_eq!(e.code.as_str(), "42601");
    // Token span stops at the closing quote of the last piece.
    let (t, _) = stream("'a'\n'b'  x", opts()).unwrap();
    assert_eq!((t[0].start, t[0].end), (0, 7));
    assert_eq!(
        err("select 'abc"),
        syntax("unterminated quoted string at or near \"'abc\"", 8)
    );
    assert_eq!(
        err("select 'abc'\n'"),
        syntax("unterminated quoted string at or near \"'abc'\n'\"", 8)
    );
}

#[test]
fn extended_strings() {
    assert_eq!(
        toks(r"E'\b\f\n\r\t\v\q\\\'x' e''"),
        [s("\x08\x0c\n\r\t\x0bq\\'x"), s("")]
    );
    assert_eq!(toks(r"E'\101\60\7\1011'"), [s("A0\x07A1")]);
    assert_eq!(toks(r"E'\x41\x4\x4g\xg'"), [s("A\x04\x04gxg")]);
    assert_eq!(
        toks(r"E'\303\251' E'\xc3\xa9' E'\é'"),
        [s("é"), s("é"), s("é")]
    );
    assert_eq!(toks("E'a''b'"), [s("a'b")]);
    // Continuation stays in the E state.
    assert_eq!(toks("E'\\n'\n'\\t'"), [s("\n\t")]);
    // strings.out
    assert_eq!(
        toks(r"E'd\u0061t\U00000061' E'a\\b'"),
        [s("data"), s("a\\b")]
    );
    assert_eq!(
        toks(r"E'\uD83D\uDE00' E'\U0000D83D\uDE00'"),
        [s("😀"), s("😀")]
    );
    assert_eq!(
        err("select E'abc\\"),
        syntax("unterminated quoted string at or near \"E'abc\\\"", 8)
    );
}

#[test]
fn extended_string_errors() {
    let hint = Some("Unicode escapes must be \\uXXXX or \\UXXXXXXXX.".to_owned());
    // strings.out
    assert_eq!(
        err_full(r"SELECT E'wrong: \u061';"),
        (
            "invalid Unicode escape".into(),
            Some(17),
            "22025".into(),
            hint.clone()
        )
    );
    assert_eq!(
        err_full(r"SELECT E'wrong: \U0061';"),
        (
            "invalid Unicode escape".into(),
            Some(17),
            "22025".into(),
            hint.clone()
        )
    );
    assert_eq!(
        err(r"SELECT E'wrong: \udb99';"),
        syntax("invalid Unicode surrogate pair at or near \"'\"", 23)
    );
    assert_eq!(
        err(r"SELECT E'wrong: \udb99xy';"),
        syntax("invalid Unicode surrogate pair at or near \"x\"", 23)
    );
    assert_eq!(
        err(r"SELECT E'wrong: \udb99\\';"),
        syntax("invalid Unicode surrogate pair at or near \"\\\"", 23)
    );
    assert_eq!(
        err(r"SELECT E'wrong: \udb99\u0061';"),
        syntax("invalid Unicode surrogate pair at or near \"\\u0061\"", 23)
    );
    assert_eq!(
        err(r"SELECT E'wrong: \U0000db99\U00000061';"),
        syntax(
            "invalid Unicode surrogate pair at or near \"\\U00000061\"",
            27
        )
    );
    assert_eq!(
        err(r"SELECT E'wrong: \U002FFFFF';"),
        syntax(
            "invalid Unicode escape value at or near \"\\U002FFFFF\"",
            17
        )
    );
    // More of the same rules.
    assert_eq!(
        err(r"E'\uDC00'"),
        syntax("invalid Unicode surrogate pair at or near \"\\uDC00\"", 3)
    );
    assert_eq!(
        err(r"E'\u0000'"),
        syntax("invalid Unicode escape value at or near \"\\u0000\"", 3)
    );
    assert_eq!(
        err(r"E'\uD800"),
        syntax("invalid Unicode surrogate pair at end of input", 9)
    );
    assert_eq!(
        err(r"E'\uD800é'"),
        syntax("invalid Unicode surrogate pair at or near \"é\"", 9)
    );
    assert_eq!(err_full(r"E'\uD800\u12'").3, hint);
    assert_eq!(err_full(r"E'\u").0, "invalid Unicode escape");
    // pg_verifymbstr after unescaping (no cursor).
    let bad = |sql: &str| {
        let (m, p, code, _) = err_full(sql);
        assert_eq!((p, code.as_str()), (None, "22021"));
        m
    };
    assert_eq!(
        bad(r"E'\0'"),
        "invalid byte sequence for encoding \"UTF8\": 0x00"
    );
    assert_eq!(
        bad(r"E'a\x00b'"),
        "invalid byte sequence for encoding \"UTF8\": 0x00"
    );
    assert_eq!(
        bad(r"E'\777'"),
        "invalid byte sequence for encoding \"UTF8\": 0xff"
    );
    assert_eq!(
        bad(r"E'\xc3('"),
        "invalid byte sequence for encoding \"UTF8\": 0xc3 0x28"
    );
    assert_eq!(
        bad(r"E'\xc3'"),
        "invalid byte sequence for encoding \"UTF8\": 0xc3"
    );
    assert_eq!(
        bad(r"E'\xed\xa0\x80'"),
        "invalid byte sequence for encoding \"UTF8\": 0xed 0xa0 0x80"
    );
}

#[test]
fn backslash_quote() {
    let with = |bq, client_only| LexerOptions {
        backslash_quote: bq,
        client_only_encoding: client_only,
        server_encoding: None,
    };
    let sql = r"select E'\''";
    assert_eq!(
        toks_with(sql, with(BackslashQuote::SafeEncoding, false)),
        [kw(Keyword::SELECT), s("'")]
    );
    assert_eq!(
        toks_with(sql, with(BackslashQuote::On, true)),
        [kw(Keyword::SELECT), s("'")]
    );
    for o in [
        with(BackslashQuote::Off, false),
        with(BackslashQuote::SafeEncoding, true),
    ] {
        let e = error_with(sql, o);
        assert_eq!(e.message.render(), "unsafe use of \\' in a string literal");
        assert_eq!(e.code.as_str(), "22P06");
        assert_eq!(e.position, Some(8)); // the string's start
        assert_eq!(
            e.hint.clone().unwrap().render(),
            "Use '' to write quotes in strings. \\' is insecure in client-only encodings."
        );
    }
    // Plain strings never look at backslashes.
    assert_eq!(
        toks_with(r"'\'", with(BackslashQuote::Off, false)),
        [s("\\")]
    );
}

#[test]
fn unicode_strings() {
    // strings.out
    assert_eq!(toks(r"U&'d\0061t\+000061'"), [s("data")]);
    assert_eq!(
        toks(r"U&'d!0061t\+000061' UESCAPE '!'"),
        [s("dat\\+000061")]
    );
    assert_eq!(toks(r"U&'a\\b'"), [s("a\\b")]);
    assert_eq!(
        toks(r"U&' \' UESCAPE '!' AS x"),
        [s(" \\"), kw(Keyword::AS), id("x")]
    );
    assert_eq!(toks(r"u&'\D83D\DE00\+01F600'"), [s("😀😀")]);
    assert_eq!(toks("U&'d\\0061'\n't''a'"), [s("dat'a")]);
    // The merged token spans through the escape string.
    let (t, _) = stream("U&'x' UESCAPE '!' 1", opts()).unwrap();
    assert_eq!((t[0].start, t[0].end), (0, 17));
    let (t, _) = stream("U&'x' 1", opts()).unwrap();
    assert_eq!((t[0].start, t[0].end, &t[1].kind), (0, 5, &IConst(1)));
    // The raw tokens from the core lexer.
    let mut l = Lexer::new("U&'a' U&\"b\"", opts());
    assert_eq!(l.next_token().unwrap().kind, UsConst("a".into()));
    assert_eq!(l.next_token().unwrap().kind, UIdent("b".into()));
    assert_eq!(
        err("select U&'abc"),
        syntax("unterminated quoted string at or near \"U&'abc\"", 8)
    );
}

#[test]
fn unicode_string_errors() {
    let hint = Some("Unicode escapes must be \\XXXX or \\+XXXXXX.".to_owned());
    // strings.out
    let e = err_full(r"SELECT U&'wrong: \061';");
    assert_eq!(
        e,
        (
            "invalid Unicode escape".into(),
            Some(18),
            "42601".into(),
            hint.clone()
        )
    );
    assert_eq!(err_full(r"SELECT U&'wrong: \+0061';").1, Some(18));
    assert_eq!(
        err("SELECT U&'wrong: +0061' UESCAPE +;"),
        syntax(
            "UESCAPE must be followed by a simple string literal at or near \"+\"",
            33
        )
    );
    assert_eq!(
        err("SELECT U&'wrong: +0061' UESCAPE '+';"),
        syntax("invalid Unicode escape character at or near \"'+'\"", 33)
    );
    for sql in [
        r"SELECT U&'wrong: \db99';",
        r"SELECT U&'wrong: \db99xy';",
        r"SELECT U&'wrong: \db99\\';",
    ] {
        assert_eq!(
            err(sql),
            syntax("invalid Unicode surrogate pair", 23),
            "{sql}"
        );
    }
    assert_eq!(
        err(r"SELECT U&'wrong: \db99\0061';"),
        syntax("invalid Unicode surrogate pair", 23)
    );
    assert_eq!(
        err(r"SELECT U&'wrong: \+00db99\+000061';"),
        syntax("invalid Unicode surrogate pair", 26)
    );
    assert_eq!(
        err(r"SELECT U&'wrong: \+2FFFFF';"),
        syntax("invalid Unicode escape value", 18)
    );
    // More of the same rules.
    assert_eq!(
        err(r"U&'\dc00'"),
        syntax("invalid Unicode surrogate pair", 4)
    );
    assert_eq!(err(r"U&'\0000'"), syntax("invalid Unicode escape value", 4));
    assert_eq!(
        err("U&'x' UESCAPE"),
        syntax(
            "UESCAPE must be followed by a simple string literal at end of input",
            14
        )
    );
    assert_eq!(
        err("U&'x' UESCAPE U&'!'"),
        syntax(
            "UESCAPE must be followed by a simple string literal at or near \"U&'!'\"",
            15
        )
    );
    for esc in ["'ab'", "''", "'a'", "' '", "'\"'", "''''", "'é'"] {
        let sql = format!("U&'x' UESCAPE {esc}");
        let want = format!("invalid Unicode escape character at or near \"{esc}\"");
        assert_eq!(err(&sql), (want, Some(15)), "{sql}");
    }
    // Lexer errors in the lookahead token point at that token.
    assert_eq!(
        err("U&'x' 0x"),
        syntax("invalid hexadecimal integer at or near \"0x\"", 7)
    );
}

#[test]
fn bit_hex_and_national_strings() {
    assert_eq!(
        toks("B'1001' x'1F' b'' X''"),
        [
            BConst("b1001".into()),
            XConst("x1F".into()),
            BConst("b".into()),
            XConst("x".into())
        ]
    );
    assert_eq!(toks("B'10''01'"), [BConst("b10".into()), s("01")]);
    assert_eq!(toks("B'10'\n'01'"), [BConst("b1001".into())]);
    assert_eq!(
        err("select b'101"),
        syntax("unterminated bit string literal at or near \"b'101\"", 8)
    );
    assert_eq!(
        err("select X'1f"),
        syntax(
            "unterminated hexadecimal string literal at or near \"X'1f\"",
            8
        )
    );
    let (t, _) = stream("N'abc'", opts()).unwrap();
    assert_eq!(
        (&t[0].kind, t[0].start, t[0].end),
        (&kw(Keyword::NCHAR), 0, 1)
    );
    assert_eq!(t[1].kind, s("abc"));
}

#[test]
fn dollar_quoting() {
    assert_eq!(toks("$$a'b\\$$"), [s("a'b\\")]);
    assert_eq!(toks("$tag$a$b$$tag$"), [s("a$b$")]);
    assert_eq!(toks("$a$ $ab$ $a$"), [s(" $ab$ ")]);
    assert_eq!(toks("$a$x$a1 $a$"), [s("x$a1 ")]);
    assert_eq!(toks("$_é$x$_é$ $A$$a$$A$"), [s("x"), s("$a$")]);
    assert_eq!(toks("$a $"), [Char('$'), id("a"), Char('$')]);
    assert_eq!(
        err("select $x$abc$x"),
        syntax(
            "unterminated dollar-quoted string at or near \"$x$abc$x\"",
            8
        )
    );
    let (t, _) = stream("$q$x$q$ 1", opts()).unwrap();
    assert_eq!((t[0].start, t[0].end), (0, 7));
}

#[test]
fn params() {
    assert_eq!(
        toks("$1 $0 $007 $2147483647"),
        [Param(1), Param(0), Param(7), Param(2147483647)]
    );
    assert_eq!(toks("$1::int"), [Param(1), Typecast, kw(Keyword::INT_P)]);
    // numerology.out
    assert_eq!(
        err("PREPARE p1 AS SELECT $1a;"),
        syntax("trailing junk after parameter at or near \"$1a\"", 22)
    );
    assert_eq!(
        err("PREPARE p1 AS SELECT $0_1;"),
        syntax("trailing junk after parameter at or near \"$0_1\"", 22)
    );
    assert_eq!(
        err("PREPARE p1 AS SELECT $2147483648;"),
        syntax("parameter number too large at or near \"$2147483648\"", 22)
    );
}

#[test]
fn numbers() {
    // numerology.out
    assert_eq!(
        toks("0b100101 0o273 0x42F 0X42f 0B1 0O7"),
        [
            IConst(37),
            IConst(187),
            IConst(1071),
            IConst(1071),
            IConst(1),
            IConst(7)
        ]
    );
    for (sql, want) in [
        ("0b1111111111111111111111111111111", IConst(2147483647)),
        (
            "0b10000000000000000000000000000000",
            f("0b10000000000000000000000000000000"),
        ),
        ("0o17777777777", IConst(2147483647)),
        ("0o20000000000", f("0o20000000000")),
        ("0x7FFFFFFF", IConst(2147483647)),
        ("0x80000000", f("0x80000000")),
        ("2147483647", IConst(2147483647)),
        ("2147483648", f("2147483648")),
        ("99999999999999999999999", f("99999999999999999999999")),
        ("007", IConst(7)),
        ("1_000_000", IConst(1000000)),
        ("1_2_3", IConst(123)),
        ("0x1EEE_FFFF", IConst(518979583)),
        ("0o2_73", IConst(187)),
        ("0b_10_0101", IConst(37)),
        ("0x_1", IConst(1)),
        ("1_000.000_005", f("1_000.000_005")),
        ("1_000.", f("1_000.")),
        (".000_005", f(".000_005")),
        ("1_000.5e0_1", f("1_000.5e0_1")),
        ("1.5", f("1.5")),
        (".5", f(".5")),
        ("1e5", f("1e5")),
        ("1.e5", f("1.e5")),
        ("1.5E-3", f("1.5E-3")),
        (".5e+3", f(".5e+3")),
    ] {
        assert_eq!(toks(sql), [want], "{sql}");
    }
    assert_eq!(toks("1_001..1_003"), [IConst(1001), DotDot, IConst(1003)]);
    assert_eq!(toks("1..10"), [IConst(1), DotDot, IConst(10)]);
    assert_eq!(toks("1...2"), [IConst(1), DotDot, f(".2")]);
    assert_eq!(toks("1.2.3"), [f("1.2"), f(".3")]);
    assert_eq!(toks("0x1.5"), [IConst(1), f(".5")]);
    assert_eq!(toks("1e+5-1"), [f("1e+5"), Char('-'), IConst(1)]);
    assert_eq!(toks("1$a"), [IConst(1), Char('$'), id("a")]);
    // numerology.out: these are not numbers.
    assert_eq!(toks("_100"), [id("_100")]);
    assert_eq!(toks("_1_000.5"), [id("_1_000"), f(".5")]);
    let (t, _) = stream("x 12 y", opts()).unwrap();
    assert_eq!((t[1].start, t[1].end), (2, 4));
}

#[test]
fn number_errors() {
    let junk = |text: &str| {
        syntax(
            &format!("trailing junk after numeric literal at or near \"{text}\""),
            8,
        )
    };
    // numerology.out, all as "SELECT <x>;"
    for (sql, text) in [
        ("123abc", "123abc"),
        ("0x0o", "0x0o"),
        ("0.a", "0.a"),
        ("0.0a", "0.0a"),
        (".0a", ".0a"),
        ("0.0e1a", "0.0e1a"),
        ("0.0e", "0.0e"),
        ("0.0e+a", "0.0e+"),
        ("1b", "1b"),
        ("0b0x", "0b0x"),
        ("1o", "1o"),
        ("0o0x", "0o0x"),
        ("1x", "1x"),
        ("0x0y", "0x0y"),
        ("100_", "100_"),
        ("100__000", "100__000"),
        ("1_000_.5", "1_000_"),
        ("1_000._5", "1_000._5"),
        ("1_000.5_", "1_000.5_"),
        ("1_000.5e_1", "1_000.5e_1"),
        // and more of the same rules
        ("1e", "1e"),
        ("1e-", "1e-"),
        ("1e5x", "1e5x"),
        ("1e+5x$y", "1e+5x$y"),
        ("1é", "1é"),
        ("0b102", "0b102"),
        ("0o8", "0o8"),
        ("0x1g", "0x1g"),
        ("0x__1", "0x__1"),
    ] {
        assert_eq!(err(&format!("SELECT {sql};")), junk(text), "{sql}");
    }
    assert_eq!(
        err("SELECT 0b;"),
        syntax("invalid binary integer at or near \"0b\"", 8)
    );
    assert_eq!(
        err("SELECT 0o;"),
        syntax("invalid octal integer at or near \"0o\"", 8)
    );
    assert_eq!(
        err("SELECT 0x;"),
        syntax("invalid hexadecimal integer at or near \"0x\"", 8)
    );
    assert_eq!(
        err("SELECT 0X_;"),
        syntax("invalid hexadecimal integer at or near \"0X_\"", 8)
    );
    // The cursor counts characters, not bytes.
    assert_eq!(
        err("SELECT 'é', 0x;"),
        syntax("invalid hexadecimal integer at or near \"0x\"", 13)
    );
}

#[test]
fn operators() {
    assert_eq!(
        toks("<> != => <= >= <=> ~ !~~ :: := .. : . @ ?- |/ */"),
        [
            NotEquals,
            NotEquals,
            EqualsGreater,
            LessEquals,
            GreaterEquals,
            op("<=>"),
            op("~"),
            op("!~~"),
            Typecast,
            ColonEquals,
            DotDot,
            Char(':'),
            Char('.'),
            op("@"),
            op("?-"),
            op("|/"),
            op("*/"),
        ]
    );
    assert_eq!(
        toks(", ( ) [ ] ; + - * / % ^ < > ="),
        ",()[];+-*/%^<>=".chars().map(Char).collect::<Vec<_>>()
    );
    // Trailing + and - come off unless a non-SQL operator char is present.
    assert_eq!(toks("a=-1"), [id("a"), Char('='), Char('-'), IConst(1)]);
    assert_eq!(toks("=-+"), [Char('='), Char('-'), Char('+')]);
    assert_eq!(toks("<=-"), [LessEquals, Char('-')]);
    assert_eq!(toks("<>+"), [NotEquals, Char('+')]);
    assert_eq!(toks("*-"), [Char('*'), Char('-')]);
    assert_eq!(toks("@-"), [op("@-")]);
    assert_eq!(toks("<%+-"), [op("<%+-")]);
    assert_eq!(toks("==-"), [op("=="), Char('-')]);
    // {other}
    assert_eq!(toks("{ } \\"), [Char('{'), Char('}'), Char('\\')]);
    // Operator length limit.
    assert_eq!(toks(&"~".repeat(63)), [op(&"~".repeat(63))]);
    let long = "~".repeat(64);
    assert_eq!(
        err(&long),
        syntax(&format!("operator too long at or near \"{long}\""), 1)
    );
}

#[test]
fn lookahead_tokens() {
    use Keyword as K;
    assert_eq!(
        toks("NOT IN NOT x NOT BETWEEN NOT LIKE NOT ILIKE NOT SIMILAR"),
        [
            NotLa,
            kw(K::IN_P),
            kw(K::NOT),
            id("x"),
            NotLa,
            kw(K::BETWEEN),
            NotLa,
            kw(K::LIKE),
            NotLa,
            kw(K::ILIKE),
            NotLa,
            kw(K::SIMILAR)
        ]
    );
    assert_eq!(
        toks(
            "NULLS FIRST NULLS LAST NULLS x WITH TIME WITH ORDINALITY WITH x WITHOUT TIME WITHOUT x"
        ),
        [
            NullsLa,
            kw(K::FIRST_P),
            NullsLa,
            kw(K::LAST_P),
            kw(K::NULLS_P),
            id("x"),
            WithLa,
            kw(K::TIME),
            WithLa,
            kw(K::ORDINALITY),
            kw(K::WITH),
            id("x"),
            WithoutLa,
            kw(K::TIME),
            kw(K::WITHOUT),
            id("x"),
        ]
    );
    assert_eq!(
        toks("FORMAT JSON FORMAT x not"),
        [FormatLa, kw(K::JSON), kw(K::FORMAT), id("x"), kw(K::NOT)]
    );
    // Lookahead into a lexer error reports that token.
    assert_eq!(
        err("NOT 'abc"),
        syntax("unterminated quoted string at or near \"'abc\"", 5)
    );
    // Spans are the keyword's own.
    let (t, _) = stream("x NOT IN", opts()).unwrap();
    assert_eq!((t[1].start, t[1].end), (2, 5));
}

#[test]
fn grammar_error_helper() {
    let sql = "SELECT 1 FROM";
    let e = scanner_yyerror(sql, "syntax error", sql.len(), sql.len());
    assert_eq!(e.message.render(), "syntax error at end of input");
    assert_eq!(e.position, Some(14));
    let e = scanner_yyerror("SELECT é FROM", "syntax error", 10, 14);
    assert_eq!(
        (e.message.render().as_str(), e.position),
        ("syntax error at or near \"FROM\"", Some(10))
    );
    assert_eq!(char_position("é", 1), 2); // mid-character offsets count that character
}

#[test]
fn input_ends_at_nul() {
    assert_eq!(toks("1\0 2"), [IConst(1)]);
}

/// Random short inputs from lexer-relevant characters: never panics, spans are
/// in order and on character boundaries, and error positions are in range.
#[test]
fn never_panics() {
    let alphabet: Vec<char> =
        "'\"$\\uUeEbBxXnN&0189afAF._-+*/<>=!~@#%^|`?:;,()[]{} \n\t\ré😀\u{a0}"
            .chars()
            .collect();
    let mut seed: u64 = 0x2545F4914F6CDD1D;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..50_000 {
        let len = (next() % 14) as usize;
        let sql: String = (0..len)
            .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
            .collect();
        let mut ts = TokenStream::new(&sql, opts());
        let mut last = 0;
        loop {
            match ts.next_token() {
                Ok(t) => {
                    assert!(
                        t.start >= last && t.start <= t.end && t.end <= sql.len(),
                        "{sql:?} {t:?}"
                    );
                    assert!(
                        sql.is_char_boundary(t.start) && sql.is_char_boundary(t.end),
                        "{sql:?} {t:?}"
                    );
                    if t.kind == Eof {
                        break;
                    }
                    last = t.end;
                }
                Err(e) => {
                    if let Some(p) = e.position {
                        assert!(
                            p >= 1 && p as usize <= sql.chars().count() + 1,
                            "{sql:?} {e:?}"
                        );
                    }
                    break;
                }
            }
        }
    }
}
