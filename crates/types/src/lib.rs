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
//! - [`Datum::Toasted`] is a `ByRef` read from a tuple where it was stored
//!   compressed or out of line: the same plain bytes plus how it was stored
//!   ([`Toasted`]), which only `pg_column_compression`, `pg_column_size` and
//!   `pg_column_toast_chunk_id` look at. It compares and hashes as its bytes.
//! - [`Datum::Inline`] is a short `ByRef` held in the datum itself, no
//!   allocation (see [`Inline`]). It too compares and hashes as its bytes;
//!   [`Datum::as_bytes`] reads all three alike.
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
pub mod brin;
mod builtins;
mod bytea;
pub mod cash;
pub mod datetime;
mod dbsize;
pub mod digest;
mod float;
mod floatmath;
pub mod formatting;
pub mod geo;
pub mod gin;
pub mod gist;
pub mod hashfn;
mod int;
pub mod json;
pub mod jsonb;
pub mod jsonpath;
mod libm;
mod like;
pub mod locale;
#[cfg(unix)]
mod locale_sys;
pub mod lz4;
pub mod mac;
pub mod mb;
#[rustfmt::skip]
mod mb_tables;
#[rustfmt::skip]
mod mb_ibmkanji;
pub mod case_mode;
mod mb_jp;
pub mod multirange;
pub mod network;
mod numeric;
mod parseident;
pub mod pg_lsn;
pub mod pglz;
pub mod pgmcv;
pub mod pgstats;
pub mod range;
pub mod regexp;
pub mod spgist;
pub mod spgist_box;
pub mod spgist_inet;
pub mod spgist_range;
pub mod spgist_text;
mod strfuncs;
mod text;
pub mod tid;
pub mod tsearch;
#[cfg(feature = "xml")]
pub mod xmltype;
#[rustfmt::skip]
mod libc_ctype_tables;
#[rustfmt::skip]
mod libc_sb_tables;
pub use case_mode::CaseMode;
pub mod libc_collate;
#[rustfmt::skip]
mod libc_collate_tables;
pub mod unicode_case;
#[rustfmt::skip]
mod unicode_case_tables;
mod unicode_norm;
#[rustfmt::skip]
mod unicode_tables;
pub mod uuid;
pub mod varbit;
pub mod varlena;
pub mod xid;

pub use boolean::*;
pub use builtins::{
    Builtin, BuiltinCx, BuiltinFull, builtin, builtin_cx, builtin_full, builtin_sql_ascii,
    encoded_array, encoded_builtin, encoded_gin, encoded_hash, icu_builtin, libc_builtin,
    regexp_call,
};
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
pub use unicode_norm::*;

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
    pub const TID: Oid = 27;
    pub const XID: Oid = 28;
    pub const CID: Oid = 29;
    pub const XID8: Oid = 5069;
    pub const MONEY: Oid = 790;
    pub const MACADDR: Oid = 829;
    pub const INET: Oid = 869;
    pub const CIDR: Oid = 650;
    pub const MACADDR8: Oid = 774;
    pub const BIT: Oid = 1560;
    pub const VARBIT: Oid = 1562;
    pub const UUID: Oid = 2950;
    pub const PG_LSN: Oid = 3220;
    pub const PG_NDISTINCT: Oid = 3361;
    pub const PG_DEPENDENCIES: Oid = 3402;
    pub const PG_MCV_LIST: Oid = 5017;
    pub const PG_BRIN_BLOOM_SUMMARY: Oid = 4600;
    pub const PG_BRIN_MINMAX_MULTI_SUMMARY: Oid = 4601;
    pub const TXID_SNAPSHOT: Oid = 2970;
    pub const PG_SNAPSHOT: Oid = 5038;
    pub const OID8: Oid = 6437;
    pub const JSON: Oid = 114;
    pub const XML: Oid = 142;
    pub const JSONB: Oid = 3802;
    pub const JSONPATH: Oid = 4072;
    pub const TSVECTOR: Oid = 3614;
    pub const TSQUERY: Oid = 3615;
    pub const REGCONFIG: Oid = 3734;
    pub const REGDICTIONARY: Oid = 3769;
}

