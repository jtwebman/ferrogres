//! Frontend/backend protocol 3.0 and 3.2 messages.
//!
//! Matches `doc/src/sgml/protocol.sgml` ("Message Formats", "Error and Notice
//! Message Fields"), with framing and limits from `src/backend/libpq/pqcomm.c`,
//! `pqformat.c`, `src/backend/tcop/backend_startup.c` and `postgres.c`
//! (`SocketBackend`).
//!
//! Pure: encodes into `Vec<u8>`, decodes from `&[u8]` or any [`Read`]. No
//! sockets, no threads.
//!
//! Protocol strings are raw bytes (`Vec<u8>`, without the NUL) in whatever
//! encoding the peer uses. Converting them (upstream's `pq_getmsgstring` /
//! `pq_sendstring` do `pg_client_to_server` / `pg_server_to_client`) is the
//! caller's job. When encoding, a string is cut at its first NUL, as C would.

mod backend;
mod frontend;
#[cfg(test)]
mod tests;

pub use backend::*;
pub use frontend::*;

use errors::{PgError, Severity, SqlState, sqlstate};
use std::fmt;
use std::io::{self, Read, Write};

/// Startup parameters: (name, value) pairs in packet order.
pub type Params = Vec<(Vec<u8>, Vec<u8>)>;

pub const fn protocol(major: u32, minor: u32) -> u32 {
    (major << 16) | minor
}
pub const PROTOCOL_3_0: u32 = protocol(3, 0);
pub const PROTOCOL_3_2: u32 = protocol(3, 2);
/// Newest version we speak (`PG_PROTOCOL_LATEST`).
pub const PROTOCOL_LATEST: u32 = PROTOCOL_3_2;
pub const CANCEL_REQUEST_CODE: u32 = protocol(1234, 5678);
pub const NEGOTIATE_SSL_CODE: u32 = protocol(1234, 5679);
pub const NEGOTIATE_GSS_CODE: u32 = protocol(1234, 5680);

/// Startup packet body limit, not counting the length word (pqcomm.h).
pub const MAX_STARTUP_PACKET_LENGTH: usize = 10000;
/// `pq_getmessage` limits, counting the length word (libpq.h).
pub const SMALL_MESSAGE_LIMIT: usize = 10000;
pub const LARGE_MESSAGE_LIMIT: usize = 0x3fff_fffe; // MaxAllocSize - 1
/// Limit for password/SASL/GSS response messages (auth.h).
pub const MAX_AUTH_TOKEN_LENGTH: usize = 65535;
/// Longest cancel key accepted in a CancelRequest / BackendKeyData (3.2).
pub const MAX_CANCEL_KEY_LENGTH: usize = 256;

/// Why reading a message failed. Tells the caller what to do next.
#[derive(Debug)]
pub enum Error {
    /// The stream failed.
    Io(io::Error),
    /// Clean end of stream before the first byte of a message.
    Eof,
    /// Framing is broken (upstream `COMMERROR`): log it, send nothing, close.
    Comm(PgError),
    /// Send this to the peer. Severity `Error`: the whole message was
    /// consumed and the stream is still in sync. `Fatal`: send, then close.
    Report(PgError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Io(e) => e.fmt(f),
            Error::Eof => f.write_str("end of stream"),
            Error::Comm(e) | Error::Report(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e)
    }
}

pub(crate) fn err(
    sev: Severity,
    code: SqlState,
    msg: &'static str,
    args: Vec<errors::Arg>,
) -> PgError {
    PgError::new(sev, code, msg, args)
}

/// A protocol-violation ERROR with no arguments (the `pq_getmsg*` errors).
pub(crate) fn violation(msg: &'static str) -> PgError {
    err(Severity::Error, sqlstate::PROTOCOL_VIOLATION, msg, vec![])
}

fn comm(msg: &'static str) -> Error {
    Error::Comm(err(
        Severity::Log,
        sqlstate::PROTOCOL_VIOLATION,
        msg,
        vec![],
    ))
}

/// Reads fields off a message body, like upstream's `pq_getmsg*`.
pub(crate) struct Cur<'a>(pub &'a [u8]);

