//! SELECT: select_no_parens / select_with_parens, simple_select, target
//! lists, FROM (table_ref, joined_table), ORDER BY, LIMIT/OFFSET/FETCH.
//!
//! Parentheses are the hard part. gram.y lets `select_with_parens` absorb as
//! many parentheses as it can, deciding late whether `((SELECT 1) ...)` is a
//! sub-SELECT or an expression (see the comment above SelectStmt in gram.y).
//! [`Parser::paren`] and [`Parser::from_paren`] do the same by parsing a
//! parenthesized group first and deciding from the token after it.

use super::expr::{
    P_UMINUS, Top, a_const, a_expr_node, do_negate, int_const, starts_expr, sublink,
};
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
        T::Kw(
            K::UNION
                | K::INTERSECT
                | K::EXCEPT
                | K::ORDER
                | K::LIMIT
                | K::OFFSET
                | K::FETCH
                | K::FOR
        )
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
    /// Does the current token start a select_no_parens (in a parenthesized context)?
    pub(crate) fn select_start(&mut self) -> Result<bool> {
        Ok(match self.tok()? {
            T::Kw(K::SELECT | K::TABLE | K::WITH) | T::WithLa => true,
            T::Kw(K::VALUES) => self.tok_n(1)? == T::Ch('('),
            _ => false,
        })
    }

    /// SelectStmt: select_no_parens | select_with_parens
    pub(crate) fn select_stmt(&mut self) -> Result<SelectStmt> {
        let with = self.opt_with_clause()?;
        let first = self.select_clause()?;
        self.select_rest_with(first, with)
    }

    /// A top-level statement starting with SELECT, VALUES, TABLE, '(' or
    /// WITH (which can also head INSERT, UPDATE, DELETE, MERGE).
    pub(crate) fn select_or_with_stmt(&mut self) -> Result<Stmt> {
        let with = self.opt_with_clause()?;
        if with.is_some() {
            match self.tok()? {
                T::Kw(K::INSERT) => return Ok(Stmt::Insert(Box::new(self.insert_stmt(with)?))),
                T::Kw(K::UPDATE) => return Ok(Stmt::Update(Box::new(self.update_stmt(with)?))),
                T::Kw(K::DELETE_P) => return Ok(Stmt::Delete(Box::new(self.delete_stmt(with)?))),
                T::Kw(K::MERGE) => return Ok(Stmt::Merge(Box::new(self.merge_stmt(with)?))),
                _ => {}
            }
        }
        let first = self.select_clause()?;
        Ok(Stmt::Select(Box::new(self.select_rest_with(first, with)?)))
    }

    /// SelectStmt only (DECLARE CURSOR, VIEW, ...).
    pub(crate) fn select_or_with_select(&mut self) -> Result<SelectStmt> {
        self.select_stmt()
    }

    /// opt_with_clause
    pub(crate) fn opt_with_clause(&mut self) -> Result<Option<WithClause>> {
        if !matches!(self.tok()?, T::Kw(K::WITH) | T::WithLa) {
            return Ok(None);
        }
        let location = self.skip()?;
        let recursive = self.kw(K::RECURSIVE)? && is_col_id(self.tok_n(1)?);
        if recursive {
            self.skip()?;
        }
        let mut ctes = Vec::new();
        loop {
            ctes.push(self.common_table_expr()?);
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        Ok(Some(WithClause {
            ctes,
            recursive,
            location,
        }))
    }

    /// common_table_expr
    fn common_table_expr(&mut self) -> Result<CommonTableExpr> {
        let (ctename, location) = self.col_id_loc()?;
        let aliascolnames = self.opt_column_list()?;
        self.expect_kw(K::AS)?;
        let ctematerialized = match self.tok()? {
            T::Kw(K::MATERIALIZED) => {
                self.skip()?;
                CTEMaterialize::Always
            }
            T::Kw(K::NOT) => {
                self.skip()?;
                self.expect_kw(K::MATERIALIZED)?;
                CTEMaterialize::Never
            }
            _ => CTEMaterialize::Default,
        };
        self.expect(T::Ch('('))?;
        let ctequery = self.preparable_stmt()?;
        self.expect(T::Ch(')'))?;
        let search_clause = if self.kw(K::SEARCH)? {
            let location = self.skip()?;
            let breadth = if self.eat_kw(K::BREADTH)? {
                true
            } else {
                self.expect_kw(K::DEPTH)?;
                false
            };
            self.expect_kw(K::FIRST_P)?;
            self.expect_kw(K::BY)?;
            let search_col_list = self.name_list()?;
            self.expect_kw(K::SET)?;
            let search_seq_column = self.col_id()?;
            Some(CTESearchClause {
                search_col_list,
                search_breadth_first: breadth,
                search_seq_column,
                location,
            })
        } else {
            None
        };
        let cycle_clause = if self.kw(K::CYCLE)? {
            let location = self.skip()?;
            let cycle_col_list = self.name_list()?;
            self.expect_kw(K::SET)?;
            let cycle_mark_column = self.col_id()?;
            let (value, default) = if self.eat_kw(K::TO)? {
                let v = self.aexpr_const()?;
                self.expect_kw(K::DEFAULT)?;
                let d = self.aexpr_const()?;
                (v, d)
            } else {
                (
                    a_const(Some(Value::Boolean(true)), -1),
                    a_const(Some(Value::Boolean(false)), -1),
                )
            };
            self.expect_kw(K::USING)?;
            let cycle_path_column = self.col_id()?;
            Some(CTECycleClause {
                cycle_col_list,
                cycle_mark_column,
                cycle_mark_value: Some(value),
                cycle_mark_default: Some(default),
                cycle_path_column,
                location,
            })
        } else {
            None
        };
        Ok(CommonTableExpr {
            ctename,
            aliascolnames,
            ctematerialized,
            ctequery: Box::new(ctequery),
            search_clause,
            cycle_clause,
            location,
        })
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

    /// The rest of select_no_parens after its first select_clause.
    pub(crate) fn select_rest(&mut self, first: SelectStmt) -> Result<SelectStmt> {
        self.select_rest_with(first, None)
    }

    /// The rest of select_no_parens after its first select_clause: set
    /// operations, then ORDER BY, locking and LIMIT/OFFSET (insertSelectOptions).
    fn select_rest_with(
        &mut self,
        first: SelectStmt,
        with: Option<WithClause>,
    ) -> Result<SelectStmt> {
        let mut s = self.setop(first, 0)?;
        let sort = if self.tok()? == T::Kw(K::ORDER) {
            self.sort_clause()?
        } else {
            Vec::new()
        };
        let mut locking = Vec::new();
        let limit = if self.kw(K::FOR)? {
            locking = self.for_locking_clause()?;
            self.opt_select_limit()?
        } else {
            let l = self.opt_select_limit()?;
            if l.is_some() && self.kw(K::FOR)? {
                locking = self.for_locking_clause()?;
            }
            l
        };
        self.insert_select_options(&mut s, sort, locking, limit, with)?;
        Ok(s)
    }

    /// for_locking_clause: for_locking_item+ | FOR READ ONLY
    fn for_locking_clause(&mut self) -> Result<Vec<LockingClause>> {
        if self.tok_n(1)? == T::Kw(K::READ) {
            self.skip()?;
            self.skip()?;
            self.expect_kw(K::ONLY)?;
            return Ok(Vec::new());
        }
        let mut v = Vec::new();
        while self.kw(K::FOR)? {
            let strength = self.for_locking_strength()?;
            let locked_rels = if self.eat_kw(K::OF)? {
                self.qualified_name_list()?
            } else {
                Vec::new()
            };
            let wait_policy = if self.eat_kw(K::NOWAIT)? {
                LockWaitPolicy::Error
            } else if self.kw(K::SKIP)? {
                self.skip()?;
                self.expect_kw(K::LOCKED)?;
                LockWaitPolicy::Skip
            } else {
                LockWaitPolicy::Block
            };
            v.push(LockingClause {
                locked_rels,
                strength,
                wait_policy,
            });
        }
        Ok(v)
    }

    /// for_locking_strength, at FOR.
    pub(crate) fn for_locking_strength(&mut self) -> Result<LockClauseStrength> {
        self.expect_kw(K::FOR)?;
        Ok(match self.tok()? {
            T::Kw(K::UPDATE) => {
                self.skip()?;
                LockClauseStrength::ForUpdate
            }
            T::Kw(K::NO) => {
                self.skip()?;
                self.expect_kw(K::KEY)?;
                self.expect_kw(K::UPDATE)?;
                LockClauseStrength::ForNoKeyUpdate
            }
            T::Kw(K::SHARE) => {
                self.skip()?;
                LockClauseStrength::ForShare
            }
            T::Kw(K::KEY) => {
                self.skip()?;
                self.expect_kw(K::SHARE)?;
                LockClauseStrength::ForKeyShare
            }
            _ => return self.syntax_error(),
        })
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
        locking: Vec<LockingClause>,
        limit: Option<SelectLimit>,
        with: Option<WithClause>,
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
        s.locking_clause.extend(locking);
        if let Some(limit) = limit {
            if let Some(off) = limit.offset {
                if s.limit_offset.is_some() {
                    return Err(errors::error!(
                        SYNTAX_ERROR,
                        "multiple OFFSET clauses not allowed"
                    )
                    .position(self.pos(limit.offset_loc)));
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
                if s.locking_clause
                    .iter()
                    .any(|l| l.wait_policy == LockWaitPolicy::Skip)
                {
                    return Err(errors::error!(
                        SYNTAX_ERROR,
                        "%s and %s options cannot be used together",
                        "SKIP LOCKED",
                        "WITH TIES"
                    )
                    .position(self.pos(limit.option_loc)));
                }
                s.limit_option = LimitOption::WithTies;
            }
        }
        if let Some(w) = with {
            if s.with_clause.is_some() {
                return Err(
                    errors::error!(SYNTAX_ERROR, "multiple WITH clauses not allowed")
                        .position(self.pos(w.location)),
                );
            }
            s.with_clause = Some(w);
        }
        Ok(())
    }

    /// What follows SELECT in simple_select: DISTINCT, the target list,
    /// INTO (if `into_ok`), FROM, WHERE, GROUP BY, HAVING, WINDOW.
    fn select_body(&mut self, s: &mut SelectStmt, into_ok: bool) -> Result<()> {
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
        if into_ok && self.kw(K::INTO)? {
            self.skip()?;
            let rel = self.opt_temp_table_name()?;
            s.into_clause = Some(Box::new(IntoClause {
                rel,
                col_names: Vec::new(),
                access_method: None,
                options: Vec::new(),
                on_commit: OnCommitAction::Noop,
                table_space_name: None,
                skip_data: false,
            }));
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
            s.group_clause = self.group_by_list()?;
        }
        if self.eat_kw(K::HAVING)? {
            s.having_clause = Some(self.a_expr()?);
        }
        if self.eat_kw(K::WINDOW)? {
            loop {
                let name = self.col_id()?;
                self.expect_kw(K::AS)?;
                let mut w = self.window_specification()?;
                w.name = Some(name);
                s.window_clause.push(w);
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
        }
        Ok(())
    }

    /// PLpgSQL_Expr: a select_body without INTO, then opt_sort_clause
    /// opt_select_limit opt_for_locking_clause.
    pub(crate) fn plpgsql_expr(&mut self) -> Result<SelectStmt> {
        let mut s = SelectStmt::default();
        self.select_body(&mut s, false)?;
        let sort = if self.tok()? == T::Kw(K::ORDER) {
            self.sort_clause()?
        } else {
            Vec::new()
        };
        let limit = self.opt_select_limit()?;
        let locking = if self.kw(K::FOR)? {
            self.for_locking_clause()?
        } else {
            Vec::new()
        };
        self.insert_select_options(&mut s, sort, locking, limit, None)?;
        Ok(s)
    }

    /// PLAssignStmt: plassign_target opt_indirection plassign_equals
    /// PLpgSQL_Expr.
    pub(crate) fn pl_assign_stmt(&mut self, nnames: i32) -> Result<PLAssignStmt> {
        let location = self.loc()?;
        let name = match self.tok()? {
            T::Param(n) => {
                self.skip()?;
                format!("${n}")
            }
            _ => self.col_id()?,
        };
        let indirection = if matches!(self.tok()?, T::Ch('.' | '[')) {
            self.indirection()?
        } else {
            Vec::new()
        };
        self.check_indirection(&indirection)?;
        if !matches!(self.tok()?, T::ColonEquals | T::Ch('=')) {
            return self.syntax_error();
        }
        self.skip()?;
        let val = Box::new(self.plpgsql_expr()?);
        Ok(PLAssignStmt {
            name,
            indirection,
            nnames,
            val,
            location,
        })
    }

    /// simple_select: SELECT ... | values_clause | TABLE relation_expr
    fn simple_select(&mut self) -> Result<SelectStmt> {
        let mut s = SelectStmt::default();
        match self.tok()? {
            T::Kw(K::SELECT) => {
                self.skip()?;
                self.select_body(&mut s, true)?;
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

    /// OptTempTableName
    fn opt_temp_table_name(&mut self) -> Result<RangeVar> {
        let persistence = match self.tok()? {
            T::Kw(K::TEMPORARY | K::TEMP | K::LOCAL | K::GLOBAL | K::UNLOGGED) => {
                let p = self.opt_temp()?;
                self.eat_kw(K::TABLE)?;
                p
            }
            T::Kw(K::TABLE) => {
                self.skip()?;
                RELPERSISTENCE_PERMANENT
            }
            _ => RELPERSISTENCE_PERMANENT,
        };
        let mut r = self.qualified_name()?;
        r.relpersistence = persistence;
        Ok(r)
    }

    /// group_by_list
    fn group_by_list(&mut self) -> Result<Vec<Node>> {
        let mut v = vec![self.group_by_item()?];
        while self.eat(T::Ch(','))? {
            v.push(self.group_by_item()?);
        }
        Ok(v)
    }

    /// group_by_item: a_expr | '(' ')' | CUBE/ROLLUP '(' expr_list ')' | GROUPING SETS '(' group_by_list ')'
    fn group_by_item(&mut self) -> Result<Node> {
        let location = self.loc()?;
        let n = self.tok_n(1)?;
        let gs = |kind, content| {
            Node::GroupingSet(GroupingSet {
                kind,
                content,
                location,
            })
        };
        match self.tok()? {
            T::Ch('(') if n == T::Ch(')') => {
                self.skip()?;
                self.skip()?;
                Ok(gs(GroupingSetKind::Empty, Vec::new()))
            }
            T::Kw(k @ (K::CUBE | K::ROLLUP)) if n == T::Ch('(') => {
                self.skip()?;
                self.skip()?;
                let v = self.expr_list()?;
                self.expect(T::Ch(')'))?;
                let kind = if k == K::CUBE {
                    GroupingSetKind::Cube
                } else {
                    GroupingSetKind::Rollup
                };
                Ok(gs(kind, v))
            }
            T::Kw(K::GROUPING) if n == T::Kw(K::SETS) => {
                self.skip()?;
                self.skip()?;
                self.expect(T::Ch('('))?;
                let v = self.group_by_list()?;
                self.expect(T::Ch(')'))?;
                Ok(gs(GroupingSetKind::Sets, v))
            }
            _ => self.a_expr(),
        }
    }

    /// window_specification: '(' [existing name] [PARTITION BY ...] [ORDER BY ...] [frame] ')'
    pub(crate) fn window_specification(&mut self) -> Result<WindowDef> {
        let location = self.expect(T::Ch('('))?;
        let t = self.tok()?;
        let refname =
            if is_col_id(t) && !matches!(t, T::Kw(K::PARTITION | K::RANGE | K::ROWS | K::GROUPS)) {
                Some(self.col_id()?)
            } else {
                None
            };
        let partition_clause = if self.kw(K::PARTITION)? {
            self.skip()?;
            self.expect_kw(K::BY)?;
            self.expr_list()?
        } else {
            Vec::new()
        };
        let order_clause = if self.kw(K::ORDER)? {
            self.sort_clause()?
        } else {
            Vec::new()
        };
        let mut w = self.opt_frame_clause()?;
        self.expect(T::Ch(')'))?;
        w.refname = refname;
        w.partition_clause = partition_clause;
        w.order_clause = order_clause;
        w.location = location;
        Ok(w)
    }

    /// opt_frame_clause
    fn opt_frame_clause(&mut self) -> Result<WindowDef> {
        let mode = match self.tok()? {
            T::Kw(K::RANGE) => FRAMEOPTION_RANGE,
            T::Kw(K::ROWS) => FRAMEOPTION_ROWS,
            T::Kw(K::GROUPS) => FRAMEOPTION_GROUPS,
            _ => {
                return Ok(WindowDef {
                    frame_options: FRAMEOPTION_DEFAULTS,
                    ..WindowDef::default()
                });
            }
        };
        self.skip()?;
        let wins = |m: &'static str| errmsg(errors::sqlstate::WINDOWING_ERROR, m, Vec::new());
        let mut w = if self.kw(K::BETWEEN)?
            && !matches!(self.tok_n(1)?, T::Typecast | T::Ch('.' | '['))
        {
            self.skip()?;
            let l1 = self.loc()?;
            let mut n1 = self.frame_bound()?;
            self.expect_kw(K::AND)?;
            let l2 = self.loc()?;
            let n2 = self.frame_bound()?;
            let mut fo = n1.frame_options | (n2.frame_options << 1) | FRAMEOPTION_BETWEEN;
            fo |= 0;
            let err = |m: &'static str, l: Loc| Err(wins(m).position(self.pos(l)));
            if fo & FRAMEOPTION_START_UNBOUNDED_FOLLOWING != 0 {
                return err("frame start cannot be UNBOUNDED FOLLOWING", l1);
            }
            if fo & FRAMEOPTION_END_UNBOUNDED_PRECEDING != 0 {
                return err("frame end cannot be UNBOUNDED PRECEDING", l2);
            }
            if fo & FRAMEOPTION_START_CURRENT_ROW != 0 && fo & FRAMEOPTION_END_OFFSET_PRECEDING != 0
            {
                return err(
                    "frame starting from current row cannot have preceding rows",
                    l2,
                );
            }
            if fo & FRAMEOPTION_START_OFFSET_FOLLOWING != 0
                && fo & (FRAMEOPTION_END_OFFSET_PRECEDING | FRAMEOPTION_END_CURRENT_ROW) != 0
            {
                return err(
                    "frame starting from following row cannot have preceding rows",
                    l2,
                );
            }
            n1.frame_options = fo;
            n1.end_offset = n2.start_offset;
            n1
        } else {
            let l1 = self.loc()?;
            let mut n = self.frame_bound()?;
            if n.frame_options & FRAMEOPTION_START_UNBOUNDED_FOLLOWING != 0 {
                return Err(
                    wins("frame start cannot be UNBOUNDED FOLLOWING").position(self.pos(l1))
                );
            }
            if n.frame_options & FRAMEOPTION_START_OFFSET_FOLLOWING != 0 {
                return Err(
                    wins("frame starting from following row cannot end with current row")
                        .position(self.pos(l1)),
                );
            }
            n.frame_options |= FRAMEOPTION_END_CURRENT_ROW;
            n
        };
        w.frame_options |= FRAMEOPTION_NONDEFAULT | mode;
        if self.kw(K::EXCLUDE)? {
            self.skip()?;
            w.frame_options |= match self.tok()? {
                T::Kw(K::CURRENT_P) => {
                    self.skip()?;
                    self.expect_kw(K::ROW)?;
                    FRAMEOPTION_EXCLUDE_CURRENT_ROW
                }
                T::Kw(K::GROUP_P) => {
                    self.skip()?;
                    FRAMEOPTION_EXCLUDE_GROUP
                }
                T::Kw(K::TIES) => {
                    self.skip()?;
                    FRAMEOPTION_EXCLUDE_TIES
                }
                _ => {
                    self.expect_kw(K::NO)?;
                    self.expect_kw(K::OTHERS)?;
                    0
                }
            };
        }
        Ok(w)
    }

    /// frame_bound
    fn frame_bound(&mut self) -> Result<WindowDef> {
        let n = self.tok_n(1)?;
        let fo = |f| WindowDef {
            frame_options: f,
            ..WindowDef::default()
        };
        match self.tok()? {
            T::Kw(K::UNBOUNDED) if matches!(n, T::Kw(K::PRECEDING | K::FOLLOWING)) => {
                self.skip()?;
                let p = self.next()?.kind == TokenKind::Keyword(K::PRECEDING);
                Ok(fo(if p {
                    FRAMEOPTION_START_UNBOUNDED_PRECEDING
                } else {
                    FRAMEOPTION_START_UNBOUNDED_FOLLOWING
                }))
            }
            T::Kw(K::CURRENT_P) if n == T::Kw(K::ROW) => {
                self.skip()?;
                self.skip()?;
                Ok(fo(FRAMEOPTION_START_CURRENT_ROW))
            }
            _ => {
                let e = self.a_expr()?;
                let f = if self.eat_kw(K::PRECEDING)? {
                    FRAMEOPTION_START_OFFSET_PRECEDING
                } else {
                    self.expect_kw(K::FOLLOWING)?;
                    FRAMEOPTION_START_OFFSET_FOLLOWING
                };
                let mut w = fo(f);
                w.start_offset = Some(e);
                Ok(w)
            }
        }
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
    pub(crate) fn table_ref(&mut self) -> Result<TableRef> {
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
                    TableRef::RangeTableFunc(mut f) => {
                        f.lateral = true;
                        Ok(TableRef::RangeTableFunc(f))
                    }
                    TableRef::JsonTable(mut f) => {
                        f.lateral = true;
                        Ok(TableRef::JsonTable(f))
                    }
                    _ => self.syntax_error(),
                }
            }
            _ => self.relation_or_func(),
        }
    }

    /// `relation_expr opt_alias_clause [tablesample_clause]`, `func_table
    /// func_alias_clause`, xmltable, json_table.
    fn relation_or_func(&mut self) -> Result<TableRef> {
        let t = self.tok()?;
        let func = match t {
            T::Kw(K::ONLY) => None,
            T::Kw(K::ROWS) if self.tok_n(1)? == T::Kw(K::FROM) => {
                self.skip()?;
                self.skip()?;
                self.expect(T::Ch('('))?;
                let mut functions = Vec::new();
                let mut colls = Vec::new();
                loop {
                    functions.push(self.func_expr_windowless()?);
                    colls.push(if self.kw(K::AS)? {
                        self.skip()?;
                        self.table_func_element_list()?
                    } else {
                        Vec::new()
                    });
                    if !self.eat(T::Ch(','))? {
                        break;
                    }
                }
                self.expect(T::Ch(')'))?;
                let ordinality = self.opt_ordinality()?;
                let (alias, coldeflist) = self.func_alias_clause()?;
                return Ok(TableRef::RangeFunction(Box::new(RangeFunction {
                    lateral: false,
                    ordinality,
                    is_rowsfrom: true,
                    functions,
                    alias,
                    function_coldeflists: colls,
                    coldeflist,
                })));
            }
            T::Kw(K::XMLTABLE) if self.tok_n(1)? == T::Ch('(') => {
                let mut f = self.xmltable()?;
                f.alias = self.opt_alias_clause()?;
                return Ok(TableRef::RangeTableFunc(Box::new(f)));
            }
            T::Kw(K::JSON_TABLE) if self.tok_n(1)? == T::Ch('(') => {
                let mut f = self.json_table()?;
                f.alias = self.opt_alias_clause()?;
                return Ok(TableRef::JsonTable(Box::new(f)));
            }
            T::Kw(k) if self.common_subexpr_start(k)? => Some(self.func_expr_common_subexpr()?),
            T::Kw(K::JSON_OBJECTAGG | K::JSON_ARRAYAGG) if self.tok_n(1)? == T::Ch('(') => {
                Some(self.json_aggregate_func()?)
            }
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
                    return self.opt_tablesample(rel);
                }
            }
            _ => return self.syntax_error(),
        };
        let Some(f) = func else {
            let mut rel = self.relation_expr()?;
            rel.alias = self.opt_alias_clause()?;
            return self.opt_tablesample(rel);
        };
        let ordinality = self.opt_ordinality()?;
        let (alias, coldeflist) = self.func_alias_clause()?;
        Ok(TableRef::RangeFunction(Box::new(RangeFunction {
            lateral: false,
            ordinality,
            is_rowsfrom: false,
            functions: vec![f],
            alias,
            function_coldeflists: vec![Vec::new()],
            coldeflist,
        })))
    }

    /// opt_ordinality: WITH_LA ORDINALITY
    fn opt_ordinality(&mut self) -> Result<bool> {
        if self.tok()? == T::WithLa && self.tok_n(1)? == T::Kw(K::ORDINALITY) {
            self.skip()?;
            self.skip()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// '(' TableFuncElementList ')'
    fn table_func_element_list(&mut self) -> Result<Vec<ColumnDef>> {
        self.expect(T::Ch('('))?;
        let mut v = vec![self.table_func_element()?];
        while self.eat(T::Ch(','))? {
            v.push(self.table_func_element()?);
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// func_alias_clause: alias_clause | [AS] [ColId] '(' TableFuncElementList ')'
    fn func_alias_clause(&mut self) -> Result<(Option<Alias>, Vec<ColumnDef>)> {
        let has_as = self.eat_kw(K::AS)?;
        if has_as && self.tok()? == T::Ch('(') {
            return Ok((None, self.table_func_element_list()?));
        }
        if !has_as && !is_col_id(self.tok()?) {
            return Ok((None, Vec::new()));
        }
        let aliasname = self.col_id()?;
        if self.tok()? != T::Ch('(') {
            return Ok((
                Some(Alias {
                    aliasname,
                    colnames: Vec::new(),
                }),
                Vec::new(),
            ));
        }
        // '(' name_list ')' or '(' TableFuncElementList ')': a ColId followed
        // by ',' or ')' is a plain column alias.
        if is_col_id(self.tok_n(1)?) && matches!(self.tok_n(2)?, T::Ch(',' | ')')) {
            self.skip()?;
            let colnames = self.name_list()?;
            self.expect(T::Ch(')'))?;
            return Ok((
                Some(Alias {
                    aliasname,
                    colnames,
                }),
                Vec::new(),
            ));
        }
        let cols = self.table_func_element_list()?;
        Ok((
            Some(Alias {
                aliasname,
                colnames: Vec::new(),
            }),
            cols,
        ))
    }

    /// `[tablesample_clause]` after `relation_expr opt_alias_clause`.
    fn opt_tablesample(&mut self, rel: RangeVar) -> Result<TableRef> {
        if !self.kw(K::TABLESAMPLE)? {
            return Ok(TableRef::RangeVar(rel));
        }
        self.skip()?;
        let location = self.loc()?;
        let method = self.func_name_list()?;
        self.expect(T::Ch('('))?;
        let args = self.expr_list()?;
        self.expect(T::Ch(')'))?;
        let repeatable = if self.eat_kw(K::REPEATABLE)? {
            Some(self.paren_a_expr()?)
        } else {
            None
        };
        Ok(TableRef::RangeTableSample(Box::new(RangeTableSample {
            relation: TableRef::RangeVar(rel),
            method,
            args,
            repeatable,
            location,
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
        errors::check_stack_depth()?;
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
