//! The string pieces of SQL/JSON deparsing shared by ruleutils and EXPLAIN
//! (`get_json_format`, `get_json_returning`, `get_json_constructor_options`
//! of utils/adt/ruleutils.c).

use crate::nodes::{JsonConstructorExpr, JsonCtorType, JsonReturning};
use parser::ast::{JsonEncoding, JsonFormat, JsonFormatType, JsonValueType};

pub fn format(f: &JsonFormat) -> String {
    let mut s = match f.format_type {
        JsonFormatType::Default => return String::new(),
        JsonFormatType::Jsonb => " FORMAT JSONB".to_string(),
        JsonFormatType::Json => " FORMAT JSON".to_string(),
    };
    match f.encoding {
        JsonEncoding::Default => {}
        JsonEncoding::Utf16 => s.push_str(" ENCODING UTF16"),
        JsonEncoding::Utf32 => s.push_str(" ENCODING UTF32"),
        JsonEncoding::Utf8 => s.push_str(" ENCODING UTF8"),
    }
    s
}

/// `get_json_returning`; `typename` is the type with its modifier.
pub fn returning(r: &JsonReturning, typename: &str, json_format_by_default: bool) -> String {
    if r.typid == 0 {
        return String::new();
    }
    let by_default = if r.typid == types::typoid::JSONB {
        JsonFormatType::Jsonb
    } else {
        JsonFormatType::Json
    };
    let mut s = format!(" RETURNING {typename}");
    if !json_format_by_default || r.format.format_type != by_default {
        s.push_str(&format(&r.format));
    }
    s
}

/// `get_json_constructor_options`.
pub fn ctor_options(c: &JsonConstructorExpr, typename: &str) -> String {
    use JsonCtorType::*;
    let mut s = String::new();
    if c.absent_on_null {
        if matches!(c.ctype, Object | ObjectAgg) {
            s.push_str(" ABSENT ON NULL");
        }
    } else if matches!(c.ctype, Array | ArrayAgg) {
        s.push_str(" NULL ON NULL");
    }
    if c.unique {
        s.push_str(" WITH UNIQUE KEYS");
    }
    if !matches!(c.ctype, Parse | Scalar) {
        s.push_str(&returning(&c.returning, typename, true));
    }
    s
}

pub fn ctor_name(t: JsonCtorType) -> &'static str {
    match t {
        JsonCtorType::Object => "JSON_OBJECT",
        JsonCtorType::Array => "JSON_ARRAY",
        JsonCtorType::ObjectAgg => "JSON_OBJECTAGG",
        JsonCtorType::ArrayAgg => "JSON_ARRAYAGG",
        JsonCtorType::Parse => "JSON",
        JsonCtorType::Scalar => "JSON_SCALAR",
        JsonCtorType::Serialize => "JSON_SERIALIZE",
        JsonCtorType::ArrayQuery => "JSON_ARRAY",
    }
}

/// The ` IS JSON ...` tail of a predicate.
pub fn is_json_suffix(t: JsonValueType, unique: bool) -> String {
    let mut s = String::from(" IS JSON");
    s.push_str(match t {
        JsonValueType::Scalar => " SCALAR",
        JsonValueType::Array => " ARRAY",
        JsonValueType::Object => " OBJECT",
        JsonValueType::Any => "",
    });
    if unique {
        s.push_str(" WITH UNIQUE KEYS");
    }
    s
}

/// The part of `get_json_expr_options` before the behaviors.
pub fn expr_options(j: &crate::nodes::JsonExpr) -> String {
    use parser::ast::{JsonExprOp, JsonWrapper};
    let mut s = String::new();
    if j.op == JsonExprOp::Query {
        s.push_str(match j.wrapper {
            JsonWrapper::Conditional => " WITH CONDITIONAL WRAPPER",
            JsonWrapper::Unconditional => " WITH UNCONDITIONAL WRAPPER",
            _ => " WITHOUT WRAPPER",
        });
        s.push_str(if j.omit_quotes {
            " OMIT QUOTES"
        } else {
            " KEEP QUOTES"
        });
    }
    s
}

/// `get_json_behavior`'s name (the DEFAULT expression follows it).
pub fn behavior_name(b: parser::ast::JsonBehaviorType) -> &'static str {
    use parser::ast::JsonBehaviorType::*;
    match b {
        Null => " NULL",
        Error => " ERROR",
        Empty => " EMPTY",
        True => " TRUE",
        False => " FALSE",
        Unknown => " UNKNOWN",
        EmptyArray => " EMPTY ARRAY",
        EmptyObject => " EMPTY OBJECT",
        Default => " DEFAULT ",
    }
}

pub fn op_name(op: parser::ast::JsonExprOp) -> &'static str {
    use parser::ast::JsonExprOp::*;
    match op {
        Exists => "JSON_EXISTS(",
        Query => "JSON_QUERY(",
        _ => "JSON_VALUE(",
    }
}
