//! Everything starting with ALTER: ALTER TABLE (and the relation kinds
//! sharing alter_table_cmds), RENAME, SET SCHEMA, OWNER TO, DEPENDS ON
//! EXTENSION, and the per-object ALTER statements.

use super::common::{defelem, names_node};
use super::*;
use errors::sqlstate;

/// How an object is named in RenameStmt / AlterOwnerStmt / AlterObjectSchemaStmt.
enum Target {
    /// `object` node.
    Object(Node),
    /// A relation (`relation`), with missing_ok.
    Relation(RangeVar, bool),
}

fn rename(
    rename_type: ObjectType,
    target: Target,
    subname: Option<String>,
    newname: String,
) -> Stmt {
    let (relation, object, missing_ok) = match target {
        Target::Object(o) => (None, Some(o), false),
        Target::Relation(r, m) => (Some(r), None, m),
    };
    Stmt::Rename(Box::new(RenameStmt {
        rename_type,
        relation_type: ObjectType::AccessMethod,
        relation,
        object,
        subname,
        newname,
        behavior: DropBehavior::Restrict,
        missing_ok,
    }))
}

fn owa(o: ObjectWithArgs) -> Node {
    Node::ObjectWithArgs(Box::new(o))
}

impl Parser<'_, '_> {
    /// `RENAME TO name` / `SET SCHEMA name` / `OWNER TO RoleSpec` after an
    /// object; `allowed` lists which (R, S, O).
    fn alter_tail(&mut self, objtype: ObjectType, target: Target, allowed: &str) -> Result<Stmt> {
        match self.tok()? {
            T::Kw(K::RENAME) if allowed.contains('R') => {
                self.skip()?;
                self.expect_kw(K::TO)?;
                let newname = self.name()?;
                Ok(rename(objtype, target, None, newname))
            }
            T::Kw(K::SET) if allowed.contains('S') => {
                self.skip()?;
                self.expect_kw(K::SCHEMA)?;
                let newschema = self.name()?;
                let (relation, object, missing_ok) = match target {
                    Target::Object(o) => (None, Some(o), false),
                    Target::Relation(r, m) => (Some(r), None, m),
                };
                Ok(Stmt::AlterObjectSchema(Box::new(AlterObjectSchemaStmt {
                    object_type: objtype,
                    relation,
                    object,
                    newschema,
                    missing_ok,
                })))
            }
            T::Kw(K::OWNER) if allowed.contains('O') => {
                self.skip()?;
                self.expect_kw(K::TO)?;
                let newowner = self.role_spec()?;
                let Target::Object(object) = target else {
                    unreachable!("relations change owner via ALTER TABLE")
                };
                Ok(Stmt::AlterOwner(Box::new(AlterOwnerStmt {
                    object_type: objtype,
                    relation: None,
                    object: Some(object),
                    newowner,
                })))
            }
            _ => self.syntax_error(),
        }
    }

    /// `[NO] DEPENDS ON EXTENSION name`
    fn depends_tail(
        &mut self,
        object_type: ObjectType,
        relation: Option<RangeVar>,
        object: Option<Node>,
    ) -> Result<Stmt> {
        let remove = self.eat_kw(K::NO)?;
        self.expect_kw(K::DEPENDS)?;
        self.expect_kw(K::ON)?;
        self.expect_kw(K::EXTENSION)?;
        let extname = self.name()?;
        Ok(Stmt::AlterObjectDepends(Box::new(AlterObjectDependsStmt {
            object_type,
            relation,
            object,
            extname,
            remove,
        })))
    }

    fn is_depends(&mut self) -> Result<bool> {
        Ok(self.kw(K::DEPENDS)? || self.kw2(K::NO, K::DEPENDS)?)
    }

