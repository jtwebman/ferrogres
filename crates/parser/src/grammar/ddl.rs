//! CREATE dispatch; CREATE TABLE (columns, constraints, LIKE, partitions,
//! typed tables), CREATE TABLE AS / MATERIALIZED VIEW, CREATE INDEX,
//! CREATE VIEW, sequences, domains, types (DefineStmt, enum, range,
//! composite), operator classes and families, CREATE STATISTICS.

use super::common::{defelem, range_var};
use super::*;
use errors::sqlstate;

const CAS_NOT_DEFERRABLE: u32 = 0x01;
const CAS_DEFERRABLE: u32 = 0x02;
const CAS_INITIALLY_IMMEDIATE: u32 = 0x04;
const CAS_INITIALLY_DEFERRED: u32 = 0x08;
const CAS_NOT_VALID: u32 = 0x10;
const CAS_NO_INHERIT: u32 = 0x20;
const CAS_NOT_ENFORCED: u32 = 0x40;
const CAS_ENFORCED: u32 = 0x80;

/// Which flags a constraint kind accepts in processCASbits (None: rejected).
#[derive(Default)]
pub(crate) struct CasTargets<'c> {
    pub deferrable: Option<&'c mut bool>,
    pub initdeferred: Option<&'c mut bool>,
    pub is_enforced: Option<&'c mut bool>,
    pub not_valid: Option<&'c mut bool>,
    pub no_inherit: Option<&'c mut bool>,
}

fn constraint(contype: ConstrType, location: Loc) -> Constraint {
    Constraint {
        contype,
        location,
        ..Constraint::default()
    }
}

/// gram.y's KeyAction.
struct KeyAction {
    action: u8,
    cols: Vec<String>,
}

impl Parser<'_, '_> {
    /// Everything starting with CREATE.
    pub(crate) fn create_stmt(&mut self) -> Result<Stmt> {
        self.create_loc = self.expect_kw(K::CREATE)?;
        let replace = if self.kw(K::OR)? {
            self.skip()?;
            self.expect_kw(K::REPLACE)?;
            true
        } else {
            false
        };
        let t = self.tok()?;
        match t {
            T::Kw(K::FUNCTION | K::PROCEDURE) => return self.create_function_stmt(replace),
            T::Kw(K::AGGREGATE) => return self.create_aggregate_stmt(replace),
            T::Kw(K::TRIGGER) => return self.create_trig_stmt(replace, false),
            T::Kw(K::CONSTRAINT) => {
                self.skip()?;
                return self.create_trig_stmt(replace, true);
            }
            T::Kw(K::RULE) => return self.rule_stmt(replace),
            T::Kw(K::TRANSFORM) => return self.create_transform_stmt(replace),
            T::Kw(K::TRUSTED | K::PROCEDURAL | K::LANGUAGE) => {
                return self.create_plang_stmt(replace);
            }
            T::Kw(K::RECURSIVE | K::VIEW) => {
                return self.view_stmt(replace, RELPERSISTENCE_PERMANENT);
            }
            T::Kw(K::TEMP | K::TEMPORARY | K::LOCAL | K::GLOBAL) if replace => {
                let p = self.opt_temp()?;
                return self.view_stmt(replace, p);
            }
            _ if replace => return self.syntax_error(),
            _ => {}
        }
        match t {
            T::Kw(K::TEMP | K::TEMPORARY | K::LOCAL | K::GLOBAL | K::UNLOGGED) => {
                if t == T::Kw(K::UNLOGGED) && self.tok_n(1)? == T::Kw(K::MATERIALIZED) {
                    self.skip()?;
                    return self.create_mat_view_stmt(RELPERSISTENCE_UNLOGGED);
                }
                let p = self.opt_temp()?;
                match self.tok()? {
                    T::Kw(K::TABLE) => self.create_table_stmt(p),
                    T::Kw(K::SEQUENCE) => self.create_seq_stmt(p),
                    T::Kw(K::VIEW | K::RECURSIVE) => self.view_stmt(false, p),
                    _ => self.syntax_error(),
                }
            }
            T::Kw(K::TABLE) => self.create_table_stmt(RELPERSISTENCE_PERMANENT),
            T::Kw(K::SEQUENCE) => self.create_seq_stmt(RELPERSISTENCE_PERMANENT),
            T::Kw(K::MATERIALIZED) => self.create_mat_view_stmt(RELPERSISTENCE_PERMANENT),
            T::Kw(K::UNIQUE | K::INDEX) => self.index_stmt(),
            T::Kw(K::DOMAIN_P) => self.create_domain_stmt(),
            T::Kw(K::TYPE_P) => self.create_type_stmt(),
            T::Kw(K::OPERATOR) => self.create_operator_stmt(),
            T::Kw(K::COLLATION) => self.create_collation_stmt(),
            T::Kw(K::TEXT_P) => self.create_ts_stmt(),
            T::Kw(K::STATISTICS) => self.create_stats_stmt(),
            T::Kw(K::DATABASE) => self.createdb_stmt(),
            T::Kw(K::TABLESPACE) => self.create_table_space_stmt(),
            T::Kw(K::SCHEMA) => self.create_schema_stmt(),
            T::Kw(K::ROLE | K::USER | K::GROUP_P) => self.create_role_stmt(),
            T::Kw(K::EXTENSION) => self.create_extension_stmt(),
            T::Kw(K::FOREIGN) => self.create_foreign_stmt(),
            T::Kw(K::SERVER) => self.create_foreign_server_stmt(),
            T::Kw(K::EVENT) => self.create_event_trig_stmt(),
            T::Kw(K::POLICY) => self.create_policy_stmt(),
            T::Kw(K::ACCESS) => self.create_am_stmt(),
            T::Kw(K::CAST) => self.create_cast_stmt(),
            T::Kw(K::DEFAULT | K::CONVERSION_P) => self.create_conversion_stmt(),
            T::Kw(K::PUBLICATION) => self.create_publication_stmt(),
            T::Kw(K::SUBSCRIPTION) => self.create_subscription_stmt(),
            T::Kw(K::ASSERTION) => self.create_assertion_stmt(),
            _ => self.syntax_error(),
        }
    }