/// A support function that carries context (a type's columns, an enum's
/// sort order, ...) a plain [`Builtin`] fn pointer can't: what a btree
/// opclass's comparison (`BTORDER_PROC`) or a hash opclass's function
/// resolves to once its type is known.
#[derive(Clone)]
pub struct Support(SupportFn, Option<Builtin>, Option<Oid>);

/// Runs a SQL-visible function (fmgr's `FunctionCallInvoke` on a support
/// proc written in SQL or a procedural language), for the executor to pass
/// to [`Support::call_cx`] and [`Support::compare_cx`].
pub trait SupportCx {
    fn call_proc(&self, proc: Oid, args: &[Datum]) -> Result<Datum>;
}

type SupportFn = Arc<dyn Fn(&[Datum]) -> Result<Datum> + Send + Sync>;

impl Support {
    pub fn new(f: impl Fn(&[Datum]) -> Result<Datum> + Send + Sync + 'static) -> Support {
        Support(Arc::new(f), None, None)
    }
    /// A user-defined support function `proc`: needs a [`SupportCx`] (comparison_shim
    /// in sortsupport.c); [`Support::call`] without one errors.
    pub fn proc(proc: Oid) -> Support {
        Support::new(move |_| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "function %u cannot be called here", proc
            ))
        })
        .with_proc(proc)
    }
    fn with_proc(mut self, p: Oid) -> Support {
        self.2 = Some(p);
        self
    }
    /// [`Support::call`] with a context to run a [`Support::proc`] in.
    pub fn call_cx(&self, cx: Option<&dyn SupportCx>, args: &[Datum]) -> Result<Datum> {
        match (self.2, cx) {
            (Some(p), Some(cx)) => cx.call_proc(p, args),
            _ => (self.0)(args),
        }
    }
    /// [`Support::compare`] with a context.
    pub fn compare_cx(&self, cx: Option<&dyn SupportCx>, a: &Datum, b: &Datum) -> Result<i32> {
        Ok(self.call_cx(cx, &[a.clone(), b.clone()])?.as_i32())
    }
    /// Whether this is a [`Support::proc`].
    pub fn is_proc(&self) -> bool {
        self.2.is_some()
    }
    /// A two-argument comparison returning int4.
    pub fn cmp(f: impl Fn(&Datum, &Datum) -> Result<i32> + Send + Sync + 'static) -> Support {
        Support::new(move |a| f(&a[0], &a[1]).map(Datum::from_i32))
    }
    /// Whether both are the same function (a clone of one another).
    pub fn same(&self, other: &Support) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || matches!((self.1, other.1), (Some(a), Some(b)) if std::ptr::fn_addr_eq(a, b))
    }
    pub fn call(&self, args: &[Datum]) -> Result<Datum> {
        (self.0)(args)
    }
    /// Call as a comparison of `a` and `b`.
    pub fn compare(&self, a: &Datum, b: &Datum) -> Result<i32> {
        Ok((self.0)(&[a.clone(), b.clone()])?.as_i32())
    }
}

impl From<Builtin> for Support {
    fn from(f: Builtin) -> Support {
        Support(Arc::new(f), Some(f), None)
    }
}

impl std::fmt::Debug for Support {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Support")
    }
}

/// A value; see the crate docs.
#[derive(Clone, Debug)]
pub enum Datum {
    ByVal(u64),
    ByRef(Arc<[u8]>),
    Toasted(Arc<Toasted>),
    Inline(Inline),
}

