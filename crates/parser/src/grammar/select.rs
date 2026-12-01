//! SELECT: select_no_parens / select_with_parens, simple_select, target
//! lists, FROM (table_ref, joined_table), ORDER BY, LIMIT/OFFSET/FETCH.
//!
//! Parentheses are the hard part. gram.y lets `select_with_parens` absorb as
//! many parentheses as it can, deciding late whether `((SELECT 1) ...)` is a
//! sub-SELECT or an expression (see the comment above SelectStmt in gram.y).
//! [`Parser::paren`] and [`Parser::from_paren`] do the same by parsing a
//! parenthesized group first and deciding from the token after it.

use super::expr::{P_UMINUS, Top, a_expr_node, do_negate, int_const, starts_expr, sublink};
use super::*;

/// A parenthesized group in an expression (short-lived, so unboxed).
#[allow(clippy::large_enum_variant)]
pub(crate) enum Paren {
    /// `select_with_parens`, with the location of its outermost '('.
    Select(SelectStmt, Loc),
    /// `'(' expr_list ')'`, with the locations of both parentheses.
    Exprs(Vec<Node>, Loc, Loc),
}

/// A parenthesized group in FROM.
#[allow(clippy::large_enum_variant)]
enum FromParen {
    Select(SelectStmt),
    /// `'(' joined_table ')'`
    Joined(JoinExpr),
}

/// gram.y's SelectLimit.
#[derive(Default)]
struct SelectLimit {
    offset: Option<Node>,
    count: Option<Node>,
    with_ties: bool,
    offset_loc: Loc,
    count_loc: Loc,
    option_loc: Loc,
}

/// Can `t` follow a select_with_parens inside select_no_parens?
fn select_continues(t: T) -> bool {
    matches!(
        t,
        T::Kw(K::UNION | K::INTERSECT | K::EXCEPT | K::ORDER | K::LIMIT | K::OFFSET | K::FETCH)
    )
}

fn setop_prec(t: T) -> Option<u8> {
    match t {
        T::Kw(K::UNION | K::EXCEPT) => Some(1),
        T::Kw(K::INTERSECT) => Some(2),
        _ => None,
    }
}

// Methods are named after gram.y nonterminals, `from_list` included.
#[allow(clippy::wrong_self_convention)]
impl Parser<'_, '_> {
    /// Does the current token start a simple_select (in a parenthesized context)?
    pub(crate) fn select_start(&mut self) -> Result<bool> {
        Ok(match self.tok()? {
            T::Kw(K::SELECT | K::TABLE) => true,
            T::Kw(K::VALUES) => self.tok_n(1)? == T::Ch('('),
            _ => false,
        })
    }

    /// SelectStmt: select_no_parens | select_with_parens
    pub(crate) fn select_stmt(&mut self) -> Result<SelectStmt> {
        let first = self.select_clause()?;
        self.select_rest(first)
    }

    /// select_with_parens: '(' select_no_parens ')' | '(' select_with_parens ')'
    pub(crate) fn select_with_parens(&mut self) -> Result<SelectStmt> {
        self.expect(T::Ch('('))?;
        let s = self.select_stmt()?;
        self.expect(T::Ch(')'))?;
        Ok(s)
    }

    /// select_clause: simple_select | select_with_parens
    fn select_clause(&mut self) -> Result<SelectStmt> {
        if self.tok()? == T::Ch('(') {
            self.select_with_parens()
        } else {
            self.simple_select()
        }
    }

    /// The rest of select_no_parens after its first select_clause: set
    /// operations, then ORDER BY and LIMIT/OFFSET (insertSelectOptions).
    pub(crate) fn select_rest(&mut self, first: SelectStmt) -> Result<SelectStmt> {
        let mut s = self.setop(first, 0)?;
        let sort = if self.tok()? == T::Kw(K::ORDER) {
            self.sort_clause()?
        } else {
            Vec::new()
        };
        let limit = self.opt_select_limit()?;
        self.insert_select_options(&mut s, sort, limit)?;
        Ok(s)
    }

