//! The traffic cop: runs queries for a [`Session`].
//!
//! The protocol side matches `src/backend/tcop/postgres.c`
//! (`exec_simple_query`, `exec_parse_message`, `exec_bind_message`,
//! `exec_describe_*_message`, `exec_execute_message`, start/finish_xact_command);
//! statements match `tcop/utility.c` `standard_ProcessUtility` and
//! `utils/misc/guc_funcs.c` (`ExecSetVariableStmt`, `GetPGVariable`).
//!
//! SELECT, VALUES, INSERT, UPDATE and DELETE go to the `query` crate:
//! analyzed and planned at Parse (simple query: right before running), run
//! at Execute. CREATE TABLE and DROP TABLE run through
//! `query::utility::utility`; the session then sees the new catalogs (see
//! [`crate::xact`]). CREATE/DROP/ALTER DATABASE and ALTER ROLE SET run
//! in [`crate::dbcommands`]. Other statements that need the catalog or the executor
//! are parsed and run inside the transaction machinery, then fail with
//! [`not_implemented`].

use crate::clientenc::Conv;
use crate::session::Session;
use errors::{PgError, Severity, error, report, sqlstate};
use guc::{Action, Context, SetArg, Source};
use parser::ast::{
    AConst, Node, RawStmt, Stmt, TransactionStmt, TransactionStmtKind as Tk, Value,
    VariableSetKind as V, VariableSetStmt,
};
use parser::{BackslashQuote, LexerOptions};
use query::Column;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use wire::{BackendMessage as B, FieldDescription, Target};

/// A result row: text values, NULL as `None`.
type Row = Vec<Option<Vec<u8>>>;

/// A prepared statement (upstream's `CachedPlanSource`); the named ones
/// live in the query crate's session map, shared with SQL PREPARE.
pub type Prepared = query::preparecmds::PreparedStmt;

/// `*cell = Some(c.clone())` unless it holds `c` already (a clone and a
/// drop of a count all sessions share).
fn set_arc<T>(cell: &std::cell::RefCell<Option<Arc<T>>>, c: &Arc<T>) {
    if !cell.borrow().as_ref().is_some_and(|x| Arc::ptr_eq(x, c)) {
        *cell.borrow_mut() = Some(c.clone());
    }
}

/// Needs the executor but isn't one the query crate analyzed.
fn unknown(p: &Prepared) -> bool {
    p.plan.is_none() && p.stmt.as_ref().is_some_and(|s| needs_executor(&s.stmt))
}

/// A portal: a bound statement, run by Execute.
/// The settings read on every statement ([`Session::hot`]), read by name
/// again only after a value changed ([`guc::Guc::changes`]): what upstream
/// keeps in C variables that the GUC assign hooks set.
pub(crate) struct Hot {
    changes: u64,
    pub conv: Conv,
    pub min_messages: Severity,
    pub lang: Option<Arc<errors::Catalog>>,
    pub stmt: StmtSettings,
    pub role: String,
    pub session_authorization: String,
    pub is_superuser: bool,
    pub search_path: String,
    pub isolation: &'static str,
    pub read_only: bool,
    pub deferrable: bool,
    pub temp_buffers: i32,
    pub application_name: String,
    pub track_counts: bool,
    pub idle_in_transaction_timeout: i32,
    pub idle_session_timeout: i32,
    pub log_statement: &'static str,
    pub log_duration: bool,
    pub log_min_duration_statement: i32,
    pub log_min_duration_sample: i32,
    pub output: types::OutputConfig,
    pub vacuum_cost_delay: f64,
}

impl Hot {
    fn read(g: &guc::Guc) -> Hot {
        let own = g.str("client_lc_messages");
        Hot {
            changes: g.changes(),
            conv: Conv::new(g.str("client_encoding"), g.str("server_encoding")),
            min_messages: Session::read_min_messages(g),
            lang: errors::catalog_for(if own.is_empty() {
                g.str("lc_messages")
            } else {
                own
            }),
            stmt: StmtSettings {
                statement_timeout: g.int("statement_timeout"),
                transaction_timeout: g.int("transaction_timeout"),
                conn_check_interval: g.int("client_connection_check_interval"),
                keepalives: crate::sockopt::NAMES.map(|n| g.int(n)),
                zero_damaged_pages: g.bool("zero_damaged_pages"),
                ignore_checksum_failure: g.bool("ignore_checksum_failure"),
                log_statement_stats: g.bool("log_statement_stats"),
            },
            role: g.str("role").to_string(),
            session_authorization: g.str("session_authorization").to_string(),
            is_superuser: g.bool("is_superuser"),
            search_path: g.str("search_path").to_string(),
            isolation: g.enum_str("transaction_isolation"),
            read_only: g.bool("transaction_read_only"),
            deferrable: g.bool("transaction_deferrable"),
            temp_buffers: g.int("temp_buffers"),
            application_name: g.str("application_name").to_string(),
            track_counts: g.bool("track_counts"),
            idle_in_transaction_timeout: g.int("idle_in_transaction_session_timeout"),
            idle_session_timeout: g.int("idle_session_timeout"),
            log_statement: g.enum_str("log_statement"),
            log_duration: g.bool("log_duration"),
            log_min_duration_statement: g.int("log_min_duration_statement"),
            log_min_duration_sample: g.int("log_min_duration_sample"),
            output: query::output_config(g),
            vacuum_cost_delay: g.real("vacuum_cost_delay"),
        }
    }

    /// The current user's name (`role`, else `session_authorization`).
    pub fn current_user(&self) -> &str {
        match self.role.as_str() {
            "" | "none" => &self.session_authorization,
            r => r,
        }
    }
}

/// [`Session::stmt_settings`].
#[derive(Clone, Copy)]
pub(crate) struct StmtSettings {
    pub statement_timeout: i32,
    pub transaction_timeout: i32,
    pub conn_check_interval: i32,
    pub keepalives: [i32; 4],
    pub zero_damaged_pages: bool,
    pub ignore_checksum_failure: bool,
    pub log_statement_stats: bool,
}

pub struct Portal {
    stmt: Prepared,
    formats: Vec<i16>,
    /// The values of the statement's `$n`.
    params: Vec<Option<types::Datum>>,
    /// `paramValuesStr`: the values for error reports
    /// (log_parameter_max_length_on_error).
    params_str: Option<String>,
    /// Command tag and rows not sent yet, once it ran (Execute with a row limit).
    ran: Option<(String, VecDeque<Row>)>,
    /// A SELECT run by Execute with a row limit: its executor, resumed
    /// by the next Execute.
    live: Option<query::portalcmds::Portal>,
    /// Can't run again: a utility statement that ran, or a run that
    /// failed (`PORTAL_FAILED`).
    done: bool,
    /// [`crate::xact::Xact::generation`] at creation.
    generation: u64,
    /// The subtransaction it was made in (`createSubid`): it's gone once
    /// that one is rolled back (AtSubCleanup_Portals).
    subid: Option<storage::SubTransactionId>,
}

/// The client connection as COPY sees it: send what's queued, read the
/// next message.
pub trait ClientIo {
    fn flush_out(&mut self, out: &mut Vec<u8>) -> std::io::Result<()>;
    fn read_msg(&mut self) -> Result<wire::FrontendMessage, wire::Error>;
}

impl<S: std::io::Read + std::io::Write> ClientIo for std::io::BufReader<S> {
    fn flush_out(&mut self, out: &mut Vec<u8>) -> std::io::Result<()> {
        let w = self.get_mut();
        w.write_all(out)?;
        out.clear();
        w.flush()
    }
    fn read_msg(&mut self) -> Result<wire::FrontendMessage, wire::Error> {
        wire::read_frontend(self)
    }
}

/// A [`ClientIo`] that keeps what would be sent (fastpath calls run SQL and
/// pick the value out).
struct Capture(Vec<u8>);

impl ClientIo for Capture {
    fn flush_out(&mut self, out: &mut Vec<u8>) -> std::io::Result<()> {
        self.0.append(out);
        Ok(())
    }
    fn read_msg(&mut self) -> Result<wire::FrontendMessage, wire::Error> {
        Err(wire::Error::Report(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "COPY is not supported in a function call"
        )))
    }
}

/// `CopyInResponse`/`CopyOutResponse` and the data messages, for
/// `query::copy` (copyfromparse.c `CopyGetData`, copyto.c `SendCopyBegin`).
struct CopyFe<'a> {
    out: &'a mut Vec<u8>,
    io: &'a mut dyn ClientIo,
    /// `client_min_messages`.
    min: Severity,
    /// The client's message language.
    cat: Option<Arc<errors::Catalog>>,
    conv: Conv,
    /// Stopped at a message that isn't COPY's (see `Session::lost_sync`).
    lost_sync: bool,
}

impl CopyFe<'_> {
    fn flush(&mut self) -> Result<(), PgError> {
        self.io.flush_out(self.out).map_err(|_| {
            error!(
                sqlstate::CONNECTION_FAILURE,
                "could not send data to client"
            )
        })
    }
}

impl query::copy::Frontend for CopyFe<'_> {
    fn notice(&mut self, e: &PgError) {
        if e.severity >= self.min || e.severity == Severity::Info {
            (self.conv.notice_or_ascii(e, self.cat.as_deref())).encode(self.out);
        }
    }
    fn copy_in_start(&mut self, binary: bool, natts: usize) -> Result<(), PgError> {
        B::CopyInResponse(wire::CopyResponse {
            format: binary as i8,
            column_formats: vec![binary as i16; natts],
        })
        .encode(self.out);
        self.flush()
    }
    fn copy_in_read(&mut self) -> Result<Option<Vec<u8>>, PgError> {
        use wire::FrontendMessage as F;
        loop {
            let m = match self.io.read_msg() {
                Ok(m) => m,
                Err(wire::Error::Report(e)) => return Err(e),
                Err(_) => {
                    return Err(error!(
                        sqlstate::CONNECTION_FAILURE,
                        "unexpected EOF on client connection with an open transaction"
                    ));
                }
            };
            return match m {
                F::CopyData(d) => Ok(Some(d)),
                F::CopyDone => Ok(None),
                F::CopyFail(msg) => Err(error!(
                    sqlstate::QUERY_CANCELED,
                    "COPY from stdin failed: %s",
                    lossy(&self.conv.to_server(&msg)?)
                )),
                F::Flush | F::Sync => continue,
                F::Terminate => Err(error!(
                    sqlstate::CONNECTION_FAILURE,
                    "unexpected EOF on client connection with an open transaction"
                )),
                other => {
                    self.lost_sync = true;
                    Err(error!(
                        sqlstate::PROTOCOL_VIOLATION,
                        "unexpected message type 0x%02X during COPY from stdin",
                        frontend_tag(&other) as u32
                    ))
                }
            };
        }
    }
    fn copy_out_start(&mut self, binary: bool, natts: usize) -> Result<(), PgError> {
        B::CopyOutResponse(wire::CopyResponse {
            format: binary as i8,
            column_formats: vec![binary as i16; natts],
        })
        .encode(self.out);
        Ok(())
    }
    fn copy_out_data(&mut self, data: &[u8]) -> Result<(), PgError> {
        B::CopyData(data.to_vec()).encode(self.out);
        if self.out.len() > 1 << 16 {
            self.flush()?;
        }
        Ok(())
    }
    fn copy_out_end(&mut self) -> Result<(), PgError> {
        B::CopyDone.encode(self.out);
        Ok(())
    }
}

/// The type byte of a frontend message.
fn frontend_tag(m: &wire::FrontendMessage) -> u8 {
    use wire::FrontendMessage as F;
    match m {
        F::Query(_) => b'Q',
        F::Parse { .. } => b'P',
        F::Bind { .. } => b'B',
        F::Describe(..) => b'D',
        F::Execute { .. } => b'E',
        F::Close(..) => b'C',
        F::FunctionCall { .. } => b'F',
        F::AuthResponse(_) => b'p',
        _ => b'?',
    }
}

/// What a statement did: its command tag and, for SHOW and SELECT, rows.
struct Done {
    tag: String,
    rows: Option<(Vec<Column>, Vec<Row>)>,
    /// The rows are in binary format (FETCH from a BINARY cursor).
    binary: bool,
}

impl Done {
    fn tag(tag: &str) -> Done {
        Done {
            tag: tag.into(),
            rows: None,
            binary: false,
        }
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
        Stmt::Transaction(_)
            | Stmt::VariableSet(_)
            | Stmt::VariableShow(_)
            | Stmt::Copy(_)
            | Stmt::Load(_)
            | Stmt::AlterSystem(_)
    ) && !query::utility::handles_utility(stmt)
        && !crate::dbcommands::handles(stmt)
}