    pub(crate) fn alter_stmt(&mut self) -> Result<Stmt> {
        use ObjectType as O;
        let alter_loc = self.expect_kw(K::ALTER)?;
        let n = self.tok_n(1)?;
        match self.tok()? {
            T::Kw(K::TABLE) => {
                self.skip()?;
                self.alter_relation(O::Table)
            }
            T::Kw(K::INDEX) => {
                self.skip()?;
                self.alter_relation(O::Index)
            }
            T::Kw(K::SEQUENCE) => {
                self.skip()?;
                self.alter_relation(O::Sequence)
            }
            T::Kw(K::VIEW) => {
                self.skip()?;
                self.alter_relation(O::View)
            }
            T::Kw(K::MATERIALIZED) => {
                self.skip()?;
                self.expect_kw(K::VIEW)?;
                self.alter_relation(O::Matview)
            }
            T::Kw(K::FOREIGN) if n == T::Kw(K::TABLE) => {
                self.skip()?;
                self.skip()?;
                self.alter_relation(O::ForeignTable)
            }
            T::Kw(K::FOREIGN) => {
                self.skip()?;
                self.expect_kw(K::DATA_P)?;
                self.expect_kw(K::WRAPPER)?;
                let fdwname = self.name()?;
                if matches!(self.tok()?, T::Kw(K::RENAME | K::OWNER)) {
                    return self.alter_tail(O::Fdw, Target::Object(Node::String(fdwname)), "RO");
                }
                let func_options = self.opt_fdw_options()?;
                let options = if self.kw(K::OPTIONS)? || func_options.is_empty() {
                    self.generic_options(true)?
                } else {
                    Vec::new()
                };
                Ok(Stmt::AlterFdw(Box::new(AlterFdwStmt {
                    fdwname,
                    func_options,
                    options,
                })))
            }
            T::Kw(K::TYPE_P) => {
                self.skip()?;
                self.alter_type_stmt()
            }
            T::Kw(K::DOMAIN_P) => {
                self.skip()?;
                self.alter_domain_stmt()
            }
            T::Kw(K::DATABASE) => {
                self.skip()?;
                self.alter_database_stmt()
            }
            T::Kw(K::USER) if n == T::Kw(K::MAPPING) && self.tok_n(2)? == T::Kw(K::FOR) => {
                self.skip()?;
                self.skip()?;
                self.expect_kw(K::FOR)?;
                let user = self.auth_ident()?;
                self.expect_kw(K::SERVER)?;
                let servername = self.name()?;
                let options = self.generic_options(true)?;
                Ok(Stmt::AlterUserMapping(Box::new(AlterUserMappingStmt {
                    user,
                    servername,
                    options,
                })))
            }
            T::Kw(K::ROLE | K::USER | K::GROUP_P) => self.alter_role_stmt(),
            T::Kw(k @ (K::FUNCTION | K::PROCEDURE | K::ROUTINE)) => {
                self.skip()?;
                let o = match k {
                    K::FUNCTION => O::Function,
                    K::PROCEDURE => O::Procedure,
                    _ => O::Routine,
                };
                // Peek past the signature: RENAME / OWNER / SET SCHEMA / DEPENDS go elsewhere.
                let func = self.function_with_argtypes()?;
                if self.is_depends()? {
                    return self.depends_tail(o, None, Some(owa(func)));
                }
                match (self.tok()?, self.tok_n(1)?) {
                    (T::Kw(K::RENAME | K::OWNER), _) | (T::Kw(K::SET), T::Kw(K::SCHEMA)) => {
                        self.alter_tail(o, Target::Object(owa(func)), "RSO")
                    }
                    _ => self.alter_function_rest(o, func),
                }
            }
            T::Kw(K::AGGREGATE) => {
                self.skip()?;
                let a = self.aggregate_with_argtypes()?;
                self.alter_tail(O::Aggregate, Target::Object(owa(a)), "RSO")
            }
            T::Kw(K::OPERATOR) => {
                self.skip()?;
                self.alter_operator_stmt()
            }
            T::Kw(K::COLLATION) => {
                self.skip()?;
                let name = self.any_name()?;
                if self.kw(K::REFRESH)? {
                    self.skip()?;
                    self.expect_kw(K::VERSION_P)?;
                    return Ok(Stmt::AlterCollation(Box::new(AlterCollationStmt {
                        collname: name,
                    })));
                }
                self.alter_tail(O::Collation, Target::Object(names_node(name)), "RSO")
            }
            T::Kw(K::CONVERSION_P) => {
                self.skip()?;
                let name = self.any_name()?;
                self.alter_tail(O::Conversion, Target::Object(names_node(name)), "RSO")
            }
            T::Kw(K::STATISTICS) => {
                self.skip()?;
                let missing_ok = self.opt_if_exists()?;
                let name = self.any_name()?;
                if missing_ok || self.kw2(K::SET, K::STATISTICS)? {
                    self.expect_kw(K::SET)?;
                    self.expect_kw(K::STATISTICS)?;
                    let stxstattarget = self.set_statistics_value()?;
                    return Ok(Stmt::AlterStats(Box::new(AlterStatsStmt {
                        defnames: name,
                        stxstattarget,
                        missing_ok,
                    })));
                }
                self.alter_tail(O::StatisticExt, Target::Object(names_node(name)), "RSO")
            }
            T::Kw(K::TEXT_P) => {
                self.skip()?;
                self.expect_kw(K::SEARCH)?;
                self.alter_text_search()
            }
            T::Kw(K::EXTENSION) => {
                self.skip()?;
                self.alter_extension_stmt()
            }
            T::Kw(K::SERVER) => {
                self.skip()?;
                let servername = self.name()?;
                if matches!(self.tok()?, T::Kw(K::RENAME | K::OWNER)) {
                    return self.alter_tail(
                        O::ForeignServer,
                        Target::Object(Node::String(servername)),
                        "RO",
                    );
                }
                let mut s = AlterForeignServerStmt {
                    servername,
                    version: None,
                    options: Vec::new(),
                    has_version: false,
                };
                if self.eat_kw(K::VERSION_P)? {
                    s.has_version = true;
                    s.version = if self.eat_kw(K::NULL_P)? {
                        None
                    } else {
                        Some(self.sconst()?.0)
                    };
                    if self.kw(K::OPTIONS)? {
                        s.options = self.generic_options(true)?;
                    }
                } else {
                    s.options = self.generic_options(true)?;
                }
                Ok(Stmt::AlterForeignServer(Box::new(s)))
            }
            T::Kw(K::PROCEDURAL | K::LANGUAGE) => {
                if self.eat_kw(K::PROCEDURAL)? {
                    self.expect_kw(K::LANGUAGE)?;
                } else {
                    self.skip()?;
                }
                let name = self.name()?;
                self.alter_tail(O::Language, Target::Object(Node::String(name)), "RO")
            }
            T::Kw(K::LARGE_P) => {
                self.skip()?;
                self.expect_kw(K::OBJECT_P)?;
                let n = self.numeric_only_value()?;
                self.alter_tail(O::Largeobject, Target::Object(n), "O")
            }
            T::Kw(K::SCHEMA) => {
                self.skip()?;
                let name = self.name()?;
                if self.kw(K::RENAME)? {
                    self.skip()?;
                    self.expect_kw(K::TO)?;
                    let newname = self.name()?;
                    return Ok(clear_object(rename(
                        O::Schema,
                        Target::Object(Node::Integer(0)),
                        Some(name),
                        newname,
                    )));
                }
                self.alter_tail(O::Schema, Target::Object(Node::String(name)), "O")
            }
            T::Kw(K::TABLESPACE) => {
                self.skip()?;
                let name = self.name()?;
                match self.tok()? {
                    T::Kw(K::RENAME) => {
                        self.skip()?;
                        self.expect_kw(K::TO)?;
                        let newname = self.name()?;
                        Ok(clear_object(rename(
                            O::Tablespace,
                            Target::Object(Node::Integer(0)),
                            Some(name),
                            newname,
                        )))
                    }
                    T::Kw(k @ (K::SET | K::RESET)) => {
                        self.skip()?;
                        let options = self.reloptions()?;
                        Ok(Stmt::AlterTableSpaceOptions(Box::new(
                            AlterTableSpaceOptionsStmt {
                                tablespacename: name,
                                options,
                                is_reset: k == K::RESET,
                            },
                        )))
                    }
                    _ => self.alter_tail(O::Tablespace, Target::Object(Node::String(name)), "O"),
                }
            }
            T::Kw(K::EVENT) => {
                self.skip()?;
                self.expect_kw(K::TRIGGER)?;
                let name = self.name()?;
                if matches!(self.tok()?, T::Kw(K::RENAME | K::OWNER)) {
                    return self.alter_tail(
                        O::EventTrigger,
                        Target::Object(Node::String(name)),
                        "RO",
                    );
                }
                self.alter_event_trig_rest(name)
            }
            T::Kw(K::POLICY) => {
                self.skip()?;
                self.alter_policy_stmt()
            }
            T::Kw(k @ (K::RULE | K::TRIGGER)) => {
                self.skip()?;
                let name = self.name()?;
                self.expect_kw(K::ON)?;
                let relation = self.qualified_name()?;
                if k == K::TRIGGER && self.is_depends()? {
                    return self.depends_tail(
                        O::Trigger,
                        Some(relation),
                        Some(Node::List(vec![Node::String(name)])),
                    );
                }
                self.expect_kw(K::RENAME)?;
                self.expect_kw(K::TO)?;
                let newname = self.name()?;
                let o = if k == K::RULE { O::Rule } else { O::Trigger };
                Ok(rename(
                    o,
                    Target::Relation(relation, false),
                    Some(name),
                    newname,
                ))
            }
            T::Kw(K::PUBLICATION) => {
                self.skip()?;
                let name = self.name()?;
                if matches!(self.tok()?, T::Kw(K::RENAME | K::OWNER)) {
                    return self.alter_tail(
                        O::Publication,
                        Target::Object(Node::String(name)),
                        "RO",
                    );
                }
                self.alter_publication_rest(name)
            }
            T::Kw(K::SUBSCRIPTION) => {
                self.skip()?;
                let name = self.name()?;
                if matches!(self.tok()?, T::Kw(K::RENAME | K::OWNER)) {
                    return self.alter_tail(
                        O::Subscription,
                        Target::Object(Node::String(name)),
                        "RO",
                    );
                }
                self.alter_subscription_rest(name, alter_loc)
            }
            T::Kw(K::SYSTEM_P) => {
                self.skip()?;
                let setstmt = if self.eat_kw(K::SET)? {
                    self.generic_set()?
                } else {
                    self.expect_kw(K::RESET)?;
                    self.generic_reset()?
                };
                Ok(Stmt::AlterSystem(Box::new(AlterSystemStmt { setstmt })))
            }
            T::Kw(K::DEFAULT) => {
                self.skip()?;
                self.expect_kw(K::PRIVILEGES)?;
                self.alter_default_privileges_stmt()
            }
            _ => self.syntax_error(),
        }
    }