    /// `select_clause UNION|INTERSECT|EXCEPT set_quantifier select_clause`,
    /// INTERSECT binding tighter, all left-associative.
    fn setop(&mut self, mut lhs: SelectStmt, min: u8) -> Result<SelectStmt> {
        loop {
            let t = self.tok()?;
            let Some(p) = setop_prec(t) else {
                return Ok(lhs);
            };
            if p < min {
                return Ok(lhs);
            }
            self.skip()?;
            let all = self.eat_kw(K::ALL)?;
            if !all {
                self.eat_kw(K::DISTINCT)?;
            }
            let rhs = self.select_clause()?;
            let rhs = self.setop(rhs, p + 1)?;
            let op = match t {
                T::Kw(K::UNION) => SetOperation::Union,
                T::Kw(K::INTERSECT) => SetOperation::Intersect,
                _ => SetOperation::Except,
            };
            lhs = SelectStmt {
                op,
                all,
                larg: Some(Box::new(lhs)),
                rarg: Some(Box::new(rhs)),
                ..SelectStmt::default()
            };
        }
    }

    /// insertSelectOptions
    fn insert_select_options(
        &mut self,
        s: &mut SelectStmt,
        sort: Vec<SortBy>,
        limit: Option<SelectLimit>,
    ) -> Result<()> {
        use errors::sqlstate::SYNTAX_ERROR;
        if !sort.is_empty() {
            if !s.sort_clause.is_empty() {
                let loc = sort.first().map_or(-1, |s| s.node.location());
                return Err(
                    errors::error!(SYNTAX_ERROR, "multiple ORDER BY clauses not allowed")
                        .position(self.pos(loc)),
                );
            }
            s.sort_clause = sort;
        }
        let Some(limit) = limit else { return Ok(()) };
        if let Some(off) = limit.offset {
            if s.limit_offset.is_some() {
                return Err(
                    errors::error!(SYNTAX_ERROR, "multiple OFFSET clauses not allowed")
                        .position(self.pos(limit.offset_loc)),
                );
            }
            s.limit_offset = Some(off);
        }
        if let Some(count) = limit.count {
            if s.limit_count.is_some() {
                return Err(
                    errors::error!(SYNTAX_ERROR, "multiple LIMIT clauses not allowed")
                        .position(self.pos(limit.count_loc)),
                );
            }
            s.limit_count = Some(count);
        }
        if limit.with_ties {
            if s.sort_clause.is_empty() {
                return Err(errors::error!(
                    SYNTAX_ERROR,
                    "WITH TIES cannot be specified without ORDER BY clause"
                )
                .position(self.pos(limit.option_loc)));
            }
            s.limit_option = LimitOption::WithTies;
        }
        Ok(())
    }

    /// simple_select: SELECT ... | values_clause | TABLE relation_expr
    fn simple_select(&mut self) -> Result<SelectStmt> {
        let mut s = SelectStmt::default();
        match self.tok()? {
            T::Kw(K::SELECT) => {
                self.skip()?;
                if self.eat_kw(K::DISTINCT)? {
                    // distinct_clause target_list
                    s.distinct_clause = Some(if self.eat_kw(K::ON)? {
                        self.expect(T::Ch('('))?;
                        let v = self.expr_list()?;
                        self.expect(T::Ch(')'))?;
                        v
                    } else {
                        Vec::new()
                    });
                    s.target_list = self.target_list()?;
                } else {
                    self.eat_kw(K::ALL)?;
                    let t = self.tok()?;
                    if t == T::Ch('*') || starts_expr(t, false) {
                        s.target_list = self.target_list()?;
                    }
                }
                if self.eat_kw(K::FROM)? {
                    s.from_clause = self.from_list()?;
                }
                s.where_clause = self.where_clause()?;
                if self.eat_kw(K::GROUP_P)? {
                    self.expect_kw(K::BY)?;
                    if !self.eat_kw(K::ALL)? {
                        s.group_distinct = self.eat_kw(K::DISTINCT)?;
                    }
                    s.group_clause = self.expr_list()?;
                }
                if self.eat_kw(K::HAVING)? {
                    s.having_clause = Some(self.a_expr()?);
                }
            }
            T::Kw(K::VALUES) => {
                self.skip()?;
                loop {
                    self.expect(T::Ch('('))?;
                    s.values_lists.push(self.expr_list()?);
                    self.expect(T::Ch(')'))?;
                    if !self.eat(T::Ch(','))? {
                        break;
                    }
                }
            }
            T::Kw(K::TABLE) => {
                self.skip()?;
                let rel = self.relation_expr()?;
                s.target_list = vec![ResTarget {
                    name: None,
                    indirection: Vec::new(),
                    val: Some(Node::ColumnRef(ColumnRef {
                        fields: vec![ColumnField::AStar],
                        location: -1,
                    })),
                    location: -1,
                }];
                s.from_clause = vec![TableRef::RangeVar(rel)];
            }
            _ => return self.syntax_error(),
        }
        Ok(s)
    }