/// A result column of type text (SHOW's).
fn text_column(name: &str) -> Column {
    Column {
        name: name.into(),
        table_oid: 0,
        column: 0,
        type_oid: 25, // TEXTOID
        type_size: -1,
        type_modifier: -1,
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

fn row_description(conv: Conv, cols: &[Column], formats: &[i16]) -> Result<B, PgError> {
    conv.backend(B::RowDescription(
        cols.iter()
            .enumerate()
            .map(|(i, c)| FieldDescription {
                name: c.name.as_bytes().into(),
                table_oid: c.table_oid,
                column: c.column,
                type_oid: c.type_oid,
                type_size: c.type_size,
                type_modifier: c.type_modifier,
                format: format(formats, i),
            })
            .collect(),
    ))
}

/// A text-format value in binary format: through the type's input and send
/// functions, as the executor's results are text (printtup.c uses typsend).
// ponytail: text round trip; send the Datum itself once results carry Datums.
fn to_binary(
    cat: &catalog::CatalogSnapshot,
    dt: &types::DateTimeConfig,
    typ: u32,
    text: &[u8],
    conv: Conv,
) -> Result<Vec<u8>, PgError> {
    // voidsend sends nothing (pg_proc.dat void_send).
    if typ == 2278 {
        return Ok(Vec::new());
    }
    let Some(io) = cat.type_io(typ) else {
        let name = cat.typ(typ).map_or(typ.to_string(), |t| t.typname.clone());
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "no binary output function available for type %s", name
        ));
    };
    let mut b = (io.send)(&io.input_with(&String::from_utf8_lossy(text), -1, dt)?);
    // the send functions that use pq_sendtext (after jsonb's and jsonpath's
    // version byte) send the client encoding
    // ponytail: not for arrays, composites, tsvector, xml (their elements).
    if !conv.is_none() {
        let skip = match cat.typ(typ).and_then(|t| cat.proc(t.typsend)) {
            Some(p) => match p.proname.as_str() {
                "textsend" | "unknownsend" | "namesend" | "bpcharsend" | "varcharsend"
                | "json_send" | "enum_send" => Some(0),
                "jsonb_send" | "jsonpath_send" => Some(1),
                _ => None,
            },
            None => None,
        };
        if let Some(k) = skip.filter(|&k| b.len() >= k) {
            let mut t = b.split_off(k);
            conv.to_client(&mut t)?;
            b.append(&mut t);
        }
    }
    Ok(b)
}

/// [`to_binary`], with the OID alias types (regclass...) sent by
/// `query::alias_send`, which needs the catalogs and search path.
fn to_binary_ctx(
    ctx: &query::QueryCtx,
    cat: &catalog::CatalogSnapshot,
    dt: &types::DateTimeConfig,
    (typ, text): (u32, &[u8]),
    conv: Conv,
) -> Result<Vec<u8>, PgError> {
    if query::is_alias_type(typ)
        && let Some(b) = query::alias_send(ctx, typ, &String::from_utf8_lossy(text))?
    {
        return Ok(b);
    }
    let bt = cat.base_type(typ);
    if matches!(bt, 22 | 30)
        || cat.type_io(bt).is_none()
            && cat.typ(bt).is_some_and(|t| {
                matches!(t.typtype, b'r' | b'm' | b'e' | b'c') || t.typcategory == b'A'
            })
    {
        return query::text_to_binary(ctx, bt, &String::from_utf8_lossy(text));
    }
    to_binary(cat, dt, typ, text, conv)
}

/// `errcontext`: one more CONTEXT line, after the ones already there.
fn errcontext(mut e: PgError, m: errors::Msg) -> PgError {
    e.context = Some(match e.context.take() {
        None => m,
        Some(old) => errors::Msg {
            id: "%s\n%s",
            args: vec![errors::Arg::Msg(old), errors::Arg::Msg(m)],
        },
    });
    e
}

