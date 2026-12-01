//! Statements that name existing objects: DROP, COMMENT ON, SECURITY LABEL,
//! GRANT/REVOKE (privileges and roles), ALTER DEFAULT PRIVILEGES, roles
//! (CREATE/ALTER/DROP ROLE, USER, GROUP), DROP OWNED, REASSIGN OWNED.

use super::common::{defelem, names_node, roles_node};
use super::*;
use errors::sqlstate;

/// Where an object reference appears (each allows a different subset).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum RefCtx {
    Comment,
    SecLabel,
    Extension,
}

/// Is `t` a token that ends a plain name in a list (so a keyword before it
/// was a name, not a keyword)?
fn ends_name(t: T) -> bool {
    matches!(
        t,
        T::Kw(K::TO | K::FROM) | T::Ch(',' | '.' | '[' | ';') | T::Eof
    )
}

impl Parser<'_, '_> {
    /// object_type_any_name, if the current tokens are one (consumed).
    pub(crate) fn object_type_any_name(&mut self) -> Result<Option<ObjectType>> {
        use ObjectType as O;
        let n = self.tok_n(1)?;
        let (o, len) = match self.tok()? {
            T::Kw(K::TABLE) => (O::Table, 1),
            T::Kw(K::SEQUENCE) => (O::Sequence, 1),
            T::Kw(K::VIEW) => (O::View, 1),
            T::Kw(K::MATERIALIZED) => {
                self.skip()?;
                self.expect_kw(K::VIEW)?;
                return Ok(Some(O::Matview));
            }
            T::Kw(K::INDEX) => (O::Index, 1),
            T::Kw(K::FOREIGN) if n == T::Kw(K::TABLE) => (O::ForeignTable, 2),
            T::Kw(K::COLLATION) => (O::Collation, 1),
            T::Kw(K::CONVERSION_P) => (O::Conversion, 1),
            T::Kw(K::STATISTICS) => (O::StatisticExt, 1),
            T::Kw(K::TEXT_P) => {
                self.skip()?;
                self.expect_kw(K::SEARCH)?;
                let o = match self.tok()? {
                    T::Kw(K::PARSER) => O::TsParser,
                    T::Kw(K::DICTIONARY) => O::TsDictionary,
                    T::Kw(K::TEMPLATE) => O::TsTemplate,
                    T::Kw(K::CONFIGURATION) => O::TsConfiguration,
                    _ => return self.syntax_error(),
                };
                (o, 1)
            }
            _ => return Ok(None),
        };
        for _ in 0..len {
            self.skip()?;
        }
        Ok(Some(o))
    }

    /// drop_type_name (`with_db`: object_type_name, which adds DATABASE, ROLE,
    /// SUBSCRIPTION, TABLESPACE), if the current tokens are one (consumed).
    pub(crate) fn object_type_name(&mut self, with_db: bool) -> Result<Option<ObjectType>> {
        use ObjectType as O;
        let n = self.tok_n(1)?;
        let (o, len) = match self.tok()? {
            T::Kw(k @ (K::ACCESS | K::EVENT)) => {
                self.skip()?;
                if k == K::ACCESS {
                    self.expect_kw(K::METHOD)?;
                    return Ok(Some(O::AccessMethod));
                }
                self.expect_kw(K::TRIGGER)?;
                return Ok(Some(O::EventTrigger));
            }
            T::Kw(K::EXTENSION) => (O::Extension, 1),
            T::Kw(K::FOREIGN) if n != T::Kw(K::TABLE) => {
                self.skip()?;
                self.expect_kw(K::DATA_P)?;
                self.expect_kw(K::WRAPPER)?;
                return Ok(Some(O::Fdw));
            }
            T::Kw(K::PROCEDURAL) => {
                self.skip()?;
                self.expect_kw(K::LANGUAGE)?;
                return Ok(Some(O::Language));
            }
            T::Kw(K::LANGUAGE) => (O::Language, 1),
            T::Kw(K::PUBLICATION) => (O::Publication, 1),
            T::Kw(K::SCHEMA) => (O::Schema, 1),
            T::Kw(K::SERVER) => (O::ForeignServer, 1),
            T::Kw(K::DATABASE) if with_db => (O::Database, 1),
            T::Kw(K::ROLE) if with_db => (O::Role, 1),
            T::Kw(K::SUBSCRIPTION) if with_db => (O::Subscription, 1),
            T::Kw(K::TABLESPACE) if with_db => (O::Tablespace, 1),
            _ => return Ok(None),
        };
        for _ in 0..len {
            self.skip()?;
        }
        Ok(Some(o))
    }