    /// where_clause
    pub(crate) fn where_clause(&mut self) -> Result<Option<Node>> {
        if self.eat_kw(K::WHERE)? {
            Ok(Some(self.a_expr()?))
        } else {
            Ok(None)
        }
    }

    /// target_list: target_el (',' target_el)*
    pub(crate) fn target_list(&mut self) -> Result<Vec<ResTarget>> {
        let mut v = vec![self.target_el()?];
        while self.eat(T::Ch(','))? {
            v.push(self.target_el()?);
        }
        Ok(v)
    }

    /// target_el: a_expr [AS ColLabel | BareColLabel] | '*'
    fn target_el(&mut self) -> Result<ResTarget> {
        let location = self.loc()?;
        if self.tok()? == T::Ch('*') {
            self.skip()?;
            return Ok(ResTarget {
                name: None,
                indirection: Vec::new(),
                val: Some(Node::ColumnRef(ColumnRef {
                    fields: vec![ColumnField::AStar],
                    location,
                })),
                location,
            });
        }
        let val = self.a_expr_top(Top::Label)?;
        let name = if self.eat_kw(K::AS)? {
            Some(self.col_label()?)
        } else if is_bare_col_label(self.tok()?) {
            Some(name_text(self.next()?))
        } else {
            None
        };
        Ok(ResTarget {
            name,
            indirection: Vec::new(),
            val: Some(val),
            location,
        })
    }

    /// sort_clause: ORDER BY sortby_list
    pub(crate) fn sort_clause(&mut self) -> Result<Vec<SortBy>> {
        self.expect_kw(K::ORDER)?;
        self.expect_kw(K::BY)?;
        let mut v = vec![self.sortby()?];
        while self.eat(T::Ch(','))? {
            v.push(self.sortby()?);
        }
        Ok(v)
    }

    /// sortby: a_expr USING qual_all_Op opt_nulls_order | a_expr opt_asc_desc opt_nulls_order
    fn sortby(&mut self) -> Result<SortBy> {
        let node = self.a_expr()?;
        let mut location = -1;
        let mut use_op = Vec::new();
        let sortby_dir = match self.tok()? {
            T::Kw(K::ASC) => {
                self.skip()?;
                SortByDir::Asc
            }
            T::Kw(K::DESC) => {
                self.skip()?;
                SortByDir::Desc
            }
            T::Kw(K::USING) => {
                self.skip()?;
                location = self.loc()?;
                use_op = self.qual_op()?;
                SortByDir::Using
            }
            _ => SortByDir::Default,
        };
        let sortby_nulls = if self.eat(T::NullsLa)? {
            if self.eat_kw(K::FIRST_P)? {
                SortByNulls::First
            } else {
                self.expect_kw(K::LAST_P)?;
                SortByNulls::Last
            }
        } else {
            SortByNulls::Default
        };
        Ok(SortBy {
            node,
            sortby_dir,
            sortby_nulls,
            use_op,
            location,
        })
    }

    /// opt_select_limit: limit_clause [offset_clause] | offset_clause [limit_clause]
    fn opt_select_limit(&mut self) -> Result<Option<SelectLimit>> {
        let mut l = SelectLimit {
            offset_loc: -1,
            count_loc: -1,
            option_loc: -1,
            ..SelectLimit::default()
        };
        match self.tok()? {
            T::Kw(K::LIMIT | K::FETCH) => {
                self.limit_clause(&mut l)?;
                if self.tok()? == T::Kw(K::OFFSET) {
                    self.offset_clause(&mut l)?;
                }
            }
            T::Kw(K::OFFSET) => {
                self.offset_clause(&mut l)?;
                if matches!(self.tok()?, T::Kw(K::LIMIT | K::FETCH)) {
                    self.limit_clause(&mut l)?;
                }
            }
            _ => return Ok(None),
        }
        Ok(Some(l))
    }