    /// OptTemp
    pub(crate) fn opt_temp(&mut self) -> Result<u8> {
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

    /// CreateStmt / CreateAsStmt, at TABLE.
    fn create_table_stmt(&mut self, persistence: u8) -> Result<Stmt> {
        self.expect_kw(K::TABLE)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let mut relation = self.qualified_name()?;
        relation.relpersistence = persistence;
        let mut s = CreateStmt {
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
        match self.tok()? {
            T::Kw(K::OF) => {
                self.skip()?;
                let loc = self.loc()?;
                s.of_typename = Some(TypeName {
                    names: self.any_name()?,
                    location: loc,
                    ..TypeName::default()
                });
                s.table_elts = self.opt_typed_table_element_list()?;
            }
            T::Kw(K::PARTITION) => {
                self.skip()?;
                self.expect_kw(K::OF)?;
                s.inh_relations = vec![self.qualified_name()?];
                s.table_elts = self.opt_typed_table_element_list()?;
                s.partbound = Some(self.partition_bound_spec()?);
            }
            T::Ch('(') if !self.ctas_column_list()? => {
                s.table_elts = self.paren_table_element_list()?;
                if self.eat_kw(K::INHERITS)? {
                    self.expect(T::Ch('('))?;
                    s.inh_relations = self.qualified_name_list()?;
                    self.expect(T::Ch(')'))?;
                }
            }
            _ => return self.create_as_rest(s.relation, if_not_exists),
        }
        if self.kw(K::PARTITION)? {
            s.partspec = Some(self.partition_spec()?);
        }
        s.access_method = self.table_access_method_clause()?;
        s.options = self.opt_with_options()?;
        s.oncommit = self.on_commit_option()?;
        s.tablespacename = self.opt_table_space()?;
        Ok(Stmt::Create(Box::new(s)))
    }

    /// '(' OptTableElementList ')'
    pub(crate) fn paren_table_element_list(&mut self) -> Result<Vec<TableElt>> {
        self.expect(T::Ch('('))?;
        let mut v = Vec::new();
        if self.tok()? != T::Ch(')') {
            loop {
                v.push(self.table_element()?);
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
        }
        self.expect(T::Ch(')'))?;
        Ok(v)
    }

    /// At '(' after CREATE TABLE name: is it CTAS's opt_column_list?
    fn ctas_column_list(&mut self) -> Result<bool> {
        Ok(!self.in_schema
            && is_col_id(self.tok_n(1)?)
            && matches!(self.tok_n(2)?, T::Ch(',' | ')')))
    }

    /// CreateAsStmt after `CREATE OptTemp TABLE [IF NOT EXISTS] qualified_name`.
    fn create_as_rest(&mut self, rel: RangeVar, if_not_exists: bool) -> Result<Stmt> {
        if self.in_schema {
            return self.syntax_error();
        }
        let mut into = self.create_as_target(rel, true)?;
        self.expect_kw(K::AS)?;
        let query = if self.kw(K::EXECUTE)? {
            Stmt::Execute(Box::new(self.execute_rest()?))
        } else {
            Stmt::Select(Box::new(self.select_stmt()?))
        };
        into.skip_data = !self.opt_with_data()?;
        Ok(Stmt::CreateTableAs(Box::new(CreateTableAsStmt {
            query: Box::new(query),
            into,
            objtype: ObjectType::Table,
            is_select_into: false,
            if_not_exists,
        })))
    }

    /// create_as_target (`table`) / create_mv_target after the name.
    fn create_as_target(&mut self, rel: RangeVar, table: bool) -> Result<IntoClause> {
        let col_names = self.opt_column_list()?;
        let access_method = self.table_access_method_clause()?;
        let (options, on_commit) = if table {
            (self.opt_with_options()?, self.on_commit_option()?)
        } else {
            (self.opt_reloptions()?, OnCommitAction::Noop)
        };
        Ok(IntoClause {
            rel,
            col_names,
            access_method,
            options,
            on_commit,
            table_space_name: self.opt_table_space()?,
            skip_data: false,
        })
    }

    /// opt_with_data: WITH DATA | WITH NO DATA | empty
    pub(crate) fn opt_with_data(&mut self) -> Result<bool> {
        if self.eat_kw(K::WITH)? {
            let no = self.eat_kw(K::NO)?;
            self.expect_kw(K::DATA_P)?;
            return Ok(!no);
        }
        Ok(true)
    }

    /// CreateMatViewStmt, at MATERIALIZED.
    fn create_mat_view_stmt(&mut self, persistence: u8) -> Result<Stmt> {
        self.expect_kw(K::MATERIALIZED)?;
        self.expect_kw(K::VIEW)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let mut rel = self.qualified_name()?;
        rel.relpersistence = persistence;
        let mut into = self.create_as_target(rel, false)?;
        self.expect_kw(K::AS)?;
        let query = self.select_stmt()?;
        into.skip_data = !self.opt_with_data()?;
        Ok(Stmt::CreateTableAs(Box::new(CreateTableAsStmt {
            query: Box::new(Stmt::Select(Box::new(query))),
            into,
            objtype: ObjectType::Matview,
            is_select_into: false,
            if_not_exists,
        })))
    }

    /// table_access_method_clause: USING name
    fn table_access_method_clause(&mut self) -> Result<Option<String>> {
        if self.eat_kw(K::USING)? {
            return Ok(Some(self.name()?));
        }
        Ok(None)
    }

    /// OptWith: WITH reloptions | WITHOUT OIDS | empty
    fn opt_with_options(&mut self) -> Result<Vec<DefElem>> {
        if self.kw(K::WITH)? {
            self.skip()?;
            return self.reloptions();
        }
        if self.tok()? == T::WithoutLa || self.kw(K::WITHOUT)? {
            self.skip()?;
            self.expect_kw(K::OIDS)?;
        }
        Ok(Vec::new())
    }

    /// OnCommitOption
    fn on_commit_option(&mut self) -> Result<OnCommitAction> {
        if !self.kw_then(K::ON, K::COMMIT)? {
            return Ok(OnCommitAction::Noop);
        }
        Ok(match self.tok()? {
            T::Kw(K::DROP) => {
                self.skip()?;
                OnCommitAction::Drop
            }
            T::Kw(K::DELETE_P) => {
                self.skip()?;
                self.expect_kw(K::ROWS)?;
                OnCommitAction::DeleteRows
            }
            _ => {
                self.expect_kw(K::PRESERVE)?;
                self.expect_kw(K::ROWS)?;
                OnCommitAction::PreserveRows
            }
        })
    }

    /// OptTableSpace: TABLESPACE name
    fn opt_table_space(&mut self) -> Result<Option<String>> {
        if self.eat_kw(K::TABLESPACE)? {
            return Ok(Some(self.name()?));
        }
        Ok(None)
    }

    /// OptTypedTableElementList: '(' TypedTableElementList ')' | empty
    pub(crate) fn opt_typed_table_element_list(&mut self) -> Result<Vec<TableElt>> {
        let mut v = Vec::new();
        if self.eat(T::Ch('('))? {
            loop {
                v.push(if self.starts_table_constraint()? {
                    TableElt::Constraint(self.table_constraint()?)
                } else {
                    TableElt::ColumnDef(self.column_options()?)
                });
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
            self.expect(T::Ch(')'))?;
        }
        Ok(v)
    }

    fn starts_table_constraint(&mut self) -> Result<bool> {
        Ok(match self.tok()? {
            T::Kw(K::CONSTRAINT | K::CHECK | K::UNIQUE | K::PRIMARY | K::FOREIGN | K::NOT) => true,
            T::Kw(K::EXCLUDE) => matches!(self.tok_n(1)?, T::Ch('(') | T::Kw(K::USING)),
            _ => false,
        })
    }

    /// columnOptions: ColId [WITH OPTIONS] ColQualList
    fn column_options(&mut self) -> Result<ColumnDef> {
        let (colname, location) = self.col_id_loc()?;
        if self.kw(K::WITH)? {
            self.skip()?;
            self.expect_kw(K::OPTIONS)?;
        }
        let (constraints, coll_clause) = self.col_qual_list()?;
        Ok(ColumnDef {
            colname,
            is_local: true,
            coll_clause,
            constraints,
            location,
            ..ColumnDef::default()
        })
    }

    /// TableElement: columnDef | TableLikeClause | TableConstraint
    fn table_element(&mut self) -> Result<TableElt> {
        if self.starts_table_constraint()? {
            return Ok(TableElt::Constraint(self.table_constraint()?));
        }
        if self.eat_kw(K::LIKE)? {
            let relation = self.qualified_name()?;
            let mut options = 0u32;
            loop {
                let including = match self.tok()? {
                    T::Kw(K::INCLUDING) => true,
                    T::Kw(K::EXCLUDING) => false,
                    _ => break,
                };
                self.skip()?;
                let bit = match self.tok()? {
                    T::Kw(K::COMMENTS) => CREATE_TABLE_LIKE_COMMENTS,
                    T::Kw(K::COMPRESSION) => CREATE_TABLE_LIKE_COMPRESSION,
                    T::Kw(K::CONSTRAINTS) => CREATE_TABLE_LIKE_CONSTRAINTS,
                    T::Kw(K::DEFAULTS) => CREATE_TABLE_LIKE_DEFAULTS,
                    T::Kw(K::IDENTITY_P) => CREATE_TABLE_LIKE_IDENTITY,
                    T::Kw(K::GENERATED) => CREATE_TABLE_LIKE_GENERATED,
                    T::Kw(K::INDEXES) => CREATE_TABLE_LIKE_INDEXES,
                    T::Kw(K::STATISTICS) => CREATE_TABLE_LIKE_STATISTICS,
                    T::Kw(K::STORAGE) => CREATE_TABLE_LIKE_STORAGE,
                    T::Kw(K::ALL) => CREATE_TABLE_LIKE_ALL,
                    _ => return self.syntax_error(),
                };
                self.skip()?;
                if including {
                    options |= bit;
                } else {
                    options &= !bit;
                }
            }
            return Ok(TableElt::TableLikeClause(TableLikeClause {
                relation,
                options,
            }));
        }
        Ok(TableElt::ColumnDef(self.column_def()?))
    }

    /// columnDef: ColId Typename opt_column_storage opt_column_compression
    /// create_generic_options ColQualList
    pub(crate) fn column_def(&mut self) -> Result<ColumnDef> {
        let (colname, location) = self.col_id_loc()?;
        let type_name = self.typename()?;
        let storage_name = self.opt_storage_or_compression(K::STORAGE)?;
        let compression = self.opt_storage_or_compression(K::COMPRESSION)?;
        let fdwoptions = self.create_generic_options()?;
        let (constraints, coll_clause) = self.col_qual_list()?;
        Ok(ColumnDef {
            colname,
            type_name,
            compression,
            is_local: true,
            storage_name,
            coll_clause,
            constraints,
            fdwoptions,
            location,
            ..ColumnDef::default()
        })
    }

    /// column_storage / column_compression: KW ColId | KW DEFAULT
    fn opt_storage_or_compression(&mut self, k: K) -> Result<Option<String>> {
        if !self.eat_kw(k)? {
            return Ok(None);
        }
        if self.eat_kw(K::DEFAULT)? {
            return Ok(Some("default".into()));
        }
        Ok(Some(self.col_id()?))
    }

    /// ColQualList, split by SplitColQualList into constraints and COLLATE.
    pub(crate) fn col_qual_list(&mut self) -> Result<(Vec<Constraint>, Option<CollateClause>)> {
        let mut constraints = Vec::new();
        let mut coll: Option<CollateClause> = None;
        loop {
            let loc = self.loc()?;
            match self.tok()? {
                T::Kw(K::CONSTRAINT) => {
                    self.skip()?;
                    let name = self.name()?;
                    let Some(mut c) = self.col_constraint_elem()? else {
                        return self.syntax_error();
                    };
                    c.conname = Some(name);
                    c.location = loc;
                    constraints.push(c);
                }
                T::Kw(K::COLLATE) => {
                    self.skip()?;
                    let collname = self.any_name()?;
                    if coll.is_some() {
                        return Err(errors::error!(
                            sqlstate::SYNTAX_ERROR,
                            "multiple COLLATE clauses not allowed"
                        )
                        .position(self.pos(loc)));
                    }
                    coll = Some(CollateClause {
                        arg: None,
                        collname,
                        location: loc,
                    });
                }
                _ => {
                    if let Some(c) = self.constraint_attr()? {
                        constraints.push(c);
                        continue;
                    }
                    match self.col_constraint_elem()? {
                        Some(c) => constraints.push(c),
                        None => break,
                    }
                }
            }
        }
        Ok((constraints, coll))
    }

    /// ConstraintAttr
    fn constraint_attr(&mut self) -> Result<Option<Constraint>> {
        let loc = self.loc()?;
        let ct = match (self.tok()?, self.tok_n(1)?) {
            (T::Kw(K::DEFERRABLE), _) => {
                self.skip()?;
                ConstrType::AttrDeferrable
            }
            (T::Kw(K::NOT), T::Kw(K::DEFERRABLE)) => {
                self.skip()?;
                self.skip()?;
                ConstrType::AttrNotDeferrable
            }
            (T::Kw(K::INITIALLY), _) => {
                self.skip()?;
                if self.eat_kw(K::DEFERRED)? {
                    ConstrType::AttrDeferred
                } else {
                    self.expect_kw(K::IMMEDIATE)?;
                    ConstrType::AttrImmediate
                }
            }
            (T::Kw(K::ENFORCED), _) => {
                self.skip()?;
                ConstrType::AttrEnforced
            }
            (T::Kw(K::NOT), T::Kw(K::ENFORCED)) => {
                self.skip()?;
                self.skip()?;
                ConstrType::AttrNotEnforced
            }
            _ => return Ok(None),
        };
        Ok(Some(constraint(ct, loc)))
    }

    /// ColConstraintElem, or None if the current token doesn't start one.
    fn col_constraint_elem(&mut self) -> Result<Option<Constraint>> {
        let loc = self.loc()?;
        let c = match self.tok()? {
            T::Kw(K::NOT) => {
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
                c.options = self.opt_definition()?;
                c.indexspace = self.opt_cons_table_space()?;
                c
            }
            T::Kw(K::PRIMARY) => {
                self.skip()?;
                self.expect_kw(K::KEY)?;
                let mut c = constraint(ConstrType::Primary, loc);
                c.options = self.opt_definition()?;
                c.indexspace = self.opt_cons_table_space()?;
                c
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
            T::Kw(K::GENERATED) => {
                self.skip()?;
                let wloc = self.loc()?;
                let when = self.generated_when()?;
                self.expect_kw(K::AS)?;
                if self.eat_kw(K::IDENTITY_P)? {
                    let mut c = constraint(ConstrType::Identity, loc);
                    c.generated_when = when;
                    c.options = self.opt_parenthesized_seq_opt_list()?;
                    c
                } else {
                    let mut c = constraint(ConstrType::Generated, loc);
                    c.generated_when = when;
                    c.raw_expr = Some(self.paren_a_expr()?);
                    c.generated_kind = if self.eat_kw(K::STORED)? {
                        ATTRIBUTE_GENERATED_STORED
                    } else {
                        self.eat_kw(K::VIRTUAL)?;
                        ATTRIBUTE_GENERATED_VIRTUAL
                    };
                    if when != ATTRIBUTE_IDENTITY_ALWAYS {
                        return Err(errors::error!(
                            sqlstate::SYNTAX_ERROR,
                            "for a generated column, GENERATED ALWAYS must be specified"
                        )
                        .position(self.pos(wloc)));
                    }
                    c
                }
            }
            T::Kw(K::REFERENCES) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Foreign, loc);
                c.pktable = Some(self.qualified_name()?);
                c.pk_attrs = self.opt_column_list()?;
                c.fk_matchtype = self.key_match()?;
                let (upd, del) = self.key_actions()?;
                c.fk_upd_action = upd.action;
                c.fk_del_action = del.action;
                c.fk_del_set_cols = del.cols;
                c.is_enforced = true;
                c.initially_valid = true;
                c
            }
            _ => return Ok(None),
        };
        Ok(Some(c))
    }

    /// generated_when: ALWAYS | BY DEFAULT
    pub(crate) fn generated_when(&mut self) -> Result<u8> {
        if self.eat_kw(K::ALWAYS)? {
            return Ok(ATTRIBUTE_IDENTITY_ALWAYS);
        }
        self.expect_kw(K::BY)?;
        self.expect_kw(K::DEFAULT)?;
        Ok(ATTRIBUTE_IDENTITY_BY_DEFAULT)
    }

    /// OptConsTableSpace: USING INDEX TABLESPACE name
    fn opt_cons_table_space(&mut self) -> Result<Option<String>> {
        if self.kw_then(K::USING, K::INDEX)? {
            self.expect_kw(K::TABLESPACE)?;
            return Ok(Some(self.name()?));
        }
        Ok(None)
    }

    /// key_match
    fn key_match(&mut self) -> Result<u8> {
        let loc = self.loc()?;
        if !self.eat_kw(K::MATCH)? {
            return Ok(FKCONSTR_MATCH_SIMPLE);
        }
        match self.tok()? {
            T::Kw(K::FULL) => {
                self.skip()?;
                Ok(FKCONSTR_MATCH_FULL)
            }
            T::Kw(K::PARTIAL) => Err(errors::error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "MATCH PARTIAL not yet implemented"
            )
            .position(self.pos(loc))),
            _ => {
                self.expect_kw(K::SIMPLE)?;
                Ok(FKCONSTR_MATCH_SIMPLE)
            }
        }
    }

    /// key_actions: [key_update] [key_delete] in either order.
    fn key_actions(&mut self) -> Result<(KeyAction, KeyAction)> {
        let none = || KeyAction {
            action: FKCONSTR_ACTION_NOACTION,
            cols: Vec::new(),
        };
        let (mut upd, mut del) = (None, None);
        while self.kw(K::ON)? {
            let loc = self.skip()?;
            match self.tok()? {
                T::Kw(K::UPDATE) if upd.is_none() => {
                    self.skip()?;
                    let a = self.key_action()?;
                    if !a.cols.is_empty() {
                        let what = if a.action == FKCONSTR_ACTION_SETNULL {
                            "SET NULL"
                        } else {
                            "SET DEFAULT"
                        };
                        return Err(errors::error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "a column list with %s is only supported for ON DELETE actions",
                            what
                        )
                        .position(self.pos(loc)));
                    }
                    upd = Some(a);
                }
                T::Kw(K::DELETE_P) if del.is_none() => {
                    self.skip()?;
                    del = Some(self.key_action()?);
                }
                _ => return self.syntax_error(),
            }
        }
        Ok((upd.unwrap_or_else(none), del.unwrap_or_else(none)))
    }

    /// key_action
    fn key_action(&mut self) -> Result<KeyAction> {
        let mut cols = Vec::new();
        let action = match self.tok()? {
            T::Kw(K::NO) => {
                self.skip()?;
                self.expect_kw(K::ACTION)?;
                FKCONSTR_ACTION_NOACTION
            }
            T::Kw(K::RESTRICT) => {
                self.skip()?;
                FKCONSTR_ACTION_RESTRICT
            }
            T::Kw(K::CASCADE) => {
                self.skip()?;
                FKCONSTR_ACTION_CASCADE
            }
            T::Kw(K::SET) => {
                self.skip()?;
                let a = if self.eat_kw(K::NULL_P)? {
                    FKCONSTR_ACTION_SETNULL
                } else {
                    self.expect_kw(K::DEFAULT)?;
                    FKCONSTR_ACTION_SETDEFAULT
                };
                cols = self.opt_column_list()?;
                a
            }
            _ => return self.syntax_error(),
        };
        Ok(KeyAction { action, cols })
    }

    /// TableConstraint: [CONSTRAINT name] ConstraintElem
    pub(crate) fn table_constraint(&mut self) -> Result<Constraint> {
        let loc = self.loc()?;
        let conname = if self.eat_kw(K::CONSTRAINT)? {
            Some(self.name()?)
        } else {
            None
        };
        let mut c = self.constraint_elem()?;
        if conname.is_some() {
            c.conname = conname;
            c.location = loc;
        }
        Ok(c)
    }

    /// ConstraintAttributeSpec, returning the CAS bits and their location.
    pub(crate) fn constraint_attribute_spec(&mut self) -> Result<(u32, Loc)> {
        let mut bits = 0u32;
        let mut first = -1;
        loop {
            let loc = self.loc()?;
            let b = match (self.tok()?, self.tok_n(1)?) {
                (T::Kw(K::NOT), T::Kw(K::DEFERRABLE)) => CAS_NOT_DEFERRABLE,
                (T::Kw(K::DEFERRABLE), _) => CAS_DEFERRABLE,
                (T::Kw(K::INITIALLY), T::Kw(K::IMMEDIATE)) => CAS_INITIALLY_IMMEDIATE,
                (T::Kw(K::INITIALLY), T::Kw(K::DEFERRED)) => CAS_INITIALLY_DEFERRED,
                (T::Kw(K::NOT), T::Kw(K::VALID)) => CAS_NOT_VALID,
                (T::Kw(K::NO), T::Kw(K::INHERIT)) => CAS_NO_INHERIT,
                (T::Kw(K::NOT), T::Kw(K::ENFORCED)) => CAS_NOT_ENFORCED,
                (T::Kw(K::INITIALLY | K::NOT | K::NO), _) => {
                    self.skip()?;
                    return self.syntax_error();
                }
                (T::Kw(K::ENFORCED), _) => CAS_ENFORCED,
                _ => return Ok((bits, first)),
            };
            self.skip()?;
            if b != CAS_DEFERRABLE && b != CAS_ENFORCED {
                self.skip()?;
            }
            if first < 0 {
                first = loc;
            }
            let newspec = bits | b;
            let both = |m: u32| newspec & m == m;
            if both(CAS_NOT_DEFERRABLE | CAS_INITIALLY_DEFERRED) {
                return Err(errors::error!(
                    sqlstate::SYNTAX_ERROR,
                    "constraint declared INITIALLY DEFERRED must be DEFERRABLE"
                )
                .position(self.pos(loc)));
            }
            if both(CAS_NOT_DEFERRABLE | CAS_DEFERRABLE)
                || both(CAS_INITIALLY_IMMEDIATE | CAS_INITIALLY_DEFERRED)
                || both(CAS_NOT_ENFORCED | CAS_ENFORCED)
            {
                return Err(errors::error!(
                    sqlstate::SYNTAX_ERROR,
                    "conflicting constraint properties"
                )
                .position(self.pos(loc)));
            }
            bits = newspec;
        }
    }

    /// processCASbits
    pub(crate) fn process_cas_bits(
        &self,
        bits: u32,
        loc: Loc,
        what: &str,
        t: CasTargets,
    ) -> Result<()> {
        let CasTargets {
            mut deferrable,
            mut initdeferred,
            mut is_enforced,
            mut not_valid,
            mut no_inherit,
        } = t;
        let set = |f: &mut Option<&mut bool>, v: bool| {
            if let Some(f) = f {
                **f = v;
            }
        };
        set(&mut deferrable, false);
        set(&mut initdeferred, false);
        set(&mut not_valid, false);
        set(&mut is_enforced, true);
        let err = |msg: &'static str| -> PgError {
            errmsg(
                sqlstate::FEATURE_NOT_SUPPORTED,
                msg,
                errors::args![what.to_owned()],
            )
            .position(self.pos(loc))
        };
        if bits & (CAS_DEFERRABLE | CAS_INITIALLY_DEFERRED) != 0 {
            if deferrable.is_none() {
                return Err(err("%s constraints cannot be marked DEFERRABLE"));
            }
            set(&mut deferrable, true);
        }
        if bits & CAS_INITIALLY_DEFERRED != 0 {
            if initdeferred.is_none() {
                return Err(err("%s constraints cannot be marked DEFERRABLE"));
            }
            set(&mut initdeferred, true);
        }
        if bits & CAS_NOT_VALID != 0 {
            if not_valid.is_none() {
                return Err(err("%s constraints cannot be marked NOT VALID"));
            }
            set(&mut not_valid, true);
        }
        if bits & CAS_NO_INHERIT != 0 {
            if no_inherit.is_none() {
                return Err(err("%s constraints cannot be marked NO INHERIT"));
            }
            set(&mut no_inherit, true);
        }
        if bits & CAS_NOT_ENFORCED != 0 {
            if is_enforced.is_none() {
                return Err(err("%s constraints cannot be marked NOT ENFORCED"));
            }
            set(&mut is_enforced, false);
            set(&mut not_valid, true);
        }
        if bits & CAS_ENFORCED != 0 {
            if is_enforced.is_none() {
                return Err(err("%s constraints cannot be marked ENFORCED"));
            }
            set(&mut is_enforced, true);
        }
        Ok(())
    }