    /// Everything starting with DROP.
    pub(crate) fn drop_stmt(&mut self) -> Result<Stmt> {
        use ObjectType as O;
        self.expect_kw(K::DROP)?;
        let drop = |objects, remove_type, behavior, missing_ok, concurrent| {
            Stmt::Drop(DropStmt {
                objects,
                remove_type,
                behavior,
                missing_ok,
                concurrent,
            })
        };
        let n = self.tok_n(1)?;
        match self.tok()? {
            T::Kw(K::INDEX) if n == T::Kw(K::CONCURRENTLY) => {
                self.skip()?;
                self.skip()?;
                let missing_ok = self.opt_if_exists()?;
                let objects = self.any_name_list()?.into_iter().map(names_node).collect();
                let b = self.opt_drop_behavior()?;
                return Ok(drop(objects, O::Index, b, missing_ok, true));
            }
            T::Kw(K::OPERATOR)
                if matches!(n, T::Kw(K::CLASS | K::FAMILY)) && self.tok_n(2)? != T::Ch('.') =>
            {
                self.skip()?;
                let o = if self.next()?.kind == TokenKind::Keyword(K::CLASS) {
                    O::Opclass
                } else {
                    O::Opfamily
                };
                let missing_ok = self.opt_if_exists()?;
                let name = self.any_name()?;
                self.expect_kw(K::USING)?;
                let mut v = vec![self.name()?];
                v.extend(name);
                let b = self.opt_drop_behavior()?;
                return Ok(drop(vec![names_node(v)], o, b, missing_ok, false));
            }
            T::Kw(K::OWNED) => {
                self.skip()?;
                self.expect_kw(K::BY)?;
                let roles = self.role_list()?;
                let behavior = self.opt_drop_behavior()?;
                return Ok(Stmt::DropOwned(Box::new(DropOwnedStmt { roles, behavior })));
            }
            T::Kw(K::USER)
                if n == T::Kw(K::MAPPING) && matches!(self.tok_n(2)?, T::Kw(K::FOR | K::IF_P)) =>
            {
                self.skip()?;
                self.skip()?;
                let missing_ok = self.kw_then(K::IF_P, K::EXISTS)?;
                self.expect_kw(K::FOR)?;
                let user = self.auth_ident()?;
                self.expect_kw(K::SERVER)?;
                let servername = self.name()?;
                return Ok(Stmt::DropUserMapping(Box::new(DropUserMappingStmt {
                    user,
                    servername,
                    missing_ok,
                })));
            }
            T::Kw(K::ROLE | K::USER | K::GROUP_P) => {
                self.skip()?;
                let missing_ok = self.opt_if_exists()?;
                let roles = self.role_list()?;
                return Ok(Stmt::DropRole(Box::new(DropRoleStmt { roles, missing_ok })));
            }
            T::Kw(K::DATABASE) => {
                self.skip()?;
                let missing_ok = self.opt_if_exists()?;
                let dbname = self.name()?;
                let mut options = Vec::new();
                if matches!(self.tok()?, T::Kw(K::WITH) | T::WithLa | T::Ch('(')) {
                    self.opt_with()?;
                    self.expect(T::Ch('('))?;
                    loop {
                        let loc = self.expect_kw(K::FORCE)?;
                        options.push(defelem("force", None, loc));
                        if !self.eat(T::Ch(','))? {
                            break;
                        }
                    }
                    self.expect(T::Ch(')'))?;
                }
                return Ok(Stmt::Dropdb(Box::new(DropdbStmt {
                    dbname,
                    missing_ok,
                    options,
                })));
            }
            T::Kw(K::TABLESPACE) => {
                self.skip()?;
                let missing_ok = self.opt_if_exists()?;
                let tablespacename = self.name()?;
                return Ok(Stmt::DropTableSpace(Box::new(DropTableSpaceStmt {
                    tablespacename,
                    missing_ok,
                })));
            }
            T::Kw(K::SUBSCRIPTION) => {
                self.skip()?;
                let missing_ok = self.opt_if_exists()?;
                let subname = self.name()?;
                let behavior = self.opt_drop_behavior()?;
                return Ok(Stmt::DropSubscription(Box::new(DropSubscriptionStmt {
                    subname,
                    missing_ok,
                    behavior,
                })));
            }
            _ => {}
        }
        if let Some(o) = self.object_type_any_name()? {
            let missing_ok = self.opt_if_exists()?;
            let objects = self.any_name_list()?.into_iter().map(names_node).collect();
            let b = self.opt_drop_behavior()?;
            return Ok(drop(objects, o, b, missing_ok, false));
        }
        if let Some(o) = self.object_type_name(false)? {
            let missing_ok = self.opt_if_exists()?;
            let objects = self.name_list()?.into_iter().map(Node::String).collect();
            let b = self.opt_drop_behavior()?;
            return Ok(drop(objects, o, b, missing_ok, false));
        }
        let t = self.tok()?;
        if !matches!(
            t,
            T::Kw(
                K::POLICY
                    | K::RULE
                    | K::TRIGGER
                    | K::TYPE_P
                    | K::DOMAIN_P
                    | K::FUNCTION
                    | K::PROCEDURE
                    | K::ROUTINE
                    | K::AGGREGATE
                    | K::OPERATOR
                    | K::CAST
                    | K::TRANSFORM
            )
        ) {
            return self.syntax_error();
        }
        self.skip()?;
        let (objects, o, missing_ok) = match t {
            T::Kw(k @ (K::POLICY | K::RULE | K::TRIGGER)) => {
                let o = match k {
                    K::POLICY => O::Policy,
                    K::RULE => O::Rule,
                    _ => O::Trigger,
                };
                let missing_ok = self.opt_if_exists()?;
                let name = self.name()?;
                self.expect_kw(K::ON)?;
                let mut v = self.any_name()?;
                v.push(name);
                (vec![names_node(v)], o, missing_ok)
            }
            T::Kw(k @ (K::TYPE_P | K::DOMAIN_P)) => {
                let missing_ok = self.opt_if_exists()?;
                let v = self.type_name_list()?;
                let o = if k == K::TYPE_P { O::Type } else { O::Domain };
                (
                    v.into_iter().map(|t| Node::TypeName(Box::new(t))).collect(),
                    o,
                    missing_ok,
                )
            }
            T::Kw(k @ (K::FUNCTION | K::PROCEDURE | K::ROUTINE)) => {
                let missing_ok = self.opt_if_exists()?;
                let v = self.function_with_argtypes_list()?;
                let o = match k {
                    K::FUNCTION => O::Function,
                    K::PROCEDURE => O::Procedure,
                    _ => O::Routine,
                };
                (owa_nodes(v), o, missing_ok)
            }
            T::Kw(K::AGGREGATE) => {
                let missing_ok = self.opt_if_exists()?;
                let mut v = vec![self.aggregate_with_argtypes()?];
                while self.eat(T::Ch(','))? {
                    v.push(self.aggregate_with_argtypes()?);
                }
                (owa_nodes(v), O::Aggregate, missing_ok)
            }
            T::Kw(K::OPERATOR) => {
                let missing_ok = self.opt_if_exists()?;
                let mut v = vec![self.operator_with_argtypes()?];
                while self.eat(T::Ch(','))? {
                    v.push(self.operator_with_argtypes()?);
                }
                (owa_nodes(v), O::Operator, missing_ok)
            }
            T::Kw(K::CAST) => {
                let missing_ok = self.kw_then(K::IF_P, K::EXISTS)?;
                let (a, b) = self.cast_types()?;
                (vec![Node::List(vec![a, b])], O::Cast, missing_ok)
            }
            T::Kw(K::TRANSFORM) => {
                let missing_ok = self.kw_then(K::IF_P, K::EXISTS)?;
                self.expect_kw(K::FOR)?;
                let t = self.typename()?;
                self.expect_kw(K::LANGUAGE)?;
                let lang = self.name()?;
                (
                    vec![Node::List(vec![
                        Node::TypeName(Box::new(t)),
                        Node::String(lang),
                    ])],
                    O::Transform,
                    missing_ok,
                )
            }
            _ => unreachable!("checked above"),
        };
        let behavior = self.opt_drop_behavior()?;
        Ok(drop(objects, o, behavior, missing_ok, false))
    }

