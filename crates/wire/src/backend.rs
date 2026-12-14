//! Messages the server sends.

use crate::frontend::put_i16s;
use crate::{Cur, MAX_CANCEL_KEY_LENGTH, Res, frame, put_count, put_cstr, put_value, violation};
use errors::{PgError, Severity};
use std::io::{self, Write};

/// AuthenticationXxx (`R`), by its Int32 code (protocol.h `AUTH_REQ_*`).
#[derive(Clone, Debug, PartialEq)]
pub enum Authentication {
    Ok,
    KerberosV5,
    CleartextPassword,
    Md5Password {
        salt: [u8; 4],
    },
    Gss,
    GssContinue(Vec<u8>),
    Sspi,
    /// Mechanism names, in the server's order of preference.
    Sasl(Vec<Vec<u8>>),
    SaslContinue(Vec<u8>),
    SaslFinal(Vec<u8>),
}

/// ReadyForQuery status byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionStatus {
    /// `I`: not in a transaction block.
    Idle,
    /// `T`: in a transaction block.
    InBlock,
    /// `E`: in a failed transaction block.
    Failed,
}

/// One column of a RowDescription.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldDescription {
    pub name: Vec<u8>,
    pub table_oid: u32,
    pub column: i16,
    pub type_oid: u32,
    pub type_size: i16,
    pub type_modifier: i32,
    pub format: i16,
}

/// Body of CopyInResponse / CopyOutResponse / CopyBothResponse.
#[derive(Clone, Debug, PartialEq)]
pub struct CopyResponse {
    /// 0 text, 1 binary.
    pub format: i8,
    pub column_formats: Vec<i16>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BackendMessage {
    Authentication(Authentication),
    /// Key is 4 bytes in 3.0, up to [`MAX_CANCEL_KEY_LENGTH`] in 3.2.
    BackendKeyData {
        pid: i32,
        key: Vec<u8>,
    },
    BindComplete,
    CloseComplete,
    /// The command tag, e.g. `SELECT 1`.
    CommandComplete(Vec<u8>),
    CopyData(Vec<u8>),
    CopyDone,
    CopyInResponse(CopyResponse),
    CopyOutResponse(CopyResponse),
    CopyBothResponse(CopyResponse),
    DataRow(Vec<Option<Vec<u8>>>),
    EmptyQueryResponse,
    /// (field code, value) pairs; see [`error_fields`].
    ErrorResponse(Vec<(u8, Vec<u8>)>),
    FunctionCallResponse(Option<Vec<u8>>),
    NegotiateProtocolVersion {
        newest_minor: u32,
        unrecognized: Vec<Vec<u8>>,
    },
    NoData,
    NoticeResponse(Vec<(u8, Vec<u8>)>),
    NotificationResponse {
        pid: i32,
        channel: Vec<u8>,
        payload: Vec<u8>,
    },
    ParameterDescription(Vec<u32>),
    ParameterStatus {
        name: Vec<u8>,
        value: Vec<u8>,
    },
    ParseComplete,
    PortalSuspended,
    ReadyForQuery(TransactionStatus),
    RowDescription(Vec<FieldDescription>),
}

impl BackendMessage {
    /// ErrorResponse for severity ERROR and up, NoticeResponse below.
    pub fn from_error(e: &PgError) -> BackendMessage {
        Self::from_error_in(e, None)
    }
    /// [`BackendMessage::from_error`] translated in `cat`.
    pub fn from_error_in(e: &PgError, cat: Option<&errors::Catalog>) -> BackendMessage {
        if e.severity >= Severity::Error {
            BackendMessage::ErrorResponse(error_fields_in(e, cat))
        } else {
            BackendMessage::NoticeResponse(error_fields_in(e, cat))
        }
    }