/// A short by-reference value held in the datum itself: what
/// [`Datum::from_slice`] makes of up to [`Inline::MAX`] bytes (a numeric,
/// a `char(1)`, a short text), as deform does for every value it reads.
///
/// Stock's by-reference Datums point into the slot's tuple, so deforming
/// one costs nothing. A refcounted range of a shared tuple buffer was tried
/// here (P5-26) and measured no faster than an allocation per value: the
/// atomic refcount bump per value (and per qual argument clone) costs about
/// what malloc/free does. Bytes inline need neither: no allocation, a clone
/// is a 24-byte copy, a drop is nothing, and reading them is no pointer
/// chase. Longer values are a `ByRef` allocation as before.
///
/// Layout: the bytes, then the length in the last byte, in two words
/// aligned where `ByRef`'s pointer sits, so a datum still copies as whole
/// words (an unaligned payload after a one-byte tag measured slower).
#[derive(Clone, Copy)]
#[repr(align(8))]
pub struct Inline([u8; Inline::MAX + 1]);

impl Inline {
    /// As many bytes as fit in the two words after the tag, with the length.
    pub const MAX: usize = 15;

    #[inline]
    pub fn bytes(&self) -> &[u8] {
        &self.0[..self.0[Inline::MAX] as usize]
    }
}

const _: () = assert!(size_of::<Datum>() == 24 && size_of::<Option<Datum>>() == 24);

impl std::fmt::Debug for Inline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.bytes().fmt(f)
    }
}

/// A varlena as read from a tuple that stored it compressed or in its TOAST
/// table: the detoasted payload and what upstream's `pg_column_*` functions
/// read from the stored datum (varlena.c `pg_column_compression`).
#[derive(Debug)]
pub struct Toasted {
    pub bytes: Arc<[u8]>,
    /// `toast_datum_size`: the external value's stored size (no header), or
    /// the inline compressed varlena's `VARSIZE`.
    pub size: u32,
    /// `toast_get_compression_id`: `TOAST_PGLZ_COMPRESSION_ID` (0) or
    /// `TOAST_LZ4_COMPRESSION_ID` (1); `None` if stored uncompressed.
    pub method: Option<u8>,
    /// `va_valueid` of an out-of-line value (its TOAST `chunk_id`).
    pub chunk_id: Option<Oid>,
    /// ... and its `va_toastrelid` (0 if inline).
    pub toastrelid: Oid,
}

impl PartialEq for Datum {
    fn eq(&self, other: &Datum) -> bool {
        match (self, other) {
            (Datum::ByVal(a), Datum::ByVal(b)) => a == b,
            (Datum::ByVal(_), _) | (_, Datum::ByVal(_)) => false,
            _ => self.as_bytes() == other.as_bytes(),
        }
    }
}

impl Eq for Datum {}

