//! The `reg*` types' input and the `to_reg*` functions, plus the output of
//! `regprocedure`, `regoper`, `regoperator` and `regdatabase`; matches
//! src/backend/utils/adt/regproc.c (the other outputs are in `typeio`).

use super::funcs::{FnCx, Native};
use super::typeio::{IoCx, oid::*, qualified_name_list};
use catalog::FuncOpts;
use errors::{PgError, Result, error, sqlstate};
use storage::Oid;
use types::Datum;

/// `FUNC_MAX_ARGS`.
const FUNC_MAX_ARGS: usize = 100;

/// `parseNumericOid`: all digits, through `oidin`.
fn numeric_oid(s: &str) -> Option<Result<Oid>> {
    (s.as_bytes().first().is_some_and(u8::is_ascii_digit) && s.bytes().all(|c| c.is_ascii_digit()))
        .then(|| types::oidin(s))
}

/// `parseDashOrOid`.
fn dash_or_oid(s: &str) -> Option<Result<Oid>> {
    if s == "-" {
        return Some(Ok(0));
    }
    numeric_oid(s)
}

fn refs(names: &[String]) -> Vec<&str> {
    names.iter().map(String::as_str).collect()
}

fn scanner_isspace(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c')
}

/// `parseNameAndArgTypes`: `name(type, ...)`.
fn parse_name_and_arg_types(
    cx: &IoCx,
    string: &str,
    allow_none: bool,
) -> Result<(Vec<String>, Vec<Oid>)> {
    let b = string.as_bytes();
    let mut in_quote = false;
    let mut ptr = 0;
    while ptr < b.len() {
        if b[ptr] == b'"' {
            in_quote = !in_quote;
        } else if b[ptr] == b'(' && !in_quote {
            break;
        }
        ptr += 1;
    }
    if ptr >= b.len() {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "expected a left parenthesis"
        ));
    }
    let names = qualified_name_list(&string[..ptr], cx.cat.encoding())?;
    // the last non-space character must be the closing parenthesis
    let mut ptr2 = b.len();
    loop {
        ptr2 -= 1;
        if ptr2 <= ptr || !scanner_isspace(b[ptr2]) {
            break;
        }
    }
    if b[ptr2] != b')' {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "expected a right parenthesis"
        ));
    }
    let end = ptr2;
    ptr += 1;
    let mut argtypes = Vec::new();
    let mut had_comma = false;
    loop {
        while ptr < end && scanner_isspace(b[ptr]) {
            ptr += 1;
        }
        if ptr >= end {
            if had_comma {
                return Err(error!(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "expected a type name"
                ));
            }
            break;
        }
        let start = ptr;
        in_quote = false;
        let mut paren_count = 0i32;
        while ptr < end {
            let c = b[ptr];
            if c == b'"' {
                in_quote = !in_quote;
            } else if c == b',' && !in_quote && paren_count == 0 {
                break;
            } else if !in_quote {
                match c {
                    b'(' | b'[' => paren_count += 1,
                    b')' | b']' => paren_count -= 1,
                    _ => {}
                }
            }
            ptr += 1;
        }
        if in_quote || paren_count != 0 {
            return Err(error!(
                sqlstate::INVALID_TEXT_REPRESENTATION,
                "improper type name"
            ));
        }
        let mut stop = ptr;
        had_comma = ptr < end && b[ptr] == b',';
        if had_comma {
            ptr += 1;
        }
        while stop > start && scanner_isspace(b[stop - 1]) {
            stop -= 1;
        }
        let typename = &string[start..stop];
        let typeid = if allow_none && typename.eq_ignore_ascii_case("none") {
            0
        } else {
            crate::analyze::parse_type_string(cx.cat, cx.sp, typename)?.0
        };
        if argtypes.len() >= FUNC_MAX_ARGS {
            return Err(error!(sqlstate::TOO_MANY_ARGUMENTS, "too many arguments"));
        }
        argtypes.push(typeid);
    }
    Ok((names, argtypes))
}

