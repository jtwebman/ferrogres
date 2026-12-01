//! INSERT, UPDATE, DELETE, CREATE TABLE, DROP, transaction statements,
//! SET / RESET / SHOW.

use super::expr::{a_const, int_const, negate_float, string_const};
use super::*;
use errors::sqlstate;

fn constraint(contype: ConstrType, location: Loc) -> Constraint {
    Constraint {
        contype,
        conname: None,
        deferrable: false,
        initdeferred: false,
        is_enforced: false,
        skip_validation: false,
        initially_valid: false,
        is_no_inherit: false,
        raw_expr: None,
        nulls_not_distinct: false,
        keys: Vec::new(),
        location,
    }
}

fn set_stmt(kind: VariableSetKind, name: &str, args: Vec<Node>, location: Loc) -> VariableSetStmt {
    VariableSetStmt {
        kind,
        name: Some(name.to_owned()),
        args,
        jumble_args: false,
        is_local: false,
        location,
    }
}

/// Tokens after a keyword that make it a var_name (ColId) rather than the
/// start of a special SET/RESET/SHOW syntax.
fn var_name_follows(t: T) -> bool {
    matches!(t, T::Kw(K::TO | K::FROM) | T::Ch('=' | '.'))
}

impl Parser<'_, '_> {
    /// returning_clause: RETURNING target_list
    fn returning_clause(&mut self) -> Result<Option<ReturningClause>> {
        if self.eat_kw(K::RETURNING)? {
            Ok(Some(ReturningClause {
                exprs: self.target_list()?,
            }))
        } else {
            Ok(None)
        }
    }

    /// InsertStmt: INSERT INTO insert_target insert_rest returning_clause
    pub(crate) fn insert_stmt(&mut self) -> Result<InsertStmt> {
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
        let select_stmt = if self.tok()? == T::Kw(K::DEFAULT) {
            self.skip()?;
            self.expect_kw(K::VALUES)?;
            None
        } else {
            // '(' starts either a select_with_parens or the column list.
            let columns = self.tok()? == T::Ch('(')
                && !match self.tok_n(1)? {
                    T::Kw(K::SELECT | K::TABLE) | T::Ch('(') => true,
                    T::Kw(K::VALUES) => self.tok_n(2)? == T::Ch('('),
                    _ => false,
                };
            if columns {
                self.skip()?;
                cols.push(self.target_column()?);
                while self.eat(T::Ch(','))? {
                    cols.push(self.target_column()?);
                }
                self.expect(T::Ch(')'))?;
            }
            Some(self.select_stmt()?)
        };
        Ok(InsertStmt {
            relation,
            cols,
            select_stmt,
            returning_clause: self.returning_clause()?,
        })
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

    /// UpdateStmt: UPDATE relation_expr_opt_alias SET set_clause_list from_clause where returning
    pub(crate) fn update_stmt(&mut self) -> Result<UpdateStmt> {
        self.expect_kw(K::UPDATE)?;
        let relation = self.relation_expr_opt_alias()?;
        self.expect_kw(K::SET)?;
        let mut target_list = Vec::new();
        loop {
            let mut t = self.target_column()?;
            self.expect(T::Ch('='))?;
            t.val = Some(self.a_expr()?);
            target_list.push(t);
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        let from_clause = if self.eat_kw(K::FROM)? {
            self.from_list()?
        } else {
            Vec::new()
        };
        Ok(UpdateStmt {
            relation,
            target_list,
            from_clause,
            where_clause: self.where_clause()?,
            returning_clause: self.returning_clause()?,
        })
    }

    /// DeleteStmt: DELETE FROM relation_expr_opt_alias using_clause where returning
    pub(crate) fn delete_stmt(&mut self) -> Result<DeleteStmt> {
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
            where_clause: self.where_clause()?,
            returning_clause: self.returning_clause()?,
        })
    }

