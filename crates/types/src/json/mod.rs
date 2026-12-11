//! The json type (text kept as given, validated on input) and the
//! SQL-to-JSON conversions shared with jsonb: `to_json`, `json_build_*`,
//! `json_object`, the aggregates' accumulation, `array_to_json` and
//! `row_to_json`. Matches src/backend/utils/adt/json.c and
//! `json_categorize_type` of jsonfuncs.c; the datum → jsonb conversions of
//! jsonb.c are here too since they share the categorization.
//!
//! Values whose type lives in the catalog (domains, composites, arrays of
//! user types, casts to json) go through [`ToJsonHooks`], which the query
//! crate implements; [`BuiltinHooks`] covers built-in scalar types and
//! arrays of them.

pub mod funcs;
pub mod lex;
pub(crate) mod registry;

use crate::array::{Array, Elem};
use crate::datetime::DateTimeConfig;
use crate::jsonb::{self, Builder, Jv};
use crate::{Datum, OutputConfig, PgError, Result, getmsgtext, typoid};
use errors::{args, error, sqlstate};
use lex::{Lexer, Tok};

pub use lex::{escape_json, is_valid_json_number};

/// `json_in`: validate, keep the text.
pub fn json_in(s: &str, max_stack_kb: i32) -> Result<Vec<u8>> {
    lex::validate(s, max_stack_kb)?;
    Ok(s.as_bytes().to_vec())
}

/// `json_recv`.
pub fn json_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    let s = getmsgtext(buf)?;
    lex::validate(s, lex::DEFAULT_MAX_STACK_KB)?;
    Ok(s.as_bytes().to_vec())
}

/// A json datum's text.
pub fn text(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap_or("")
}

/// `json_typeof`.
pub fn json_typeof(json: &str) -> Result<&'static str> {
    let mut lex = Lexer::new(json, false);
    lex.lex().map_err(|f| lex.error(f))?;
    Ok(match lex.token_type {
        Tok::ObjectStart => "object",
        Tok::ArrayStart => "array",
        Tok::String => "string",
        Tok::Number => "number",
        Tok::True | Tok::False => "boolean",
        Tok::Null => "null",
        t => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unexpected json token: %d", t as i32
            ));
        }
    })
}

/// `json_get_first_token` (for `IS JSON` type checks); `Tok::Invalid` for
/// bad input unless `throw_error`.
pub fn json_get_first_token(json: &str, throw_error: bool) -> Result<Tok> {
    let mut lex = Lexer::new(json, false);
    match lex.lex() {
        Ok(()) => Ok(lex.token_type),
        Err(f) if throw_error => Err(lex.error(f)),
        Err(_) => Ok(Tok::Invalid),
    }
}

/// `json_validate`: valid json (and, if asked, no duplicate keys within
/// an object). Errors only when `throw_error`.
pub fn json_validate(json: &str, check_unique_keys: bool, throw_error: bool) -> Result<bool> {
    struct Uniq {
        stack: Vec<std::collections::HashSet<String>>,
        unique: bool,
    }
    impl lex::Sem for Uniq {
        fn object_start(&mut self, _: &Lexer) -> Result<()> {
            if self.unique {
                self.stack.push(Default::default());
            }
            Ok(())
        }
        fn object_end(&mut self, _: &Lexer) -> Result<()> {
            if self.unique {
                self.stack.pop();
            }
            Ok(())
        }
        fn object_field_start(&mut self, _: &Lexer, f: &str, _: bool) -> Result<()> {
            if self.unique
                && let Some(top) = self.stack.last_mut()
                && !top.insert(f.to_string())
            {
                self.unique = false;
                self.stack.clear();
            }
            Ok(())
        }
    }
    let mut lex = Lexer::new(json, check_unique_keys);
    let mut sem = Uniq {
        stack: vec![],
        unique: true,
    };
    if let Err(f) = lex::parse(&mut lex, &mut sem) {
        if throw_error {
            return Err(lex.error(f));
        }
        return Ok(false);
    }
    if check_unique_keys && !sem.unique {
        if throw_error {
            return Err(error!(
                sqlstate::DUPLICATE_JSON_OBJECT_KEY_VALUE,
                "duplicate JSON object key value"
            ));
        }
        return Ok(false);
    }
    Ok(true)
}