/// Errors `to_reg*` turns into NULL: stock's `ereturn` sites (other errors,
/// like "improper qualified name" and permission failures, still raise).
pub(super) fn is_soft(e: &PgError) -> bool {
    use sqlstate::*;
    let c = e.code;
    (c == SYNTAX_ERROR && e.message.id.starts_with("invalid type name"))
        || [
            INVALID_NAME,
            INVALID_TEXT_REPRESENTATION,
            UNDEFINED_OBJECT,
            UNDEFINED_SCHEMA,
            UNDEFINED_TABLE,
            UNDEFINED_FUNCTION,
            AMBIGUOUS_FUNCTION,
            UNDEFINED_PARAMETER,
            TOO_MANY_ARGUMENTS,
            NUMERIC_VALUE_OUT_OF_RANGE,
        ]
        .contains(&c)
}

/// Whether `typ` is one of the types [`input`] reads.
pub(super) fn is_reg_type(typ: Oid) -> bool {
    matches!(
        typ,
        REGPROC
            | REGPROCEDURE
            | REGOPER
            | REGOPERATOR
            | REGCLASS
            | REGTYPE
            | REGCOLLATION
            | REGCONFIG
            | REGDICTIONARY
            | REGROLE
            | REGNAMESPACE
            | REGDATABASE
    )
}

/// The input function of reg type `typ` for `s`.
pub fn input(cx: &IoCx, typ: Oid, s: &str) -> Result<Oid> {
    let cat = cx.cat;
    let sp = cx.sp;
    match typ {
        REGPROC => {
            if let Some(r) = dash_or_oid(s) {
                return r;
            }
            let names = qualified_name_list(s, cat.encoding())?;
            let opts = FuncOpts {
                missing_ok: true,
                ..Default::default()
            };
            let (c, _) = cat.func_candidates(sp, &refs(&names), None, opts)?;
            match c.as_slice() {
                [] => Err(error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "function \"%s\" does not exist", s
                )),
                [one] => Ok(one.oid),
                _ => Err(error!(
                    sqlstate::AMBIGUOUS_FUNCTION,
                    "more than one function named \"%s\"", s
                )),
            }
        }
        REGPROCEDURE => {
            if let Some(r) = dash_or_oid(s) {
                return r;
            }
            let (names, argtypes) = parse_name_and_arg_types(cx, s, false)?;
            let opts = FuncOpts {
                missing_ok: true,
                ..Default::default()
            };
            let (c, _) = cat.func_candidates(sp, &refs(&names), Some(argtypes.len()), opts)?;
            c.iter()
                .find(|c| c.args == argtypes)
                .map(|c| c.oid)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "function \"%s\" does not exist", s
                    )
                })
        }
        REGOPER => {
            if let Some(r) = numeric_oid(s) {
                return r;
            }
            let names = qualified_name_list(s, cat.encoding())?;
            let (c, _) = cat.oper_candidates(sp, &refs(&names), None, true)?;
            match c.as_slice() {
                [] => Err(error!(
                    sqlstate::UNDEFINED_FUNCTION,
                    "operator does not exist: %s", s
                )),
                [one] => Ok(one.oid),
                _ => Err(error!(
                    sqlstate::AMBIGUOUS_FUNCTION,
                    "more than one operator named %s", s
                )),
            }
        }
        REGOPERATOR => {
            if let Some(r) = numeric_oid(s) {
                return r;
            }
            let (names, a) = parse_name_and_arg_types(cx, s, true)?;
            if a.len() == 1 {
                return Err(
                    error!(sqlstate::UNDEFINED_PARAMETER, "missing argument").hint(
                        "Use NONE to denote the missing argument of a unary operator.",
                        vec![],
                    ),
                );
            }
            if a.len() != 2 {
                return Err(error!(sqlstate::TOO_MANY_ARGUMENTS, "too many arguments")
                    .hint("Provide two argument types for operator.", vec![]));
            }
            cat.oper_get_oprid(sp, &refs(&names), a[0], a[1])?
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "operator does not exist: %s", s
                    )
                })
        }
        REGCLASS => super::typeio::regclassin(cx, s),
        REGTYPE => {
            if let Some(r) = dash_or_oid(s) {
                return r;
            }
            crate::analyze::parse_type_string(cat, sp, s).map(|t| t.0)
        }
        REGCOLLATION => {
            if let Some(r) = dash_or_oid(s) {
                return r;
            }
            let names = qualified_name_list(s, cat.encoding())?;
            let enc = cat.database(cat.db.oid).map_or(6, |d| d.encoding);
            let find = |nsp: Oid, n: &str| {
                cat.collation_by_name(n, enc, nsp)
                    .or_else(|| cat.collation_by_name(n, -1, nsp))
                    .map(|c| c.oid)
            };
            let r = refs(&names);
            let (schema, n) = cat.deconstruct_qualified_name(&r)?;
            let found = match schema {
                Some(sc) => cat
                    .lookup_explicit_namespace(sp, sc, true)?
                    .and_then(|nsp| find(nsp, n)),
                None => sp.path.iter().find_map(|&nsp| find(nsp, n)),
            };
            found.ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "collation \"%s\" for encoding \"%s\" does not exist",
                    names.join("."),
                    catalog::encoding_name(enc)
                )
            })
        }
        REGCONFIG | REGDICTIONARY => super::typeio::regtsin(cx, typ, s),
        REGROLE | REGNAMESPACE | REGDATABASE => {
            if let Some(r) = dash_or_oid(s) {
                return r;
            }
            let names = qualified_name_list(s, cx.cat.encoding())?;
            let [n] = names.as_slice() else {
                return Err(error!(sqlstate::INVALID_NAME, "invalid name syntax"));
            };
            let found = match typ {
                REGROLE => cat.authid_by_name(n).map(|a| a.oid),
                REGNAMESPACE => cat.namespace_by_name(n).map(|a| a.oid),
                _ => cat.database_by_name(n).map(|a| a.oid),
            };
            found.ok_or_else(|| match typ {
                REGROLE => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "role \"%s\" does not exist",
                    n.as_str()
                ),
                REGNAMESPACE => error!(
                    sqlstate::UNDEFINED_SCHEMA,
                    "schema \"%s\" does not exist",
                    n.as_str()
                ),
                _ => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "database \"%s\" does not exist",
                    n.as_str()
                ),
            })
        }
        _ => unreachable!("not a reg type"),
    }
}