type Res<T> = Result<T, PgError>;

impl<'a> Cur<'a> {
    pub fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        if n > self.0.len() {
            return Err(violation("insufficient data left in message"));
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn arr<const N: usize>(&mut self) -> Res<[u8; N]> {
        let mut a = [0; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }
    pub fn u8(&mut self) -> Res<u8> {
        let (&b, rest) = self
            .0
            .split_first()
            .ok_or_else(|| violation("no data left in message"))?;
        self.0 = rest;
        Ok(b)
    }
    pub fn i16(&mut self) -> Res<i16> {
        Ok(i16::from_be_bytes(self.arr()?))
    }
    pub fn u16(&mut self) -> Res<u16> {
        Ok(u16::from_be_bytes(self.arr()?))
    }
    pub fn i32(&mut self) -> Res<i32> {
        Ok(i32::from_be_bytes(self.arr()?))
    }
    pub fn u32(&mut self) -> Res<u32> {
        Ok(u32::from_be_bytes(self.arr()?))
    }
    /// A NUL-terminated string.
    pub fn cstr(&mut self) -> Res<Vec<u8>> {
        let n = self
            .0
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| violation("invalid string in message"))?;
        let s = self.0[..n].to_vec();
        self.0 = &self.0[n + 1..];
        Ok(s)
    }
    /// Int32 length then that many bytes; -1 means NULL.
    pub fn value(&mut self) -> Res<Option<Vec<u8>>> {
        let n = self.i32()?;
        if n == -1 {
            return Ok(None);
        }
        let n = usize::try_from(n).map_err(|_| violation("insufficient data left in message"))?;
        Ok(Some(self.take(n)?.to_vec()))
    }
    /// A u16 count, then that many items.
    pub fn list<T>(&mut self, mut item: impl FnMut(&mut Self) -> Res<T>) -> Res<Vec<T>> {
        let n = self.u16()?;
        (0..n).map(|_| item(self)).collect()
    }
    pub fn rest(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0).to_vec()
    }
    /// `pq_getmsgend`.
    pub fn end(&self) -> Res<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(violation("invalid message format"))
        }
    }
}

// Writers. Counts are sent as Int16; callers keep them within upstream's
// limits (65535 parameters, 1664 columns).
pub(crate) fn put_cstr(out: &mut Vec<u8>, s: &[u8]) {
    let n = s.iter().position(|&b| b == 0).unwrap_or(s.len());
    out.extend_from_slice(&s[..n]);
    out.push(0);
}
pub(crate) fn put_value(out: &mut Vec<u8>, v: Option<&[u8]>) {
    match v {
        None => out.extend((-1i32).to_be_bytes()),
        Some(v) => {
            out.extend((v.len() as i32).to_be_bytes());
            out.extend_from_slice(v);
        }
    }
}
pub(crate) fn put_count(out: &mut Vec<u8>, n: usize) {
    out.extend((n as u16).to_be_bytes());
}
/// Appends an Int32 length (including itself) and the body `f` writes.
// ponytail: no check for bodies over 4 GB; upstream caps at 1 GB before this.
pub(crate) fn with_len(out: &mut Vec<u8>, f: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend([0; 4]);
    f(out);
    let len = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&len.to_be_bytes());
}
pub(crate) fn frame(out: &mut Vec<u8>, tag: u8, f: impl FnOnce(&mut Vec<u8>)) {
    out.push(tag);
    with_len(out, f);
}

/// Reads one byte; `None` at a clean end of stream.
pub fn read_tag(r: &mut impl Read) -> Result<Option<u8>, Error> {
    let mut b = [0];
    loop {
        match r.read(&mut b) {
            Ok(0) => return Ok(None),
            Ok(_) => return Ok(Some(b[0])),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Io(e)),
        }
    }
}

fn read_full(r: &mut impl Read, buf: &mut [u8], eof_msg: &'static str) -> Result<(), Error> {
    r.read_exact(buf).map_err(|e| match e.kind() {
        io::ErrorKind::UnexpectedEof => comm(eof_msg),
        _ => Error::Io(e),
    })
}