// ---- categorization ------------------------------------------------------

/// `JsonTypeCategory`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cat {
    Null,
    Bool,
    Numeric,
    Date,
    Timestamp,
    TimestampTz,
    Json,
    Jsonb,
    Array,
    Composite,
    /// A non-built-in type with a cast to json.
    Cast,
    Other,
}

/// `json_categorize_type` for a built-in (non-domain) type; arrays are
/// recognized by [`builtin_elem_of_array`].
pub fn categorize_builtin(typ: crate::Oid, is_jsonb: bool) -> Cat {
    use typoid::*;
    match typ {
        BOOL => Cat::Bool,
        INT2 | INT4 | INT8 | FLOAT4 | FLOAT8 | NUMERIC => Cat::Numeric,
        DATE => Cat::Date,
        TIMESTAMP => Cat::Timestamp,
        TIMESTAMPTZ => Cat::TimestampTz,
        JSON => Cat::Json,
        JSONB => {
            if is_jsonb {
                Cat::Jsonb
            } else {
                Cat::Json
            }
        }
        // anyarray, anycompatiblearray, record[]
        2277 | 5078 | 2287 => Cat::Array,
        // record
        2249 => Cat::Composite,
        t if builtin_elem_of_array(t).is_some() => Cat::Array,
        _ => Cat::Other,
    }
}

/// The element type of a built-in array type.
pub fn builtin_elem_of_array(arr: crate::Oid) -> Option<crate::Oid> {
    use typoid::*;
    Some(match arr {
        1000 => BOOL,
        1001 => BYTEA,
        1002 => CHAR,
        1003 => NAME,
        1005 => INT2,
        1007 => INT4,
        1009 => TEXT,
        1014 => BPCHAR,
        1015 => VARCHAR,
        1016 => INT8,
        1021 => FLOAT4,
        1022 => FLOAT8,
        1028 => OID,
        1182 => DATE,
        1183 => TIME,
        1115 => TIMESTAMP,
        1185 => TIMESTAMPTZ,
        1187 => INTERVAL,
        1270 => TIMETZ,
        1231 => NUMERIC,
        199 => JSON,
        3807 => JSONB,
        4073 => JSONPATH,
        2951 => UUID,
        _ => return None,
    })
}

/// Storage properties of a built-in type, for decoding arrays of it.
pub fn builtin_elem(typ: crate::Oid) -> Option<Elem> {
    use typoid::*;
    let (len, byval, align) = match typ {
        BOOL | CHAR => (1, true, b'c'),
        NAME => (64, false, b'c'),
        INT2 => (2, true, b's'),
        INT4 | OID | DATE | FLOAT4 => (4, true, b'i'),
        INT8 | FLOAT8 | TIME | TIMESTAMP | TIMESTAMPTZ => (8, true, b'd'),
        INTERVAL => (16, false, b'd'),
        TIMETZ => (12, false, b'd'),
        UUID => (16, false, b'c'),
        TEXT | VARCHAR | BPCHAR | BYTEA | NUMERIC | JSON | JSONB | JSONPATH | TSVECTOR
        | TSQUERY => (-1, false, b'i'),
        _ => return None,
    };
    Some(Elem {
        typ,
        len,
        byval,
        align,
        delim: b',',
    })
}

/// What converting SQL values to JSON needs from the catalog. The default
/// methods handle built-in types.
pub trait ToJsonHooks {
    /// Session settings (timestamptz output, ...).
    fn datetime(&self) -> &DateTimeConfig;
    fn output_config(&self) -> OutputConfig {
        OutputConfig::default()
    }
    /// `json_categorize_type` (domains already looked through).
    fn categorize(&self, typ: crate::Oid, is_jsonb: bool) -> Cat {
        categorize_builtin(typ, is_jsonb)
    }
    /// The type's output function.
    fn output(&self, typ: crate::Oid, d: &Datum) -> Result<String> {
        let io = crate::type_io(typ).ok_or_else(|| unsupported(typ))?;
        Ok(io.output_with(d, &self.output_config(), self.datetime()))
    }
    /// An array value, decoded (`deconstruct_array`).
    fn array(&self, d: &Datum) -> Result<Array> {
        let et = crate::array::elemtype(d.as_bytes());
        let e = builtin_elem(et).ok_or_else(|| unsupported(et))?;
        Array::decode(d.as_bytes(), &e)
    }
    /// A composite value's (name, type, value) per non-dropped column.
    fn composite(
        &self,
        typ: crate::Oid,
        _d: &Datum,
    ) -> Result<Vec<(String, crate::Oid, Option<Datum>)>> {
        Err(unsupported(typ))
    }
    /// A type → json cast function's result text (`Cat::Cast`).
    fn cast_to_json(&self, typ: crate::Oid, _d: &Datum) -> Result<String> {
        Err(unsupported(typ))
    }
}

