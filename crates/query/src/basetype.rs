//! `CREATE TYPE name (INPUT = ..., OUTPUT = ..., ...)`: a base type, from
//! typecmds.c `DefineType` and its `findType*Function` helpers (and the
//! `defGet*` helpers of define.c). The rows are written by
//! `catalog::basetype`.

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_be};
use crate::typecmds::{already_exists, conflicting, lookup_func, no_function, qualified_name};
use catalog::{BaseTypeDef, CatalogSnapshot};
use errors::{PgError, Result, args, error, report, sqlstate};
use parser::ast::{DefElem, DefineStmt, Node, TypeName};
use storage::Oid;

const BOOL: Oid = 16;
const BYTEA: Oid = 17;
const INT4: Oid = 23;
const OID: Oid = 26;
const CSTRING: Oid = 2275;
const CSTRING_ARRAY: Oid = 1263;
const INTERNAL: Oid = 2281;
const DEFAULT_COLLATION_OID: Oid = 100;

fn requires_parameter(d: &DefElem) -> PgError {
    error!(
        sqlstate::SYNTAX_ERROR,
        "%s requires a parameter",
        d.defname.as_str()
    )
}

/// `defGetString`.
pub(crate) fn def_get_string(d: &DefElem) -> Result<String> {
    match &d.arg {
        None => Err(requires_parameter(d)),
        Some(Node::Integer(i)) => Ok(i.to_string()),
        Some(Node::Float(s)) | Some(Node::String(s)) => Ok(s.clone()),
        Some(Node::Boolean(b)) => Ok(if *b { "true" } else { "false" }.into()),
        Some(Node::TypeName(t)) => Ok(t.names.join(".")),
        Some(_) => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a parameter",
            d.defname.as_str()
        )),
    }
}

/// `defGetBoolean`.
pub(crate) fn def_get_boolean(d: &DefElem) -> Result<bool> {
    let bad = || {
        error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value",
            d.defname.as_str()
        )
    };
    match &d.arg {
        None => Ok(true),
        Some(Node::Boolean(b)) => Ok(*b),
        Some(Node::Integer(0)) => Ok(false),
        Some(Node::Integer(1)) => Ok(true),
        Some(Node::Integer(_)) | Some(Node::Float(_)) => Err(bad()),
        _ => {
            let s = def_get_string(d)?;
            match s.to_ascii_lowercase().as_str() {
                "true" | "t" | "yes" | "y" | "on" | "1" => Ok(true),
                "false" | "f" | "no" | "n" | "off" | "0" => Ok(false),
                _ => Err(bad()),
            }
        }
    }
}

/// `defGetTypeLength`.
fn def_get_type_length(d: &DefElem) -> Result<i16> {
    match &d.arg {
        None => return Err(requires_parameter(d)),
        Some(Node::Integer(i)) => return Ok(*i as i16),
        Some(Node::Float(_)) => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "%s requires an integer value",
                d.defname.as_str()
            ));
        }
        _ => {}
    }
    let s = def_get_string(d)?;
    if s.eq_ignore_ascii_case("variable") {
        Ok(-1)
    } else {
        Err(error!(
            sqlstate::SYNTAX_ERROR,
            "invalid argument for %s: \"%s\"",
            d.defname.as_str(),
            s.as_str()
        ))
    }
}

/// `defGetTypeName`.
fn def_get_type_name(d: &DefElem) -> Result<TypeName> {
    match &d.arg {
        Some(Node::TypeName(t)) => Ok((**t).clone()),
        Some(Node::String(s)) => Ok(TypeName {
            names: vec![s.clone()],
            setof: false,
            pct_type: false,
            typmods: Vec::new(),
            array_bounds: Vec::new(),
            location: d.location,
        }),
        None => Err(requires_parameter(d)),
        Some(_) => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "argument of %s must be a type name",
            d.defname.as_str()
        )),
    }
}

fn name_list(names: &[String]) -> String {
    names.join(".")
}

