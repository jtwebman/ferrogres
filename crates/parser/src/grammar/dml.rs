//! INSERT (ON CONFLICT, OVERRIDING), UPDATE (multiple-column SET), DELETE,
//! MERGE, RETURNING, WHERE CURRENT OF.

use super::*;

impl Parser<'_, '_> {
    /// returning_clause: RETURNING [WITH '(' returning_options ')'] target_list
    fn returning_clause(&mut self) -> Result<Option<ReturningClause>> {
        if !self.eat_kw(K::RETURNING)? {
            return Ok(None);
        }
        let mut options = Vec::new();
        if self.kw(K::WITH)? && self.tok_n(1)? == T::Ch('(') {
            self.skip()?;
            self.skip()?;
            loop {
                let location = self.loc()?;
                let option = match self.tok()? {
                    T::Kw(K::OLD) => ReturningOptionKind::Old,
                    T::Kw(K::NEW) => ReturningOptionKind::New,
                    _ => return self.syntax_error(),
                };
                self.skip()?;
                self.expect_kw(K::AS)?;
                let value = self.col_id()?;
                options.push(ReturningOption {
                    option,
                    value,
                    location,
                });
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
            self.expect(T::Ch(')'))?;
        }
        Ok(Some(ReturningClause {
            options,
            exprs: self.target_list()?,
        }))
    }

    /// override_kind after OVERRIDING, plus VALUE
    fn overriding(&mut self) -> Result<OverridingKind> {
        self.expect_kw(K::OVERRIDING)?;
        let k = if self.eat_kw(K::USER)? {
            OverridingKind::UserValue
        } else {
            self.expect_kw(K::SYSTEM_P)?;
            OverridingKind::SystemValue
        };
        self.expect_kw(K::VALUE_P)?;
        Ok(k)
    }

    /// '(' insert_column_list ')'
    fn insert_column_list(&mut self) -> Result<Vec<ResTarget>> {
        self.expect(T::Ch('('))?;
        let mut cols = vec![self.target_column()?];
        while self.eat(T::Ch(','))? {
            cols.push(self.target_column()?);
        }
        self.expect(T::Ch(')'))?;
        Ok(cols)
    }

    /// InsertStmt: opt_with_clause INSERT INTO insert_target insert_rest opt_on_conflict returning_clause
    pub(crate) fn insert_stmt(&mut self, with_clause: Option<WithClause>) -> Result<InsertStmt> {
        self.expect_kw(K::INSERT)?;
        self.expect_kw(K::INTO)?;
        let mut relation = self.qualified_name()?;
        if self.eat_kw(K::AS)? {
            relation.alias = Some(Alias {
                aliasname: self.col_id()?,
                colnames: Vec::new(),
            });
        }
        let mut cols = Vec::new();
        let mut override_ = OverridingKind::NotSet;
        let select_stmt = if self.tok()? == T::Kw(K::DEFAULT) {
            self.skip()?;
            self.expect_kw(K::VALUES)?;
            None
        } else {
            // '(' starts either a select_with_parens or the column list.
            let columns = self.tok()? == T::Ch('(')
                && !match self.tok_n(1)? {
                    T::Kw(K::SELECT | K::TABLE | K::WITH) | T::WithLa | T::Ch('(') => true,
                    T::Kw(K::VALUES) => self.tok_n(2)? == T::Ch('('),
                    _ => false,
                };
            if columns {
                cols = self.insert_column_list()?;
            }
            if self.kw(K::OVERRIDING)? {
                override_ = self.overriding()?;
            }
            Some(self.select_stmt()?)
        };
        let on_conflict_clause = self.opt_on_conflict()?;
        Ok(InsertStmt {
            relation,
            cols,
            select_stmt,
            returning_clause: self.returning_clause()?,
            on_conflict_clause,
            with_clause,
            override_,
        })
    }

    /// opt_on_conflict
    fn opt_on_conflict(&mut self) -> Result<Option<Box<OnConflictClause>>> {
        if !self.kw2(K::ON, K::CONFLICT)? {
            return Ok(None);
        }
        let location = self.skip()?;
        self.skip()?;
        let infer = match self.tok()? {
            T::Ch('(') => {
                let location = self.skip()?;
                let mut index_elems = vec![self.index_elem()?];
                while self.eat(T::Ch(','))? {
                    index_elems.push(self.index_elem()?);
                }
                self.expect(T::Ch(')'))?;
                Some(InferClause {
                    index_elems,
                    where_clause: self.where_clause()?,
                    conname: None,
                    location,
                })
            }
            T::Kw(K::ON) => {
                let location = self.skip()?;
                self.expect_kw(K::CONSTRAINT)?;
                Some(InferClause {
                    index_elems: Vec::new(),
                    where_clause: None,
                    conname: Some(self.name()?),
                    location,
                })
            }
            _ => None,
        };
        self.expect_kw(K::DO)?;
        let mut c = OnConflictClause {
            action: OnConflictAction::Nothing,
            infer,
            lock_strength: LockClauseStrength::None,
            target_list: Vec::new(),
            where_clause: None,
            location,
        };
        match self.tok()? {
            T::Kw(K::SELECT) => {
                self.skip()?;
                c.action = OnConflictAction::Select;
                if self.kw(K::FOR)? {
                    c.lock_strength = self.for_locking_strength()?;
                }
                c.where_clause = self.where_clause()?;
            }
            T::Kw(K::UPDATE) => {
                self.skip()?;
                self.expect_kw(K::SET)?;
                c.action = OnConflictAction::Update;
                c.target_list = self.set_clause_list()?;
                c.where_clause = self.where_clause()?;
            }
            _ => {
                self.expect_kw(K::NOTHING)?;
            }
        }
        Ok(Some(Box::new(c)))
    }

    /// set_clause_list
    fn set_clause_list(&mut self) -> Result<Vec<ResTarget>> {
        let mut v = Vec::new();
        loop {
            if self.tok()? == T::Ch('(') {
                self.skip()?;
                let mut cols = vec![self.target_column()?];
                while self.eat(T::Ch(','))? {
                    cols.push(self.target_column()?);
                }
                self.expect(T::Ch(')'))?;
                self.expect(T::Ch('='))?;
                let source = self.a_expr()?;
                let n = cols.len() as i32;
                for (i, mut c) in cols.into_iter().enumerate() {
                    c.val = Some(Node::MultiAssignRef(Box::new(MultiAssignRef {
                        source: source.clone(),
                        colno: i as i32 + 1,
                        ncolumns: n,
                    })));
                    v.push(c);
                }
            } else {
                let mut t = self.target_column()?;
                self.expect(T::Ch('='))?;
                t.val = Some(self.a_expr()?);
                v.push(t);
            }
            if !self.eat(T::Ch(','))? {
                return Ok(v);
            }
        }
    }

    /// relation_expr_opt_alias: relation_expr [[AS] ColId]; a bare SET is never an alias.
    fn relation_expr_opt_alias(&mut self) -> Result<RangeVar> {
        let mut r = self.relation_expr()?;
        let t = self.tok()?;
        if self.eat_kw(K::AS)? || (is_col_id(t) && t != T::Kw(K::SET)) {
            r.alias = Some(Alias {
                aliasname: self.col_id()?,
                colnames: Vec::new(),
            });
        }
        Ok(r)
    }

    /// where_or_current_clause
    fn where_or_current_clause(&mut self) -> Result<Option<Node>> {
        if self.kw(K::WHERE)? && self.tok_n(1)? == T::Kw(K::CURRENT_P) && self.tok_n(2)? == T::Kw(K::OF)
        {
            self.skip()?;
            self.skip()?;
            self.skip()?;
            let name = self.name()?;
            return Ok(Some(Node::CurrentOfExpr(CurrentOfExpr {
                cursor_name: Some(name),
                cursor_param: 0,
            })));
        }
        self.where_clause()
    }

    /// UpdateStmt
    pub(crate) fn update_stmt(&mut self, with_clause: Option<WithClause>) -> Result<UpdateStmt> {
        self.expect_kw(K::UPDATE)?;
        let relation = self.relation_expr_opt_alias()?;
        self.expect_kw(K::SET)?;
        let target_list = self.set_clause_list()?;
        let from_clause = if self.eat_kw(K::FROM)? {
            self.from_list()?
        } else {
            Vec::new()
        };
        Ok(UpdateStmt {
            relation,
            target_list,
            from_clause,
            where_clause: self.where_or_current_clause()?,
            returning_clause: self.returning_clause()?,
            with_clause,
        })
    }

    /// DeleteStmt
    pub(crate) fn delete_stmt(&mut self, with_clause: Option<WithClause>) -> Result<DeleteStmt> {
        self.expect_kw(K::DELETE_P)?;
        self.expect_kw(K::FROM)?;
        let relation = self.relation_expr_opt_alias()?;
        let using_clause = if self.eat_kw(K::USING)? {
            self.from_list()?
        } else {
            Vec::new()
        };
        Ok(DeleteStmt {
            relation,
            using_clause,
            where_clause: self.where_or_current_clause()?,
            returning_clause: self.returning_clause()?,
            with_clause,
        })
    }

    /// MergeStmt
    pub(crate) fn merge_stmt(&mut self, with_clause: Option<WithClause>) -> Result<MergeStmt> {
        self.expect_kw(K::MERGE)?;
        self.expect_kw(K::INTO)?;
        let relation = self.relation_expr_opt_alias()?;
        self.expect_kw(K::USING)?;
        let source_relation = self.table_ref()?;
        self.expect_kw(K::ON)?;
        let join_condition = self.a_expr()?;
        let mut merge_when_clauses = Vec::new();
        loop {
            self.expect_kw(K::WHEN)?;
            let match_kind = if self.eat_kw(K::MATCHED)? {
                MergeMatchKind::Matched
            } else {
                self.expect_kw(K::NOT)?;
                self.expect_kw(K::MATCHED)?;
                if self.eat_kw(K::BY)? {
                    if self.eat_kw(K::SOURCE)? {
                        MergeMatchKind::NotMatchedBySource
                    } else {
                        self.expect_kw(K::TARGET)?;
                        MergeMatchKind::NotMatchedByTarget
                    }
                } else {
                    MergeMatchKind::NotMatchedByTarget
                }
            };
            let condition = if self.eat_kw(K::AND)? {
                Some(self.a_expr()?)
            } else {
                None
            };
            self.expect_kw(K::THEN)?;
            let mut c = MergeWhenClause {
                match_kind,
                command_type: CmdType::Nothing,
                override_: OverridingKind::NotSet,
                condition,
                target_list: Vec::new(),
                values: Vec::new(),
            };
            let matched = match_kind != MergeMatchKind::NotMatchedByTarget;
            match self.tok()? {
                T::Kw(K::DO) => {
                    self.skip()?;
                    self.expect_kw(K::NOTHING)?;
                }
                T::Kw(K::UPDATE) if matched => {
                    self.skip()?;
                    self.expect_kw(K::SET)?;
                    c.command_type = CmdType::Update;
                    c.target_list = self.set_clause_list()?;
                }
                T::Kw(K::DELETE_P) if matched => {
                    self.skip()?;
                    c.command_type = CmdType::Delete;
                }
                T::Kw(K::INSERT) if !matched => {
                    self.skip()?;
                    c.command_type = CmdType::Insert;
                    if self.kw(K::DEFAULT)? {
                        self.skip()?;
                        self.expect_kw(K::VALUES)?;
                    } else {
                        if self.tok()? == T::Ch('(') {
                            c.target_list = self.insert_column_list()?;
                        }
                        if self.kw(K::OVERRIDING)? {
                            c.override_ = self.overriding()?;
                        }
                        self.expect_kw(K::VALUES)?;
                        self.expect(T::Ch('('))?;
                        c.values = self.expr_list()?;
                        self.expect(T::Ch(')'))?;
                    }
                }
                _ => return self.syntax_error(),
            }
            merge_when_clauses.push(c);
            if !self.kw(K::WHEN)? {
                break;
            }
        }
        Ok(MergeStmt {
            relation,
            source_relation,
            join_condition,
            merge_when_clauses,
            returning_clause: self.returning_clause()?,
            with_clause,
        })
    }
}
