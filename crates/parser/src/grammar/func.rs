//! CREATE FUNCTION / PROCEDURE (including SQL-standard bodies), ALTER
//! FUNCTION, CREATE AGGREGATE, CREATE CAST, CREATE TRANSFORM, CREATE
//! LANGUAGE, DO, CALL.

use super::common::{defelem, names_node, table_func_type_name};
use super::*;
use errors::sqlstate;

impl Parser<'_, '_> {
    /// CreateFunctionStmt, at FUNCTION or PROCEDURE.
    pub(crate) fn create_function_stmt(&mut self, replace: bool) -> Result<Stmt> {
        let is_procedure = self.next()?.kind == TokenKind::Keyword(K::PROCEDURE);
        let funcname = self.func_name_list()?;
        let mut parameters = self.func_args_with_defaults()?;
        let mut return_type = None;
        if !is_procedure && self.kw(K::RETURNS)? && self.tok_n(1)? != T::Kw(K::NULL_P) {
            self.skip()?;
            if self.kw(K::TABLE)? {
                let tloc = self.skip()?;
                self.expect(T::Ch('('))?;
                let mut cols = Vec::new();
                loop {
                    let location = self.loc()?;
                    let name = self.name_if_type_function_name()?;
                    let arg_type = self.func_type()?;
                    cols.push(FunctionParameter {
                        name: Some(name),
                        arg_type,
                        mode: FunctionParameterMode::Table,
                        defexpr: None,
                        location,
                    });
                    if !self.eat(T::Ch(','))? {
                        break;
                    }
                }
                self.expect(T::Ch(')'))?;
                // mergeTableFuncParameters
                for p in &parameters {
                    use FunctionParameterMode as M;
                    if !matches!(p.mode, M::Default | M::In | M::Variadic) {
                        return Err(errors::error!(
                            sqlstate::SYNTAX_ERROR,
                            "OUT and INOUT arguments aren't allowed in TABLE functions"
                        )
                        .position(self.pos(p.location)));
                    }
                }
                let mut rt = table_func_type_name(&cols);
                rt.location = tloc;
                parameters.extend(cols);
                return_type = Some(rt);
            } else {
                return_type = Some(self.func_type()?);
            }
        }
        let options = self.createfunc_opt_list()?;
        let sql_body = self.opt_routine_body()?;
        Ok(Stmt::CreateFunction(Box::new(CreateFunctionStmt {
            is_procedure,
            replace,
            funcname,
            parameters,
            return_type,
            options,
            sql_body,
        })))
    }

    /// param_name: type_function_name
    fn name_if_type_function_name(&mut self) -> Result<String> {
        if is_type_function_name(self.tok()?) {
            return Ok(name_text(self.next()?));
        }
        self.syntax_error()
    }

