//! The traffic cop: runs queries for a [`Session`].
//!
//! The protocol side matches `src/backend/tcop/postgres.c`
//! (`exec_simple_query`, `exec_parse_message`, `exec_bind_message`,
//! `exec_describe_*_message`, `exec_execute_message`, start/finish_xact_command);
//! statements match `tcop/utility.c` `standard_ProcessUtility` and
//! `utils/misc/guc_funcs.c` (`ExecSetVariableStmt`, `GetPGVariable`).
//!
//! Statements that need the catalog or the executor (SELECT, INSERT,
//! CREATE TABLE, ...) are parsed and run inside the transaction machinery,
//! then fail with [`not_implemented`]; P1-8 replaces that in [`Session::execute`]
//! (and in Describe, for their result columns).

use crate::session::Session;
use errors::{PgError, Severity, error, report, sqlstate};
use guc::{Action, Context, SetArg, Source};
use parser::ast::{
    AConst, Node, RawStmt, Stmt, TransactionStmt, TransactionStmtKind as Tk, Value,
    VariableSetKind as V, VariableSetStmt,
};
use parser::{BackslashQuote, LexerOptions};
use std::collections::VecDeque;
use std::rc::Rc;
use wire::{BackendMessage as B, FieldDescription, Target};

/// A result row: text values, NULL as `None`.
type Row = Vec<Option<Vec<u8>>>;

/// A prepared statement (upstream's `CachedPlanSource`).
#[derive(Clone)]
pub struct Prepared {
    /// `None` for an empty query.
    stmt: Option<Rc<RawStmt>>,
    param_types: Vec<u32>,
    /// Result column names (all text) for statements that return rows.
    result: Option<Vec<String>>,
}

/// A portal: a bound statement, run by Execute.
pub struct Portal {
    stmt: Prepared,
    formats: Vec<i16>,
    /// Command tag and rows not sent yet, once it ran (Execute with a row limit).
    ran: Option<(&'static str, VecDeque<Row>)>,
    done: bool,
    /// [`crate::xact::Xact::generation`] at creation.
    generation: u64,
}

/// What a statement did: its command tag and, for SHOW, rows.
struct Done {
    tag: &'static str,
    rows: Option<(Vec<String>, Vec<Row>)>,
}

impl Done {
    fn tag(tag: &'static str) -> Done {
        Done { tag, rows: None }
    }
}

/// The answer for statements that need the catalog or the executor.
pub fn not_implemented() -> PgError {
    // Our own msgid: nothing upstream says this.
    report!(
        Error,
        sqlstate::FEATURE_NOT_SUPPORTED,
        "query execution is not implemented yet"
    )
}

fn aborted() -> PgError {
    error!(
        sqlstate::IN_FAILED_SQL_TRANSACTION,
        "current transaction is aborted, commands ignored until end of transaction block"
    )
}

/// `IsTransactionExitStmt`: allowed in an aborted transaction.
fn is_exit(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Transaction(t)
        if matches!(t.kind, Tk::Commit | Tk::Prepare | Tk::Rollback | Tk::RollbackTo))
}

/// Statements that need the catalog or the executor (everything but
/// transaction statements, SET and SHOW).
fn needs_executor(stmt: &Stmt) -> bool {
    !matches!(
        stmt,
        Stmt::Transaction(_) | Stmt::VariableSet(_) | Stmt::VariableShow(_)
    )
}

fn text_field(name: &str, format: i16) -> FieldDescription {
    FieldDescription {
        name: name.into(),
        table_oid: 0,
        column: 0,
        type_oid: 25, // TEXTOID
        type_size: -1,
        type_modifier: -1,
        format,
    }
}

/// Column `i`'s format from Bind's result format codes.
fn format(formats: &[i16], i: usize) -> i16 {
    match formats {
        [] => 0,
        [f] => *f,
        f => f[i],
    }
}