    /// set_statistics_value: SignedIconst | DEFAULT
    fn set_statistics_value(&mut self) -> Result<Option<Node>> {
        if self.eat_kw(K::DEFAULT)? {
            return Ok(None);
        }
        Ok(Some(Node::Integer(self.signed_iconst()?)))
    }

    /// AlterFunctionStmt after the signature.
    fn alter_function_rest(&mut self, objtype: ObjectType, func: ObjectWithArgs) -> Result<Stmt> {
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

    /// ALTER TABLE / INDEX / SEQUENCE / VIEW / MATERIALIZED VIEW / FOREIGN TABLE.
    fn alter_relation(&mut self, objtype: ObjectType) -> Result<Stmt> {
        use ObjectType as O;
        if self.kw(K::ALL)? && matches!(objtype, O::Table | O::Index | O::Matview) {
            // AlterTableMoveAllStmt
            self.skip()?;
            self.expect_kw(K::IN_P)?;
            self.expect_kw(K::TABLESPACE)?;
            let orig = self.name()?;
            let roles = if self.eat_kw(K::OWNED)? {
                self.expect_kw(K::BY)?;
                self.role_list()?
            } else {
                Vec::new()
            };
            self.expect_kw(K::SET)?;
            self.expect_kw(K::TABLESPACE)?;
            let new = self.name()?;
            let nowait = self.eat_kw(K::NOWAIT)?;
            return Ok(Stmt::AlterTableMoveAll(Box::new(AlterTableMoveAllStmt {
                orig_tablespacename: orig,
                objtype,
                roles,
                new_tablespacename: new,
                nowait,
            })));
        }
        let missing_ok = self.opt_if_exists()?;
        let relation = if matches!(objtype, O::Table | O::ForeignTable) {
            self.relation_expr()?
        } else {
            self.qualified_name()?
        };
        // RENAME
        if self.kw(K::RENAME)? {
            self.skip()?;
            if self.eat_kw(K::TO)? {
                let newname = self.name()?;
                return Ok(rename(
                    objtype,
                    Target::Relation(relation, missing_ok),
                    None,
                    newname,
                ));
            }
            if objtype == O::Table && self.kw(K::CONSTRAINT)? {
                self.skip()?;
                let sub = self.name()?;
                self.expect_kw(K::TO)?;
                let newname = self.name()?;
                return Ok(rename(
                    O::Tabconstraint,
                    Target::Relation(relation, missing_ok),
                    Some(sub),
                    newname,
                ));
            }
            if matches!(objtype, O::Index | O::Sequence) {
                return self.syntax_error();
            }
            // RENAME opt_column name TO name; COLUMN may itself be the name.
            if self.kw(K::COLUMN)? {
                self.skip()?;
            }
            let sub = self.name()?;
            self.expect_kw(K::TO)?;
            let newname = self.name()?;
            let mut s = rename(
                O::Column,
                Target::Relation(relation, missing_ok),
                Some(sub),
                newname,
            );
            if let Stmt::Rename(r) = &mut s {
                r.relation_type = objtype;
            }
            return Ok(s);
        }
        if self.kw2(K::SET, K::SCHEMA)? && objtype != O::Index {
            return self.alter_tail(objtype, Target::Relation(relation, missing_ok), "S");
        }
        if matches!(objtype, O::Index | O::Matview) && !missing_ok && self.is_depends()? {
            return self.depends_tail(objtype, Some(relation), None);
        }
        // partition_cmd / index_partition_cmd
        if matches!(objtype, O::Table | O::Index)
            && matches!(self.tok()?, T::Kw(K::ATTACH | K::DETACH))
            && !(objtype == O::Index && self.kw(K::DETACH)?)
            && !(objtype == O::Index && missing_ok)
        {
            let cmd = self.partition_cmd(objtype == O::Index)?;
            return Ok(Stmt::AlterTable(Box::new(AlterTableStmt {
                relation,
                cmds: vec![cmd],
                objtype,
                missing_ok,
            })));
        }
        if objtype == O::Sequence && self.starts_seq_opt_elem()? {
            let options = self.seq_opt_list()?;
            return Ok(Stmt::AlterSeq(Box::new(AlterSeqStmt {
                sequence: relation,
                options,
                for_identity: false,
                missing_ok,
            })));
        }
        let mut cmds = vec![self.alter_table_cmd()?];
        while self.eat(T::Ch(','))? {
            cmds.push(self.alter_table_cmd()?);
        }
        Ok(Stmt::AlterTable(Box::new(AlterTableStmt {
            relation,
            cmds,
            objtype,
            missing_ok,
        })))
    }

    fn starts_seq_opt_elem(&mut self) -> Result<bool> {
        Ok(match self.tok()? {
            T::Kw(
                K::AS
                | K::CACHE
                | K::CYCLE
                | K::INCREMENT
                | K::LOGGED
                | K::UNLOGGED
                | K::MAXVALUE
                | K::MINVALUE
                | K::OWNED
                | K::SEQUENCE
                | K::START
                | K::RESTART,
            ) => true,
            T::Kw(K::NO) => matches!(self.tok_n(1)?, T::Kw(K::CYCLE | K::MAXVALUE | K::MINVALUE)),
            _ => false,
        })
    }

    /// partition_cmd / index_partition_cmd
    fn partition_cmd(&mut self, index: bool) -> Result<AlterTableCmd> {
        let attach = self.next()?.kind == TokenKind::Keyword(K::ATTACH);
        self.expect_kw(K::PARTITION)?;
        let name = self.qualified_name()?;
        let (subtype, bound, concurrent) = if attach {
            let bound = if index {
                None
            } else {
                Some(self.partition_bound_spec()?)
            };
            (AlterTableType::AttachPartition, bound, false)
        } else if self.eat_kw(K::FINALIZE)? {
            (AlterTableType::DetachPartitionFinalize, None, false)
        } else {
            let c = self.eat_kw(K::CONCURRENTLY)?;
            (AlterTableType::DetachPartition, None, c)
        };
        Ok(AlterTableCmd {
            subtype,
            def: Some(Node::PartitionCmd(Box::new(PartitionCmd {
                name,
                bound,
                concurrent,
            }))),
            ..AlterTableCmd::default()
        })
    }

    /// alter_table_cmd
    fn alter_table_cmd(&mut self) -> Result<AlterTableCmd> {
        use AlterTableType as A;
        let cmd = |subtype| AlterTableCmd {
            subtype,
            ..AlterTableCmd::default()
        };
        let named = |subtype, name| AlterTableCmd {
            subtype,
            name: Some(name),
            ..AlterTableCmd::default()
        };
        let n = self.tok_n(1)?;
        match self.tok()? {
            T::Kw(K::ADD_P) => {
                self.skip()?;
                if self.tok()? == T::Kw(K::COLUMN) {
                    self.skip()?;
                } else if self.starts_alter_table_constraint()? {
                    let c = self.table_constraint()?;
                    let mut x = cmd(A::AddConstraint);
                    x.def = Some(Node::Constraint(Box::new(c)));
                    return Ok(x);
                }
                let missing_ok = self.opt_if_not_exists()?;
                let c = self.column_def()?;
                let mut x = cmd(A::AddColumn);
                x.def = Some(Node::ColumnDef(Box::new(c)));
                x.missing_ok = missing_ok;
                Ok(x)
            }
            T::Kw(K::ALTER) if n == T::Kw(K::CONSTRAINT) => {
                self.skip()?;
                self.skip()?;
                let conname = self.name()?;
                let mut c = ATAlterConstraint {
                    conname,
                    ..ATAlterConstraint::default()
                };
                if self.kw(K::INHERIT)? {
                    self.skip()?;
                    c.alter_inheritability = true;
                    c.noinherit = false;
                } else {
                    let (bits, bl) = self.constraint_attribute_spec()?;
                    if bits & (0x40 | 0x80) != 0 {
                        c.alter_enforceability = true;
                    }
                    if bits & (0x01 | 0x02 | 0x04 | 0x08) != 0 {
                        c.alter_deferrability = true;
                    }
                    if bits & 0x20 != 0 {
                        c.alter_inheritability = true;
                    }
                    if bits & 0x10 != 0 {
                        return Err(errors::error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "constraints cannot be altered to be NOT VALID"
                        )
                        .position(self.pos(bl)));
                    }
                    let (mut d, mut i, mut e, mut ni) = (false, false, false, false);
                    self.process_cas_bits(
                        bits,
                        bl,
                        "FOREIGN KEY",
                        ddl::CasTargets {
                            deferrable: Some(&mut d),
                            initdeferred: Some(&mut i),
                            is_enforced: Some(&mut e),
                            no_inherit: Some(&mut ni),
                            ..ddl::CasTargets::default()
                        },
                    )?;
                    (c.deferrable, c.initdeferred, c.is_enforced, c.noinherit) = (d, i, e, ni);
                }
                let mut x = cmd(A::AlterConstraint);
                x.def = Some(Node::ATAlterConstraint(Box::new(c)));
                Ok(x)
            }
            T::Kw(K::ALTER) => {
                self.skip()?;
                self.alter_column_cmd()
            }
            T::Kw(K::DROP) => {
                self.skip()?;
                if self.eat_kw(K::CONSTRAINT)? {
                    let missing_ok = self.opt_if_exists()?;
                    let name = self.name()?;
                    let mut x = named(A::DropConstraint, name);
                    x.behavior = self.opt_drop_behavior()?;
                    x.missing_ok = missing_ok;
                    return Ok(x);
                }
                // DROP opt_column [IF EXISTS] ColId; COLUMN may be the name.
                if self.kw(K::COLUMN)? {
                    self.skip()?;
                }
                let missing_ok = self.opt_if_exists()?;
                let name = self.col_id()?;
                let mut x = named(A::DropColumn, name);
                x.behavior = self.opt_drop_behavior()?;
                x.missing_ok = missing_ok;
                Ok(x)
            }
            T::Kw(K::VALIDATE) => {
                self.skip()?;
                self.expect_kw(K::CONSTRAINT)?;
                Ok(named(A::ValidateConstraint, self.name()?))
            }
            T::Kw(K::SET) => {
                self.skip()?;
                match self.tok()? {
                    T::Kw(K::WITHOUT) | T::WithoutLa => {
                        self.skip()?;
                        if self.eat_kw(K::OIDS)? {
                            return Ok(cmd(A::DropOids));
                        }
                        self.expect_kw(K::CLUSTER)?;
                        Ok(cmd(A::DropCluster))
                    }
                    T::Kw(K::LOGGED) => {
                        self.skip()?;
                        Ok(cmd(A::SetLogged))
                    }
                    T::Kw(K::UNLOGGED) => {
                        self.skip()?;
                        Ok(cmd(A::SetUnLogged))
                    }
                    T::Kw(K::ACCESS) => {
                        self.skip()?;
                        self.expect_kw(K::METHOD)?;
                        let mut x = cmd(A::SetAccessMethod);
                        x.name = if self.eat_kw(K::DEFAULT)? {
                            None
                        } else {
                            Some(self.col_id()?)
                        };
                        Ok(x)
                    }
                    T::Kw(K::TABLESPACE) => {
                        self.skip()?;
                        Ok(named(A::SetTableSpace, self.name()?))
                    }
                    _ => {
                        let o = self.reloptions()?;
                        let mut x = cmd(A::SetRelOptions);
                        x.def = Some(common::defelems_node(o));
                        Ok(x)
                    }
                }
            }
            T::Kw(K::RESET) => {
                self.skip()?;
                let o = self.reloptions()?;
                let mut x = cmd(A::ResetRelOptions);
                x.def = Some(common::defelems_node(o));
                Ok(x)
            }
            T::Kw(K::CLUSTER) => {
                self.skip()?;
                self.expect_kw(K::ON)?;
                Ok(named(A::ClusterOn, self.name()?))
            }
            T::Kw(k @ (K::ENABLE_P | K::DISABLE_P)) => {
                self.skip()?;
                let enable = k == K::ENABLE_P;
                let mode = match self.tok()? {
                    T::Kw(m @ (K::ALWAYS | K::REPLICA)) if enable => {
                        self.skip()?;
                        Some(m)
                    }
                    _ => None,
                };
                if mode.is_none() && self.kw(K::ROW)? {
                    self.skip()?;
                    self.expect_kw(K::LEVEL)?;
                    self.expect_kw(K::SECURITY)?;
                    return Ok(cmd(if enable {
                        A::EnableRowSecurity
                    } else {
                        A::DisableRowSecurity
                    }));
                }
                if self.eat_kw(K::RULE)? {
                    let st = match (enable, mode) {
                        (true, None) => A::EnableRule,
                        (true, Some(K::ALWAYS)) => A::EnableAlwaysRule,
                        (true, Some(_)) => A::EnableReplicaRule,
                        (false, _) => A::DisableRule,
                    };
                    return Ok(named(st, self.name()?));
                }
                self.expect_kw(K::TRIGGER)?;
                if mode.is_none() && matches!(self.tok()?, T::Kw(K::ALL | K::USER)) {
                    let all = self.next()?.kind == TokenKind::Keyword(K::ALL);
                    return Ok(cmd(match (enable, all) {
                        (true, true) => A::EnableTrigAll,
                        (true, false) => A::EnableTrigUser,
                        (false, true) => A::DisableTrigAll,
                        (false, false) => A::DisableTrigUser,
                    }));
                }
                let st = match (enable, mode) {
                    (true, None) => A::EnableTrig,
                    (true, Some(K::ALWAYS)) => A::EnableAlwaysTrig,
                    (true, Some(_)) => A::EnableReplicaTrig,
                    (false, _) => A::DisableTrig,
                };
                Ok(named(st, self.name()?))
            }
            T::Kw(K::INHERIT) => {
                self.skip()?;
                let mut x = cmd(A::AddInherit);
                x.def = Some(Node::RangeVar(Box::new(self.qualified_name()?)));
                Ok(x)
            }
            T::Kw(K::NO) => {
                self.skip()?;
                if self.eat_kw(K::INHERIT)? {
                    let mut x = cmd(A::DropInherit);
                    x.def = Some(Node::RangeVar(Box::new(self.qualified_name()?)));
                    return Ok(x);
                }
                self.expect_kw(K::FORCE)?;
                self.expect_kw(K::ROW)?;
                self.expect_kw(K::LEVEL)?;
                self.expect_kw(K::SECURITY)?;
                Ok(cmd(A::NoForceRowSecurity))
            }
            T::Kw(K::FORCE) => {
                self.skip()?;
                self.expect_kw(K::ROW)?;
                self.expect_kw(K::LEVEL)?;
                self.expect_kw(K::SECURITY)?;
                Ok(cmd(A::ForceRowSecurity))
            }
            T::Kw(K::OF) => {
                self.skip()?;
                let location = self.loc()?;
                let names = self.any_name()?;
                let mut x = cmd(A::AddOf);
                x.def = Some(Node::TypeName(Box::new(TypeName {
                    names,
                    location,
                    ..TypeName::default()
                })));
                Ok(x)
            }
            T::Kw(K::NOT) => {
                self.skip()?;
                self.expect_kw(K::OF)?;
                Ok(cmd(A::DropOf))
            }
            T::Kw(K::OWNER) => {
                self.skip()?;
                self.expect_kw(K::TO)?;
                let mut x = cmd(A::ChangeOwner);
                x.newowner = Some(self.role_spec()?);
                Ok(x)
            }
            T::Kw(K::REPLICA) => {
                self.skip()?;
                self.expect_kw(K::IDENTITY_P)?;
                let (identity_type, name) = match self.tok()? {
                    T::Kw(K::NOTHING) => (REPLICA_IDENTITY_NOTHING, None),
                    T::Kw(K::FULL) => (REPLICA_IDENTITY_FULL, None),
                    T::Kw(K::DEFAULT) => (REPLICA_IDENTITY_DEFAULT, None),
                    T::Kw(K::USING) => {
                        self.skip()?;
                        self.expect_kw(K::INDEX)?;
                        (REPLICA_IDENTITY_INDEX, Some(self.name()?))
                    }
                    _ => return self.syntax_error(),
                };
                if identity_type != REPLICA_IDENTITY_INDEX {
                    self.skip()?;
                }
                let mut x = cmd(A::ReplicaIdentity);
                x.def = Some(Node::ReplicaIdentityStmt(ReplicaIdentityStmt {
                    identity_type,
                    name,
                }));
                Ok(x)
            }
            T::Kw(K::OPTIONS) => {
                let o = self.generic_options(true)?;
                let mut x = cmd(A::GenericOptions);
                x.def = Some(common::defelems_node(o));
                Ok(x)
            }
            _ => self.syntax_error(),
        }
    }

