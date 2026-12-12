//! The SQL parser: the lexer (`scan.l`, `scansup.c`), the token filter in
//! front of the grammar (`parser.c`), and the grammar (`gram.y`), which
//! builds the raw parse tree in [`ast`]. Entry point: [`raw_parser`].

// PgError is ~300 bytes; errors are rare and end the parse, so returning it unboxed is fine.

pub mod ast;
mod grammar;
mod keywords;
mod lexer;
mod lookahead;

pub use grammar::{RawParseMode, raw_parse_type_name, raw_parser, raw_parser_mode};
pub use keywords::{Keyword, KeywordCategory, all as all_keywords};
pub use lexer::{
    BackslashQuote, Lexer, LexerOptions, NAMEDATALEN, ServerEncoding, Token, TokenKind,
    char_position, scanner_yyerror,
};
pub use lookahead::TokenStream;