    /// ConstraintElem
    fn constraint_elem(&mut self) -> Result<Constraint> {
        let loc = self.loc()?;
        match self.tok()? {
            T::Kw(K::CHECK) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Check, loc);
                c.raw_expr = Some(self.paren_a_expr()?);
                let (bits, bl) = self.constraint_attribute_spec()?;
                let (mut e, mut sv, mut ni) = (false, false, false);
                self.process_cas_bits(
                    bits,
                    bl,
                    "CHECK",
                    CasTargets {
                        is_enforced: Some(&mut e),
                        not_valid: Some(&mut sv),
                        no_inherit: Some(&mut ni),
                        ..CasTargets::default()
                    },
                )?;
                (c.is_enforced, c.skip_validation, c.is_no_inherit) = (e, sv, ni);
                c.initially_valid = !c.skip_validation;
                Ok(c)
            }
            T::Kw(K::NOT) => {
                self.skip()?;
                self.expect_kw(K::NULL_P)?;
                let mut c = constraint(ConstrType::NotNull, loc);
                c.keys = vec![self.col_id()?];
                let (bits, bl) = self.constraint_attribute_spec()?;
                let (mut sv, mut ni) = (false, false);
                self.process_cas_bits(
                    bits,
                    bl,
                    "NOT NULL",
                    CasTargets {
                        not_valid: Some(&mut sv),
                        no_inherit: Some(&mut ni),
                        ..CasTargets::default()
                    },
                )?;
                (c.skip_validation, c.is_no_inherit) = (sv, ni);
                c.initially_valid = !c.skip_validation;
                Ok(c)
            }
            T::Kw(k @ (K::UNIQUE | K::PRIMARY)) => {
                self.skip()?;
                let (ct, what) = if k == K::UNIQUE {
                    (ConstrType::Unique, "UNIQUE")
                } else {
                    self.expect_kw(K::KEY)?;
                    (ConstrType::Primary, "PRIMARY KEY")
                };
                let mut c = constraint(ct, loc);
                if self.kw(K::USING)? {
                    // ExistingIndex: USING INDEX name
                    self.skip()?;
                    self.expect_kw(K::INDEX)?;
                    c.indexname = Some(self.name()?);
                } else {
                    if k == K::UNIQUE {
                        c.nulls_not_distinct = !self.opt_unique_null_treatment()?;
                    }
                    self.expect(T::Ch('('))?;
                    c.keys = self.name_list()?;
                    c.without_overlaps = self.opt_without_overlaps()?;
                    self.expect(T::Ch(')'))?;
                    c.including = self.opt_c_include()?;
                    c.options = self.opt_definition()?;
                    c.indexspace = self.opt_cons_table_space()?;
                }
                let (bits, bl) = self.constraint_attribute_spec()?;
                let (mut d, mut i) = (false, false);
                self.process_cas_bits(
                    bits,
                    bl,
                    what,
                    CasTargets {
                        deferrable: Some(&mut d),
                        initdeferred: Some(&mut i),
                        ..CasTargets::default()
                    },
                )?;
                (c.deferrable, c.initdeferred) = (d, i);
                Ok(c)
            }
            T::Kw(K::EXCLUDE) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Exclusion, loc);
                c.access_method = Some(self.access_method_clause()?);
                self.expect(T::Ch('('))?;
                loop {
                    let e = self.index_elem()?;
                    self.expect_kw(K::WITH)?;
                    let op = if self.kw(K::OPERATOR)? && self.tok_n(1)? == T::Ch('(') {
                        self.skip()?;
                        self.skip()?;
                        let op = self.any_operator()?;
                        self.expect(T::Ch(')'))?;
                        op
                    } else {
                        self.any_operator()?
                    };
                    c.exclusions.push((e, op));
                    if !self.eat(T::Ch(','))? {
                        break;
                    }
                }
                self.expect(T::Ch(')'))?;
                c.including = self.opt_c_include()?;
                c.options = self.opt_definition()?;
                c.indexspace = self.opt_cons_table_space()?;
                if self.eat_kw(K::WHERE)? {
                    c.where_clause = Some(self.paren_a_expr()?);
                }
                let (bits, bl) = self.constraint_attribute_spec()?;
                let (mut d, mut i) = (false, false);
                self.process_cas_bits(
                    bits,
                    bl,
                    "EXCLUDE",
                    CasTargets {
                        deferrable: Some(&mut d),
                        initdeferred: Some(&mut i),
                        ..CasTargets::default()
                    },
                )?;
                (c.deferrable, c.initdeferred) = (d, i);
                Ok(c)
            }
            T::Kw(K::FOREIGN) => {
                self.skip()?;
                self.expect_kw(K::KEY)?;
                let mut c = constraint(ConstrType::Foreign, loc);
                self.expect(T::Ch('('))?;
                c.fk_attrs = self.name_list_before_period()?;
                if let Some(p) = self.optional_period_name()? {
                    c.fk_attrs.push(p);
                    c.fk_with_period = true;
                }
                self.expect(T::Ch(')'))?;
                self.expect_kw(K::REFERENCES)?;
                c.pktable = Some(self.qualified_name()?);
                if self.eat(T::Ch('('))? {
                    c.pk_attrs = self.name_list_before_period()?;
                    if let Some(p) = self.optional_period_name()? {
                        c.pk_attrs.push(p);
                        c.pk_with_period = true;
                    }
                    self.expect(T::Ch(')'))?;
                }
                c.fk_matchtype = self.key_match()?;
                let (upd, del) = self.key_actions()?;
                c.fk_upd_action = upd.action;
                c.fk_del_action = del.action;
                c.fk_del_set_cols = del.cols;
                let (bits, bl) = self.constraint_attribute_spec()?;
                let (mut d, mut i, mut e, mut sv) = (false, false, false, false);
                self.process_cas_bits(
                    bits,
                    bl,
                    "FOREIGN KEY",
                    CasTargets {
                        deferrable: Some(&mut d),
                        initdeferred: Some(&mut i),
                        is_enforced: Some(&mut e),
                        not_valid: Some(&mut sv),
                        ..CasTargets::default()
                    },
                )?;
                (
                    c.deferrable,
                    c.initdeferred,
                    c.is_enforced,
                    c.skip_validation,
                ) = (d, i, e, sv);
                c.initially_valid = !c.skip_validation;
                Ok(c)
            }
            _ => self.syntax_error(),
        }
    }

    /// columnList that stops before `, PERIOD col`.
    fn name_list_before_period(&mut self) -> Result<Vec<String>> {
        let mut v = vec![self.col_id()?];
        while self.tok()? == T::Ch(',')
            && !(self.tok_n(1)? == T::Kw(K::PERIOD) && is_col_id(self.tok_n(2)?))
        {
            self.skip()?;
            v.push(self.col_id()?);
        }
        Ok(v)
    }

    /// optionalPeriodName: ',' PERIOD columnElem
    fn optional_period_name(&mut self) -> Result<Option<String>> {
        if self.tok()? == T::Ch(',') && self.tok_n(1)? == T::Kw(K::PERIOD) {
            self.skip()?;
            self.skip()?;
            return Ok(Some(self.col_id()?));
        }
        Ok(None)
    }

    /// opt_without_overlaps: WITHOUT OVERLAPS
    fn opt_without_overlaps(&mut self) -> Result<bool> {
        if matches!(self.tok()?, T::Kw(K::WITHOUT) | T::WithoutLa) {
            self.skip()?;
            self.expect_kw(K::OVERLAPS)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// opt_c_include: INCLUDE '(' columnList ')'
    fn opt_c_include(&mut self) -> Result<Vec<String>> {
        if self.eat_kw(K::INCLUDE)? {
            return self.column_list();
        }
        Ok(Vec::new())
    }

    pub(crate) fn paren_a_expr(&mut self) -> Result<Node> {
        self.expect(T::Ch('('))?;
        let e = self.a_expr()?;
        self.expect(T::Ch(')'))?;
        Ok(e)
    }

    /// opt_unique_null_treatment: true unless NULLS NOT DISTINCT
    pub(crate) fn opt_unique_null_treatment(&mut self) -> Result<bool> {
        if !self.eat_kw(K::NULLS_P)? {
            return Ok(true);
        }
        let not = self.eat_kw(K::NOT)?;
        self.expect_kw(K::DISTINCT)?;
        Ok(!not)
    }

    /// opt_no_inherit: NO INHERIT
    fn opt_no_inherit(&mut self) -> Result<bool> {
        if self.kw_then(K::NO, K::INHERIT)? {
            return Ok(true);
        }
        Ok(false)
    }

    /// PartitionSpec: PARTITION BY ColId '(' part_params ')'
    fn partition_spec(&mut self) -> Result<PartitionSpec> {
        let location = self.expect_kw(K::PARTITION)?;
        self.expect_kw(K::BY)?;
        let (strategy_name, sloc) = self.col_id_loc()?;
        self.expect(T::Ch('('))?;
        let mut part_params = Vec::new();
        loop {
            let location = self.loc()?;
            let (name, expr) = if self.tok()? == T::Ch('(') {
                (None, Some(self.paren_a_expr()?))
            } else if self.func_expr_windowless_start()? {
                (None, Some(self.func_expr_windowless()?))
            } else {
                (Some(self.col_id()?), None)
            };
            let collation = self.opt_collate()?;
            let opclass = if is_col_id(self.tok()?) {
                self.any_name()?
            } else {
                Vec::new()
            };
            part_params.push(PartitionElem {
                name,
                expr,
                collation,
                opclass,
                location,
            });
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        self.expect(T::Ch(')'))?;
        // parsePartitionStrategy runs when the rule is reduced.
        let strategy = strategy_name;
        let strategy = match strategy.to_ascii_lowercase().as_str() {
            "list" => PARTITION_STRATEGY_LIST,
            "range" => PARTITION_STRATEGY_RANGE,
            "hash" => PARTITION_STRATEGY_HASH,
            _ => {
                return Err(errors::error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized partitioning strategy \"%s\"",
                    strategy
                )
                .position(self.pos(sloc)));
            }
        };
        Ok(PartitionSpec {
            strategy,
            part_params,
            location,
        })
    }

    /// opt_collate: COLLATE any_name
    fn opt_collate(&mut self) -> Result<Vec<String>> {
        if self.eat_kw(K::COLLATE)? {
            return self.any_name();
        }
        Ok(Vec::new())
    }

    /// PartitionBoundSpec
    pub(crate) fn partition_bound_spec(&mut self) -> Result<PartitionBoundSpec> {
        let loc = self.loc()?;
        if self.eat_kw(K::DEFAULT)? {
            return Ok(PartitionBoundSpec {
                is_default: true,
                location: loc,
                ..PartitionBoundSpec::default()
            });
        }
        self.expect_kw(K::FOR)?;
        self.expect_kw(K::VALUES)?;
        // @3: the WITH / IN / FROM after VALUES.
        let vloc = self.loc()?;
        let mut b = PartitionBoundSpec {
            location: vloc,
            ..PartitionBoundSpec::default()
        };
        match self.tok()? {
            T::Kw(K::WITH) => {
                self.skip()?;
                self.expect(T::Ch('('))?;
                b.strategy = PARTITION_STRATEGY_HASH;
                b.modulus = -1;
                b.remainder = -1;
                loop {
                    let oloc = self.loc()?;
                    let name = self.non_reserved_word()?;
                    let (v, _) = self.iconst()?;
                    match name.as_str() {
                        "modulus" | "remainder" => {
                            let slot = if name == "modulus" {
                                &mut b.modulus
                            } else {
                                &mut b.remainder
                            };
                            if *slot != -1 {
                                let msg = if name == "modulus" {
                                    "modulus for hash partition provided more than once"
                                } else {
                                    "remainder for hash partition provided more than once"
                                };
                                return Err(errmsg(sqlstate::DUPLICATE_OBJECT, msg, Vec::new())
                                    .position(self.pos(oloc)));
                            }
                            *slot = v;
                        }
                        _ => {
                            return Err(errors::error!(
                                sqlstate::SYNTAX_ERROR,
                                "unrecognized hash partition bound specification \"%s\"",
                                name
                            )
                            .position(self.pos(oloc)));
                        }
                    }
                    if !self.eat(T::Ch(','))? {
                        break;
                    }
                }
                self.expect(T::Ch(')'))?;
                for (v, msg) in [
                    (b.modulus, "modulus for hash partition must be specified"),
                    (
                        b.remainder,
                        "remainder for hash partition must be specified",
                    ),
                ] {
                    if v == -1 {
                        return Err(errmsg(sqlstate::SYNTAX_ERROR, msg, Vec::new())
                            .position(self.pos(vloc)));
                    }
                }
            }
            T::Kw(K::IN_P) => {
                self.skip()?;
                self.expect(T::Ch('('))?;
                b.strategy = PARTITION_STRATEGY_LIST;
                b.listdatums = self.expr_list()?;
                self.expect(T::Ch(')'))?;
            }
            _ => {
                self.expect_kw(K::FROM)?;
                self.expect(T::Ch('('))?;
                b.strategy = PARTITION_STRATEGY_RANGE;
                b.lowerdatums = self.expr_list()?;
                self.expect(T::Ch(')'))?;
                self.expect_kw(K::TO)?;
                self.expect(T::Ch('('))?;
                b.upperdatums = self.expr_list()?;
                self.expect(T::Ch(')'))?;
            }
        }
        Ok(b)
    }

    // ---- CREATE INDEX ----

    /// IndexStmt, at UNIQUE or INDEX.
    fn index_stmt(&mut self) -> Result<Stmt> {
        let unique = self.eat_kw(K::UNIQUE)?;
        self.expect_kw(K::INDEX)?;
        let concurrent = self.eat_kw(K::CONCURRENTLY)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let idxname = if if_not_exists {
            Some(self.name()?)
        } else if self.kw(K::ON)? {
            None
        } else {
            Some(self.name()?)
        };
        self.expect_kw(K::ON)?;
        let relation = self.relation_expr()?;
        let access_method = self.access_method_clause()?;
        self.expect(T::Ch('('))?;
        let index_params = self.index_params()?;
        self.expect(T::Ch(')'))?;
        let index_including_params = if self.eat_kw(K::INCLUDE)? {
            self.expect(T::Ch('('))?;
            let v = self.index_params()?;
            self.expect(T::Ch(')'))?;
            v
        } else {
            Vec::new()
        };
        let nulls_not_distinct = !self.opt_unique_null_treatment()?;
        let options = self.opt_reloptions()?;
        let table_space = self.opt_table_space()?;
        let where_clause = self.where_clause()?;
        Ok(Stmt::Index(Box::new(IndexStmt {
            idxname,
            relation: Some(relation),
            access_method: Some(access_method),
            table_space,
            index_params,
            index_including_params,
            options,
            where_clause,
            unique,
            nulls_not_distinct,
            concurrent,
            if_not_exists,
            ..IndexStmt::default()
        })))
    }

    /// access_method_clause: USING name | empty (DEFAULT_INDEX_TYPE)
    fn access_method_clause(&mut self) -> Result<String> {
        if self.eat_kw(K::USING)? {
            return self.name();
        }
        Ok("btree".into())
    }

    fn index_params(&mut self) -> Result<Vec<IndexElem>> {
        let mut v = vec![self.index_elem()?];
        while self.eat(T::Ch(','))? {
            v.push(self.index_elem()?);
        }
        Ok(v)
    }

    /// index_elem: (ColId | func_expr_windowless | '(' a_expr ')') index_elem_options
    pub(crate) fn index_elem(&mut self) -> Result<IndexElem> {
        let location = self.loc()?;
        let mut e = IndexElem {
            location,
            ..IndexElem::default()
        };
        if self.tok()? == T::Ch('(') {
            e.expr = Some(self.paren_a_expr()?);
        } else if self.func_expr_windowless_start()? {
            e.expr = Some(self.func_expr_windowless()?);
        } else {
            e.name = Some(self.col_id()?);
        }
        e.collation = self.opt_collate()?;
        if is_col_id(self.tok()?) && !(self.tok()? == T::NullsLa) {
            e.opclass = self.any_name()?;
            if self.tok()? == T::Ch('(') {
                e.opclassopts = self.reloptions()?;
            }
        }
        e.ordering = match self.tok()? {
            T::Kw(K::ASC) => {
                self.skip()?;
                SortByDir::Asc
            }
            T::Kw(K::DESC) => {
                self.skip()?;
                SortByDir::Desc
            }
            _ => SortByDir::Default,
        };
        e.nulls_ordering = self.opt_nulls_order()?;
        Ok(e)
    }

    /// opt_nulls_order: NULLS_LA FIRST | NULLS_LA LAST
    pub(crate) fn opt_nulls_order(&mut self) -> Result<SortByNulls> {
        if self.eat(T::NullsLa)? {
            if self.eat_kw(K::FIRST_P)? {
                return Ok(SortByNulls::First);
            }
            self.expect_kw(K::LAST_P)?;
            return Ok(SortByNulls::Last);
        }
        Ok(SortByNulls::Default)
    }

    // ---- views ----

    /// ViewStmt after CREATE [OR REPLACE] OptTemp.
    fn view_stmt(&mut self, replace: bool, persistence: u8) -> Result<Stmt> {
        let recursive = self.eat_kw(K::RECURSIVE)?;
        self.expect_kw(K::VIEW)?;
        let mut view = self.qualified_name()?;
        view.relpersistence = persistence;
        let aliases = if recursive {
            self.column_list()?
        } else {
            self.opt_column_list()?
        };
        let options = self.opt_reloptions()?;
        self.expect_kw(K::AS)?;
        let query = self.select_stmt()?;
        let cloc = self.loc()?;
        let with_check_option = self.opt_check_option()?;
        let query = if recursive {
            if with_check_option != ViewCheckOption::NoCheckOption {
                return Err(errors::error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "WITH CHECK OPTION not supported on recursive views"
                )
                .position(self.pos(cloc)));
            }
            make_recursive_view_select(&view.relname, &aliases, query)
        } else {
            query
        };
        Ok(Stmt::View(Box::new(ViewStmt {
            view,
            aliases,
            query: Box::new(Stmt::Select(Box::new(query))),
            replace,
            options,
            with_check_option,
        })))
    }

    /// opt_check_option
    fn opt_check_option(&mut self) -> Result<ViewCheckOption> {
        if !self.kw(K::WITH)? {
            return Ok(ViewCheckOption::NoCheckOption);
        }
        self.skip()?;
        let v = match self.tok()? {
            T::Kw(K::CASCADED) => {
                self.skip()?;
                ViewCheckOption::CascadedCheckOption
            }
            T::Kw(K::LOCAL) => {
                self.skip()?;
                ViewCheckOption::LocalCheckOption
            }
            _ => ViewCheckOption::CascadedCheckOption,
        };
        self.expect_kw(K::CHECK)?;
        self.expect_kw(K::OPTION)?;
        Ok(v)
    }

    // ---- sequences ----

    /// CreateSeqStmt, at SEQUENCE.
    fn create_seq_stmt(&mut self, persistence: u8) -> Result<Stmt> {
        self.expect_kw(K::SEQUENCE)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let mut sequence = self.qualified_name()?;
        sequence.relpersistence = persistence;
        let options = self.opt_seq_opt_list()?;
        Ok(Stmt::CreateSeq(Box::new(CreateSeqStmt {
            sequence,
            options,
            for_identity: false,
            if_not_exists,
        })))
    }

    /// OptSeqOptList
    pub(crate) fn opt_seq_opt_list(&mut self) -> Result<Vec<DefElem>> {
        let mut v = Vec::new();
        while let Some(d) = self.seq_opt_elem()? {
            v.push(d);
        }
        Ok(v)
    }

    /// SeqOptList (at least one)
    pub(crate) fn seq_opt_list(&mut self) -> Result<Vec<DefElem>> {
        let v = self.opt_seq_opt_list()?;
        if v.is_empty() {
            return self.syntax_error();
        }
        Ok(v)
    }

    /// OptParenthesizedSeqOptList
    fn opt_parenthesized_seq_opt_list(&mut self) -> Result<Vec<DefElem>> {
        if self.eat(T::Ch('('))? {
            let v = self.seq_opt_list()?;
            self.expect(T::Ch(')'))?;
            return Ok(v);
        }
        Ok(Vec::new())
    }

    /// SeqOptElem, or None if the current token doesn't start one.
    pub(crate) fn seq_opt_elem(&mut self) -> Result<Option<DefElem>> {
        let loc = self.loc()?;
        let d = |name: &str, arg| Some(defelem(name, arg, loc));
        Ok(match self.tok()? {
            T::Kw(K::AS) => {
                self.skip()?;
                let t = self.simple_typename_pub()?;
                d("as", Some(Node::TypeName(Box::new(t))))
            }
            T::Kw(K::CACHE) => {
                self.skip()?;
                d("cache", Some(self.numeric_only_value()?))
            }
            T::Kw(K::CYCLE) => {
                self.skip()?;
                d("cycle", Some(Node::Boolean(true)))
            }
            T::Kw(K::NO) => match self.tok_n(1)? {
                T::Kw(K::CYCLE) => {
                    self.skip()?;
                    self.skip()?;
                    d("cycle", Some(Node::Boolean(false)))
                }
                T::Kw(K::MAXVALUE) => {
                    self.skip()?;
                    self.skip()?;
                    d("maxvalue", None)
                }
                T::Kw(K::MINVALUE) => {
                    self.skip()?;
                    self.skip()?;
                    d("minvalue", None)
                }
                _ => {
                    self.skip()?;
                    return self.syntax_error();
                }
            },
            T::Kw(K::INCREMENT) => {
                self.skip()?;
                self.eat_kw(K::BY)?;
                d("increment", Some(self.numeric_only_value()?))
            }
            T::Kw(K::LOGGED) => {
                self.skip()?;
                d("logged", None)
            }
            T::Kw(K::UNLOGGED) => {
                self.skip()?;
                d("unlogged", None)
            }
            T::Kw(K::MAXVALUE) => {
                self.skip()?;
                d("maxvalue", Some(self.numeric_only_value()?))
            }
            T::Kw(K::MINVALUE) => {
                self.skip()?;
                d("minvalue", Some(self.numeric_only_value()?))
            }
            T::Kw(K::OWNED) => {
                self.skip()?;
                self.expect_kw(K::BY)?;
                d("owned_by", Some(common::names_node(self.any_name()?)))
            }
            T::Kw(K::SEQUENCE) => {
                self.skip()?;
                self.expect_kw(K::NAME_P)?;
                d("sequence_name", Some(common::names_node(self.any_name()?)))
            }
            T::Kw(K::START) => {
                self.skip()?;
                self.opt_with()?;
                d("start", Some(self.numeric_only_value()?))
            }
            T::Kw(K::RESTART) => {
                self.skip()?;
                if matches!(self.tok()?, T::Kw(K::WITH) | T::WithLa)
                    || self.starts_numeric_loose()?
                {
                    self.opt_with()?;
                    d("restart", Some(self.numeric_only_value()?))
                } else {
                    d("restart", None)
                }
            }
            _ => return Ok(None),
        })
    }

    // ---- domains, types ----

    /// CreateDomainStmt
    fn create_domain_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::DOMAIN_P)?;
        let domainname = self.any_name()?;
        self.opt_as()?;
        let type_name = self.typename()?;
        let (constraints, coll_clause) = self.col_qual_list()?;
        Ok(Stmt::CreateDomain(Box::new(CreateDomainStmt {
            domainname,
            type_name,
            coll_clause,
            constraints,
        })))
    }

    /// DomainConstraint: [CONSTRAINT name] (CHECK '(' a_expr ')' | NOT NULL) ConstraintAttributeSpec
    pub(crate) fn domain_constraint(&mut self) -> Result<Constraint> {
        let loc = self.loc()?;
        let conname = if self.eat_kw(K::CONSTRAINT)? {
            Some(self.name()?)
        } else {
            None
        };
        let eloc = self.loc()?;
        let mut c = match self.tok()? {
            T::Kw(K::CHECK) => {
                self.skip()?;
                let mut c = constraint(ConstrType::Check, eloc);
                c.raw_expr = Some(self.paren_a_expr()?);
                let (bits, bl) = self.constraint_attribute_spec()?;
                let (mut sv, mut ni) = (false, false);
                self.process_cas_bits(
                    bits,
                    bl,
                    "CHECK",
                    CasTargets {
                        not_valid: Some(&mut sv),
                        no_inherit: Some(&mut ni),
                        ..CasTargets::default()
                    },
                )?;
                (c.skip_validation, c.is_no_inherit) = (sv, ni);
                c.is_enforced = true;
                c.initially_valid = !c.skip_validation;
                c
            }
            T::Kw(K::NOT) => {
                self.skip()?;
                self.expect_kw(K::NULL_P)?;
                let mut c = constraint(ConstrType::NotNull, eloc);
                c.keys = vec!["value".into()];
                let (bits, bl) = self.constraint_attribute_spec()?;
                self.process_cas_bits(bits, bl, "NOT NULL", CasTargets::default())?;
                c.initially_valid = true;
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

    /// CREATE TYPE ... (DefineStmt, CompositeTypeStmt, CreateEnumStmt, CreateRangeStmt)
    fn create_type_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::TYPE_P)?;
        let nloc = self.loc()?;
        let defnames = self.any_name()?;
        if self.eat_kw(K::AS)? {
            match self.tok()? {
                T::Kw(K::ENUM_P) => {
                    self.skip()?;
                    self.expect(T::Ch('('))?;
                    let mut vals = Vec::new();
                    if self.tok()? != T::Ch(')') {
                        loop {
                            vals.push(self.sconst()?.0);
                            if !self.eat(T::Ch(','))? {
                                break;
                            }
                        }
                    }
                    self.expect(T::Ch(')'))?;
                    return Ok(Stmt::CreateEnum(Box::new(CreateEnumStmt {
                        type_name: defnames,
                        vals,
                    })));
                }
                T::Kw(K::RANGE) => {
                    self.skip()?;
                    let params = self.definition()?;
                    return Ok(Stmt::CreateRange(Box::new(CreateRangeStmt {
                        type_name: defnames,
                        params,
                    })));
                }
                _ => {
                    self.expect(T::Ch('('))?;
                    let mut coldeflist = Vec::new();
                    if self.tok()? != T::Ch(')') {
                        loop {
                            coldeflist.push(self.table_func_element()?);
                            if !self.eat(T::Ch(','))? {
                                break;
                            }
                        }
                    }
                    self.expect(T::Ch(')'))?;
                    let typevar = self.range_var_from_any_name(defnames, nloc)?;
                    return Ok(Stmt::CompositeType(Box::new(CompositeTypeStmt {
                        typevar,
                        coldeflist,
                    })));
                }
            }
        }
        let definition = if self.tok()? == T::Ch('(') {
            self.definition()?
        } else {
            Vec::new()
        };
        Ok(define(ObjectType::Type, defnames, definition))
    }

    /// TableFuncElement: ColId Typename opt_collate_clause
    pub(crate) fn table_func_element(&mut self) -> Result<ColumnDef> {
        let (colname, location) = self.col_id_loc()?;
        let type_name = self.typename()?;
        let coll_clause = self.opt_collate_clause()?;
        Ok(ColumnDef {
            colname,
            type_name,
            is_local: true,
            coll_clause,
            location,
            ..ColumnDef::default()
        })
    }

    /// opt_collate_clause: COLLATE any_name
    pub(crate) fn opt_collate_clause(&mut self) -> Result<Option<CollateClause>> {
        let location = self.loc()?;
        if self.eat_kw(K::COLLATE)? {
            return Ok(Some(CollateClause {
                arg: None,
                collname: self.any_name()?,
                location,
            }));
        }
        Ok(None)
    }

    /// makeRangeVarFromAnyName
    pub(crate) fn range_var_from_any_name(
        &self,
        mut names: Vec<String>,
        loc: Loc,
    ) -> Result<RangeVar> {
        let mut r = range_var(String::new(), loc);
        r.inh = false; // makeNode, not makeRangeVar
        match names.len() {
            1 => r.relname = names.remove(0),
            2 => {
                r.relname = names.pop().expect("2");
                r.schemaname = names.pop();
            }
            3 => {
                r.relname = names.pop().expect("3");
                r.schemaname = names.pop();
                r.catalogname = names.pop();
            }
            _ => {
                return Err(errors::error!(
                    sqlstate::SYNTAX_ERROR,
                    "improper qualified name (too many dotted names): %s",
                    names.join(".")
                )
                .position(self.pos(loc)));
            }
        }
        Ok(r)
    }

    /// CREATE OPERATOR any_operator definition | CREATE OPERATOR CLASS/FAMILY
    fn create_operator_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::OPERATOR)?;
        match self.tok()? {
            T::Kw(K::CLASS) if self.tok_n(1)? != T::Ch('.') => {
                self.skip()?;
                let opclassname = self.any_name()?;
                let is_default = self.eat_kw(K::DEFAULT)?;
                self.expect_kw(K::FOR)?;
                self.expect_kw(K::TYPE_P)?;
                let datatype = self.typename()?;
                self.expect_kw(K::USING)?;
                let amname = self.name()?;
                let opfamilyname = if self.eat_kw(K::FAMILY)? {
                    self.any_name()?
                } else {
                    Vec::new()
                };
                self.expect_kw(K::AS)?;
                let items = self.opclass_item_list()?;
                Ok(Stmt::CreateOpClass(Box::new(CreateOpClassStmt {
                    opclassname,
                    opfamilyname,
                    amname,
                    datatype,
                    items,
                    is_default,
                })))
            }
            T::Kw(K::FAMILY) if self.tok_n(1)? != T::Ch('.') => {
                self.skip()?;
                let opfamilyname = self.any_name()?;
                self.expect_kw(K::USING)?;
                let amname = self.name()?;
                Ok(Stmt::CreateOpFamily(Box::new(CreateOpFamilyStmt {
                    opfamilyname,
                    amname,
                })))
            }
            _ => {
                let defnames = self.any_operator()?;
                let definition = self.definition()?;
                Ok(define(ObjectType::Operator, defnames, definition))
            }
        }
    }

    /// opclass_item_list
    pub(crate) fn opclass_item_list(&mut self) -> Result<Vec<CreateOpClassItem>> {
        let mut v = Vec::new();
        loop {
            let item = match self.tok()? {
                T::Kw(K::OPERATOR) => {
                    self.skip()?;
                    let (number, _) = self.iconst()?;
                    let objname = self.any_operator()?;
                    let name = if self.tok()? == T::Ch('(') {
                        ObjectWithArgs {
                            objname,
                            objargs: self.oper_argtypes()?,
                            ..ObjectWithArgs::default()
                        }
                    } else {
                        ObjectWithArgs {
                            objname,
                            ..ObjectWithArgs::default()
                        }
                    };
                    // opclass_purpose
                    let order_family = if self.eat_kw(K::FOR)? {
                        if self.eat_kw(K::SEARCH)? {
                            Vec::new()
                        } else {
                            self.expect_kw(K::ORDER)?;
                            self.expect_kw(K::BY)?;
                            self.any_name()?
                        }
                    } else {
                        Vec::new()
                    };
                    CreateOpClassItem {
                        itemtype: OPCLASS_ITEM_OPERATOR,
                        name: Some(name),
                        number,
                        order_family,
                        ..CreateOpClassItem::default()
                    }
                }
                T::Kw(K::FUNCTION) => {
                    self.skip()?;
                    let (number, _) = self.iconst()?;
                    let class_args = if self.eat(T::Ch('('))? {
                        let v = self.type_name_list()?;
                        self.expect(T::Ch(')'))?;
                        v
                    } else {
                        Vec::new()
                    };
                    CreateOpClassItem {
                        itemtype: OPCLASS_ITEM_FUNCTION,
                        name: Some(self.function_with_argtypes()?),
                        number,
                        class_args,
                        ..CreateOpClassItem::default()
                    }
                }
                T::Kw(K::STORAGE) => {
                    self.skip()?;
                    CreateOpClassItem {
                        itemtype: OPCLASS_ITEM_STORAGETYPE,
                        storedtype: Some(self.typename()?),
                        ..CreateOpClassItem::default()
                    }
                }
                _ => return self.syntax_error(),
            };
            v.push(item);
            if !self.eat(T::Ch(','))? {
                return Ok(v);
            }
        }
    }

    /// CREATE COLLATION [IF NOT EXISTS] any_name (definition | FROM any_name)
    fn create_collation_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::COLLATION)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let defnames = self.any_name()?;
        let definition = if self.kw(K::FROM)? {
            self.skip()?;
            let loc = self.loc()?;
            let from = self.any_name()?;
            vec![defelem("from", Some(common::names_node(from)), loc)]
        } else {
            self.definition()?
        };
        let mut s = define(ObjectType::Collation, defnames, definition);
        if let Stmt::Define(d) = &mut s {
            d.if_not_exists = if_not_exists;
        }
        Ok(s)
    }

    /// CREATE TEXT SEARCH PARSER/DICTIONARY/TEMPLATE/CONFIGURATION any_name definition
    fn create_ts_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::TEXT_P)?;
        self.expect_kw(K::SEARCH)?;
        let kind = match self.tok()? {
            T::Kw(K::PARSER) => ObjectType::TsParser,
            T::Kw(K::DICTIONARY) => ObjectType::TsDictionary,
            T::Kw(K::TEMPLATE) => ObjectType::TsTemplate,
            T::Kw(K::CONFIGURATION) => ObjectType::TsConfiguration,
            _ => return self.syntax_error(),
        };
        self.skip()?;
        let defnames = self.any_name()?;
        let definition = self.definition()?;
        Ok(define(kind, defnames, definition))
    }

    /// CreateStatsStmt
    fn create_stats_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::STATISTICS)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let defnames = if if_not_exists || self.tok()? != T::Kw(K::ON) && self.tok()? != T::Ch('(')
        {
            self.any_name()?
        } else {
            Vec::new()
        };
        let stat_types = self.opt_name_list()?;
        self.expect_kw(K::ON)?;
        let mut exprs = Vec::new();
        loop {
            exprs.push(if self.tok()? == T::Ch('(') {
                StatsElem {
                    name: None,
                    expr: Some(self.paren_a_expr()?),
                }
            } else if self.func_expr_windowless_start()? {
                StatsElem {
                    name: None,
                    expr: Some(self.func_expr_windowless()?),
                }
            } else {
                StatsElem {
                    name: Some(self.col_id()?),
                    expr: None,
                }
            });
            if !self.eat(T::Ch(','))? {
                break;
            }
        }
        self.expect_kw(K::FROM)?;
        let relations = self.from_list()?;
        Ok(Stmt::CreateStats(Box::new(CreateStatsStmt {
            defnames,
            stat_types,
            exprs,
            relations,
            stxcomment: None,
            transformed: false,
            if_not_exists,
        })))
    }

    /// CreatedbStmt
    fn createdb_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::DATABASE)?;
        let dbname = self.name()?;
        self.opt_with()?;
        let options = self.createdb_opt_list()?;
        Ok(Stmt::Createdb(Box::new(CreatedbStmt { dbname, options })))
    }

    /// createdb_opt_list (possibly empty)
    pub(crate) fn createdb_opt_list(&mut self) -> Result<Vec<DefElem>> {
        let mut v = Vec::new();
        loop {
            let loc = self.loc()?;
            let name = match self.tok()? {
                T::Ident => name_text(self.next()?),
                T::Kw(K::CONNECTION) => {
                    self.skip()?;
                    self.expect_kw(K::LIMIT)?;
                    "connection_limit".into()
                }
                T::Kw(k @ (K::ENCODING | K::LOCATION | K::OWNER | K::TABLESPACE | K::TEMPLATE)) => {
                    self.skip()?;
                    k.text().into()
                }
                _ => return Ok(v),
            };
            self.opt_equal()?;
            let arg = if self.eat_kw(K::DEFAULT)? {
                None
            } else if self.starts_numeric_loose()? {
                Some(self.numeric_only_value()?)
            } else {
                Some(Node::String(self.opt_boolean_or_string()?))
            };
            v.push(defelem(&name, arg, loc));
        }
    }

    /// CreateTableSpaceStmt
    fn create_table_space_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::TABLESPACE)?;
        let tablespacename = self.name()?;
        let owner = if self.eat_kw(K::OWNER)? {
            Some(self.role_spec()?)
        } else {
            None
        };
        self.expect_kw(K::LOCATION)?;
        let location = self.sconst()?.0;
        let options = self.opt_reloptions()?;
        Ok(Stmt::CreateTableSpace(Box::new(CreateTableSpaceStmt {
            tablespacename,
            owner,
            location,
            options,
        })))
    }

    /// CreateSchemaStmt
    fn create_schema_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::SCHEMA)?;
        let if_not_exists = self.opt_if_not_exists()?;
        let (schemaname, authrole) = if self.kw(K::AUTHORIZATION)? {
            self.skip()?;
            (None, Some(self.role_spec()?))
        } else {
            let n = self.col_id()?;
            if self.eat_kw(K::AUTHORIZATION)? {
                (Some(n), Some(self.role_spec()?))
            } else {
                (Some(n), None)
            }
        };
        let eloc = self.loc()?;
        let mut schema_elts = Vec::new();
        loop {
            match self.tok()? {
                T::Kw(K::CREATE) => {
                    let s = self.schema_create_stmt()?;
                    schema_elts.push(s);
                }
                T::Kw(K::GRANT) => schema_elts.push(self.grant_stmt()?),
                _ => break,
            }
        }
        if if_not_exists && !schema_elts.is_empty() {
            return Err(errors::error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "CREATE SCHEMA IF NOT EXISTS cannot include schema elements"
            )
            .position(self.pos(eloc)));
        }
        Ok(Stmt::CreateSchema(Box::new(CreateSchemaStmt {
            schemaname,
            authrole,
            schema_elts,
            if_not_exists,
        })))
    }

    /// schema_stmt: CreateStmt | IndexStmt | CreateSeqStmt | CreateTrigStmt | ViewStmt
    fn schema_create_stmt(&mut self) -> Result<Stmt> {
        // Only some CREATE forms are allowed; check before dispatching.
        let n = self.tok_n(1)?;
        let ok = matches!(
            n,
            T::Kw(
                K::TABLE
                    | K::TEMP
                    | K::TEMPORARY
                    | K::LOCAL
                    | K::GLOBAL
                    | K::UNLOGGED
                    | K::UNIQUE
                    | K::INDEX
                    | K::SEQUENCE
                    | K::TRIGGER
                    | K::VIEW
                    | K::RECURSIVE
                    | K::OR
                    | K::CONSTRAINT,
            )
        );
        if !ok {
            self.skip()?;
            return self.syntax_error();
        }
        // CREATE OR REPLACE: only triggers and views.
        if n == T::Kw(K::OR)
            && !matches!(
                self.tok_n(3)?,
                T::Kw(
                    K::TRIGGER
                        | K::CONSTRAINT
                        | K::VIEW
                        | K::RECURSIVE
                        | K::TEMP
                        | K::TEMPORARY
                        | K::LOCAL
                        | K::GLOBAL
                )
            )
            && self.tok_n(2)? == T::Kw(K::REPLACE)
        {
            for _ in 0..3 {
                self.skip()?;
            }
            return self.syntax_error();
        }
        self.in_schema = true;
        let s = self.create_stmt();
        self.in_schema = false;
        s
    }
}

