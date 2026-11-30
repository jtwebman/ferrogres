//! Messages the client sends after the startup packet.

use crate::{
    Cur, Res, err, frame, invalid_frontend_type, put_count, put_cstr, put_value, violation,
};
use errors::{PgError, Severity, sqlstate};
use std::io::{self, Write};

/// Close/Describe target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Statement,
    Portal,
}

impl Target {
    fn byte(self) -> u8 {
        match self {
            Target::Statement => b'S',
            Target::Portal => b'P',
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FrontendMessage {
    Bind {
        portal: Vec<u8>,
        statement: Vec<u8>,
        param_formats: Vec<i16>,
        params: Vec<Option<Vec<u8>>>,
        result_formats: Vec<i16>,
    },
    Close(Target, Vec<u8>),
    CopyData(Vec<u8>),
    CopyDone,
    CopyFail(Vec<u8>),
    Describe(Target, Vec<u8>),
    Execute {
        portal: Vec<u8>,
        max_rows: i32,
    },
    Flush,
    FunctionCall {
        oid: u32,
        arg_formats: Vec<i16>,
        args: Vec<Option<Vec<u8>>>,
        result_format: i16,
    },
    /// `p`: PasswordMessage, SASLInitialResponse, SASLResponse or
    /// GSSResponse. Which one depends on the auth state, so the body stays
    /// raw: see [`password`], [`SaslInitialResponse`].
    AuthResponse(Vec<u8>),
    Parse {
        name: Vec<u8>,
        query: Vec<u8>,
        param_types: Vec<u32>,
    },
    Query(Vec<u8>),
    Sync,
    Terminate,
}

impl FrontendMessage {
    /// Decodes a message body. Field order and error texts follow
    /// `PostgresMain` / `exec_bind_message` / `HandleFunctionRequest`.
    pub fn decode(tag: u8, body: &[u8]) -> Res<FrontendMessage> {
        use FrontendMessage as M;
        let mut c = Cur(body);
        let m = match tag {
            b'B' => M::Bind {
                portal: c.cstr()?,
                statement: c.cstr()?,
                param_formats: c.list(Cur::i16)?,
                params: c.list(Cur::value)?,
                result_formats: c.list(Cur::i16)?,
            },
            b'C' | b'D' => {
                let kind = c.u8()?;
                let name = c.cstr()?;
                c.end()?;
                let target = match kind {
                    b'S' => Target::Statement,
                    b'P' => Target::Portal,
                    _ if tag == b'C' => {
                        return Err(bad_subtype("invalid CLOSE message subtype %d", kind));
                    }
                    _ => return Err(bad_subtype("invalid DESCRIBE message subtype %d", kind)),
                };
                return Ok(if tag == b'C' {
                    M::Close(target, name)
                } else {
                    M::Describe(target, name)
                });
            }
            b'd' => M::CopyData(c.rest()),
            // Upstream ignores any body on CopyDone and Terminate.
            b'c' => return Ok(M::CopyDone),
            b'X' => return Ok(M::Terminate),
            b'f' => M::CopyFail(c.cstr()?),
            b'E' => M::Execute {
                portal: c.cstr()?,
                max_rows: c.i32()?,
            },
            b'H' => M::Flush,
            b'F' => M::FunctionCall {
                oid: c.u32()?,
                arg_formats: c.list(Cur::i16)?,
                args: c.list(|c| {
                    let n = c.i32()?;
                    if n < -1 {
                        return Err(err(
                            Severity::Error,
                            sqlstate::PROTOCOL_VIOLATION,
                            "invalid argument size %d in function call message",
                            errors::args![n],
                        ));
                    }
                    Ok(if n == -1 {
                        None
                    } else {
                        Some(c.take(n as usize)?.to_vec())
                    })
                })?,
                result_format: c.i16()?,
            },
            b'p' => M::AuthResponse(c.rest()),
            b'P' => M::Parse {
                name: c.cstr()?,
                query: c.cstr()?,
                param_types: c.list(Cur::u32)?,
            },
            b'Q' => M::Query(c.cstr()?),
            b'S' => M::Sync,
            _ => return Err(invalid_frontend_type(tag)),
        };
        c.end()?;
        Ok(m)
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        use FrontendMessage as M;
        match self {
            M::Bind {
                portal,
                statement,
                param_formats,
                params,
                result_formats,
            } => frame(out, b'B', |o| {
                put_cstr(o, portal);
                put_cstr(o, statement);
                put_i16s(o, param_formats);
                put_count(o, params.len());
                for p in params {
                    put_value(o, p.as_deref());
                }
                put_i16s(o, result_formats);
            }),
            M::Close(t, name) | M::Describe(t, name) => frame(
                out,
                if matches!(self, M::Close(..)) {
                    b'C'
                } else {
                    b'D'
                },
                |o| {
                    o.push(t.byte());
                    put_cstr(o, name);
                },
            ),
            M::CopyData(d) => frame(out, b'd', |o| o.extend_from_slice(d)),
            M::CopyDone => frame(out, b'c', |_| {}),
            M::CopyFail(msg) => frame(out, b'f', |o| put_cstr(o, msg)),
            M::Execute { portal, max_rows } => frame(out, b'E', |o| {
                put_cstr(o, portal);
                o.extend(max_rows.to_be_bytes());
            }),
            M::Flush => frame(out, b'H', |_| {}),
            M::FunctionCall {
                oid,
                arg_formats,
                args,
                result_format,
            } => frame(out, b'F', |o| {
                o.extend(oid.to_be_bytes());
                put_i16s(o, arg_formats);
                put_count(o, args.len());
                for a in args {
                    put_value(o, a.as_deref());
                }
                o.extend(result_format.to_be_bytes());
            }),
            M::AuthResponse(d) => frame(out, b'p', |o| o.extend_from_slice(d)),
            M::Parse {
                name,
                query,
                param_types,
            } => frame(out, b'P', |o| {
                put_cstr(o, name);
                put_cstr(o, query);
                put_count(o, param_types.len());
                for t in param_types {
                    o.extend(t.to_be_bytes());
                }
            }),
            M::Query(q) => frame(out, b'Q', |o| put_cstr(o, q)),
            M::Sync => frame(out, b'S', |_| {}),
            M::Terminate => frame(out, b'X', |_| {}),
        }
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let mut out = Vec::new();
        self.encode(&mut out);
        w.write_all(&out)
    }

    /// A PasswordMessage (`p` with a NUL-terminated password).
    pub fn password(pw: &[u8]) -> FrontendMessage {
        let mut b = Vec::with_capacity(pw.len() + 1);
        put_cstr(&mut b, pw);
        FrontendMessage::AuthResponse(b)
    }
}

pub(crate) fn put_i16s(o: &mut Vec<u8>, v: &[i16]) {
    put_count(o, v.len());
    for x in v {
        o.extend(x.to_be_bytes());
    }
}

fn bad_subtype(msg: &'static str, kind: u8) -> PgError {
    err(
        Severity::Error,
        sqlstate::PROTOCOL_VIOLATION,
        msg,
        errors::args![kind],
    )
}

/// The password in a PasswordMessage body (auth.c `recv_password_packet`).
/// The empty-password check is left to the caller.
pub fn password(body: &[u8]) -> Res<Vec<u8>> {
    match body.split_last() {
        Some((0, pw)) if !pw.contains(&0) => Ok(pw.to_vec()),
        _ => Err(violation("invalid password packet size")),
    }
}

/// The first SASL message from the client (auth-sasl.c `CheckSASLAuth`).
#[derive(Clone, Debug, PartialEq)]
pub struct SaslInitialResponse {
    pub mechanism: Vec<u8>,
    /// `None` when the client sent no initial response (length -1).
    pub data: Option<Vec<u8>>,
}

impl SaslInitialResponse {
    pub fn decode(body: &[u8]) -> Res<SaslInitialResponse> {
        let mut c = Cur(body);
        let r = SaslInitialResponse {
            mechanism: c.cstr()?,
            data: c.value()?,
        };
        c.end()?;
        Ok(r)
    }

    pub fn to_message(&self) -> FrontendMessage {
        let mut b = Vec::new();
        put_cstr(&mut b, &self.mechanism);
        put_value(&mut b, self.data.as_deref());
        FrontendMessage::AuthResponse(b)
    }
}