impl std::hash::Hash for Datum {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        match self {
            Datum::ByVal(v) => (0u8, v).hash(h),
            _ => (1u8, self.as_bytes()).hash(h),
        }
    }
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
    /// A by-reference datum holding a copy of `b`: [`Datum::Inline`] if
    /// short enough, else [`Datum::ByRef`].
    #[inline]
    pub fn from_slice(b: &[u8]) -> Datum {
        if b.len() > Inline::MAX {
            return Datum::ByRef(b.into());
        }
        // (two overlapping fixed-size loads, not a memcpy call: this runs
        // for every short value deform reads and every numeric result. The
        // two words are put together in registers: narrow stores into a
        // stack buffer that is then copied out whole stall store-to-load
        // forwarding, P5-92.)
        let n = b.len();
        let u64_at = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as u64;
        let (lo, hi) = if n >= 8 {
            // the last 8 bytes, shifted so byte 8 lands at the second word's start
            (
                u64_at(0),
                u64_at(n - 8).checked_shr(8 * (16 - n) as u32).unwrap_or(0),
            )
        } else if n >= 4 {
            (u32_at(0) | u32_at(n - 4) << (8 * (n - 4)), 0)
        } else if n > 0 {
            let at = |i: usize| (b[i] as u64) << (8 * i);
            (at(0) | at(n / 2) | at(n - 1), 0)
        } else {
            (0, 0)
        };
        let hi = hi | (n as u64) << 56;
        Datum::Inline(Inline((lo as u128 | (hi as u128) << 64).to_le_bytes()))
    }

    /// The raw by-value word. Panics on a by-reference datum (a caller bug,
    /// like `DatumGetInt32` on a pointer in C).
    #[inline]
    pub fn word(&self) -> u64 {
        match self {
            Datum::ByVal(v) => *v,
            _ => panic!("by-reference Datum used as by-value"),
        }
    }
    #[inline]
    pub fn as_bool(&self) -> bool {
        self.word() as u8 != 0
    }
    #[inline]
    pub fn as_char(&self) -> u8 {
        self.word() as u8
    }
    #[inline]
    pub fn as_i16(&self) -> i16 {
        self.word() as i16
    }
    #[inline]
    pub fn as_i32(&self) -> i32 {
        self.word() as i32
    }
    #[inline]
    pub fn as_i64(&self) -> i64 {
        self.word() as i64
    }
    #[inline]
    pub fn as_oid(&self) -> Oid {
        self.word() as u32
    }
    #[inline]
    pub fn as_f32(&self) -> f32 {
        f32::from_bits(self.word() as u32)
    }
    #[inline]
    pub fn as_f64(&self) -> f64 {
        f64::from_bits(self.word())
    }
    /// The bytes of a by-reference datum. Panics on a by-value datum.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes().expect("by-value Datum used as by-reference")
    }
    /// The bytes of a by-reference datum (`Toasted` and `Inline` included),
    /// `None` if by value.
    #[inline]
    pub fn bytes(&self) -> Option<&[u8]> {
        match self {
            Datum::ByRef(b) => Some(b),
            Datum::Toasted(t) => Some(&t.bytes),
            Datum::Inline(s) => Some(s.bytes()),
            Datum::ByVal(_) => None,
        }
    }
    /// The bytes of a by-reference datum as an `Arc`: shared, or a copy of
    /// a [`Datum::Inline`]'s.
    pub fn to_arc(&self) -> Option<Arc<[u8]>> {
        match self {
            Datum::ByRef(b) => Some(b.clone()),
            Datum::Toasted(t) => Some(t.bytes.clone()),
            Datum::Inline(s) => Some(s.bytes().into()),
            Datum::ByVal(_) => None,
        }
    }
}

