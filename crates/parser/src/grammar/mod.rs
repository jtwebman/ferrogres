//! The grammar: `src/backend/parser/gram.y`, hand-written as recursive descent
//! with precedence climbing for `a_expr`/`b_expr` (see `expr.rs`).
//!
//! Functions are named after the gram.y nonterminal they parse (`select_clause`,
//! `table_ref`, `func_application`, ...), so a missing rule can be found and
//! added next to its neighbours.
//!
//! Syntax errors must point at the token bison reports: the first token that
//! cannot continue a valid prefix. Every decision below looks at that token
//! (and, where bison's LR(1) state would have shifted an ambiguous keyword
//! first, at the one after it: [`Parser::tok_n`]). Tokens are lexed only when
//! looked at, so lexer errors win exactly when bison would have read the
//! offending token.
//!
//! Coverage: every statement and expression form of gram.y's default parse
//! mode (`parse_toplevel` / `stmtmulti`), plus the other raw_parser modes
//! ([`RawParseMode`]: a type name, a PL/pgSQL expression or assignment).
//!
//! Files: `select.rs` (SELECT, WITH, FROM, window and locking clauses),
//! `expr.rs` (a_expr/b_expr/c_expr, function calls, Typename), `xmljson.rs`
//! (XML and SQL/JSON), `dml.rs` (INSERT/UPDATE/DELETE/MERGE), `ddl.rs`
//! (CREATE dispatch, tables, constraints, indexes, views, sequences, types,
//! domains, operator classes), `create.rs` (triggers, rules, policies,
//! foreign data, publications, ...), `alter.rs` (ALTER, RENAME, OWNER, SET
//! SCHEMA), `obj.rs` (DROP, COMMENT, SECURITY LABEL, GRANT/REVOKE, roles),
//! `func.rs` (functions, aggregates, casts, DO, CALL), `misc.rs` (COPY,
//! VACUUM, EXPLAIN, cursors, LOCK, ...), `stmt.rs` (transactions, SET/SHOW),
//! `common.rs` (option lists, role specs, function signatures).
//!
//! Grammar actions that raise errors do so when bison would reduce the rule,
//! i.e. after the tokens the rule spans (and the lookahead bison needs) have
//! been read, so a later syntax error inside the rule wins as in upstream.
//!
//! `tools/stock_check.py` compares this grammar's accept/reject decisions and
//! error positions with a stock server over the regression suite and
//! regenerates the test data; `tools/tree_check.py` compares the parse trees
//! themselves (stock's debug_print_raw_parse).

mod alter;
mod common;
mod create;
mod ddl;
mod dml;
mod expr;
mod func;
mod misc;
mod obj;
mod select;
mod stmt;
mod xmljson;

use std::collections::VecDeque;

use crate::ast::*;
use crate::keywords::{Keyword as K, KeywordCategory};
use crate::lexer::{LexerOptions, Token, TokenKind, char_position, scanner_yyerror};
use crate::lookahead::TokenStream;
use errors::{PgError, Result};

/// Parse a query string into raw statements (upstream's `raw_parser` in
/// `RAW_PARSE_DEFAULT` mode). NOTICEs and WARNINGs raised while parsing are
/// appended to `notices` in order, also when parsing fails; send them first.
pub fn raw_parser(
    sql: &str,
    opts: LexerOptions,
    notices: &mut Vec<PgError>,
) -> Result<Vec<RawStmt>> {
    let mut p = Parser {
        ts: TokenStream::new(sql, opts),
        buf: VecDeque::new(),
        t0: None,
        last: (0, 0),
        create_loc: -1,
        expr_start: -1,
        in_schema: false,
        notices,
    };
    p.stmtmulti()
}

/// What [`raw_parser_mode`] parses (`RawParseMode`, parser.h).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawParseMode {
    /// Statements (`raw_parser`).
    Default,
    /// One type name; the statement list is empty, see [`raw_parse_type_name`].
    TypeName,
    /// A PL/pgSQL expression: what can follow SELECT (a `SelectStmt`).
    PlpgsqlExpr,
    /// A PL/pgSQL assignment whose target has 1, 2 or 3 names.
    PlpgsqlAssign1,
    PlpgsqlAssign2,
    PlpgsqlAssign3,
}

