//! A minimal blocking client on top of `wire`: startup, trust auth, simple
//! and extended query, COPY in/out. Collects every backend message a
//! statement produces, so callers can compare them.

use std::io::{self, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::time::Duration;
use wire::{
    Authentication, BackendMessage as B, FrontendMessage as F, PROTOCOL_3_0, Startup, Target,
};

/// Where and how to connect.
#[derive(Clone, Debug)]
pub struct Config {
    /// A directory (starts with `/`: Unix socket `<dir>/.s.PGSQL.<port>`) or
    /// a TCP host name, like libpq's `-h`.
    pub host: String,
    pub port: u16,
    pub user: String,
    pub dbname: String,
    /// Extra startup parameters (GUCs such as `DateStyle`, `application_name`).
    pub params: Vec<(String, String)>,
    /// Read timeout; a statement that takes longer counts as a lost connection.
    pub timeout: Option<Duration>,
}

impl Config {
    /// Parses `host[:port]` or `/socket/dir[:port]`; the port defaults to 5432.
    pub fn target(s: &str) -> (String, u16) {
        match s.rsplit_once(':').map(|(h, p)| (h, p.parse())) {
            Some((h, Ok(p))) => (h.to_string(), p),
            _ => (s.to_string(), 5432),
        }
    }
}

enum Stream {
    Tcp(TcpStream),
    Unix(UnixStream),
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
        match self {
            Stream::Tcp(s) => s.flush(),
            Stream::Unix(s) => s.flush(),
        }
    }
}

/// Everything the server sent for one statement, up to ReadyForQuery.
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub msgs: Vec<B>,
    /// Set if the connection broke (I/O error, timeout, bad message, EOF).
    pub lost: Option<String>,
}

pub struct Client {
    r: BufReader<Stream>,
    /// ParameterStatus values from startup.
    pub params: Vec<(Vec<u8>, Vec<u8>)>,
    /// NoticeResponse fields sent during startup (a login WARNING).
    pub notices: Vec<Vec<(u8, Vec<u8>)>>,
}

fn to_err(e: wire::Error) -> String {
    match e {
        wire::Error::Eof => "server closed the connection unexpectedly".into(),
        e => e.to_string(),
    }
}

/// `S: message` from ErrorResponse fields, for connect errors.
fn error_text(fields: &[(u8, Vec<u8>)]) -> String {
    let get = |c| {
        fields
            .iter()
            .find(|f| f.0 == c)
            .map_or_else(String::new, |f| String::from_utf8_lossy(&f.1).into_owned())
    };
    format!("{}:  {}", get(b'S'), get(b'M'))
}

impl Client {
    pub fn connect(cfg: &Config) -> Result<Client, String> {
        let addr = format!("{}:{}", cfg.host, cfg.port);
        let stream = if cfg.host.starts_with('/') {
            let path = format!("{}/.s.PGSQL.{}", cfg.host, cfg.port);
            let s = UnixStream::connect(&path).map_err(|e| format!("{path}: {e}"))?;
            s.set_read_timeout(cfg.timeout).map_err(|e| e.to_string())?;
            Stream::Unix(s)
        } else {
            let s = TcpStream::connect(&addr).map_err(|e| format!("{addr}: {e}"))?;
            s.set_read_timeout(cfg.timeout).map_err(|e| e.to_string())?;
            s.set_nodelay(true).map_err(|e| e.to_string())?;
            Stream::Tcp(s)
        };
        let mut c = Client {
            r: BufReader::new(stream),
            params: Vec::new(),
            notices: Vec::new(),
        };
        let mut params = vec![
            (b"user".to_vec(), cfg.user.clone().into_bytes()),
            (b"database".to_vec(), cfg.dbname.clone().into_bytes()),
        ];
        params.extend(
            cfg.params
                .iter()
                .map(|(k, v)| (k.clone().into_bytes(), v.clone().into_bytes())),
        );
        let mut out = Vec::new();
        Startup::Message {
            version: PROTOCOL_3_0,
            params,
        }
        .encode(&mut out);
        c.send(&out).map_err(|e| e.to_string())?;
        loop {
            match wire::read_backend(&mut c.r).map_err(to_err)? {
                B::Authentication(Authentication::Ok) => {}
                // ponytail: trust auth only; add password/MD5/SCRAM-SHA-256
                // (SASL) exchanges here when a test needs them.
                B::Authentication(a) => {
                    return Err(format!("authentication method not supported: {a:?}"));
                }
                B::ParameterStatus { name, value } => c.params.push((name, value)),
                B::NoticeResponse(f) => c.notices.push(f),
                B::BackendKeyData { .. } => {}
                B::NegotiateProtocolVersion { .. } => {}
                B::ErrorResponse(f) => return Err(error_text(&f)),
                B::ReadyForQuery(_) => return Ok(c),
                m => return Err(format!("unexpected message during startup: {m:?}")),
            }
        }
    }