/// `ParamsErrorCallback`: the portal's parameters, if kept for errors.
// matches src/backend/nodes/params.c ParamsErrorCallback
fn params_context(e: PgError, portal: &[u8], params: Option<&str>) -> PgError {
    let Some(p) = params else { return e };
    errcontext(
        e,
        if portal.is_empty() {
            errors::Msg {
                id: "unnamed portal with parameters: %s",
                args: errors::args![p],
            }
        } else {
            errors::Msg {
                id: "portal \"%s\" with parameters: %s",
                args: errors::args![lossy(portal), p],
            }
        },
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

/// An `A_Const` argument of SET (`flatten_set_variable_args`).
pub(crate) fn set_arg(n: &Node) -> Result<SetArg, PgError> {
    Ok(match n {
        Node::AConst(AConst { val, .. }) => match val {
            None => SetArg::Null,
            Some(Value::Integer(i)) => SetArg::Int(*i),
            Some(Value::Float(s)) => SetArg::Float(s.clone()),
            Some(Value::String(s) | Value::BitString(s)) => SetArg::Str(s.clone()),
            Some(Value::Boolean(b)) => SetArg::Str(b.to_string()),
        },
        // SET TIME ZONE INTERVAL '...' [fields]: through interval_in and
        // back to normalize, as flatten_set_variable_args does.
        Node::TypeCast(tc) => {
            let Node::AConst(AConst {
                val: Some(Value::String(s)),
                ..
            }) = &tc.arg
            else {
                return Err(not_implemented());
            };
            let mods = tc
                .type_name
                .typmods
                .iter()
                .map(|m| match m {
                    Node::AConst(AConst {
                        val: Some(Value::Integer(i)),
                        ..
                    }) => Ok(*i),
                    _ => Err(not_implemented()),
                })
                .collect::<Result<Vec<_>, _>>()?;
            let typmod = if mods.is_empty() {
                -1
            } else {
                types::datetime::timestamp::intervaltypmodin(&mods)?
            };
            let cfg = types::DateTimeConfig::default();
            let iv = types::datetime::timestamp::interval_in(s, typmod, &cfg)?;
            SetArg::Interval(types::datetime::timestamp::interval_out(&iv, &cfg))
        }
        _ => return Err(not_implemented()),
    })
}

impl Session {
    /// The catalog for messages sent to the client: `client_lc_messages`
    /// (ferrogres-only, any user), else `lc_messages`; `None` is English.
    /// The client encoding conversion in effect.
    pub fn conv(&self) -> Conv {
        self.hot().conv
    }

    pub fn client_catalog(&self) -> Option<Arc<errors::Catalog>> {
        self.hot().lang.clone()
    }

    /// `client_min_messages` as a severity.
    fn min_messages(&self) -> Severity {
        self.hot().min_messages
    }

    /// [`Hot`] for the current values.
    pub(crate) fn hot(&self) -> Rc<Hot> {
        let changes = self.guc.changes();
        if let Some(h) = &*self.hot.borrow()
            && h.changes == changes
        {
            return h.clone();
        }
        let h = Rc::new(Hot::read(&self.guc));
        *self.hot.borrow_mut() = Some(h.clone());
        h
    }

    fn read_min_messages(g: &guc::Guc) -> Severity {
        match g.enum_str("client_min_messages") {
            "debug5" => Severity::Debug5,
            "debug4" => Severity::Debug4,
            "debug3" => Severity::Debug3,
            "debug2" => Severity::Debug2,
            "debug1" => Severity::Debug1,
            "log" => Severity::Log,
            "notice" => Severity::Notice,
            "warning" => Severity::Warning,
            _ => Severity::Error,
        }
    }

    /// Runs a planned statement, sending each DataRow as the executor
    /// produces it (printtup.c `printtup`; pqcomm.c flushes when its 8kB
    /// buffer fills). A failed send stops the statement.
    /// `desc`: the RowDescription still to send before the first row.
    /// `None`: a data-modifying statement that wrote nothing yet took a
    /// relation lock on a relation changed meanwhile
    /// ([`query::Session::accept_invalidations`]); plan it again and rerun
    /// (stock rebuilds the relcache entry under the running plan).
    // matches src/backend/utils/cache/plancache.c CheckCachedPlan (lock,
    // then recheck validity)
    #[allow(clippy::too_many_arguments)]
    fn stream_plan(
        &mut self,
        p: &query::Prepared,
        ext: &[Option<types::Datum>],
        formats: &[i16],
        desc: bool,
        extended: bool,
        out: &mut Vec<u8>,
        io: &mut dyn ClientIo,
    ) -> Result<Option<(Done, usize)>, PgError> {
        // (see `Prepared::rows_simple_only`)
        let skip_rows = extended && p.rows_simple_only();
        let arm = p.modifies();
        let queued = self.query.notices.borrow().len();
        let r = self.stream_rows(p, formats, desc, skip_rows, out, io, &mut |ctx, sink| {
            if arm {
                ctx.xact.arm_lock_retry(false);
            }
            query::execute_params(p, ctx, ext, sink)
        });
        if arm && self.xact.tx().is_ok_and(|t| t.take_lock_retry()) {
            self.query.notices.borrow_mut().truncate(queued);
            return Ok(None);
        }
        r.map(Some)
    }

    /// [`Self::stream_plan`] of the rows `run` hands its sink (a fresh
    /// run, or a resumed portal's next rows); `run` returns the command
    /// tag and the WARNINGs not sent yet.
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    fn stream_rows(
        &mut self,
        p: &query::Prepared,
        formats: &[i16],
        desc: bool,
        skip_rows: bool,
        out: &mut Vec<u8>,
        io: &mut dyn ClientIo,
        run: &mut dyn FnMut(
            &query::QueryCtx,
            query::portalcmds::Sink,
        ) -> Result<(String, Vec<PgError>), PgError>,
    ) -> Result<(Done, usize), PgError> {
        self.send_notices(out)?;
        // Rows go through `shadow` so a notice sent from a lock wait
        // follows what was produced before it; what's in `out` goes first.
        let shadow = self.shadow.clone();
        shadow.borrow_mut().append(out);
        let min = self.min_messages();
        // (binary output only: the catalogs' count is shared by all sessions)
        let cat = formats.contains(&1).then(|| self.catalog.clone());
        let cols = p.columns();
        let mut desc = desc;
        let mut count = 0;
        let lang = self.client_catalog();
        let conv = self.conv();
        let log = self.log.clone();
        let r = self.with_query_ctx(|ctx| {
            run(ctx, &mut |row, notices| {
                // RAISE in PL code queues on the session.
                for n in notices.into_iter().chain(ctx.session.notices.take()) {
                    // what reaches log_min_messages goes to the server log too
                    if n.severity != Severity::Info {
                        log.log(&n);
                    }
                    if n.severity >= min || n.severity == Severity::Info {
                        conv.notice(&n, lang.as_deref())?
                            .encode(&mut shadow.borrow_mut());
                    }
                }
                if desc {
                    if let Some(c) = cols {
                        row_description(conv, c, formats)?.encode(&mut shadow.borrow_mut());
                    }
                    desc = false;
                }
                if skip_rows {
                    return Ok(());
                }
                let mut row: Row = row.into_iter().map(|v| v.map(String::into_bytes)).collect();
                if let Some(cat) = &cat {
                    for (i, (v, c)) in row.iter_mut().zip(cols.into_iter().flatten()).enumerate() {
                        if let Some(t) = v {
                            if format(formats, i) == 1 {
                                *t = to_binary_ctx(ctx, cat, ctx.dt, (c.type_oid, t), conv)?;
                            } else {
                                conv.to_client(t)?;
                            }
                        }
                    }
                } else if !conv.is_none() {
                    for t in row.iter_mut().flatten() {
                        conv.to_client(t)?;
                    }
                }
                B::DataRow(row).encode(&mut shadow.borrow_mut());
                count += 1;
                let full = shadow.borrow().len() >= 8192;
                if full {
                    io.flush_out(&mut shadow.borrow_mut()).map_err(|_| {
                        error!(
                            sqlstate::CONNECTION_FAILURE,
                            "could not send data to client"
                        )
                    })?;
                }
                Ok(())
            })
        });
        out.append(&mut shadow.borrow_mut());
        // (storage's: the xid wraparound WARNING)
        if let Ok(t) = self.xact.tx() {
            self.notices.extend(t.take_notices());
        }
        let (tag, rest) = r?;
        self.notices.extend(rest);
        if desc && let Some(c) = &cols {
            row_description(conv, c, formats)?.encode(out);
        }
        Ok((Done::tag(&tag), count))
    }

    /// Sends the queued NOTICEs and WARNINGs that `client_min_messages`
    /// lets through. Err: one has no equivalent in the client encoding (the
    /// rest are dropped, as the statement fails).
    pub fn send_notices(&mut self, out: &mut Vec<u8>) -> Result<(), PgError> {
        // (storage's: pages read damaged)
        let damaged = self.flags.io.get().map(|io| io.take_damaged());
        // (several calls per statement: most find nothing queued)
        if damaged
            .as_ref()
            .is_none_or(|(n, f)| n.is_empty() && f.is_empty())
            && self.notices.is_empty()
            && self.query.notices.borrow().is_empty()
            && !self.xact.has_queued()
            && !self.guc.has_messages()
        {
            return Ok(());
        }
        for e in self.xact.take_log() {
            self.log.log(&e);
        }
        let mut all = std::mem::take(&mut self.notices);
        if let Some((mut n, failures)) = damaged {
            all.append(&mut n);
            if let Some(h) = &self.query.stats_hub {
                for (db, k) in failures {
                    h.report_checksum_failures(db, k);
                }
            }
        }
        all.append(&mut self.query.notices.take());
        all.append(&mut self.xact.notices);
        if let Ok(t) = self.xact.tx() {
            all.extend(t.take_notices());
        }
        all.append(&mut self.guc.take_messages());
        if all.is_empty() {
            return Ok(());
        }
        let hot = self.hot();
        let (min, cat, conv) = (hot.min_messages, hot.lang.clone(), hot.conv);
        for n in all {
            // an autovacuum worker has no client: its WARNINGs and LOGs
            // (log_min_messages' default) go to the server log
            if self.query.autovacuum {
                self.log.log(&n);
            } else {
                // is_log_level_output: what reaches log_min_messages
                // also goes to the server log
                if n.severity != Severity::Info {
                    self.log.log(&n);
                }
                if n.severity >= min || n.severity == Severity::Info {
                    conv.notice(&n, cat.as_deref())?.encode(out);
                }
            }
        }
        Ok(())
    }

    /// The error path of `PostgresMain`: report, then abort the current
    /// transaction (or mark the block failed).
    pub fn error(&mut self, out: &mut Vec<u8>, mut e: PgError) {
        // disable_all_timeouts: an error also stops transaction_timeout,
        // even with the transaction block still open
        self.disarm_all();
        // ProcessInterrupts clears QueryCancelPending as it raises the
        // error: the next extended-protocol message (nothing resets the
        // flag before Parse, as a simple Query does) must not fail on it
        self.flags.cancel.store(false, Ordering::SeqCst);
        let timed_out = self.flags.timeout.swap(false, Ordering::SeqCst);
        if e.code == sqlstate::QUERY_CANCELED && timed_out {
            // the context (a lock wait's) stays
            e.message = errors::Msg::new("canceling statement due to statement timeout");
        }
        // ProcessRecoveryConflictInterrupts while a statement runs
        if e.code == sqlstate::QUERY_CANCELED {
            let pending = self.flags.conflict.swap(0, Ordering::SeqCst);
            if pending != 0 {
                e = self.recovery_conflict(pending.trailing_zeros(), false);
            }
        }
        // Rows a statement produced before a panic are still in `shadow`
        // (`stream_rows` didn't get to move them): they go before the
        // ErrorResponse, never after it. matches pqcomm.c: printtup's rows
        // and elog.c send_message_to_frontend share one output buffer.
        out.append(&mut self.shadow.borrow_mut());
        // a notice that can't be sent fails the statement before `e` would
        if let Err(e2) = self.send_notices(out) {
            e = e2;
        }
        // EmitErrorReport: the server log (with the statement) as well
        crate::session::refresh_log(self, false);
        self.log.log(&e);
        (self.conv().error(&e, self.client_catalog().as_deref())).encode(out);
        self.xact.abort_current(&mut self.guc);
        let sub = self.xact.tx().ok().filter(|_| self.xact.is_sub());
        query::portalcmds::drop_failed_cursors(&self.query, sub);
        // ReplicationSlotRelease + ReplicationSlotCleanup: no slot is held
        // across a top-level error, and temporary ones go
        {
            let c = self.shared.cluster();
            c.slots.cleanup(&c.smgr, self.pid)
        };
        self.xact_started = false;
        self.sync_xact_timeout();
        self.send_notices_or_ascii(out);
    }

    /// `report_recovery_conflict`'s FATAL for a cancelled statement: a
    /// dropped database, or a conflict inside a subtransaction (the outer
    /// transaction would keep what replay waits for); `None`: the
    /// statement's ERROR does ([`Self::error`]).
    // matches src/backend/tcop/postgres.c report_recovery_conflict
    pub fn fatal_conflict(&self) -> Option<PgError> {
        use storage::standby as sb;
        let pending = self.flags.conflict.load(Ordering::SeqCst);
        let reason = pending.trailing_zeros();
        let fatal = pending != 0
            && (reason == sb::CONFLICT_DATABASE
                || (self.xact.is_sub() && reason != sb::CONFLICT_LOGICALSLOT));
        fatal.then(|| {
            self.flags.conflict.store(0, Ordering::SeqCst);
            self.recovery_conflict(reason, true)
        })
    }

    /// postgres.c `report_recovery_conflict`'s error for `reason` (a
    /// `storage::standby::CONFLICT_*`), counted in pg_stat_database:
    /// the statement's ERROR, or with `fatal` the session's end.
    pub fn recovery_conflict(&self, reason: u32, fatal: bool) -> PgError {
        use storage::standby as sb;
        // matches src/backend/tcop/postgres.c errdetail_recovery_conflict
        let detail = match reason {
            sb::CONFLICT_BUFFERPIN => "User was holding shared buffer pin for too long.",
            sb::CONFLICT_LOCK => "User was holding a relation lock for too long.",
            sb::CONFLICT_TABLESPACE => {
                "User was or might have been using tablespace that must be dropped."
            }
            sb::CONFLICT_SNAPSHOT => {
                "User query might have needed to see row versions that must be removed."
            }
            sb::CONFLICT_LOGICALSLOT => {
                "User was using a logical replication slot that must be invalidated."
            }
            sb::CONFLICT_STARTUP_DEADLOCK => "User transaction caused deadlock with recovery.",
            sb::CONFLICT_DATABASE => "User was connected to a database that must be dropped.",
            _ => "User transaction caused buffer deadlock with recovery.",
        };
        if self.guc.bool("track_counts") {
            (self.shared.stats).report_recovery_conflict(self.catalog.db.oid, reason);
        }
        if reason == sb::CONFLICT_DATABASE {
            return report!(
                Fatal,
                sqlstate::DATABASE_DROPPED,
                "terminating connection due to conflict with recovery"
            )
            .detail(detail, vec![]);
        }
        if !fatal {
            return report!(
                Error,
                sqlstate::T_R_SERIALIZATION_FAILURE,
                "canceling statement due to conflict with recovery"
            )
            .detail(detail, vec![]);
        }
        report!(
            Fatal,
            sqlstate::T_R_SERIALIZATION_FAILURE,
            "terminating connection due to conflict with recovery"
        )
        .detail(detail, vec![])
        .hint(
            "In a moment you should be able to reconnect to the database and repeat your command.",
            vec![],
        )
    }

    /// [`Self::send_notices`] where nothing can fail: what can't be
    /// converted goes out with `?` for non-ASCII bytes.
    pub fn send_notices_or_ascii(&mut self, out: &mut Vec<u8>) {
        while let Err(e) = self.send_notices(out) {
            self.conv()
                .notice_or_ascii(&e, self.client_catalog().as_deref())
                .encode(out);
        }
    }

    /// `enable_statement_timeout`: cancel the running statement after
    /// `statement_timeout` ms, unless already armed or
    /// `transaction_timeout` comes first.
    fn arm_timeout(&mut self) {
        let st = self.stmt_settings();
        let (ms, tt) = (st.statement_timeout, st.transaction_timeout);
        if ms <= 0 || (tt > 0 && ms >= tt) {
            return self.disarm_timeout();
        }
        if self.stmt_timer.is_none() {
            let flags = self.flags.clone();
            // the lock is held until the deadline is set: a 1 ms timer can't fire first
            let mut deadline = self.flags.stmt_deadline.lock().unwrap();
            let key = self.shared.timer.arm(ms, move || flags.fire_timeout());
            *deadline = Some(key.0);
            drop(deadline);
            self.stmt_timer = Some(key);
        }
    }

    /// `enable_timeout_after(CLIENT_CONNECTION_CHECK_TIMEOUT)` (start_xact_command):
    /// every `client_connection_check_interval` ms while the statement runs, see
    /// whether the client hung up and, if so, cancel it
    /// (ProcessInterrupts' ClientConnectionLost).
    fn arm_conn_check(&mut self) {
        let ms = self.stmt_settings().conn_check_interval;
        if ms <= 0 || self.conn_check.is_some() || self.conn_fd < 0 {
            return;
        }
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.conn_check = Some(stop.clone());
        crate::conn_check_tick(
            self.shared.timer.clone(),
            self.shared.hub.clone(),
            (self.conn_fd, self.pid),
            ms,
            self.flags.clone(),
            stop,
        );
    }

    /// `disable_timeout(CLIENT_CONNECTION_CHECK_TIMEOUT)`.
    fn disarm_conn_check(&mut self) {
        if let Some(stop) = self.conn_check.take() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// `disable_statement_timeout`.
    fn disarm_timeout(&mut self) {
        if let Some(k) = self.stmt_timer.take() {
            *self.flags.stmt_deadline.lock().unwrap() = None;
            self.shared.timer.cancel(k);
        }
    }

    /// `disable_all_timeouts`.
    fn disarm_all(&mut self) {
        self.disarm_timeout();
        self.disarm_conn_check();
        if let Some(k) = self.xact_timer.1.take() {
            self.shared.timer.cancel(k);
        }
    }

    /// `transaction_timeout`: armed when a transaction starts (xact.c
    /// StartTransaction), disarmed when it ends; changing the setting
    /// inside one arms or disarms it (assign_transaction_timeout). Runs
    /// at statement boundaries.
    // A procedure's COMMIT restarts it through `EndHook::started`.
    // ponytail: set_config() of it mid-statement takes effect at the
    // statement's end (stock re-arms in assign_transaction_timeout); guc
    // has no assign hooks to reach the timer from.
    fn sync_xact_timeout(&mut self) {
        let tt = self.stmt_settings().transaction_timeout;
        let (id, key, seen) = (
            self.xact_timer.0,
            self.xact_timer.1.get(),
            self.xact_timer.2,
        );
        let live = self.xact.live();
        let timer = self.shared.timer.clone();
        let key = if live.is_some() && id == live {
            match key {
                Some(k) if tt <= 0 && tt != seen => {
                    timer.cancel(k);
                    None
                }
                None if tt > 0 && tt != seen => Some(self.arm_xact_timeout(tt)),
                k => k,
            }
        } else {
            if let Some(k) = key {
                timer.cancel(k);
            }
            (live.is_some() && tt > 0).then(|| self.arm_xact_timeout(tt))
        };
        self.xact_timer = (live, self.xact_timer.1.clone(), tt);
        self.xact_timer.1.set(key);
    }

    fn arm_xact_timeout(&self, ms: i32) -> crate::timer::Key {
        crate::arm_xact_timeout(
            &self.shared.timer,
            &self.flags,
            &self.shared.hub,
            self.pid,
            ms,
        )
    }

    /// The settings each statement's start reads, kept until one changes.
    pub(crate) fn stmt_settings(&self) -> StmtSettings {
        self.hot().stmt
    }

    /// `SetCurrentStatementStartTimestamp` (once per protocol message;
    /// Query and Execute set it at their dispatch, `report_active`), then
    /// `start_xact_command`.
    pub(crate) fn start_xact_command(&mut self) {
        if !std::mem::take(&mut self.stmt_start_set) {
            self.xact.stmt_start = types::datetime::current_timestamp();
        }
        self.start_xact_command_same_ts();
    }

    /// `start_xact_command` for the next statement of the same message:
    /// its statement (and a transaction it starts) keep the message's
    /// start time.
    fn start_xact_command_same_ts(&mut self) {
        self.arm_timeout();
        self.sync_keepalives();
        // (the session's handle: Shared::cluster takes a lock and counts
        // shared Arcs)
        let logical = match self.xact.cluster() {
            Some(c) => c.slots.effective_logical(c.in_recovery()),
            None => {
                let c = self.shared.cluster();
                c.slots.effective_logical(c.in_recovery())
            }
        };
        self.guc.effective_wal_logical = Some(logical);
        // ponytail: per statement; a function's SET of these applies from
        // the next statement on
        if let Some(io) = self.flags.io.get() {
            let st = self.stmt_settings();
            (io.zero_damaged_pages).store(st.zero_damaged_pages, Ordering::Relaxed);
            (io.ignore_checksum_failure).store(st.ignore_checksum_failure, Ordering::Relaxed);
        }
        self.arm_conn_check();
        if !self.xact_started {
            self.xact.start_command(&mut self.guc);
            self.xact_started = true;
            self.sync_xact_timeout();
        } else if self.xact.pipelining {
            self.xact.begin_implicit();
        }
    }

    /// `finish_xact_command`.
    pub(crate) fn finish_xact_command(&mut self) -> Result<(), PgError> {
        self.disarm_timeout();
        self.disarm_conn_check();
        if self.xact_started && self.xact.commit_pending() && self.query.has_on_commit() {
            // PreCommit_on_commit_actions
            let c = self.with_query_ctx(query::utility::pre_commit)?;
            self.ddl_done(c)?;
        }
        if self.xact_started {
            let generation = self.xact.generation;
            self.xact.commit_command(&mut self.guc)?;
            self.xact_started = false;
            if self.xact.generation != generation {
                // AtCommit_Portals: the ended transaction's cursors let
                // go of their executors (buffer pins) now, not at the
                // next statement
                query::portalcmds::drop_failed_cursors(&self.query, None);
            }
            // snapmgr.c SnapshotResetXmin: an idle READ COMMITTED
            // transaction block keeps no snapshot (unless a cursor or a
            // protocol portal still reads with one)
            if let Ok(tx) = self.xact.tx()
                && self.xact.is_block()
                && self.portals.is_empty()
                && self.query.exported_snapshots.borrow().is_empty()
                && !query::portalcmds::cursors_hold_snapshot(&self.query)
                && matches!(self.hot().isolation, "read committed" | "read uncommitted")
            {
                tx.reset_xmin();
            }
            self.sync_xact_timeout();
        }
        Ok(())
    }

    pub(crate) fn lexer_options(&self) -> LexerOptions {
        self.guc.memo(Self::read_lexer_options)
    }

    fn read_lexer_options(g: &guc::Guc) -> LexerOptions {
        LexerOptions {
            backslash_quote: match g.enum_str("backslash_quote") {
                "on" => BackslashQuote::On,
                "off" => BackslashQuote::Off,
                _ => BackslashQuote::SafeEncoding,
            },
            client_only_encoding: matches!(
                g.str("client_encoding"),
                "SJIS" | "BIG5" | "GBK" | "UHC" | "GB18030"
            ),
            server_encoding: {
                let name =
                    catalog::encoding_name(catalog::encoding_by_name(g.str("server_encoding")));
                // pg_unicode_to_server: no UTF8 to SQL_ASCII conversion
                fn none(enc: &str, _: &[u8]) -> Result<Vec<u8>, PgError> {
                    Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "conversion between %s and %s is not supported", "UTF8", enc
                    ))
                }
                let ascii = name == "SQL_ASCII";
                (types::mb::stored_differently(name) || ascii).then_some(parser::ServerEncoding {
                    name,
                    single_byte: !ascii && types::mb::encoding_mblen(name, &[0xff]) == 1,
                    to_utf8: types::mb::to_utf8,
                    from_utf8: if ascii { none } else { types::mb::from_utf8 },
                })
            },
        }
    }

    /// `pg_parse_query`; notices raised while parsing are queued.
    pub(crate) fn parse(&mut self, sql: &str) -> Result<Vec<RawStmt>, PgError> {
        let opts = self.lexer_options();
        parser::raw_parser(sql, opts, &mut self.notices)
    }

    /// `exec_simple_query`.
    pub fn simple_query(
        &mut self,
        out: &mut Vec<u8>,
        io: &mut dyn ClientIo,
        q: &[u8],
    ) -> Result<(), PgError> {
        self.start_xact_command();
        // drop_unnamed_stmt, and CreatePortal("") drops the unnamed portal.
        self.prepared.remove(&b""[..]);
        self.portals.remove(&b""[..]);
        let sql = utf8(q)?;
        *self.query.debug_query_string.borrow_mut() = sql.into();
        let stmts = self.parse(sql)?;
        // Several statements run in one implicit transaction block.
        let implicit = stmts.len() > 1;
        for (i, raw) in stmts.iter().enumerate() {
            if self.xact.is_aborted() && !is_exit(&raw.stmt) {
                return Err(aborted());
            }
            self.start_xact_command_same_ts();
            if implicit {
                self.xact.begin_implicit();
            }
            // Planned statements describe their rows before they run
            // (PortalStart, then PortalRun), so an error comes after that.
            let mut described = false;
            let done = if query::handles(&raw.stmt) {
                let (sent, queued) = (out.len(), self.notices.len());
                loop {
                    // (one query context for both: setting one up is
                    // per-statement work; boxed: a Prepared is 1.6 kB, each
                    // closure layer it is returned through copied it)
                    let (p, perm) = self.with_query_ctx_retry(|ctx| {
                        let p = Box::new(query::prepare(sql, raw, ctx)?);
                        let perm = query::check_permissions(&p, ctx);
                        Ok((p, perm))
                    })?;
                    self.notices.extend(p.take_notices());
                    perm?;
                    self.send_notices(out)?;
                    if let Some(cols) = p.columns()
                        && !p.modifies()
                    {
                        row_description(self.conv(), cols, &[])?.encode(out);
                        described = true;
                    }
                    if let Some((d, _)) =
                        self.stream_plan(&p, &[], &[], !described, false, out, io)?
                    {
                        break d;
                    }
                    out.truncate(sent);
                    self.notices.truncate(queued);
                }
            } else if let Stmt::Copy(c) = &raw.stmt {
                self.utility_hooked(sql, raw, |s| s.copy_stmt(sql, c, out, io))?
            } else {
                match self.utility_hooked(sql, raw, |s| s.execute(sql, &raw.stmt)) {
                    Ok(d) => d,
                    Err(e) => {
                        // FETCH's receiver starts up (RowDescription) before the
                        // row whose output fails the datum version check.
                        if let Stmt::Fetch(f) = &raw.stmt
                            && e.code == sqlstate::DATUM_VERSION_MISMATCH
                            && let Some(cols) = self.with_query_ctx(|ctx| {
                                Ok(query::portalcmds::fetch_columns(f, ctx))
                            })?
                        {
                            row_description(self.conv(), &cols, &[])?.encode(out);
                        }
                        return Err(e);
                    }
                }
            };
            self.send_notices(out)?;
            if let Some((cols, rows)) = done.rows {
                if !described {
                    let binary: &[i16] = if done.binary { &[1] } else { &[] };
                    row_description(self.conv(), &cols, binary)?.encode(out);
                }
                let conv = if done.binary {
                    Conv::default()
                } else {
                    self.conv()
                };
                for r in rows {
                    conv.backend(B::DataRow(r))?.encode(out);
                }
            }
            if i + 1 == stmts.len() {
                if implicit {
                    self.xact.end_implicit();
                }
                self.finish_xact_command()?;
                // raised by deferred triggers at commit
                self.send_notices(out)?;
            } else if matches!(raw.stmt, Stmt::Transaction(_)) {
                self.finish_xact_command()?;
                self.send_notices(out)?;
            } else {
                self.xact.command_counter_increment()?;
                // Each statement of the string gets its own timeout.
                self.disarm_timeout();
            }
            B::CommandComplete(done.tag.into_bytes()).encode(out);
        }
        self.finish_xact_command()?;
        if stmts.is_empty() {
            B::EmptyQueryResponse.encode(out);
        }
        Ok(())
    }

    /// FunctionCall (fastpath.c `HandleFunctionRequest`): libpq's large
    /// object calls (`lo_open`, `lowrite`, ...) come this way.
    // ponytail: runs `SELECT f(args)` as a simple query and picks the value
    // out of the DataRow, instead of fmgr-calling the function; no
    // `fastpath` GUC/permission special cases.
    pub fn function_call(
        &mut self,
        out: &mut Vec<u8>,
        io: &mut dyn ClientIo,
        oid: u32,
        arg_formats: &[i16],
        args: &[Option<Vec<u8>>],
        result_format: i16,
    ) -> Result<(), PgError> {
        self.start_xact_command();
        if self.xact.is_aborted() {
            return Err(aborted());
        }
        let Some(p) = self.catalog.proc(oid).cloned() else {
            return Err(error!(
                sqlstate::UNDEFINED_FUNCTION,
                "function with OID %u does not exist", oid
            ));
        };
        if p.proargtypes.len() != args.len() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "function call message contains %d arguments but function requires %d",
                args.len() as i32,
                p.proargtypes.len() as i32
            ));
        }
        const BYTEA: u32 = 17;
        let quote = |s: &str| format!("E'{}'", s.replace('\\', "\\\\").replace('\'', "''"));
        let mut lits = Vec::new();
        for (i, (a, &t)) in args.iter().zip(&p.proargtypes).enumerate() {
            let tn = self
                .catalog
                .typ(t)
                .map_or("text".to_string(), |t| t.typname.clone());
            let fmt = match arg_formats.len() {
                0 => 0,
                1 => arg_formats[0],
                _ => arg_formats.get(i).copied().unwrap_or(0),
            };
            let lit = match a {
                None => "NULL".to_string(),
                Some(b) if fmt == 1 => match (t, b.len()) {
                    (23, 4) => i32::from_be_bytes(b[..4].try_into().unwrap()).to_string(),
                    (26, 4) => u32::from_be_bytes(b[..4].try_into().unwrap()).to_string(),
                    (20, 8) => i64::from_be_bytes(b[..8].try_into().unwrap()).to_string(),
                    (BYTEA, _) => {
                        let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
                        format!("'\\x{hex}'")
                    }
                    _ => quote(&String::from_utf8_lossy(b)),
                },
                Some(b) => quote(&lossy(&self.conv().to_server(b)?)),
            };
            lits.push(format!("{lit}::pg_catalog.{tn}"));
        }
        let nsp = self
            .catalog
            .namespace(p.pronamespace)
            .map_or("pg_catalog".to_string(), |n| n.nspname.clone());
        let call = format!(
            "\"{}\".\"{}\"({})",
            nsp.replace('"', "\"\""),
            p.proname.replace('"', "\"\""),
            lits.join(", ")
        );
        let sql = match p.prorettype {
            BYTEA => format!("SELECT pg_catalog.encode({call}, 'hex')"),
            _ => format!("SELECT {call}"),
        };
        let _ = io;
        let mut cap = Capture(Vec::new());
        let mut buf = Vec::new();
        self.simple_query(&mut buf, &mut cap, sql.as_bytes())?;
        cap.0.append(&mut buf);
        let buf = cap.0;
        // Pass notices on; the DataRow holds the value.
        let mut value: Option<Vec<u8>> = None;
        let mut i = 0;
        while i + 5 <= buf.len() {
            let len = u32::from_be_bytes(buf[i + 1..i + 5].try_into().unwrap()) as usize;
            let body = &buf[i + 5..i + 1 + len];
            match buf[i] {
                b'D' => {
                    let l = i32::from_be_bytes(body[2..6].try_into().unwrap());
                    if l >= 0 {
                        value = Some(body[6..6 + l as usize].to_vec());
                    }
                }
                b'N' => out.extend_from_slice(&buf[i..i + 1 + len]),
                _ => {}
            }
            i += 1 + len;
        }
        let value = value.map(|v| {
            let text = String::from_utf8_lossy(&v).into_owned();
            match (p.prorettype, result_format) {
                (BYTEA, f) => {
                    let raw: Vec<u8> = (0..text.len() / 2)
                        .map(|k| u8::from_str_radix(&text[2 * k..2 * k + 2], 16).unwrap_or(0))
                        .collect();
                    if f == 1 {
                        raw
                    } else {
                        let hex: String = raw.iter().map(|x| format!("{x:02x}")).collect();
                        format!("\\x{hex}").into_bytes()
                    }
                }
                (23, 1) => text.parse::<i32>().unwrap_or(0).to_be_bytes().to_vec(),
                (26, 1) => text.parse::<u32>().unwrap_or(0).to_be_bytes().to_vec(),
                (20, 1) => text.parse::<i64>().unwrap_or(0).to_be_bytes().to_vec(),
                _ => v,
            }
        });
        let value = if p.prorettype == 2278 { None } else { value };
        B::FunctionCallResponse(value).encode(out);
        Ok(())
    }

    /// The current user's name (`role`, else `session_authorization`).
    fn current_user(&self) -> &str {
        match self.guc.str("role") {
            "" | "none" => self.guc.str("session_authorization"),
            r => r,
        }
    }

    /// The date/time settings for the next statement: DateStyle,
    /// IntervalStyle, TimeZone and timezone_abbreviations as set now, and
    /// the transaction and statement clocks.
    fn datetime_config(&mut self) -> types::DateTimeConfig {
        self.sync_datetime_config();
        self.dt.as_ref().unwrap().1.clone()
    }

    /// [`Self::datetime_config`] made current in `self.dt`, for the query
    /// context to borrow: no clone per statement (its shared `Arc`s,
    /// the time zone data and the locale, would be counted up and down by
    /// every session).
    fn sync_datetime_config(&mut self) {
        let changes = self.guc.changes();
        // rebuilt only when a setting changes
        if !matches!(&self.dt, Some((c, _)) if *c == changes) {
            let dt = self.read_datetime_config();
            self.dt = Some((changes, dt));
            self.dt_catalog = std::sync::Weak::new();
        }
        let dt = &mut self.dt.as_mut().unwrap().1;
        // (read again for a new catalog snapshot only)
        if !std::ptr::eq(self.dt_catalog.as_ptr(), Arc::as_ptr(&self.catalog)) {
            dt.case_mode = self.catalog.case_mode(100);
            dt.encoding = self.catalog.encoding();
            self.dt_catalog = Arc::downgrade(&self.catalog);
        }
        // (a fresh sink: a clone kept elsewhere has the last one; an
        // unshared one is just emptied, no allocation per statement)
        match Arc::get_mut(&mut dt.warnings) {
            Some(w) => {
                w.clear_poison();
                w.get_mut().unwrap_or_else(|e| e.into_inner()).clear()
            }
            None => dt.warnings = Default::default(),
        }
        errors::stack::set_max_stack_depth(dt.max_stack_depth_kb);
        dt.stmt_start = self.xact.stmt_start;
        (dt.xact_start).set(
            self.xact
                .tx()
                .map_or(dt.stmt_start, |t| t.start_timestamp()),
        );
    }

    fn read_datetime_config(&mut self) -> types::DateTimeConfig {
        let (g, abbrevs_cache, locale_cache) = (&self.guc, &mut self.abbrevs, &mut self.locale);
        {
            let tzdb = match g.tzdb() {
                Some(d) => d.clone(),
                None => Arc::new(types::datetime::TzDb::builtin_only()),
            };
            let name = g.str("timezone_abbreviations");
            let abbrevs = match abbrevs_cache {
                Some((n, a)) if n == name => a.clone(),
                _ => {
                    let dir = g.share_dir().map(|d| d.join("timezonesets"));
                    let a = types::datetime::AbbrevTable::load(name, dir.as_deref())
                        .map(Arc::new)
                        .unwrap_or_else(|_| types::datetime::AbbrevTable::default_set());
                    *abbrevs_cache = Some((name.to_string(), a.clone()));
                    a
                }
            };
            let mut dt = types::DateTimeConfig::from_gucs(
                tzdb,
                abbrevs,
                g.str("DateStyle"),
                g.enum_str("IntervalStyle"),
                g.str("TimeZone"),
            );
            let names = ["lc_monetary", "lc_numeric", "lc_time"].map(|n| g.str(n).to_string());
            dt.locale = match locale_cache {
                Some((n, l)) if *n == names => l.clone(),
                _ => {
                    let l = if names.iter().all(|n| n == "C") {
                        types::locale::c_locale()
                    } else {
                        Arc::new(types::locale::Locale::load(&names[0], &names[1], &names[2]))
                    };
                    *locale_cache = Some((names, l.clone()));
                    l
                }
            };
            dt.max_stack_depth_kb = g.int("max_stack_depth");
            dt.custom_gucs = g.custom_values();
            dt.xmloption_document = g.enum_str("xmloption") == "document";
            dt.xmlbinary_hex = g.enum_str("xmlbinary") == "hex";
            dt
        }
    }

    /// Runs `f` with what the query crate needs: the latest catalogs, the
    /// search path brought up to date (namespace.c
    /// `recomputeNamespacePath`), and the statement's snapshot.
    pub(crate) fn with_query_ctx<R>(
        &mut self,
        f: impl FnOnce(&query::QueryCtx) -> Result<R, PgError>,
    ) -> Result<R, PgError> {
        if let Some(c) = self.xact.catalog_if_changed(&self.catalog)? {
            self.catalog = c;
            self.search_path = None;
        }
        // (the same role in the same catalogs: the same rolsuper)
        if self.role_in_sync(true) {
            self.sync_is_superuser();
        } else {
            self.sync_role();
            self.mark_role_synced();
        }
        let temp = (self.xact.tx().ok()).and_then(|tx| self.query.temp_namespace(tx));
        // Temp tables may have been read since: learn whether the local
        // buffers are made.
        self.sync_local_buffers(temp.is_some() && self.guc.nloc_buffer == 0);
        let hot = self.hot();
        let (setting, user) = (hot.search_path.as_str(), hot.current_user());
        let role = self.catalog.authid_by_name(user).map_or(0, |a| a.oid);
        if !matches!(&self.search_path, Some((s, u, p)) if s == setting && u == user && p.temp == temp)
        {
            let mut sp = self.catalog.search_path(setting, role, temp)?;
            sp.backend = Some(self.query.proc_number);
            self.search_path = Some((setting.into(), user.into(), sp));
        }
        let iso = hot.isolation;
        let xact_snapshot = matches!(iso, "repeatable read" | "serializable");
        let serializable = (iso == "serializable").then_some((hot.read_only, hot.deferrable));
        #[derive(Clone, Copy)]
        struct Waits {
            lock_timeout: u32,
            deadlock_timeout: u32,
            log_lock_waits: bool,
            cost_delay: f64,
            cost: [u32; 4],
        }
        // Made again only for a new transaction, other catalogs or changed
        // settings (what the closures capture), or with a vacuum cost
        // delay (its balance starts over).
        let same = hot.vacuum_cost_delay <= 0.0
            && self.lock_wait_for.as_ref().is_some_and(|(n, c, g)| {
                *n == self.xact.serial && Arc::ptr_eq(c, &self.catalog) && *g == hot.changes
            });
        if !same {
            self.lock_wait_for = Some((self.xact.serial, self.catalog.clone(), hot.changes));
            let io = self.xact.tx()?.cluster().io.clone();
            let flags = self.flags.clone();
            let w = self.guc.memo(|g| Waits {
                lock_timeout: g.int("lock_timeout").max(0) as u32,
                deadlock_timeout: g.int("deadlock_timeout").max(0) as u32,
                log_lock_waits: g.bool("log_lock_waits"),
                cost_delay: g.real("vacuum_cost_delay"),
                cost: [
                    g.int("vacuum_cost_limit").max(1) as u32,
                    g.int("vacuum_cost_page_hit").max(0) as u32,
                    g.int("vacuum_cost_page_miss").max(0) as u32,
                    g.int("vacuum_cost_page_dirty").max(0) as u32,
                ],
            });
            self.xact.tx()?.set_lock_wait(storage::lmgr::LockWait {
                cancel: Some(Rc::new(move || {
                    flags.cancel.load(Ordering::Relaxed) || flags.terminate.load(Ordering::Relaxed)
                })),
                lock_timeout: w.lock_timeout,
                deadlock_timeout: w.deadlock_timeout,
                before_wait: self.sock.clone().map(|sock| {
                    let (shadow, notices, min, cat, conv, log) = (
                        self.shadow.clone(),
                        self.query.notices.clone(),
                        self.min_messages(),
                        self.client_catalog(),
                        self.conv(),
                        self.log.clone(),
                    );
                    Rc::new(move || {
                        let mut b = shadow.borrow_mut();
                        let had = b.len();
                        for n in notices.take() {
                            if n.severity != Severity::Info {
                                log.log(&n);
                            }
                            if n.severity >= min || n.severity == Severity::Info {
                                conv.notice_or_ascii(&n, cat.as_deref()).encode(&mut b);
                            }
                        }
                        // like pq_flush after a notice: only then does the
                        // buffered output go out
                        if b.len() > had {
                            let mut s = sock.borrow_mut();
                            let _ = s.write_all(&b).and_then(|()| s.flush());
                            b.clear();
                        }
                    }) as Rc<dyn Fn()>
                }),
                accept_invalidations: self.query.accept_invalidations(self.catalog.clone()),
                // vacuum.c VacuumUpdateCosts (an autovacuum worker sets these
                // GUCs per table)
                vacuum_cost: Some(storage::lmgr::VacuumCost {
                    delay_ms: w.cost_delay,
                    limit: w.cost[0],
                    page_hit: w.cost[1],
                    page_miss: w.cost[2],
                    page_dirty: w.cost[3],
                    balance: Rc::new(std::cell::Cell::new((0, io.buffer_usage()))),
                    io,
                }),
                sync_rep_interrupt: {
                    let flags = self.flags.clone();
                    Some(Rc::new(move || {
                        if flags.terminate.load(Ordering::SeqCst) {
                            Some(true)
                        } else {
                            flags.cancel.swap(false, Ordering::SeqCst).then_some(false)
                        }
                    }))
                },
                notice: {
                    let notices = self.query.notices.clone();
                    Some(Rc::new(move |e| notices.borrow_mut().push(e)))
                },
                log_lock_waits: w.log_lock_waits,
                log: {
                    let log = self.log.clone();
                    Some(Rc::new(move |e| log.log(&e)))
                },
                cancel_autovacuum: {
                    let shared = self.shared.clone();
                    Some(Rc::new(move |pid| {
                        let s = shared.sessions.lock().unwrap();
                        let worker = s.get(&pid).filter(|h| h.autovacuum);
                        if let Some(h) = worker {
                            h.flags.cancel.store(true, Ordering::SeqCst);
                        }
                        worker.is_some()
                    }))
                },
            });
        }
        // after the lock wait settings: a DEFERRABLE one may wait
        let snapshot = match self.no_snapshot {
            // LOCK first in a REPEATABLE READ transaction doesn't fix its
            // snapshot, and holds back no WaitForOlderSnapshots
            true => self.xact.tx()?.unregistered_snapshot(),
            false => match &self.kept_snapshot {
                Some(Some(s)) => s.clone(),
                kept => {
                    let keep = kept.is_some();
                    let s = self.xact.statement_snapshot(xact_snapshot, serializable)?;
                    if keep {
                        self.kept_snapshot = Some(Some(s.clone()));
                    }
                    s
                }
            },
        };
        // a DETACH CONCURRENTLY the snapshot sees: the partition is gone
        let (read_only, output) = (hot.read_only, hot.output);
        self.sync_datetime_config();
        let dt = &self.dt.as_ref().unwrap().1;
        // (borrowed: the catalogs' count is shared by all sessions)
        let cluster = self.xact.tx()?.cluster();
        let catalog = (self.catalog.nodetached_for(cluster, &snapshot)).unwrap_or(&self.catalog);
        let guc = std::cell::RefCell::new(&mut self.guc);
        let ctx = query::QueryCtx {
            xact: self.xact.tx()?,
            snapshot: &snapshot,
            xact_snapshot,
            read_only,
            role,
            superuser: self.superuser,
            catalog,
            search_path: &self.search_path.as_ref().unwrap().2,
            output,
            cancel: &self.flags.cancel,
            guc: &guc,
            session: &self.query,
            dt,
        };
        set_arc(&self.query.catalog, &self.catalog);
        set_arc(
            &self.query.catalog_base,
            self.xact.catalog_base_ref(&self.catalog),
        );
        self.query.xact_gen.set(self.xact.generation);
        query::portalcmds::drop_dead_cursors(&ctx);
        let r = f(&ctx);
        // Procedural code ended transactions: catch up.
        let restarts = self.query.xact_restarts.take();
        if restarts > 0 {
            // The running portal carries on in the new transaction.
            let old = self.xact.generation;
            self.xact.restarted(restarts);
            self.xact_timer.0 = self.xact.live();
            for p in self.portals.values_mut() {
                if p.generation == old {
                    p.generation = self.xact.generation;
                    p.subid = None;
                }
            }
            if let Some(c) = self.xact.catalog()? {
                self.catalog = c;
            }
            self.search_path = None;
        }
        // DDL run by procedural code (PL/pgSQL) changed the catalogs.
        if let Some(c) = self.query.take_changed_catalog() {
            // (the base: the committed catalogs the statement started
            // from, or a procedural COMMIT's; never newer ones a lock
            // took up, Session::accept_invalidations)
            let base = self.query.catalog_base.borrow().clone();
            self.xact
                .set_catalog(base.unwrap_or_else(|| self.catalog.clone()), c.clone());
            self.catalog = c;
            self.search_path = None;
        }
        // in-place catalog updates (VACUUM, ANALYZE) show to all at once
        self.xact.inplace_done();
        r
    }

    /// [`Self::with_query_ctx`] run again while a relation lock wait asks
    /// for it: the statement waited before writing anything, and the
    /// holder's commit may have changed the catalogs it looked at
    /// (namespace.c `RangeVarGetRelidExtended`'s retry after
    /// `AcceptInvalidationMessages`).
    fn with_query_ctx_retry<R>(
        &mut self,
        f: impl Fn(&query::QueryCtx) -> Result<R, PgError>,
    ) -> Result<R, PgError> {
        loop {
            // (procedural code's RAISE goes to the session's queue)
            let notices = (self.notices.len(), self.query.notices.borrow().len());
            let arm = !self.xact.did_ddl();
            let r = self.with_query_ctx(|ctx| {
                if arm {
                    ctx.xact.arm_lock_retry(true);
                }
                f(ctx)
            });
            if !self.xact.tx().is_ok_and(|t| t.take_lock_retry()) {
                return r;
            }
            self.notices.truncate(notices.0);
            self.query.notices.borrow_mut().truncate(notices.1);
        }
    }

    /// CREATE TABLE, DROP TABLE: the session uses the new catalogs right
    /// away; others see them after commit.
    fn run_utility(&mut self, sql: &str, stmt: &Stmt) -> Result<Done, PgError> {
        // wait.c ExecWaitStmt: a fixed REPEATABLE READ snapshot would hold
        // replay back
        if matches!(stmt, Stmt::Wait(_)) {
            let strict = matches!(
                self.guc.get("transaction_isolation").as_deref(),
                Some("repeatable read" | "serializable")
            );
            if (strict && self.xact.snapshot_set())
                || query::portalcmds::cursors_hold_snapshot(&self.query)
            {
                let mut e = error!(
                    sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                    "WAIT cannot be executed while the current transaction holds a snapshot"
                );
                if strict {
                    e = e.detail(
                        "This transaction runs at an isolation level higher than READ COMMITTED, so it holds a snapshot from its first query until it ends.",
                        vec![],
                    );
                }
                return Err(e);
            }
        }
        // VACUUM, CREATE/DROP TABLESPACE: PreventInTransactionBlock
        // (tiny hook here: the block state lives in the session).
        if let Some(n) = query::utility::top_level_only(stmt, &self.catalog) {
            self.xact.prevent_in_block(n)?;
        }
        // ProcessUtility's isAtomicContext
        self.query.block_state.set(if self.xact.is_block() {
            1
        } else {
            2 * u8::from(self.xact.is_sub())
        });
        self.query
            .nonatomic
            .set(matches!(stmt, Stmt::Call(_) | Stmt::Do(_)) && self.xact.not_in_block());
        // pquery.c PlannedStmtRequiresSnapshot (transaction control, SET
        // and SHOW don't get here)
        self.no_snapshot = matches!(
            stmt,
            Stmt::Lock(_)
                | Stmt::ConstraintsSet(_)
                | Stmt::Listen(_)
                | Stmt::Notify(_)
                | Stmt::Unlisten(_)
                | Stmt::CheckPoint(_)
                | Stmt::Wait(_)
        );
        // The snapshot of EXECUTE (also in CREATE TABLE AS) and REFRESH
        // comes before their locks (PortalRunUtility, then GetCachedPlan or
        // RangeVarGetRelidExtended): a restart after a lock wait keeps it.
        // (Statements analyzed at parse time lock before it; others read
        // with a fresh snapshot of their own.)
        let keep = match stmt {
            Stmt::Execute(_) | Stmt::RefreshMatView(_) => true,
            Stmt::CreateTableAs(c) => matches!(*c.query, Stmt::Execute(_)),
            _ => false,
        };
        self.kept_snapshot = keep.then_some(None);
        // Procedural code runs once: its RAISEs reach the client before a
        // lock wait, and its SPI statements recheck their own plans after
        // one (spi.rs `recheck`); stock never restarts it.
        let r = if matches!(stmt, Stmt::Do(_) | Stmt::Call(_)) {
            self.with_query_ctx(|ctx| query::utility::utility(sql, stmt, ctx))
        } else {
            self.with_query_ctx_retry(|ctx| query::utility::utility(sql, stmt, ctx))
        };
        self.kept_snapshot = None;
        self.no_snapshot = false;
        self.query.nonatomic.set(false);
        let r = r?;
        if query::utility::changes_shared_catalogs(stmt) {
            self.xact.shared_catalogs_changed();
        }
        self.notices.extend(r.notices);
        self.ddl_done(r.catalog)?;
        let rows = r.rows.map(|(cols, rows)| {
            let rows = rows
                .into_iter()
                .map(|row| row.into_iter().map(|v| v.map(String::into_bytes)).collect())
                .collect();
            (cols, rows)
        });
        Ok(Done {
            tag: r.tag,
            rows,
            binary: false,
        })
    }

    /// The session uses catalogs changed by DDL from now on.
    fn ddl_done(&mut self, c: Option<catalog::CatalogSnapshot>) -> Result<(), PgError> {
        if let Some(c) = c {
            self.xact.set_catalog(self.catalog.clone(), c);
            if let Some(c) = self.xact.catalog()? {
                self.catalog = c;
                // schema renames and drops change what the path names
                self.search_path = None;
            }
        }
        Ok(())
    }

    /// `EventTriggerOnLogin`, in a transaction of its own before the first command.
    pub fn login_event_triggers(&mut self) -> Result<(), PgError> {
        if self.catalog.rows.event_trigger.is_empty()
            && !self
                .catalog
                .database(self.catalog.db.oid)
                .is_some_and(|d| d.dathasloginevt)
        {
            return Ok(());
        }
        self.start_xact_command();
        let r = self
            .with_query_ctx(query::on_login_event_triggers)
            .and_then(|c| self.ddl_done(c))
            .and_then(|_| self.finish_xact_command());
        if r.is_err() {
            self.xact.abort_current(&mut self.guc);
            self.xact_started = false;
        }
        r
    }

    /// `RemoveTempRelationsCallback`: at session end, drop the session's
    /// temp tables in a transaction of their own.
    /// The query text of portal `name`, for `pg_stat_activity`.
    pub fn portal_query(&self, name: &[u8]) -> String {
        (self.portals.get(name)).map_or(String::new(), |p| p.stmt.sql.to_string())
    }

    pub fn end_session(&mut self) {
        self.disarm_all();
        // xlog.c do_pg_abort_backup
        if self.query.backup.borrow_mut().take().is_some() {
            self.log.log(&errors::report!(
                Warning,
                sqlstate::WARNING,
                "aborting backup due to backend exiting before pg_backup_stop was called"
            ));
        }
        if !self.query.may_have_temp() {
            return;
        }
        self.xact.abort_out_of_any(&mut self.guc);
        self.xact_started = false;
        self.start_xact_command();
        let r = (|| {
            let c = self.with_query_ctx(query::utility::remove_temp_relations)?;
            self.ddl_done(c)?;
            self.finish_xact_command()
        })();
        if let Err(e) = r {
            self.log.log(&e);
            self.xact.abort_out_of_any(&mut self.guc);
        }
        self.disarm_all();
    }

    /// `PortalRun` of a planned statement.
    fn run_plan(
        &mut self,
        p: &query::Prepared,
        ext: &[Option<types::Datum>],
    ) -> Result<Done, PgError> {
        let r = self.with_query_ctx(|ctx| query::execute_ext(p, ctx, ext))?;
        self.notices.extend(r.notices);
        let rows = r
            .rows
            .into_iter()
            .map(|row| row.into_iter().map(|v| v.map(String::into_bytes)).collect())
            .collect();
        Ok(Done {
            tag: r.tag,
            rows: r.columns.map(|c| (c, rows)),
            binary: false,
        })
    }

    /// COPY: the data flows over the connection while the statement runs.
    fn copy_stmt(
        &mut self,
        sql: &str,
        c: &parser::ast::CopyStmt,
        out: &mut Vec<u8>,
        io: &mut dyn ClientIo,
    ) -> Result<Done, PgError> {
        self.send_notices(out)?;
        let r = {
            let min = self.min_messages();
            let mut fe = CopyFe {
                out: &mut *out,
                io,
                min,
                cat: self.client_catalog(),
                conv: self.conv(),
                lost_sync: false,
            };
            let r = self.with_query_ctx(|ctx| query::copy::run(sql, c, ctx, &mut fe));
            self.lost_sync |= fe.lost_sync;
            r?
        };
        self.notices.extend(r.notices);
        Ok(Done::tag(&r.tag))
    }

    /// Runs utility statement `raw` with `run` (`ProcessUtility`), with the
    /// loaded libraries' statement hooks around it (`ProcessUtility_hook`:
    /// its query identifier, time and rows) and the nesting level raised
    /// for what it runs (not for EXECUTE and PREPARE, as
    /// pg_stat_statements counts their statements as top level).
    fn utility_hooked(
        &mut self,
        sql: &str,
        raw: &RawStmt,
        run: impl FnOnce(&mut Self) -> Result<Done, PgError>,
    ) -> Result<Done, PgError> {
        let hooks = query::modules::statement_hooks(&self.shared.libraries, &self.guc);
        let jumble = if query::modules::query_id_enabled(&self.shared.libraries, &self.guc) {
            let analyzed = matches!(
                raw.stmt,
                Stmt::Explain(_)
                    | Stmt::DeclareCursor(_)
                    | Stmt::CreateTableAs(_)
                    | Stmt::Select(_)
            ) && !self.xact.is_aborted();
            Some(if analyzed {
                self.with_query_ctx(|ctx| {
                    Ok(query::modules::utility_jumble(
                        Some(ctx),
                        sql,
                        &raw.stmt,
                        raw.stmt_location,
                    ))
                })?
            } else {
                query::modules::utility_jumble(None, sql, &raw.stmt, raw.stmt_location)
            })
        } else {
            None
        };
        let w = {
            let cx = self.session_cx();
            query::modules::utility_begin(&self.query, hooks, &cx, sql, raw, jumble)?
        };
        let r = run(self);
        let cx = self.session_cx();
        let tag = r.as_ref().ok().map(|d| d.tag.as_str());
        query::modules::utility_end(&self.query, w, &cx, sql, tag)?;
        r
    }

    /// A context for hooks between statements ([`query::modules::SessionCx`]).
    fn session_cx(&self) -> query::modules::SessionCx<'_> {
        query::modules::SessionCx {
            session: &self.query,
            guc: &self.guc,
            role: (self.catalog.authid_by_name(self.current_user())).map_or(0, |a| a.oid),
            database: self.catalog.db.oid,
        }
    }

    /// Runs one utility statement (`ProcessUtility` for the ones we have).
    fn execute(&mut self, sql: &str, stmt: &Stmt) -> Result<Done, PgError> {
        match stmt {
            Stmt::Transaction(t) => {
                let r = self.transaction_stmt(t);
                self.sync_role();
                r
            }
            Stmt::VariableSet(s) => {
                self.set_stmt(s)?;
                self.sync_role();
                Ok(Done::tag(match s.kind {
                    V::Reset | V::ResetAll => "RESET",
                    _ => "SET",
                }))
            }
            Stmt::VariableShow(s) => {
                let read_all = self.read_all_settings();
                let rows = if s.name.eq_ignore_ascii_case("all") {
                    self.guc
                        .show_all(read_all)
                        .into_iter()
                        .map(|(n, v, d)| vec![Some(n.into()), Some(v.into()), Some(d.into())])
                        .collect()
                } else {
                    self.guc.check_visible(&s.name, read_all)?;
                    vec![vec![Some(self.guc.show(&s.name)?.1.into())]]
                };
                Ok(Done {
                    tag: "SHOW".into(),
                    rows: Some((self.show_columns(&s.name)?, rows)),
                    binary: false,
                })
            }
            Stmt::DeclareCursor(d) if self.portal(d.portalname.as_bytes()).is_some() => {
                Err(error!(
                    sqlstate::DUPLICATE_CURSOR,
                    "cursor \"%s\" already exists",
                    d.portalname.as_str()
                ))
            }
            // CLOSE reaches protocol portals too (PerformPortalClose)
            Stmt::ClosePortal(c) if c.portalname.is_none() => {
                self.portals.clear();
                self.run_utility(sql, stmt)
            }
            Stmt::ClosePortal(c)
                if c.portalname
                    .as_ref()
                    .is_some_and(|n| self.portal(n.as_bytes()).is_some()) =>
            {
                self.portals
                    .remove(c.portalname.as_ref().unwrap().as_bytes());
                Ok(Done::tag("CLOSE CURSOR"))
            }
            Stmt::DeclareCursor(d)
                if d.options & parser::ast::CURSOR_OPT_HOLD == 0 && !self.xact.in_block() =>
            {
                // transformDeclareCursorStmt's analysis errors come before
                // the execution-time block check
                let raw = parser::ast::RawStmt {
                    stmt: (*d.query).clone(),
                    stmt_location: 0,
                    stmt_len: 0,
                };
                self.with_query_ctx(|ctx| query::prepare(sql, &raw, ctx).map(drop))?;
                Err(error!(
                    sqlstate::NO_ACTIVE_SQL_TRANSACTION,
                    "%s can only be used in transaction blocks", "DECLARE CURSOR"
                ))
            }
            Stmt::ConstraintsSet(_) => {
                self.warn_no_block("SET CONSTRAINTS");
                self.run_utility(sql, stmt)
            }
            Stmt::Lock(_) if !self.xact.in_block() => Err(error!(
                sqlstate::NO_ACTIVE_SQL_TRANSACTION,
                "%s can only be used in transaction blocks", "LOCK TABLE"
            )),
            Stmt::Fetch(f) => self.fetch_stmt(f),
            // DiscardAll: the session-level half; the rest is query's.
            Stmt::Discard(d) if d.target == parser::ast::DiscardMode::All => {
                self.xact.prevent_in_block("DISCARD ALL")?;
                self.set_value("session_authorization", None, Action::Set)?;
                self.guc.reset_all();
                self.sync_role();
                // PortalHashTableDeleteAll keeps the portal that is running
                let keep = self.active_portal.clone();
                self.portals.retain(|n, _| Some(n) == keep.as_ref());
                self.run_utility(sql, stmt)
            }
            // load_file (dfmgr.c); ponytail: no dlopen, only the libraries we build in.
            Stmt::Load(l) => {
                // matches dfmgr.c check_restricted_library_name (utility.c
                // passes restricted = !superuser())
                let f = l.filename.as_str();
                if !self.superuser && (!f.starts_with("$libdir/plugins/") || f[16..].contains('/'))
                {
                    return Err(error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "access to library \"%s\" is not allowed", f
                    ));
                }
                let libs = &self.shared.libraries;
                if !query::funccmds::library_loadable(libs, &l.filename) {
                    return Err(error!(
                        sqlstate::UNDEFINED_FILE,
                        "could not access file \"%s\": No such file or directory",
                        l.filename.as_str()
                    ));
                }
                query::modules::load(libs, &mut self.guc, &l.filename);
                Ok(Done::tag("LOAD"))
            }
            // standard_ProcessUtility T_AlterSystemStmt
            Stmt::AlterSystem(a) => {
                self.xact.prevent_in_block("ALTER SYSTEM")?;
                let value = self.setting_value(&a.setstmt)?;
                let name = (a.setstmt.kind != parser::ast::VariableSetKind::ResetAll)
                    .then(|| a.setstmt.name.as_deref().unwrap_or(""));
                let role = (self.catalog.authid_by_name(self.current_user())).map_or(0, |a| a.oid);
                let cat = &self.catalog;
                let granted = |n: &str| cat.parameter_aclcheck(role, n, catalog::ACL_ALTER_SYSTEM);
                self.guc
                    .alter_system(name, value.as_deref(), self.superuser, &granted)?;
                Ok(Done::tag("ALTER SYSTEM"))
            }
            s if crate::dbcommands::handles(s) => Ok(Done::tag(self.database_stmt(sql, s)?)),
            s if query::utility::handles_utility(s) => self.run_utility(sql, s),
            _ => Err(not_implemented()),
        }
    }

    /// FETCH/MOVE (`PerformPortalFetch`): a BINARY cursor's rows go out
    /// in binary format.
    fn fetch_stmt(&mut self, f: &parser::ast::FetchStmt) -> Result<Done, PgError> {
        let (r, binary) = self.with_query_ctx(|ctx| query::portalcmds::fetch(f, ctx))?;
        self.notices.extend(r.notices);
        let dt = self.datetime_config();
        let cat = self.catalog.clone();
        let conv = self.conv();
        let mut rows = None;
        if let Some((cols, text)) = r.rows {
            let out = self.with_query_ctx(|ctx| {
                let mut out = Vec::with_capacity(text.len());
                for row in text {
                    let mut o: Row = Vec::with_capacity(row.len());
                    for (v, c) in row.into_iter().zip(&cols) {
                        o.push(match v {
                            Some(t) if binary => Some(to_binary_ctx(
                                ctx,
                                &cat,
                                &dt,
                                (c.type_oid, t.as_bytes()),
                                conv,
                            )?),
                            v => v.map(String::into_bytes),
                        });
                    }
                    out.push(o);
                }
                Ok(out)
            })?;
            rows = Some((cols, out));
        }
        Ok(Done {
            tag: r.tag,
            rows,
            binary,
        })
    }

    /// SHOW's result columns (`GetPGVariableResultDesc`).
    /// (`GetPGVariableResultDesc`: an invisible parameter is an ERROR
    /// already at Parse.)
    fn show_columns(&mut self, name: &str) -> Result<Vec<Column>, PgError> {
        Ok(if name.eq_ignore_ascii_case("all") {
            ["name", "setting", "description"].map(text_column).into()
        } else {
            self.guc.check_visible(name, self.read_all_settings())?;
            vec![text_column(&self.guc.show(name)?.0)]
        })
    }

    /// The current user may see GUC_SUPERUSER_ONLY settings.
    fn read_all_settings(&self) -> bool {
        let role = (self.catalog.authid_by_name(self.current_user())).map_or(0, |a| a.oid);
        query::varcmds::read_all_settings(&self.catalog, role)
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
                    self.set_var(&o.defname, &o.arg.iter().collect::<Vec<_>>(), Action::Local)?;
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
                let user = self.current_user();
                let owner = self.catalog.authid_by_name(user).map_or(0, |a| a.oid);
                let gid = t.gid.as_deref().unwrap_or("");
                if self.xact.prepare_block(gid, owner)? {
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
                let user = self.current_user();
                let user = self.catalog.authid_by_name(user).map_or(0, |a| a.oid);
                let commit = t.kind == Tk::CommitPrepared;
                let gid = t.gid.as_deref().unwrap_or("");
                self.xact
                    .finish_prepared(gid, commit, user, self.superuser, &self.guc)?;
                if commit {
                    "COMMIT PREPARED"
                } else {
                    "ROLLBACK PREPARED"
                }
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

    /// `ImportSnapshot` (SET TRANSACTION SNAPSHOT).
    // matches src/backend/utils/time/snapmgr.c ImportSnapshot
    fn import_snapshot(&mut self, id: &str) -> Result<(), PgError> {
        let has_xid = self.xact.tx().is_ok_and(|t| t.top_xid_if_any().is_some());
        if self.xact.snapshot_set() || has_xid || self.xact.is_sub() {
            return Err(error!(
                sqlstate::ACTIVE_SQL_TRANSACTION,
                "SET TRANSACTION SNAPSHOT must be called before any query"
            ));
        }
        let iso = self.guc.get("transaction_isolation").unwrap_or_default();
        let serializable = iso == "serializable";
        if !serializable && iso != "repeatable read" {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "a snapshot-importing transaction must have isolation level SERIALIZABLE or REPEATABLE READ"
            ));
        }
        let c = self.shared.cluster();
        let e = query::snapmgr::read(&c.smgr, id)?;
        let read_only = self.guc.bool("transaction_read_only");
        if serializable {
            if e.iso != 3 {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "a serializable transaction cannot import a snapshot from a non-serializable transaction"
                ));
            }
            if e.read_only && !read_only {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "a non-read-only serializable transaction cannot import a snapshot from a read-only transaction"
                ));
            }
        }
        if e.db != self.catalog.db.oid {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot import a snapshot from a different database"
            ));
        }
        // predicate.c SetSerializableTransactionSnapshot
        if serializable && read_only && self.guc.bool("transaction_deferrable") {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "a snapshot-importing transaction must not be READ ONLY DEFERRABLE"
            ));
        }
        let ser = serializable.then_some(read_only);
        if !self.xact.import_exported(e.snapshot, e.vxid, ser)? {
            return Err(error!(
                sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                "could not import the requested snapshot"
            )
            .detail(
                "The source process with PID %d is not running anymore.",
                errors::args![e.pid],
            ));
        }
        Ok(())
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
                let id = match s.args.first() {
                    Some(Node::AConst(AConst {
                        val: Some(Value::String(id)),
                        ..
                    })) => id.clone(),
                    _ => return Err(not_implemented()),
                };
                self.import_snapshot(&id)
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
                        self.set_var(
                            &format!("{prefix}{}", d.defname),
                            &d.arg.iter().collect::<Vec<_>>(),
                            action,
                        )?;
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

    /// localbuf.c: hand temp_buffers to the session's local buffers (sized
    /// on first use) when it changed, or `force`, and learn whether they
    /// are made yet (`NLocBuffer`, for the GUC's check hook).
    fn sync_local_buffers(&mut self, force: bool) {
        let n = self.hot().temp_buffers;
        if force || n != self.temp_buffers {
            let c = &self.shared.cluster();
            self.guc.nloc_buffer = c.local_buffers(self.query.proc_number, n);
            self.temp_buffers = n;
        }
    }

    /// `set_config_option` from SQL.
    // ponytail: superuser-ness is the login role's; SET ROLE doesn't change it.
    fn set_value(&mut self, name: &str, v: Option<&str>, action: Action) -> Result<(), PgError> {
        let canon = match v {
            Some(v) => {
                if name.eq_ignore_ascii_case("temp_buffers") {
                    self.sync_local_buffers(true);
                }
                self.check_transaction_setting(name, v)?;
                // A role created by another session since our last statement.
                if let Some(c) = self.xact.catalog()?
                    && !Arc::ptr_eq(&c, &self.catalog)
                {
                    self.catalog = c;
                    self.search_path = None;
                }
                self.check_role_setting(name, v)?;
                if let Ok(tx) = self.xact.tx() {
                    query::varcmds::check_table_am_setting(&self.catalog, name, v)?;
                    let role =
                        (self.catalog.authid_by_name(self.current_user())).map_or(0, |a| a.oid);
                    query::varcmds::check_tablespace_setting(&self.catalog, tx, role, name, v)?;
                }
                self.check_ts_config_setting(name, v)?
            }
            None => None,
        };
        let v = canon.as_deref().or(v);
        // The assign hooks of role and session_authorization set
        // is_superuser before the variable itself is reported.
        let target = match (name.to_ascii_lowercase().as_str(), v) {
            ("session_authorization", Some(u)) => Some(u.to_string()),
            ("session_authorization", None) => Some(self.auth_user.clone()),
            ("role", Some(r)) if r != "none" => Some(r.to_string()),
            ("role", _) => Some(self.guc.str("session_authorization").to_string()),
            _ => None,
        };
        match target.and_then(|t| self.catalog.authid_by_name(&t).map(|a| a.rolsuper)) {
            Some(su) => {
                self.superuser = su;
                // (looked up again at the next statement, should the SET fail)
                self.role_synced = None;
                self.sync_is_superuser();
            }
            None => self.sync_role(),
        }
        let ctx = if self.superuser {
            Context::Suset
        } else {
            let role = (self.catalog.authid_by_name(self.current_user())).map_or(0, |a| a.oid);
            query::varcmds::grant_context(&self.guc, &self.catalog, role, name, Context::Userset)
        };
        self.guc
            .set(name, v, ctx, Source::Session, action)
            .map(|_| ())
    }

    /// `check_default_text_search_config` (ts_cache.c), which needs the
    /// catalogs: the configuration must exist, and the value is stored
    /// schema-qualified. `Some` is the value to store.
    fn check_ts_config_setting(&self, name: &str, v: &str) -> Result<Option<String>, PgError> {
        if !name.eq_ignore_ascii_case("default_text_search_config") {
            return Ok(None);
        }
        let Ok(tx) = self.xact.tx() else {
            return Ok(None);
        };
        let role = (self.catalog.authid_by_name(self.current_user())).map_or(0, |a| a.oid);
        let temp = self.query.temp_namespace(tx);
        let sp = self
            .catalog
            .search_path(self.guc.str("search_path"), role, temp)?;
        let cfg = guc::split_identifier_string(v, b'.', self.catalog.encoding())
            .filter(|n| !n.is_empty())
            .and_then(|n| {
                let refs: Vec<&str> = n.iter().map(String::as_str).collect();
                self.catalog
                    .ts_config_oid_by_names(&sp, &refs)
                    .ok()
                    .flatten()
            })
            .and_then(|o| self.catalog.ts_config_name(o));
        let Some((nsp, cfgname)) = cfg else {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid value for parameter \"%s\": \"%s\"", "default_text_search_config", v
            ));
        };
        let nspname = self
            .catalog
            .namespace(nsp)
            .map_or("", |n| n.nspname.as_str());
        Ok(Some(format!(
            "{}.{}",
            guc::quote_identifier(nspname, false),
            guc::quote_identifier(cfgname, false)
        )))
    }

    /// `check_role` and `check_session_authorization` (commands/variable.c).
    fn check_role_setting(&self, name: &str, v: &str) -> Result<(), PgError> {
        let auth = (self.catalog.authid_by_name(&self.auth_user)).map_or(0, |a| a.oid);
        let session = self.guc.str("session_authorization");
        query::varcmds::check_role_setting(&self.catalog, auth, session, name, v)
    }

    /// `SetCurrentRoleId`'s side effect: `superuser` and the
    /// `is_superuser` setting follow the current user.
    pub(crate) fn sync_role(&mut self) {
        if let Some(a) = self.catalog.authid_by_name(self.current_user()) {
            self.superuser = a.rolsuper;
        }
        self.sync_is_superuser();
    }

    /// `role` and `session_authorization` are as [`Self::mark_role_synced`]
    /// saw them (and, if `catalogs`, so are the catalogs).
    pub(crate) fn role_in_sync(&self, catalogs: bool) -> bool {
        let hot = self.hot();
        self.role_synced.as_ref().is_some_and(|(r, a, c)| {
            (!catalogs || Arc::ptr_eq(c, &self.catalog))
                && *r == hot.role
                && *a == hot.session_authorization
        })
    }

    pub(crate) fn mark_role_synced(&mut self) {
        let hot = self.hot();
        self.role_synced = Some((
            hot.role.clone(),
            hot.session_authorization.clone(),
            self.catalog.clone(),
        ));
    }

    pub(crate) fn sync_is_superuser(&mut self) {
        if self.hot().is_superuser != self.superuser {
            let _ = self.guc.set(
                "is_superuser",
                Some(if self.superuser { "on" } else { "off" }),
                Context::Internal,
                Source::DynamicDefault,
                Action::Set,
            );
        }
    }

    /// The check hooks of `transaction_isolation`, `transaction_read_only`
    /// and `transaction_deferrable` (commands/variable.c).
    fn check_transaction_setting(&self, name: &str, v: &str) -> Result<(), PgError> {
        let (sub, snap) = (self.xact.is_sub(), self.xact.snapshot_set());
        query::varcmds::check_transaction_setting(&self.guc, sub, snap, name, v)?;
        // check_transaction_read_only's RecoveryInProgress()
        let in_recovery = self.shared.cluster().in_recovery();
        if in_recovery
            && name.eq_ignore_ascii_case("transaction_read_only")
            && types::parse_bool(v) == Some(false)
        {
            return Err(PgError::new(
                errors::Severity::Error,
                errors::sqlstate::ACTIVE_SQL_TRANSACTION,
                "cannot set transaction read-write mode during recovery",
                vec![],
            ));
        }
        Ok(())
    }

    /// A live portal (one from an ended transaction is gone).
    fn portal(&mut self, name: &[u8]) -> Option<&mut Portal> {
        let g = self.xact.generation;
        // a failed subtransaction's portals stay until ROLLBACK TO cleans up
        let tx = self.xact.tx().ok().filter(|_| !self.xact.is_aborted());
        let dead = |p: &Portal| {
            p.generation != g || p.subid.zip(tx).is_some_and(|(id, tx)| !tx.subid_live(id))
        };
        if self.portals.get(name).is_some_and(dead) {
            self.portals.remove(name);
        }
        self.portals.get_mut(name)
    }

    pub(crate) fn prepared(&self, name: &[u8]) -> Result<Prepared, PgError> {
        let found = if name.is_empty() {
            self.prepared.get(name).cloned()
        } else {
            self.query.prepared.borrow().get(&lossy(name)).cloned()
        };
        found.ok_or_else(|| {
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
        mut param_types: Vec<u32>,
    ) -> Result<(), PgError> {
        self.start_xact_command();
        if name.is_empty() {
            self.prepared.remove(&name);
        }
        let sql = utf8(query)?;
        let mut stmts = self.parse(sql)?;
        if stmts.len() > 1 {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "cannot insert multiple commands into a prepared statement"
            ));
        }
        let stmt = stmts.pop().map(Rc::new);
        let (mut result, mut plan) = (None, None);
        let cache = Rc::new(query::preparecmds::PlanCache::default());
        if let Some(raw) = &stmt {
            if self.xact.is_aborted() && !is_exit(&raw.stmt) {
                return Err(aborted());
            }
            if let Stmt::VariableShow(s) = &raw.stmt {
                result = Some(self.show_columns(&s.name)?);
            } else if let Stmt::Call(c) = &raw.stmt {
                result = self.with_query_ctx(|ctx| {
                    query::funccmds::call_columns(sql, &c.funccall, ctx, &mut param_types)
                })?;
            } else if let Stmt::Fetch(f) = &raw.stmt {
                result = self.with_query_ctx(|ctx| Ok(query::portalcmds::fetch_columns(f, ctx)))?;
            } else if let Stmt::Wait(_) = &raw.stmt {
                result = Some(query::waitcmd::result_columns());
            } else if let Stmt::Explain(e) = &raw.stmt {
                if let Some(t) = self.with_query_ctx(|ctx| {
                    query::utility::param_types(sql, &raw.stmt, ctx, &param_types)
                })? {
                    param_types = t;
                }
                let libs = &self.shared.libraries;
                result = Some(query::explain::result_columns(sql, e, &self.guc, libs)?);
            } else if query::handles(&raw.stmt) {
                // Analysis errors come from Parse, planning's from Bind.
                // (the first Bind uses this plan while it is good)
                let (p, types) = self.with_query_ctx_retry(|ctx| {
                    let (p, types) = query::prepare_for_bind_params(sql, raw, ctx, &param_types)?;
                    let p = Rc::new(p);
                    cache.keep(ctx, &p);
                    Ok((p, types))
                })?;
                param_types = types;
                self.notices.extend(p.take_notices());
                result = p
                    .columns()
                    .filter(|_| !p.rows_simple_only())
                    .map(<[Column]>::to_vec);
                plan = Some(p);
            } else if query::utility::handles_utility(&raw.stmt) {
                // DECLARE and CREATE TABLE AS analyze their query at Parse.
                if let Some(t) = self.with_query_ctx(|ctx| {
                    query::utility::param_types(sql, &raw.stmt, ctx, &param_types)
                })? {
                    param_types = t;
                }
                self.with_query_ctx(|ctx| {
                    query::utility::parse_analyze(sql, &raw.stmt, ctx, &param_types)
                })?;
            }
        }
        let mut entry = Prepared::new(sql.into(), stmt, param_types, result, plan);
        entry.cache = cache;
        if name.is_empty() {
            self.prepared.insert(name, entry);
        } else {
            let mut map = self.query.prepared.borrow_mut();
            let key = lossy(&name);
            if map.contains_key(&key) {
                return Err(error!(
                    sqlstate::DUPLICATE_PSTATEMENT,
                    "prepared statement \"%s\" already exists", key
                ));
            }
            entry.prepare_time = self.xact.stmt_start;
            map.insert(key, entry);
        }
        self.send_notices(out)?;
        B::ParseComplete.encode(out);
        Ok(())
    }

    /// `INJECTION_POINT` in this session (also in an aborted transaction).
    fn injection_point(&mut self, name: &str) -> Result<(), PgError> {
        if !cfg!(feature = "injection-points") {
            return Ok(());
        }
        let c = self.shared.cluster();
        let notices = std::cell::RefCell::new(Vec::new());
        let notice = |e: PgError| notices.borrow_mut().push(e);
        let r = (c.injection_points()).run(name, None, self.query.backend_pid, &notice, &|| Ok(()));
        self.notices.append(&mut notices.into_inner());
        r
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
        values: &[Option<Vec<u8>>],
        result_formats: Vec<i16>,
    ) -> Result<(), PgError> {
        let nparams = values.len();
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
        // ponytail: statements we can't analyze don't know their $n count.
        if !unknown(&p) && nparams != p.param_types.len() {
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
        // protocol portals and SQL cursors share one name space (portalmem.c)
        if !portal.is_empty()
            && (self.portal(&portal).is_some()
                || self.with_query_ctx(|ctx| {
                    Ok(query::portalcmds::cursor_exists(ctx, &lossy(&portal)))
                })?)
        {
            return Err(error!(
                sqlstate::DUPLICATE_CURSOR,
                "cursor \"%s\" already exists",
                lossy(&portal)
            ));
        }
        // (CreatePortal's checks passed)
        self.injection_point("bind-portal-created")?;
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
        let mut params = Vec::new();
        let conv = self.conv();
        let on_error = self.guc.int("log_parameter_max_length_on_error");
        for (i, v) in values.iter().enumerate() {
            let fmt = format(param_formats, i);
            params.push(match v {
                None => None,
                Some(b) => {
                    let t = p.param_types.get(i).copied().unwrap_or(0);
                    // BindParamCbData: the value once converted, cut to
                    // log_parameter_max_length_on_error
                    let portal = &portal;
                    let at = |e: PgError, val: Option<&str>| {
                        let val = val.map(|v| crate::stmtlog::quoted(v, on_error));
                        let n = (i + 1) as i32;
                        errcontext(
                            e,
                            match (portal.is_empty(), val) {
                                (true, Some(v)) => errors::Msg {
                                    id: "unnamed portal parameter $%d = %s",
                                    args: errors::args![n, v],
                                },
                                (true, None) => errors::Msg {
                                    id: "unnamed portal parameter $%d",
                                    args: errors::args![n],
                                },
                                (false, Some(v)) => errors::Msg {
                                    id: "portal \"%s\" parameter $%d = %s",
                                    args: errors::args![lossy(portal), n, v],
                                },
                                (false, None) => errors::Msg {
                                    id: "portal \"%s\" parameter $%d",
                                    args: errors::args![lossy(portal), n],
                                },
                            },
                        )
                    };
                    match fmt {
                        0 => {
                            let b = conv.to_server(b).map_err(|e| at(e, None))?;
                            let s = utf8(&b).map_err(|e| at(e, None))?;
                            Some(
                                self.with_query_ctx(|ctx| query::bind_param(ctx, t, s))
                                    .map_err(|e| at(e, Some(s)))?,
                            )
                        }
                        1 => Some(
                            self.with_query_ctx(|ctx| {
                                query::bind_param_binary(ctx, t, b, (i + 1) as i32)
                            })
                            .map_err(|e| at(e, None))?,
                        ),
                        f => {
                            return Err(error!(
                                sqlstate::INVALID_PARAMETER_VALUE,
                                "unsupported format code: %d", f as i32
                            ));
                        }
                    }
                }
            });
        }
        // GetCachedPlan: the plan, locked and rechecked (made again on
        // the catalogs a lock wait took up). Planning checks the views read
        // first thing; PortalStart runs ExecutorStart (which checks all
        // permissions) for plain SELECTs; other statements start at Execute.
        // BuildParamLogString: shown by errors from here on (ParamsErrorCallback)
        let params_str = (on_error != 0 && !values.is_empty())
            .then(|| crate::stmtlog::param_string(values, param_formats, on_error));
        let mut p = p;
        let mut rest = || {
            if p.plan.is_some() {
                // (one query context for all of it: setting one up is
                // per-statement work)
                let plan = self.with_query_ctx_retry(|ctx| {
                    let plan = query::preparecmds::bind_plan(&p, &params, ctx)?;
                    query::check_view_permissions(&plan, ctx)?;
                    plan.check_planned()?;
                    if plan.starts_at_bind() {
                        query::check_permissions(&plan, ctx)?;
                    }
                    Ok(plan)
                })?;
                p.plan = Some(plan);
            }
            // (PortalDefineQuery)
            self.injection_point("bind-portal-defined")
        };
        rest().map_err(|e| params_context(e, &portal, params_str.as_deref()))?;
        let generation = self.xact.generation;
        let subid = self.xact.tx().ok().map(|t| t.subid());
        self.portals.insert(
            portal,
            Portal {
                stmt: p,
                formats: result_formats,
                params,
                params_str,
                ran: None,
                live: None,
                done: false,
                generation,
                subid,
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
        if self.xact.is_aborted() && (p.result.is_some() || unknown(&p)) {
            return Err(aborted());
        }
        if unknown(&p) {
            return Err(not_implemented());
        }
        if target == Target::Statement {
            B::ParameterDescription(p.param_types.clone()).encode(out);
        }
        // UtilityTupleDescriptor of EXECUTE: the prepared statement's own.
        let result = match p.stmt.as_deref().map(|r| &r.stmt) {
            Some(Stmt::Execute(e)) => self
                .query
                .prepared
                .borrow()
                .get(&e.name)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_PSTATEMENT,
                        "prepared statement \"%s\" does not exist",
                        e.name.as_str()
                    )
                })?
                .result
                .clone(),
            _ => p.result.clone(),
        };
        match &result {
            Some(cols) => row_description(self.conv(), cols, &formats)?.encode(out),
            None => B::NoData.encode(out),
        }
        Ok(())
    }

    /// `exec_execute_message`.
    pub fn execute_message(
        &mut self,
        out: &mut Vec<u8>,
        io: &mut dyn ClientIo,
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
        let done = portal.done;
        let sql = portal.stmt.sql.clone();
        *self.query.debug_query_string.borrow_mut() = sql.to_string().into();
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
        let ps = self.portal(name).and_then(|p| p.params_str.clone());
        let r = self
            .run_portal(out, io, name, max_rows)
            .map_err(|e| params_context(e, name, ps.as_deref()));
        // PortalRun's PG_CATCH: MarkPortalFailed
        if r.is_err()
            && let Some(p) = self.portal(name)
        {
            p.done = true;
        }
        r
    }

    /// The running part of [`Self::execute_message`] (`PortalRun`).
    fn run_portal(
        &mut self,
        out: &mut Vec<u8>,
        io: &mut dyn ClientIo,
        name: &[u8],
        max_rows: i32,
    ) -> Result<(), PgError> {
        let portal = self.portal(name).expect("checked by execute_message");
        let raw = portal
            .stmt
            .stmt
            .clone()
            .expect("checked by execute_message");
        let started = portal.ran.is_some();
        let (plan, formats) = (portal.stmt.plan.clone(), portal.formats.clone());
        let (ext, sql) = (portal.params.clone(), portal.stmt.sql.clone());
        let live = portal.live.is_some();
        if let Some(p) = &plan
            && !p.modifies()
            && !started
            && (max_rows > 0 || live)
        {
            return self.execute_live(out, io, name, p, &ext, &formats, max_rows);
        }
        let mut streamed = None;
        if !started {
            self.flags.cancel.store(false, Ordering::SeqCst);
            let d = match &plan {
                // SELECTs with a row limit went to execute_live; INSERT ...
                // RETURNING runs to completion first (PORTAL_ONE_RETURNING).
                Some(p) if max_rows <= 0 => {
                    let (mut p, sent) = (p.clone(), out.len());
                    let (d, n) = loop {
                        if let Some(r) =
                            self.stream_plan(&p, &ext, &formats, false, true, out, io)?
                        {
                            break r;
                        }
                        out.truncate(sent);
                        let types = self.portal(name).map(|po| po.stmt.param_types.clone());
                        let types = types.unwrap_or_default();
                        let (np, _) = self.with_query_ctx_retry(|ctx| {
                            query::prepare_for_bind_params(&sql, &raw, ctx, &types)
                        })?;
                        np.check_planned()?;
                        p = Rc::new(np);
                    };
                    streamed = Some(n);
                    d
                }
                Some(p) => self.run_plan(p, &ext)?,
                None => match &raw.stmt {
                    Stmt::Copy(c) => {
                        self.utility_hooked(&sql, &raw, |s| s.copy_stmt(&sql, c, out, io))?
                    }
                    stmt => {
                        self.active_portal = Some(name.to_vec());
                        if query::utility::takes_params(stmt) {
                            let types = self.portal(name).map(|p| p.stmt.param_types.clone());
                            *self.query.call_params.borrow_mut() =
                                Some((types.unwrap_or_default(), ext.clone()));
                        }
                        let d = self.utility_hooked(&sql, &raw, |s| s.execute(&sql, stmt));
                        self.query.call_params.take();
                        self.active_portal = None;
                        d?
                    }
                },
            };
            self.send_notices(out)?;
            let mut rows: VecDeque<Row> = d.rows.map_or_else(VecDeque::new, |(_, r)| r.into());
            if streamed.is_none()
                && let Some(cols) = plan.as_ref().and_then(|p| p.columns())
                && formats.contains(&1)
            {
                let dt = self.datetime_config();
                let cat = self.catalog.clone();
                let conv = self.conv();
                self.with_query_ctx(|ctx| {
                    for r in &mut rows {
                        for (i, (v, c)) in r.iter_mut().zip(cols).enumerate() {
                            if let Some(t) = v
                                && format(&formats, i) == 1
                            {
                                *t = to_binary_ctx(ctx, &cat, &dt, (c.type_oid, t), conv)?;
                            }
                        }
                    }
                    Ok(())
                })?;
            }
            if let Some(p) = self.portal(name) {
                p.ran = Some((d.tag, rows));
            }
        }
        let conv = self.conv();
        let (tag, suspended) = match self.portal(name) {
            Some(p) => {
                let (tag, rows) = p.ran.as_mut().unwrap();
                let n = if let Some(n) = streamed {
                    n
                } else if max_rows <= 0 {
                    rows.len()
                } else {
                    rows.len().min(max_rows as usize)
                };
                if streamed.is_none() {
                    for mut r in rows.drain(..n) {
                        for (i, v) in r.iter_mut().enumerate() {
                            if let Some(t) = v
                                && format(&p.formats, i) == 0
                            {
                                conv.to_client(t)?;
                            }
                        }
                        B::DataRow(r).encode(out);
                    }
                }
                // A finished SHOW or SELECT portal can run again (and send
                // nothing), a utility statement's can't (PORTAL_UTIL_SELECT
                // and PORTAL_ONE_SELECT vs PORTAL_MULTI_QUERY).
                p.done = p.stmt.result.is_none();
                // SELECT's and FETCH's tag counts this Execute's rows
                // (PortalRun).
                let verb = tag.split(' ').next().unwrap_or_default();
                let tag = if matches!(verb, "SELECT" | "FETCH") && p.stmt.result.is_some() {
                    format!("{verb} {n}")
                } else {
                    tag.clone()
                };
                (tag, !rows.is_empty())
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
            self.send_notices(out)?;
        } else {
            self.xact.command_counter_increment()?;
            self.xact.pipelining = true;
        }
        B::CommandComplete(tag.into_bytes()).encode(out);
        Ok(())
    }

    /// Execute of a SELECT portal a few rows at a time: start its executor
    /// the first time, then resume it (`PortalRun` with `max_rows`).
    #[allow(clippy::too_many_arguments)]
    fn execute_live(
        &mut self,
        out: &mut Vec<u8>,
        io: &mut dyn ClientIo,
        name: &[u8],
        p: &Rc<query::Prepared>,
        ext: &[Option<types::Datum>],
        formats: &[i16],
        max_rows: i32,
    ) -> Result<(), PgError> {
        let mut live = match self.portal(name).and_then(|po| po.live.take()) {
            Some(l) => l,
            None => {
                self.flags.cancel.store(false, Ordering::SeqCst);
                self.with_query_ctx(|ctx| {
                    query::portalcmds::Portal::start(
                        ctx,
                        p.clone(),
                        ext.to_vec(),
                        parser::ast::CURSOR_OPT_NO_SCROLL,
                    )
                })?
            }
        };
        let count = if max_rows <= 0 {
            parser::ast::FETCH_ALL
        } else {
            max_rows as i64
        };
        let r = self.stream_rows(p, formats, false, false, out, io, &mut |ctx, sink| {
            let n = live.run_select(ctx, true, count, Some(sink))?;
            Ok((format!("SELECT {n}"), Vec::new()))
        });
        let at_end = live.at_end();
        if let Some(po) = self.portal(name) {
            po.live = Some(live);
        }
        let (done, _) = r?;
        self.send_notices(out)?;
        self.xact.pipelining = true;
        if !at_end {
            B::PortalSuspended.encode(out);
            return Ok(());
        }
        self.xact.command_counter_increment()?;
        B::CommandComplete(done.tag.into_bytes()).encode(out);
        Ok(())
    }

    /// Close: removing something that doesn't exist is fine.
    pub fn close_message(&mut self, target: Target, name: &[u8]) {
        match target {
            Target::Statement => {
                self.prepared.remove(name);
                self.query.prepared.borrow_mut().remove(&lossy(name));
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