fn new_parser<'a, 'n>(
    sql: &'a str,
    opts: LexerOptions,
    notices: &'n mut Vec<PgError>,
) -> Parser<'a, 'n> {
    Parser {
        ts: TokenStream::new(sql, opts),
        buf: VecDeque::new(),
        t0: None,
        last: (0, 0),
        create_loc: -1,
        expr_start: -1,
        in_schema: false,
        notices,
    }
}

/// `raw_parser(str, mode)`: one `RawStmt` for the PL/pgSQL modes.
pub fn raw_parser_mode(
    sql: &str,
    mode: RawParseMode,
    opts: LexerOptions,
    notices: &mut Vec<PgError>,
) -> Result<Vec<RawStmt>> {
    let mut p = new_parser(sql, opts, notices);
    let nnames = match mode {
        RawParseMode::Default => return p.stmtmulti(),
        RawParseMode::TypeName => {
            p.typename()?;
            p.expect(T::Eof)?;
            return Ok(Vec::new());
        }
        RawParseMode::PlpgsqlExpr => 0,
        RawParseMode::PlpgsqlAssign1 => 1,
        RawParseMode::PlpgsqlAssign2 => 2,
        RawParseMode::PlpgsqlAssign3 => 3,
    };
    let stmt_location = p.loc()?;
    let stmt = if nnames == 0 {
        Stmt::Select(Box::new(p.plpgsql_expr()?))
    } else {
        Stmt::PLAssign(Box::new(p.pl_assign_stmt(nnames)?))
    };
    p.expect(T::Eof)?;
    Ok(vec![RawStmt {
        stmt,
        stmt_location,
        stmt_len: 0,
    }])
}

/// `typeStringToTypeName`'s parse: `sql` as one Typename.
pub fn raw_parse_type_name(sql: &str, opts: LexerOptions) -> Result<TypeName> {
    let mut notices = Vec::new();
    let mut p = new_parser(sql, opts, &mut notices);
    let tn = p.typename()?;
    p.expect(T::Eof)?;
    Ok(tn)
}

/// An ERROR with a msgid chosen at run time (`error!` needs a literal).
pub(crate) fn errmsg(code: errors::SqlState, msg: &'static str, args: Vec<errors::Arg>) -> PgError {
    PgError::new(errors::Severity::Error, code, msg, args)
}

/// A token's kind without its payload, cheap to copy and match on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum T {
    Ident,
    IConst(i32),
    FConst,
    SConst,
    BConst,
    XConst,
    Op,
    Param(i32),
    Typecast,
    DotDot,
    ColonEquals,
    EqualsGreater,
    LessEquals,
    GreaterEquals,
    NotEquals,
    Ch(char),
    Kw(K),
    FormatLa,
    NotLa,
    NullsLa,
    WithLa,
    WithoutLa,
    Eof,
}

fn summarize(k: &TokenKind) -> T {
    match k {
        TokenKind::Ident(_) | TokenKind::UIdent(_) => T::Ident,
        TokenKind::FConst(_) => T::FConst,
        TokenKind::SConst(_) | TokenKind::UsConst(_) => T::SConst,
        TokenKind::BConst(_) => T::BConst,
        TokenKind::XConst(_) => T::XConst,
        TokenKind::Op(_) => T::Op,
        TokenKind::IConst(i) => T::IConst(*i),
        TokenKind::Param(i) => T::Param(*i),
        TokenKind::Typecast => T::Typecast,
        TokenKind::DotDot => T::DotDot,
        TokenKind::ColonEquals => T::ColonEquals,
        TokenKind::EqualsGreater => T::EqualsGreater,
        TokenKind::LessEquals => T::LessEquals,
        TokenKind::GreaterEquals => T::GreaterEquals,
        TokenKind::NotEquals => T::NotEquals,
        TokenKind::Char(c) => T::Ch(*c),
        TokenKind::Keyword(k) => T::Kw(*k),
        TokenKind::FormatLa => T::FormatLa,
        TokenKind::NotLa => T::NotLa,
        TokenKind::NullsLa => T::NullsLa,
        TokenKind::WithLa => T::WithLa,
        TokenKind::WithoutLa => T::WithoutLa,
        TokenKind::Eof => T::Eof,
    }
}

fn category(t: T) -> Option<KeywordCategory> {
    match t {
        T::Kw(k) => Some(k.category()),
        _ => None,
    }
}