    /// After ADD: does a TableConstraint start here?
    fn starts_alter_table_constraint(&mut self) -> Result<bool> {
        Ok(match self.tok()? {
            T::Kw(K::CONSTRAINT | K::CHECK | K::UNIQUE | K::PRIMARY | K::FOREIGN | K::NOT) => true,
            T::Kw(K::EXCLUDE) => matches!(self.tok_n(1)?, T::Ch('(') | T::Kw(K::USING)),
            _ => false,
        })
    }

    /// `ALTER opt_column ColId ...` / `ALTER opt_column Iconst SET STATISTICS ...`
    fn alter_column_cmd(&mut self) -> Result<AlterTableCmd> {
        use AlterTableType as A;
        // COLUMN may itself be the column name.
        if self.kw(K::COLUMN)? {
            self.skip()?;
        }
        if let T::IConst(num) = self.tok()? {
            let nloc = self.skip()?;
            self.expect_kw(K::SET)?;
            self.expect_kw(K::STATISTICS)?;
            let def = self.set_statistics_value()?;
            if num <= 0 || num > i32::from(i16::MAX) {
                return Err(errors::error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "column number must be in range from 1 to %d",
                    i32::from(i16::MAX)
                )
                .position(self.pos(nloc)));
            }
            return Ok(AlterTableCmd {
                subtype: A::SetStatistics,
                num: num as i16,
                def,
                ..AlterTableCmd::default()
            });
        }
        let (name, nloc) = self.col_id_loc()?;
        let mut x = AlterTableCmd {
            name: Some(name),
            ..AlterTableCmd::default()
        };
        let n = self.tok_n(1)?;
        match self.tok()? {
            T::Kw(K::SET) => match n {
                T::Kw(K::DEFAULT) => {
                    self.skip()?;
                    self.skip()?;
                    x.subtype = A::ColumnDefault;
                    x.def = Some(self.a_expr()?);
                }
                T::Kw(K::NOT) => {
                    self.skip()?;
                    self.skip()?;
                    self.expect_kw(K::NULL_P)?;
                    x.subtype = A::SetNotNull;
                }
                T::Kw(K::EXPRESSION) => {
                    self.skip()?;
                    self.skip()?;
                    self.expect_kw(K::AS)?;
                    x.subtype = A::SetExpression;
                    x.def = Some(self.paren_a_expr()?);
                }
                T::Kw(K::STATISTICS) => {
                    self.skip()?;
                    self.skip()?;
                    x.subtype = A::SetStatistics;
                    x.def = self.set_statistics_value()?;
                }
                T::Ch('(') => {
                    self.skip()?;
                    x.subtype = A::SetOptions;
                    x.def = Some(common::defelems_node(self.reloptions()?));
                }
                T::Kw(k @ (K::STORAGE | K::COMPRESSION)) => {
                    self.skip()?;
                    self.skip()?;
                    x.subtype = if k == K::STORAGE {
                        A::SetStorage
                    } else {
                        A::SetCompression
                    };
                    let s = if self.eat_kw(K::DEFAULT)? {
                        "default".to_owned()
                    } else {
                        self.col_id()?
                    };
                    x.def = Some(Node::String(s));
                }
                T::Kw(K::DATA_P) => {
                    self.skip()?;
                    self.skip()?;
                    self.expect_kw(K::TYPE_P)?;
                    return self.alter_column_type(x, nloc);
                }
                _ => return self.alter_identity_options(x),
            },
            T::Kw(K::RESET) => {
                self.skip()?;
                x.subtype = A::ResetOptions;
                x.def = Some(common::defelems_node(self.reloptions()?));
            }
            T::Kw(K::RESTART) => return self.alter_identity_options(x),
            T::Kw(K::TYPE_P) => {
                self.skip()?;
                return self.alter_column_type(x, nloc);
            }
            T::Kw(K::DROP) => {
                self.skip()?;
                match self.tok()? {
                    T::Kw(K::DEFAULT) => {
                        self.skip()?;
                        x.subtype = A::ColumnDefault;
                    }
                    T::Kw(K::NOT) => {
                        self.skip()?;
                        self.expect_kw(K::NULL_P)?;
                        x.subtype = A::DropNotNull;
                    }
                    T::Kw(K::EXPRESSION) => {
                        self.skip()?;
                        x.subtype = A::DropExpression;
                        x.missing_ok = self.opt_if_exists()?;
                    }
                    T::Kw(K::IDENTITY_P) => {
                        self.skip()?;
                        x.subtype = A::DropIdentity;
                        x.missing_ok = self.opt_if_exists()?;
                    }
                    _ => return self.syntax_error(),
                }
            }
            T::Kw(K::ADD_P) => {
                self.skip()?;
                let cloc = self.expect_kw(K::GENERATED)?;
                let when = self.generated_when()?;
                self.expect_kw(K::AS)?;
                self.expect_kw(K::IDENTITY_P)?;
                let options = if self.eat(T::Ch('('))? {
                    let v = self.seq_opt_list()?;
                    self.expect(T::Ch(')'))?;
                    v
                } else {
                    Vec::new()
                };
                x.subtype = A::AddIdentity;
                x.def = Some(Node::Constraint(Box::new(Constraint {
                    contype: ConstrType::Identity,
                    generated_when: when,
                    options,
                    location: cloc,
                    ..Constraint::default()
                })));
            }
            T::Kw(K::OPTIONS) => {
                x.subtype = A::AlterColumnGenericOptions;
                x.def = Some(common::defelems_node(self.generic_options(true)?));
            }
            _ => return self.syntax_error(),
        }
        Ok(x)
    }

    /// `[SET DATA] TYPE Typename opt_collate_clause alter_using` (after TYPE).
    fn alter_column_type(&mut self, mut x: AlterTableCmd, nloc: Loc) -> Result<AlterTableCmd> {
        let type_name = self.typename()?;
        let coll_clause = self.opt_collate_clause()?;
        let raw_default = if self.eat_kw(K::USING)? {
            Some(self.a_expr()?)
        } else {
            None
        };
        x.subtype = AlterTableType::AlterColumnType;
        x.def = Some(Node::ColumnDef(Box::new(ColumnDef {
            type_name,
            coll_clause,
            raw_default,
            location: nloc,
            ..ColumnDef::default()
        })));
        Ok(x)
    }

    /// alter_identity_column_option_list
    fn alter_identity_options(&mut self, mut x: AlterTableCmd) -> Result<AlterTableCmd> {
        let mut v = Vec::new();
        loop {
            let loc = self.loc()?;
            match self.tok()? {
                T::Kw(K::RESTART) => {
                    self.skip()?;
                    if matches!(self.tok()?, T::Kw(K::WITH) | T::WithLa)
                        || self.starts_numeric_loose()?
                    {
                        self.opt_with()?;
                        let n = self.numeric_only_value()?;
                        v.push(defelem("restart", Some(n), loc));
                    } else {
                        v.push(defelem("restart", None, loc));
                    }
                }
                T::Kw(K::SET) => {
                    self.skip()?;
                    if self.eat_kw(K::GENERATED)? {
                        let w = self.generated_when()?;
                        v.push(defelem("generated", Some(Node::Integer(i32::from(w))), loc));
                    } else {
                        let eloc = self.loc()?;
                        let Some(d) = self.seq_opt_elem()? else {
                            return self.syntax_error();
                        };
                        if matches!(d.defname.as_str(), "as" | "restart" | "owned_by") {
                            return Err(errors::error!(
                                sqlstate::SYNTAX_ERROR,
                                "sequence option \"%s\" not supported here",
                                d.defname
                            )
                            .position(self.pos(eloc)));
                        }
                        v.push(d);
                    }
                }
                _ if v.is_empty() => return self.syntax_error(),
                _ => break,
            }
        }
        x.subtype = AlterTableType::SetIdentity;
        x.def = Some(common::defelems_node(v));
        Ok(x)
    }

    /// ALTER TYPE ...
    fn alter_type_stmt(&mut self) -> Result<Stmt> {
        use AlterTableType as A;
        use ObjectType as O;
        let nloc = self.loc()?;
        let name = self.any_name()?;
        let n = self.tok_n(1)?;
        match (self.tok()?, n) {
            (T::Kw(K::ADD_P), T::Kw(K::VALUE_P)) => {
                self.skip()?;
                self.skip()?;
                let skip_if = if self.kw_then(K::IF_P, K::NOT)? {
                    self.expect_kw(K::EXISTS)?;
                    true
                } else {
                    false
                };
                let new_val = self.sconst()?.0;
                let (neighbor, after) = if self.eat_kw(K::BEFORE)? {
                    (Some(self.sconst()?.0), false)
                } else if self.eat_kw(K::AFTER)? {
                    (Some(self.sconst()?.0), true)
                } else {
                    (None, true)
                };
                Ok(Stmt::AlterEnum(Box::new(AlterEnumStmt {
                    type_name: name,
                    old_val: None,
                    new_val,
                    new_val_neighbor: neighbor,
                    new_val_is_after: after,
                    skip_if_new_val_exists: skip_if,
                })))
            }
            (T::Kw(K::RENAME), T::Kw(K::VALUE_P)) => {
                self.skip()?;
                self.skip()?;
                let old = self.sconst()?.0;
                self.expect_kw(K::TO)?;
                let new_val = self.sconst()?.0;
                Ok(Stmt::AlterEnum(Box::new(AlterEnumStmt {
                    type_name: name,
                    old_val: Some(old),
                    new_val,
                    new_val_neighbor: None,
                    new_val_is_after: false,
                    skip_if_new_val_exists: false,
                })))
            }
            (T::Kw(K::DROP), T::Kw(K::VALUE_P)) => {
                let loc = self.loc()?;
                self.skip()?;
                self.skip()?;
                self.sconst()?;
                Err(errors::error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "dropping an enum value is not implemented"
                )
                .position(self.pos(loc)))
            }
            (T::Kw(K::RENAME), T::Kw(K::ATTRIBUTE)) => {
                self.skip()?;
                self.skip()?;
                let sub = self.name()?;
                self.expect_kw(K::TO)?;
                let newname = self.name()?;
                let behavior = self.opt_drop_behavior()?;
                let relation = self.range_var_from_any_name(name, nloc)?;
                Ok(Stmt::Rename(Box::new(RenameStmt {
                    rename_type: O::Attribute,
                    relation_type: O::Type,
                    relation: Some(relation),
                    object: None,
                    subname: Some(sub),
                    newname,
                    behavior,
                    missing_ok: false,
                })))
            }
            (T::Kw(K::SET), T::Ch('(')) => {
                self.skip()?;
                let options = self.operator_def_list()?;
                Ok(Stmt::AlterType(Box::new(AlterTypeStmt {
                    type_name: name,
                    options,
                })))
            }
            (T::Kw(K::RENAME | K::OWNER), _) | (T::Kw(K::SET), _) => {
                self.alter_tail(O::Type, Target::Object(names_node(name)), "RSO")
            }
            _ => {
                let mut cmds = Vec::new();
                loop {
                    let x = match self.tok()? {
                        T::Kw(K::ADD_P) => {
                            self.skip()?;
                            self.expect_kw(K::ATTRIBUTE)?;
                            let c = self.table_func_element()?;
                            AlterTableCmd {
                                subtype: A::AddColumn,
                                def: Some(Node::ColumnDef(Box::new(c))),
                                behavior: self.opt_drop_behavior()?,
                                ..AlterTableCmd::default()
                            }
                        }
                        T::Kw(K::DROP) => {
                            self.skip()?;
                            self.expect_kw(K::ATTRIBUTE)?;
                            let missing_ok = self.opt_if_exists()?;
                            let n = self.col_id()?;
                            AlterTableCmd {
                                subtype: A::DropColumn,
                                name: Some(n),
                                behavior: self.opt_drop_behavior()?,
                                missing_ok,
                                ..AlterTableCmd::default()
                            }
                        }
                        T::Kw(K::ALTER) => {
                            self.skip()?;
                            self.expect_kw(K::ATTRIBUTE)?;
                            let (n, cloc) = self.col_id_loc()?;
                            if self.eat_kw(K::SET)? {
                                self.expect_kw(K::DATA_P)?;
                            }
                            self.expect_kw(K::TYPE_P)?;
                            let type_name = self.typename()?;
                            let coll_clause = self.opt_collate_clause()?;
                            AlterTableCmd {
                                subtype: A::AlterColumnType,
                                name: Some(n),
                                def: Some(Node::ColumnDef(Box::new(ColumnDef {
                                    type_name,
                                    coll_clause,
                                    location: cloc,
                                    ..ColumnDef::default()
                                }))),
                                behavior: self.opt_drop_behavior()?,
                                ..AlterTableCmd::default()
                            }
                        }
                        _ => return self.syntax_error(),
                    };
                    cmds.push(x);
                    if !self.eat(T::Ch(','))? {
                        break;
                    }
                }
                let relation = self.range_var_from_any_name(name, nloc)?;
                Ok(Stmt::AlterTable(Box::new(AlterTableStmt {
                    relation,
                    cmds,
                    objtype: O::Type,
                    missing_ok: false,
                })))
            }
        }
    }

    /// operator_def_list in parentheses
    fn operator_def_list(&mut self) -> Result<Vec<DefElem>> {
        self.expect(T::Ch('('))?;
        let mut v = Vec::new();
        loop {
            let loc = self.loc()?;
            let name = self.col_label()?;
            let arg = if self.eat(T::Ch('='))? {
                if self.eat_kw(K::NONE)? {
                    None
                } else {
                    Some(self.def_arg()?)
                }
            } else {
                None
            };
            v.push(defelem(&name, arg, loc));
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// ALTER OPERATOR ...
    fn alter_operator_stmt(&mut self) -> Result<Stmt> {
        use ObjectType as O;
        match self.tok()? {
            T::Kw(k @ (K::CLASS | K::FAMILY)) if self.tok_n(1)? != T::Ch('.') => {
                self.skip()?;
                let name = self.any_name()?;
                self.expect_kw(K::USING)?;
                let amname = self.name()?;
                if k == K::FAMILY && matches!(self.tok()?, T::Kw(K::ADD_P | K::DROP)) {
                    let is_drop = self.next()?.kind == TokenKind::Keyword(K::DROP);
                    let items = if is_drop {
                        let mut v = Vec::new();
                        loop {
                            let itemtype = match self.tok()? {
                                T::Kw(K::OPERATOR) => OPCLASS_ITEM_OPERATOR,
                                T::Kw(K::FUNCTION) => OPCLASS_ITEM_FUNCTION,
                                _ => return self.syntax_error(),
                            };
                            self.skip()?;
                            let (number, _) = self.iconst()?;
                            self.expect(T::Ch('('))?;
                            let class_args = self.type_name_list()?;
                            self.expect(T::Ch(')'))?;
                            v.push(CreateOpClassItem {
                                itemtype,
                                number,
                                class_args,
                                ..CreateOpClassItem::default()
                            });
                            if !self.eat(T::Ch(','))? {
                                break;
                            }
                        }
                        v
                    } else {
                        self.opclass_item_list()?
                    };
                    return Ok(Stmt::AlterOpFamily(Box::new(AlterOpFamilyStmt {
                        opfamilyname: name,
                        amname,
                        is_drop,
                        items,
                    })));
                }
                let mut v = vec![amname];
                v.extend(name);
                let o = if k == K::CLASS {
                    O::Opclass
                } else {
                    O::Opfamily
                };
                self.alter_tail(o, Target::Object(names_node(v)), "RSO")
            }
            _ => {
                let op = self.operator_with_argtypes()?;
                if self.kw2(K::SET, K::SCHEMA)? || self.kw(K::OWNER)? {
                    return self.alter_tail(O::Operator, Target::Object(owa(op)), "SO");
                }
                self.expect_kw(K::SET)?;
                let options = self.operator_def_list()?;
                Ok(Stmt::AlterOperator(Box::new(AlterOperatorStmt {
                    opername: op,
                    options,
                })))
            }
        }
    }

    /// ALTER DOMAIN ...
    fn alter_domain_stmt(&mut self) -> Result<Stmt> {
        use AlterDomainType as D;
        let name = self.any_name()?;
        let n = self.tok_n(1)?;
        let mut s = AlterDomainStmt {
            subtype: D::AlterDefault,
            type_name: name,
            name: None,
            def: None,
            behavior: DropBehavior::Restrict,
            missing_ok: false,
        };
        match (self.tok()?, n) {
            (T::Kw(K::SET), T::Kw(K::DEFAULT)) => {
                self.skip()?;
                self.skip()?;
                s.def = Some(self.a_expr()?);
            }
            (T::Kw(K::DROP), T::Kw(K::DEFAULT)) => {
                self.skip()?;
                self.skip()?;
            }
            (T::Kw(k @ (K::SET | K::DROP)), T::Kw(K::NOT)) => {
                self.skip()?;
                self.skip()?;
                self.expect_kw(K::NULL_P)?;
                s.subtype = if k == K::SET {
                    D::SetNotNull
                } else {
                    D::DropNotNull
                };
            }
            (T::Kw(K::ADD_P), _) => {
                self.skip()?;
                s.subtype = D::AddConstraint;
                s.def = Some(Node::Constraint(Box::new(self.domain_constraint()?)));
            }
            (T::Kw(K::DROP), T::Kw(K::CONSTRAINT)) => {
                self.skip()?;
                self.skip()?;
                s.subtype = D::DropConstraint;
                s.missing_ok = self.opt_if_exists()?;
                s.name = Some(self.name()?);
                s.behavior = self.opt_drop_behavior()?;
            }
            (T::Kw(K::VALIDATE), _) => {
                self.skip()?;
                self.expect_kw(K::CONSTRAINT)?;
                s.subtype = D::ValidateConstraint;
                s.name = Some(self.name()?);
            }
            (T::Kw(K::RENAME), T::Kw(K::CONSTRAINT)) => {
                self.skip()?;
                self.skip()?;
                let sub = self.name()?;
                self.expect_kw(K::TO)?;
                let newname = self.name()?;
                return Ok(rename(
                    ObjectType::Domconstraint,
                    Target::Object(names_node(s.type_name)),
                    Some(sub),
                    newname,
                ));
            }
            (T::Kw(K::DROP), _) => {
                self.skip()?;
                return self.syntax_error();
            }
            (T::Kw(K::RENAME | K::OWNER | K::SET), _) => {
                return self.alter_tail(
                    ObjectType::Domain,
                    Target::Object(names_node(s.type_name)),
                    "RSO",
                );
            }
            _ => return self.syntax_error(),
        }
        Ok(Stmt::AlterDomain(Box::new(s)))
    }

    /// ALTER DATABASE ...
    fn alter_database_stmt(&mut self) -> Result<Stmt> {
        let dbname = self.name()?;
        match (self.tok()?, self.tok_n(1)?) {
            (T::Kw(K::RENAME), _) => {
                self.skip()?;
                self.expect_kw(K::TO)?;
                let newname = self.name()?;
                Ok(clear_object(rename(
                    ObjectType::Database,
                    Target::Object(Node::Integer(0)),
                    Some(dbname),
                    newname,
                )))
            }
            (T::Kw(K::OWNER), T::Kw(K::TO)) => self.alter_tail(
                ObjectType::Database,
                Target::Object(Node::String(dbname)),
                "O",
            ),
            (T::Kw(K::REFRESH), _) => {
                self.skip()?;
                self.expect_kw(K::COLLATION)?;
                self.expect_kw(K::VERSION_P)?;
                Ok(Stmt::AlterDatabaseRefreshColl(Box::new(
                    AlterDatabaseRefreshCollStmt { dbname },
                )))
            }
            (T::Kw(K::SET), T::Kw(K::TABLESPACE)) if is_col_id(self.tok_n(2)?) => {
                self.skip()?;
                self.skip()?;
                let loc = self.loc()?;
                let ts = self.name()?;
                Ok(Stmt::AlterDatabase(Box::new(AlterDatabaseStmt {
                    dbname,
                    options: vec![defelem("tablespace", Some(Node::String(ts)), loc)],
                })))
            }
            (T::Kw(K::SET | K::RESET), _) => {
                let setstmt = self.set_reset_clause(false)?;
                Ok(Stmt::AlterDatabaseSet(Box::new(AlterDatabaseSetStmt {
                    dbname,
                    setstmt,
                })))
            }
            _ => {
                if self.kw(K::WITH)? {
                    self.skip()?;
                }
                let options = self.createdb_opt_list()?;
                Ok(Stmt::AlterDatabase(Box::new(AlterDatabaseStmt {
                    dbname,
                    options,
                })))
            }
        }
    }

    /// ALTER EXTENSION ...
    fn alter_extension_stmt(&mut self) -> Result<Stmt> {
        let extname = self.name()?;
        match self.tok()? {
            T::Kw(K::UPDATE) => {
                self.skip()?;
                let mut options = Vec::new();
                while self.kw(K::TO)? {
                    let loc = self.skip()?;
                    let v = self.non_reserved_word_or_sconst()?.0;
                    options.push(defelem("new_version", Some(Node::String(v)), loc));
                }
                Ok(Stmt::AlterExtension(Box::new(AlterExtensionStmt {
                    extname,
                    options,
                })))
            }
            T::Kw(K::SET) => self.alter_tail(
                ObjectType::Extension,
                Target::Object(Node::String(extname)),
                "S",
            ),
            T::Kw(k @ (K::ADD_P | K::DROP)) => {
                self.skip()?;
                let (objtype, object) = self.object_ref(obj::RefCtx::Extension)?;
                Ok(Stmt::AlterExtensionContents(Box::new(
                    AlterExtensionContentsStmt {
                        extname,
                        action: if k == K::ADD_P { 1 } else { -1 },
                        objtype,
                        object,
                    },
                )))
            }
            _ => self.syntax_error(),
        }
    }

    /// ALTER TEXT SEARCH ...
    fn alter_text_search(&mut self) -> Result<Stmt> {
        use ObjectType as O;
        let o = match self.tok()? {
            T::Kw(K::PARSER) => O::TsParser,
            T::Kw(K::DICTIONARY) => O::TsDictionary,
            T::Kw(K::TEMPLATE) => O::TsTemplate,
            T::Kw(K::CONFIGURATION) => O::TsConfiguration,
            _ => return self.syntax_error(),
        };
        self.skip()?;
        let name = self.any_name()?;
        let owner_ok = matches!(o, O::TsDictionary | O::TsConfiguration);
        if self.kw(K::RENAME)? || self.kw(K::SET)? || (owner_ok && self.kw(K::OWNER)?) {
            let allowed = if owner_ok { "RSO" } else { "RS" };
            return self.alter_tail(o, Target::Object(names_node(name)), allowed);
        }
        match o {
            O::TsDictionary => {
                let options = self.definition()?;
                Ok(Stmt::AlterTSDictionary(Box::new(AlterTSDictionaryStmt {
                    dictname: name,
                    options,
                })))
            }
            O::TsConfiguration => self.alter_ts_configuration(name),
            _ => self.syntax_error(),
        }
    }

    fn alter_ts_configuration(&mut self, cfgname: Vec<String>) -> Result<Stmt> {
        use AlterTSConfigType as C;
        let mut s = AlterTSConfigurationStmt {
            kind: C::AddMapping,
            cfgname,
            tokentype: Vec::new(),
            dicts: Vec::new(),
            override_: false,
            replace: false,
            missing_ok: false,
        };
        let any_with = |p: &mut Self| -> Result<()> {
            if !p.eat_kw(K::WITH)? {
                p.expect(T::WithLa)?;
            }
            Ok(())
        };
        match self.tok()? {
            T::Kw(K::ADD_P) => {
                self.skip()?;
                self.expect_kw(K::MAPPING)?;
                self.expect_kw(K::FOR)?;
                s.tokentype = self.name_list()?;
                any_with(self)?;
                s.dicts = self.any_name_list()?;
            }
            T::Kw(K::ALTER) => {
                self.skip()?;
                self.expect_kw(K::MAPPING)?;
                if self.eat_kw(K::REPLACE)? {
                    s.kind = C::ReplaceDict;
                    s.replace = true;
                    let a = self.any_name()?;
                    any_with(self)?;
                    s.dicts = vec![a, self.any_name()?];
                } else {
                    self.expect_kw(K::FOR)?;
                    s.tokentype = self.name_list()?;
                    if self.eat_kw(K::REPLACE)? {
                        s.kind = C::ReplaceDictForToken;
                        s.replace = true;
                        let a = self.any_name()?;
                        any_with(self)?;
                        s.dicts = vec![a, self.any_name()?];
                    } else {
                        s.kind = C::AlterMappingForToken;
                        s.override_ = true;
                        any_with(self)?;
                        s.dicts = self.any_name_list()?;
                    }
                }
            }
            T::Kw(K::DROP) => {
                self.skip()?;
                self.expect_kw(K::MAPPING)?;
                s.kind = C::DropMapping;
                s.missing_ok = self.kw_then(K::IF_P, K::EXISTS)?;
                self.expect_kw(K::FOR)?;
                s.tokentype = self.name_list()?;
            }
            _ => return self.syntax_error(),
        }
        Ok(Stmt::AlterTSConfiguration(Box::new(s)))
    }
}

/// RenameStmt forms that use `subname` instead of `object`.
fn clear_object(mut s: Stmt) -> Stmt {
    if let Stmt::Rename(r) = &mut s {
        r.object = None;
    }
    s
}