fn unsupported(typ: crate::Oid) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "conversion of type %u to json is not supported yet", typ
    )
}

/// [`ToJsonHooks`] for built-in types only.
pub struct BuiltinHooks<'a> {
    pub cfg: &'a DateTimeConfig,
    pub out: OutputConfig,
}

impl ToJsonHooks for BuiltinHooks<'_> {
    fn datetime(&self) -> &DateTimeConfig {
        self.cfg
    }
    fn output_config(&self) -> OutputConfig {
        self.out
    }
}

/// `JsonEncodeDateTime`: ISO (XSD) text of a date/time value; `tz` shows a
/// timestamptz in that zone (seconds west) instead of the session's.
pub fn encode_datetime(
    d: &Datum,
    typ: crate::Oid,
    tz: Option<i32>,
    cfg: &DateTimeConfig,
) -> Result<String> {
    use crate::datetime::date::{time2tm, timetz2tm};
    use crate::datetime::encode::*;
    use crate::datetime::*;
    let range = || {
        error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "timestamp out of range"
        )
    };
    Ok(match typ {
        typoid::DATE => {
            let date = d.as_i32();
            if date_not_finite(date) {
                encode_special_date(date).to_string()
            } else {
                let (y, m, dd) = j2date(date + POSTGRES_EPOCH_JDATE);
                let tm = Tm {
                    year: y,
                    mon: m,
                    mday: dd,
                    ..Tm::default()
                };
                encode_date_only(&tm, DateStyle::Xsd, cfg.date_order)
            }
        }
        typoid::TIME => {
            let (tm, fsec) = time2tm(d.as_i64());
            encode_time_only(&tm, fsec, false, 0, DateStyle::Xsd)
        }
        typoid::TIMETZ => {
            let (tm, fsec, z) = timetz2tm(&TimeTz::from_bytes(d.as_bytes()));
            encode_time_only(&tm, fsec, true, z, DateStyle::Xsd)
        }
        typoid::TIMESTAMP => {
            let ts = d.as_i64();
            if timestamp_not_finite(ts) {
                encode_special_timestamp(ts).to_string()
            } else {
                let (tm, fsec, _) = timestamp2tm(ts, None).map_err(|_| range())?;
                encode_date_time(&tm, fsec, false, 0, None, DateStyle::Xsd, cfg.date_order)
            }
        }
        _ => {
            let mut ts = d.as_i64();
            if let Some(z) = tz {
                ts -= z as i64 * 1_000_000;
            }
            if timestamp_not_finite(ts) {
                encode_special_timestamp(ts).to_string()
            } else if let Some(z) = tz {
                let (mut tm, fsec, _) = timestamp2tm(ts, None).map_err(|_| range())?;
                tm.isdst = 1;
                encode_date_time(&tm, fsec, true, z, None, DateStyle::Xsd, cfg.date_order)
            } else {
                let (tm, fsec, z) = timestamp2tm(ts, Some(&cfg.timezone)).map_err(|_| range())?;
                encode_date_time(
                    &tm,
                    fsec,
                    true,
                    z,
                    tm.zone.as_deref(),
                    DateStyle::Xsd,
                    cfg.date_order,
                )
            }
        }
    })
}

// ---- datum → json text ---------------------------------------------------

fn key_not_scalar() -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "key value must be scalar, not array, composite, or json"
    )
}