/// Reads a length word and the body after it (upstream `pq_getmessage`).
/// `max_len` counts the length word. Use after [`read_tag`].
pub fn read_body(r: &mut impl Read, max_len: usize) -> Result<Vec<u8>, Error> {
    let mut len = [0; 4];
    read_full(r, &mut len, "unexpected EOF within message length word")?;
    let len = u32::from_be_bytes(len) as usize;
    if len < 4 || len > max_len {
        return Err(comm("invalid message length"));
    }
    // A usual message is read in one go; past 64 kB, grow as data arrives
    // instead of trusting the length up front.
    if len - 4 <= 1 << 16 {
        let mut body = vec![0; len - 4];
        read_full(r, &mut body, "incomplete message from client")?;
        return Ok(body);
    }
    let mut body = Vec::new();
    r.by_ref().take(len as u64 - 4).read_to_end(&mut body)?;
    if body.len() != len - 4 {
        return Err(comm("incomplete message from client"));
    }
    Ok(body)
}

/// Reads one frontend message after startup, with upstream's per-type
/// length limits (`SocketBackend`). `p` (password/SASL/GSS response) is
/// accepted with the auth-token limit; the caller rejects it outside auth.
pub fn read_frontend(r: &mut impl Read) -> Result<FrontendMessage, Error> {
    let tag = read_tag(r)?.ok_or(Error::Eof)?;
    let max = match tag {
        b'Q' | b'F' | b'B' | b'P' | b'd' => LARGE_MESSAGE_LIMIT,
        b'X' | b'C' | b'D' | b'E' | b'H' | b'S' | b'c' | b'f' => SMALL_MESSAGE_LIMIT,
        b'p' => MAX_AUTH_TOKEN_LENGTH,
        _ => return Err(Error::Report(invalid_frontend_type(tag))),
    };
    let body = read_body(r, max)?;
    FrontendMessage::decode(tag, &body).map_err(Error::Report)
}

pub(crate) fn invalid_frontend_type(tag: u8) -> PgError {
    err(
        Severity::Fatal,
        sqlstate::PROTOCOL_VIOLATION,
        "invalid frontend message type %d",
        errors::args![tag],
    )
}

/// Reads one backend message (client side).
// ponytail: one limit for every type; libpq is stricter for short types.
pub fn read_backend(r: &mut impl Read) -> Result<BackendMessage, Error> {
    let tag = read_tag(r)?.ok_or(Error::Eof)?;
    let body = read_body(r, LARGE_MESSAGE_LIMIT)?;
    BackendMessage::decode(tag, &body).map_err(Error::Report)
}

/// The first packet on a connection: no type byte, just a length word and
/// a code (`ProcessStartupPacket`).
#[derive(Clone, Debug, PartialEq)]
pub enum Startup {
    /// StartupMessage. `params` are only parsed for major version 3; call
    /// [`check_protocol_version`] before using them.
    Message {
        version: u32,
        params: Params,
    },
    SslRequest,
    GssEncRequest,
    /// 4-byte key before 3.2, up to [`MAX_CANCEL_KEY_LENGTH`] from 3.2.
    Cancel {
        pid: i32,
        key: Vec<u8>,
    },
}

impl Startup {
    /// Decodes a startup packet body (after the length word).
    pub fn decode(body: &[u8]) -> Result<Startup, Error> {
        let mut c = Cur(body);
        let code = c
            .u32()
            .map_err(|_| comm("invalid length of startup packet"))?;
        Ok(match code {
            CANCEL_REQUEST_CODE => {
                let pid = c
                    .i32()
                    .map_err(|_| comm("invalid length of cancel request packet"))?;
                let key = c.rest();
                if key.is_empty() || key.len() > MAX_CANCEL_KEY_LENGTH {
                    return Err(comm(
                        "invalid length of cancel key in cancel request packet",
                    ));
                }
                Startup::Cancel { pid, key }
            }
            NEGOTIATE_SSL_CODE => Startup::SslRequest,
            NEGOTIATE_GSS_CODE => Startup::GssEncRequest,
            version if version >> 16 != 3 => Startup::Message {
                version,
                params: vec![],
            },
            version => Startup::Message {
                version,
                params: startup_params(body)?,
            },
        })
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        with_len(out, |out| match self {
            Startup::Message { version, params } => {
                out.extend(version.to_be_bytes());
                for (k, v) in params {
                    put_cstr(out, k);
                    put_cstr(out, v);
                }
                out.push(0);
            }
            Startup::SslRequest => out.extend(NEGOTIATE_SSL_CODE.to_be_bytes()),
            Startup::GssEncRequest => out.extend(NEGOTIATE_GSS_CODE.to_be_bytes()),
            Startup::Cancel { pid, key } => {
                out.extend(CANCEL_REQUEST_CODE.to_be_bytes());
                out.extend(pid.to_be_bytes());
                out.extend_from_slice(key);
            }
        })
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let mut out = Vec::new();
        self.encode(&mut out);
        w.write_all(&out)
    }
}

