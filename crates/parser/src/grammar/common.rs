//! Small rules shared by many statements: option lists (`definition`,
//! `reloptions`, utility options, generic options), role specs, function
//! signatures, name lists.

use super::expr::{negate_float, system_type};
use super::*;
use errors::sqlstate;

/// makeDefElem
pub(crate) fn defelem(defname: &str, arg: Option<Node>, location: Loc) -> DefElem {
    DefElem {
        defnamespace: None,
        defname: defname.to_owned(),
        arg,
        defaction: DefElemAction::Unspec,
        location,
    }
}

pub(crate) fn str_node(s: &str) -> Node {
    Node::String(s.to_owned())
}

/// A qualified name as a `List` of `String` nodes.
pub(crate) fn names_node(v: Vec<String>) -> Node {
    Node::List(v.into_iter().map(Node::String).collect())
}

pub(crate) fn defelems_node(v: Vec<DefElem>) -> Node {
    Node::List(v.into_iter().map(|d| Node::DefElem(Box::new(d))).collect())
}

pub(crate) fn roles_node(v: Vec<RoleSpec>) -> Node {
    Node::List(v.into_iter().map(Node::RoleSpec).collect())
}

/// makeRangeVar
pub(crate) fn range_var(relname: String, location: Loc) -> RangeVar {
    RangeVar {
        catalogname: None,
        schemaname: None,
        relname,
        inh: true,
        relpersistence: RELPERSISTENCE_PERMANENT,
        alias: None,
        location,
    }
}

/// Token kinds that can start a `func_type` (Typename or `%TYPE` reference).
pub(crate) fn starts_typename(t: T) -> bool {
    is_type_function_name(t)
        || matches!(
            t,
            T::Kw(
                K::SETOF
                    | K::INT_P
                    | K::INTEGER
                    | K::SMALLINT
                    | K::BIGINT
                    | K::REAL
                    | K::FLOAT_P
                    | K::DOUBLE_P
                    | K::DECIMAL_P
                    | K::DEC
                    | K::NUMERIC
                    | K::BOOLEAN_P
                    | K::BIT
                    | K::CHARACTER
                    | K::CHAR_P
                    | K::VARCHAR
                    | K::NATIONAL
                    | K::NCHAR
                    | K::TIMESTAMP
                    | K::TIME
                    | K::INTERVAL
                    | K::JSON
            )
        )
}

impl Parser<'_, '_> {
    pub(crate) fn kw(&mut self, k: K) -> Result<bool> {
        Ok(self.tok()? == T::Kw(k))
    }

    /// Is the current token `a` and the next `b`?
    pub(crate) fn kw2(&mut self, a: K, b: K) -> Result<bool> {
        Ok(self.tok()? == T::Kw(a) && self.tok_n(1)? == T::Kw(b))
    }