/// `datum_to_json_internal`: appends the JSON text of a value of type `typ`
/// (`None` = SQL NULL). `key_scalar` forces a quoted string for keys.
pub fn datum_to_json(
    out: &mut String,
    d: Option<&Datum>,
    typ: crate::Oid,
    key_scalar: bool,
    h: &dyn ToJsonHooks,
) -> Result<()> {
    let Some(d) = d else {
        out.push_str("null");
        return Ok(());
    };
    let cat = h.categorize(typ, false);
    if key_scalar && matches!(cat, Cat::Array | Cat::Composite | Cat::Json | Cat::Cast) {
        return Err(key_not_scalar());
    }
    match cat {
        Cat::Array => array_to_json_internal(out, d, false, h)?,
        Cat::Composite => composite_to_json(out, typ, d, false, h)?,
        Cat::Bool => {
            let s = if d.as_bool() { "true" } else { "false" };
            if key_scalar {
                out.push('"');
                out.push_str(s);
                out.push('"');
            } else {
                out.push_str(s);
            }
        }
        Cat::Numeric => {
            let s = h.output(typ, d)?;
            let b = s.as_bytes();
            if !key_scalar
                && (b.first().is_some_and(u8::is_ascii_digit)
                    || (b.first() == Some(&b'-') && b.get(1).is_some_and(u8::is_ascii_digit)))
            {
                out.push_str(&s);
            } else {
                out.push('"');
                out.push_str(&s);
                out.push('"');
            }
        }
        Cat::Date | Cat::Timestamp | Cat::TimestampTz => {
            let t = match cat {
                Cat::Date => typoid::DATE,
                Cat::Timestamp => typoid::TIMESTAMP,
                _ => typoid::TIMESTAMPTZ,
            };
            out.push('"');
            out.push_str(&encode_datetime(d, t, None, h.datetime())?);
            out.push('"');
        }
        Cat::Json | Cat::Jsonb => out.push_str(&h.output(typ, d)?),
        Cat::Cast => out.push_str(&h.cast_to_json(typ, d)?),
        Cat::Null | Cat::Other => {
            if matches!(typ, typoid::TEXT | typoid::VARCHAR | typoid::BPCHAR) {
                escape_json(out, &String::from_utf8_lossy(d.as_bytes()));
            } else {
                escape_json(out, &h.output(typ, d)?);
            }
        }
    }
    Ok(())
}

fn array_dim_to_json(
    out: &mut String,
    dim: usize,
    a: &Array,
    idx: &mut usize,
    lf: bool,
    h: &dyn ToJsonHooks,
) -> Result<()> {
    let sep = if lf { ",\n " } else { "," };
    out.push('[');
    for i in 1..=a.dims[dim] {
        if i > 1 {
            out.push_str(sep);
        }
        if dim + 1 == a.dims.len() {
            datum_to_json(out, a.items[*idx].as_ref(), a.elemtype, false, h)?;
            *idx += 1;
        } else {
            array_dim_to_json(out, dim + 1, a, idx, false, h)?;
        }
    }
    out.push(']');
    Ok(())
}

fn array_to_json_internal(
    out: &mut String,
    d: &Datum,
    lf: bool,
    h: &dyn ToJsonHooks,
) -> Result<()> {
    let a = h.array(d)?;
    if a.items.is_empty() {
        out.push_str("[]");
        return Ok(());
    }
    let mut idx = 0;
    array_dim_to_json(out, 0, &a, &mut idx, lf, h)
}

/// `composite_to_json`.
pub fn composite_to_json(
    out: &mut String,
    typ: crate::Oid,
    d: &Datum,
    lf: bool,
    h: &dyn ToJsonHooks,
) -> Result<()> {
    let sep = if lf { ",\n " } else { "," };
    out.push('{');
    for (i, (name, t, v)) in h.composite(typ, d)?.iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        escape_json(out, name);
        out.push(':');
        datum_to_json(out, v.as_ref(), *t, false, h)?;
    }
    out.push('}');
    Ok(())
}

/// `to_json(anyelement)`.
pub fn to_json(d: &Datum, typ: crate::Oid, h: &dyn ToJsonHooks) -> Result<String> {
    let mut out = String::new();
    datum_to_json(&mut out, Some(d), typ, false, h)?;
    Ok(out)
}

/// `array_to_json(anyarray [, pretty])`.
pub fn array_to_json(d: &Datum, pretty: bool, h: &dyn ToJsonHooks) -> Result<String> {
    let mut out = String::new();
    array_to_json_internal(&mut out, d, pretty, h)?;
    Ok(out)
}