fn warn_volatile(cx: &Cx, what: &'static str, id: &'static str, procname: &[String], p: Oid) {
    let _ = what;
    if cx.cat.proc(p).is_some_and(|p| p.provolatile == b'v') {
        cx.warnings.borrow_mut().push(PgError::new(
            errors::Severity::Warning,
            sqlstate::INVALID_OBJECT_DEFINITION,
            id,
            args![name_list(procname)],
        ));
    }
}

/// `findTypeInputFunction` (`input`) and `findTypeReceiveFunction`:
/// one argument of `first`, or three.
fn find_in_function(
    cx: &Cx,
    procname: &[String],
    typ: Oid,
    first: Oid,
    multiple: &'static str,
    ret: &'static str,
    volatile: &'static str,
) -> Result<Oid> {
    let a1 = [first];
    let a3 = [first, OID, INT4];
    let p1 = lookup_func(cx, procname, &a1);
    let p2 = lookup_func(cx, procname, &a3);
    let p = match (p1, p2) {
        (Some(_), Some(_)) => {
            return Err(PgError::new(
                errors::Severity::Error,
                sqlstate::AMBIGUOUS_FUNCTION,
                multiple,
                args![name_list(procname)],
            ));
        }
        (Some(p), None) | (None, Some(p)) => p,
        (None, None) => return Err(no_function(cx, procname, &a1)),
    };
    if cx.cat.proc(p).map(|p| p.prorettype) != Some(typ) {
        return Err(PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_OBJECT_DEFINITION,
            ret,
            args![name_list(procname), format_type_be(cx.cat, cx.sp, typ)],
        ));
    }
    warn_volatile(cx, "", volatile, procname, p);
    Ok(p)
}

/// A function of one argument `arg` returning `ret`.
fn find_function1(
    cx: &Cx,
    procname: &[String],
    arg: Oid,
    ret: Oid,
    bad_ret: Option<(&'static str, &'static str)>,
    volatile: Option<&'static str>,
) -> Result<Oid> {
    let a = [arg];
    let p = lookup_func(cx, procname, &a).ok_or_else(|| no_function(cx, procname, &a))?;
    if cx.cat.proc(p).map(|p| p.prorettype) != Some(ret) {
        let (id, tn) = bad_ret.unwrap();
        return Err(PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_OBJECT_DEFINITION,
            id,
            args![name_list(procname), tn],
        ));
    }
    if let Some(v) = volatile {
        warn_volatile(cx, "", v, procname, p);
    }
    Ok(p)
}