/// Name/value pairs after the version, scanned exactly like upstream: a
/// missing value ends the scan, and the packet must end with one NUL.
fn startup_params(body: &[u8]) -> Result<Params, Error> {
    let len = body.len();
    // strlen with upstream's extra NUL past the end.
    let strlen = |o: usize| body[o..].iter().position(|&b| b == 0).unwrap_or(len - o);
    let mut params = Vec::new();
    let mut off = 4;
    while off < len {
        let n = strlen(off);
        if n == 0 {
            break;
        }
        let voff = off + n + 1;
        if voff >= len {
            break;
        }
        let v = strlen(voff);
        params.push((body[off..off + n].to_vec(), body[voff..voff + v].to_vec()));
        off = voff + v + 1;
    }
    if off + 1 != len {
        return Err(Error::Report(err(
            Severity::Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            "invalid startup packet layout: expected terminator as last byte",
            vec![],
        )));
    }
    Ok(params)
}

/// Reads the first packet of a connection. Call again after answering an
/// SSLRequest/GSSENCRequest.
pub fn read_startup(r: &mut impl Read) -> Result<Startup, Error> {
    let first = read_tag(r)?.ok_or(Error::Eof)?;
    let mut rest = [0; 3];
    read_full(r, &mut rest, "incomplete startup packet")?;
    let len = u32::from_be_bytes([first, rest[0], rest[1], rest[2]]) as usize;
    if !(8..=MAX_STARTUP_PACKET_LENGTH + 4).contains(&len) {
        return Err(comm("invalid length of startup packet"));
    }
    let mut body = vec![0; len - 4];
    read_full(r, &mut body, "incomplete startup packet")?;
    Startup::decode(&body)
}

/// The FATAL upstream sends when the major version isn't 3.
pub fn check_protocol_version(version: u32) -> Result<(), PgError> {
    let (major, minor) = (version >> 16, version & 0xffff);
    if major == PROTOCOL_LATEST >> 16 {
        return Ok(());
    }
    Err(err(
        Severity::Fatal,
        sqlstate::FEATURE_NOT_SUPPORTED,
        "unsupported frontend protocol %u.%u: server supports %u.0 to %u.%u",
        errors::args![
            major,
            minor,
            PROTOCOL_3_0 >> 16,
            PROTOCOL_LATEST >> 16,
            PROTOCOL_LATEST & 0xffff
        ],
    ))
}

/// An error in the pre-3.0 format, for clients that asked for protocol 2
/// or older (elog.c `send_message_to_frontend`): type byte, then
/// `"SEVERITY:  message\n"` NUL-terminated, no length word.
pub fn encode_error_v2(e: &PgError, out: &mut Vec<u8>) {
    encode_error_v2_in(e, out, None)
}

/// [`encode_error_v2`] translated in `cat`.
pub fn encode_error_v2_in(e: &PgError, out: &mut Vec<u8>, cat: Option<&errors::Catalog>) {
    out.push(if e.severity >= Severity::Error {
        b'E'
    } else {
        b'N'
    });
    let sev = e.severity.name();
    put_cstr(
        out,
        format!(
            "{}:  {}\n",
            cat.map_or(sev, |c| c.gettext(sev)),
            e.message.render_in(cat)
        )
        .as_bytes(),
    );
}
