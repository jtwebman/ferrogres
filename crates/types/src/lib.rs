//! Built-in data types: the `Datum` value representation, per-type text and
//! binary I/O, and the basic operators.
//!
//! # `Datum`
//!
//! A `Datum` mirrors how Postgres itself splits types, by `pg_type.typbyval`:
//!
//! - [`Datum::ByVal`] holds a by-value type (bool, int2/4/8, oid, float4/8,
//!   "char", and later date, time, ...) as a `u64`. The bits are the value's
//!   on-disk little-endian bytes, **zero-extended**: `int2 -1` is `0xFFFF`,
//!   `float4` is its IEEE bits. So a heap tuple's `typlen` bytes become a
//!   datum with `u64::from_le_bytes` (padded with zeros) and go back with
//!   `to_le_bytes()[..typlen]`; no type knowledge needed. Use the typed
//!   constructors (`Datum::from_i32`) and accessors (`as_i32`) everywhere else.
//! - [`Datum::ByRef`] holds a by-reference type's bytes exactly as stored on
//!   disk, minus any varlena header: text/varchar/bpchar are the string bytes
//!   (bpchar keeps its blank padding), `name` is all 64 bytes, NUL-padded.
//!   Varlenas are always plain here; detoasting and decompression happen
//!   before a value becomes a `Datum` (see [`varlena`]). The bytes sit in an
//!   `Arc<[u8]>`, so copying a datum around the executor is a refcount bump.
//!
//! The enum is untyped like Postgres' `Datum`: the type OID lives in the tuple
//! descriptor, not in each value. That keeps `Datum` 24 bytes, lets storage
//! deform tuples by `typlen`/`typbyval` alone, and means new types need no
//! new variants. NULL is `Option<Datum>` at the call site.
//!
//! # Functions
//!
//! Each type has Rust-typed functions named after their upstream C function
//! (and `pg_proc.prosrc`): `int4in`, `int4out`, `int4recv`, `int4send`,
//! `int4pl`, ... Text input takes `&str` (the server encoding is UTF8), binary
//! receive takes a `&mut &[u8]` cursor and consumes what it reads.
//! [`type_io`] dispatches I/O by type OID; [`builtin`] maps a `prosrc` name to
//! a uniform `fn(&[Datum]) -> Result<Datum>` for strict, non-I/O functions.
//!
//! Text comparisons use the C collation (byte order) for now.

use std::sync::Arc;

pub use errors::{PgError, Result};
use errors::{error, sqlstate};

pub mod array;
mod boolean;
mod builtins;
mod bytea;
pub mod datetime;
mod dbsize;
pub mod digest;
mod float;
mod floatmath;
pub mod formatting;
pub mod geo;
pub mod hashfn;
mod int;
mod like;
mod numeric;
pub mod regexp;
mod strfuncs;
mod text;
pub mod varlena;

pub use boolean::*;
pub use builtins::{Builtin, BuiltinCx, BuiltinFull, builtin, builtin_cx, builtin_full};
pub use bytea::*;
pub use datetime::DateTimeConfig;
pub use dbsize::*;
pub use float::*;
pub use floatmath::*;
pub use int::*;
pub use like::*;
pub use numeric::*;
pub use strfuncs::*;
pub use text::*;

pub type Oid = u32;

/// Built-in type OIDs (`pg_type.oid`, from upstream `pg_type.dat`).
pub mod typoid {
    use super::Oid;
    pub const BOOL: Oid = 16;
    pub const BYTEA: Oid = 17;
    pub const CHAR: Oid = 18;
    pub const NAME: Oid = 19;
    pub const INT8: Oid = 20;
    pub const INT2: Oid = 21;
    pub const INT4: Oid = 23;
    pub const TEXT: Oid = 25;
    pub const OID: Oid = 26;
    pub const FLOAT4: Oid = 700;
    pub const FLOAT8: Oid = 701;
    pub const POINT: Oid = 600;
    pub const LSEG: Oid = 601;
    pub const PATH: Oid = 602;
    pub const BOX: Oid = 603;
    pub const POLYGON: Oid = 604;
    pub const LINE: Oid = 628;
    pub const CIRCLE: Oid = 718;
    pub const BPCHAR: Oid = 1042;
    pub const VARCHAR: Oid = 1043;
    pub const DATE: Oid = 1082;
    pub const TIME: Oid = 1083;
    pub const TIMESTAMP: Oid = 1114;
    pub const TIMESTAMPTZ: Oid = 1184;
    pub const INTERVAL: Oid = 1186;
    pub const TIMETZ: Oid = 1266;
    pub const NUMERIC: Oid = 1700;
}