/// `row_to_json(record [, pretty])`.
pub fn row_to_json(
    d: &Datum,
    typ: crate::Oid,
    pretty: bool,
    h: &dyn ToJsonHooks,
) -> Result<String> {
    let mut out = String::new();
    composite_to_json(&mut out, typ, d, pretty, h)?;
    Ok(out)
}

/// One argument of a variadic "any" function: type and value.
pub type AnyArg = (crate::Oid, Option<Datum>);

fn odd_args(f: &str) -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "argument list must have even number of elements"
    )
    .hint(
        "The arguments of %s must consist of alternating keys and values.",
        args![f],
    )
}

/// `json_build_object_worker` (also `JSON_OBJECT(...)`).
pub fn json_build_object(
    a: &[AnyArg],
    absent_on_null: bool,
    unique_keys: bool,
    h: &dyn ToJsonHooks,
) -> Result<String> {
    if !a.len().is_multiple_of(2) {
        return Err(odd_args("json_build_object()"));
    }
    let mut out = String::from("{");
    let mut sep = "";
    let mut seen = std::collections::HashSet::new();
    for kv in a.chunks(2) {
        let skip = absent_on_null && kv[1].1.is_none();
        if skip && !unique_keys {
            continue;
        }
        if kv[0].1.is_none() {
            return Err(error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "null value not allowed for object key"
            ));
        }
        let mut key = String::new();
        datum_to_json(&mut key, kv[0].1.as_ref(), kv[0].0, true, h)?;
        if unique_keys {
            if !seen.insert(key.clone()) {
                return Err(error!(
                    sqlstate::DUPLICATE_JSON_OBJECT_KEY_VALUE,
                    "duplicate JSON object key value: %s", key
                ));
            }
            if skip {
                continue;
            }
        }
        out.push_str(sep);
        sep = ", ";
        out.push_str(&key);
        out.push_str(" : ");
        datum_to_json(&mut out, kv[1].1.as_ref(), kv[1].0, false, h)?;
    }
    out.push('}');
    Ok(out)
}

/// `json_build_array_worker` (also `JSON_ARRAY(...)`).
pub fn json_build_array(a: &[AnyArg], absent_on_null: bool, h: &dyn ToJsonHooks) -> Result<String> {
    let mut out = String::from("[");
    let mut sep = "";
    for (t, d) in a {
        if absent_on_null && d.is_none() {
            continue;
        }
        out.push_str(sep);
        sep = ", ";
        datum_to_json(&mut out, d.as_ref(), *t, false, h)?;
    }
    out.push(']');
    Ok(out)
}

fn subscript_err(m: &'static str) -> PgError {
    PgError::new(
        errors::Severity::Error,
        sqlstate::ARRAY_SUBSCRIPT_ERROR,
        m,
        vec![],
    )
}

fn null_key() -> PgError {
    error!(
        sqlstate::NULL_VALUE_NOT_ALLOWED,
        "null value not allowed for object key"
    )
}

/// The (key, value) pairs of `json_object(text[])` / `jsonb_object`.
pub fn object_pairs_one(a: &Array) -> Result<Vec<(String, Option<String>)>> {
    match a.dims.len() {
        0 => return Ok(vec![]),
        1 if a.dims[0] % 2 != 0 => {
            return Err(subscript_err("array must have even number of elements"));
        }
        1 => {}
        2 if a.dims[1] != 2 => return Err(subscript_err("array must have two columns")),
        2 => {}
        _ => return Err(subscript_err("wrong number of array subscripts")),
    }
    let txt = |d: &Datum| String::from_utf8_lossy(d.as_bytes()).into_owned();
    a.items
        .chunks(2)
        .map(|kv| {
            let k = kv[0].as_ref().ok_or_else(null_key)?;
            Ok((txt(k), kv[1].as_ref().map(txt)))
        })
        .collect()
}

/// The pairs of `json_object(text[], text[])` / `jsonb_object`.
pub fn object_pairs_two(k: &Array, v: &Array) -> Result<Vec<(String, Option<String>)>> {
    if k.dims.len() > 1 || k.dims.len() != v.dims.len() {
        return Err(subscript_err("wrong number of array subscripts"));
    }
    if k.dims.is_empty() {
        return Ok(vec![]);
    }
    if k.items.len() != v.items.len() {
        return Err(subscript_err("mismatched array dimensions"));
    }
    let txt = |d: &Datum| String::from_utf8_lossy(d.as_bytes()).into_owned();
    k.items
        .iter()
        .zip(&v.items)
        .map(|(k, v)| {
            let k = k.as_ref().ok_or_else(null_key)?;
            Ok((txt(k), v.as_ref().map(txt)))
        })
        .collect()
}

