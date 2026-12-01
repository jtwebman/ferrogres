//! The remaining CREATE statements: triggers, event triggers, rules,
//! policies, access methods, conversions, extensions, foreign data
//! wrappers, servers, foreign tables, user mappings, publications,
//! subscriptions, ASSERTION.

use super::common::{defelem, range_var};
use super::*;
use errors::sqlstate;

fn table(relation: RangeVar, columns: Vec<String>, where_clause: Option<Node>) -> PublicationTable {
    PublicationTable {
        relation,
        where_clause,
        columns,
        except: false,
    }
}

const TRIGGER_FIRES_ON_ORIGIN: u8 = b'O';
const TRIGGER_FIRES_ALWAYS: u8 = b'A';
const TRIGGER_FIRES_ON_REPLICA: u8 = b'R';
const TRIGGER_DISABLED: u8 = b'D';

impl Parser<'_, '_> {
    /// CreateTrigStmt, at TRIGGER (CONSTRAINT already consumed if `constraint`).
    pub(crate) fn create_trig_stmt(&mut self, replace: bool, constraint: bool) -> Result<Stmt> {
        let create_loc = self.create_loc;
        self.expect_kw(K::TRIGGER)?;
        let trigname = self.name()?;
        let timing = if constraint {
            self.expect_kw(K::AFTER)?;
            TRIGGER_TYPE_AFTER
        } else {
            match self.tok()? {
                T::Kw(K::BEFORE) => {
                    self.skip()?;
                    TRIGGER_TYPE_BEFORE
                }
                T::Kw(K::AFTER) => {
                    self.skip()?;
                    TRIGGER_TYPE_AFTER
                }
                _ => {
                    self.expect_kw(K::INSTEAD)?;
                    self.expect_kw(K::OF)?;
                    TRIGGER_TYPE_INSTEAD
                }
            }
        };
        let (events, columns) = self.trigger_events()?;
        self.expect_kw(K::ON)?;
        let relation = self.qualified_name()?;
        let mut s = CreateTrigStmt {
            replace,
            isconstraint: constraint,
            trigname,
            relation,
            funcname: Vec::new(),
            args: Vec::new(),
            row: false,
            timing,
            events,
            columns,
            when_clause: None,
            transition_rels: Vec::new(),
            deferrable: false,
            initdeferred: false,
            constrrel: None,
        };
        let mut cas = None;
        if constraint {
            if self.eat_kw(K::FROM)? {
                s.constrrel = Some(self.qualified_name()?);
            }
            cas = Some(self.constraint_attribute_spec()?);
            self.expect_kw(K::FOR)?;
            self.expect_kw(K::EACH)?;
            self.expect_kw(K::ROW)?;
            s.row = true;
        } else {
            if self.eat_kw(K::REFERENCING)? {
                loop {
                    let is_new = match self.tok()? {
                        T::Kw(K::NEW) => true,
                        T::Kw(K::OLD) => false,
                        _ if !s.transition_rels.is_empty() => break,
                        _ => return self.syntax_error(),
                    };
                    self.skip()?;
                    let is_table = if self.eat_kw(K::TABLE)? {
                        true
                    } else {
                        self.expect_kw(K::ROW)?;
                        false
                    };
                    self.opt_as()?;
                    let name = self.col_id()?;
                    s.transition_rels.push(TriggerTransition {
                        name,
                        is_new,
                        is_table,
                    });
                }
            }
            if self.eat_kw(K::FOR)? {
                self.eat_kw(K::EACH)?;
                s.row = if self.eat_kw(K::ROW)? {
                    true
                } else {
                    self.expect_kw(K::STATEMENT)?;
                    false
                };
            }
        }
        if self.eat_kw(K::WHEN)? {
            s.when_clause = Some(self.paren_a_expr()?);
        }
        self.expect_kw(K::EXECUTE)?;
        if !self.eat_kw(K::FUNCTION)? {
            self.expect_kw(K::PROCEDURE)?;
        }
        s.funcname = self.func_name_list()?;
        self.expect(T::Ch('('))?;
        // TriggerFuncArgs may start empty: `f(, 1)` is valid.
        if self.tok()? != T::Ch(')') {
            let mut first = true;
            loop {
                if first && self.tok()? == T::Ch(',') {
                    first = false;
                    self.skip()?;
                    continue;
                }
                first = false;
                let a = match self.tok()? {
                    T::IConst(i) => {
                        self.skip()?;
                        i.to_string()
                    }
                    T::FConst | T::SConst => sconst_text(self.next()?),
                    _ => self.col_label()?,
                };
                s.args.push(a);
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
        }
        self.expect(T::Ch(')'))?;
        if let Some((bits, bl)) = cas {
            for (bit, what) in [
                (0x10, "NOT VALID"),
                (0x20, "NO INHERIT"),
                (0x40, "NOT ENFORCED"),
            ] {
                if bits & bit != 0 {
                    return Err(errors::error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "constraint triggers cannot be marked %s",
                        what
                    )
                    .position(self.pos(bl)));
                }
            }
            if replace {
                return Err(errors::error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "CREATE OR REPLACE CONSTRAINT TRIGGER is not supported"
                )
                .position(self.pos(create_loc)));
            }
            let (mut d, mut i, mut dummy) = (false, false, false);
            self.process_cas_bits(
                bits,
                bl,
                "TRIGGER",
                ddl::CasTargets {
                    deferrable: Some(&mut d),
                    initdeferred: Some(&mut i),
                    is_enforced: Some(&mut dummy),
                    ..ddl::CasTargets::default()
                },
            )?;
            (s.deferrable, s.initdeferred) = (d, i);
        }
        Ok(Stmt::CreateTrig(Box::new(s)))
    }

    /// TriggerEvents: TriggerOneEvent (OR TriggerOneEvent)*
    fn trigger_events(&mut self) -> Result<(i16, Vec<String>)> {
        let mut events = 0i16;
        let mut columns = Vec::new();
        loop {
            let e = match self.tok()? {
                T::Kw(K::INSERT) => TRIGGER_TYPE_INSERT,
                T::Kw(K::DELETE_P) => TRIGGER_TYPE_DELETE,
                T::Kw(K::UPDATE) => TRIGGER_TYPE_UPDATE,
                T::Kw(K::TRUNCATE) => TRIGGER_TYPE_TRUNCATE,
                _ => return self.syntax_error(),
            };
            let kw = self.next()?;
            if e == TRIGGER_TYPE_UPDATE {
                // UPDATE needs a lookahead (OF?) before it is reduced.
                if self.eat_kw(K::OF)? {
                    columns.extend(self.name_list()?);
                }
                self.tok()?;
            }
            if events & e != 0 {
                // yylloc: the last token bison has read.
                if e != TRIGGER_TYPE_UPDATE {
                    return Err(scanner_yyerror(
                        self.sql(),
                        "duplicate trigger events specified",
                        kw.start,
                        kw.end,
                    ));
                }
                return Err(self.yyerror("duplicate trigger events specified"));
            }
            events |= e;
            if !self.eat_kw(K::OR)? {
                return Ok((events, columns));
            }
        }
    }

    /// CreateEventTrigStmt, at EVENT.
    pub(crate) fn create_event_trig_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::EVENT)?;
        self.expect_kw(K::TRIGGER)?;
        let trigname = self.name()?;
        self.expect_kw(K::ON)?;
        let eventname = self.col_label()?;
        let mut whenclause = Vec::new();
        if self.eat_kw(K::WHEN)? {
            loop {
                let loc = self.loc()?;
                let name = self.col_id()?;
                self.expect_kw(K::IN_P)?;
                self.expect(T::Ch('('))?;
                let mut vals = Vec::new();
                loop {
                    vals.push(Node::String(self.sconst()?.0));
                    if !self.eat(T::Ch(','))? {
                        break;
                    }
                }
                self.expect(T::Ch(')'))?;
                whenclause.push(defelem(&name, Some(Node::List(vals)), loc));
                if !self.eat_kw(K::AND)? {
                    break;
                }
            }
        }
        self.expect_kw(K::EXECUTE)?;
        if !self.eat_kw(K::FUNCTION)? {
            self.expect_kw(K::PROCEDURE)?;
        }
        let funcname = self.func_name_list()?;
        self.expect(T::Ch('('))?;
        self.expect(T::Ch(')'))?;
        Ok(Stmt::CreateEventTrig(Box::new(CreateEventTrigStmt {
            trigname,
            eventname,
            whenclause,
            funcname,
        })))
    }

    /// AlterEventTrigStmt and the RENAME / OWNER forms, after ALTER EVENT TRIGGER name.
    pub(crate) fn alter_event_trig_rest(&mut self, trigname: String) -> Result<Stmt> {
        let tgenabled = match self.tok()? {
            T::Kw(K::ENABLE_P) => {
                self.skip()?;
                if self.eat_kw(K::REPLICA)? {
                    TRIGGER_FIRES_ON_REPLICA
                } else if self.eat_kw(K::ALWAYS)? {
                    TRIGGER_FIRES_ALWAYS
                } else {
                    TRIGGER_FIRES_ON_ORIGIN
                }
            }
            T::Kw(K::DISABLE_P) => {
                self.skip()?;
                TRIGGER_DISABLED
            }
            _ => return self.syntax_error(),
        };
        Ok(Stmt::AlterEventTrig(Box::new(AlterEventTrigStmt {
            trigname,
            tgenabled,
        })))
    }

    /// RuleStmt, at RULE.
    pub(crate) fn rule_stmt(&mut self, replace: bool) -> Result<Stmt> {
        self.expect_kw(K::RULE)?;
        let rulename = self.name()?;
        self.expect_kw(K::AS)?;
        self.expect_kw(K::ON)?;
        let event = match self.tok()? {
            T::Kw(K::SELECT) => CmdType::Select,
            T::Kw(K::UPDATE) => CmdType::Update,
            T::Kw(K::DELETE_P) => CmdType::Delete,
            T::Kw(K::INSERT) => CmdType::Insert,
            _ => return self.syntax_error(),
        };
        self.skip()?;
        self.expect_kw(K::TO)?;
        let relation = self.qualified_name()?;
        let where_clause = self.where_clause()?;
        self.expect_kw(K::DO)?;
        let instead = if self.eat_kw(K::INSTEAD)? {
            true
        } else {
            self.eat_kw(K::ALSO)?;
            false
        };
        let mut actions = Vec::new();
        if self.eat_kw(K::NOTHING)? {
        } else if self.tok()? == T::Ch('(') {
            self.skip()?;
            loop {
                if !matches!(self.tok()?, T::Ch(';' | ')')) {
                    actions.push(self.rule_action_stmt()?);
                }
                if !self.eat(T::Ch(';'))? {
                    break;
                }
            }
            self.expect(T::Ch(')'))?;
        } else {
            actions.push(self.rule_action_stmt()?);
        }
        Ok(Stmt::Rule(Box::new(RuleStmt {
            relation,
            rulename,
            where_clause,
            event,
            instead,
            actions,
            replace,
        })))
    }

    /// RuleActionStmt: SelectStmt | InsertStmt | UpdateStmt | DeleteStmt | NotifyStmt
    fn rule_action_stmt(&mut self) -> Result<Stmt> {
        match self.tok()? {
            T::Kw(K::NOTIFY) => self.misc_stmt(),
            T::Kw(K::MERGE) => self.syntax_error(),
            _ => {
                let s = self.preparable_stmt()?;
                if matches!(s, Stmt::Merge(_)) {
                    return self.syntax_error();
                }
                Ok(s)
            }
        }
    }

    /// CreatePolicyStmt, at POLICY.
    pub(crate) fn create_policy_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::POLICY)?;
        let policy_name = self.name()?;
        self.expect_kw(K::ON)?;
        let table = self.qualified_name()?;
        let mut permissive = true;
        if self.eat_kw(K::AS)? {
            let loc = self.loc()?;
            if self.tok()? != T::Ident {
                return self.syntax_error();
            }
            let s = name_text(self.next()?);
            permissive = match s.as_str() {
                "permissive" => true,
                "restrictive" => false,
                _ => {
                    return Err(errors::error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized row security option \"%s\"",
                        s
                    )
                    .hint(
                        "Only PERMISSIVE or RESTRICTIVE policies are supported currently.",
                        errors::args![],
                    )
                    .position(self.pos(loc)));
                }
            };
        }
        let cmd_name = if self.eat_kw(K::FOR)? {
            let c = match self.tok()? {
                T::Kw(K::ALL) => "all",
                T::Kw(K::SELECT) => "select",
                T::Kw(K::INSERT) => "insert",
                T::Kw(K::UPDATE) => "update",
                T::Kw(K::DELETE_P) => "delete",
                _ => return self.syntax_error(),
            };
            self.skip()?;
            c
        } else {
            "all"
        };
        let roles = if self.eat_kw(K::TO)? {
            self.role_list()?
        } else {
            vec![RoleSpec {
                roletype: RoleSpecType::Public,
                rolename: None,
                location: -1,
            }]
        };
        let (qual, with_check) = self.policy_exprs()?;
        Ok(Stmt::CreatePolicy(Box::new(CreatePolicyStmt {
            policy_name,
            table,
            cmd_name: cmd_name.into(),
            permissive,
            roles,
            qual,
            with_check,
        })))
    }

    /// RowSecurityOptionalExpr RowSecurityOptionalWithCheck
    fn policy_exprs(&mut self) -> Result<(Option<Node>, Option<Node>)> {
        let qual = if self.eat_kw(K::USING)? {
            Some(self.paren_a_expr()?)
        } else {
            None
        };
        let with_check = if self.kw(K::WITH)? {
            self.skip()?;
            self.expect_kw(K::CHECK)?;
            Some(self.paren_a_expr()?)
        } else {
            None
        };
        Ok((qual, with_check))
    }

    /// AlterPolicyStmt / RENAME, after ALTER POLICY.
    pub(crate) fn alter_policy_stmt(&mut self) -> Result<Stmt> {
        let missing_ok = self.opt_if_exists()?;
        let policy_name = self.name()?;
        self.expect_kw(K::ON)?;
        let table = self.qualified_name()?;
        if missing_ok || self.kw(K::RENAME)? {
            self.expect_kw(K::RENAME)?;
            self.expect_kw(K::TO)?;
            let newname = self.name()?;
            return Ok(Stmt::Rename(Box::new(RenameStmt {
                rename_type: ObjectType::Policy,
                relation_type: ObjectType::AccessMethod,
                relation: Some(table),
                object: None,
                subname: Some(policy_name),
                newname,
                behavior: DropBehavior::Restrict,
                missing_ok,
            })));
        }
        let roles = if self.eat_kw(K::TO)? {
            self.role_list()?
        } else {
            Vec::new()
        };
        let (qual, with_check) = self.policy_exprs()?;
        Ok(Stmt::AlterPolicy(Box::new(AlterPolicyStmt {
            policy_name,
            table,
            roles,
            qual,
            with_check,
        })))
    }

    /// CreateAmStmt, at ACCESS.
    pub(crate) fn create_am_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::ACCESS)?;
        self.expect_kw(K::METHOD)?;
        let amname = self.name()?;
        self.expect_kw(K::TYPE_P)?;
        let amtype = match self.tok()? {
            T::Kw(K::INDEX) => b'i',
            T::Kw(K::TABLE) => b't',
            _ => return self.syntax_error(),
        };
        self.skip()?;
        self.expect_kw(K::HANDLER)?;
        let handler_name = self.handler_name()?;
        Ok(Stmt::CreateAm(Box::new(CreateAmStmt {
            amname,
            handler_name,
            amtype,
        })))
    }

    /// CreateConversionStmt, at DEFAULT or CONVERSION.
    pub(crate) fn create_conversion_stmt(&mut self) -> Result<Stmt> {
        let def = self.eat_kw(K::DEFAULT)?;
        self.expect_kw(K::CONVERSION_P)?;
        let conversion_name = self.any_name()?;
        self.expect_kw(K::FOR)?;
        let for_encoding_name = self.sconst()?.0;
        self.expect_kw(K::TO)?;
        let to_encoding_name = self.sconst()?.0;
        self.expect_kw(K::FROM)?;
        let func_name = self.any_name()?;
        Ok(Stmt::CreateConversion(Box::new(CreateConversionStmt {
            conversion_name,
            for_encoding_name,
            to_encoding_name,
            func_name,
            def,
        })))
    }

    /// CREATE ASSERTION (always an error).
    pub(crate) fn create_assertion_stmt(&mut self) -> Result<Stmt> {
        let loc = self.expect_kw(K::ASSERTION)?;
        self.any_name()?;
        self.expect_kw(K::CHECK)?;
        self.paren_a_expr()?;
        self.constraint_attribute_spec()?;
        // @1 is CREATE, which is just before ASSERTION... use the statement start.
        let _ = loc;
        Err(errors::error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "CREATE ASSERTION is not yet implemented"
        )
        .position(self.pos(self.create_loc)))
    }

    /// CreateExtensionStmt, at EXTENSION.
    pub(crate) fn create_extension_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::EXTENSION)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let extname = self.name()?;
        self.opt_with()?;
        let mut options = Vec::new();
        loop {
            let loc = self.loc()?;
            match self.tok()? {
                T::Kw(K::SCHEMA) => {
                    self.skip()?;
                    let n = self.name()?;
                    options.push(defelem("schema", Some(Node::String(n)), loc));
                }
                T::Kw(K::VERSION_P) => {
                    self.skip()?;
                    let n = self.non_reserved_word_or_sconst()?.0;
                    options.push(defelem("new_version", Some(Node::String(n)), loc));
                }
                T::Kw(K::FROM) => {
                    self.skip()?;
                    self.non_reserved_word_or_sconst()?;
                    return Err(errors::error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "CREATE EXTENSION ... FROM is no longer supported"
                    )
                    .position(self.pos(loc)));
                }
                T::Kw(K::CASCADE) => {
                    self.skip()?;
                    options.push(defelem("cascade", Some(Node::Boolean(true)), loc));
                }
                _ => break,
            }
        }
        Ok(Stmt::CreateExtension(Box::new(CreateExtensionStmt {
            extname,
            if_not_exists,
            options,
        })))
    }

    /// fdw_options (possibly empty)
    pub(crate) fn opt_fdw_options(&mut self) -> Result<Vec<DefElem>> {
        let mut v = Vec::new();
        loop {
            let loc = self.loc()?;
            let no = self.eat_kw(K::NO)?;
            let name = match self.tok()? {
                T::Kw(K::HANDLER) => "handler",
                T::Kw(K::VALIDATOR) => "validator",
                T::Kw(K::CONNECTION) => "connection",
                _ if no => return self.syntax_error(),
                _ => return Ok(v),
            };
            self.skip()?;
            let arg = if no {
                None
            } else {
                Some(common::names_node(self.handler_name()?))
            };
            v.push(defelem(name, arg, loc));
        }
    }

    /// CREATE FOREIGN DATA WRAPPER / FOREIGN TABLE, at FOREIGN.
    pub(crate) fn create_foreign_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::FOREIGN)?;
        if self.eat_kw(K::DATA_P)? {
            self.expect_kw(K::WRAPPER)?;
            let fdwname = self.name()?;
            let func_options = self.opt_fdw_options()?;
            let options = self.create_generic_options()?;
            return Ok(Stmt::CreateFdw(Box::new(CreateFdwStmt {
                fdwname,
                func_options,
                options,
            })));
        }
        self.expect_kw(K::TABLE)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let relation = self.qualified_name()?;
        let mut base = CreateStmt {
            relation,
            table_elts: Vec::new(),
            inh_relations: Vec::new(),
            if_not_exists,
            partbound: None,
            partspec: None,
            of_typename: None,
            options: Vec::new(),
            oncommit: OnCommitAction::Noop,
            tablespacename: None,
            access_method: None,
        };
        if self.eat_kw(K::PARTITION)? {
            self.expect_kw(K::OF)?;
            base.inh_relations = vec![self.qualified_name()?];
            base.table_elts = self.opt_typed_table_element_list()?;
            base.partbound = Some(self.partition_bound_spec()?);
        } else {
            base.table_elts = self.paren_table_element_list()?;
            if self.eat_kw(K::INHERITS)? {
                self.expect(T::Ch('('))?;
                base.inh_relations = self.qualified_name_list()?;
                self.expect(T::Ch(')'))?;
            }
        }
        self.expect_kw(K::SERVER)?;
        let servername = self.name()?;
        let options = self.create_generic_options()?;
        Ok(Stmt::CreateForeignTable(Box::new(CreateForeignTableStmt {
            base,
            servername,
            options,
        })))
    }

    /// CreateForeignServerStmt, at SERVER.
    pub(crate) fn create_foreign_server_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::SERVER)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let servername = self.name()?;
        let servertype = if self.eat_kw(K::TYPE_P)? {
            Some(self.sconst()?.0)
        } else {
            None
        };
        let version = if self.eat_kw(K::VERSION_P)? {
            if self.eat_kw(K::NULL_P)? {
                None
            } else {
                Some(self.sconst()?.0)
            }
        } else {
            None
        };
        self.expect_kw(K::FOREIGN)?;
        self.expect_kw(K::DATA_P)?;
        self.expect_kw(K::WRAPPER)?;
        let fdwname = self.name()?;
        let options = self.create_generic_options()?;
        Ok(Stmt::CreateForeignServer(Box::new(
            CreateForeignServerStmt {
                servername,
                servertype,
                version,
                fdwname,
                if_not_exists,
                options,
            },
        )))
    }

    /// CreateUserMappingStmt, at USER.
    pub(crate) fn create_user_mapping_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::USER)?;
        self.expect_kw(K::MAPPING)?;
        let if_not_exists = if self.kw_then(K::IF_P, K::NOT)? {
            self.expect_kw(K::EXISTS)?;
            true
        } else {
            false
        };
        self.expect_kw(K::FOR)?;
        let user = self.auth_ident()?;
        self.expect_kw(K::SERVER)?;
        let servername = self.name()?;
        let options = self.create_generic_options()?;
        Ok(Stmt::CreateUserMapping(Box::new(CreateUserMappingStmt {
            user,
            servername,
            if_not_exists,
            options,
        })))
    }

    // ---- publications / subscriptions ----

    /// CreatePublicationStmt, at PUBLICATION.
    pub(crate) fn create_publication_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::PUBLICATION)?;
        let pubname = self.name()?;
        let mut s = CreatePublicationStmt {
            pubname,
            options: Vec::new(),
            pubobjects: Vec::new(),
            for_all_tables: false,
            for_all_sequences: false,
        };
        if self.eat_kw(K::FOR)? {
            if self.kw(K::ALL)? {
                let (objs, t, q) = self.pub_all_obj_type_list()?;
                (s.pubobjects, s.for_all_tables, s.for_all_sequences) = (objs, t, q);
            } else {
                s.pubobjects = self.pub_obj_list()?;
            }
        }
        s.options = self.opt_definition()?;
        Ok(Stmt::CreatePublication(Box::new(s)))
    }

    /// pub_all_obj_type_list + preprocess_pub_all_objtype_list
    fn pub_all_obj_type_list(&mut self) -> Result<(Vec<PublicationObjSpec>, bool, bool)> {
        let (mut objs, mut all_tables, mut all_seqs) = (Vec::new(), false, false);
        let mut list = Vec::new();
        loop {
            let location = self.expect_kw(K::ALL)?;
            if self.eat_kw(K::SEQUENCES)? {
                list.push(PublicationAllObjSpec {
                    pubobjtype: PublicationAllObjType::AllSequences,
                    except_tables: Vec::new(),
                    location,
                });
            } else {
                self.expect_kw(K::TABLES)?;
                let mut except_tables = Vec::new();
                if self.eat_kw(K::EXCEPT)? {
                    self.expect(T::Ch('('))?;
                    self.expect_kw(K::TABLE)?;
                    loop {
                        let location = self.loc()?;
                        let relation = self.relation_expr()?;
                        except_tables.push(PublicationObjSpec {
                            pubobjtype: PublicationObjSpecType::ExceptTable,
                            name: None,
                            pubtable: Some(PublicationTable {
                                relation,
                                where_clause: None,
                                columns: Vec::new(),
                                except: true,
                            }),
                            location,
                        });
                        if !self.eat(T::Ch(','))? {
                            break;
                        }
                        self.eat_kw(K::TABLE)?;
                    }
                    self.expect(T::Ch(')'))?;
                }
                list.push(PublicationAllObjSpec {
                    pubobjtype: PublicationAllObjType::AllTables,
                    except_tables,
                    location,
                });
            }
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        for o in list {
            let (flag, what) = match o.pubobjtype {
                PublicationAllObjType::AllTables => {
                    (&mut all_tables, "ALL TABLES can be specified only once.")
                }
                PublicationAllObjType::AllSequences => {
                    (&mut all_seqs, "ALL SEQUENCES can be specified only once.")
                }
            };
            if *flag {
                return Err(errors::error!(
                    sqlstate::SYNTAX_ERROR,
                    "invalid publication object list"
                )
                .detail(what, errors::args![])
                .position(self.pos(o.location)));
            }
            *flag = true;
            objs.extend(o.except_tables);
        }
        Ok((objs, all_tables, all_seqs))
    }

    /// pub_obj_list + preprocess_pubobj_list
    fn pub_obj_list(&mut self) -> Result<Vec<PublicationObjSpec>> {
        use PublicationObjSpecType as P;
        let mut v = Vec::new();
        loop {
            let location = self.loc()?;
            let mut o = PublicationObjSpec {
                pubobjtype: P::Continuation,
                name: None,
                pubtable: None,
                // makeNode leaves it 0 where gram.y doesn't set it.
                location: 0,
            };
            match self.tok()? {
                T::Kw(K::TABLE) => {
                    self.skip()?;
                    o.pubobjtype = P::Table;
                    let r = self.relation_expr()?;
                    let cols = self.opt_column_list()?;
                    let w = self.opt_where_paren()?;
                    o.pubtable = Some(table(r, cols, w));
                }
                T::Kw(K::TABLES) if self.tok_n(1)? == T::Kw(K::IN_P) => {
                    self.skip()?;
                    self.skip()?;
                    self.expect_kw(K::SCHEMA)?;
                    o.location = self.loc()?;
                    if self.eat_kw(K::CURRENT_SCHEMA)? {
                        o.pubobjtype = P::TablesInCurSchema;
                    } else {
                        o.pubobjtype = P::TablesInSchema;
                        o.name = Some(self.col_id()?);
                    }
                }
                T::Kw(K::CURRENT_SCHEMA) => {
                    self.skip()?;
                    o.location = location;
                }
                T::Kw(K::ONLY) => {
                    let r = self.relation_expr()?;
                    let cols = self.opt_column_list()?;
                    let w = self.opt_where_paren()?;
                    o.pubtable = Some(table(r, cols, w));
                }
                _ => {
                    let (name, nloc) = self.col_id_loc()?;
                    o.location = nloc;
                    if matches!(self.tok()?, T::Ch('.' | '[')) {
                        let ind = self.indirection()?;
                        let mut r = self.qualified_name_from(name, ind, nloc)?;
                        if self.eat(T::Ch('*'))? {
                            r.inh = true;
                            o.location = 0;
                        }
                        let cols = self.opt_column_list()?;
                        let w = self.opt_where_paren()?;
                        o.pubtable = Some(table(r, cols, w));
                    } else if self.tok()? == T::Ch('*') {
                        self.skip()?;
                        o.location = 0;
                        let cols = self.opt_column_list()?;
                        let w = self.opt_where_paren()?;
                        o.pubtable = Some(table(range_var(name, nloc), cols, w));
                    } else {
                        let cols = self.opt_column_list()?;
                        let w = self.opt_where_paren()?;
                        if cols.is_empty() && w.is_none() {
                            o.name = Some(name);
                        } else {
                            o.pubtable = Some(table(range_var(name, nloc), cols, w));
                        }
                    }
                }
            }
            v.push(o);
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        // preprocess_pubobj_list
        if v[0].pubobjtype == P::Continuation {
            return Err(errors::error!(sqlstate::SYNTAX_ERROR, "invalid publication object list")
                .detail(
                    "One of TABLE or TABLES IN SCHEMA must be specified before a standalone table or schema name.",
                    errors::args![],
                )
                .position(self.pos(v[0].location)));
        }
        let mut prev = P::Continuation;
        for o in &mut v {
            if o.pubobjtype == P::Continuation {
                o.pubobjtype = prev;
            }
            match o.pubobjtype {
                P::Table => {
                    if o.name.is_none() && o.pubtable.is_none() {
                        return Err(errors::error!(sqlstate::SYNTAX_ERROR, "invalid table name")
                            .position(self.pos(o.location)));
                    }
                    if let Some(name) = o.name.take() {
                        o.pubtable = Some(table(range_var(name, o.location), Vec::new(), None));
                    }
                }
                P::TablesInSchema | P::TablesInCurSchema => {
                    if let Some(t) = &o.pubtable {
                        if t.where_clause.is_some() {
                            return Err(errors::error!(
                                sqlstate::SYNTAX_ERROR,
                                "WHERE clause not allowed for schema"
                            )
                            .position(self.pos(o.location)));
                        }
                        if !t.columns.is_empty() {
                            return Err(errors::error!(
                                sqlstate::SYNTAX_ERROR,
                                "column specification not allowed for schema"
                            )
                            .position(self.pos(o.location)));
                        }
                    }
                    if o.name.is_some() {
                        o.pubobjtype = P::TablesInSchema;
                    } else if o.pubtable.is_none() {
                        o.pubobjtype = P::TablesInCurSchema;
                    } else {
                        return Err(
                            errors::error!(sqlstate::SYNTAX_ERROR, "invalid schema name")
                                .position(self.pos(o.location)),
                        );
                    }
                }
                _ => {}
            }
            prev = o.pubobjtype;
        }
        Ok(v)
    }

    /// OptWhereClause: WHERE '(' a_expr ')'
    fn opt_where_paren(&mut self) -> Result<Option<Node>> {
        if self.eat_kw(K::WHERE)? {
            return Ok(Some(self.paren_a_expr()?));
        }
        Ok(None)
    }

    /// AlterPublicationStmt, after ALTER PUBLICATION name.
    pub(crate) fn alter_publication_rest(&mut self, pubname: String) -> Result<Stmt> {
        let mut s = AlterPublicationStmt {
            pubname,
            options: Vec::new(),
            pubobjects: Vec::new(),
            action: AlterPublicationAction::AddObjects,
            for_all_tables: false,
            for_all_sequences: false,
        };
        match self.tok()? {
            T::Kw(K::SET) => {
                self.skip()?;
                if self.tok()? == T::Ch('(') {
                    s.options = self.definition()?;
                } else if self.kw(K::ALL)? {
                    s.action = AlterPublicationAction::SetObjects;
                    let (o, t, q) = self.pub_all_obj_type_list()?;
                    (s.pubobjects, s.for_all_tables, s.for_all_sequences) = (o, t, q);
                } else {
                    s.action = AlterPublicationAction::SetObjects;
                    s.pubobjects = self.pub_obj_list()?;
                }
            }
            T::Kw(K::ADD_P) => {
                self.skip()?;
                s.pubobjects = self.pub_obj_list()?;
            }
            T::Kw(K::DROP) => {
                self.skip()?;
                s.action = AlterPublicationAction::DropObjects;
                s.pubobjects = self.pub_obj_list()?;
            }
            _ => return self.syntax_error(),
        }
        Ok(Stmt::AlterPublication(Box::new(s)))
    }

    /// CreateSubscriptionStmt, at SUBSCRIPTION.
    pub(crate) fn create_subscription_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::SUBSCRIPTION)?;
        let subname = self.name()?;
        let (conninfo, servername) = if self.eat_kw(K::SERVER)? {
            (None, Some(self.name()?))
        } else {
            self.expect_kw(K::CONNECTION)?;
            (Some(self.sconst()?.0), None)
        };
        self.expect_kw(K::PUBLICATION)?;
        let publication = self.name_list()?;
        let options = self.opt_definition()?;
        Ok(Stmt::CreateSubscription(Box::new(CreateSubscriptionStmt {
            subname,
            servername,
            conninfo,
            publication,
            options,
        })))
    }

    /// AlterSubscriptionStmt, after ALTER SUBSCRIPTION name.
    pub(crate) fn alter_subscription_rest(
        &mut self,
        subname: String,
        alter_loc: Loc,
    ) -> Result<Stmt> {
        use AlterSubscriptionType as A;
        let mut s = AlterSubscriptionStmt {
            kind: A::Options,
            subname,
            servername: None,
            conninfo: None,
            publication: Vec::new(),
            options: Vec::new(),
        };
        let pubs = |p: &mut Self, s: &mut AlterSubscriptionStmt, kind| -> Result<()> {
            p.expect_kw(K::PUBLICATION)?;
            s.kind = kind;
            s.publication = p.name_list()?;
            s.options = p.opt_definition()?;
            Ok(())
        };
        match self.tok()? {
            T::Kw(K::SET) => {
                self.skip()?;
                if self.kw(K::PUBLICATION)? {
                    pubs(self, &mut s, A::SetPublication)?;
                } else {
                    s.options = self.definition()?;
                }
            }
            T::Kw(K::CONNECTION) => {
                self.skip()?;
                s.kind = A::Connection;
                s.conninfo = Some(self.sconst()?.0);
            }
            T::Kw(K::SERVER) => {
                self.skip()?;
                s.kind = A::Server;
                s.servername = Some(self.name()?);
            }
            T::Kw(K::REFRESH) => {
                self.skip()?;
                if self.eat_kw(K::SEQUENCES)? {
                    s.kind = A::RefreshSequences;
                } else {
                    self.expect_kw(K::PUBLICATION)?;
                    s.kind = A::RefreshPublication;
                    s.options = self.opt_definition()?;
                }
            }
            T::Kw(K::ADD_P) => {
                self.skip()?;
                pubs(self, &mut s, A::AddPublication)?;
            }
            T::Kw(K::DROP) => {
                self.skip()?;
                pubs(self, &mut s, A::DropPublication)?;
            }
            T::Kw(k @ (K::ENABLE_P | K::DISABLE_P)) => {
                self.skip()?;
                s.kind = A::Enabled;
                s.options = vec![defelem(
                    "enabled",
                    Some(Node::Boolean(k == K::ENABLE_P)),
                    alter_loc,
                )];
            }
            T::Kw(K::SKIP) => {
                self.skip()?;
                s.kind = A::Skip;
                s.options = self.definition()?;
            }
            _ => return self.syntax_error(),
        }
        Ok(Stmt::AlterSubscription(Box::new(s)))
    }
}