/// A value; see the crate docs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Datum {
    ByVal(u64),
    ByRef(Arc<[u8]>),
}

impl Datum {
    pub fn from_bool(v: bool) -> Datum {
        Datum::ByVal(v as u64)
    }
    pub fn from_char(v: u8) -> Datum {
        Datum::ByVal(v as u64)
    }
    pub fn from_i16(v: i16) -> Datum {
        Datum::ByVal(v as u16 as u64)
    }
    pub fn from_i32(v: i32) -> Datum {
        Datum::ByVal(v as u32 as u64)
    }
    pub fn from_i64(v: i64) -> Datum {
        Datum::ByVal(v as u64)
    }
    pub fn from_oid(v: Oid) -> Datum {
        Datum::ByVal(v as u64)
    }
    pub fn from_f32(v: f32) -> Datum {
        Datum::ByVal(v.to_bits() as u64)
    }
    pub fn from_f64(v: f64) -> Datum {
        Datum::ByVal(v.to_bits())
    }
    pub fn from_bytes(v: impl Into<Arc<[u8]>>) -> Datum {
        Datum::ByRef(v.into())
    }

    /// The raw by-value word. Panics on a by-reference datum (a caller bug,
    /// like `DatumGetInt32` on a pointer in C).
    pub fn word(&self) -> u64 {
        match self {
            Datum::ByVal(v) => *v,
            Datum::ByRef(_) => panic!("by-reference Datum used as by-value"),
        }
    }
    pub fn as_bool(&self) -> bool {
        self.word() as u8 != 0
    }
    pub fn as_char(&self) -> u8 {
        self.word() as u8
    }
    pub fn as_i16(&self) -> i16 {
        self.word() as i16
    }
    pub fn as_i32(&self) -> i32 {
        self.word() as i32
    }
    pub fn as_i64(&self) -> i64 {
        self.word() as i64
    }
    pub fn as_oid(&self) -> Oid {
        self.word() as u32
    }
    pub fn as_f32(&self) -> f32 {
        f32::from_bits(self.word() as u32)
    }
    pub fn as_f64(&self) -> f64 {
        f64::from_bits(self.word())
    }
    /// The bytes of a by-reference datum. Panics on a by-value datum.
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Datum::ByRef(b) => b,
            Datum::ByVal(_) => panic!("by-value Datum used as by-reference"),
        }
    }
}

/// Session settings that change output text.
#[derive(Clone, Copy, Debug)]
pub struct OutputConfig {
    /// The `extra_float_digits` GUC (-15..=3, default 1).
    pub extra_float_digits: i32,
    /// The `bytea_output` GUC.
    pub bytea_output: ByteaOutput,
}

impl Default for OutputConfig {
    fn default() -> Self {
        OutputConfig {
            extra_float_digits: 1,
            bytea_output: ByteaOutput::Hex,
        }
    }
}

/// A date/time type's input function with session settings.
pub type InputCx = fn(&str, i32, &DateTimeConfig) -> Result<Datum>;

/// A type's I/O functions (`typinput`, `typoutput`, `typreceive`, `typsend`).
/// `typmod` is the column's `atttypmod` (-1 if none).
#[derive(Clone, Copy)]
pub struct TypeIo {
    pub input: fn(&str, i32) -> Result<Datum>,
    pub output: fn(&Datum, &OutputConfig) -> String,
    pub recv: fn(&mut &[u8], i32) -> Result<Datum>,
    pub send: fn(&Datum) -> Vec<u8>,
    /// Date/time types: input/output that read DateStyle, TimeZone etc.
    /// (`input`/`output` then use `DateTimeConfig::default()`). Call
    /// through [`TypeIo::input_with`] / [`TypeIo::output_with`].
    pub input_cx: Option<InputCx>,
    pub output_cx: Option<fn(&Datum, &DateTimeConfig) -> String>,
}