    pub fn decode(tag: u8, body: &[u8]) -> Res<BackendMessage> {
        use BackendMessage as M;
        let mut c = Cur(body);
        let m = match tag {
            b'R' => M::Authentication(match c.i32()? {
                0 => Authentication::Ok,
                2 => Authentication::KerberosV5,
                3 => Authentication::CleartextPassword,
                5 => Authentication::Md5Password { salt: c.arr()? },
                7 => Authentication::Gss,
                8 => Authentication::GssContinue(c.rest()),
                9 => Authentication::Sspi,
                10 => {
                    let mut mechs = Vec::new();
                    loop {
                        let m = c.cstr()?;
                        if m.is_empty() {
                            break;
                        }
                        mechs.push(m);
                    }
                    Authentication::Sasl(mechs)
                }
                11 => Authentication::SaslContinue(c.rest()),
                12 => Authentication::SaslFinal(c.rest()),
                _ => return Err(bad()),
            }),
            b'K' => {
                let pid = c.i32()?;
                let key = c.rest();
                if !(4..=MAX_CANCEL_KEY_LENGTH).contains(&key.len()) {
                    return Err(bad());
                }
                M::BackendKeyData { pid, key }
            }
            b'2' => M::BindComplete,
            b'3' => M::CloseComplete,
            b'C' => M::CommandComplete(c.cstr()?),
            b'd' => M::CopyData(c.rest()),
            b'c' => M::CopyDone,
            b'G' => M::CopyInResponse(copy_response(&mut c)?),
            b'H' => M::CopyOutResponse(copy_response(&mut c)?),
            b'W' => M::CopyBothResponse(copy_response(&mut c)?),
            b'D' => M::DataRow(c.list(Cur::value)?),
            b'I' => M::EmptyQueryResponse,
            b'E' => M::ErrorResponse(fields(&mut c)?),
            b'N' => M::NoticeResponse(fields(&mut c)?),
            b'V' => M::FunctionCallResponse(c.value()?),
            b'v' => {
                let newest_minor = c.u32()?;
                let n = c.u32()?;
                // Each name needs at least its NUL, so a bogus count fails fast.
                let unrecognized = (0..n).map(|_| c.cstr()).collect::<Res<_>>()?;
                M::NegotiateProtocolVersion {
                    newest_minor,
                    unrecognized,
                }
            }
            b'n' => M::NoData,
            b'A' => M::NotificationResponse {
                pid: c.i32()?,
                channel: c.cstr()?,
                payload: c.cstr()?,
            },
            b't' => M::ParameterDescription(c.list(Cur::u32)?),
            b'S' => M::ParameterStatus {
                name: c.cstr()?,
                value: c.cstr()?,
            },
            b'1' => M::ParseComplete,
            b's' => M::PortalSuspended,
            b'Z' => M::ReadyForQuery(match c.u8()? {
                b'I' => TransactionStatus::Idle,
                b'T' => TransactionStatus::InBlock,
                b'E' => TransactionStatus::Failed,
                _ => return Err(bad()),
            }),
            b'T' => M::RowDescription(c.list(|c| {
                Ok(FieldDescription {
                    name: c.cstr()?,
                    table_oid: c.u32()?,
                    column: c.i16()?,
                    type_oid: c.u32()?,
                    type_size: c.i16()?,
                    type_modifier: c.i32()?,
                    format: c.i16()?,
                })
            })?),
            _ => return Err(bad()),
        };
        c.end()?;
        Ok(m)
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        use BackendMessage as M;
        match self {
            M::Authentication(a) => frame(out, b'R', |o| {
                let (code, rest): (i32, &[u8]) = match a {
                    Authentication::Ok => (0, &[]),
                    Authentication::KerberosV5 => (2, &[]),
                    Authentication::CleartextPassword => (3, &[]),
                    Authentication::Md5Password { salt } => (5, salt),
                    Authentication::Gss => (7, &[]),
                    Authentication::GssContinue(d) => (8, d),
                    Authentication::Sspi => (9, &[]),
                    Authentication::Sasl(_) => (10, &[]),
                    Authentication::SaslContinue(d) => (11, d),
                    Authentication::SaslFinal(d) => (12, d),
                };
                o.extend(code.to_be_bytes());
                o.extend_from_slice(rest);
                if let Authentication::Sasl(mechs) = a {
                    for m in mechs {
                        put_cstr(o, m);
                    }
                    o.push(0);
                }
            }),
            M::BackendKeyData { pid, key } => frame(out, b'K', |o| {
                o.extend(pid.to_be_bytes());
                o.extend_from_slice(key);
            }),
            M::BindComplete => frame(out, b'2', |_| {}),
            M::CloseComplete => frame(out, b'3', |_| {}),
            M::CommandComplete(tag) => frame(out, b'C', |o| put_cstr(o, tag)),
            M::CopyData(d) => frame(out, b'd', |o| o.extend_from_slice(d)),
            M::CopyDone => frame(out, b'c', |_| {}),
            M::CopyInResponse(r) => put_copy_response(out, b'G', r),
            M::CopyOutResponse(r) => put_copy_response(out, b'H', r),
            M::CopyBothResponse(r) => put_copy_response(out, b'W', r),
            M::DataRow(cols) => frame(out, b'D', |o| {
                put_count(o, cols.len());
                for v in cols {
                    put_value(o, v.as_deref());
                }
            }),
            M::EmptyQueryResponse => frame(out, b'I', |_| {}),
            M::ErrorResponse(f) => put_fields(out, b'E', f),
            M::NoticeResponse(f) => put_fields(out, b'N', f),
            M::FunctionCallResponse(v) => frame(out, b'V', |o| put_value(o, v.as_deref())),
            M::NegotiateProtocolVersion {
                newest_minor,
                unrecognized,
            } => frame(out, b'v', |o| {
                o.extend(newest_minor.to_be_bytes());
                o.extend((unrecognized.len() as u32).to_be_bytes());
                for n in unrecognized {
                    put_cstr(o, n);
                }
            }),
            M::NoData => frame(out, b'n', |_| {}),
            M::NotificationResponse {
                pid,
                channel,
                payload,
            } => frame(out, b'A', |o| {
                o.extend(pid.to_be_bytes());
                put_cstr(o, channel);
                put_cstr(o, payload);
            }),
            M::ParameterDescription(types) => frame(out, b't', |o| {
                put_count(o, types.len());
                for t in types {
                    o.extend(t.to_be_bytes());
                }
            }),
            M::ParameterStatus { name, value } => frame(out, b'S', |o| {
                put_cstr(o, name);
                put_cstr(o, value);
            }),
            M::ParseComplete => frame(out, b'1', |_| {}),
            M::PortalSuspended => frame(out, b's', |_| {}),
            M::ReadyForQuery(s) => frame(out, b'Z', |o| {
                o.push(match s {
                    TransactionStatus::Idle => b'I',
                    TransactionStatus::InBlock => b'T',
                    TransactionStatus::Failed => b'E',
                })
            }),
            M::RowDescription(fields) => frame(out, b'T', |o| {
                put_count(o, fields.len());
                for f in fields {
                    put_cstr(o, &f.name);
                    o.extend(f.table_oid.to_be_bytes());
                    o.extend(f.column.to_be_bytes());
                    o.extend(f.type_oid.to_be_bytes());
                    o.extend(f.type_size.to_be_bytes());
                    o.extend(f.type_modifier.to_be_bytes());
                    o.extend(f.format.to_be_bytes());
                }
            }),
        }
    }

    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let mut out = Vec::new();
        self.encode(&mut out);
        w.write_all(&out)
    }
}