    /// limit_clause: LIMIT select_limit_value | FETCH first_or_next ... ONLY | WITH TIES
    fn limit_clause(&mut self, l: &mut SelectLimit) -> Result<()> {
        let loc = self.loc()?;
        l.count_loc = loc;
        if self.eat_kw(K::LIMIT)? {
            l.count = Some(if self.tok()? == T::Kw(K::ALL) {
                Node::AConst(AConst {
                    val: None,
                    location: self.skip()?,
                })
            } else {
                self.a_expr()?
            });
            if self.eat(T::Ch(','))? {
                self.a_expr()?;
                return Err(errors::error!(
                    errors::sqlstate::SYNTAX_ERROR,
                    "LIMIT #,# syntax is not supported"
                )
                .hint("Use separate LIMIT and OFFSET clauses.", errors::args![])
                .position(self.pos(loc)));
            }
            return Ok(());
        }
        self.expect_kw(K::FETCH)?;
        if !self.eat_kw(K::FIRST_P)? {
            self.expect_kw(K::NEXT)?;
        }
        // Without a value, ROW/ROWS is followed by ONLY or WITH TIES.
        let no_value = matches!(self.tok()?, T::Kw(K::ROW | K::ROWS))
            && matches!(self.tok_n(1)?, T::Kw(K::ONLY | K::WITH));
        l.count = Some(if no_value {
            int_const(1, -1)
        } else {
            self.select_fetch_first_value()?
        });
        if !self.eat_kw(K::ROW)? {
            self.expect_kw(K::ROWS)?;
        }
        if self.eat_kw(K::ONLY)? {
            return Ok(());
        }
        l.option_loc = self.expect_kw(K::WITH)?;
        self.expect_kw(K::TIES)?;
        l.with_ties = true;
        Ok(())
    }

    /// select_fetch_first_value: c_expr | '+' I_or_F_const | '-' I_or_F_const
    fn select_fetch_first_value(&mut self) -> Result<Node> {
        match self.tok()? {
            T::Ch(c @ ('+' | '-')) => {
                let loc = self.skip()?;
                let k = self.i_or_f_const()?;
                Ok(signed(c, k, loc))
            }
            _ => self.c_expr(),
        }
    }

    fn i_or_f_const(&mut self) -> Result<Node> {
        match self.tok()? {
            T::IConst(_) | T::FConst => self.c_expr(),
            _ => self.syntax_error(),
        }
    }

    /// offset_clause: OFFSET select_offset_value | OFFSET select_fetch_first_value row_or_rows
    ///
    /// Bison decides between the two only at ROW/ROWS, so parse the
    /// select_fetch_first_value prefix first and continue it as an a_expr if
    /// no ROW/ROWS follows.
    fn offset_clause(&mut self, l: &mut SelectLimit) -> Result<()> {
        l.offset_loc = self.expect_kw(K::OFFSET)?;
        // Eats ROW/ROWS if present: the select_fetch_first_value form.
        let rows = |p: &mut Self| -> Result<bool> {
            let r = matches!(p.tok()?, T::Kw(K::ROW | K::ROWS));
            if r {
                p.skip()?;
            }
            Ok(r)
        };
        let t = self.tok()?;
        let value = match t {
            T::Ch(c @ ('+' | '-')) if matches!(self.tok_n(1)?, T::IConst(_) | T::FConst) => {
                let loc = self.skip()?;
                let k = self.c_expr()?;
                if rows(self)? {
                    signed(c, k, loc)
                } else {
                    // `'+'/'-' a_expr %prec UMINUS` after all
                    let k = self.a_expr_from_min(k, P_UMINUS)?;
                    let e = signed(c, k, loc);
                    self.a_expr_from(e)?
                }
            }
            T::Ch('+' | '-') | T::Op | T::NotLa | T::Kw(K::NOT | K::DEFAULT) => self.a_expr()?,
            T::Kw(K::OPERATOR) if self.tok_n(1)? == T::Ch('(') => self.a_expr()?,
            _ => {
                let c = self.c_expr()?;
                if rows(self)? { c } else { self.a_expr_from(c)? }
            }
        };
        l.offset = Some(value);
        Ok(())
    }

    // ---- FROM ----

    /// from_list: table_ref (',' table_ref)*
    pub(crate) fn from_list(&mut self) -> Result<Vec<TableRef>> {
        let mut v = vec![self.table_ref()?];
        while self.eat(T::Ch(','))? {
            v.push(self.table_ref()?);
        }
        Ok(v)
    }