/// [`Datum::from_slice`] (for generic packers such as numeric's).
impl From<&[u8]> for Datum {
    fn from(b: &[u8]) -> Datum {
        Datum::from_slice(b)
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
            |s, _| Ok(Datum::from_slice(s.as_bytes())),
            text_out,
            |b, _| textrecv(b).map(Datum::from_bytes),
            text_send
        ),
        // SQL_ASCII counts bytes (P1-350f)
        VARCHAR => TypeIo {
            input_cx: Some(|s, m, c| {
                varcharin(s, m, c.encoding == "SQL_ASCII").map(Datum::from_bytes)
            }),
            ..io!(
                |s, m| varcharin(s, m, false).map(Datum::from_bytes),
                text_out,
                |b, m| varcharrecv(b, m).map(Datum::from_bytes),
                text_send
            )
        },
        BPCHAR => TypeIo {
            input_cx: Some(|s, m, c| {
                bpcharin(s, m, c.encoding == "SQL_ASCII").map(Datum::from_bytes)
            }),
            ..io!(
                |s, m| bpcharin(s, m, false).map(Datum::from_bytes),
                text_out,
                |b, m| bpcharrecv(b, m).map(Datum::from_bytes),
                text_send
            )
        },
        NAME => TypeIo {
            input_cx: Some(|s, _, c| Ok(Datum::from_bytes(namein_enc(s, c.encoding)))),
            ..io!(
                |s, _| Ok(Datum::from_bytes(namein(s))),
                |d, _| nameout(d.as_bytes()),
                |b, _| namerecv(b).map(Datum::from_bytes),
                |d| namesend(d.as_bytes())
            )
        },
        BYTEA => io!(
            |s, _| byteain(s).map(Datum::from_bytes),
            |d, c| byteaout(d.as_bytes(), c.bytea_output),
            |b, _| bytearecv(b).map(Datum::from_bytes),
            |d| byteasend(d.as_bytes())
        ),
        NUMERIC => io!(
            |s, m| match plain_numeric_in(s.as_bytes(), m) {
                Some(d) => Ok(d),
                None => numeric_in(s, m).map(|v| Datum::from_slice(&v)),
            },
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
        PG_NDISTINCT => io!(
            |s, _| pgstats::pg_ndistinct_in(s).map(Datum::from_bytes),
            |d, _| pgstats::pg_ndistinct_out(d.as_bytes()),
            |_, _| Err(pgstats::no_input("pg_ndistinct")),
            |d| d.as_bytes().to_vec()
        ),
        PG_DEPENDENCIES => io!(
            |s, _| pgstats::pg_dependencies_in(s).map(Datum::from_bytes),
            |d, _| pgstats::pg_dependencies_out(d.as_bytes()),
            |_, _| Err(pgstats::no_input("pg_dependencies")),
            |d| d.as_bytes().to_vec()
        ),
        PG_BRIN_BLOOM_SUMMARY => io!(
            |_, _| Err(pgstats::no_input("pg_brin_bloom_summary")),
            |d, _| brin::bloom_summary_out(d.as_bytes()),
            |_, _| Err(pgstats::no_input("pg_brin_bloom_summary")),
            |d| byteasend(d.as_bytes())
        ),
        PG_BRIN_MINMAX_MULTI_SUMMARY => io!(
            |_, _| Err(pgstats::no_input("brin_minmax_multi_summary")),
            |d, _| brin::minmax_multi_summary_out(d.as_bytes()),
            |_, _| Err(pgstats::no_input("brin_minmax_multi_summary")),
            |d| byteasend(d.as_bytes())
        ),
        PG_MCV_LIST => io!(
            |_, _| Err(pgstats::no_input("pg_mcv_list")),
            |d, c| byteaout(d.as_bytes(), c.bytea_output),
            |_, _| Err(pgstats::no_input("pg_mcv_list")),
            |d| byteasend(d.as_bytes())
        ),
        TIMESTAMP | TIMESTAMPTZ | INTERVAL => return datetime_io(typ),
        JSON | JSONB | JSONPATH => return json_io(typ),
        #[cfg(feature = "xml")]
        XML => xmltype::io(),
        TSVECTOR | TSQUERY => return tsearch_io(typ),
        POINT | LSEG | PATH | BOX | POLYGON | LINE | CIRCLE => return geo_io(typ),
        TID | XID | CID | XID8 | OID8 | MONEY | PG_LSN | TXID_SNAPSHOT | PG_SNAPSHOT | UUID
        | MACADDR | MACADDR8 | INET | CIDR | BIT | VARBIT => return small_io(typ),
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

/// json, jsonb and jsonpath I/O; input reads `max_stack_depth`.
fn json_io(typ: Oid) -> Option<TypeIo> {
    use typoid::*;
    let text_out = |d: &Datum, _: &OutputConfig| textout(d.as_bytes());
    Some(match typ {
        JSON => TypeIo {
            input: |s, _| json::json_in(s, json::lex::DEFAULT_MAX_STACK_KB).map(Datum::from_bytes),
            output: text_out,
            recv: |b, _| json::json_recv(b).map(Datum::from_bytes),
            send: |d| textsend(d.as_bytes()),
            input_cx: Some(|s, _, c| json::json_in(s, c.max_stack_depth_kb).map(Datum::from_bytes)),
            output_cx: None,
        },
        JSONB => TypeIo {
            input: |s, _| {
                jsonb::jsonb_in(s, json::lex::DEFAULT_MAX_STACK_KB, "UTF8").map(Datum::from_bytes)
            },
            output: |d, _| jsonb::jsonb_out(d.as_bytes()),
            recv: |b, _| jsonb::jsonb_recv(b).map(Datum::from_bytes),
            send: |d| jsonb::jsonb_send(d.as_bytes()),
            input_cx: Some(|s, _, c| {
                jsonb::jsonb_in(s, c.max_stack_depth_kb, c.encoding).map(Datum::from_bytes)
            }),
            output_cx: None,
        },
        _ => return jsonpath::type_io(),
    })
}

/// tsvector and tsquery I/O (tsearch/).
fn tsearch_io(typ: Oid) -> Option<TypeIo> {
    use tsearch::{tsquery, tsvector};
    Some(if typ == typoid::TSVECTOR {
        TypeIo {
            input: |s, _| tsvector::tsvectorin(s).map(Datum::from_bytes),
            output: |d, _| tsvector::tsvectorout(d.as_bytes()),
            recv: |b, _| tsvector::tsvectorrecv(b).map(Datum::from_bytes),
            send: |d| tsvector::tsvectorsend(d.as_bytes()),
            input_cx: None,
            output_cx: None,
        }
    } else {
        TypeIo {
            input: |s, _| tsquery::tsqueryin(s).map(Datum::from_bytes),
            output: |d, _| tsquery::tsqueryout(d.as_bytes()),
            recv: |b, _| tsquery::tsqueryrecv(b).map(Datum::from_bytes),
            send: |d| tsquery::tsquerysend(d.as_bytes()),
            input_cx: None,
            output_cx: None,
        }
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

/// I/O of the small scalar types (uuid, money, bit/varbit, inet/cidr,
/// macaddr/macaddr8, pg_lsn, xid/xid8/cid/oid8, pg_snapshot).
fn small_io(typ: Oid) -> Option<TypeIo> {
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
    // by-reference types: functions over the datum bytes
    macro_rules! byref {
        ($in:expr, $out:path, $recv:expr, $send:expr) => {
            io!(
                |s, m| $in(s, m).map(|v| Datum::from_bytes(v.to_vec())),
                |d, _| $out(d.as_bytes()),
                |b, m| $recv(b, m).map(Datum::from_bytes),
                |d| $send(d.as_bytes())
            )
        };
    }
    let u32send = |d: &Datum| d.as_oid().to_be_bytes().to_vec();
    let u64send = |d: &Datum| d.word().to_be_bytes().to_vec();
    Some(match typ {
        XID => io!(
            |s, _| xid::xidin(s).map(Datum::from_oid),
            |d, _| d.as_oid().to_string(),
            |b, _| xid::u32recv(b).map(Datum::from_oid),
            u32send
        ),
        CID => io!(
            |s, _| xid::cidin(s).map(Datum::from_oid),
            |d, _| d.as_oid().to_string(),
            |b, _| xid::u32recv(b).map(Datum::from_oid),
            u32send
        ),
        XID8 => io!(
            |s, _| xid::xid8in(s).map(Datum::ByVal),
            |d, _| d.word().to_string(),
            |b, _| xid::u64recv(b).map(Datum::ByVal),
            u64send
        ),
        OID8 => io!(
            |s, _| xid::oid8in(s).map(Datum::ByVal),
            |d, _| d.word().to_string(),
            |b, _| xid::u64recv(b).map(Datum::ByVal),
            u64send
        ),
        TID => byref!(
            |s, _| tid::tidin(s),
            tid::tidout,
            |b, _| tid::tidrecv(b),
            tid::tidsend
        ),
        MONEY => TypeIo {
            input: |s, _| cash::cash_in(s, &locale::Locale::default()).map(Datum::from_i64),
            output: |d, _| cash::cash_out(d.as_i64(), &locale::Locale::default()),
            recv: |b, _| int8recv(b).map(Datum::from_i64),
            send: |d| int8send(d.as_i64()),
            input_cx: Some(|s, _, c| cash::cash_in(s, &c.locale).map(Datum::from_i64)),
            output_cx: Some(|d, c| cash::cash_out(d.as_i64(), &c.locale)),
        },
        PG_LSN => io!(
            |s, _| pg_lsn::pg_lsn_in(s).map(Datum::ByVal),
            |d, _| pg_lsn::pg_lsn_out(d.word()),
            |b, _| xid::u64recv(b).map(Datum::ByVal),
            u64send
        ),
        TXID_SNAPSHOT | PG_SNAPSHOT => byref!(
            |s, _| xid::pg_snapshot_in(s),
            xid::pg_snapshot_out,
            |b, _| xid::pg_snapshot_recv(b),
            xid::pg_snapshot_send
        ),
        UUID => byref!(
            |s, _| uuid::uuid_in(s),
            uuid::uuid_out,
            |b, _| uuid::uuid_recv(b),
            <[u8]>::to_vec
        ),
        MACADDR => byref!(
            |s, _| mac::macaddr_in(s),
            mac::macaddr_out,
            |b, _| mac::macaddr_recv(b),
            <[u8]>::to_vec
        ),
        MACADDR8 => byref!(
            |s, _| mac::macaddr8_in(s),
            mac::macaddr_out,
            |b, _| mac::macaddr8_recv(b),
            <[u8]>::to_vec
        ),
        INET => byref!(
            |s, _| network::inet_in(s),
            network::inet_out,
            |b, _| network::inet_recv(b),
            network::inet_send
        ),
        CIDR => byref!(
            |s, _| network::cidr_in(s),
            network::cidr_out,
            |b, _| network::cidr_recv(b),
            network::cidr_send
        ),
        BIT => byref!(
            varbit::bit_in,
            varbit::varbit_out,
            varbit::bit_recv,
            varbit::varbit_send
        ),
        VARBIT => byref!(
            varbit::varbit_in,
            varbit::varbit_out,
            varbit::varbit_recv,
            varbit::varbit_send
        ),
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

/// `pg_verify_mbstr` for UTF8 (also rejects a NUL byte).
pub fn verify_utf8(b: &[u8]) -> Result<&str> {
    let mut b = b;
    getmsgtext(&mut b)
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

#[cfg(test)]
mod tests {
    #[test]
    fn from_slice_inline_layout() {
        // the register-built words match a zeroed buffer with the bytes
        // copied in and the length last
        let src: Vec<u8> = (1..=20).collect();
        for n in 0..=Inline::MAX + 1 {
            let mut want = [0u8; Inline::MAX + 1];
            want[..n.min(Inline::MAX)].copy_from_slice(&src[..n.min(Inline::MAX)]);
            want[Inline::MAX] = n as u8;
            match super::Datum::from_slice(&src[..n]) {
                super::Datum::Inline(i) => assert_eq!(i.0, want, "n={n}"),
                super::Datum::ByRef(r) => assert!(n > Inline::MAX && *r == src[..n]),
                _ => unreachable!(),
            }
        }
    }

    use super::*;

    #[test]
    fn inline_datums_equal_their_byref_form() {
        for n in (0..=Inline::MAX + 1).chain([40]) {
            let b: Vec<u8> = (1..=n as u8).collect();
            if let Datum::Inline(Inline(data)) = Datum::from_slice(&b) {
                // the bytes, zero padding, the length
                assert_eq!(&data[..n], &b[..]);
                assert!(data[n..Inline::MAX].iter().all(|&x| x == 0));
                assert_eq!(data[Inline::MAX] as usize, n);
            }
            let d = Datum::from_slice(&b);
            assert_eq!(matches!(d, Datum::Inline(_)), n <= Inline::MAX);
            assert_eq!(d.as_bytes(), &b[..]);
            assert_eq!(d, Datum::from_bytes(b.clone()));
            let h = |d: &Datum| {
                use std::hash::{BuildHasher, BuildHasherDefault};
                BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default()
                    .hash_one(d)
            };
            assert_eq!(h(&d), h(&Datum::from_bytes(b)));
        }
    }
}
