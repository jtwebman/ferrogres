//! Transaction statements,
//! SET / RESET / SHOW.

use super::expr::{a_const, int_const, negate_float, string_const};
use super::*;
use errors::sqlstate;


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

    /// set_rest
    pub(crate) fn set_rest(&mut self) -> Result<VariableSetStmt> {
        self.set_rest_impl(false)
    }

    /// set_rest_more (FunctionSetResetClause): no transaction modes.
    pub(crate) fn set_rest_more(&mut self) -> Result<VariableSetStmt> {
        self.set_rest_impl(true)
    }

    /// set_rest / set_rest_more / generic_set
    fn set_rest_impl(&mut self, more: bool) -> Result<VariableSetStmt> {
        use VariableSetKind as V;
        let n = self.tok_n(1)?;
        let special = !var_name_follows(n);
        match self.tok()? {
            T::Kw(K::TRANSACTION) if special => {
                self.skip()?;
                if more && !self.kw(K::SNAPSHOT)? {
                    return self.syntax_error();
                }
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
            T::Kw(K::SESSION) if n == T::Kw(K::CHARACTERISTICS) && !more => {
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
        self.generic_set_rest(name)
    }

    /// generic_set
    pub(crate) fn generic_set(&mut self) -> Result<VariableSetStmt> {
        let name = self.var_name()?;
        self.generic_set_rest(name)
    }

    /// generic_set after var_name.
    fn generic_set_rest(&mut self, name: String) -> Result<VariableSetStmt> {
        use VariableSetKind as V;
| var_name FROM CURRENT_P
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

    /// generic_reset: var_name | ALL
    pub(crate) fn generic_reset(&mut self) -> Result<VariableSetStmt> {
        if self.eat_kw(K::ALL)? {
            return Ok(VariableSetStmt {
                kind: VariableSetKind::ResetAll,
                name: None,
                args: Vec::new(),
                jumble_args: false,
                is_local: false,
                location: -1,
            });
        }
        let name = self.var_name()?;
        Ok(set_stmt(VariableSetKind::Reset, &name, Vec::new(), -1))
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