    /// table_ref, including any joins it heads.
    fn table_ref(&mut self) -> Result<TableRef> {
        let t = self.table_primary()?;
        Ok(self.joins(t)?.0)
    }

    /// table_ref without trailing joins.
    fn table_primary(&mut self) -> Result<TableRef> {
        match self.tok()? {
            T::Ch('(') => match self.from_paren()? {
                FromParen::Select(subquery) => {
                    let alias = self.opt_alias_clause()?;
                    Ok(TableRef::RangeSubselect(Box::new(RangeSubselect {
                        lateral: false,
                        subquery,
                        alias,
                    })))
                }
                FromParen::Joined(mut j) => {
                    j.alias = self.opt_alias_clause()?;
                    Ok(TableRef::JoinExpr(Box::new(j)))
                }
            },
            T::Kw(K::LATERAL_P) => {
                self.skip()?;
                if self.tok()? == T::Ch('(') {
                    let subquery = self.select_with_parens()?;
                    let alias = self.opt_alias_clause()?;
                    return Ok(TableRef::RangeSubselect(Box::new(RangeSubselect {
                        lateral: true,
                        subquery,
                        alias,
                    })));
                }
                match self.relation_or_func()? {
                    TableRef::RangeFunction(mut f) => {
                        f.lateral = true;
                        Ok(TableRef::RangeFunction(f))
                    }
                    _ => self.syntax_error(),
                }
            }
            _ => self.relation_or_func(),
        }
    }

    /// `relation_expr opt_alias_clause` or `func_table func_alias_clause`.
    fn relation_or_func(&mut self) -> Result<TableRef> {
        let t = self.tok()?;
        let func = match t {
            T::Kw(K::ONLY) => None,
            T::Kw(k) if self.common_subexpr_start(k)? => Some(self.func_expr_common_subexpr()?),
            _ if is_col_id(t) || is_type_function_name(t) => {
                let tok = self.next()?;
                let loc = tok.start as Loc;
                let name = name_text(tok);
                let ind = if is_col_id(t) && matches!(self.tok()?, T::Ch('.' | '[')) {
                    self.indirection()?
                } else {
                    Vec::new()
                };
                if self.tok()? == T::Ch('(') {
                    if ind.is_empty() && !is_type_function_name(t) {
                        return self.syntax_error();
                    }
                    let funcname = self.func_name(name, ind)?;
                    let (fc, _, _) = self.func_application(funcname, loc)?;
                    Some(Node::FuncCall(Box::new(fc)))
                } else {
                    if !is_col_id(t) {
                        return self.syntax_error();
                    }
                    let mut rel = self.qualified_name_from(name, ind, loc)?;
                    self.eat(T::Ch('*'))?;
                    rel.alias = self.opt_alias_clause()?;
                    return Ok(TableRef::RangeVar(rel));
                }
            }
            _ => return self.syntax_error(),
        };
        let Some(f) = func else {
            let mut rel = self.relation_expr()?;
            rel.alias = self.opt_alias_clause()?;
            return Ok(TableRef::RangeVar(rel));
        };
        // opt_ordinality func_alias_clause
        let ordinality = if self.tok()? == T::WithLa && self.tok_n(1)? == T::Kw(K::ORDINALITY) {
            self.skip()?;
            self.skip()?;
            true
        } else {
            false
        };
        let alias = self.opt_alias_clause()?;
        Ok(TableRef::RangeFunction(Box::new(RangeFunction {
            lateral: false,
            ordinality,
            is_rowsfrom: false,
            functions: vec![f],
            alias,
        })))
    }