impl TypeIo {
    /// `typinput` with the session's date/time settings.
    pub fn input_with(&self, s: &str, typmod: i32, dt: &DateTimeConfig) -> Result<Datum> {
        match self.input_cx {
            Some(f) => f(s, typmod, dt),
            None => (self.input)(s, typmod),
        }
    }
    /// `typoutput` with the session's settings.
    pub fn output_with(&self, d: &Datum, cfg: &OutputConfig, dt: &DateTimeConfig) -> String {
        match self.output_cx {
            Some(f) => f(d, dt),
            None => (self.output)(d, cfg),
        }
    }
}

/// I/O functions for a built-in type, or `None` if we don't have it yet.
pub fn type_io(typ: Oid) -> Option<TypeIo> {
    use typoid::*;
    macro_rules! io {
        ($in:expr, $out:expr, $recv:expr, $send:expr) => {
            TypeIo {
                input: $in,
                output: $out,
                recv: $recv,
                send: $send,
                input_cx: None,
                output_cx: None,
            }
        };
    }
    // Date/time types: session-aware I/O, plain I/O with the defaults.
    macro_rules! dt_io {
        ($in:path, $out:path, $recv:expr, $send:expr) => {
            TypeIo {
                input: |s, m| $in(s, m, &DateTimeConfig::default()),
                output: |d, _| $out(d, &DateTimeConfig::default()),
                recv: $recv,
                send: $send,
                input_cx: Some($in),
                output_cx: Some($out),
            }
        };
    }
    macro_rules! byval {
        ($in:ident, $out:ident, $recv:ident, $send:ident, $from:ident, $as:ident) => {
            io!(
                |s, _| $in(s).map(Datum::$from),
                |d, _| $out(d.$as()),
                |b, _| $recv(b).map(Datum::$from),
                |d| $send(d.$as())
            )
        };
    }
    let text_out = |d: &Datum, _: &OutputConfig| textout(d.as_bytes());
    let text_send = |d: &Datum| textsend(d.as_bytes());
    Some(match typ {
        BOOL => byval!(boolin, boolout, boolrecv, boolsend, from_bool, as_bool),
        CHAR => byval!(charin, charout, charrecv, charsend, from_char, as_char),
        INT2 => byval!(int2in, int2out, int2recv, int2send, from_i16, as_i16),
        INT4 => byval!(int4in, int4out, int4recv, int4send, from_i32, as_i32),
        INT8 => byval!(int8in, int8out, int8recv, int8send, from_i64, as_i64),
        OID => byval!(oidin, oidout, oidrecv, oidsend, from_oid, as_oid),
        FLOAT4 => io!(
            |s, _| float4in(s).map(Datum::from_f32),
            |d, c| float4out(d.as_f32(), c.extra_float_digits),
            |b, _| float4recv(b).map(Datum::from_f32),
            |d| float4send(d.as_f32())
        ),
        FLOAT8 => io!(
            |s, _| float8in(s).map(Datum::from_f64),
            |d, c| float8out(d.as_f64(), c.extra_float_digits),
            |b, _| float8recv(b).map(Datum::from_f64),
            |d| float8send(d.as_f64())
        ),
        TEXT => io!(
            |s, _| Ok(Datum::from_bytes(textin(s))),
            text_out,
            |b, _| textrecv(b).map(Datum::from_bytes),
            text_send
        ),
        VARCHAR => io!(
            |s, m| varcharin(s, m).map(Datum::from_bytes),
            text_out,
            |b, m| varcharrecv(b, m).map(Datum::from_bytes),
            text_send
        ),
        BPCHAR => io!(
            |s, m| bpcharin(s, m).map(Datum::from_bytes),
            text_out,
            |b, m| bpcharrecv(b, m).map(Datum::from_bytes),
            text_send
        ),
        NAME => io!(
            |s, _| Ok(Datum::from_bytes(namein(s))),
            |d, _| nameout(d.as_bytes()),
            |b, _| namerecv(b).map(Datum::from_bytes),
            |d| namesend(d.as_bytes())
        ),
        BYTEA => io!(
            |s, _| byteain(s).map(Datum::from_bytes),
            |d, c| byteaout(d.as_bytes(), c.bytea_output),
            |b, _| bytearecv(b).map(Datum::from_bytes),
            |d| byteasend(d.as_bytes())
        ),
        NUMERIC => io!(
            |s, m| numeric_in(s, m).map(Datum::from_bytes),
            |d, _| numeric_out(d.as_bytes()),
            |b, m| numeric_recv(b, m).map(Datum::from_bytes),
            |d| numeric_send(d.as_bytes())
        ),
        DATE => dt_io!(
            datetime::date::io::date_input,
            datetime::date::io::date_output,
            |b, _| datetime::date::date_recv(b).map(Datum::from_i32),
            |d| datetime::date::date_send(d.as_i32())
        ),
        TIME => dt_io!(
            datetime::date::io::time_input,
            datetime::date::io::time_output,
            |b, m| datetime::date::time_recv(b, m).map(Datum::from_i64),
            |d| datetime::date::time_send(d.as_i64())
        ),
        TIMETZ => dt_io!(
            datetime::date::io::timetz_input,
            datetime::date::io::timetz_output,
            |b, m| datetime::date::timetz_recv(b, m).map(|t| t.datum()),
            |d| datetime::date::timetz_send(datetime::TimeTz::from_bytes(d.as_bytes()))
        ),
        TIMESTAMP | TIMESTAMPTZ | INTERVAL => return datetime_io(typ),
        POINT | LSEG | PATH | BOX | POLYGON | LINE | CIRCLE => return geo_io(typ),
        _ => return None,
    })
}