    fn send(&mut self, buf: &[u8]) -> io::Result<()> {
        self.r.get_mut().write_all(buf)
    }

    /// Runs `sql` and collects the reply. Simple protocol sends one Query;
    /// extended sends Parse/Bind/Describe(portal)/Execute/Sync with no
    /// parameters and text results. `copy_data` answers a CopyInResponse
    /// (an empty COPY if `None`).
    pub fn run(
        &mut self,
        sql: &str,
        copy_data: Option<&[u8]>,
        extended: bool,
        binary: bool,
    ) -> Outcome {
        let mut o = Outcome::default();
        if let Err(e) = self.exchange(sql, copy_data, extended, binary, &mut o.msgs) {
            o.lost = Some(e);
        }
        o
    }

    /// Sends `msgs` and a Sync, and collects the reply up to ReadyForQuery
    /// (e.g. a named statement's Parse, or a Bind/Execute of one).
    pub fn run_msgs(&mut self, msgs: &[F]) -> Outcome {
        let mut o = Outcome::default();
        let mut out = Vec::new();
        for m in msgs.iter().chain([&F::Sync]) {
            m.encode(&mut out);
        }
        if let Err(e) = self.send(&out) {
            o.lost = Some(e.to_string());
            return o;
        }
        loop {
            match wire::read_backend(&mut self.r) {
                Ok(m) => {
                    let end = matches!(m, B::ReadyForQuery(_));
                    o.msgs.push(m);
                    if end {
                        return o;
                    }
                }
                Err(e) => {
                    o.lost = Some(to_err(e));
                    return o;
                }
            }
        }
    }

    fn exchange(
        &mut self,
        sql: &str,
        copy_data: Option<&[u8]>,
        extended: bool,
        binary: bool,
        msgs: &mut Vec<B>,
    ) -> Result<(), String> {
        let q = sql.as_bytes().to_vec();
        let mut out = Vec::new();
        let copy = extended
            && sql
                .trim_start()
                .get(..4)
                .is_some_and(|w| w.eq_ignore_ascii_case("copy"));
        let mut synced = !copy;
        if extended {
            let empty = Vec::new;
            for m in [
                F::Parse {
                    name: empty(),
                    query: q,
                    param_types: vec![],
                },
                F::Bind {
                    portal: empty(),
                    statement: empty(),
                    param_formats: vec![],
                    params: vec![],
                    result_formats: if binary { vec![1] } else { vec![] },
                },
                F::Describe(Target::Portal, empty()),
                F::Execute {
                    portal: empty(),
                    max_rows: 0,
                },
                // A COPY's Sync waits for the data (or the error): a Sync sent
                // ahead of an error that comes before the data is read would
                // leave a second ReadyForQuery behind.
                if copy { F::Flush } else { F::Sync },
            ] {
                m.encode(&mut out);
            }
        } else {
            F::Query(q).encode(&mut out);
        }
        self.send(&out).map_err(|e| e.to_string())?;
        loop {
            let m = wire::read_backend(&mut self.r).map_err(to_err)?;
            match &m {
                B::CopyInResponse(_) => {
                    let mut out = Vec::new();
                    // ponytail: one CopyData for the whole payload; fine up
                    // to the 1 GB message limit.
                    if let Some(d) = copy_data.filter(|d| !d.is_empty()) {
                        F::CopyData(d.to_vec()).encode(&mut out);
                    }
                    F::CopyDone.encode(&mut out);
                    if extended {
                        F::Sync.encode(&mut out);
                        synced = true;
                    }
                    self.send(&out).map_err(|e| e.to_string())?;
                }
                B::ErrorResponse(_) | B::CommandComplete(_) | B::EmptyQueryResponse if !synced => {
                    let mut out = Vec::new();
                    F::Sync.encode(&mut out);
                    self.send(&out).map_err(|e| e.to_string())?;
                    synced = true;
                }
                B::CopyBothResponse(_) => {
                    msgs.push(m);
                    return Err("CopyBothResponse is not supported".into());
                }
                B::ReadyForQuery(_) => {
                    msgs.push(m);
                    return Ok(());
                }
                _ => {}
            }
            msgs.push(m);
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let mut out = Vec::new();
        F::Terminate.encode(&mut out);
        let _ = self.send(&out);
    }
}
