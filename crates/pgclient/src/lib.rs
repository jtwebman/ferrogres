//! A blocking PostgreSQL frontend client: the subset of libpq that dblink
//! and postgres_fdw use (connect with trust/password/MD5/SCRAM-SHA-256,
//! simple and extended query, the asynchronous `send`/`get_result` calls,
//! COPY, cancel requests, notices and notifications). Messages are
//! encoded and decoded by `wire`.

pub mod conninfo;
mod scram;

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use wire::{
    Authentication, BackendMessage as B, FieldDescription, FrontendMessage as F, PROTOCOL_3_0,
    Startup, Target, TransactionStatus,
};

pub use wire::TransactionStatus as XactStatus;

/// ErrorResponse/NoticeResponse fields: (code, value).
pub type Fields = Vec<(u8, Vec<u8>)>;

/// `ExecStatusType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    EmptyQuery,
    CommandOk,
    TuplesOk,
    CopyIn,
    CopyOut,
    FatalError,
}

/// A `PGresult`.
#[derive(Clone, Debug)]
pub struct PgResult {
    pub status: Status,
    pub fields: Vec<FieldDescription>,
    pub rows: Vec<Vec<Option<Vec<u8>>>>,
    /// `PQcmdStatus`.
    pub tag: String,
    /// The error's fields (`PQresultErrorField`).
    pub error: Fields,
}

impl PgResult {
    fn new(status: Status) -> PgResult {
        PgResult {
            status,
            fields: Vec::new(),
            rows: Vec::new(),
            tag: String::new(),
            error: Vec::new(),
        }
    }

    fn error(fields: Fields) -> PgResult {
        PgResult {
            error: fields,
            ..PgResult::new(Status::FatalError)
        }
    }

    /// A client-side failure (`PGRES_FATAL_ERROR` with message `msg`).
    pub fn client_error(msg: &str) -> PgResult {
        PgResult::error(vec![
            (b'S', b"ERROR".to_vec()),
            (b'M', msg.trim_end().as_bytes().to_vec()),
        ])
    }

    /// `PQresultErrorField`.
    pub fn field(&self, code: u8) -> Option<String> {
        field(&self.error, code)
    }

    /// `PQresultErrorMessage`.
    pub fn error_message(&self) -> String {
        if self.error.is_empty() {
            String::new()
        } else {
            error_text(&self.error)
        }
    }

    /// `PQgetvalue` as a string (`None` for NULL).
    pub fn value(&self, row: usize, col: usize) -> Option<&str> {
        self.rows[row][col]
            .as_deref()
            .map(|v| std::str::from_utf8(v).unwrap_or(""))
    }