/// timestamp, timestamptz, interval I/O (datetime/timestamp.rs).
fn datetime_io(typ: Oid) -> Option<TypeIo> {
    use datetime::timestamp::*;
    use typoid::*;
    // ponytail: output of a corrupt (out-of-range) value renders the error
    // text instead of raising it; TypeIo output can't fail.
    fn shown(r: Result<String>) -> String {
        r.unwrap_or_else(|e| e.message.render())
    }
    let ts_recv = |b: &mut &[u8], m| timestamp_recv(b, m).map(Datum::from_i64);
    let ts_send = |d: &Datum| timestamp_send(d.as_i64());
    Some(match typ {
        TIMESTAMP => TypeIo {
            input: |s, m| timestamp_in(s, m, &DateTimeConfig::default()).map(Datum::from_i64),
            output: |d, _| shown(timestamp_out(d.as_i64(), &DateTimeConfig::default())),
            recv: ts_recv,
            send: ts_send,
            input_cx: Some(|s, m, c| timestamp_in(s, m, c).map(Datum::from_i64)),
            output_cx: Some(|d, c| shown(timestamp_out(d.as_i64(), c))),
        },
        TIMESTAMPTZ => TypeIo {
            input: |s, m| timestamptz_in(s, m, &DateTimeConfig::default()).map(Datum::from_i64),
            output: |d, _| shown(timestamptz_out(d.as_i64(), &DateTimeConfig::default())),
            recv: ts_recv,
            send: ts_send,
            input_cx: Some(|s, m, c| timestamptz_in(s, m, c).map(Datum::from_i64)),
            output_cx: Some(|d, c| shown(timestamptz_out(d.as_i64(), c))),
        },
        INTERVAL => TypeIo {
            input: |s, m| interval_in(s, m, &DateTimeConfig::default()).map(|i| i.datum()),
            output: |d, _| {
                interval_out(
                    &datetime::Interval::from_bytes(d.as_bytes()),
                    &DateTimeConfig::default(),
                )
            },
            recv: |b, m| interval_recv(b, m).map(|i| i.datum()),
            send: |d| interval_send(&datetime::Interval::from_bytes(d.as_bytes())),
            input_cx: Some(|s, m, c| interval_in(s, m, c).map(|i| i.datum())),
            output_cx: Some(|d, c| interval_out(&datetime::Interval::from_bytes(d.as_bytes()), c)),
        },
        _ => return None,
    })
}