/// ColId: IDENT | unreserved_keyword | col_name_keyword
pub(crate) fn is_col_id(t: T) -> bool {
    t == T::Ident
        || matches!(
            category(t),
            Some(KeywordCategory::Unreserved | KeywordCategory::ColName)
        )
}

/// type_function_name: IDENT | unreserved_keyword | type_func_name_keyword
pub(crate) fn is_type_function_name(t: T) -> bool {
    t == T::Ident
        || matches!(
            category(t),
            Some(KeywordCategory::Unreserved | KeywordCategory::TypeFuncName)
        )
}

/// NonReservedWord: everything but reserved keywords.
pub(crate) fn is_non_reserved_word(t: T) -> bool {
    t == T::Ident || matches!(category(t), Some(c) if c != KeywordCategory::Reserved)
}

/// ColLabel: IDENT or any keyword.
pub(crate) fn is_col_label(t: T) -> bool {
    matches!(t, T::Ident | T::Kw(_))
}

/// BareColLabel: IDENT | bare_label_keyword
pub(crate) fn is_bare_col_label(t: T) -> bool {
    match t {
        T::Ident => true,
        T::Kw(k) => k.bare_label(),
        _ => false,
    }
}

/// A name token's text: the identifier, or the keyword's lower-case text.
pub(crate) fn name_text(tok: Token) -> String {
    match tok.kind {
        TokenKind::Ident(s) => s,
        TokenKind::Keyword(k) => k.text().to_owned(),
        _ => String::new(),
    }
}

pub(crate) fn sconst_text(tok: Token) -> String {
    match tok.kind {
        TokenKind::SConst(s) | TokenKind::FConst(s) | TokenKind::Op(s) => s,
        TokenKind::BConst(s) | TokenKind::XConst(s) => s,
        _ => String::new(),
    }
}

pub(crate) struct Parser<'a, 'n> {
    ts: TokenStream<'a>,
    /// Tokens lexed but not consumed yet.
    buf: VecDeque<Token>,
    /// The current token's kind once asked for: the grammar asks many
    /// times per token (one per alternative it tries).
    t0: Option<T>,
    /// Span of the most recently lexed token: bison's `yylloc`, where
    /// `parser_yyerror` errors from grammar actions point.
    last: (usize, usize),
    /// Location of the current CREATE keyword (for errors at @1).
    create_loc: Loc,
    /// First-token location of the expression an infix operator extends.
    expr_start: Loc,
    /// Parsing a CREATE SCHEMA element (no CREATE TABLE AS).
    in_schema: bool,
    notices: &'n mut Vec<PgError>,
}

