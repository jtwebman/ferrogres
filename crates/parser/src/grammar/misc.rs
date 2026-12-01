//! Utility statements without a common theme: COPY, VACUUM, ANALYZE,
//! EXPLAIN, PREPARE / EXECUTE / DEALLOCATE, cursors (DECLARE, FETCH, MOVE,
//! CLOSE), LOCK, TRUNCATE, LISTEN / UNLISTEN / NOTIFY, LOAD, CHECKPOINT,
//! DISCARD, REINDEX, CLUSTER / REPACK, REFRESH MATERIALIZED VIEW,
//! SET CONSTRAINTS, WAIT FOR, IMPORT FOREIGN SCHEMA.

use super::common::{defelem, str_node};
use super::*;
use errors::sqlstate;

/// CURSOR_OPT_FAST_PLAN (always added by DECLARE).
const CURSOR_OPT_FAST_PLAN: i32 = 0x0100;

impl Parser<'_, '_> {
    /// CopyStmt
    pub(crate) fn copy_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::COPY)?;
        let mut options = Vec::new();
        let (relation, query, attlist) = if self.tok()? == T::Ch('(') {
            // COPY '(' PreparableStmt ')' TO ...
            self.skip()?;
            let q = self.preparable_stmt()?;
            self.expect(T::Ch(')'))?;
            (None, Some(Box::new(q)), Vec::new())
        } else {
            let bloc = self.loc()?;
            if self.eat_kw(K::BINARY)? {
                options.push(defelem("format", Some(str_node("binary")), bloc));
            }
            let r = self.qualified_name()?;
            let cols = self.opt_column_list()?;
            (Some(r), None, cols)
        };
        let to_loc = self.loc()?;
        let is_from = if query.is_some() {
            self.expect_kw(K::TO)?;
            false
        } else if self.eat_kw(K::FROM)? {
            true
        } else {
            self.expect_kw(K::TO)?;
            false
        };
        let is_program = self.eat_kw(K::PROGRAM)?;
        let filename = match self.tok()? {
            T::SConst => Some(self.sconst()?.0),
            T::Kw(K::STDIN | K::STDOUT) => {
                self.skip()?;
                None
            }
            _ => return self.syntax_error(),
        };
        let mut where_clause = None;
        // Where the STDIN/STDOUT-with-PROGRAM error points: copy_delimiter
        // (-1 if empty) for a table, TO for a query.
        let mut prog_loc = to_loc;
        if query.is_none() {
            prog_loc = -1;
            // copy_delimiter: [USING] DELIMITERS Sconst
            if self.kw(K::USING)? {
                prog_loc = self.skip()?;
                if !self.kw(K::DELIMITERS)? {
                    return self.syntax_error();
                }
            }
            if self.kw(K::DELIMITERS)? {
                let l = self.skip()?;
                if prog_loc < 0 {
                    prog_loc = l;
                }
                let s = self.sconst()?.0;
                options.push(defelem("delimiter", Some(Node::String(s)), l));
            }
        }
        self.opt_with()?;
        options.extend(self.copy_options()?);
        let mut wloc = -1;
        if query.is_none() {
            wloc = self.loc()?;
            where_clause = self.where_clause()?;
        }
        if is_program && filename.is_none() {
            return Err(errors::error!(
                sqlstate::SYNTAX_ERROR,
                "STDIN/STDOUT not allowed with PROGRAM"
            )
            .position(self.pos(prog_loc)));
        }
        if !is_from && where_clause.is_some() {
            return Err(errors::error!(
                sqlstate::SYNTAX_ERROR,
                "WHERE clause not allowed with COPY TO"
            )
            .hint(
                "Try the COPY (SELECT ... WHERE ...) TO variant.",
                errors::args![],
            )
            .position(self.pos(wloc)));
        }
        Ok(Stmt::Copy(Box::new(CopyStmt {
            relation,
            query,
            attlist,
            is_from,
            is_program,
            filename,
            options,
            where_clause,
        })))
    }

    /// copy_options: copy_opt_list | '(' copy_generic_opt_list ')'
    fn copy_options(&mut self) -> Result<Vec<DefElem>> {
        let mut v = Vec::new();
        if self.tok()? == T::Ch('(') {
            self.skip()?;
            loop {
                let loc = self.loc()?;
                let name = if self.eat(T::FormatLa)? {
                    "format".to_owned()
                } else {
                    self.col_label()?
                };
                let arg = match self.tok()? {
                    T::Ch('*') => {
                        self.skip()?;
                        Some(Node::AStar)
                    }
                    T::Kw(K::DEFAULT) => {
                        self.skip()?;
                        Some(str_node("default"))
                    }
                    T::Ch('(') => {
                        self.skip()?;
                        let mut l = vec![Node::String(self.opt_boolean_or_string()?)];
                        while self.eat(T::Ch(','))? {
                            l.push(Node::String(self.opt_boolean_or_string()?));
                        }
                        self.expect(T::Ch(')'))?;
                        Some(Node::List(l))
                    }
                    _ if self.starts_boolean_or_string()? => {
                        Some(Node::String(self.opt_boolean_or_string()?))
                    }
                    _ if self.starts_numeric_loose()? => Some(self.numeric_only_value()?),
                    _ => None,
                };
                v.push(defelem(&name, arg, loc));
                if !self.eat(T::Ch(','))? {
                    break;
                }
            }
            self.expect(T::Ch(')'))?;
            return Ok(v);
        }
        loop {
            let loc = self.loc()?;
            let d = |name: &str, arg| defelem(name, arg, loc);
            let item = match self.tok()? {
                T::Kw(K::BINARY) => {
                    self.skip()?;
                    d("format", Some(str_node("binary")))
                }
                T::Kw(K::FREEZE) => {
                    self.skip()?;
                    d("freeze", Some(Node::Boolean(true)))
                }
                T::Kw(k @ (K::DELIMITER | K::NULL_P | K::QUOTE | K::ESCAPE)) => {
                    self.skip()?;
                    self.opt_as()?;
                    let s = self.sconst()?.0;
                    d(k.text(), Some(Node::String(s)))
                }
                T::Kw(K::CSV) => {
                    self.skip()?;
                    d("format", Some(str_node("csv")))
                }
                T::Kw(K::JSON) => {
                    self.skip()?;
                    d("format", Some(str_node("json")))
                }
                T::Kw(K::HEADER_P) => {
                    self.skip()?;
                    d("header", Some(Node::Boolean(true)))
                }
                T::Kw(K::FORCE) => {
                    self.skip()?;
                    let name = match self.tok()? {
                        T::Kw(K::QUOTE) => {
                            self.skip()?;
                            "force_quote"
                        }
                        T::Kw(K::NOT) => {
                            self.skip()?;
                            self.expect_kw(K::NULL_P)?;
                            "force_not_null"
                        }
                        _ => {
                            self.expect_kw(K::NULL_P)?;
                            "force_null"
                        }
                    };
                    let arg = if self.eat(T::Ch('*'))? {
                        Node::AStar
                    } else {
                        Node::List(self.name_list()?.into_iter().map(Node::String).collect())
                    };
                    d(name, Some(arg))
                }
                T::Kw(K::ENCODING) => {
                    self.skip()?;
                    let s = self.sconst()?.0;
                    d("encoding", Some(Node::String(s)))
                }
                _ => return Ok(v),
            };
            v.push(item);
        }
    }

    /// PreparableStmt: SelectStmt | InsertStmt | UpdateStmt | DeleteStmt | MergeStmt
    pub(crate) fn preparable_stmt(&mut self) -> Result<Stmt> {
        match self.tok()? {
            T::Kw(K::SELECT | K::VALUES | K::TABLE | K::WITH) | T::WithLa | T::Ch('(') => {
                self.select_or_with_stmt()
            }
            T::Kw(K::INSERT) => Ok(Stmt::Insert(Box::new(self.insert_stmt(None)?))),
            T::Kw(K::UPDATE) => Ok(Stmt::Update(Box::new(self.update_stmt(None)?))),
            T::Kw(K::DELETE_P) => Ok(Stmt::Delete(Box::new(self.delete_stmt(None)?))),
            T::Kw(K::MERGE) => Ok(Stmt::Merge(Box::new(self.merge_stmt(None)?))),
            _ => self.syntax_error(),
        }
    }

    /// opt_vacuum_relation_list
    fn opt_vacuum_relation_list(&mut self) -> Result<Vec<VacuumRelation>> {
        let mut v = Vec::new();
        if !is_col_id(self.tok()?) && !self.kw(K::ONLY)? {
            return Ok(v);
        }
        loop {
            let relation = self.relation_expr()?;
            let va_cols = self.opt_name_list()?;
            v.push(VacuumRelation { relation, va_cols });
            if !self.eat(T::Ch(','))? {
                return Ok(v);
            }
        }
    }

    /// VacuumStmt
    pub(crate) fn vacuum_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::VACUUM)?;
        let options = if self.tok()? == T::Ch('(') {
            self.utility_option_list()?
        } else {
            let mut v = Vec::new();
            for (k, name) in [
                (K::FULL, "full"),
                (K::FREEZE, "freeze"),
                (K::VERBOSE, "verbose"),
            ] {
                if self.kw(k)? {
                    v.push(defelem(name, None, self.skip()?));
                }
            }
            if matches!(self.tok()?, T::Kw(K::ANALYZE | K::ANALYSE)) {
                v.push(defelem("analyze", None, self.skip()?));
            }
            v
        };
        let rels = self.opt_vacuum_relation_list()?;
        Ok(Stmt::Vacuum(Box::new(VacuumStmt {
            options,
            rels,
            is_vacuumcmd: true,
        })))
    }

    /// AnalyzeStmt
    pub(crate) fn analyze_stmt(&mut self) -> Result<Stmt> {
        self.skip()?;
        let options = match self.tok()? {
            T::Ch('(') => self.utility_option_list()?,
            T::Kw(K::VERBOSE) => vec![defelem("verbose", None, self.skip()?)],
            _ => Vec::new(),
        };
        let rels = self.opt_vacuum_relation_list()?;
        Ok(Stmt::Vacuum(Box::new(VacuumStmt {
            options,
            rels,
            is_vacuumcmd: false,
        })))
    }

    /// ExplainStmt
    pub(crate) fn explain_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::EXPLAIN)?;
        let mut options = Vec::new();
        match self.tok()? {
            T::Kw(K::ANALYZE | K::ANALYSE) => {
                options.push(defelem("analyze", None, self.skip()?));
                if self.kw(K::VERBOSE)? {
                    options.push(defelem("verbose", None, self.skip()?));
                }
            }
            T::Kw(K::VERBOSE) => options.push(defelem("verbose", None, self.skip()?)),
            T::Ch('(')
                if !matches!(
                    self.tok_n(1)?,
                    T::Kw(K::SELECT | K::TABLE | K::WITH) | T::WithLa | T::Ch('(')
                ) && !(self.tok_n(1)? == T::Kw(K::VALUES) && self.tok_n(2)? == T::Ch('(')) =>
            {
                options = self.utility_option_list()?;
            }
            _ => {}
        }
        let query = self.explainable_stmt()?;
        Ok(Stmt::Explain(Box::new(ExplainStmt {
            query: Box::new(query),
            options,
        })))
    }

    /// ExplainableStmt
    fn explainable_stmt(&mut self) -> Result<Stmt> {
        match self.tok()? {
            T::Kw(K::DECLARE) => self.declare_cursor_stmt(),
            T::Kw(K::CREATE) => {
                // CreateAsStmt / CreateMatViewStmt only.
                let mut i = 1;
                while matches!(
                    self.tok_n(i)?,
                    T::Kw(K::TEMP | K::TEMPORARY | K::LOCAL | K::GLOBAL | K::UNLOGGED)
                ) {
                    i += 1;
                }
                if !matches!(self.tok_n(i)?, T::Kw(K::TABLE | K::MATERIALIZED)) {
                    for _ in 0..i {
                        self.skip()?;
                    }
                    return self.syntax_error();
                }
                let s = self.create_stmt()?;
                if !matches!(s, Stmt::CreateTableAs(_)) {
                    return self.syntax_error();
                }
                Ok(s)
            }
            T::Kw(K::REFRESH) => self.refresh_mat_view_stmt(),
            T::Kw(K::EXECUTE) => self.execute_stmt(),
            _ => self.preparable_stmt(),
        }
    }

    /// PrepareStmt
    pub(crate) fn prepare_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::PREPARE)?;
        let name = self.name()?;
        let argtypes = if self.eat(T::Ch('('))? {
            let v = self.type_name_list()?;
            self.expect(T::Ch(')'))?;
            v
        } else {
            Vec::new()
        };
        self.expect_kw(K::AS)?;
        let query = self.preparable_stmt()?;
        Ok(Stmt::Prepare(Box::new(PrepareStmt {
            name,
            argtypes,
            query: Box::new(query),
        })))
    }

    /// ExecuteStmt: EXECUTE name execute_param_clause
    pub(crate) fn execute_stmt(&mut self) -> Result<Stmt> {
        Ok(Stmt::Execute(Box::new(self.execute_rest()?)))
    }

    pub(crate) fn execute_rest(&mut self) -> Result<ExecuteStmt> {
        self.expect_kw(K::EXECUTE)?;
        let name = self.name()?;
        let params = if self.eat(T::Ch('('))? {
            let v = self.expr_list()?;
            self.expect(T::Ch(')'))?;
            v
        } else {
            Vec::new()
        };
        Ok(ExecuteStmt { name, params })
    }

    /// DeallocateStmt
    pub(crate) fn deallocate_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::DEALLOCATE)?;
        // PREPARE is unreserved: a statement may be named "prepare".
        if self.kw(K::PREPARE)? && (is_col_id(self.tok_n(1)?) || self.tok_n(1)? == T::Kw(K::ALL)) {
            self.skip()?;
        }
        if self.eat_kw(K::ALL)? {
            return Ok(Stmt::Deallocate(Box::new(DeallocateStmt {
                name: None,
                isall: true,
                location: -1,
            })));
        }
        let (name, location) = self.col_id_loc()?;
        Ok(Stmt::Deallocate(Box::new(DeallocateStmt {
            name: Some(name),
            isall: false,
            location,
        })))
    }

    /// DeclareCursorStmt
    pub(crate) fn declare_cursor_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::DECLARE)?;
        let portalname = self.name()?;
        let mut options = 0;
        loop {
            match self.tok()? {
                T::Kw(K::NO) => {
                    self.skip()?;
                    self.expect_kw(K::SCROLL)?;
                    options |= CURSOR_OPT_NO_SCROLL;
                }
                T::Kw(K::SCROLL) => {
                    self.skip()?;
                    options |= CURSOR_OPT_SCROLL;
                }
                T::Kw(K::BINARY) => {
                    self.skip()?;
                    options |= CURSOR_OPT_BINARY;
                }
                T::Kw(K::ASENSITIVE) => {
                    self.skip()?;
                    options |= CURSOR_OPT_ASENSITIVE;
                }
                T::Kw(K::INSENSITIVE) => {
                    self.skip()?;
                    options |= CURSOR_OPT_INSENSITIVE;
                }
                _ => break,
            }
        }
        self.expect_kw(K::CURSOR)?;
        match self.tok()? {
            T::Kw(K::WITH) => {
                self.skip()?;
                self.expect_kw(K::HOLD)?;
                options |= CURSOR_OPT_HOLD;
            }
            T::Kw(K::WITHOUT) | T::WithoutLa => {
                self.skip()?;
                self.expect_kw(K::HOLD)?;
            }
            _ => {}
        }
        self.expect_kw(K::FOR)?;
        let query = self.select_or_with_select()?;
        Ok(Stmt::DeclareCursor(Box::new(DeclareCursorStmt {
            portalname,
            options: options | CURSOR_OPT_FAST_PLAN,
            query: Box::new(Stmt::Select(Box::new(query))),
        })))
    }

    /// FetchStmt: (FETCH | MOVE) fetch_args
    pub(crate) fn fetch_stmt(&mut self) -> Result<Stmt> {
        use FetchDirection as D;
        use FetchDirectionKeywords as W;
        let ismove = self.next()?.kind == TokenKind::Keyword(K::MOVE);
        let n = self.tok_n(1)?;
        // A direction keyword is a cursor name if nothing follows it.
        let dir_kw = !matches!(n, T::Ch(';') | T::Eof);
        let signed_start = |t: T| matches!(t, T::IConst(_) | T::Ch('+' | '-'));
        let mut s = FetchStmt {
            direction: D::Forward,
            how_many: 1,
            portalname: String::new(),
            ismove,
            direction_keyword: W::None,
            location: -1,
        };
        let mut from_in_needed = false;
        match self.tok()? {
            T::Kw(K::FROM | K::IN_P) => {
                self.skip()?;
                from_in_needed = true;
            }
            t if signed_start(t) => {
                s.location = self.loc()?;
                s.how_many = i64::from(self.signed_iconst()?);
            }
            T::Kw(k @ (K::NEXT | K::PRIOR | K::FIRST_P | K::LAST_P)) if dir_kw => {
                self.skip()?;
                (s.direction, s.how_many, s.direction_keyword) = match k {
                    K::NEXT => (D::Forward, 1, W::Next),
                    K::PRIOR => (D::Backward, 1, W::Prior),
                    K::FIRST_P => (D::Absolute, 1, W::First),
                    _ => (D::Absolute, -1, W::Last),
                };
            }
            T::Kw(k @ (K::ABSOLUTE_P | K::RELATIVE_P)) if dir_kw => {
                self.skip()?;
                s.location = self.loc()?;
                s.how_many = i64::from(self.signed_iconst()?);
                (s.direction, s.direction_keyword) = if k == K::ABSOLUTE_P {
                    (D::Absolute, W::Absolute)
                } else {
                    (D::Relative, W::Relative)
                };
            }
            T::Kw(K::ALL) => {
                self.skip()?;
                s.how_many = FETCH_ALL;
                s.direction_keyword = W::All;
            }
            T::Kw(k @ (K::FORWARD | K::BACKWARD)) if dir_kw => {
                self.skip()?;
                let fwd = k == K::FORWARD;
                s.direction = if fwd { D::Forward } else { D::Backward };
                if self.eat_kw(K::ALL)? {
                    s.how_many = FETCH_ALL;
                    s.direction_keyword = if fwd { W::ForwardAll } else { W::BackwardAll };
                } else {
                    if signed_start(self.tok()?) {
                        s.location = self.loc()?;
                        s.how_many = i64::from(self.signed_iconst()?);
                    }
                    s.direction_keyword = if fwd { W::Forward } else { W::Backward };
                }
            }
            _ => {}
        }
        if !from_in_needed && s.direction_keyword != W::None || s.location >= 0 && !from_in_needed {
            // opt_from_in
            if matches!(self.tok()?, T::Kw(K::FROM | K::IN_P)) {
                self.skip()?;
            }
        }
        s.portalname = self.name()?;
        Ok(Stmt::Fetch(Box::new(s)))
    }

    /// ClosePortalStmt
    pub(crate) fn close_portal_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::CLOSE)?;
        let portalname = if self.eat_kw(K::ALL)? {
            None
        } else {
            Some(self.name()?)
        };
        Ok(Stmt::ClosePortal(Box::new(ClosePortalStmt { portalname })))
    }

    /// LockStmt
    pub(crate) fn lock_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::LOCK_P)?;
        self.eat_kw(K::TABLE)?;
        let relations = self.relation_expr_list()?;
        let mode = if self.eat_kw(K::IN_P)? {
            let m = match self.tok()? {
                T::Kw(K::ACCESS) => {
                    self.skip()?;
                    if self.eat_kw(K::SHARE)? {
                        ACCESS_SHARE_LOCK
                    } else {
                        self.expect_kw(K::EXCLUSIVE)?;
                        ACCESS_EXCLUSIVE_LOCK
                    }
                }
                T::Kw(K::ROW) => {
                    self.skip()?;
                    if self.eat_kw(K::SHARE)? {
                        ROW_SHARE_LOCK
                    } else {
                        self.expect_kw(K::EXCLUSIVE)?;
                        ROW_EXCLUSIVE_LOCK
                    }
                }
                T::Kw(K::SHARE) => {
                    self.skip()?;
                    if self.eat_kw(K::UPDATE)? {
                        self.expect_kw(K::EXCLUSIVE)?;
                        SHARE_UPDATE_EXCLUSIVE_LOCK
                    } else if self.eat_kw(K::ROW)? {
                        self.expect_kw(K::EXCLUSIVE)?;
                        SHARE_ROW_EXCLUSIVE_LOCK
                    } else {
                        SHARE_LOCK
                    }
                }
                T::Kw(K::EXCLUSIVE) => {
                    self.skip()?;
                    EXCLUSIVE_LOCK
                }
                _ => return self.syntax_error(),
            };
            self.expect_kw(K::MODE)?;
            m
        } else {
            ACCESS_EXCLUSIVE_LOCK
        };
        let nowait = self.eat_kw(K::NOWAIT)?;
        Ok(Stmt::Lock(Box::new(LockStmt {
            relations,
            mode,
            nowait,
        })))
    }

    /// TruncateStmt
    pub(crate) fn truncate_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::TRUNCATE)?;
        self.eat_kw(K::TABLE)?;
        let relations = self.relation_expr_list()?;
        let restart_seqs = match self.tok()? {
            T::Kw(K::CONTINUE_P) => {
                self.skip()?;
                self.expect_kw(K::IDENTITY_P)?;
                false
            }
            T::Kw(K::RESTART) => {
                self.skip()?;
                self.expect_kw(K::IDENTITY_P)?;
                true
            }
            _ => false,
        };
        let behavior = self.opt_drop_behavior()?;
        Ok(Stmt::Truncate(Box::new(TruncateStmt {
            relations,
            restart_seqs,
            behavior,
        })))
    }

    /// LISTEN, UNLISTEN, NOTIFY, LOAD, CHECKPOINT, DISCARD
    pub(crate) fn misc_stmt(&mut self) -> Result<Stmt> {
        let T::Kw(k) = self.tok()? else {
            return self.syntax_error();
        };
        self.skip()?;
        Ok(match k {
            K::LISTEN => Stmt::Listen(Box::new(ListenStmt {
                conditionname: self.col_id()?,
            })),
            K::UNLISTEN => {
                let conditionname = if self.eat(T::Ch('*'))? {
                    None
                } else {
                    Some(self.col_id()?)
                };
                Stmt::Unlisten(Box::new(UnlistenStmt { conditionname }))
            }
            K::NOTIFY => {
                let conditionname = self.col_id()?;
                let payload = if self.eat(T::Ch(','))? {
                    Some(self.sconst()?.0)
                } else {
                    None
                };
                Stmt::Notify(Box::new(NotifyStmt {
                    conditionname,
                    payload,
                }))
            }
            K::LOAD => Stmt::Load(Box::new(LoadStmt {
                filename: self.sconst()?.0,
            })),
            K::CHECKPOINT => {
                let options = if self.tok()? == T::Ch('(') {
                    self.utility_option_list()?
                } else {
                    Vec::new()
                };
                Stmt::CheckPoint(Box::new(CheckPointStmt { options }))
            }
            _ => {
                let target = match self.tok()? {
                    T::Kw(K::ALL) => DiscardMode::All,
                    T::Kw(K::TEMP | K::TEMPORARY) => DiscardMode::Temp,
                    T::Kw(K::PLANS) => DiscardMode::Plans,
                    T::Kw(K::SEQUENCES) => DiscardMode::Sequences,
                    _ => return self.syntax_error(),
                };
                self.skip()?;
                Stmt::Discard(Box::new(DiscardStmt { target }))
            }
        })
    }

    /// ReindexStmt
    pub(crate) fn reindex_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::REINDEX)?;
        let mut params = if self.tok()? == T::Ch('(') {
            self.utility_option_list()?
        } else {
            Vec::new()
        };
        let kind = match self.tok()? {
            T::Kw(K::INDEX) => ReindexObjectType::Index,
            T::Kw(K::TABLE) => ReindexObjectType::Table,
            T::Kw(K::SCHEMA) => ReindexObjectType::Schema,
            T::Kw(K::SYSTEM_P) => ReindexObjectType::System,
            T::Kw(K::DATABASE) => ReindexObjectType::Database,
            _ => return self.syntax_error(),
        };
        self.skip()?;
        if self.kw(K::CONCURRENTLY)? {
            params.push(defelem("concurrently", None, self.skip()?));
        }
        let (relation, name) = match kind {
            ReindexObjectType::Index | ReindexObjectType::Table => {
                (Some(self.qualified_name()?), None)
            }
            ReindexObjectType::Schema => (None, Some(self.name()?)),
            _ => {
                let n = if is_col_id(self.tok()?) {
                    Some(self.name()?)
                } else {
                    None
                };
                (None, n)
            }
        };
        Ok(Stmt::Reindex(Box::new(ReindexStmt {
            kind,
            relation,
            name,
            params,
        })))
    }

    /// RepackStmt (REPACK, CLUSTER)
    pub(crate) fn repack_stmt(&mut self) -> Result<Stmt> {
        let cluster = self.next()?.kind == TokenKind::Keyword(K::CLUSTER);
        let rel = |relation| VacuumRelation {
            relation,
            va_cols: Vec::new(),
        };
        if !cluster {
            let params = if self.tok()? == T::Ch('(') {
                self.utility_option_list()?
            } else {
                Vec::new()
            };
            let mut s = RepackStmt {
                command: RepackCommand::Repack,
                relation: None,
                indexname: None,
                usingindex: false,
                params,
            };
            if is_col_id(self.tok()?) {
                let relation = self.qualified_name()?;
                let va_cols = self.opt_name_list()?;
                s.relation = Some(VacuumRelation { relation, va_cols });
                if self.kw_then(K::USING, K::INDEX)? {
                    s.usingindex = true;
                    if is_col_id(self.tok()?) {
                        s.indexname = Some(self.name()?);
                    }
                }
            } else if self.kw_then(K::USING, K::INDEX)? {
                s.usingindex = true;
            }
            return Ok(Stmt::Repack(Box::new(s)));
        }
        let mut s = RepackStmt {
            command: RepackCommand::Cluster,
            relation: None,
            indexname: None,
            usingindex: true,
            params: Vec::new(),
        };
        if self.tok()? == T::Ch('(') {
            s.params = self.utility_option_list()?;
            if is_col_id(self.tok()?) {
                s.relation = Some(rel(self.qualified_name()?));
                if self.eat_kw(K::USING)? {
                    s.indexname = Some(self.name()?);
                }
            }
            return Ok(Stmt::Repack(Box::new(s)));
        }
        if self.kw(K::VERBOSE)? {
            s.params = vec![defelem("verbose", None, self.skip()?)];
        }
        if !is_col_id(self.tok()?) {
            return Ok(Stmt::Repack(Box::new(s)));
        }
        if self.tok_n(1)? == T::Kw(K::ON) {
            s.indexname = Some(self.name()?);
            self.skip()?;
            s.relation = Some(rel(self.qualified_name()?));
        } else {
            s.relation = Some(rel(self.qualified_name()?));
            if self.eat_kw(K::USING)? {
                s.indexname = Some(self.name()?);
            }
        }
        Ok(Stmt::Repack(Box::new(s)))
    }

    /// RefreshMatViewStmt
    pub(crate) fn refresh_mat_view_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::REFRESH)?;
        self.expect_kw(K::MATERIALIZED)?;
        self.expect_kw(K::VIEW)?;
        let concurrent = self.eat_kw(K::CONCURRENTLY)?;
        let relation = self.qualified_name()?;
        let skip_data = !self.opt_with_data()?;
        Ok(Stmt::RefreshMatView(Box::new(RefreshMatViewStmt {
            concurrent,
            skip_data,
            relation,
        })))
    }

    /// ConstraintsSetStmt
    pub(crate) fn constraints_set_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::SET)?;
        self.expect_kw(K::CONSTRAINTS)?;
        let constraints = if self.eat_kw(K::ALL)? {
            Vec::new()
        } else {
            self.qualified_name_list()?
        };
        let deferred = if self.eat_kw(K::DEFERRED)? {
            true
        } else {
            self.expect_kw(K::IMMEDIATE)?;
            false
        };
        Ok(Stmt::ConstraintsSet(Box::new(ConstraintsSetStmt {
            constraints,
            deferred,
        })))
    }

    /// WaitStmt
    pub(crate) fn wait_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::WAIT)?;
        self.expect_kw(K::FOR)?;
        self.expect_kw(K::LSN_P)?;
        let (lsn_literal, lsn_location) = self.sconst()?;
        let options = if self.kw(K::WITH)? {
            self.skip()?;
            self.utility_option_list()?
        } else {
            Vec::new()
        };
        Ok(Stmt::Wait(Box::new(WaitStmt {
            lsn_literal,
            options,
            lsn_location,
        })))
    }

    /// ImportForeignSchemaStmt
    pub(crate) fn import_foreign_schema_stmt(&mut self) -> Result<Stmt> {
        self.expect_kw(K::IMPORT_P)?;
        self.expect_kw(K::FOREIGN)?;
        self.expect_kw(K::SCHEMA)?;
        let remote_schema = self.name()?;
        let (list_type, table_list) = match self.tok()? {
            T::Kw(K::LIMIT) => {
                self.skip()?;
                self.expect_kw(K::TO)?;
                self.expect(T::Ch('('))?;
                let v = self.relation_expr_list()?;
                self.expect(T::Ch(')'))?;
                (ImportForeignSchemaType::LimitTo, v)
            }
            T::Kw(K::EXCEPT) => {
                self.skip()?;
                self.expect(T::Ch('('))?;
                let v = self.relation_expr_list()?;
                self.expect(T::Ch(')'))?;
                (ImportForeignSchemaType::Except, v)
            }
            _ => (ImportForeignSchemaType::All, Vec::new()),
        };
        self.expect_kw(K::FROM)?;
        self.expect_kw(K::SERVER)?;
        let server_name = self.name()?;
        self.expect_kw(K::INTO)?;
        let local_schema = self.name()?;
        let options = self.create_generic_options()?;
        Ok(Stmt::ImportForeignSchema(Box::new(
            ImportForeignSchemaStmt {
                server_name,
                remote_schema,
                local_schema,
                list_type,
                table_list,
                options,
            },
        )))
    }
}