    /// func_args_with_defaults: '(' [func_arg_with_default (',' ...)*] ')'
    fn func_args_with_defaults(&mut self) -> Result<Vec<FunctionParameter>> {
        self.expect(T::Ch('('))?;
        let mut v = Vec::new();
        if self.eat(T::Ch(')'))? {
            return Ok(v);
        }
        loop {
            let mut a = self.func_arg()?;
            if self.eat_kw(K::DEFAULT)? || self.eat(T::Ch('='))? {
                a.defexpr = Some(self.a_expr()?);
            }
            v.push(a);
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// opt_createfunc_opt_list
    fn createfunc_opt_list(&mut self) -> Result<Vec<DefElem>> {
        let mut v = Vec::new();
        loop {
            let loc = self.loc()?;
            let d = match self.tok()? {
                T::Kw(K::AS) => {
                    self.skip()?;
                    let mut l = vec![Node::String(self.sconst()?.0)];
                    if self.eat(T::Ch(','))? {
                        l.push(Node::String(self.sconst()?.0));
                    }
                    defelem("as", Some(Node::List(l)), loc)
                }
                T::Kw(K::LANGUAGE) => {
                    self.skip()?;
                    let s = self.non_reserved_word_or_sconst()?.0;
                    defelem("language", Some(Node::String(s)), loc)
                }
                T::Kw(K::TRANSFORM) => {
                    self.skip()?;
                    let mut l = Vec::new();
                    loop {
                        self.expect_kw(K::FOR)?;
                        self.expect_kw(K::TYPE_P)?;
                        l.push(Node::TypeName(Box::new(self.typename()?)));
                        if !self.eat(T::Ch(','))? {
                            break;
                        }
                    }
                    defelem("transform", Some(Node::List(l)), loc)
                }
                T::Kw(K::WINDOW) => {
                    self.skip()?;
                    defelem("window", Some(Node::Boolean(true)), loc)
                }
                _ => match self.common_func_opt_item()? {
                    Some(d) => d,
                    None => return Ok(v),
                },
            };
            v.push(d);
        }
    }

    /// common_func_opt_item, or None.
    pub(crate) fn common_func_opt_item(&mut self) -> Result<Option<DefElem>> {
        let loc = self.loc()?;
        let d = |name: &str, arg: Node| Ok(Some(defelem(name, Some(arg), loc)));
        let n = self.tok_n(1)?;
        match self.tok()? {
            T::Kw(K::CALLED) => {
                self.skip()?;
                self.expect_kw(K::ON)?;
                self.expect_kw(K::NULL_P)?;
                self.expect_kw(K::INPUT_P)?;
                d("strict", Node::Boolean(false))
            }
            T::Kw(K::RETURNS) => {
                self.skip()?;
                self.expect_kw(K::NULL_P)?;
                self.expect_kw(K::ON)?;
                self.expect_kw(K::NULL_P)?;
                self.expect_kw(K::INPUT_P)?;
                d("strict", Node::Boolean(true))
            }
            T::Kw(K::STRICT_P) => {
                self.skip()?;
                d("strict", Node::Boolean(true))
            }
            T::Kw(k @ (K::IMMUTABLE | K::STABLE | K::VOLATILE)) => {
                self.skip()?;
                d("volatility", Node::String(k.text().into()))
            }
            T::Kw(K::EXTERNAL | K::SECURITY) => {
                if self.eat_kw(K::EXTERNAL)? {
                    self.expect_kw(K::SECURITY)?;
                } else {
                    self.skip()?;
                }
                if self.eat_kw(K::DEFINER)? {
                    return d("security", Node::Boolean(true));
                }
                self.expect_kw(K::INVOKER)?;
                d("security", Node::Boolean(false))
            }
            T::Kw(K::LEAKPROOF) => {
                self.skip()?;
                d("leakproof", Node::Boolean(true))
            }
            T::Kw(K::NOT) if n == T::Kw(K::LEAKPROOF) => {
                self.skip()?;
                self.skip()?;
                d("leakproof", Node::Boolean(false))
            }
            T::Kw(K::COST) => {
                self.skip()?;
                let v = self.numeric_only_value()?;
                d("cost", v)
            }
            T::Kw(K::ROWS) => {
                self.skip()?;
                let v = self.numeric_only_value()?;
                d("rows", v)
            }
            T::Kw(K::SUPPORT) => {
                self.skip()?;
                let v = names_node(self.any_name()?);
                d("support", v)
            }
            T::Kw(K::SET | K::RESET) => {
                let s = self.set_reset_clause(true)?;
                d("set", Node::Stmt(Box::new(Stmt::VariableSet(s))))
            }
            T::Kw(K::PARALLEL) => {
                self.skip()?;
                let s = self.col_id()?;
                d("parallel", Node::String(s))
            }
            _ => Ok(None),
        }
    }

    /// opt_routine_body: ReturnStmt | BEGIN_P ATOMIC routine_body_stmt_list END_P | empty
    fn opt_routine_body(&mut self) -> Result<Option<Node>> {
        if self.kw(K::RETURN)? {
            return Ok(Some(Node::Stmt(Box::new(self.return_stmt()?))));
        }
        if !self.kw2(K::BEGIN_P, K::ATOMIC)? {
            return Ok(None);
        }
        self.skip()?;
        self.skip()?;
        let mut stmts = Vec::new();
        loop {
            match self.tok()? {
                T::Kw(K::END_P) => {
                    self.skip()?;
                    return Ok(Some(Node::List(vec![Node::List(stmts)])));
                }
                T::Ch(';') => {}
                T::Kw(K::RETURN) => stmts.push(Node::Stmt(Box::new(self.return_stmt()?))),
                // stmt, without TransactionStmtLegacy (BEGIN, END).
                T::Kw(K::BEGIN_P) => return self.syntax_error(),
                _ => stmts.push(Node::Stmt(Box::new(self.stmt()?))),
            }
            self.expect(T::Ch(';'))?;
        }
    }

    /// ReturnStmt: RETURN a_expr
    fn return_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::RETURN)?;
        Ok(Stmt::Return(Box::new(ReturnStmt {
            returnval: self.a_expr()?,
        })))
    }