    /// `( select ... )` or `( joined_table )` in FROM, at the '('.
    fn from_paren(&mut self) -> Result<FromParen> {
        self.expect(T::Ch('('))?;
        if self.select_start()? {
            let s = self.select_stmt()?;
            self.expect(T::Ch(')'))?;
            return Ok(FromParen::Select(s));
        }
        // `first` is a joined_table already if it is `'(' joined_table ')'` without alias.
        let (first, mut joined) = if self.tok()? == T::Ch('(') {
            match self.from_paren()? {
                FromParen::Select(s) => {
                    let t = self.tok()?;
                    if t == T::Ch(')') {
                        self.skip()?;
                        return Ok(FromParen::Select(s));
                    }
                    if select_continues(t) {
                        let s = self.select_rest(s)?;
                        self.expect(T::Ch(')'))?;
                        return Ok(FromParen::Select(s));
                    }
                    let alias = self.opt_alias_clause()?;
                    let r = RangeSubselect {
                        lateral: false,
                        subquery: s,
                        alias,
                    };
                    (TableRef::RangeSubselect(Box::new(r)), false)
                }
                FromParen::Joined(mut j) => {
                    j.alias = self.opt_alias_clause()?;
                    let bare = j.alias.is_none();
                    (TableRef::JoinExpr(Box::new(j)), bare)
                }
            }
        } else {
            (self.table_primary()?, false)
        };
        let (t, any) = self.joins(first)?;
        joined |= any;
        match t {
            TableRef::JoinExpr(j) if joined => {
                self.expect(T::Ch(')'))?;
                Ok(FromParen::Joined(*j))
            }
            _ => self.syntax_error(),
        }
    }

    /// Joins headed by `lhs` (left-associative). Returns whether any were made.
    fn joins(&mut self, mut lhs: TableRef) -> Result<(TableRef, bool)> {
        let mut any = false;
        loop {
            let (jointype, natural) = match self.tok()? {
                T::Kw(K::CROSS) => {
                    self.skip()?;
                    self.expect_kw(K::JOIN)?;
                    let rarg = self.table_primary()?;
                    lhs = join(JoinType::Inner, false, lhs, rarg);
                    any = true;
                    continue;
                }
                T::Kw(K::NATURAL) => {
                    self.skip()?;
                    (self.join_type()?, true)
                }
                T::Kw(K::JOIN | K::FULL | K::LEFT | K::RIGHT | K::INNER_P) => {
                    (self.join_type()?, false)
                }
                _ => return Ok((lhs, any)),
            };
            any = true;
            let rarg = self.table_primary()?;
            if natural {
                lhs = join(jointype, true, lhs, rarg);
                continue;
            }
            // The right side may head joins of its own before our join_qual.
            let (rarg, _) = self.joins(rarg)?;
            let mut j = join(jointype, false, lhs, rarg);
            if let TableRef::JoinExpr(j) = &mut j {
                if self.eat_kw(K::USING)? {
                    self.expect(T::Ch('('))?;
                    j.using_clause = self.name_list()?;
                    self.expect(T::Ch(')'))?;
                    if self.eat_kw(K::AS)? {
                        j.join_using_alias = Some(Alias {
                            aliasname: self.col_id()?,
                            colnames: Vec::new(),
                        });
                    }
                } else {
                    self.expect_kw(K::ON)?;
                    j.quals = Some(self.a_expr()?);
                }
            }
            lhs = j;
        }
    }

    /// `[join_type] JOIN`
    fn join_type(&mut self) -> Result<JoinType> {
        let jt = match self.tok()? {
            T::Kw(K::FULL) => JoinType::Full,
            T::Kw(K::LEFT) => JoinType::Left,
            T::Kw(K::RIGHT) => JoinType::Right,
            T::Kw(K::INNER_P) => JoinType::Inner,
            _ => {
                self.expect_kw(K::JOIN)?;
                return Ok(JoinType::Inner);
            }
        };
        self.skip()?;
        if jt != JoinType::Inner {
            self.eat_kw(K::OUTER_P)?;
        }
        self.expect_kw(K::JOIN)?;
        Ok(jt)
    }

    /// opt_alias_clause: [AS] ColId ['(' name_list ')']
    pub(crate) fn opt_alias_clause(&mut self) -> Result<Option<Alias>> {
        let has_as = self.eat_kw(K::AS)?;
        if !has_as && !is_col_id(self.tok()?) {
            return Ok(None);
        }
        let aliasname = self.col_id()?;
        let colnames = if self.eat(T::Ch('('))? {
            let v = self.name_list()?;
            self.expect(T::Ch(')'))?;
            v
        } else {
            Vec::new()
        };
        Ok(Some(Alias {
            aliasname,
            colnames,
        }))
    }