fn row_description(cols: &[String], formats: &[i16]) -> B {
    B::RowDescription(
        cols.iter()
            .enumerate()
            .map(|(i, c)| text_field(c, format(formats, i)))
            .collect(),
    )
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// The query text, which must be valid in the client encoding (UTF8).
fn utf8(b: &[u8]) -> Result<&str, PgError> {
    std::str::from_utf8(b).map_err(|e| {
        let bad = &b[e.valid_up_to()..];
        let len = match bad[0] {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf7 => 4,
            _ => 1,
        };
        let hex: Vec<String> = bad[..len.min(bad.len())]
            .iter()
            .map(|c| format!("0x{c:02x}"))
            .collect();
        error!(
            sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
            "invalid byte sequence for encoding \"%s\": %s",
            "UTF8",
            hex.join(" ")
        )
    })
}

/// `parse_bool`: `None` if not a boolean.
fn parse_bool(s: &str) -> Option<bool> {
    let s = s.to_ascii_lowercase();
    let prefix = |w: &str, min: usize| s.len() >= min && w.starts_with(&s);
    if prefix("true", 1) || prefix("yes", 1) || prefix("on", 2) || s == "1" {
        Some(true)
    } else if prefix("false", 1) || prefix("no", 1) || prefix("off", 2) || s == "0" {
        Some(false)
    } else {
        None
    }
}

/// An `A_Const` argument of SET (`flatten_set_variable_args`).
fn set_arg(n: &Node) -> Result<SetArg, PgError> {
    Ok(match n {
        Node::AConst(AConst { val, .. }) => match val {
            None => SetArg::Null,
            Some(Value::Integer(i)) => SetArg::Int(*i),
            Some(Value::Float(s)) => SetArg::Float(s.clone()),
            Some(Value::String(s) | Value::BitString(s)) => SetArg::Str(s.clone()),
            Some(Value::Boolean(b)) => SetArg::Str(b.to_string()),
        },
        // ponytail: SET TIME ZONE INTERVAL '...' needs interval_in/out.
        _ => return Err(not_implemented()),
    })
}

impl Session {
    /// Sends the queued NOTICEs and WARNINGs that `client_min_messages`
    /// lets through.
    pub fn send_notices(&mut self, out: &mut Vec<u8>) {
        let min = match self.guc.enum_str("client_min_messages") {
            "debug5" => Severity::Debug5,
            "debug4" => Severity::Debug4,
            "debug3" => Severity::Debug3,
            "debug2" => Severity::Debug2,
            "debug1" => Severity::Debug1,
            "log" => Severity::Log,
            "notice" => Severity::Notice,
            "warning" => Severity::Warning,
            _ => Severity::Error,
        };
        let mut all = std::mem::take(&mut self.notices);
        all.append(&mut self.xact.notices);
        all.append(&mut self.guc.take_messages());
        for n in all {
            if n.severity >= min || n.severity == Severity::Info {
                B::from_error(&n).encode(out);
            }
        }
    }

    /// The error path of `PostgresMain`: report, then abort the current
    /// transaction (or mark the block failed).
    pub fn error(&mut self, out: &mut Vec<u8>, e: PgError) {
        self.send_notices(out);
        B::from_error(&e).encode(out);
        self.xact.abort_current(&mut self.guc);
        self.xact_started = false;
        self.send_notices(out);
    }

    /// `start_xact_command`.
    fn start_xact_command(&mut self) {
        if !self.xact_started {
            self.xact.start_command(&mut self.guc);
            self.xact_started = true;
        } else if self.xact.pipelining {
            self.xact.begin_implicit();
        }
    }

    /// `finish_xact_command`.
    fn finish_xact_command(&mut self) -> Result<(), PgError> {
        if self.xact_started {
            self.xact.commit_command(&mut self.guc)?;
            self.xact_started = false;
        }
        Ok(())
    }

    fn lexer_options(&self) -> LexerOptions {
        LexerOptions {
            backslash_quote: match self.guc.enum_str("backslash_quote") {
                "on" => BackslashQuote::On,
                "off" => BackslashQuote::Off,
                _ => BackslashQuote::SafeEncoding,
            },
            client_only_encoding: matches!(
                self.guc.str("client_encoding"),
                "SJIS" | "BIG5" | "GBK" | "UHC" | "GB18030"
            ),
        }
    }

    /// `pg_parse_query`; notices raised while parsing are queued.
    fn parse(&mut self, sql: &str) -> Result<Vec<RawStmt>, PgError> {
        let opts = self.lexer_options();
        parser::raw_parser(sql, opts, &mut self.notices)
    }

    /// `exec_simple_query`.
    pub fn simple_query(&mut self, out: &mut Vec<u8>, q: &[u8]) -> Result<(), PgError> {
        self.start_xact_command();
        // drop_unnamed_stmt, and CreatePortal("") drops the unnamed portal.
        self.prepared.remove(&b""[..]);
        self.portals.remove(&b""[..]);
        let stmts = self.parse(utf8(q)?)?;
        // Several statements run in one implicit transaction block.
        let implicit = stmts.len() > 1;
        for (i, raw) in stmts.iter().enumerate() {
            if self.xact.is_aborted() && !is_exit(&raw.stmt) {
                return Err(aborted());
            }
            self.start_xact_command();
            if implicit {
                self.xact.begin_implicit();
            }
            let done = self.execute(&raw.stmt)?;
            self.send_notices(out);
            if let Some((cols, rows)) = done.rows {
                row_description(&cols, &[]).encode(out);
                for r in rows {
                    B::DataRow(r).encode(out);
                }
            }
            if i + 1 == stmts.len() {
                if implicit {
                    self.xact.end_implicit();
                }
                self.finish_xact_command()?;
            } else if matches!(raw.stmt, Stmt::Transaction(_)) {
                self.finish_xact_command()?;
            }
            B::CommandComplete(done.tag.into()).encode(out);
        }
        self.finish_xact_command()?;
        if stmts.is_empty() {
            B::EmptyQueryResponse.encode(out);
        }
        Ok(())
    }

    /// FunctionCall (fastpath.c `HandleFunctionRequest`).
    pub fn function_call(&mut self) -> Result<(), PgError> {
        self.start_xact_command();
        if self.xact.is_aborted() {
            return Err(aborted());
        }
        // ponytail: needs pg_proc (P1-8).
        Err(not_implemented())
    }

    /// Runs one statement (`ProcessUtility` for the ones we have).
    fn execute(&mut self, stmt: &Stmt) -> Result<Done, PgError> {
        match stmt {
            Stmt::Transaction(t) => self.transaction_stmt(t),
            Stmt::VariableSet(s) => {
                self.set_stmt(s)?;
                Ok(Done::tag(match s.kind {
                    V::Reset | V::ResetAll => "RESET",
                    _ => "SET",
                }))
            }
            Stmt::VariableShow(s) => {
                let rows = if s.name.eq_ignore_ascii_case("all") {
                    self.guc
                        .show_all()
                        .into_iter()
                        .map(|(n, v, d)| vec![Some(n.into()), Some(v.into()), Some(d.into())])
                        .collect()
                } else {
                    vec![vec![Some(self.guc.show(&s.name)?.1.into())]]
                };
                Ok(Done {
                    tag: "SHOW",
                    rows: Some((self.show_columns(&s.name)?, rows)),
                })
            }
            // HOOK (P1-8): parse analysis, planning and execution.
            _ => Err(not_implemented()),
        }
    }

    /// SHOW's result columns (`GetPGVariableResultDesc`).
    fn show_columns(&mut self, name: &str) -> Result<Vec<String>, PgError> {
        Ok(if name.eq_ignore_ascii_case("all") {
            ["name", "setting", "description"].map(String::from).into()
        } else {
            vec![self.guc.show(name)?.0]
        })
    }

    /// The TransactionStmt cases of `standard_ProcessUtility`.
    fn transaction_stmt(&mut self, t: &TransactionStmt) -> Result<Done, PgError> {
        let name = t.savepoint_name.as_deref().unwrap_or("");
        let require = |s: &Session, what| {
            if s.xact.in_block() {
                Ok(())
            } else {
                Err(error!(
                    sqlstate::NO_ACTIVE_SQL_TRANSACTION,
                    "%s can only be used in transaction blocks", what
                ))
            }
        };
        Ok(Done::tag(match t.kind {
            Tk::Begin | Tk::Start => {
                self.xact.begin_block();
                for o in &t.options {
                    self.set_var(&o.defname, &[&o.arg], Action::Local)?;
                }
                if t.kind == Tk::Begin {
                    "BEGIN"
                } else {
                    "START TRANSACTION"
                }
            }
            Tk::Commit => {
                if self.xact.end_block(t.chain)? {
                    "COMMIT"
                } else {
                    "ROLLBACK"
                }
            }
            Tk::Prepare => {
                if self.xact.prepare_block()? {
                    "PREPARE TRANSACTION"
                } else {
                    "ROLLBACK"
                }
            }
            Tk::CommitPrepared | Tk::RollbackPrepared => {
                self.xact
                    .prevent_in_block(if t.kind == Tk::CommitPrepared {
                        "COMMIT PREPARED"
                    } else {
                        "ROLLBACK PREPARED"
                    })?;
                // ponytail: no two-phase commit, so nothing is ever prepared.
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "prepared transaction with identifier \"%s\" does not exist",
                    t.gid.as_deref().unwrap_or("")
                ));
            }
            Tk::Rollback => {
                self.xact.user_abort_block(t.chain)?;
                "ROLLBACK"
            }
            Tk::Savepoint => {
                require(self, "SAVEPOINT")?;
                self.xact.define_savepoint(&mut self.guc, name)?;
                "SAVEPOINT"
            }
            Tk::Release => {
                require(self, "RELEASE SAVEPOINT")?;
                self.xact.release_savepoint(name)?;
                "RELEASE"
            }
            Tk::RollbackTo => {
                require(self, "ROLLBACK TO SAVEPOINT")?;
                // CommitTransactionCommand redefines the savepoint.
                self.xact.rollback_to_savepoint(name)?;
                "ROLLBACK"
            }
        }))
    }

    /// `WarnNoTransactionBlock`.
    fn warn_no_block(&mut self, what: &str) {
        if !self.xact.in_block() {
            self.notices.push(report!(
                Warning,
                sqlstate::NO_ACTIVE_SQL_TRANSACTION,
                "%s can only be used in transaction blocks",
                what
            ));
        }
    }

    /// `ExecSetVariableStmt`.
    fn set_stmt(&mut self, s: &VariableSetStmt) -> Result<(), PgError> {
        let action = if s.is_local {
            Action::Local
        } else {
            Action::Set
        };
        let name = s.name.as_deref().unwrap_or("");
        match s.kind {
            V::Value => {
                if s.is_local {
                    self.warn_no_block("SET LOCAL");
                }
                let args: Vec<&Node> = s.args.iter().collect();
                self.set_var(name, &args, action)
            }
            V::Current => {
                if s.is_local {
                    self.warn_no_block("SET LOCAL");
                }
                let v = self.guc.show(name)?.1;
                self.set_value(name, Some(&v), action)
            }
            V::Multi if name == "TRANSACTION SNAPSHOT" => {
                if s.is_local {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "SET LOCAL TRANSACTION SNAPSHOT is not implemented"
                    ));
                }
                self.warn_no_block("SET TRANSACTION");
                // ponytail: ImportSnapshot needs snapshots (P2).
                Err(not_implemented())
            }
            V::Multi => {
                // TRANSACTION sets transaction_*, SESSION CHARACTERISTICS
                // the default_transaction_* ones.
                let prefix = if name == "TRANSACTION" {
                    self.warn_no_block("SET TRANSACTION");
                    ""
                } else {
                    "default_"
                };
                for a in &s.args {
                    if let Node::DefElem(d) = a {
                        self.set_var(&format!("{prefix}{}", d.defname), &[&d.arg], action)?;
                    }
                }
                Ok(())
            }
            V::Default | V::Reset => {
                if s.kind == V::Default && s.is_local {
                    self.warn_no_block("SET LOCAL");
                }
                self.set_value(name, None, action)
            }
            V::ResetAll => {
                self.guc.reset_all();
                Ok(())
            }
        }
    }

    /// `SetPGVariable`: SET name TO args.
    fn set_var(&mut self, name: &str, args: &[&Node], action: Action) -> Result<(), PgError> {
        let args = args
            .iter()
            .map(|a| set_arg(a))
            .collect::<Result<Vec<_>, _>>()?;
        let v = self.guc.flatten_set_args(name, &args)?;
        self.set_value(name, v.as_deref(), action)
    }

    /// `set_config_option` from SQL (everyone is a superuser for now).
    fn set_value(&mut self, name: &str, v: Option<&str>, action: Action) -> Result<(), PgError> {
        if let Some(v) = v {
            self.check_transaction_setting(name, v)?;
        }
        self.guc
            .set(name, v, Context::Suset, Source::Session, action)
            .map(|_| ())
    }

    /// The check hooks of `transaction_isolation`, `transaction_read_only`
    /// and `transaction_deferrable` (commands/variable.c), which need the
    /// transaction state the guc crate doesn't have.
    // ponytail: no snapshots yet, so the "must be called before any query"
    // errors (FirstSnapshotSet) can't happen; P1-8 adds them.
    fn check_transaction_setting(&self, name: &str, v: &str) -> Result<(), PgError> {
        if !self.xact.is_sub() {
            return Ok(());
        }
        let msg = match name.to_ascii_lowercase().as_str() {
            "transaction_isolation" => {
                let v = v.to_ascii_lowercase();
                let levels = [
                    "serializable",
                    "repeatable read",
                    "read committed",
                    "read uncommitted",
                ];
                (levels.contains(&v.as_str())
                    && self.guc.get("transaction_isolation").as_deref() != Some(&v))
                .then_some("SET TRANSACTION ISOLATION LEVEL must not be called in a subtransaction")
            }
            "transaction_read_only" => (parse_bool(v) == Some(false)
                && self.guc.bool("transaction_read_only"))
            .then_some("cannot set transaction read-write mode inside a read-only transaction"),
            "transaction_deferrable" => parse_bool(v).is_some().then_some(
                "SET TRANSACTION [NOT] DEFERRABLE cannot be called within a subtransaction",
            ),
            _ => None,
        };
        match msg {
            Some(m) => Err(PgError::new(
                Severity::Error,
                sqlstate::ACTIVE_SQL_TRANSACTION,
                m,
                vec![],
            )),
            None => Ok(()),
        }
    }

    /// A live portal (one from an ended transaction is gone).
    fn portal(&mut self, name: &[u8]) -> Option<&mut Portal> {
        let g = self.xact.generation;
        if self.portals.get(name).is_some_and(|p| p.generation != g) {
            self.portals.remove(name);
        }
        self.portals.get_mut(name)
    }

    fn prepared(&self, name: &[u8]) -> Result<Prepared, PgError> {
        self.prepared.get(name).cloned().ok_or_else(|| {
            if name.is_empty() {
                error!(
                    sqlstate::UNDEFINED_PSTATEMENT,
                    "unnamed prepared statement does not exist"
                )
            } else {
                error!(
                    sqlstate::UNDEFINED_PSTATEMENT,
                    "prepared statement \"%s\" does not exist",
                    lossy(name)
                )
            }
        })
    }

    /// `exec_parse_message`.
    pub fn parse_message(
        &mut self,
        out: &mut Vec<u8>,
        name: Vec<u8>,
        query: &[u8],
        param_types: Vec<u32>,
    ) -> Result<(), PgError> {
        self.start_xact_command();
        if name.is_empty() {
            self.prepared.remove(&name);
        }
        let mut stmts = self.parse(utf8(query)?)?;
        if stmts.len() > 1 {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "cannot insert multiple commands into a prepared statement"
            ));
        }
        let stmt = stmts.pop().map(Rc::new);
        let mut result = None;
        if let Some(raw) = &stmt {
            if self.xact.is_aborted() && !is_exit(&raw.stmt) {
                return Err(aborted());
            }
            if let Stmt::VariableShow(s) = &raw.stmt {
                result = Some(self.show_columns(&s.name)?);
            }
        }
        if !name.is_empty() && self.prepared.contains_key(&name) {
            return Err(error!(
                sqlstate::DUPLICATE_PSTATEMENT,
                "prepared statement \"%s\" already exists",
                lossy(&name)
            ));
        }
        self.prepared.insert(
            name,
            Prepared {
                stmt,
                param_types,
                result,
            },
        );
        self.send_notices(out);
        B::ParseComplete.encode(out);
        Ok(())
    }

    /// `exec_bind_message`.
    // ponytail: parameter values aren't converted (no statement we run
    // takes any); P1-8 decodes them with the types crate.
    pub fn bind_message(
        &mut self,
        out: &mut Vec<u8>,
        portal: Vec<u8>,
        statement: &[u8],
        param_formats: &[i16],
        nparams: usize,
        result_formats: Vec<i16>,
    ) -> Result<(), PgError> {
        let p = self.prepared(statement)?;
        self.start_xact_command();
        if param_formats.len() > 1 && param_formats.len() != nparams {
            return Err(error!(
                sqlstate::PROTOCOL_VIOLATION,
                "bind message has %d parameter formats but %d parameters",
                param_formats.len(),
                nparams
            ));
        }
        let executor = p.stmt.as_ref().is_some_and(|s| needs_executor(&s.stmt));
        // ponytail: statements we can't analyze don't know their $n count.
        if !executor && nparams != p.param_types.len() {
            return Err(error!(
                sqlstate::PROTOCOL_VIOLATION,
                "bind message supplies %d parameters, but prepared statement \"%s\" requires %d",
                nparams,
                lossy(statement),
                p.param_types.len()
            ));
        }
        if self.xact.is_aborted()
            && (!p.stmt.as_ref().is_some_and(|s| is_exit(&s.stmt)) || nparams != 0)
        {
            return Err(aborted());
        }
        if !portal.is_empty() && self.portal(&portal).is_some() {
            return Err(error!(
                sqlstate::DUPLICATE_CURSOR,
                "cursor \"%s\" already exists",
                lossy(&portal)
            ));
        }
        if let Some(cols) = &p.result
            && result_formats.len() > 1
            && result_formats.len() != cols.len()
        {
            return Err(error!(
                sqlstate::PROTOCOL_VIOLATION,
                "bind message has %d result formats but query has %d columns",
                result_formats.len(),
                cols.len()
            ));
        }
        let generation = self.xact.generation;
        self.portals.insert(
            portal,
            Portal {
                stmt: p,
                formats: result_formats,
                ran: None,
                done: false,
                generation,
            },
        );
        B::BindComplete.encode(out);
        Ok(())
    }

    /// `exec_describe_statement_message` / `exec_describe_portal_message`.
    pub fn describe_message(
        &mut self,
        out: &mut Vec<u8>,
        target: Target,
        name: &[u8],
    ) -> Result<(), PgError> {
        self.start_xact_command();
        let (p, formats) = match target {
            Target::Statement => (self.prepared(name)?, Vec::new()),
            Target::Portal => match self.portal(name) {
                Some(portal) => (portal.stmt.clone(), portal.formats.clone()),
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_CURSOR,
                        "portal \"%s\" does not exist",
                        lossy(name)
                    ));
                }
            },
        };
        let executor = p.stmt.as_ref().is_some_and(|s| needs_executor(&s.stmt));
        if self.xact.is_aborted() && (p.result.is_some() || executor) {
            return Err(aborted());
        }
        if executor {
            return Err(not_implemented());
        }
        if target == Target::Statement {
            B::ParameterDescription(p.param_types.clone()).encode(out);
        }
        match &p.result {
            Some(cols) => row_description(cols, &formats).encode(out),
            None => B::NoData.encode(out),
        }
        Ok(())
    }

    /// `exec_execute_message`.
    pub fn execute_message(
        &mut self,
        out: &mut Vec<u8>,
        name: &[u8],
        max_rows: i32,
    ) -> Result<(), PgError> {
        let Some(portal) = self.portal(name) else {
            return Err(error!(
                sqlstate::UNDEFINED_CURSOR,
                "portal \"%s\" does not exist",
                lossy(name)
            ));
        };
        let Some(raw) = portal.stmt.stmt.clone() else {
            B::EmptyQueryResponse.encode(out);
            return Ok(());
        };
        let (done, started) = (portal.done, portal.ran.is_some());
        self.start_xact_command();
        if self.xact.is_aborted() && !is_exit(&raw.stmt) {
            return Err(aborted());
        }
        if done {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "portal \"%s\" cannot be run",
                lossy(name)
            ));
        }
        if !started {
            let d = self.execute(&raw.stmt)?;
            self.send_notices(out);
            let rows = d.rows.map_or_else(VecDeque::new, |(_, r)| r.into());
            if let Some(p) = self.portal(name) {
                p.ran = Some((d.tag, rows));
            }
        }
        let (tag, suspended) = match self.portal(name) {
            Some(p) => {
                let (tag, rows) = p.ran.as_mut().unwrap();
                let n = if max_rows <= 0 {
                    rows.len()
                } else {
                    rows.len().min(max_rows as usize)
                };
                for r in rows.drain(..n) {
                    B::DataRow(r).encode(out);
                }
                // A finished SHOW portal can run again (and send nothing),
                // a utility statement's can't (PORTAL_UTIL_SELECT vs
                // PORTAL_MULTI_QUERY).
                p.done = p.stmt.result.is_none();
                (*tag, !rows.is_empty())
            }
            None => unreachable!("portal ran"),
        };
        if suspended {
            B::PortalSuspended.encode(out);
            self.xact.pipelining = true;
            return Ok(());
        }
        if matches!(raw.stmt, Stmt::Transaction(_)) {
            self.finish_xact_command()?;
        } else {
            self.xact.pipelining = true;
        }
        B::CommandComplete(tag.into()).encode(out);
        Ok(())
    }

    /// Close: removing something that doesn't exist is fine.
    pub fn close_message(&mut self, target: Target, name: &[u8]) {
        match target {
            Target::Statement => {
                self.prepared.remove(name);
            }
            Target::Portal => {
                self.portals.remove(name);
            }
        }
    }

    /// Sync: close an implicit block made by pipelining, end the
    /// transaction.
    pub fn sync_message(&mut self) -> Result<(), PgError> {
        self.xact.end_implicit();
        self.finish_xact_command()
    }
}