    /// `'(' Typename AS Typename ')'` of a cast, as TypeName nodes.
    pub(crate) fn cast_types(&mut self) -> Result<(Node, Node)> {
        self.expect(T::Ch('('))?;
        let a = self.typename()?;
        self.expect_kw(K::AS)?;
        let b = self.typename()?;
        self.expect(T::Ch(')'))?;
        Ok((Node::TypeName(Box::new(a)), Node::TypeName(Box::new(b))))
    }

    /// auth_ident: RoleSpec | USER
    pub(crate) fn auth_ident(&mut self) -> Result<RoleSpec> {
        if self.kw(K::USER)? {
            let location = self.skip()?;
            return Ok(RoleSpec {
                roletype: RoleSpecType::CurrentUser,
                rolename: None,
                location,
            });
        }
        self.role_spec()
    }

    /// The object part of COMMENT ON / SECURITY LABEL ON / ALTER EXTENSION
    /// ADD|DROP: returns (objtype, object).
    pub(crate) fn object_ref(&mut self, ctx: RefCtx) -> Result<(ObjectType, Node)> {
        use ObjectType as O;
        if let Some(o) = self.object_type_any_name()? {
            return Ok((o, names_node(self.any_name()?)));
        }
        if let Some(o) = self.object_type_name(true)? {
            return Ok((o, Node::String(self.name()?)));
        }
        let t = self.tok()?;
        let n = self.tok_n(1)?;
        let any = ctx == RefCtx::Comment;
        let not_sec = ctx != RefCtx::SecLabel;
        let not_ext = ctx != RefCtx::Extension;
        match t {
            T::Kw(K::COLUMN) if not_ext => {
                self.skip()?;
                Ok((O::Column, names_node(self.any_name()?)))
            }
            T::Kw(k @ (K::TYPE_P | K::DOMAIN_P)) => {
                self.skip()?;
                let tn = self.typename()?;
                let o = if k == K::TYPE_P { O::Type } else { O::Domain };
                Ok((o, Node::TypeName(Box::new(tn))))
            }
            T::Kw(K::AGGREGATE) => {
                self.skip()?;
                Ok((O::Aggregate, owa(self.aggregate_with_argtypes()?)))
            }
            T::Kw(k @ (K::FUNCTION | K::PROCEDURE | K::ROUTINE)) => {
                self.skip()?;
                let o = match k {
                    K::FUNCTION => O::Function,
                    K::PROCEDURE => O::Procedure,
                    _ => O::Routine,
                };
                Ok((o, owa(self.function_with_argtypes()?)))
            }
            T::Kw(K::OPERATOR)
                if not_sec
                    && matches!(n, T::Kw(K::CLASS | K::FAMILY))
                    && self.tok_n(2)? != T::Ch('.') =>
            {
                self.skip()?;
                let o = if self.next()?.kind == TokenKind::Keyword(K::CLASS) {
                    O::Opclass
                } else {
                    O::Opfamily
                };
                let name = self.any_name()?;
                self.expect_kw(K::USING)?;
                let mut v = vec![self.name()?];
                v.extend(name);
                Ok((o, names_node(v)))
            }
            T::Kw(K::OPERATOR) if not_sec => {
                self.skip()?;
                Ok((O::Operator, owa(self.operator_with_argtypes()?)))
            }
            T::Kw(K::CONSTRAINT) if any => {
                self.skip()?;
                let name = self.name()?;
                self.expect_kw(K::ON)?;
                if self.kw(K::DOMAIN_P)? && is_col_id(self.tok_n(1)?) {
                    self.skip()?;
                    let loc = self.loc()?;
                    let tn = TypeName {
                        names: self.any_name()?,
                        location: loc,
                        ..TypeName::default()
                    };
                    let tn = TypeName { location: -1, ..tn };
                    return Ok((
                        O::Domconstraint,
                        Node::List(vec![Node::TypeName(Box::new(tn)), Node::String(name)]),
                    ));
                }
                let mut v = self.any_name()?;
                v.push(name);
                Ok((O::Tabconstraint, names_node(v)))
            }
            T::Kw(k @ (K::POLICY | K::RULE | K::TRIGGER)) if any => {
                self.skip()?;
                let o = match k {
                    K::POLICY => O::Policy,
                    K::RULE => O::Rule,
                    _ => O::Trigger,
                };
                let name = self.name()?;
                self.expect_kw(K::ON)?;
                let mut v = self.any_name()?;
                v.push(name);
                Ok((o, names_node(v)))
            }
            T::Kw(K::TRANSFORM) if not_sec => {
                self.skip()?;
                self.expect_kw(K::FOR)?;
                let tn = self.typename()?;
                self.expect_kw(K::LANGUAGE)?;
                let lang = self.name()?;
                Ok((
                    O::Transform,
                    Node::List(vec![Node::TypeName(Box::new(tn)), Node::String(lang)]),
                ))
            }
            T::Kw(K::LARGE_P) if not_ext => {
                self.skip()?;
                self.expect_kw(K::OBJECT_P)?;
                Ok((O::Largeobject, self.numeric_only_value()?))
            }
            T::Kw(K::CAST) if not_sec => {
                self.skip()?;
                let (a, b) = self.cast_types()?;
                Ok((O::Cast, Node::List(vec![a, b])))
            }
            _ => self.syntax_error(),
        }
    }