/// `DefineType` for a definition with parameters; `shell` is the shell
/// type's OID, if there is one.
pub(crate) fn define(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &DefineStmt,
    cat: &CatalogSnapshot,
    name: &str,
    ns: Oid,
    shell: Option<Oid>,
) -> Result<CatalogSnapshot> {
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to create a base type"
        ));
    }
    let Some(shell) = shell else {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "type \"%s\" does not exist", name
        )
        .hint(
            "Create the type as a shell type, then create its I/O functions, then do a full CREATE TYPE.",
            args![],
        ));
    };
    let _ = already_exists;
    let (mut like, mut len_el, mut input, mut output, mut receive, mut send) =
        (None, None, None, None, None, None);
    let (mut typmodin, mut typmodout, mut analyze, mut subscript) = (None, None, None, None);
    let (mut category, mut preferred, mut delimiter, mut element, mut default) =
        (None, None, None, None, None);
    let (mut byval, mut alignment, mut storage, mut collatable) = (None, None, None, None);
    for el in &d.definition {
        let slot = match el.defname.as_str() {
            "like" => &mut like,
            "internallength" => &mut len_el,
            "input" => &mut input,
            "output" => &mut output,
            "receive" => &mut receive,
            "send" => &mut send,
            "typmod_in" => &mut typmodin,
            "typmod_out" => &mut typmodout,
            "analyze" | "analyse" => &mut analyze,
            "subscript" => &mut subscript,
            "category" => &mut category,
            "preferred" => &mut preferred,
            "delimiter" => &mut delimiter,
            "element" => &mut element,
            "default" => &mut default,
            "passedbyvalue" => &mut byval,
            "alignment" => &mut alignment,
            "storage" => &mut storage,
            "collatable" => &mut collatable,
            other => {
                // WARNING, not ERROR, for historical backwards-compatibility
                cx.warnings.borrow_mut().push(cx.pos(
                    report!(
                        Warning,
                        sqlstate::SYNTAX_ERROR,
                        "type attribute \"%s\" not recognized",
                        other
                    ),
                    el.location,
                ));
                continue;
            }
        };
        if slot.is_some() {
            return Err(conflicting(cx, el));
        }
        *slot = Some(el);
    }

    let mut len: i16 = -1;
    let mut by_value = false;
    let mut align = b'i';
    let mut stor = b'p';
    if let Some(el) = like {
        let t = def_get_type_name(el)?;
        let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
        let id = cat
            .typename_type_id(cx.sp, &names, !t.array_bounds.is_empty())
            .map_err(|e| cx.pos(e, t.location))?;
        let lt = cat.typ(id).unwrap();
        len = lt.typlen;
        by_value = lt.typbyval;
        align = lt.typalign;
        stor = lt.typstorage;
    }
    if let Some(el) = len_el {
        len = def_get_type_length(el)?;
    }
    let names = |el: Option<&DefElem>| el.map(qualified_name).transpose();
    let (input_n, output_n, receive_n, send_n) =
        (names(input)?, names(output)?, names(receive)?, names(send)?);
    let (typmodin_n, typmodout_n, analyze_n, subscript_n) = (
        names(typmodin)?,
        names(typmodout)?,
        names(analyze)?,
        names(subscript)?,
    );
    let mut cat_byte = b'U';
    if let Some(el) = category {
        let p = def_get_string(el)?;
        let c = p.bytes().next().unwrap_or(0);
        if !(32..=126).contains(&c) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid type category \"%s\": must be simple ASCII",
                p.as_str()
            ));
        }
        cat_byte = c;
    }
    let preferred = preferred.map(def_get_boolean).transpose()?.unwrap_or(false);
    let delim = match delimiter {
        Some(el) => def_get_string(el)?.bytes().next().unwrap_or(0),
        None => b',',
    };
    let mut elem = 0;
    if let Some(el) = element {
        let t = def_get_type_name(el)?;
        let ns_: Vec<&str> = t.names.iter().map(String::as_str).collect();
        elem = cat.typename_type_id(cx.sp, &ns_, !t.array_bounds.is_empty())?;
        if cat.typ(elem).is_some_and(|t| t.typtype == b'p') {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "array element type cannot be %s",
                format_type_be(cat, cx.sp, elem)
            ));
        }
    }
    let default_value = default.map(def_get_string).transpose()?;
    if let Some(el) = byval {
        by_value = def_get_boolean(el)?;
    }
    if let Some(el) = alignment {
        let a = def_get_string(el)?.to_ascii_lowercase();
        align = match a.as_str() {
            "double" | "float8" | "pg_catalog.float8" => b'd',
            "int4" | "pg_catalog.int4" => b'i',
            "int2" | "pg_catalog.int2" => b's',
            "char" | "pg_catalog.bpchar" => b'c',
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "alignment \"%s\" not recognized",
                    def_get_string(el)?
                ));
            }
        };
    }
    if let Some(el) = storage {
        let a = def_get_string(el)?;
        stor = match a.to_ascii_lowercase().as_str() {
            "plain" => b'p',
            "external" => b'e',
            "extended" => b'x',
            "main" => b'm',
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "storage \"%s\" not recognized",
                    a.as_str()
                ));
            }
        };
    }
    let collation = match collatable {
        Some(el) if def_get_boolean(el)? => DEFAULT_COLLATION_OID,
        _ => 0,
    };

    let Some(input_n) = input_n else {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "type input function must be specified"
        ));
    };
    let Some(output_n) = output_n else {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "type output function must be specified"
        ));
    };
    if typmodin_n.is_none() && typmodout_n.is_some() {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "type modifier output function is useless without a type modifier input function"
        ));
    }

    let input_oid = find_in_function(
        cx,
        &input_n,
        shell,
        CSTRING,
        "type input function %s has multiple matches",
        "type input function %s must return type %s",
        "type input function %s should not be volatile",
    )?;
    let output_oid = find_function1(
        cx,
        &output_n,
        shell,
        CSTRING,
        Some(("type output function %s must return type %s", "cstring")),
        Some("type output function %s should not be volatile"),
    )?;
    let receive_oid = match &receive_n {
        Some(n) => find_in_function(
            cx,
            n,
            shell,
            INTERNAL,
            "type receive function %s has multiple matches",
            "type receive function %s must return type %s",
            "type receive function %s should not be volatile",
        )?,
        None => 0,
    };
    let send_oid = match &send_n {
        Some(n) => find_function1(
            cx,
            n,
            shell,
            BYTEA,
            Some(("type send function %s must return type %s", "bytea")),
            Some("type send function %s should not be volatile"),
        )?,
        None => 0,
    };
    let typmodin_oid = match &typmodin_n {
        Some(n) => find_function1(
            cx,
            n,
            CSTRING_ARRAY,
            INT4,
            Some(("typmod_in function %s must return type %s", "integer")),
            Some("type modifier input function %s should not be volatile"),
        )?,
        None => 0,
    };
    let typmodout_oid = match &typmodout_n {
        Some(n) => find_function1(
            cx,
            n,
            INT4,
            CSTRING,
            Some(("typmod_out function %s must return type %s", "cstring")),
            Some("type modifier output function %s should not be volatile"),
        )?,
        None => 0,
    };
    let analyze_oid = match &analyze_n {
        Some(n) => find_function1(
            cx,
            n,
            INTERNAL,
            BOOL,
            Some(("type analyze function %s must return type %s", "boolean")),
            None,
        )?,
        None => 0,
    };
    let mut subscript_oid = match &subscript_n {
        Some(n) => find_function1(
            cx,
            n,
            INTERNAL,
            INTERNAL,
            Some((
                "type subscripting function %s must return type %s",
                "internal",
            )),
            None,
        )?,
        None => 0,
    };
    if subscript_n.is_none() && elem != 0 {
        if len > 0 && !by_value && cat.typ(elem).is_some_and(|t| t.typlen > 0) {
            subscript_oid = cat
                .procs_named("raw_array_subscript_handler")
                .find(|p| p.pronamespace == catalog::PG_CATALOG_NAMESPACE)
                .map_or(0, |p| p.oid);
        } else {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "element type cannot be specified without a subscripting function"
            ));
        }
    }

    let def = BaseTypeDef {
        name: name.to_string(),
        namespace: ns,
        owner: ctx.role,
        len,
        byval: by_value,
        category: cat_byte,
        preferred,
        delimiter: delim,
        input: input_oid,
        output: output_oid,
        receive: receive_oid,
        send: send_oid,
        typmodin: typmodin_oid,
        typmodout: typmodout_oid,
        analyze: analyze_oid,
        subscript: subscript_oid,
        elem,
        default: default_value,
        align,
        storage: stor,
        collation,
    };
    Ok(cat.create_base_type(ctx.xact, shell, &def)?.1)
}