    /// CreateStmt: CREATE OptTemp TABLE [IF NOT EXISTS] qualified_name '(' OptTableElementList ')' OptInherit
    pub(crate) fn create_stmt(&mut self) -> Result<CreateStmt> {
        self.expect_kw(K::CREATE)?;
        let persistence = self.opt_temp()?;
        self.expect_kw(K::TABLE)?;
        let if_not_exists = self.tok()? == T::Kw(K::IF_P) && self.tok_n(1)? == T::Kw(K::NOT);
        if if_not_exists {
            self.skip()?;
            self.skip()?;
            self.expect_kw(K::EXISTS)?;
        }
        let mut relation = self.qualified_name()?;
        relation.relpersistence = persistence;
        self.expect(T::Ch('('))?;
        let mut table_elts = Vec::new();
        if is_col_id(self.tok()?) && matches!(self.tok_n(1)?, T::Ch(',' | ')')) {
            // `(a, b)`: CREATE TABLE AS's opt_column_list (not supported yet).
            self.name_list()?;
            self.expect(T::Ch(')'))?;
            return self.syntax_error();
        }
        if self.tok()? != T::Ch(')') {
            loop {
                table_elts.push(self.table_element()?);
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
        }
        self.expect(T::Ch(')'))?;
        let mut inh_relations = Vec::new();
        if self.eat_kw(K::INHERITS)? {
            self.expect(T::Ch('('))?;
            loop {
                inh_relations.push(self.qualified_name()?);
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
            self.expect(T::Ch(')'))?;
        }
        Ok(CreateStmt {
            relation,
            table_elts,
            inh_relations,
            if_not_exists,
        })
    }

    /// OptTemp
    fn opt_temp(&mut self) -> Result<u8> {
        let loc = self.loc()?;
        Ok(match self.tok()? {
            T::Kw(K::TEMPORARY | K::TEMP) => {
                self.skip()?;
                RELPERSISTENCE_TEMP
            }
            T::Kw(k @ (K::LOCAL | K::GLOBAL)) => {
                self.skip()?;
                if !self.eat_kw(K::TEMPORARY)? {
                    self.expect_kw(K::TEMP)?;
                }
                if k == K::GLOBAL {
                    let w = errors::report!(
                        Warning,
                        sqlstate::WARNING,
                        "GLOBAL is deprecated in temporary table creation"
                    )
                    .position(self.pos(loc));
                    self.warn(w);
                }
                RELPERSISTENCE_TEMP
            }
            T::Kw(K::UNLOGGED) => {
                self.skip()?;
                RELPERSISTENCE_UNLOGGED
            }
            _ => RELPERSISTENCE_PERMANENT,
        })
    }

    /// TableElement: columnDef | TableConstraint
    fn table_element(&mut self) -> Result<TableElt> {
        match self.tok()? {
            T::Kw(K::CONSTRAINT | K::CHECK | K::UNIQUE | K::PRIMARY) => {
                Ok(TableElt::Constraint(self.table_constraint()?))
            }
            _ => Ok(TableElt::ColumnDef(self.column_def()?)),
        }
    }

    /// TableConstraint: [CONSTRAINT name] ConstraintElem
    fn table_constraint(&mut self) -> Result<Constraint> {
        let loc = self.loc()?;
        let conname = if self.eat_kw(K::CONSTRAINT)? {
            Some(self.col_id()?)
        } else {
            None
        };
        let eloc = self.loc()?;
        let mut c = match self.tok()? {
            T::Kw(K::CHECK) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Check, eloc);
                c.raw_expr = Some(self.paren_a_expr()?);
                c.is_no_inherit = self.opt_no_inherit()?;
                c.is_enforced = true;
                c.initially_valid = true;
                c
            }
            T::Kw(K::UNIQUE) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Unique, eloc);
                c.nulls_not_distinct = !self.opt_unique_null_treatment()?;
                c.keys = self.column_list()?;
                c
            }
            T::Kw(K::PRIMARY) => {
                self.skip()?;
                self.expect_kw(K::KEY)?;
                let mut c = constraint(ConstrType::Primary, eloc);
                c.keys = self.column_list()?;
                c
            }
            _ => return self.syntax_error(),
        };
        if conname.is_some() {
            c.conname = conname;
            c.location = loc;
        }
        Ok(c)
    }

    /// '(' columnList ')'
    fn column_list(&mut self) -> Result<Vec<String>> {
        self.expect(T::Ch('('))?;
        let v = self.name_list()?;
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    fn paren_a_expr(&mut self) -> Result<Node> {
        self.expect(T::Ch('('))?;
        let e = self.a_expr()?;
        self.expect(T::Ch(')'))?;
        Ok(e)
    }

    /// opt_unique_null_treatment: true unless NULLS NOT DISTINCT
    fn opt_unique_null_treatment(&mut self) -> Result<bool> {
        if !self.eat_kw(K::NULLS_P)? {
            return Ok(true);
        }
        let not = self.eat_kw(K::NOT)?;
        self.expect_kw(K::DISTINCT)?;
        Ok(!not)
    }

    /// opt_no_inherit: NO INHERIT
    fn opt_no_inherit(&mut self) -> Result<bool> {
        if self.eat_kw(K::NO)? {
            self.expect_kw(K::INHERIT)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// columnDef: ColId Typename ColQualList (SplitColQualList applied)
    fn column_def(&mut self) -> Result<ColumnDef> {
        let (colname, location) = self.col_id_loc()?;
        let type_name = self.typename()?;
        let mut constraints = Vec::new();
        let mut colls: Vec<CollateClause> = Vec::new();
        loop {
            let loc = self.loc()?;
            match self.tok()? {
                T::Kw(K::CONSTRAINT) => {
                    self.skip()?;
                    let name = self.col_id()?;
                    let Some(mut c) = self.col_constraint_elem()? else {
                        return self.syntax_error();
                    };
                    c.conname = Some(name);
                    c.location = loc;
                    constraints.push(c);
                }
                T::Kw(K::COLLATE) => {
                    self.skip()?;
                    colls.push(CollateClause {
                        arg: None,
                        collname: self.any_name()?,
                        location: loc,
                    });
                }
                _ => match self.col_constraint_elem()? {
                    Some(c) => constraints.push(c),
                    None => break,
                },
            }
        }
        if colls.len() > 1 {
            return Err(errors::error!(
                sqlstate::SYNTAX_ERROR,
                "multiple COLLATE clauses not allowed"
            )
            .position(self.pos(colls[1].location)));
        }
        Ok(ColumnDef {
            colname,
            type_name,
            is_local: true,
            coll_clause: colls.pop(),
            constraints,
            location,
        })
    }

    /// ColConstraintElem, or None if the current token doesn't start one.
    fn col_constraint_elem(&mut self) -> Result<Option<Constraint>> {
        let loc = self.loc()?;
        let c = match self.tok()? {
            T::Kw(K::NOT) => {
                // NOT also starts NOT DEFERRABLE / NOT ENFORCED (not supported yet)
                self.skip()?;
                self.expect_kw(K::NULL_P)?;
                let mut c = constraint(ConstrType::NotNull, loc);
                c.is_no_inherit = self.opt_no_inherit()?;
                c.is_enforced = true;
                c.initially_valid = true;
                c
            }
            T::Kw(K::NULL_P) => {
                self.skip()?;
                constraint(ConstrType::Null, loc)
            }
            T::Kw(K::UNIQUE) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Unique, loc);
                c.nulls_not_distinct = !self.opt_unique_null_treatment()?;
                c
            }
            T::Kw(K::PRIMARY) => {
                self.skip()?;
                self.expect_kw(K::KEY)?;
                constraint(ConstrType::Primary, loc)
            }
            T::Kw(K::CHECK) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Check, loc);
                c.raw_expr = Some(self.paren_a_expr()?);
                c.is_no_inherit = self.opt_no_inherit()?;
                c.is_enforced = true;
                c.initially_valid = true;
                c
            }
            T::Kw(K::DEFAULT) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Default, loc);
                c.raw_expr = Some(self.b_expr()?);
                c
            }
            _ => return Ok(None),
        };
        Ok(Some(c))
    }

    /// DropStmt: DROP object_type_any_name [IF EXISTS] any_name_list opt_drop_behavior
    pub(crate) fn drop_stmt(&mut self) -> Result<DropStmt> {
        use ObjectType as O;
        self.expect_kw(K::DROP)?;
        let t = self.tok()?;
        let remove_type = match t {
            T::Kw(K::TABLE) => O::Table,
            T::Kw(K::SEQUENCE) => O::Sequence,
            T::Kw(K::VIEW) => O::View,
            T::Kw(K::INDEX) => O::Index,
            T::Kw(K::COLLATION) => O::Collation,
            T::Kw(K::CONVERSION_P) => O::Conversion,
            T::Kw(K::STATISTICS) => O::StatisticExt,
            // Two-word types: the shared skip() below consumes the last word.
            T::Kw(K::MATERIALIZED) => {
                self.skip()?;
                if self.tok()? != T::Kw(K::VIEW) {
                    return self.syntax_error();
                }
                O::Matview
            }
            T::Kw(K::FOREIGN) => {
                self.skip()?;
                if self.tok()? != T::Kw(K::TABLE) {
                    return self.syntax_error();
                }
                O::ForeignTable
            }
            T::Kw(K::TEXT_P) => {
                self.skip()?;
                self.expect_kw(K::SEARCH)?;
                match self.tok()? {
                    T::Kw(K::PARSER) => O::TsParser,
                    T::Kw(K::DICTIONARY) => O::TsDictionary,
                    T::Kw(K::TEMPLATE) => O::TsTemplate,
                    T::Kw(K::CONFIGURATION) => O::TsConfiguration,
                    _ => return self.syntax_error(),
                }
            }
            _ => return self.syntax_error(),
        };
        self.skip()?;
        let concurrent = remove_type == O::Index && self.eat_kw(K::CONCURRENTLY)?;
        let missing_ok = self.tok()? == T::Kw(K::IF_P) && self.tok_n(1)? == T::Kw(K::EXISTS);
        if missing_ok {
            self.skip()?;
            self.skip()?;
        }
        let mut objects = vec![self.any_name()?];
        while self.eat(T::Ch(','))? {
            objects.push(self.any_name()?);
        }
        let behavior = if self.eat_kw(K::CASCADE)? {
            DropBehavior::Cascade
        } else {
            self.eat_kw(K::RESTRICT)?;
            DropBehavior::Restrict
        };
        Ok(DropStmt {
            objects,
            remove_type,
            behavior,
            missing_ok,
            concurrent,
        })
    }

    /// TransactionStmt and TransactionStmtLegacy (BEGIN, END).
    pub(crate) fn transaction_stmt(&mut self) -> Result<TransactionStmt> {
        use TransactionStmtKind as Tk;
        let mut s = TransactionStmt {
            kind: Tk::Begin,
            options: Vec::new(),
            savepoint_name: None,
            gid: None,
            chain: false,
            location: -1,
        };
        let T::Kw(k) = self.tok()? else {
            return self.syntax_error();
        };
        self.skip()?;
        match k {
            K::BEGIN_P => {
                self.opt_transaction()?;
                s.options = self.transaction_mode_list(true)?;
            }
            K::START => {
                self.expect_kw(K::TRANSACTION)?;
                s.kind = Tk::Start;
                s.options = self.transaction_mode_list(true)?;
            }
            K::SAVEPOINT => {
                s.kind = Tk::Savepoint;
                let (n, l) = self.col_id_loc()?;
                (s.savepoint_name, s.location) = (Some(n), l);
            }
            K::RELEASE => {
                s.kind = Tk::Release;
                // RELEASE [SAVEPOINT] ColId; SAVEPOINT is itself a ColId.
                if self.tok()? == T::Kw(K::SAVEPOINT) && is_col_id(self.tok_n(1)?) {
                    self.skip()?;
                }
                let (n, l) = self.col_id_loc()?;
                (s.savepoint_name, s.location) = (Some(n), l);
            }
            K::PREPARE => {
                self.expect_kw(K::TRANSACTION)?;
                s.kind = Tk::Prepare;
                let (g, l) = self.sconst()?;
                (s.gid, s.location) = (Some(g), l);
            }
            K::COMMIT | K::ROLLBACK if self.tok()? == T::Kw(K::PREPARED) => {
                self.skip()?;
                s.kind = if k == K::COMMIT {
                    Tk::CommitPrepared
                } else {
                    Tk::RollbackPrepared
                };
                let (g, l) = self.sconst()?;
                (s.gid, s.location) = (Some(g), l);
            }
            _ => {
                // ABORT / COMMIT / END / ROLLBACK opt_transaction ...
                s.kind = if matches!(k, K::COMMIT | K::END_P) {
                    Tk::Commit
                } else {
                    Tk::Rollback
                };
                self.opt_transaction()?;
                if k == K::ROLLBACK && self.eat_kw(K::TO)? {
                    s.kind = Tk::RollbackTo;
                    if self.tok()? == T::Kw(K::SAVEPOINT) && is_col_id(self.tok_n(1)?) {
                        self.skip()?;
                    }
                    let (n, l) = self.col_id_loc()?;
                    (s.savepoint_name, s.location) = (Some(n), l);
                } else if self.eat_kw(K::AND)? {
                    // opt_transaction_chain
                    s.chain = !self.eat_kw(K::NO)?;
                    self.expect_kw(K::CHAIN)?;
                }
            }
        }
        Ok(s)
    }

    /// opt_transaction: WORK | TRANSACTION
    fn opt_transaction(&mut self) -> Result<()> {
        if !self.eat_kw(K::WORK)? {
            self.eat_kw(K::TRANSACTION)?;
        }
        Ok(())
    }

    /// transaction_mode_list (commas optional between items); `or_empty` allows none.
    fn transaction_mode_list(&mut self, or_empty: bool) -> Result<Vec<DefElem>> {
        let starts = |t| matches!(t, T::Kw(K::ISOLATION | K::READ | K::DEFERRABLE | K::NOT));
        let mut v = Vec::new();
        if !starts(self.tok()?) {
            return if or_empty { Ok(v) } else { self.syntax_error() };
        }
        loop {
            v.push(self.transaction_mode_item()?);
            if self.eat(T::Ch(','))? {
                if !starts(self.tok()?) {
                    return self.syntax_error();
                }
            } else if !starts(self.tok()?) {
                return Ok(v);
            }
        }
    }

    /// transaction_mode_item
    fn transaction_mode_item(&mut self) -> Result<DefElem> {
        let location = self.loc()?;
        let elem = |defname: &str, arg| DefElem {
            defname: defname.into(),
            arg,
            location,
        };
        Ok(match self.tok()? {
            T::Kw(K::ISOLATION) => {
                self.skip()?;
                self.expect_kw(K::LEVEL)?;
                let lloc = self.loc()?;
                let level = match self.tok()? {
                    T::Kw(K::READ) => {
                        self.skip()?;
                        if self.eat_kw(K::UNCOMMITTED)? {
                            "read uncommitted"
                        } else {
                            self.expect_kw(K::COMMITTED)?;
                            "read committed"
                        }
                    }
                    T::Kw(K::REPEATABLE) => {
                        self.skip()?;
                        self.expect_kw(K::READ)?;
                        "repeatable read"
                    }
                    T::Kw(K::SERIALIZABLE) => {
                        self.skip()?;
                        "serializable"
                    }
                    _ => return self.syntax_error(),
                };
                elem("transaction_isolation", string_const(level.into(), lloc))
            }
            T::Kw(K::READ) => {
                self.skip()?;
                let ro = if self.eat_kw(K::ONLY)? {
                    1
                } else {
                    self.expect_kw(K::WRITE)?;
                    0
                };
                elem("transaction_read_only", int_const(ro, location))
            }
            T::Kw(K::DEFERRABLE) => {
                self.skip()?;
                elem("transaction_deferrable", int_const(1, location))
            }
            _ => {
                self.expect_kw(K::NOT)?;
                self.expect_kw(K::DEFERRABLE)?;
                elem("transaction_deferrable", int_const(0, location))
            }
        })
    }

    /// var_name: ColId ('.' ColId)*
    fn var_name(&mut self) -> Result<String> {
        let mut s = self.col_id()?;
        while self.eat(T::Ch('.'))? {
            s.push('.');
            s.push_str(&self.col_id()?);
        }
        Ok(s)
    }

    /// VariableSetStmt: SET [LOCAL | SESSION] set_rest
    pub(crate) fn variable_set_stmt(&mut self) -> Result<VariableSetStmt> {
        self.expect_kw(K::SET)?;
        let n = self.tok_n(1)?;
        let is_local = match self.tok()? {
            T::Kw(K::LOCAL) if !var_name_follows(n) => {
                self.skip()?;
                true
            }
            T::Kw(K::SESSION)
                if !var_name_follows(n)
                    && !matches!(n, T::Kw(K::AUTHORIZATION | K::CHARACTERISTICS)) =>
            {
                self.skip()?;
                false
            }
            _ => false,
        };
        let mut s = self.set_rest()?;
        s.is_local = is_local;
        Ok(s)
    }

    /// set_rest / set_rest_more / generic_set
    fn set_rest(&mut self) -> Result<VariableSetStmt> {
        use VariableSetKind as V;
        let n = self.tok_n(1)?;
        let special = !var_name_follows(n);
        match self.tok()? {
            T::Kw(K::TRANSACTION) if special => {
                self.skip()?;
                if self.eat_kw(K::SNAPSHOT)? {
                    let (s, l) = self.sconst()?;
                    return Ok(set_stmt(
                        V::Multi,
                        "TRANSACTION SNAPSHOT",
                        vec![string_const(s, l)],
                        l,
                    ));
                }
                let args = self.transaction_mode_list(false)?;
                let mut s = set_stmt(V::Multi, "TRANSACTION", defelems(args), -1);
                s.jumble_args = true;
                return Ok(s);
            }
            T::Kw(K::SESSION) if n == T::Kw(K::CHARACTERISTICS) => {
                self.skip()?;
                self.skip()?;
                self.expect_kw(K::AS)?;
                self.expect_kw(K::TRANSACTION)?;
                let args = self.transaction_mode_list(false)?;
                let mut s = set_stmt(V::Multi, "SESSION CHARACTERISTICS", defelems(args), -1);
                s.jumble_args = true;
                return Ok(s);
            }
            T::Kw(K::SESSION) if n == T::Kw(K::AUTHORIZATION) => {
                self.skip()?;
                self.skip()?;
                if self.eat_kw(K::DEFAULT)? {
                    return Ok(set_stmt(
                        V::Default,
                        "session_authorization",
                        Vec::new(),
                        -1,
                    ));
                }
                let (s, l) = self.non_reserved_word_or_sconst()?;
                return Ok(set_stmt(
                    V::Value,
                    "session_authorization",
                    vec![string_const(s, l)],
                    l,
                ));
            }
            T::Kw(K::TIME) if n == T::Kw(K::ZONE) => {
                self.skip()?;
                self.skip()?;
                let mut s = set_stmt(V::Value, "timezone", Vec::new(), -1);
                s.jumble_args = true;
                match self.zone_value()? {
                    Some(v) => s.args = vec![v],
                    None => s.kind = V::Default,
                }
                return Ok(s);
            }
            T::Kw(K::CATALOG_P) if n == T::SConst => {
                self.skip()?;
                let l = self.loc()?;
                return Err(errors::error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "current database cannot be changed"
                )
                .position(self.pos(l)));
            }
            T::Kw(K::SCHEMA) if n == T::SConst => {
                self.skip()?;
                let (s, l) = self.sconst()?;
                return Ok(set_stmt(
                    V::Value,
                    "search_path",
                    vec![string_const(s, l)],
                    l,
                ));
            }
            T::Kw(K::NAMES) if special => {
                self.skip()?;
                let l = self.loc()?;
                return Ok(match self.tok()? {
                    T::SConst => {
                        let (s, l) = self.sconst()?;
                        set_stmt(V::Value, "client_encoding", vec![string_const(s, l)], l)
                    }
                    T::Kw(K::DEFAULT) => {
                        self.skip()?;
                        set_stmt(V::Default, "client_encoding", Vec::new(), l)
                    }
                    _ => set_stmt(V::Default, "client_encoding", Vec::new(), -1),
                });
            }
            T::Kw(K::ROLE) if special => {
                self.skip()?;
                let (s, l) = self.non_reserved_word_or_sconst()?;
                return Ok(set_stmt(V::Value, "role", vec![string_const(s, l)], l));
            }
            T::Kw(K::XML_P) if n == T::Kw(K::OPTION) => {
                self.skip()?;
                self.skip()?;
                let l = self.loc()?;
                let v = if self.eat_kw(K::DOCUMENT_P)? {
                    "DOCUMENT"
                } else {
                    self.expect_kw(K::CONTENT_P)?;
                    "CONTENT"
                };
                let mut s = set_stmt(V::Value, "xmloption", vec![string_const(v.into(), l)], -1);
                s.jumble_args = true;
                return Ok(s);
            }
            _ => {}
        }
        // generic_set | var_name FROM CURRENT_P
        let name = self.var_name()?;
        if self.eat_kw(K::FROM)? {
            self.expect_kw(K::CURRENT_P)?;
            return Ok(set_stmt(V::Current, &name, Vec::new(), -1));
        }
        if !self.eat_kw(K::TO)? {
            self.expect(T::Ch('='))?;
        }
        let l = self.loc()?;
        match self.tok()? {
            T::Kw(K::DEFAULT) => {
                self.skip()?;
                Ok(set_stmt(V::Default, &name, Vec::new(), -1))
            }
            T::Kw(K::NULL_P) => {
                self.skip()?;
                Ok(set_stmt(V::Value, &name, vec![a_const(None, l)], l))
            }
            _ => {
                let mut args = vec![self.var_value()?];
                while self.eat(T::Ch(','))? {
                    args.push(self.var_value()?);
                }
                Ok(set_stmt(V::Value, &name, args, l))
            }
        }
    }

    /// var_value: opt_boolean_or_string | NumericOnly
    fn var_value(&mut self) -> Result<Node> {
        let l = self.loc()?;
        match self.tok()? {
            T::Kw(K::TRUE_P | K::FALSE_P | K::ON) => {
                let s = name_text(self.next()?);
                Ok(string_const(s, l))
            }
            T::SConst => {
                let (s, l) = self.sconst()?;
                Ok(string_const(s, l))
            }
            t if is_non_reserved_word(t) => Ok(string_const(self.non_reserved_word()?, l)),
            _ => self.numeric_only(),
        }
    }

    /// NumericOnly: [+|-] FCONST | SignedIconst, as an A_Const at the first token.
    fn numeric_only(&mut self) -> Result<Node> {
        let l = self.loc()?;
        let neg = match self.tok()? {
            T::Ch('-') => {
                self.skip()?;
                true
            }
            T::Ch('+') => {
                self.skip()?;
                false
            }
            _ => false,
        };
        let v = match self.tok()? {
            T::IConst(i) => {
                self.skip()?;
                Value::Integer(if neg { i.wrapping_neg() } else { i })
            }
            T::FConst => {
                let mut s = sconst_text(self.next()?);
                if neg {
                    negate_float(&mut s);
                }
                Value::Float(s)
            }
            _ => return self.syntax_error(),
        };
        Ok(a_const(Some(v), l))
    }

    /// zone_value (None for DEFAULT / LOCAL).
    fn zone_value(&mut self) -> Result<Option<Node>> {
        let l = self.loc()?;
        Ok(Some(match self.tok()? {
            T::SConst => {
                let (s, l) = self.sconst()?;
                string_const(s, l)
            }
            T::Ident => string_const(name_text(self.next()?), l),
            T::Kw(K::DEFAULT | K::LOCAL) => {
                self.skip()?;
                return Ok(None);
            }
            T::Kw(K::INTERVAL) => {
                self.skip()?;
                let mut tn = super::expr::system_type("interval", l);
                if self.eat(T::Ch('('))? {
                    let (n, nloc) = self.iconst()?;
                    self.expect(T::Ch(')'))?;
                    tn.typmods = vec![int_const(0x7FFF, -1), int_const(n, nloc)];
                    let (s, sl) = self.sconst()?;
                    super::expr::type_cast(string_const(s, sl), tn, -1)
                } else {
                    let (s, sl) = self.sconst()?;
                    let iloc = self.loc()?;
                    tn.typmods = self.opt_interval()?;
                    if let Some(Node::AConst(AConst {
                        val: Some(Value::Integer(mask)),
                        ..
                    })) = tn.typmods.first()
                        && mask & !((1 << 10) | (1 << 11)) != 0
                    {
                        return Err(errors::error!(
                            sqlstate::SYNTAX_ERROR,
                            "time zone interval must be HOUR or HOUR TO MINUTE"
                        )
                        .position(self.pos(iloc)));
                    }
                    super::expr::type_cast(string_const(s, sl), tn, -1)
                }
            }
            _ => self.numeric_only()?,
        }))
    }

    /// VariableResetStmt: RESET reset_rest
    pub(crate) fn variable_reset_stmt(&mut self) -> Result<VariableSetStmt> {
        use VariableSetKind as V;
        self.expect_kw(K::RESET)?;
        let n = self.tok_n(1)?;
        let name = match self.tok()? {
            T::Kw(K::ALL) => {
                self.skip()?;
                return Ok(VariableSetStmt {
                    kind: V::ResetAll,
                    name: None,
                    args: Vec::new(),
                    jumble_args: false,
                    is_local: false,
                    location: -1,
                });
            }
            T::Kw(K::TIME) if n == T::Kw(K::ZONE) => self.two("timezone")?,
            T::Kw(K::TRANSACTION) if n == T::Kw(K::ISOLATION) => {
                self.skip()?;
                self.skip()?;
                self.expect_kw(K::LEVEL)?;
                "transaction_isolation".into()
            }
            T::Kw(K::SESSION) if n == T::Kw(K::AUTHORIZATION) => {
                self.two("session_authorization")?
            }
            _ => self.var_name()?,
        };
        Ok(set_stmt(V::Reset, &name, Vec::new(), -1))
    }

    /// Skip two tokens, return `name`.
    fn two(&mut self, name: &str) -> Result<String> {
        self.skip()?;
        self.skip()?;
        Ok(name.into())
    }

    /// VariableShowStmt
    pub(crate) fn variable_show_stmt(&mut self) -> Result<VariableShowStmt> {
        self.expect_kw(K::SHOW)?;
        let n = self.tok_n(1)?;
        let name = match self.tok()? {
            T::Kw(K::ALL) => {
                self.skip()?;
                "all".into()
            }
            T::Kw(K::TIME) if n == T::Kw(K::ZONE) => self.two("timezone")?,
            T::Kw(K::TRANSACTION) if n == T::Kw(K::ISOLATION) => {
                self.skip()?;
                self.skip()?;
                self.expect_kw(K::LEVEL)?;
                "transaction_isolation".into()
            }
            T::Kw(K::SESSION) if n == T::Kw(K::AUTHORIZATION) => {
                self.two("session_authorization")?
            }
            _ => self.var_name()?,
        };
        Ok(VariableShowStmt { name })
    }
}

fn defelems(v: Vec<DefElem>) -> Vec<Node> {
    v.into_iter().map(|d| Node::DefElem(Box::new(d))).collect()
}