    /// CommentStmt
    pub(crate) fn comment_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::COMMENT)?;
        self.expect_kw(K::ON)?;
        let (objtype, object) = self.object_ref(RefCtx::Comment)?;
        self.expect_kw(K::IS)?;
        let comment = self.sconst_or_null()?;
        Ok(Stmt::Comment(Box::new(CommentStmt {
            objtype,
            object,
            comment,
        })))
    }

    /// Sconst | NULL_P
    fn sconst_or_null(&mut self) -> Result<Option<String>> {
        if self.eat_kw(K::NULL_P)? {
            return Ok(None);
        }
        Ok(Some(self.sconst()?.0))
    }

    /// SecLabelStmt
    pub(crate) fn sec_label_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::SECURITY)?;
        self.expect_kw(K::LABEL)?;
        let provider = if self.eat_kw(K::FOR)? {
            Some(self.non_reserved_word_or_sconst()?.0)
        } else {
            None
        };
        self.expect_kw(K::ON)?;
        let (objtype, object) = self.object_ref(RefCtx::SecLabel)?;
        self.expect_kw(K::IS)?;
        let label = self.sconst_or_null()?;
        Ok(Stmt::SecLabel(Box::new(SecLabelStmt {
            objtype,
            object,
            provider,
            label,
        })))
    }

    // ---- GRANT / REVOKE ----

    /// GrantStmt, RevokeStmt, GrantRoleStmt, RevokeRoleStmt.
    pub(crate) fn grant_stmt(&mut self) -> Result<Stmt> {
        let is_grant = self.next()?.kind == TokenKind::Keyword(K::GRANT);
        let mut grant_option = false;
        let mut role_opt = Vec::new();
        if !is_grant {
            if self.kw_then(K::GRANT, K::OPTION)? {
                self.expect_kw(K::FOR)?;
                grant_option = true;
            } else if is_col_id(self.tok()?) && self.tok_n(1)? == T::Kw(K::OPTION) {
                let loc = self.loc()?;
                let name = self.col_id()?;
                self.skip()?;
                self.expect_kw(K::FOR)?;
                role_opt.push(defelem(&name, Some(Node::Boolean(false)), loc));
            }
        }
        let (privileges, is_list) = self.privileges(!role_opt.is_empty())?;
        if is_list && !grant_option && self.tok()? != T::Kw(K::ON) {
            return self.grant_role_rest(is_grant, privileges, role_opt);
        }
        self.expect_kw(K::ON)?;
        let (targtype, objtype, objects) = self.privilege_target()?;
        if is_grant {
            self.expect_kw(K::TO)?;
        } else {
            self.expect_kw(K::FROM)?;
        }
        let grantees = self.grantee_list()?;
        if is_grant && self.kw(K::WITH)? {
            self.skip()?;
            self.expect_kw(K::GRANT)?;
            self.expect_kw(K::OPTION)?;
            grant_option = true;
        }
        let grantor = self.opt_granted_by()?;
        let behavior = if is_grant {
            DropBehavior::Restrict
        } else {
            self.opt_drop_behavior()?
        };
        Ok(Stmt::Grant(Box::new(GrantStmt {
            is_grant,
            targtype,
            objtype,
            objects,
            privileges,
            grantees,
            grant_option,
            grantor,
            behavior,
        })))
    }

    /// GrantRoleStmt / RevokeRoleStmt after the privilege_list.
    fn grant_role_rest(
        &mut self,
        is_grant: bool,
        granted_roles: Vec<AccessPriv>,
        mut opt: Vec<DefElem>,
    ) -> Result<Stmt> {
        if is_grant {
            self.expect_kw(K::TO)?;
        } else {
            self.expect_kw(K::FROM)?;
        }
        let grantee_roles = self.role_list()?;
        if is_grant && self.eat_kw(K::WITH)? {
            loop {
                let loc = self.loc()?;
                let name = self.col_label()?;
                let v = match self.tok()? {
                    T::Kw(K::OPTION | K::TRUE_P) => true,
                    T::Kw(K::FALSE_P) => false,
                    _ => return self.syntax_error(),
                };
                self.skip()?;
                opt.push(defelem(&name, Some(Node::Boolean(v)), loc));
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
        }
        let grantor = self.opt_granted_by()?;
        let behavior = if is_grant {
            DropBehavior::Restrict
        } else {
            self.opt_drop_behavior()?
        };
        Ok(Stmt::GrantRole(Box::new(GrantRoleStmt {
            granted_roles,
            grantee_roles,
            is_grant,
            opt,
            grantor,
            behavior,
        })))
    }

    /// opt_granted_by: GRANTED BY RoleSpec
    fn opt_granted_by(&mut self) -> Result<Option<RoleSpec>> {
        if self.eat_kw(K::GRANTED)? {
            self.expect_kw(K::BY)?;
            return Ok(Some(self.role_spec()?));
        }
        Ok(None)
    }

    /// privileges. Returns the list and whether it was a privilege_list
    /// (which can also start a GrantRoleStmt). `list_only`: only a
    /// privilege_list is allowed.
    fn privileges(&mut self, list_only: bool) -> Result<(Vec<AccessPriv>, bool)> {
        if !list_only && self.kw(K::ALL)? {
            self.skip()?;
            self.eat_kw(K::PRIVILEGES)?;
            if self.tok()? == T::Ch('(') {
                let cols = self.column_list()?;
                return Ok((
                    vec![AccessPriv {
                        priv_name: None,
                        cols,
                    }],
                    false,
                ));
            }
            return Ok((Vec::new(), false));
        }
        let mut v = Vec::new();
        loop {
            let name = match self.tok()? {
                T::Kw(k @ (K::SELECT | K::REFERENCES | K::CREATE)) => {
                    self.skip()?;
                    k.text().to_owned()
                }
                T::Kw(K::ALTER) if self.tok_n(1)? == T::Kw(K::SYSTEM_P) => {
                    self.skip()?;
                    self.skip()?;
                    v.push(AccessPriv {
                        priv_name: Some("alter system".into()),
                        cols: Vec::new(),
                    });
                    if !self.eat(T::Ch(','))? {
                        return Ok((v, true));
                    }
                    continue;
                }
                _ => self.col_id()?,
            };
            let cols = self.opt_column_list()?;
            v.push(AccessPriv {
                priv_name: Some(name),
                cols,
            });
            if !self.eat(T::Ch(','))? {
                return Ok((v, true));
            }
        }
    }

    /// privilege_target: (targtype, objtype, objects)
    fn privilege_target(&mut self) -> Result<(GrantTargetType, ObjectType, Vec<Node>)> {
        use GrantTargetType as G;
        use ObjectType as O;
        let n = self.tok_n(1)?;
        let rels = |p: &mut Self| -> Result<Vec<Node>> {
            Ok(p.qualified_name_list()?
                .into_iter()
                .map(|r| Node::RangeVar(Box::new(r)))
                .collect())
        };
        let names = |p: &mut Self| -> Result<Vec<Node>> {
            Ok(p.name_list()?.into_iter().map(Node::String).collect())
        };
        let t = self.tok()?;
        // Unreserved keywords are table names when a name can't follow.
        let kw_target = !ends_name(n) && n != T::Kw(K::TO);
        Ok(match t {
            T::Kw(K::TABLE) => {
                self.skip()?;
                (G::Object, O::Table, rels(self)?)
            }
            T::Kw(K::SEQUENCE) if kw_target => {
                self.skip()?;
                (G::Object, O::Sequence, rels(self)?)
            }
            T::Kw(K::FOREIGN) => {
                self.skip()?;
                if self.eat_kw(K::SERVER)? {
                    (G::Object, O::ForeignServer, names(self)?)
                } else {
                    self.expect_kw(K::DATA_P)?;
                    self.expect_kw(K::WRAPPER)?;
                    (G::Object, O::Fdw, names(self)?)
                }
            }
            T::Kw(k @ (K::FUNCTION | K::PROCEDURE | K::ROUTINE)) if kw_target => {
                self.skip()?;
                let o = match k {
                    K::FUNCTION => O::Function,
                    K::PROCEDURE => O::Procedure,
                    _ => O::Routine,
                };
                (G::Object, o, owa_nodes(self.function_with_argtypes_list()?))
            }
            T::Kw(K::DATABASE) if kw_target => {
                self.skip()?;
                (G::Object, O::Database, names(self)?)
            }
            T::Kw(K::DOMAIN_P) if kw_target => {
                self.skip()?;
                let v = self.any_name_list()?.into_iter().map(names_node).collect();
                (G::Object, O::Domain, v)
            }
            T::Kw(K::LANGUAGE) if kw_target => {
                self.skip()?;
                (G::Object, O::Language, names(self)?)
            }
            T::Kw(K::LARGE_P) if n == T::Kw(K::OBJECT_P) => {
                self.skip()?;
                self.skip()?;
                let mut v = vec![self.numeric_only_value()?];
                while self.eat(T::Ch(','))? {
                    v.push(self.numeric_only_value()?);
                }
                (G::Object, O::Largeobject, v)
            }
            T::Kw(K::PARAMETER) if kw_target => {
                self.skip()?;
                let mut v = Vec::new();
                loop {
                    let mut s = self.col_id()?;
                    while self.eat(T::Ch('.'))? {
                        s.push('.');
                        s.push_str(&self.col_id()?);
                    }
                    v.push(Node::String(s));
                    if !self.eat(T::Ch(','))? {
                        break;
                    }
                }
                (G::Object, O::ParameterAcl, v)
            }
            T::Kw(K::SCHEMA) if kw_target => {
                self.skip()?;
                (G::Object, O::Schema, names(self)?)
            }
            T::Kw(K::TABLESPACE) if kw_target => {
                self.skip()?;
                (G::Object, O::Tablespace, names(self)?)
            }
            T::Kw(K::TYPE_P) if kw_target => {
                self.skip()?;
                let v = self.any_name_list()?.into_iter().map(names_node).collect();
                (G::Object, O::Type, v)
            }
            T::Kw(K::ALL) => {
                self.skip()?;
                let o = match self.tok()? {
                    T::Kw(K::TABLES) => O::Table,
                    T::Kw(K::SEQUENCES) => O::Sequence,
                    T::Kw(K::FUNCTIONS) => O::Function,
                    T::Kw(K::PROCEDURES) => O::Procedure,
                    T::Kw(K::ROUTINES) => O::Routine,
                    _ => return self.syntax_error(),
                };
                self.skip()?;
                self.expect_kw(K::IN_P)?;
                self.expect_kw(K::SCHEMA)?;
                (G::AllInSchema, o, names(self)?)
            }
            _ => (G::Object, O::Table, rels(self)?),
        })
    }

    /// grantee_list: ([GROUP] RoleSpec) (',' ...)*
    fn grantee_list(&mut self) -> Result<Vec<RoleSpec>> {
        let mut v = Vec::new();
        loop {
            self.eat_kw(K::GROUP_P)?;
            v.push(self.role_spec()?);
            if !self.eat(T::Ch(','))? {
                return Ok(v);
            }
        }
    }

    /// AlterDefaultPrivilegesStmt, after ALTER DEFAULT PRIVILEGES.
    pub(crate) fn alter_default_privileges_stmt(&mut self) -> Result<Stmt> {
        let mut options = Vec::new();
        loop {
            let loc = self.loc()?;
            match self.tok()? {
                T::Kw(K::IN_P) => {
                    self.skip()?;
                    self.expect_kw(K::SCHEMA)?;
                    let v = self.name_list()?.into_iter().map(Node::String).collect();
                    options.push(defelem("schemas", Some(Node::List(v)), loc));
                }
                T::Kw(K::FOR) => {
                    self.skip()?;
                    if !self.eat_kw(K::ROLE)? {
                        self.expect_kw(K::USER)?;
                    }
                    let v = self.role_list()?;
                    options.push(defelem("roles", Some(roles_node(v)), loc));
                }
                _ => break,
            }
        }
        let is_grant = match self.tok()? {
            T::Kw(K::GRANT) => true,
            T::Kw(K::REVOKE) => false,
            _ => return self.syntax_error(),
        };
        self.skip()?;
        let grant_option = !is_grant && self.kw_then(K::GRANT, K::OPTION)?;
        if grant_option {
            self.expect_kw(K::FOR)?;
        }
        let (privileges, _) = self.privileges(false)?;
        self.expect_kw(K::ON)?;
        let objtype = match self.tok()? {
            T::Kw(K::TABLES) => ObjectType::Table,
            T::Kw(K::FUNCTIONS | K::ROUTINES) => ObjectType::Function,
            T::Kw(K::SEQUENCES) => ObjectType::Sequence,
            T::Kw(K::TYPES_P) => ObjectType::Type,
            T::Kw(K::SCHEMAS) => ObjectType::Schema,
            T::Kw(K::LARGE_P) => {
                self.skip()?;
                if self.tok()? != T::Kw(K::OBJECTS_P) {
                    return self.syntax_error();
                }
                ObjectType::Largeobject
            }
            _ => return self.syntax_error(),
        };
        self.skip()?;
        if is_grant {
            self.expect_kw(K::TO)?;
        } else {
            self.expect_kw(K::FROM)?;
        }
        let grantees = self.grantee_list()?;
        let mut go = grant_option;
        if is_grant && self.kw(K::WITH)? {
            self.skip()?;
            self.expect_kw(K::GRANT)?;
            self.expect_kw(K::OPTION)?;
            go = true;
        }
        let behavior = if is_grant {
            DropBehavior::Restrict
        } else {
            self.opt_drop_behavior()?
        };
        Ok(Stmt::AlterDefaultPrivileges(Box::new(
            AlterDefaultPrivilegesStmt {
                options,
                action: GrantStmt {
                    is_grant,
                    targtype: GrantTargetType::Defaults,
                    objtype,
                    objects: Vec::new(),
                    privileges,
                    grantees,
                    grant_option: go,
                    grantor: None,
                    behavior,
                },
            },
        )))
    }

    // ---- roles ----

    /// CREATE ROLE / USER / GROUP (and CREATE USER MAPPING).
    pub(crate) fn create_role_stmt(&mut self) -> Result<Stmt> {
        let stmt_type = match self.tok()? {
            T::Kw(K::ROLE) => RoleStmtType::Role,
            T::Kw(K::USER) => RoleStmtType::User,
            _ => RoleStmtType::Group,
        };
        if stmt_type == RoleStmtType::User
            && self.tok_n(1)? == T::Kw(K::MAPPING)
            && matches!(self.tok_n(2)?, T::Kw(K::FOR | K::IF_P))
        {
            return self.create_user_mapping_stmt();
        }
        self.skip()?;
        let role = self.role_id()?;
        self.opt_with()?;
        let mut options = Vec::new();
        while let Some(d) = self.role_elem(true)? {
            options.push(d);
        }
        Ok(Stmt::CreateRole(Box::new(CreateRoleStmt {
            stmt_type,
            role,
            options,
        })))
    }

    /// CreateOptRoleElem (`create`) / AlterOptRoleElem, or None if none starts here.
    fn role_elem(&mut self, create: bool) -> Result<Option<DefElem>> {
        let loc = self.loc()?;
        let d = |name: &str, arg| Ok(Some(defelem(name, arg, loc)));
        match self.tok()? {
            T::Kw(K::PASSWORD) => {
                self.skip()?;
                if self.eat_kw(K::NULL_P)? {
                    return d("password", None);
                }
                let s = self.sconst()?.0;
                d("password", Some(Node::String(s)))
            }
            T::Kw(K::ENCRYPTED) => {
                self.skip()?;
                self.expect_kw(K::PASSWORD)?;
                let s = self.sconst()?.0;
                d("password", Some(Node::String(s)))
            }
            T::Kw(K::UNENCRYPTED) => {
                self.skip()?;
                self.expect_kw(K::PASSWORD)?;
                self.sconst()?;
                Err(errors::error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "UNENCRYPTED PASSWORD is no longer supported"
                )
                .hint(
                    "Remove UNENCRYPTED to store the password in encrypted form instead.",
                    errors::args![],
                )
                .position(self.pos(loc)))
            }
            T::Kw(K::INHERIT) => {
                self.skip()?;
                d("inherit", Some(Node::Boolean(true)))
            }
            T::Kw(K::CONNECTION) => {
                self.skip()?;
                self.expect_kw(K::LIMIT)?;
                let i = self.signed_iconst()?;
                d("connectionlimit", Some(Node::Integer(i)))
            }
            T::Kw(K::VALID) => {
                self.skip()?;
                self.expect_kw(K::UNTIL)?;
                let s = self.sconst()?.0;
                d("validUntil", Some(Node::String(s)))
            }
            T::Kw(K::USER) => {
                self.skip()?;
                let v = self.role_list()?;
                d("rolemembers", Some(roles_node(v)))
            }
            T::Ident => {
                let s = name_text(self.next()?);
                let (name, v) = match s.as_str() {
                    "superuser" => ("superuser", true),
                    "nosuperuser" => ("superuser", false),
                    "createrole" => ("createrole", true),
                    "nocreaterole" => ("createrole", false),
                    "replication" => ("isreplication", true),
                    "noreplication" => ("isreplication", false),
                    "createdb" => ("createdb", true),
                    "nocreatedb" => ("createdb", false),
                    "login" => ("canlogin", true),
                    "nologin" => ("canlogin", false),
                    "bypassrls" => ("bypassrls", true),
                    "nobypassrls" => ("bypassrls", false),
                    "noinherit" => ("inherit", false),
                    _ => {
                        return Err(errors::error!(
                            sqlstate::SYNTAX_ERROR,
                            "unrecognized role option \"%s\"",
                            s
                        )
                        .position(self.pos(loc)));
                    }
                };
                d(name, Some(Node::Boolean(v)))
            }
            T::Kw(K::SYSID) if create => {
                self.skip()?;
                let (i, _) = self.iconst()?;
                d("sysid", Some(Node::Integer(i)))
            }
            T::Kw(K::ADMIN) if create => {
                self.skip()?;
                let v = self.role_list()?;
                d("adminmembers", Some(roles_node(v)))
            }
            T::Kw(K::ROLE) if create => {
                self.skip()?;
                let v = self.role_list()?;
                d("rolemembers", Some(roles_node(v)))
            }
            T::Kw(K::IN_P) if create => {
                self.skip()?;
                if !self.eat_kw(K::ROLE)? {
                    self.expect_kw(K::GROUP_P)?;
                }
                let v = self.role_list()?;
                d("addroleto", Some(roles_node(v)))
            }
            _ => Ok(None),
        }
    }

    /// ALTER ROLE / USER / GROUP, after ALTER (not ALTER USER MAPPING).
    pub(crate) fn alter_role_stmt(&mut self) -> Result<Stmt> {
        let group = self.next()?.kind == TokenKind::Keyword(K::GROUP_P);
        if !group && self.kw(K::ALL)? {
            self.skip()?;
            return self.alter_role_set_rest(None);
        }
        let role = self.role_spec()?;
        if group {
            // AlterGroupStmt: ALTER GROUP RoleSpec add_drop USER role_list
            let action = if self.eat_kw(K::ADD_P)? {
                1
            } else if self.eat_kw(K::DROP)? {
                -1
            } else if self.kw(K::RENAME)? {
                return self.rename_role_rest(role);
            } else {
                return self.syntax_error();
            };
            self.expect_kw(K::USER)?;
            let loc = self.loc()?;
            let v = self.role_list()?;
            return Ok(Stmt::AlterRole(Box::new(AlterRoleStmt {
                role,
                options: vec![defelem("rolemembers", Some(roles_node(v)), loc)],
                action,
            })));
        }
        match self.tok()? {
            T::Kw(K::IN_P | K::SET | K::RESET) => return self.alter_role_set_rest(Some(role)),
            T::Kw(K::RENAME) => return self.rename_role_rest(role),
            _ => {}
        }
        self.opt_with()?;
        let mut options = Vec::new();
        while let Some(d) = self.role_elem(false)? {
            options.push(d);
        }
        Ok(Stmt::AlterRole(Box::new(AlterRoleStmt {
            role,
            options,
            action: 1,
        })))
    }

    /// ALTER ROLE/USER ... RENAME TO name (RenameStmt).
    fn rename_role_rest(&mut self, role: RoleSpec) -> Result<Stmt> {
        // The grammar takes RoleId here, reduced when RENAME is seen.
        let subname = Some(self.role_spec_to_id(role)?);
        self.expect_kw(K::RENAME)?;
        self.expect_kw(K::TO)?;
        let newname = self.role_id()?;
        Ok(Stmt::Rename(Box::new(RenameStmt {
            rename_type: ObjectType::Role,
            relation_type: ObjectType::AccessMethod,
            relation: None,
            object: None,
            subname,
            newname,
            behavior: DropBehavior::Restrict,
            missing_ok: false,
        })))
    }

    /// AlterRoleSetStmt after the role: opt_in_database SetResetClause
    fn alter_role_set_rest(&mut self, role: Option<RoleSpec>) -> Result<Stmt> {
        let database = if self.eat_kw(K::IN_P)? {
            self.expect_kw(K::DATABASE)?;
            Some(self.name()?)
        } else {
            None
        };
        let setstmt = self.set_reset_clause(false)?;
        Ok(Stmt::AlterRoleSet(Box::new(AlterRoleSetStmt {
            role,
            database,
            setstmt,
        })))
    }

    /// SetResetClause (FunctionSetResetClause if `func`).
    pub(crate) fn set_reset_clause(&mut self, func: bool) -> Result<VariableSetStmt> {
        if self.kw(K::SET)? {
            self.skip()?;
            return if func {
                self.set_rest_more()
            } else {
                self.set_rest()
            };
        }
        if self.kw(K::RESET)? {
            return self.variable_reset_stmt();
        }
        self.syntax_error()
    }

    /// ReassignOwnedStmt
    pub(crate) fn reassign_owned_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::REASSIGN)?;
        self.expect_kw(K::OWNED)?;
        self.expect_kw(K::BY)?;
        let roles = self.role_list()?;
        self.expect_kw(K::TO)?;
        let newrole = self.role_spec()?;
        Ok(Stmt::ReassignOwned(Box::new(ReassignOwnedStmt {
            roles,
            newrole,
        })))
    }
}

fn owa(o: ObjectWithArgs) -> Node {
    Node::ObjectWithArgs(Box::new(o))
}

fn owa_nodes(v: Vec<ObjectWithArgs>) -> Vec<Node> {
    v.into_iter().map(owa).collect()
}