/// `AlterType` (typecmds.c): `ALTER TYPE name SET (storage = ..., send =
/// ..., ...)` on a base type.
pub(crate) fn alter_type(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &parser::ast::AlterTypeStmt,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let names: Vec<&str> = s.type_name.iter().map(String::as_str).collect();
    let typ = cat.typename_type_id(cx.sp, &names, false)?;
    let t = cat.typ(typ).unwrap();
    let mut p = catalog::TypeParams::default();
    let mut require_super = false;
    for d in &s.options {
        match d.defname.as_str() {
            "storage" => {
                let a = def_get_string(d)?;
                let a = a.to_ascii_lowercase();
                let stor = match a.as_str() {
                    "plain" => b'p',
                    "external" => b'e',
                    "extended" => b'x',
                    "main" => b'm',
                    _ => {
                        return Err(error!(
                            sqlstate::INVALID_PARAMETER_VALUE,
                            "storage \"%s\" not recognized", &a
                        ));
                    }
                };
                if stor != b'p' && t.typlen != -1 {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "fixed-size types must have storage PLAIN"
                    ));
                }
                if stor != b'p' && t.typstorage == b'p' {
                    require_super = true;
                } else if stor == b'p' && t.typstorage != b'p' {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "cannot change type's storage to PLAIN"
                    ));
                }
                p.storage = Some(stor);
            }
            "receive" => {
                p.receive = Some(match d.arg {
                    Some(_) => find_in_function(
                        cx,
                        &qualified_name(d)?,
                        typ,
                        INTERNAL,
                        "type receive function %s has multiple matches",
                        "type receive function %s must return type %s",
                        "type receive function %s should not be volatile",
                    )?,
                    None => 0,
                });
                require_super = true;
            }
            "send" => {
                p.send = Some(match d.arg {
                    Some(_) => find_function1(
                        cx,
                        &qualified_name(d)?,
                        typ,
                        BYTEA,
                        Some(("type send function %s must return type %s", "bytea")),
                        Some("type send function %s should not be volatile"),
                    )?,
                    None => 0,
                });
                require_super = true;
            }
            "typmod_in" => {
                p.typmodin = Some(match d.arg {
                    Some(_) => find_function1(
                        cx,
                        &qualified_name(d)?,
                        CSTRING_ARRAY,
                        INT4,
                        Some(("typmod_in function %s must return type %s", "integer")),
                        Some("type modifier input function %s should not be volatile"),
                    )?,
                    None => 0,
                });
                require_super = true;
            }
            "typmod_out" => {
                p.typmodout = Some(match d.arg {
                    Some(_) => find_function1(
                        cx,
                        &qualified_name(d)?,
                        INT4,
                        CSTRING,
                        Some(("typmod_out function %s must return type %s", "cstring")),
                        Some("type modifier output function %s should not be volatile"),
                    )?,
                    None => 0,
                });
                require_super = true;
            }
            "analyze" => {
                p.analyze = Some(match d.arg {
                    Some(_) => find_function1(
                        cx,
                        &qualified_name(d)?,
                        INTERNAL,
                        BOOL,
                        Some(("type analyze function %s must return type %s", "boolean")),
                        None,
                    )?,
                    None => 0,
                });
                require_super = true;
            }
            "subscript" => {
                p.subscript = Some(match d.arg {
                    Some(_) => find_function1(
                        cx,
                        &qualified_name(d)?,
                        INTERNAL,
                        INTERNAL,
                        Some((
                            "type subscripting function %s must return type %s",
                            "internal",
                        )),
                        None,
                    )?,
                    None => 0,
                });
                require_super = true;
            }
            "input" | "output" | "internallength" | "passedbyvalue" | "alignment" | "like"
            | "category" | "preferred" | "default" | "element" | "delimiter" | "collatable" => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "type attribute \"%s\" cannot be changed",
                    d.defname.as_str()
                ));
            }
            other => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "type attribute \"%s\" not recognized", other
                ));
            }
        }
    }
    if require_super {
        if !ctx.superuser {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be superuser to alter a type"
            ));
        }
    } else if !crate::aclchk::owns(ctx, t.typowner) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of type %s",
            cx.format_type(typ)
        ));
    }
    if t.typtype != b'b' || cat.element_type(typ) != 0 {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "%s is not a base type",
            cx.format_type(typ)
        ));
    }
    cat.alter_base_type(ctx.xact, typ, &p)
}
