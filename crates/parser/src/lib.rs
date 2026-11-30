//! The SQL parser. So far: the lexer (`scan.l`, `scansup.c`) and the token
//! filter in front of the grammar (`parser.c`). The grammar goes in its own
//! modules next to these.

// PgError is ~300 bytes; errors are rare and end the parse, so returning it unboxed is fine.
#![allow(clippy::result_large_err)]

mod keywords;
mod lexer;
mod lookahead;

pub use keywords::{Keyword, KeywordCategory};
pub use lexer::{
    BackslashQuote, Lexer, LexerOptions, NAMEDATALEN, Token, TokenKind, char_position,
    scanner_yyerror,
};
pub use lookahead::TokenStream;