fn quote(s: &str) -> String {
    guc::quote_identifier(s, false)
}

/// `FunctionIsVisible`: found first by name and argument types.
fn function_is_visible(cx: &IoCx, p: &catalog::PgProc) -> bool {
    cx.sp
        .path
        .iter()
        .filter(|&&n| {
            // FunctionIsVisible does not look in the temp namespace
            Some(n) != cx.sp.temp
                && !cx
                    .cat
                    .namespace(n)
                    .is_some_and(|s| s.nspname.starts_with("pg_temp_"))
        })
        .find_map(|&n| cx.cat.proc_by_signature(&p.proname, &p.proargtypes, n))
        .is_some_and(|f| f.oid == p.oid)
}

/// `OperatorIsVisible`.
fn operator_is_visible(cx: &IoCx, o: &catalog::PgOperator) -> bool {
    cx.sp
        .path
        .iter()
        .filter(|&&n| Some(n) != cx.sp.temp)
        .find_map(|&n| cx.cat.oper_by_key(&o.oprname, o.oprleft, o.oprright, n))
        .is_some_and(|f| f.oid == o.oid)
}

/// `format_procedure`: `name(argtypes)`, the name qualified if the
/// function isn't visible.
pub fn format_procedure(cx: &IoCx, oid: Oid) -> String {
    let Some(p) = cx.cat.proc(oid) else {
        return oid.to_string();
    };
    let visible = function_is_visible(cx, p);
    let name = if visible {
        quote(&p.proname)
    } else {
        let nsp = cx
            .cat
            .namespace(p.pronamespace)
            .map_or("", |n| n.nspname.as_str());
        format!("{}.{}", quote(nsp), quote(&p.proname))
    };
    let args: Vec<String> = (p.proargtypes.iter())
        .map(|&t| crate::analyze::format_type_be(cx.cat, cx.sp, t))
        .collect();
    format!("{name}({})", args.join(","))
}

/// `format_operator`: `name(left,right)`, qualified if not visible.
pub fn format_operator(cx: &IoCx, oid: Oid) -> String {
    let Some(o) = cx.cat.oper(oid) else {
        return oid.to_string();
    };
    let visible = operator_is_visible(cx, o);
    let mut s = String::new();
    if !visible {
        let nsp = cx
            .cat
            .namespace(o.oprnamespace)
            .map_or("", |n| n.nspname.as_str());
        s = format!("{}.", quote(nsp));
    }
    let ty = |t: Oid| match t {
        0 => "NONE".to_string(),
        t => crate::analyze::format_type_be(cx.cat, cx.sp, t),
    };
    format!("{s}{}({},{})", o.oprname, ty(o.oprleft), ty(o.oprright))
}