fn bad() -> PgError {
    violation("invalid message format")
}

fn copy_response(c: &mut Cur) -> Res<CopyResponse> {
    Ok(CopyResponse {
        format: c.u8()? as i8,
        column_formats: c.list(Cur::i16)?,
    })
}

fn put_copy_response(out: &mut Vec<u8>, tag: u8, r: &CopyResponse) {
    frame(out, tag, |o| {
        o.push(r.format as u8);
        put_i16s(o, &r.column_formats);
    })
}

fn fields(c: &mut Cur) -> Res<Vec<(u8, Vec<u8>)>> {
    let mut f = Vec::new();
    loop {
        match c.u8()? {
            0 => return Ok(f),
            code => f.push((code, c.cstr()?)),
        }
    }
}

fn put_fields(out: &mut Vec<u8>, tag: u8, fields: &[(u8, Vec<u8>)]) {
    frame(out, tag, |o| {
        for (code, v) in fields {
            if *code != 0 {
                o.push(*code);
                put_cstr(o, v);
            }
        }
        o.push(0);
    })
}

/// ErrorResponse/NoticeResponse fields for `e`, in the order elog.c
/// `send_message_to_frontend` sends them. Text is English for now.
// ponytail: no function name (R) yet.
pub fn error_fields(e: &PgError) -> Vec<(u8, Vec<u8>)> {
    error_fields_in(e, None)
}

/// [`error_fields`] with text translated in `cat` (`S`, `M`, `D`, `H`, `W`).
/// Adds the stable message ID as field `I` (see DEVIATIONS.md).
pub fn error_fields_in(e: &PgError, cat: Option<&errors::Catalog>) -> Vec<(u8, Vec<u8>)> {
    let sev = e.severity.name();
    let mut f = vec![
        (b'S', cat.map_or(sev, |c| c.gettext(sev)).into()), // localized severity
        (b'V', sev.into()),
        (b'C', e.code.as_str().into()),
        (b'M', e.message.render_in(cat).into()),
    ];
    let msgs = [(b'D', &e.detail), (b'H', &e.hint), (b'W', &e.context)];
    f.extend(
        msgs.into_iter()
            .filter_map(|(k, m)| Some((k, m.as_ref()?.render_in(cat).into()))),
    );
    let names = [
        (b's', &e.schema),
        (b't', &e.table),
        (b'c', &e.column),
        (b'd', &e.datatype),
        (b'n', &e.constraint),
    ];
    f.extend(
        names
            .into_iter()
            .filter_map(|(k, v)| Some((k, v.as_ref()?.as_str().into()))),
    );
    if let Some(p) = e.position.filter(|&p| p > 0) {
        f.push((b'P', p.to_string().into()));
    }
    if let Some(p) = e.internal_position.filter(|&p| p > 0) {
        f.push((b'p', p.to_string().into()));
    }
    if let Some(q) = &e.internal_query {
        f.push((b'q', q.as_str().into()));
    }
    if let Some((file, line)) = e.location {
        f.push((b'F', file.into()));
        f.push((b'L', line.to_string().into()));
    }
    f.push((b'I', errors::message_id(e.message.id).into()));
    f
}