impl<'a> Parser<'a, '_> {
    fn sql(&self) -> &'a str {
        self.ts.sql()
    }

    fn fill(&mut self, n: usize) -> Result<()> {
        while self.buf.len() <= n {
            let t = self.ts.next_token();
            self.notices.extend(self.ts.take_notices());
            let t = t?;
            self.last = (t.start, t.end);
            self.buf.push_back(t);
        }
        Ok(())
    }

    /// The current token's kind.
    pub(crate) fn tok(&mut self) -> Result<T> {
        if let Some(t) = self.t0 {
            return Ok(t);
        }
        let t = self.tok_n(0)?;
        self.t0 = Some(t);
        Ok(t)
    }

    /// The kind of the token `n` places ahead (0 = current).
    pub(crate) fn tok_n(&mut self, n: usize) -> Result<T> {
        self.fill(n)?;
        Ok(summarize(&self.buf[n].kind))
    }

    /// Byte offset of the current token.
    pub(crate) fn loc(&mut self) -> Result<Loc> {
        self.fill(0)?;
        Ok(self.buf[0].start as Loc)
    }

    pub(crate) fn next(&mut self) -> Result<Token> {
        self.fill(0)?;
        self.t0 = None;
        Ok(self.buf.pop_front().expect("filled"))
    }

    /// Consume the current token, returning its location.
    pub(crate) fn skip(&mut self) -> Result<Loc> {
        Ok(self.next()?.start as Loc)
    }

    pub(crate) fn eat(&mut self, t: T) -> Result<bool> {
        if self.tok()? == t {
            self.next()?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(crate) fn eat_kw(&mut self, k: K) -> Result<bool> {
        self.eat(T::Kw(k))
    }

    pub(crate) fn expect(&mut self, t: T) -> Result<Loc> {
        if self.tok()? == t {
            self.skip()
        } else {
            self.syntax_error()
        }
    }

    pub(crate) fn expect_kw(&mut self, k: K) -> Result<Loc> {
        self.expect(T::Kw(k))
    }

    /// `syntax error at or near "<current token>"`.
    pub(crate) fn syntax_error<R>(&mut self) -> Result<R> {
        self.fill(0)?;
        let t = &self.buf[0];
        Err(scanner_yyerror(self.sql(), "syntax error", t.start, t.end))
    }

    /// `parser_yyerror(msg)`: a grammar-action error at bison's `yylloc`.
    pub(crate) fn yyerror(&self, msg: &'static str) -> PgError {
        scanner_yyerror(self.sql(), msg, self.last.0, self.last.1)
    }

    /// `parser_errposition(loc)`: the 1-based character position of `loc`.
    pub(crate) fn pos(&self, loc: Loc) -> u32 {
        if loc < 0 {
            0
        } else {
            char_position(self.sql(), loc as usize)
        }
    }

    pub(crate) fn warn(&mut self, w: PgError) {
        self.notices.push(w);
    }

    // ---- names ----

    fn name_if(&mut self, ok: fn(T) -> bool) -> Result<(String, Loc)> {
        if ok(self.tok()?) {
            let t = self.next()?;
            let loc = t.start as Loc;
            Ok((name_text(t), loc))
        } else {
            self.syntax_error()
        }
    }

    pub(crate) fn col_id(&mut self) -> Result<String> {
        Ok(self.name_if(is_col_id)?.0)
    }

    pub(crate) fn col_id_loc(&mut self) -> Result<(String, Loc)> {
        self.name_if(is_col_id)
    }

    pub(crate) fn col_label(&mut self) -> Result<String> {
        Ok(self.name_if(is_col_label)?.0)
    }

    pub(crate) fn non_reserved_word(&mut self) -> Result<String> {
        Ok(self.name_if(is_non_reserved_word)?.0)
    }

    /// Sconst
    pub(crate) fn sconst(&mut self) -> Result<(String, Loc)> {
        if self.tok()? == T::SConst {
            let t = self.next()?;
            let loc = t.start as Loc;
            Ok((sconst_text(t), loc))
        } else {
            self.syntax_error()
        }
    }

    /// Iconst
    pub(crate) fn iconst(&mut self) -> Result<(i32, Loc)> {
        match self.tok()? {
            T::IConst(i) => Ok((i, self.skip()?)),
            _ => self.syntax_error(),
        }
    }

    /// NonReservedWord_or_Sconst
    pub(crate) fn non_reserved_word_or_sconst(&mut self) -> Result<(String, Loc)> {
        if self.tok()? == T::SConst {
            self.sconst()
        } else {
            self.name_if(is_non_reserved_word)
        }
    }

    /// any_name: ColId attrs
    pub(crate) fn any_name(&mut self) -> Result<Vec<String>> {
        let mut v = vec![self.col_id()?];
        while self.eat(T::Ch('.'))? {
            v.push(self.col_label()?);
        }
        Ok(v)
    }

    /// name_list: name (',' name)*
    pub(crate) fn name_list(&mut self) -> Result<Vec<String>> {
        let mut v = vec![self.col_id()?];
        while self.eat(T::Ch(','))? {
            v.push(self.col_id()?);
        }
        Ok(v)
    }

    // ---- statements ----

    /// parse_toplevel / stmtmulti: statements separated by ';', empty ones dropped.
    fn stmtmulti(&mut self) -> Result<Vec<RawStmt>> {
        let mut stmts: Vec<RawStmt> = Vec::new();
        loop {
            if !matches!(self.tok()?, T::Ch(';') | T::Eof) {
                let stmt_location = self.loc()?;
                let stmt = self.stmt()?;
                stmts.push(RawStmt {
                    stmt,
                    stmt_location,
                    stmt_len: 0,
                });
            }
            match self.tok()? {
                T::Ch(';') => {
                    let semi = self.skip()?;
                    // updateRawStmtEnd: only the first ';' after a statement counts.
                    if let Some(last) = stmts.last_mut().filter(|s| s.stmt_len == 0) {
                        last.stmt_len = semi - last.stmt_location;
                    }
                }
                T::Eof => return Ok(stmts),
                _ => return self.syntax_error(),
            }
        }
    }

    /// stmt (plus TransactionStmtLegacy): dispatch on the first token.
    pub(crate) fn stmt(&mut self) -> Result<Stmt> {
        let t = self.tok()?;
        let n = self.tok_n(1)?;
        Ok(match t {
            T::Kw(K::SELECT | K::VALUES | K::TABLE | K::WITH) | T::WithLa | T::Ch('(') => {
                self.select_or_with_stmt()?
            }
            T::Kw(K::INSERT) => Stmt::Insert(Box::new(self.insert_stmt(None)?)),
            T::Kw(K::UPDATE) => Stmt::Update(Box::new(self.update_stmt(None)?)),
            T::Kw(K::DELETE_P) => Stmt::Delete(Box::new(self.delete_stmt(None)?)),
            T::Kw(K::MERGE) => Stmt::Merge(Box::new(self.merge_stmt(None)?)),
            T::Kw(K::CREATE) => self.create_stmt()?,
            T::Kw(K::ALTER) => self.alter_stmt()?,
            T::Kw(K::DROP) => self.drop_stmt()?,
            T::Kw(K::PREPARE) if n != T::Kw(K::TRANSACTION) || self.tok_n(2)? != T::SConst => {
                self.prepare_stmt()?
            }
            T::Kw(
                K::ABORT_P
                | K::BEGIN_P
                | K::START
                | K::COMMIT
                | K::END_P
                | K::ROLLBACK
                | K::SAVEPOINT
                | K::RELEASE
                | K::PREPARE,
            ) => Stmt::Transaction(self.transaction_stmt()?),
            T::Kw(K::SET)
                if n == T::Kw(K::CONSTRAINTS)
                    && !matches!(self.tok_n(2)?, T::Kw(K::TO | K::FROM) | T::Ch('=' | '.')) =>
            {
                self.constraints_set_stmt()?
            }
            T::Kw(K::SET) => Stmt::VariableSet(self.variable_set_stmt()?),
            T::Kw(K::RESET) => Stmt::VariableSet(self.variable_reset_stmt()?),
            T::Kw(K::SHOW) => Stmt::VariableShow(self.variable_show_stmt()?),
            T::Kw(K::GRANT | K::REVOKE) => self.grant_stmt()?,
            T::Kw(K::COPY) => self.copy_stmt()?,
            T::Kw(K::VACUUM) => self.vacuum_stmt()?,
            T::Kw(K::ANALYZE | K::ANALYSE) => self.analyze_stmt()?,
            T::Kw(K::EXPLAIN) => self.explain_stmt()?,
            T::Kw(K::CLUSTER | K::REPACK) => self.repack_stmt()?,
            T::Kw(K::REINDEX) => self.reindex_stmt()?,
            T::Kw(K::TRUNCATE) => self.truncate_stmt()?,
            T::Kw(K::COMMENT) => self.comment_stmt()?,
            T::Kw(K::SECURITY) => self.sec_label_stmt()?,
            T::Kw(K::LOCK_P) => self.lock_stmt()?,
            T::Kw(K::EXECUTE) => self.execute_stmt()?,
            T::Kw(K::DEALLOCATE) => self.deallocate_stmt()?,
            T::Kw(K::DECLARE) => self.declare_cursor_stmt()?,
            T::Kw(K::FETCH | K::MOVE) => self.fetch_stmt()?,
            T::Kw(K::CLOSE) => self.close_portal_stmt()?,
            T::Kw(K::LISTEN | K::UNLISTEN | K::NOTIFY | K::LOAD | K::CHECKPOINT | K::DISCARD) => {
                self.misc_stmt()?
            }
            T::Kw(K::DO) => self.do_stmt()?,
            T::Kw(K::CALL) => self.call_stmt()?,
            T::Kw(K::REFRESH) => self.refresh_mat_view_stmt()?,
            T::Kw(K::REASSIGN) => self.reassign_owned_stmt()?,
            T::Kw(K::IMPORT_P) => self.import_foreign_schema_stmt()?,
            T::Kw(K::WAIT) => self.wait_stmt()?,
            _ => return self.syntax_error(),
        })
    }
}