/// `json_object` text from the pairs.
pub fn json_object_text(pairs: &[(String, Option<String>)]) -> String {
    let mut out = String::from("{");
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        escape_json(&mut out, k);
        out.push_str(" : ");
        match v {
            None => out.push_str("null"),
            Some(v) => escape_json(&mut out, v),
        }
    }
    out.push('}');
    out
}

/// `json_agg` / `json_agg_strict` (`JSON_ARRAYAGG`) state.
#[derive(Clone)]
pub struct JsonAgg {
    pub buf: String,
    pub typ: crate::Oid,
    pub absent_on_null: bool,
}

impl JsonAgg {
    pub fn new(typ: crate::Oid, absent_on_null: bool) -> JsonAgg {
        JsonAgg {
            buf: String::from("["),
            typ,
            absent_on_null,
        }
    }
    /// `json_agg_transfn`.
    pub fn add(&mut self, d: Option<&Datum>, h: &dyn ToJsonHooks) -> Result<()> {
        if self.absent_on_null && d.is_none() {
            return Ok(());
        }
        if self.buf.len() > 1 {
            self.buf.push_str(", ");
        }
        let Some(d) = d else {
            self.buf.push_str("null");
            return Ok(());
        };
        let cat = h.categorize(self.typ, false);
        if self.buf.len() > 1 && matches!(cat, Cat::Array | Cat::Composite) {
            self.buf.push_str("\n ");
        }
        datum_to_json(&mut self.buf, Some(d), self.typ, false, h)
    }
    /// `json_agg_finalfn`.
    pub fn finish(&self) -> String {
        format!("{}]", self.buf)
    }
}

/// `json_object_agg` and variants (`JSON_OBJECTAGG`) state.
#[derive(Clone)]
pub struct JsonObjectAgg {
    pub buf: String,
    pub key_typ: crate::Oid,
    pub val_typ: crate::Oid,
    pub absent_on_null: bool,
    pub unique_keys: bool,
    seen: std::collections::HashSet<String>,
}

impl JsonObjectAgg {
    pub fn new(
        key_typ: crate::Oid,
        val_typ: crate::Oid,
        absent_on_null: bool,
        unique_keys: bool,
    ) -> JsonObjectAgg {
        JsonObjectAgg {
            buf: String::from("{ "),
            key_typ,
            val_typ,
            absent_on_null,
            unique_keys,
            seen: Default::default(),
        }
    }
    /// `json_object_agg_transfn_worker`.
    pub fn add(&mut self, k: Option<&Datum>, v: Option<&Datum>, h: &dyn ToJsonHooks) -> Result<()> {
        let Some(k) = k else {
            return Err(null_key());
        };
        let skip = self.absent_on_null && v.is_none();
        if skip && !self.unique_keys {
            return Ok(());
        }
        let mut key = String::new();
        datum_to_json(&mut key, Some(k), self.key_typ, true, h)?;
        if self.unique_keys {
            if !self.seen.insert(key.clone()) {
                return Err(error!(
                    sqlstate::DUPLICATE_JSON_OBJECT_KEY_VALUE,
                    "duplicate JSON object key value: %s", key
                ));
            }
            if skip {
                return Ok(());
            }
        }
        if self.buf.len() > 2 {
            self.buf.push_str(", ");
        }
        self.buf.push_str(&key);
        self.buf.push_str(" : ");
        datum_to_json(&mut self.buf, v, self.val_typ, false, h)
    }
    /// `json_object_agg_finalfn`.
    pub fn finish(&self) -> String {
        format!("{} }}", self.buf)
    }
}

// ---- datum → jsonb -------------------------------------------------------