    /// `PQcmdTuples`.
    pub fn cmd_tuples(&self) -> u64 {
        self.tag
            .rsplit(' ')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    pub fn ok(&self) -> bool {
        matches!(self.status, Status::CommandOk | Status::TuplesOk)
    }
}

/// A field of ErrorResponse/NoticeResponse fields.
pub fn field(f: &Fields, code: u8) -> Option<String> {
    f.iter()
        .find(|(c, _)| *c == code)
        .map(|(_, v)| String::from_utf8_lossy(v).into_owned())
}

/// `pqBuildErrorMessage3` at the default verbosity.
pub fn error_text(f: &Fields) -> String {
    let mut s = format!(
        "{}:  {}\n",
        field(f, b'S').unwrap_or_default(),
        field(f, b'M').unwrap_or_default()
    );
    for (code, label) in [(b'D', "DETAIL"), (b'H', "HINT"), (b'W', "CONTEXT")] {
        if let Some(v) = field(f, code) {
            s.push_str(&format!("{label}:  {v}\n"));
        }
    }
    s
}

/// A `PGnotify`.
#[derive(Clone, Debug)]
pub struct Notification {
    pub channel: String,
    pub pid: i32,
    pub payload: String,
}

enum Stream {
    Tcp(TcpStream),
    Unix(UnixStream),
}

impl Stream {
    fn set_nonblocking(&self, on: bool) -> io::Result<()> {
        match self {
            Stream::Tcp(s) => s.set_nonblocking(on),
            Stream::Unix(s) => s.set_nonblocking(on),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.read(b),
            Stream::Unix(s) => s.read(b),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.write(b),
            Stream::Unix(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Where a connection goes.
#[derive(Clone, Debug)]
enum Addr {
    Unix(String),
    Tcp(String, u16),
}

impl Addr {
    fn open(&self) -> io::Result<Stream> {
        Ok(match self {
            Addr::Unix(p) => Stream::Unix(UnixStream::connect(p)?),
            Addr::Tcp(h, p) => {
                let s = TcpStream::connect((h.as_str(), *p))?;
                s.set_nodelay(true)?;
                Stream::Tcp(s)
            }
        })
    }

    /// libpq's "connection to server ... failed: " prefix.
    fn failed(&self) -> String {
        match self {
            Addr::Unix(p) => format!("connection to server on socket \"{p}\" failed: "),
            Addr::Tcp(h, p) => {
                let ip = (h.as_str(), *p)
                    .to_socket_addrs()
                    .ok()
                    .and_then(|mut a| a.next())
                    .map_or_else(String::new, |a| a.ip().to_string());
                format!("connection to server at \"{h}\" ({ip}), port {p} failed: ")
            }
        }
    }
}

const LOST: &str = "server closed the connection unexpectedly\n\tThis probably means the server terminated abnormally\n\tbefore or while processing the request.\n";

/// A `PGconn`.
pub struct Conn {
    stream: Stream,
    addr: Addr,
    buf: Vec<u8>,
    /// ParameterStatus values.
    params: Vec<(String, String)>,
    pid: i32,
    key: Vec<u8>,
    xact: TransactionStatus,
    /// Notices received and not yet taken.
    pub notices: Vec<Fields>,
    /// Notifications received and not yet taken (`PQnotifies`).
    pub notifies: VecDeque<Notification>,
    /// `PQerrorMessage`.
    error: String,
    used_password: bool,
    /// Finished results not yet returned by [`Conn::get_result`].
    done: VecDeque<PgResult>,
    /// The result being received.
    cur: Option<PgResult>,
    /// Rows of a COPY OUT.
    copy_out: VecDeque<Vec<u8>>,
    /// The server ended its side of a COPY BOTH (CopyDone).
    copy_done: bool,
    /// A query is out and its ReadyForQuery hasn't come.
    busy: bool,
    /// The query out is a `PQsendPrepare`: its ParseComplete is the result.
    prepare_only: bool,
    broken: bool,
    /// The connection options in effect (`PQconninfo`), user and dbname
    /// resolved.
    pub options: Vec<(String, String)>,
}

/// The environment libpq reads: the process environment, overridden by
/// the caller (`env`).
fn getenv(env: &dyn Fn(&str) -> Option<String>, k: &str) -> Option<String> {
    env(k).or_else(|| std::env::var(k).ok())
}

impl Conn {
    /// `PQconnectdb`: connect with conninfo string `s`. `env` overrides
    /// environment variables (`setenv` of the session). The error is
    /// `PQerrorMessage` (with trailing newline).
    pub fn connect(s: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<Conn, String> {
        Conn::connect_opts(conninfo::parse(s)?, env)
    }

    /// `PQconnectdbParams` with options `opts` (later ones win).
    pub fn connect_opts(
        opts: Vec<(String, String)>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Conn, String> {
        Conn::connect_over(opts, env, None)
    }

    /// [`Conn::connect_opts`] over a connected socket `stream` instead of
    /// the address in `opts` (a server in the same process: single-user mode).
    pub fn connect_stream(opts: Vec<(String, String)>, stream: UnixStream) -> Result<Conn, String> {
        Conn::connect_over(opts, &|_| None, Some(stream))
    }

    fn connect_over(
        mut opts: Vec<(String, String)>,
        env: &dyn Fn(&str) -> Option<String>,
        given: Option<UnixStream>,
    ) -> Result<Conn, String> {
        let env = &|k: &str| getenv(env, k);
        conninfo::apply_service(&mut opts, env).map_err(|e| e + "\n")?;
        let get = |k: &str| -> Option<String> {
            opts.iter()
                .rev()
                .find(|(o, v)| o == k && !v.is_empty())
                .map(|(_, v)| v.clone())
                .or_else(|| conninfo::option(k).and_then(|o| o.envvar).and_then(env))
                .filter(|v| !v.is_empty())
        };
        let user = get("user")
            .or_else(|| env("USER"))
            .unwrap_or_else(|| "postgres".into());
        let dbname = get("dbname").unwrap_or_else(|| user.clone());
        let port_s = get("port").unwrap_or_else(|| "5432".into());
        let port: u16 = match port_s.parse::<u16>() {
            Ok(p) if p > 0 => p,
            _ => return Err(format!("invalid port number: \"{port_s}\"\n")),
        };
        let host = get("host")
            .map(|h| h.split(',').next().unwrap_or("").to_string())
            .filter(|h| !h.is_empty());
        let addr = match (get("hostaddr"), host) {
            (Some(a), _) => Addr::Tcp(a, port),
            (None, Some(h)) if !h.starts_with('/') && !h.starts_with('@') => Addr::Tcp(h, port),
            (None, h) => Addr::Unix(format!(
                "{}/.s.PGSQL.{port}",
                h.unwrap_or_else(|| "/tmp".into())
            )),
        };
        let stream = match given {
            Some(s) => Ok(Stream::Unix(s)),
            None => addr.open(),
        };
        let stream = stream.map_err(|e| {
            let mut m = format!("{}{}", addr.failed(), io_text(&e));
            if let Addr::Unix(_) = addr {
                if e.kind() == io::ErrorKind::NotFound
                    || e.kind() == io::ErrorKind::ConnectionRefused
                {
                    m.push_str(
                        "\n\tIs the server running locally and accepting connections on that socket?",
                    );
                }
            } else {
                m.push_str("\n\tIs the server running on that host and accepting TCP/IP connections?");
            }
            m + "\n"
        })?;
        let mut c = Conn {
            stream,
            addr: addr.clone(),
            buf: Vec::new(),
            params: Vec::new(),
            pid: 0,
            key: Vec::new(),
            xact: TransactionStatus::Idle,
            notices: Vec::new(),
            notifies: VecDeque::new(),
            error: String::new(),
            used_password: false,
            done: VecDeque::new(),
            cur: None,
            copy_out: VecDeque::new(),
            copy_done: false,
            busy: false,
            prepare_only: false,
            broken: false,
            options: Vec::new(),
        };
        let mut params = vec![
            (b"user".to_vec(), user.clone().into_bytes()),
            (b"database".to_vec(), dbname.clone().into_bytes()),
        ];
        let appname = get("application_name").or_else(|| get("fallback_application_name"));
        for (k, v) in [
            ("options", get("options")),
            ("application_name", appname),
            ("client_encoding", get("client_encoding")),
            ("replication", get("replication")),
        ] {
            if let Some(v) = v {
                params.push((k.as_bytes().to_vec(), v.into_bytes()));
            }
        }
        let fail = |e: String| format!("{}{}", addr.failed(), e);
        let mut out = Vec::new();
        Startup::Message {
            version: PROTOCOL_3_0,
            params,
        }
        .encode(&mut out);
        c.stream.write_all(&out).map_err(|e| fail(io_text(&e)))?;
        let password = get("password");
        let mut sasl: Option<scram::Client> = None;
        loop {
            let m = c.read_message().map_err(|_| fail(LOST.into()))?;
            match m {
                B::Authentication(a) => {
                    let reply = match a {
                        Authentication::Ok => None,
                        Authentication::CleartextPassword => {
                            let pw = password.as_deref().ok_or_else(no_password)?;
                            c.used_password = true;
                            Some(F::password(pw.as_bytes()))
                        }
                        Authentication::Md5Password { salt } => {
                            let pw = password.as_deref().ok_or_else(no_password)?;
                            c.used_password = true;
                            Some(F::password(md5_password(&user, pw, &salt).as_bytes()))
                        }
                        Authentication::Sasl(mechs) => {
                            if !mechs.iter().any(|m| m == b"SCRAM-SHA-256") {
                                return Err(fail(
                                    "none of the server's SASL authentication mechanisms are supported\n".into(),
                                ));
                            }
                            let pw = password.as_deref().ok_or_else(no_password)?;
                            c.used_password = true;
                            let s = scram::Client::new(pw);
                            let first = s.first_message();
                            sasl = Some(s);
                            Some(
                                wire::SaslInitialResponse {
                                    mechanism: b"SCRAM-SHA-256".to_vec(),
                                    data: Some(first.into_bytes()),
                                }
                                .to_message(),
                            )
                        }
                        Authentication::SaslContinue(data) => {
                            let s = sasl
                                .as_mut()
                                .ok_or_else(|| fail("unexpected SASL message\n".into()))?;
                            let fin = s.final_message(&data).map_err(|e| fail(e + "\n"))?;
                            Some(F::AuthResponse(fin.into_bytes()))
                        }
                        Authentication::SaslFinal(data) => {
                            let s = sasl
                                .as_ref()
                                .ok_or_else(|| fail("unexpected SASL message\n".into()))?;
                            s.verify(&data).map_err(|e| fail(e + "\n"))?;
                            None
                        }
                        a => {
                            return Err(fail(format!(
                                "authentication method requested by server is not supported: {a:?}\n"
                            )));
                        }
                    };
                    if let Some(r) = reply {
                        c.send(&r).map_err(|e| fail(io_text(&e)))?;
                    }
                }
                B::ErrorResponse(f) => return Err(fail(error_text(&f))),
                B::ReadyForQuery(s) => {
                    c.xact = s;
                    break;
                }
                m => c.handle(m),
            }
        }
        opts.retain(|(k, _)| k != "user" && k != "dbname");
        opts.push(("user".into(), user));
        opts.push(("dbname".into(), dbname));
        c.options = opts;
        Ok(c)
    }

    fn send(&mut self, m: &F) -> io::Result<()> {
        let mut out = Vec::new();
        m.encode(&mut out);
        self.stream.write_all(&out)
    }

    fn send_all(&mut self, ms: &[F]) -> bool {
        let mut out = Vec::new();
        for m in ms {
            m.encode(&mut out);
        }
        match self.stream.write_all(&out) {
            Ok(()) => true,
            Err(e) => {
                self.lost(&io_text(&e));
                false
            }
        }
    }

    /// A complete message from the buffer, if there is one.
    fn buffered(&mut self) -> Option<Result<B, String>> {
        if self.buf.len() < 5 {
            return None;
        }
        let len = u32::from_be_bytes(self.buf[1..5].try_into().unwrap()) as usize;
        if self.buf.len() < 1 + len {
            return None;
        }
        let tag = self.buf[0];
        let r = B::decode(tag, &self.buf[5..1 + len]).map_err(|e| e.to_string());
        self.buf.drain(..1 + len);
        Some(r)
    }

    /// The next message, waiting for it.
    fn read_message(&mut self) -> Result<B, String> {
        loop {
            if let Some(m) = self.buffered() {
                return m;
            }
            let mut b = [0u8; 8192];
            match self.stream.read(&mut b) {
                Ok(0) => return Err(LOST.into()),
                Ok(n) => self.buf.extend_from_slice(&b[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(io_text(&e)),
            }
        }
    }

    /// The connection broke: fail the query in progress.
    fn lost(&mut self, msg: &str) {
        self.broken = true;
        self.error = msg.to_string();
        if self.busy {
            self.cur = None;
            self.done.push_back(PgResult::client_error(msg));
            self.busy = false;
        }
    }

    /// Takes a message outside startup.
    fn handle(&mut self, m: B) {
        match m {
            B::RowDescription(f) => {
                let mut r = PgResult::new(Status::TuplesOk);
                r.fields = f;
                self.cur = Some(r);
            }
            B::DataRow(v) => {
                if let Some(r) = &mut self.cur {
                    r.rows.push(v);
                }
            }
            B::CommandComplete(tag) => {
                let mut r = self
                    .cur
                    .take()
                    .unwrap_or_else(|| PgResult::new(Status::CommandOk));
                r.tag = String::from_utf8_lossy(&tag).into_owned();
                self.done.push_back(r);
            }
            B::PortalSuspended => {
                if let Some(r) = self.cur.take() {
                    self.done.push_back(r);
                }
            }
            B::ParseComplete if self.prepare_only => {
                self.done.push_back(PgResult::new(Status::CommandOk))
            }
            B::EmptyQueryResponse => self.done.push_back(PgResult::new(Status::EmptyQuery)),
            B::ErrorResponse(f) => {
                self.cur = None;
                self.error = error_text(&f);
                self.done.push_back(PgResult::error(f));
            }
            B::ReadyForQuery(s) => {
                self.xact = s;
                self.busy = false;
            }
            B::NoticeResponse(f) => self.notices.push(f),
            B::NotificationResponse {
                pid,
                channel,
                payload,
            } => self.notifies.push_back(Notification {
                channel: String::from_utf8_lossy(&channel).into_owned(),
                pid,
                payload: String::from_utf8_lossy(&payload).into_owned(),
            }),
            B::ParameterStatus { name, value } => {
                let (n, v) = (
                    String::from_utf8_lossy(&name).into_owned(),
                    String::from_utf8_lossy(&value).into_owned(),
                );
                match self.params.iter_mut().find(|(k, _)| *k == n) {
                    Some(p) => p.1 = v,
                    None => self.params.push((n, v)),
                }
            }
            B::BackendKeyData { pid, key } => {
                self.pid = pid;
                self.key = key;
            }
            B::CopyInResponse(_) => self.done.push_back(PgResult::new(Status::CopyIn)),
            B::CopyOutResponse(_) | B::CopyBothResponse(_) => {
                self.done.push_back(PgResult::new(Status::CopyOut))
            }
            B::CopyData(d) => self.copy_out.push_back(d),
            B::CopyDone => self.copy_done = true,
            _ => {}
        }
    }

    fn start(&mut self) -> bool {
        if self.broken {
            self.error = "no connection to the server\n".into(); // (fe-exec.c PQsendQueryStart)
            return false;
        }
        if self.busy {
            self.error = "another command is already in progress\n".into();
            return false;
        }
        self.error.clear();
        self.done.clear();
        self.copy_done = false;
        self.busy = true;
        self.prepare_only = false;
        true
    }

    /// `PQsendQuery`.
    pub fn send_query(&mut self, sql: &str) -> bool {
        self.start() && self.send_all(&[F::Query(sql.as_bytes().to_vec())])
    }

    /// `PQsendQueryParams` with text parameters of unspecified types (or
    /// `types`) and text results.
    pub fn send_query_params(
        &mut self,
        sql: &str,
        types: &[u32],
        params: &[Option<String>],
    ) -> bool {
        self.start()
            && self.send_all(&[
                F::Parse {
                    name: Vec::new(),
                    query: sql.as_bytes().to_vec(),
                    param_types: types.to_vec(),
                },
                bind(b"", params),
                F::Describe(Target::Portal, Vec::new()),
                F::Execute {
                    portal: Vec::new(),
                    max_rows: 0,
                },
                F::Sync,
            ])
    }

    /// `PQsendPrepare`.
    pub fn send_prepare(&mut self, name: &str, sql: &str, types: &[u32]) -> bool {
        let ok = self.start();
        self.prepare_only = ok;
        ok && self.send_all(&[
            F::Parse {
                name: name.as_bytes().to_vec(),
                query: sql.as_bytes().to_vec(),
                param_types: types.to_vec(),
            },
            F::Sync,
        ])
    }

    /// `PQsendQueryPrepared` with text parameters and results.
    pub fn send_query_prepared(&mut self, name: &str, params: &[Option<String>]) -> bool {
        self.start()
            && self.send_all(&[
                bind(name.as_bytes(), params),
                F::Describe(Target::Portal, Vec::new()),
                F::Execute {
                    portal: Vec::new(),
                    max_rows: 0,
                },
                F::Sync,
            ])
    }

    /// `PQgetResult`: the next result of the query, waiting for it; `None`
    /// once all are in.
    pub fn get_result(&mut self) -> Option<PgResult> {
        loop {
            if let Some(r) = self.done.pop_front() {
                // a parse-only Sync gives just ReadyForQuery: PQprepare's
                // COMMAND_OK comes from ParseComplete; see `prepare`
                return Some(r);
            }
            if !self.busy {
                return None;
            }
            match self.read_message() {
                Ok(m) => self.handle(m),
                Err(e) => self.lost(&e),
            }
        }
    }

    /// The last of the query's results (`PQexec` after a send).
    fn last_result(&mut self, sent: bool) -> PgResult {
        if !sent {
            return PgResult::client_error(&self.error.clone());
        }
        let mut last = None;
        while let Some(r) = self.get_result() {
            let copy = matches!(r.status, Status::CopyIn | Status::CopyOut);
            last = Some(r);
            if copy {
                break;
            }
        }
        last.unwrap_or_else(|| PgResult::new(Status::CommandOk))
    }

    /// `PQexec`.
    pub fn exec(&mut self, sql: &str) -> PgResult {
        let sent = self.send_query(sql);
        self.last_result(sent)
    }

    /// `PQexecParams` (text parameters, unspecified types unless `types`).
    pub fn exec_params(&mut self, sql: &str, types: &[u32], params: &[Option<String>]) -> PgResult {
        let sent = self.send_query_params(sql, types, params);
        self.last_result(sent)
    }

    /// `PQprepare`.
    pub fn prepare(&mut self, name: &str, sql: &str, types: &[u32]) -> PgResult {
        let sent = self.send_prepare(name, sql, types);
        self.last_result(sent)
    }

    /// `PQexecPrepared`.
    pub fn exec_prepared(&mut self, name: &str, params: &[Option<String>]) -> PgResult {
        let sent = self.send_query_prepared(name, params);
        self.last_result(sent)
    }

    /// `PQconsumeInput`: read what has arrived without waiting.
    pub fn consume_input(&mut self) -> bool {
        if self.broken {
            return false;
        }
        if self.stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut ok = true;
        let mut b = [0u8; 8192];
        loop {
            match self.stream.read(&mut b) {
                Ok(0) => {
                    ok = false;
                    break;
                }
                Ok(n) => self.buf.extend_from_slice(&b[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        let _ = self.stream.set_nonblocking(false);
        while let Some(m) = self.buffered() {
            match m {
                Ok(m) => self.handle(m),
                Err(e) => {
                    self.lost(&e);
                    return false;
                }
            }
        }
        if !ok {
            self.lost(LOST);
        }
        ok
    }

    /// Wait up to `timeout` for input and take it (`WaitLatchOrSocket` +
    /// `PQconsumeInput`); false if the connection broke.
    pub fn wait(&mut self, timeout: std::time::Duration) -> bool {
        if self.broken {
            return false;
        }
        let set = |s: &Stream, t| match s {
            Stream::Tcp(s) => s.set_read_timeout(t),
            Stream::Unix(s) => s.set_read_timeout(t),
        };
        let _ = set(&self.stream, Some(timeout));
        let mut b = [0u8; 8192];
        let r = self.stream.read(&mut b);
        let _ = set(&self.stream, None);
        match r {
            Ok(0) => {
                self.lost(LOST);
                return false;
            }
            Ok(n) => self.buf.extend_from_slice(&b[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => {
                self.lost(&io_text(&e));
                return false;
            }
        }
        while let Some(m) = self.buffered() {
            match m {
                Ok(m) => self.handle(m),
                Err(e) => {
                    self.lost(&e);
                    return false;
                }
            }
        }
        true
    }

    /// `PQisBusy`: would [`Conn::get_result`] wait?
    pub fn is_busy(&self) -> bool {
        self.busy && self.done.is_empty()
    }

    /// `PQputCopyData`.
    pub fn put_copy_data(&mut self, data: &[u8]) -> bool {
        self.send_all(&[F::CopyData(data.to_vec())])
    }

    /// `PQputCopyEnd` (`err`: CopyFail with that message).
    pub fn put_copy_end(&mut self, err: Option<&str>) -> bool {
        let m = match err {
            Some(e) => F::CopyFail(e.as_bytes().to_vec()),
            None => F::CopyDone,
        };
        self.send_all(&[m])
    }

    /// `PQgetCopyData` (blocking): the next row of a COPY OUT, `None` at its
    /// end (then [`Conn::get_result`] has the command's result).
    pub fn get_copy_data(&mut self) -> Option<Vec<u8>> {
        loop {
            if let Some(d) = self.copy_out.pop_front() {
                return Some(d);
            }
            if !self.busy {
                return None;
            }
            match self.read_message() {
                Ok(B::CopyDone) => return None,
                Ok(m) => {
                    let done = matches!(m, B::CommandComplete(_) | B::ErrorResponse(_));
                    self.handle(m);
                    if done {
                        return None;
                    }
                }
                Err(e) => {
                    self.lost(&e);
                    return None;
                }
            }
        }
    }

    /// A row of a COPY OUT / COPY BOTH already received, if any (the
    /// non-blocking `PQgetCopyData`; [`Conn::wait`] receives).
    pub fn try_copy_data(&mut self) -> Option<Vec<u8>> {
        self.copy_out.pop_front()
    }

    /// Did the server end its side of the COPY BOTH (CopyDone), with all
    /// its rows taken? Clears the flag.
    pub fn take_copy_done(&mut self) -> bool {
        self.copy_out.is_empty() && std::mem::take(&mut self.copy_done)
    }

    /// The error a COPY BOTH ended with, if the server sent one.
    pub fn take_error(&mut self) -> Option<PgResult> {
        let i = self
            .done
            .iter()
            .position(|r| r.status == Status::FatalError)?;
        self.done.remove(i)
    }

    /// `PQcancel`: ask the server to cancel the running query. The error
    /// is libpq's message.
    pub fn cancel(&self) -> Result<(), String> {
        let mut s = self
            .addr
            .open()
            .map_err(|e| format!("{}{}", self.addr.failed(), io_text(&e)))?;
        let mut out = Vec::new();
        Startup::Cancel {
            pid: self.pid,
            key: self.key.clone(),
        }
        .encode(&mut out);
        s.write_all(&out).map_err(|e| io_text(&e))?;
        // the server closes the connection when it's done
        let mut b = [0u8; 16];
        let _ = s.read(&mut b);
        Ok(())
    }

    /// `PQerrorMessage`.
    pub fn error_message(&self) -> &str {
        &self.error
    }

    /// `PQparameterStatus`.
    pub fn parameter_status(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    /// `PQserverVersion` (e.g. 190000).
    pub fn server_version(&self) -> i32 {
        let v = self.parameter_status("server_version").unwrap_or("");
        let mut it = v.split(|c: char| !c.is_ascii_digit());
        let major: i32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let minor: i32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        if major >= 10 {
            major * 10000 + minor
        } else {
            major * 10000 + minor * 100
        }
    }

    /// `PQtransactionStatus` (`None`: PQTRANS_ACTIVE or bad).
    pub fn transaction_status(&self) -> Option<TransactionStatus> {
        (!self.busy && !self.broken).then_some(self.xact)
    }

    /// `PQstatus() == CONNECTION_BAD`.
    pub fn is_bad(&self) -> bool {
        self.broken
    }

    /// `PQconnectionUsedPassword`.
    pub fn used_password(&self) -> bool {
        self.used_password
    }

    /// `PQbackendPID`.
    pub fn backend_pid(&self) -> i32 {
        self.pid
    }

    /// The notices received since the last call.
    pub fn take_notices(&mut self) -> Vec<Fields> {
        std::mem::take(&mut self.notices)
    }
}

impl Drop for Conn {
    /// `PQfinish`: Terminate.
    fn drop(&mut self) {
        if !self.broken {
            let _ = self.send(&F::Terminate);
        }
    }
}

fn bind(statement: &[u8], params: &[Option<String>]) -> F {
    F::Bind {
        portal: Vec::new(),
        statement: statement.to_vec(),
        param_formats: Vec::new(),
        params: params
            .iter()
            .map(|p| p.as_ref().map(|s| s.as_bytes().to_vec()))
            .collect(),
        result_formats: Vec::new(),
    }
}

fn no_password() -> String {
    "fe_sendauth: no password supplied\n".into()
}

/// libpq's text for an OS error (`strerror`).
fn io_text(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "No such file or directory".into(),
        io::ErrorKind::ConnectionRefused => "Connection refused".into(),
        io::ErrorKind::PermissionDenied => "Permission denied".into(),
        _ => {
            let s = e.to_string();
            s.split(" (os error").next().unwrap_or(&s).to_string()
        }
    }
}

/// `pg_md5_encrypt` twice: `"md5" + md5(md5(password + user) + salt)`.
fn md5_password(user: &str, pw: &str, salt: &[u8; 4]) -> String {
    let hex = |b: [u8; 16]| b.iter().map(|c| format!("{c:02x}")).collect::<String>();
    let inner = hex(types::digest::md5(format!("{pw}{user}").as_bytes()));
    let mut m = inner.into_bytes();
    m.extend_from_slice(salt);
    format!("md5{}", hex(types::digest::md5(&m)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_auth() {
        // md5(md5("pwuser") || salt)
        let h = md5_password("user", "pw", &[1, 2, 3, 4]);
        assert!(h.starts_with("md5") && h.len() == 35);
    }

    #[test]
    fn error_text_layout() {
        let f = vec![
            (b'S', b"ERROR".to_vec()),
            (b'M', b"boom".to_vec()),
            (b'D', b"why".to_vec()),
        ];
        assert_eq!(error_text(&f), "ERROR:  boom\nDETAIL:  why\n");
    }
}