fn define(kind: ObjectType, defnames: Vec<String>, definition: Vec<DefElem>) -> Stmt {
    Stmt::Define(Box::new(DefineStmt {
        kind,
        oldstyle: false,
        defnames,
        args: None,
        definition,
        if_not_exists: false,
        replace: false,
    }))
}

/// makeRecursiveViewSelect: `WITH RECURSIVE relname (aliases) AS (query)
/// SELECT aliases FROM relname`.
fn make_recursive_view_select(relname: &str, aliases: &[String], query: SelectStmt) -> SelectStmt {
    let cte = CommonTableExpr {
        ctename: relname.to_owned(),
        aliascolnames: aliases.to_vec(),
        ctematerialized: CTEMaterialize::Default,
        ctequery: Box::new(Stmt::Select(Box::new(query))),
        search_clause: None,
        cycle_clause: None,
        location: -1,
    };
    let target_list = aliases
        .iter()
        .map(|a| ResTarget {
            name: None,
            indirection: Vec::new(),
            val: Some(Node::ColumnRef(ColumnRef {
                fields: vec![ColumnField::String(a.clone())],
                location: -1,
            })),
            location: -1,
        })
        .collect();
    SelectStmt {
        with_clause: Some(WithClause {
            ctes: vec![cte],
            recursive: true,
            location: -1,
        }),
        target_list,
        from_clause: vec![TableRef::RangeVar(range_var(relname.to_owned(), -1))],
        ..SelectStmt::default()
    }
}