/// `datum_to_jsonb_internal`: adds a value of type `typ` to `b` (as a key
/// when `key_scalar`).
pub fn datum_to_jsonb(
    b: &mut Builder,
    d: Option<&Datum>,
    typ: crate::Oid,
    key_scalar: bool,
    h: &dyn ToJsonHooks,
) -> Result<()> {
    let Some(d) = d else {
        b.value(Jv::Null);
        return Ok(());
    };
    let cat = h.categorize(typ, true);
    if key_scalar
        && matches!(
            cat,
            Cat::Array | Cat::Composite | Cat::Json | Cat::Jsonb | Cat::Cast
        )
    {
        return Err(key_not_scalar());
    }
    let v = match cat {
        Cat::Array => {
            let a = h.array(d)?;
            if a.items.is_empty() {
                b.value(Jv::Array(vec![]));
            } else {
                let mut idx = 0;
                array_dim_to_jsonb(b, 0, &a, &mut idx, h)?;
            }
            return Ok(());
        }
        Cat::Composite => {
            b.begin_object();
            for (name, t, v) in h.composite(typ, d)? {
                b.key(name);
                datum_to_jsonb(b, v.as_ref(), t, false, h)?;
            }
            return b.end();
        }
        Cat::Bool => {
            if key_scalar {
                Jv::string(if d.as_bool() { "true" } else { "false" })
            } else {
                Jv::Bool(d.as_bool())
            }
        }
        Cat::Numeric => {
            if key_scalar {
                Jv::String(h.output(typ, d)?)
            } else {
                let n = match typ {
                    typoid::NUMERIC => d.as_bytes().to_vec(),
                    typoid::INT2 => crate::int8_numeric(d.as_i16() as i64),
                    typoid::INT4 => crate::int8_numeric(d.as_i32() as i64),
                    typoid::INT8 => crate::int8_numeric(d.as_i64()),
                    _ => crate::numeric_in(&h.output(typ, d)?, -1)?,
                };
                let s = crate::numeric_out(&n);
                if s == "NaN" || s == "Infinity" || s == "-Infinity" {
                    Jv::String(h.output(typ, d)?)
                } else {
                    Jv::Numeric(n)
                }
            }
        }
        Cat::Date | Cat::Timestamp | Cat::TimestampTz => {
            let t = match cat {
                Cat::Date => typoid::DATE,
                Cat::Timestamp => typoid::TIMESTAMP,
                _ => typoid::TIMESTAMPTZ,
            };
            Jv::String(encode_datetime(d, t, None, h.datetime())?)
        }
        Cat::Json | Cat::Cast => {
            let txt = if cat == Cat::Cast {
                h.cast_to_json(typ, d)?
            } else {
                h.output(typ, d)?
            };
            jsonb::parse(
                &txt,
                false,
                lex::DEFAULT_MAX_STACK_KB,
                h.datetime().encoding,
            )?
        }
        Cat::Jsonb => jsonb::from_datum(d)?,
        Cat::Null | Cat::Other => {
            let s = if matches!(typ, typoid::TEXT | typoid::VARCHAR | typoid::BPCHAR) {
                String::from_utf8_lossy(d.as_bytes()).into_owned()
            } else {
                h.output(typ, d)?
            };
            jsonb::check_string_len(s.len())?;
            Jv::String(s)
        }
    };
    if key_scalar {
        if let Jv::String(s) = &v {
            b.key(s.clone());
        }
    } else {
        b.value(v);
    }
    Ok(())
}

fn array_dim_to_jsonb(
    b: &mut Builder,
    dim: usize,
    a: &Array,
    idx: &mut usize,
    h: &dyn ToJsonHooks,
) -> Result<()> {
    b.begin_array();
    for _ in 1..=a.dims[dim] {
        if dim + 1 == a.dims.len() {
            datum_to_jsonb(b, a.items[*idx].as_ref(), a.elemtype, false, h)?;
            *idx += 1;
        } else {
            array_dim_to_jsonb(b, dim + 1, a, idx, h)?;
        }
    }
    b.end()
}

/// `to_jsonb(anyelement)`.
pub fn to_jsonb(d: &Datum, typ: crate::Oid, h: &dyn ToJsonHooks) -> Result<Jv> {
    let mut b = Builder::new(h.datetime().encoding);
    datum_to_jsonb(&mut b, Some(d), typ, false, h)?;
    Ok(b.into_result())
}