/// `regoperout`.
fn regoperout(cx: &IoCx, oid: Oid) -> String {
    if oid == 0 {
        return "0".into();
    }
    let Some(o) = cx.cat.oper(oid) else {
        return oid.to_string();
    };
    let unique = cx
        .cat
        .oper_candidates(cx.sp, &[o.oprname.as_str()], None, false)
        .is_ok_and(|(c, _)| c.len() == 1 && c[0].oid == oid);
    if unique {
        return o.oprname.clone();
    }
    let nsp = cx
        .cat
        .namespace(o.oprnamespace)
        .map_or("", |n| n.nspname.as_str());
    format!("{}.{}", quote(nsp), o.oprname)
}

/// The output of the reg types this module owns; `None` for the others.
pub fn output(cx: &IoCx, typ: Oid, oid: Oid) -> Option<String> {
    Some(match typ {
        REGPROCEDURE if oid == 0 => "-".into(),
        REGPROCEDURE => format_procedure(cx, oid),
        REGOPER => regoperout(cx, oid),
        REGOPERATOR if oid == 0 => "0".into(),
        REGOPERATOR => format_operator(cx, oid),
        REGDATABASE if oid == 0 => "-".into(),
        REGDATABASE => match cx.cat.database(oid) {
            Some(d) => quote(&d.datname),
            None => oid.to_string(),
        },
        _ => return None,
    })
}

fn text(d: &Option<Datum>) -> String {
    String::from_utf8_lossy(d.as_ref().unwrap().as_bytes()).into_owned()
}

/// `to_reg*`: the reg value of text `a[0]`, NULL where input would fail softly.
fn to_reg(cx: &FnCx, a: &[Option<Datum>], typ: Oid) -> Result<Option<Datum>> {
    if a[0].is_none() {
        return Ok(None);
    }
    match input(cx.io, typ, &text(&a[0])) {
        Ok(o) => Ok(Some(Datum::from_oid(o))),
        Err(e) if is_soft(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::Scalar;
    macro_rules! reg {
        ($t:expr) => {
            Scalar(|cx, a| to_reg(cx, a, $t))
        };
    }
    Some(match prosrc {
        "to_regproc" => reg!(REGPROC),
        "to_regprocedure" => reg!(REGPROCEDURE),
        "to_regoper" => reg!(REGOPER),
        "to_regoperator" => reg!(REGOPERATOR),
        "to_regclass" => reg!(REGCLASS),
        "to_regtype" => reg!(REGTYPE),
        "to_regcollation" => reg!(REGCOLLATION),
        "to_regrole" => reg!(REGROLE),
        "to_regnamespace" => reg!(REGNAMESPACE),
        "to_regdatabase" => reg!(REGDATABASE),
        // namespace.c: found first by its unqualified name (and arguments)
        "pg_function_is_visible" => Scalar(|cx, a| {
            let p = a[0].as_ref().and_then(|d| cx.io.cat.proc(d.as_oid()));
            Ok(p.map(|p| Datum::from_bool(function_is_visible(cx.io, p))))
        }),
        "pg_operator_is_visible" => Scalar(|cx, a| {
            let o = a[0].as_ref().and_then(|d| cx.io.cat.oper(d.as_oid()));
            Ok(o.map(|o| Datum::from_bool(operator_is_visible(cx.io, o))))
        }),
        "pg_type_is_visible" => Scalar(|cx, a| {
            let t = a[0].as_ref().and_then(|d| cx.io.cat.typ(d.as_oid()));
            Ok(t.map(|t| {
                let found = cx.io.cat.typename_get_typid(cx.io.sp, &t.typname);
                Datum::from_bool(found == Some(t.oid))
            }))
        }),
        "to_regtypemod" => Scalar(|cx, a| {
            if a[0].is_none() {
                return Ok(None);
            }
            match crate::analyze::parse_type_string(cx.io.cat, cx.io.sp, &text(&a[0])) {
                Ok((_, m)) => Ok(Some(Datum::from_i32(m))),
                Err(e) if is_soft(&e) => Ok(None),
                Err(e) => Err(e),
            }
        }),
        _ => return None,
    })
}