/// Geometric types' I/O (geo.rs).
fn geo_io(typ: Oid) -> Option<TypeIo> {
    use geo::*;
    use typoid::*;
    macro_rules! g {
        ($t:ident, $in:ident, $out:ident, $recv:ident, $send:ident) => {
            TypeIo {
                input: |s, _| $in(s).map(|v| v.datum()),
                output: |d, c| $out(&$t::from_bytes(d.as_bytes()), c.extra_float_digits),
                recv: |b, _| $recv(b).map(|v| v.datum()),
                send: |d| $send(&$t::from_bytes(d.as_bytes())),
                input_cx: None,
                output_cx: None,
            }
        };
    }
    Some(match typ {
        POINT => g!(Point, point_in, point_out, point_recv, point_send),
        LSEG => g!(Lseg, lseg_in, lseg_out, lseg_recv, lseg_send),
        PATH => g!(Path, path_in, path_out, path_recv, path_send),
        BOX => g!(GeoBox, box_in, box_out, box_recv, box_send),
        POLYGON => g!(Polygon, poly_in, poly_out, poly_recv, poly_send),
        LINE => g!(Line, line_in, line_out, line_recv, line_send),
        CIRCLE => g!(Circle, circle_in, circle_out, circle_recv, circle_send),
        _ => return None,
    })
}

/// C `isspace()` in the C locale (Rust's `is_ascii_whitespace` misses `\v`).
pub(crate) fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

// Binary receive helpers; match src/backend/libpq/pqformat.c.

pub(crate) fn getbytes<'a>(buf: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    if buf.len() < n {
        return Err(error!(
            sqlstate::PROTOCOL_VIOLATION,
            "insufficient data left in message"
        ));
    }
    let (head, rest) = buf.split_at(n);
    *buf = rest;
    Ok(head)
}

pub(crate) fn getarray<const N: usize>(buf: &mut &[u8]) -> Result<[u8; N]> {
    Ok(getbytes(buf, N)?.try_into().unwrap())
}

/// `pq_getmsgbyte`.
pub(crate) fn getbyte(buf: &mut &[u8]) -> Result<u8> {
    let Some((&b, rest)) = buf.split_first() else {
        return Err(error!(
            sqlstate::PROTOCOL_VIOLATION,
            "no data left in message"
        ));
    };
    *buf = rest;
    Ok(b)
}

/// `pq_getmsgtext` of the rest of the buffer: takes it all and checks that it
/// is valid in the server encoding (UTF8), like `pg_verify_mbstr`.
pub(crate) fn getmsgtext<'a>(buf: &mut &'a [u8]) -> Result<&'a str> {
    let b = std::mem::take(buf);
    let bad = match std::str::from_utf8(b) {
        Ok(s) => match b.iter().position(|&c| c == 0) {
            None => return Ok(s),
            Some(p) => p,
        },
        Err(e) => {
            let ok = e.valid_up_to();
            b[..ok].iter().position(|&c| c == 0).unwrap_or(ok)
        }
    };
    // matches src/backend/utils/mb/mbutils.c report_invalid_encoding
    let c = b[bad];
    let mblen = match c {
        _ if c & 0x80 == 0 => 1,
        _ if c & 0xe0 == 0xc0 => 2,
        _ if c & 0xf0 == 0xe0 => 3,
        _ if c & 0xf8 == 0xf0 => 4,
        _ => 1,
    };
    let n = mblen.min(b.len() - bad).min(8);
    let hex: Vec<String> = b[bad..bad + n]
        .iter()
        .map(|c| format!("0x{c:02x}"))
        .collect();
    Err(error!(
        sqlstate::CHARACTER_NOT_IN_REPERTOIRE,
        "invalid byte sequence for encoding \"%s\": %s",
        "UTF8",
        hex.join(" ")
    ))
}