/// `jsonb_build_object_worker` (also `JSON_OBJECT(... RETURNING jsonb)`).
pub fn jsonb_build_object(
    a: &[AnyArg],
    absent_on_null: bool,
    unique_keys: bool,
    h: &dyn ToJsonHooks,
) -> Result<Jv> {
    if !a.len().is_multiple_of(2) {
        return Err(odd_args("jsonb_build_object()"));
    }
    let mut b = Builder::new(h.datetime().encoding);
    b.begin_object_with(unique_keys, absent_on_null);
    for (i, kv) in a.chunks(2).enumerate() {
        if kv[0].1.is_none() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "argument %d: key must not be null",
                (2 * i + 1) as i32
            ));
        }
        if absent_on_null && kv[1].1.is_none() && !unique_keys {
            continue;
        }
        datum_to_jsonb(&mut b, kv[0].1.as_ref(), kv[0].0, true, h)?;
        datum_to_jsonb(&mut b, kv[1].1.as_ref(), kv[1].0, false, h)?;
    }
    b.end()?;
    Ok(b.into_result())
}

/// `jsonb_build_array_worker`.
pub fn jsonb_build_array(a: &[AnyArg], absent_on_null: bool, h: &dyn ToJsonHooks) -> Result<Jv> {
    let mut b = Builder::new(h.datetime().encoding);
    b.begin_array();
    for (t, d) in a {
        if absent_on_null && d.is_none() {
            continue;
        }
        datum_to_jsonb(&mut b, d.as_ref(), *t, false, h)?;
    }
    b.end()?;
    Ok(b.into_result())
}

/// `jsonb_object` from the pairs.
pub fn jsonb_object_from(pairs: Vec<(String, Option<String>)>, enc: &str) -> Result<Jv> {
    let p = pairs
        .into_iter()
        .map(|(k, v)| (k, v.map_or(Jv::Null, Jv::String)))
        .collect();
    Ok(Jv::Object(jsonb::uniqueify(p, false, false, enc)?))
}

/// `jsonb_agg` / `jsonb_agg_strict` state.
#[derive(Clone)]
pub struct JsonbAgg {
    pub b: Builder,
    pub typ: crate::Oid,
    pub absent_on_null: bool,
}

impl JsonbAgg {
    pub fn new(typ: crate::Oid, absent_on_null: bool, enc: &'static str) -> JsonbAgg {
        let mut b = Builder::new(enc);
        b.begin_array();
        JsonbAgg {
            b,
            typ,
            absent_on_null,
        }
    }
    pub fn add(&mut self, d: Option<&Datum>, h: &dyn ToJsonHooks) -> Result<()> {
        if self.absent_on_null && d.is_none() {
            return Ok(());
        }
        datum_to_jsonb(&mut self.b, d, self.typ, false, h)
    }
    /// `jsonb_agg_finalfn` (the state stays usable, like a window frame).
    pub fn finish(&self) -> Result<Jv> {
        self.b.snapshot()
    }
}

/// `jsonb_object_agg` and variants state.
#[derive(Clone)]
pub struct JsonbObjectAgg {
    pub b: Builder,
    pub key_typ: crate::Oid,
    pub val_typ: crate::Oid,
    pub absent_on_null: bool,
    pub unique_keys: bool,
}

impl JsonbObjectAgg {
    pub fn new(
        key_typ: crate::Oid,
        val_typ: crate::Oid,
        absent_on_null: bool,
        unique_keys: bool,
        enc: &'static str,
    ) -> JsonbObjectAgg {
        let mut b = Builder::new(enc);
        b.begin_object_with(unique_keys, absent_on_null);
        JsonbObjectAgg {
            b,
            key_typ,
            val_typ,
            absent_on_null,
            unique_keys,
        }
    }
    pub fn add(&mut self, k: Option<&Datum>, v: Option<&Datum>, h: &dyn ToJsonHooks) -> Result<()> {
        let Some(k) = k else {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "field name must not be null"
            ));
        };
        if self.absent_on_null && v.is_none() && !self.unique_keys {
            return Ok(());
        }
        datum_to_jsonb(&mut self.b, Some(k), self.key_typ, true, h)?;
        datum_to_jsonb(&mut self.b, v, self.val_typ, false, h)
    }
    pub fn finish(&self) -> Result<Jv> {
        self.b.snapshot()
    }
}