    /// relation_expr: qualified_name ['*'] | ONLY qualified_name | ONLY '(' qualified_name ')'
    pub(crate) fn relation_expr(&mut self) -> Result<RangeVar> {
        if self.eat_kw(K::ONLY)? {
            let paren = self.eat(T::Ch('('))?;
            let mut r = self.qualified_name()?;
            if paren {
                self.expect(T::Ch(')'))?;
            }
            r.inh = false;
            return Ok(r);
        }
        let r = self.qualified_name()?;
        self.eat(T::Ch('*'))?;
        Ok(r)
    }

    /// qualified_name: ColId | ColId indirection
    pub(crate) fn qualified_name(&mut self) -> Result<RangeVar> {
        let (name, loc) = self.col_id_loc()?;
        let ind = if matches!(self.tok()?, T::Ch('.' | '[')) {
            self.indirection()?
        } else {
            Vec::new()
        };
        self.qualified_name_from(name, ind, loc)
    }

    /// makeRangeVar / makeRangeVarFromQualifiedName
    pub(crate) fn qualified_name_from(
        &self,
        name: String,
        ind: Vec<IndirectionEl>,
        location: Loc,
    ) -> Result<RangeVar> {
        let mut names = Vec::new();
        for e in ind {
            match e {
                IndirectionEl::String(s) => names.push(s),
                _ => return Err(self.yyerror("syntax error")),
            }
        }
        let mut r = RangeVar {
            catalogname: None,
            schemaname: None,
            relname: name,
            inh: true,
            relpersistence: RELPERSISTENCE_PERMANENT,
            alias: None,
            location,
        };
        match names.len() {
            0 => {}
            1 => {
                r.schemaname = Some(std::mem::replace(&mut r.relname, names.remove(0)));
            }
            2 => {
                r.catalogname = Some(std::mem::take(&mut r.relname));
                r.relname = names.pop().expect("two");
                r.schemaname = names.pop();
            }
            _ => {
                let mut all = vec![r.relname.clone()];
                all.extend(names);
                return Err(errors::error!(
                    errors::sqlstate::SYNTAX_ERROR,
                    "improper qualified name (too many dotted names): %s",
                    all.join(".")
                )
                .position(self.pos(location)));
            }
        }
        Ok(r)
    }

    // ---- parenthesized expressions ----

    /// A '(' in expression context: a sub-SELECT (absorbing extra parentheses,
    /// as select_with_parens does), a parenthesized expression, or (if
    /// `list_ok`) a list `(a, b, ...)`.
    pub(crate) fn paren(&mut self, list_ok: bool) -> Result<Paren> {
        let lp = self.expect(T::Ch('('))?;
        if self.select_start()? {
            let s = self.select_stmt()?;
            self.expect(T::Ch(')'))?;
            return Ok(Paren::Select(s, lp));
        }
        let first = if self.tok()? == T::Ch('(') {
            let c = match self.paren(true)? {
                Paren::Select(s, l2) => {
                    let t = self.tok()?;
                    if t == T::Ch(')') {
                        self.skip()?;
                        return Ok(Paren::Select(s, lp));
                    }
                    if select_continues(t) {
                        let s = self.select_rest(s)?;
                        self.expect(T::Ch(')'))?;
                        return Ok(Paren::Select(s, lp));
                    }
                    let n = sublink(SubLinkType::Expr, None, Vec::new(), s, l2);
                    self.paren_expr(vec![n], l2)?
                }
                Paren::Exprs(v, l2, _) => self.paren_expr(v, l2)?,
            };
            self.a_expr_from(c)?
        } else {
            self.a_expr()?
        };
        let mut list = vec![first];
        while self.tok()? == T::Ch(',') {
            if !list_ok {
                return self.syntax_error();
            }
            self.skip()?;
            list.push(self.a_expr()?);
        }
        let rp = self.expect(T::Ch(')'))?;
        Ok(Paren::Exprs(list, lp, rp))
    }
}

/// `'+'/'-' I_or_F_const`
fn signed(sign: char, k: Node, loc: Loc) -> Node {
    if sign == '-' {
        do_negate(k, loc)
    } else {
        a_expr_node(AExprKind::Op, vec!["+".into()], None, Some(k), loc)
    }
}

fn join(jointype: JoinType, is_natural: bool, larg: TableRef, rarg: TableRef) -> TableRef {
    TableRef::JoinExpr(Box::new(JoinExpr {
        jointype,
        is_natural,
        larg,
        rarg,
        using_clause: Vec::new(),
        join_using_alias: None,
        quals: None,
        alias: None,
    }))
}