    /// AlterFunctionStmt, at FUNCTION / PROCEDURE / ROUTINE (after ALTER).
    pub(crate) fn alter_function_stmt(&mut self, objtype: ObjectType) -> Result<Stmt> {
        let func = self.function_with_argtypes()?;
        let mut actions = Vec::new();
        while let Some(d) = self.common_func_opt_item()? {
            actions.push(d);
        }
        if actions.is_empty() {
            return self.syntax_error();
        }
        self.eat_kw(K::RESTRICT)?;
        Ok(Stmt::AlterFunction(Box::new(AlterFunctionStmt {
            objtype,
            func,
            actions,
        })))
    }

    /// DefineStmt for CREATE [OR REPLACE] AGGREGATE, at AGGREGATE.
    pub(crate) fn create_aggregate_stmt(&mut self, replace: bool) -> Result<Stmt> {
        self.expect_kw(K::AGGREGATE)?;
        let defnames = self.func_name_list()?;
        // aggr_args definition | old_aggr_definition: '(' IDENT '=' ...
        let old = self.tok()? == T::Ch('(')
            && self.tok_n(1)? == T::Ident
            && self.tok_n(2)? == T::Ch('=');
        if old {
            self.skip()?;
            let mut definition = Vec::new();
            loop {
                let loc = self.loc()?;
                if self.tok()? != T::Ident {
                    return self.syntax_error();
                }
                let name = name_text(self.next()?);
                self.expect(T::Ch('='))?;
                let arg = self.def_arg()?;
                definition.push(defelem(&name, Some(arg), loc));
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
            self.expect(T::Ch(')'))?;
            return Ok(Stmt::Define(Box::new(DefineStmt {
                kind: ObjectType::Aggregate,
                oldstyle: true,
                defnames,
                args: None,
                definition,
                if_not_exists: false,
                replace,
            })));
        }
        let args = self.aggr_args()?;
        let definition = self.definition()?;
        Ok(Stmt::Define(Box::new(DefineStmt {
            kind: ObjectType::Aggregate,
            oldstyle: false,
            defnames,
            args: Some(args),
            definition,
            if_not_exists: false,
            replace,
        })))
    }

    /// CreateCastStmt, at CAST.
    pub(crate) fn create_cast_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::CAST)?;
        self.expect(T::Ch('('))?;
        let sourcetype = self.typename()?;
        self.expect_kw(K::AS)?;
        let targettype = self.typename()?;
        self.expect(T::Ch(')'))?;
        let (func, inout) = match self.tok()? {
            T::Kw(K::WITH) => {
                self.skip()?;
                if self.eat_kw(K::INOUT)? {
                    (None, true)
                } else {
                    self.expect_kw(K::FUNCTION)?;
                    (Some(self.function_with_argtypes()?), false)
                }
            }
            T::Kw(K::WITHOUT) | T::WithoutLa => {
                self.skip()?;
                self.expect_kw(K::FUNCTION)?;
                (None, false)
            }
            _ => return self.syntax_error(),
        };
        let context = if self.eat_kw(K::AS)? {
            if self.eat_kw(K::IMPLICIT_P)? {
                CoercionContext::Implicit
            } else {
                self.expect_kw(K::ASSIGNMENT)?;
                CoercionContext::Assignment
            }
        } else {
            CoercionContext::Explicit
        };
        Ok(Stmt::CreateCast(Box::new(CreateCastStmt {
            sourcetype,
            targettype,
            func,
            context,
            inout,
        })))
    }

    /// CreateTransformStmt, at TRANSFORM.
    pub(crate) fn create_transform_stmt(&mut self, replace: bool) -> Result<Stmt> {
        self.expect_kw(K::TRANSFORM)?;
        self.expect_kw(K::FOR)?;
        let type_name = self.typename()?;
        self.expect_kw(K::LANGUAGE)?;
        let lang = self.name()?;
        self.expect(T::Ch('('))?;
        let mut from = None;
        let mut to = None;
        for i in 0..2 {
            let is_from = match self.tok()? {
                T::Kw(K::FROM) if from.is_none() => true,
                T::Kw(K::TO) if to.is_none() => false,
                _ => return self.syntax_error(),
            };
            self.skip()?;
            self.expect_kw(K::SQL_P)?;
            self.expect_kw(K::WITH)?;
            self.expect_kw(K::FUNCTION)?;
            let f = Some(self.function_with_argtypes()?);
            if is_from {
                from = f;
            } else {
                to = f;
            }
            if i == 1 || !self.eat(T::Ch(','))? {
                break;
            }
        }
        self.expect(T::Ch(')'))?;
        Ok(Stmt::CreateTransform(Box::new(CreateTransformStmt {
            replace,
            type_name,
            lang,
            fromsql: from,
            tosql: to,
        })))
    }

    /// CreatePLangStmt, at TRUSTED / PROCEDURAL / LANGUAGE.
    pub(crate) fn create_plang_stmt(&mut self, replace: bool) -> Result<Stmt> {
        let pltrusted = self.eat_kw(K::TRUSTED)?;
        self.eat_kw(K::PROCEDURAL)?;
        self.expect_kw(K::LANGUAGE)?;
        let plname = self.name()?;
        if !self.eat_kw(K::HANDLER)? {
            return Ok(Stmt::CreateExtension(Box::new(CreateExtensionStmt {
                extname: plname,
                if_not_exists: replace,
                options: Vec::new(),
            })));
        }
        let plhandler = self.handler_name()?;
        let plinline = if self.eat_kw(K::INLINE_P)? {
            self.handler_name()?
        } else {
            Vec::new()
        };
        let plvalidator = match self.tok()? {
            T::Kw(K::VALIDATOR) => {
                self.skip()?;
                self.handler_name()?
            }
            T::Kw(K::NO) => {
                self.skip()?;
                self.expect_kw(K::VALIDATOR)?;
                Vec::new()
            }
            _ => Vec::new(),
        };
        Ok(Stmt::CreatePLang(Box::new(CreatePLangStmt {
            replace,
            plname,
            plhandler,
            plinline,
            plvalidator,
            pltrusted,
        })))
    }

    /// DoStmt
    pub(crate) fn do_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::DO)?;
        let mut args = Vec::new();
        loop {
            let loc = self.loc()?;
            match self.tok()? {
                T::SConst => {
                    let s = self.sconst()?.0;
                    args.push(defelem("as", Some(Node::String(s)), loc));
                }
                T::Kw(K::LANGUAGE) => {
                    self.skip()?;
                    let s = self.non_reserved_word_or_sconst()?.0;
                    args.push(defelem("language", Some(Node::String(s)), loc));
                }
                _ if args.is_empty() => return self.syntax_error(),
                _ => break,
            }
        }
        Ok(Stmt::Do(Box::new(DoStmt { args })))
    }

    /// CallStmt: CALL func_application
    pub(crate) fn call_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::CALL)?;
        let loc = self.loc()?;
        let name = self.func_name_list()?;
        let (funccall, _, _) = self.func_application(name, loc)?;
        Ok(Stmt::Call(Box::new(CallStmt { funccall })))
    }
}