    /// `a b` where `a` can only start `a b`: consumes `a` and expects `b`.
    pub(crate) fn kw_then(&mut self, a: K, b: K) -> Result<bool> {
        if self.eat_kw(a)? {
            self.expect_kw(b)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// `IF_P EXISTS`
    pub(crate) fn opt_if_exists(&mut self) -> Result<bool> {
        if self.kw2(K::IF_P, K::EXISTS)? {
            self.skip()?;
            self.skip()?;
            return Ok(true);
        }
        Ok(false)
    }

    /// `IF_P NOT EXISTS`
    pub(crate) fn opt_if_not_exists(&mut self) -> Result<bool> {
        if self.kw2(K::IF_P, K::NOT)? {
            self.skip()?;
            self.skip()?;
            self.expect_kw(K::EXISTS)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// opt_drop_behavior
    pub(crate) fn opt_drop_behavior(&mut self) -> Result<DropBehavior> {
        if self.eat_kw(K::CASCADE)? {
            return Ok(DropBehavior::Cascade);
        }
        self.eat_kw(K::RESTRICT)?;
        Ok(DropBehavior::Restrict)
    }

    /// name: ColId
    pub(crate) fn name(&mut self) -> Result<String> {
        self.col_id()
    }

    /// opt_with: WITH | WITH_LA | empty
    pub(crate) fn opt_with(&mut self) -> Result<()> {
        if !self.eat_kw(K::WITH)? {
            self.eat(T::WithLa)?;
        }
        Ok(())
    }

    /// opt_equal: '=' | empty
    pub(crate) fn opt_equal(&mut self) -> Result<()> {
        self.eat(T::Ch('='))?;
        Ok(())
    }

    /// opt_as: AS | empty
    pub(crate) fn opt_as(&mut self) -> Result<()> {
        self.eat_kw(K::AS)?;
        Ok(())
    }

    /// attrs after a first name: ('.' attr_name)*
    pub(crate) fn attrs(&mut self, first: String) -> Result<Vec<String>> {
        let mut v = vec![first];
        while self.eat(T::Ch('.'))? {
            v.push(self.col_label()?);
        }
        Ok(v)
    }

    /// any_name_list
    pub(crate) fn any_name_list(&mut self) -> Result<Vec<Vec<String>>> {
        let mut v = vec![self.any_name()?];
        while self.eat(T::Ch(','))? {
            v.push(self.any_name()?);
        }
        Ok(v)
    }

    /// qualified_name_list
    pub(crate) fn qualified_name_list(&mut self) -> Result<Vec<RangeVar>> {
        let mut v = vec![self.qualified_name()?];
        while self.eat(T::Ch(','))? {
            v.push(self.qualified_name()?);
        }
        Ok(v)
    }

    /// relation_expr_list
    pub(crate) fn relation_expr_list(&mut self) -> Result<Vec<RangeVar>> {
        let mut v = vec![self.relation_expr()?];
        while self.eat(T::Ch(','))? {
            v.push(self.relation_expr()?);
        }
        Ok(v)
    }

    /// opt_column_list: '(' columnList ')' | empty
    pub(crate) fn opt_column_list(&mut self) -> Result<Vec<String>> {
        if self.tok()? == T::Ch('(') {
            self.column_list()
        } else {
            Ok(Vec::new())
        }
    }

    /// opt_name_list: '(' name_list ')' | empty
    pub(crate) fn opt_name_list(&mut self) -> Result<Vec<String>> {
        self.opt_column_list()
    }

    /// '(' columnList ')'
    pub(crate) fn column_list(&mut self) -> Result<Vec<String>> {
        self.expect(T::Ch('('))?;
        let v = self.name_list()?;
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// type_name_list: Typename (',' Typename)*
    pub(crate) fn type_name_list(&mut self) -> Result<Vec<TypeName>> {
        let mut v = vec![self.typename()?];
        while self.eat(T::Ch(','))? {
            v.push(self.typename()?);
        }
        Ok(v)
    }

    /// SignedIconst
    pub(crate) fn signed_iconst(&mut self) -> Result<i32> {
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
        let (i, _) = self.iconst()?;
        Ok(if neg { i.wrapping_neg() } else { i })
    }

    /// NumericOnly as a value node (makeInteger / makeFloat).
    pub(crate) fn numeric_only_value(&mut self) -> Result<Node> {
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
        match self.tok()? {
            T::IConst(i) => {
                self.skip()?;
                Ok(Node::Integer(if neg { i.wrapping_neg() } else { i }))
            }
            T::FConst => {
                let mut s = sconst_text(self.next()?);
                if neg {
                    negate_float(&mut s);
                }
                Ok(Node::Float(s))
            }
            _ => self.syntax_error(),
        }
    }

    /// Can the current token start NumericOnly?
    pub(crate) fn starts_numeric(&mut self) -> Result<bool> {
        Ok(match self.tok()? {
            T::IConst(_) | T::FConst => true,
            T::Ch('+' | '-') => matches!(self.tok_n(1)?, T::IConst(_) | T::FConst),
            _ => false,
        })
    }

    /// Can NumericOnly start here (a sign counts, as bison shifts it)?
    pub(crate) fn starts_numeric_loose(&mut self) -> Result<bool> {
        Ok(matches!(
            self.tok()?,
            T::IConst(_) | T::FConst | T::Ch('+' | '-')
        ))
    }

    /// opt_boolean_or_string: TRUE | FALSE | ON | NonReservedWord_or_Sconst
    pub(crate) fn opt_boolean_or_string(&mut self) -> Result<String> {
        match self.tok()? {
            T::Kw(K::TRUE_P | K::FALSE_P | K::ON) => Ok(name_text(self.next()?)),
            _ => Ok(self.non_reserved_word_or_sconst()?.0),
        }
    }

    pub(crate) fn starts_boolean_or_string(&mut self) -> Result<bool> {
        let t = self.tok()?;
        Ok(
            matches!(t, T::Kw(K::TRUE_P | K::FALSE_P | K::ON) | T::SConst)
                || is_non_reserved_word(t),
        )
    }

    // ---- roles ----

    /// RoleSpec
    pub(crate) fn role_spec(&mut self) -> Result<RoleSpec> {
        let location = self.loc()?;
        let spec = |roletype| RoleSpec {
            roletype,
            rolename: None,
            location,
        };
        match self.tok()? {
            T::Kw(K::CURRENT_ROLE) => {
                self.skip()?;
                Ok(spec(RoleSpecType::CurrentRole))
            }
            T::Kw(K::CURRENT_USER) => {
                self.skip()?;
                Ok(spec(RoleSpecType::CurrentUser))
            }
            T::Kw(K::SESSION_USER) => {
                self.skip()?;
                Ok(spec(RoleSpecType::SessionUser))
            }
            _ => {
                let name = self.non_reserved_word()?;
                match name.as_str() {
                    "public" => Ok(spec(RoleSpecType::Public)),
                    "none" => Err(errors::error!(
                        sqlstate::RESERVED_NAME,
                        "role name \"%s\" is reserved",
                        "none"
                    )
                    .position(self.pos(location))),
                    _ => Ok(RoleSpec {
                        roletype: RoleSpecType::CString,
                        rolename: Some(name),
                        location,
                    }),
                }
            }
        }
    }

    /// RoleId: a RoleSpec that must be a plain name.
    pub(crate) fn role_id(&mut self) -> Result<String> {
        let r = self.role_spec()?;
        self.role_spec_to_id(r)
    }

    /// RoleId's checks on a parsed RoleSpec.
    pub(crate) fn role_spec_to_id(&self, r: RoleSpec) -> Result<String> {
        let what = match r.roletype {
            RoleSpecType::CString => return Ok(r.rolename.unwrap_or_default()),
            RoleSpecType::Public => {
                return Err(errors::error!(
                    sqlstate::RESERVED_NAME,
                    "role name \"%s\" is reserved",
                    "public"
                )
                .position(self.pos(r.location)));
            }
            RoleSpecType::SessionUser => "SESSION_USER",
            RoleSpecType::CurrentUser => "CURRENT_USER",
            RoleSpecType::CurrentRole => "CURRENT_ROLE",
        };
        Err(errors::error!(
            sqlstate::RESERVED_NAME,
            "%s cannot be used as a role name here",
            what
        )
        .position(self.pos(r.location)))
    }

    /// role_list
    pub(crate) fn role_list(&mut self) -> Result<Vec<RoleSpec>> {
        let mut v = vec![self.role_spec()?];
        while self.eat(T::Ch(','))? {
            v.push(self.role_spec()?);
        }
        Ok(v)
    }

    // ---- option lists ----

    /// definition: '(' def_list ')'
    pub(crate) fn definition(&mut self) -> Result<Vec<DefElem>> {
        self.expect(T::Ch('('))?;
        let mut v = vec![self.def_elem()?];
        while self.eat(T::Ch(','))? {
            v.push(self.def_elem()?);
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// opt_definition: WITH definition | empty
    pub(crate) fn opt_definition(&mut self) -> Result<Vec<DefElem>> {
        if self.tok()? == T::Kw(K::WITH) {
            self.skip()?;
            return self.definition();
        }
        Ok(Vec::new())
    }

    /// def_elem: ColLabel ['=' def_arg]
    fn def_elem(&mut self) -> Result<DefElem> {
        let loc = self.loc()?;
        let name = self.col_label()?;
        let arg = if self.eat(T::Ch('='))? {
            Some(self.def_arg()?)
        } else {
            None
        };
        Ok(defelem(&name, arg, loc))
    }

    /// def_arg: func_type | reserved_keyword | qual_all_Op | NumericOnly | Sconst | NONE
    pub(crate) fn def_arg(&mut self) -> Result<Node> {
        let t = self.tok()?;
        if t == T::SConst {
            return Ok(Node::String(self.sconst()?.0));
        }
        if t == T::Kw(K::NONE) {
            self.skip()?;
            return Ok(str_node("none"));
        }
        if self.starts_numeric()? {
            return self.numeric_only_value();
        }
        if let T::Kw(k) = t
            && k.category() == KeywordCategory::Reserved
            && !(k == K::OPERATOR && self.tok_n(1)? == T::Ch('('))
        {
            self.skip()?;
            return Ok(str_node(k.text()));
        }
        // OPERATOR '(' any_operator ')' (qual_all_Op), not a type named operator
        if starts_typename(t) && !(t == T::Kw(K::OPERATOR) && self.tok_n(1)? == T::Ch('(')) {
            return Ok(Node::TypeName(Box::new(self.func_type()?)));
        }
        Ok(names_node(self.qual_op()?))
    }

    /// reloptions: '(' reloption_list ')'
    pub(crate) fn reloptions(&mut self) -> Result<Vec<DefElem>> {
        self.expect(T::Ch('('))?;
        let mut v = vec![self.reloption_elem()?];
        while self.eat(T::Ch(','))? {
            v.push(self.reloption_elem()?);
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// opt_reloptions: WITH reloptions | empty
    pub(crate) fn opt_reloptions(&mut self) -> Result<Vec<DefElem>> {
        if self.tok()? == T::Kw(K::WITH) {
            self.skip()?;
            return self.reloptions();
        }
        Ok(Vec::new())
    }

    /// reloption_elem: ColLabel ['.' ColLabel] ['=' def_arg]
    fn reloption_elem(&mut self) -> Result<DefElem> {
        let loc = self.loc()?;
        let mut name = self.col_label()?;
        let mut namespace = None;
        if self.eat(T::Ch('.'))? {
            namespace = Some(name);
            name = self.col_label()?;
        }
        let arg = if self.eat(T::Ch('='))? {
            Some(self.def_arg()?)
        } else {
            None
        };
        let mut d = defelem(&name, arg, loc);
        d.defnamespace = namespace;
        Ok(d)
    }

    /// utility_option_list in parentheses (after the '(').
    pub(crate) fn utility_option_list(&mut self) -> Result<Vec<DefElem>> {
        self.expect(T::Ch('('))?;
        let mut v = vec![self.utility_option_elem()?];
        while self.eat(T::Ch(','))? {
            v.push(self.utility_option_elem()?);
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// utility_option_elem: utility_option_name utility_option_arg
    fn utility_option_elem(&mut self) -> Result<DefElem> {
        let loc = self.loc()?;
        let name = match self.tok()? {
            T::Kw(K::ANALYZE | K::ANALYSE) => {
                self.skip()?;
                "analyze".to_owned()
            }
            T::FormatLa => {
                self.skip()?;
                "format".to_owned()
            }
            _ => self.non_reserved_word()?,
        };
        let arg = if self.starts_boolean_or_string()? {
            Some(Node::String(self.opt_boolean_or_string()?))
        } else if self.starts_numeric_loose()? {
            Some(self.numeric_only_value()?)
        } else {
            None
        };
        Ok(defelem(&name, arg, loc))
    }

    /// create_generic_options: OPTIONS '(' generic_option_list ')' | empty
    pub(crate) fn create_generic_options(&mut self) -> Result<Vec<DefElem>> {
        if self.kw(K::OPTIONS)? {
            return self.generic_options(false);
        }
        Ok(Vec::new())
    }

    /// OPTIONS '(' generic_option_list ')' (alter_generic_options if `alter`).
    pub(crate) fn generic_options(&mut self, alter: bool) -> Result<Vec<DefElem>> {
        self.expect_kw(K::OPTIONS)?;
        self.expect(T::Ch('('))?;
        let mut v = Vec::new();
        loop {
            let action = match self.tok()? {
                T::Kw(K::SET) if alter && self.tok_n(1)? != T::SConst => DefElemAction::Set,
                T::Kw(K::ADD_P) if alter && self.tok_n(1)? != T::SConst => DefElemAction::Add,
                T::Kw(K::DROP) if alter && self.tok_n(1)? != T::SConst => DefElemAction::Drop,
                _ => DefElemAction::Unspec,
            };
            if action != DefElemAction::Unspec {
                self.skip()?;
            }
            let loc = self.loc()?;
            let name = self.col_label()?;
            let arg = if action == DefElemAction::Drop {
                None
            } else {
                Some(Node::String(self.sconst()?.0))
            };
            let mut d = defelem(&name, arg, loc);
            d.defaction = action;
            v.push(d);
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    // ---- functions ----

    /// func_name: type_function_name | ColId indirection
    pub(crate) fn func_name_list(&mut self) -> Result<Vec<String>> {
        let t = self.tok()?;
        if !is_col_id(t) && !is_type_function_name(t) {
            return self.syntax_error();
        }
        let tok = self.next()?;
        let name = name_text(tok);
        if is_col_id(t) && matches!(self.tok()?, T::Ch('.' | '[')) {
            let ind = self.indirection()?;
            return self.func_name(name, ind);
        }
        if !is_type_function_name(t) {
            return self.syntax_error();
        }
        Ok(vec![name])
    }

    /// func_type: Typename | [SETOF] type_function_name attrs '%' TYPE_P
    pub(crate) fn func_type(&mut self) -> Result<TypeName> {
        let setof = self.tok()? == T::Kw(K::SETOF);
        let off = usize::from(setof);
        let t = self.tok_n(off)?;
        if is_type_function_name(t) {
            // Look past `name(.attr)*` for '%'.
            let mut i = off + 1;
            while self.tok_n(i)? == T::Ch('.') && is_col_label(self.tok_n(i + 1)?) {
                i += 2;
            }
            // attrs needs at least one `.attr`
            if i > off + 1 && self.tok_n(i)? == T::Ch('%') {
                if setof {
                    self.skip()?;
                }
                let location = self.loc()?;
                let first = name_text(self.next()?);
                let names = self.attrs(first)?;
                self.expect(T::Ch('%'))?;
                self.expect_kw(K::TYPE_P)?;
                return Ok(TypeName {
                    names,
                    setof,
                    pct_type: true,
                    location,
                    ..TypeName::default()
                });
            }
        }
        self.typename()
    }

    /// arg_class, if the current token starts one.
    fn arg_class(&mut self) -> Result<Option<FunctionParameterMode>> {
        use FunctionParameterMode as M;
        Ok(Some(match self.tok()? {
            T::Kw(K::IN_P) => {
                self.skip()?;
                if self.eat_kw(K::OUT_P)? {
                    M::InOut
                } else {
                    M::In
                }
            }
            T::Kw(K::OUT_P) => {
                self.skip()?;
                M::Out
            }
            T::Kw(K::INOUT) => {
                self.skip()?;
                M::InOut
            }
            T::Kw(K::VARIADIC) => {
                self.skip()?;
                M::Variadic
            }
            _ => return Ok(None),
        }))
    }

    /// func_arg: [arg_class] [param_name] func_type | param_name arg_class func_type
    pub(crate) fn func_arg(&mut self) -> Result<FunctionParameter> {
        let location = self.loc()?;
        let mut mode = self.arg_class()?;
        let t = self.tok()?;
        let n = self.tok_n(1)?;
        let mut name = None;
        if is_type_function_name(t)
            && (starts_typename(n)
                || (mode.is_none()
                    && matches!(n, T::Kw(K::IN_P | K::OUT_P | K::INOUT | K::VARIADIC))))
        {
            name = Some(name_text(self.next()?));
            if mode.is_none() {
                mode = self.arg_class()?;
            }
        }
        let arg_type = self.func_type()?;
        Ok(FunctionParameter {
            name,
            arg_type,
            mode: mode.unwrap_or(FunctionParameterMode::Default),
            defexpr: None,
            location,
        })
    }

    /// func_args: '(' [func_args_list] ')'
    pub(crate) fn func_args(&mut self) -> Result<Vec<FunctionParameter>> {
        self.expect(T::Ch('('))?;
        let mut v = Vec::new();
        if !self.eat(T::Ch(')'))? {
            loop {
                v.push(self.func_arg()?);
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
            self.expect(T::Ch(')'))?;
        }
        Ok(v)
    }

    /// function_with_argtypes: func_name func_args | type_func_name_keyword | ColId [indirection]
    pub(crate) fn function_with_argtypes(&mut self) -> Result<ObjectWithArgs> {
        let t = self.tok()?;
        if (is_col_id(t) || is_type_function_name(t))
            && !matches!(self.tok_n(1)?, T::Ch('(' | '.' | '['))
        {
            // type_func_name_keyword | ColId
            return Ok(ObjectWithArgs {
                objname: vec![name_text(self.next()?)],
                args_unspecified: true,
                ..ObjectWithArgs::default()
            });
        }
        let objname = self.func_name_list()?;
        if self.tok()? == T::Ch('(') {
            let args = self.func_args()?;
            return Ok(ObjectWithArgs {
                objname,
                objargs: extract_arg_types(&args),
                objfuncargs: args,
                args_unspecified: false,
            });
        }
        Ok(ObjectWithArgs {
            objname,
            args_unspecified: true,
            ..ObjectWithArgs::default()
        })
    }

    /// function_with_argtypes_list
    pub(crate) fn function_with_argtypes_list(&mut self) -> Result<Vec<ObjectWithArgs>> {
        let mut v = vec![self.function_with_argtypes()?];
        while self.eat(T::Ch(','))? {
            v.push(self.function_with_argtypes()?);
        }
        Ok(v)
    }

    /// aggr_args: '(' '*' ')' | '(' aggr_args_list ')' | '(' ORDER BY aggr_args_list ')'
    /// | '(' aggr_args_list ORDER BY aggr_args_list ')'. Returns (args, ndirectargs).
    pub(crate) fn aggr_args(&mut self) -> Result<(Vec<FunctionParameter>, i32)> {
        self.expect(T::Ch('('))?;
        if self.eat(T::Ch('*'))? {
            self.expect(T::Ch(')'))?;
            return Ok((Vec::new(), -1));
        }
        if self.kw(K::ORDER)? {
            self.skip()?;
            self.expect_kw(K::BY)?;
            let v = self.aggr_args_list()?;
            self.expect(T::Ch(')'))?;
            return Ok((v, 0));
        }
        let direct = self.aggr_args_list()?;
        if self.eat_kw(K::ORDER)? {
            self.expect_kw(K::BY)?;
            let ordered = self.aggr_args_list()?;
            self.expect(T::Ch(')'))?;
            return self.make_ordered_set_args(direct, ordered);
        }
        self.expect(T::Ch(')'))?;
        Ok((direct, -1))
    }

    fn aggr_args_list(&mut self) -> Result<Vec<FunctionParameter>> {
        let mut v = Vec::new();
        loop {
            let a = self.func_arg()?;
            use FunctionParameterMode as M;
            if !matches!(a.mode, M::Default | M::In | M::Variadic) {
                return Err(errors::error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "aggregates cannot have output arguments"
                )
                .position(self.pos(a.location)));
            }
            v.push(a);
            if !self.eat(T::Ch(','))? {
                return Ok(v);
            }
        }
    }

    /// makeOrderedSetArgs
    fn make_ordered_set_args(
        &self,
        mut direct: Vec<FunctionParameter>,
        ordered: Vec<FunctionParameter>,
    ) -> Result<(Vec<FunctionParameter>, i32)> {
        let lastd = direct.last().expect("nonempty");
        let mut ordered = ordered;
        if lastd.mode == FunctionParameterMode::Variadic {
            let firsto = &ordered[0];
            if ordered.len() != 1
                || firsto.mode != FunctionParameterMode::Variadic
                || !same_type(&lastd.arg_type, &firsto.arg_type)
            {
                return Err(errors::error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "an ordered-set aggregate with a VARIADIC direct argument must have one VARIADIC aggregated argument of the same data type"
                )
                .position(self.pos(firsto.location)));
            }
            ordered.clear();
        }
        let n = direct.len() as i32;
        direct.extend(ordered);
        Ok((direct, n))
    }

    /// aggregate_with_argtypes: func_name aggr_args
    pub(crate) fn aggregate_with_argtypes(&mut self) -> Result<ObjectWithArgs> {
        let objname = self.func_name_list()?;
        let (args, _) = self.aggr_args()?;
        Ok(ObjectWithArgs {
            objname,
            objargs: extract_arg_types(&args),
            objfuncargs: args,
            args_unspecified: false,
        })
    }

    /// operator_with_argtypes: any_operator oper_argtypes
    pub(crate) fn operator_with_argtypes(&mut self) -> Result<ObjectWithArgs> {
        let objname = self.any_operator()?;
        let objargs = self.oper_argtypes()?;
        Ok(ObjectWithArgs {
            objname,
            objargs,
            ..ObjectWithArgs::default()
        })
    }

    /// oper_argtypes: '(' Typename ',' Typename ')' with NONE for a missing side.
    pub(crate) fn oper_argtypes(&mut self) -> Result<Vec<Option<TypeName>>> {
        self.expect(T::Ch('('))?;
        let left = if self.eat_kw(K::NONE)? {
            self.expect(T::Ch(','))?;
            None
        } else {
            let t = self.typename()?;
            if self.tok()? == T::Ch(')') {
                let l = self.loc()?;
                return Err(errors::error!(sqlstate::SYNTAX_ERROR, "missing argument")
                    .hint(
                        "Use NONE to denote the missing argument of a unary operator.",
                        errors::args![],
                    )
                    .position(self.pos(l)));
            }
            self.expect(T::Ch(','))?;
            Some(t)
        };
        let right = if left.is_some() && self.eat_kw(K::NONE)? {
            None
        } else {
            Some(self.typename()?)
        };
        self.expect(T::Ch(')'))?;
        Ok(vec![left, right])
    }

    /// handler_name: name attrs
    pub(crate) fn handler_name(&mut self) -> Result<Vec<String>> {
        let first = self.name()?;
        self.attrs(first)
    }
}

/// equal() on TypeNames: locations don't count.
fn same_type(a: &TypeName, b: &TypeName) -> bool {
    let strip = |t: &TypeName| TypeName {
        location: -1,
        // ponytail: only constant typmods lose their location; others compare as-is.
        typmods: t
            .typmods
            .iter()
            .map(|m| match m {
                Node::AConst(c) => Node::AConst(AConst {
                    location: -1,
                    ..c.clone()
                }),
                m => m.clone(),
            })
            .collect(),
        ..t.clone()
    };
    strip(a) == strip(b)
}

/// extractArgTypes: the types of the input parameters.
pub(crate) fn extract_arg_types(params: &[FunctionParameter]) -> Vec<Option<TypeName>> {
    params
        .iter()
        .filter(|p| {
            !matches!(
                p.mode,
                FunctionParameterMode::Out | FunctionParameterMode::Table
            )
        })
        .map(|p| Some(p.arg_type.clone()))
        .collect()
}

/// SystemTypeName("record") with setof, or the single column's type
/// (TableFuncTypeName).
pub(crate) fn table_func_type_name(columns: &[FunctionParameter]) -> TypeName {
    let mut t = if columns.len() == 1 {
        columns[0].arg_type.clone()
    } else {
        system_type("record", -1)
    };
    t.setof = true;
    t
}
