//! `pg_identify_object`, `pg_identify_object_as_address`,
//! `pg_get_object_address` and `pg_get_acl`
//! (src/backend/catalog/objectaddress.c), over [`crate::objaddr`].

use crate::analyze::{Cx, format_type_be, parse_type_string};
use crate::objaddr::{
    Ident, PG_ATTRDEF, PG_CAST, PG_CONSTRAINT, PG_REWRITE_RELID, identify, type_description,
};
use catalog::{CatalogSnapshot, SearchPath};
use errors::{Result, error, sqlstate};
use parser::ast::{ObjectType, ObjectWithArgs, TypeName};
use storage::{Oid, Transaction};
use types::Datum;

fn text(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(types::textin(s)))
}

fn text_array(v: &[String]) -> Option<Datum> {
    let e: Vec<Datum> = v
        .iter()
        .map(|s| Datum::from_bytes(types::textin(s)))
        .collect();
    Some(catalog::make_array(25, 1, &e, -1, b'i'))
}

/// A text[] argument's items (NULL elements kept).
fn elems(d: &Option<Datum>) -> Vec<Option<String>> {
    let Some(d) = d else { return Vec::new() };
    catalog::array_elems(d.as_bytes(), -1, b'i')
        .unwrap_or_default()
        .into_iter()
        .map(|e| e.map(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
        .collect()
}

/// [`identify`] plus the classes whose rows need a transaction to read
/// (tablespaces, large objects).
fn identify_x(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    x: Option<&Transaction>,
    a: (Oid, Oid, i32),
) -> Option<Ident> {
    match a.0 {
        catalog::PG_TABLESPACE_RELID => {
            let n = cat.tablespace_name(x?, a.1).ok()??;
            Some(Ident {
                type_desc: "tablespace".into(),
                identity: guc::quote_identifier(&n, false),
                names: vec![n.clone()],
                name: Some(n),
                ..Default::default()
            })
        }
        catalog::PG_LARGEOBJECT => {
            let x = x?;
            cat.lo_meta(x, &x.snapshot(), a.1).ok()??;
            Some(Ident {
                type_desc: "large object".into(),
                identity: a.1.to_string(),
                names: vec![a.1.to_string()],
                ..Default::default()
            })
        }
        _ => identify(cat, temp, a),
    }
}

/// Whether `getObjectDescription(.., missing_ok)` has a description: the
/// object exists (or is of a class we can't look up).
pub(crate) fn exists(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    x: Option<&Transaction>,
    a: (Oid, Oid, i32),
) -> bool {
    const PG_AUTH_MEMBERS: Oid = 1261;
    identify_x(cat, temp, x, a).is_some()
        || type_description(cat, temp, a).is_none()
        || (a.0 == PG_AUTH_MEMBERS && cat.rows.auth_members.iter().any(|m| m.oid == a.1))
}

/// `getObjectDescription` for the classes whose rows need a transaction.
pub(crate) fn describe_x(
    cat: &CatalogSnapshot,
    x: Option<&Transaction>,
    a: (Oid, Oid, i32),
) -> Option<String> {
    match a.0 {
        catalog::PG_TABLESPACE_RELID => Some(format!(
            "tablespace {}",
            cat.tablespace_name(x?, a.1).ok()??
        )),
        catalog::PG_LARGEOBJECT => {
            identify_x(cat, None, x, a)?;
            Some(format!("large object {}", a.1))
        }
        _ => None,
    }
}

/// `pg_identify_object`.
pub(crate) fn pg_identify_object(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    x: Option<&Transaction>,
    a: &[Option<Datum>],
) -> Vec<Option<Datum>> {
    let (Some(c), Some(o), Some(s)) = (&a[0], &a[1], &a[2]) else {
        return vec![None; 4];
    };
    let addr = (c.as_oid(), o.as_oid(), s.as_i32());
    let q = |s: &str| text(&guc::quote_identifier(s, false));
    match identify_x(cat, temp, x, addr) {
        Some(i) => vec![
            text(&i.type_desc),
            i.schema.as_deref().and_then(q),
            i.name.as_deref().and_then(q),
            text(&i.identity),
        ],
        // the type, which can never be NULL; the rest only if the object exists
        None => vec![
            type_description(cat, temp, addr).and_then(|t| text(&t)),
            None,
            None,
            None,
        ],
    }
}

/// `pg_identify_object_as_address`.
pub(crate) fn pg_identify_object_as_address(
    cat: &CatalogSnapshot,
    temp: Option<Oid>,
    x: Option<&Transaction>,
    a: &[Option<Datum>],
) -> Vec<Option<Datum>> {
    let (Some(c), Some(o), Some(s)) = (&a[0], &a[1], &a[2]) else {
        return vec![None; 3];
    };
    let addr = (c.as_oid(), o.as_oid(), s.as_i32());
    match identify_x(cat, temp, x, addr) {
        Some(i) => vec![
            text(&i.type_desc),
            text_array(&i.names),
            text_array(&i.args),
        ],
        None => vec![
            type_description(cat, temp, addr).and_then(|t| text(&t)),
            None,
            None,
        ],
    }
}

/// `pg_get_acl`: the ACL of an object, or of a column of a relation.
// matches catalog/objectaddress.c pg_get_acl
pub(crate) fn pg_get_acl(
    cat: &CatalogSnapshot,
    x: Option<&Transaction>,
    a: &[Option<Datum>],
) -> Option<Datum> {
    use catalog::*;
    let (c, o, s) = (a[0].as_ref()?, a[1].as_ref()?, a[2].as_ref()?);
    let (class, obj, sub) = (c.as_oid(), o.as_oid(), s.as_i32());
    // for "pinned" items in pg_depend, return null
    if class == 0 && obj == 0 {
        return None;
    }
    let acl = match class {
        PG_CLASS_RELID if sub != 0 => cat.acl(PG_ATTRIBUTE_RELID, obj, sub as i16).cloned(),
        PG_LARGEOBJECT => {
            let x = x?;
            cat.lo_meta(x, &x.snapshot(), obj).ok()??.acl
        }
        PG_CLASS_RELID
        | PG_NAMESPACE_RELID
        | PG_PROC_RELID
        | PG_TYPE_RELID
        | PG_LANGUAGE_RELID
        | PG_FDW_RELID
        | PG_FOREIGN_SERVER_RELID
        | PG_DATABASE_RELID
        | PG_PARAMETER_ACL
        | PG_TABLESPACE_RELID => cat.acl(class, obj, 0).cloned(),
        // no ACL column in this catalog
        _ => None,
    }?;
    Some(acl_to_datum(&acl))
}

/// `atoi`.
fn atoi(s: &str) -> i32 {
    let s = s.trim_start();
    let end = s
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && (c == '-' || c == '+'))))
        .map_or(s.len(), |(i, _)| i);
    s[..end].parse().unwrap_or(0)
}

/// The `TypeName` that names type `t` exactly.
fn type_name_of(cat: &CatalogSnapshot, t: Oid) -> TypeName {
    let (nsp, name) = cat.typ(t).map_or((String::new(), String::new()), |ty| {
        (
            cat.namespace(ty.typnamespace)
                .map_or(String::new(), |n| n.nspname.clone()),
            ty.typname.clone(),
        )
    });
    TypeName {
        names: vec![nsp, name],
        ..Default::default()
    }
}

/// `read_objtype_from_string`'s map: the type names with no `ObjectType`.
const UNMAPPED: [&str; 9] = [
    "toast table",
    "composite type",
    "index column",
    "sequence column",
    "toast table column",
    "view column",
    "materialized view column",
    "composite type column",
    "role membership",
];

/// The rest of `ObjectTypeMap`.
const KNOWN: [&str; 51] = [
    "table",
    "index",
    "sequence",
    "view",
    "materialized view",
    "foreign table",
    "table column",
    "foreign table column",
    "aggregate",
    "function",
    "procedure",
    "type",
    "cast",
    "collation",
    "table constraint",
    "domain constraint",
    "conversion",
    "default value",
    "language",
    "large object",
    "operator",
    "operator class",
    "operator family",
    "access method",
    "operator of access method",
    "function of access method",
    "rule",
    "trigger",
    "schema",
    "text search parser",
    "text search dictionary",
    "text search template",
    "text search configuration",
    "role",
    "database",
    "tablespace",
    "foreign-data wrapper",
    "server",
    "user mapping",
    "default acl",
    "extension",
    "event trigger",
    "parameter ACL",
    "policy",
    "publication",
    "publication namespace",
    "publication relation",
    "publication excluded relation",
    "subscription",
    "transform",
    "statistics object",
];

/// `pg_get_object_address`.
// matches catalog/objectaddress.c pg_get_object_address, get_object_address
// and its get_object_address_* helpers
pub(crate) fn pg_get_object_address(
    cat: &CatalogSnapshot,
    sp: &SearchPath,
    x: Option<&Transaction>,
    a: &[Option<Datum>],
) -> Result<Vec<Option<Datum>>> {
    use catalog::*;
    let Some(t) = &a[0] else {
        return Ok(vec![None; 3]);
    };
    let ty = String::from_utf8_lossy(t.as_bytes())
        .trim_end_matches('\0')
        .to_string();
    let ty = ty.as_str();
    if UNMAPPED.contains(&ty) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "unsupported object type \"%s\"", ty
        ));
    }
    if !KNOWN.contains(&ty) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "unrecognized object type \"%s\"", ty
        ));
    }
    let nulls = || {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "name or argument lists may not contain nulls"
        )
    };
    let exactly = |n: i32| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "name list length must be exactly %d", n
        )
    };
    let arg_exactly = |n: i32| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "argument list length must be exactly %d", n
        )
    };
    // the names: a single type name or large object OID for some kinds
    let nm = elems(&a[1]);
    let names: Vec<String> = if matches!(
        ty,
        "type" | "cast" | "transform" | "domain constraint" | "large object"
    ) {
        if nm.len() != 1 {
            return Err(exactly(1));
        }
        match nm.into_iter().next().flatten() {
            Some(n) => vec![n],
            None if ty == "large object" => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "large object OID may not be null"
                ));
            }
            None => return Err(nulls()),
        }
    } else {
        let n: Vec<String> = nm.into_iter().collect::<Option<_>>().ok_or_else(nulls)?;
        if n.is_empty() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "name list length must be at least %d", 1
            ));
        }
        n
    };
    let args: Vec<String> = elems(&a[2])
        .into_iter()
        .collect::<Option<_>>()
        .ok_or_else(nulls)?;
    // get_object_address is sensitive to the length of its input lists
    match ty {
        "publication namespace" | "user mapping" => {
            if names.len() != 1 {
                return Err(exactly(1));
            }
            if args.len() != 1 {
                return Err(arg_exactly(1));
            }
        }
        "domain constraint"
        | "cast"
        | "publication excluded relation"
        | "publication relation"
        | "default acl"
        | "transform" => {
            if args.len() != 1 {
                return Err(arg_exactly(1));
            }
        }
        "operator family" | "operator class" => {
            if names.len() < 2 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "name list length must be at least %d", 2
                ));
            }
        }
        "operator of access method" | "function of access method" => {
            if names.len() < 3 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "name list length must be at least %d", 3
                ));
            }
            if args.len() != 2 {
                return Err(arg_exactly(2));
            }
        }
        "operator" => {
            if args.len() != 2 {
                return Err(arg_exactly(2));
            }
        }
        "access method"
        | "database"
        | "event trigger"
        | "extension"
        | "foreign-data wrapper"
        | "server"
        | "language"
        | "parameter ACL"
        | "publication"
        | "role"
        | "schema"
        | "subscription"
        | "tablespace"
            if names.len() != 1 =>
        {
            return Err(exactly(1));
        }
        _ => {}
    }

    let cx = Cx {
        cat,
        sp,
        sql: "",
        dt: crate::exec::typeio::default_dt_in(cat.encoding()),
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let missing = |what: &str, n: &str| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "%s \"%s\" does not exist", what, n
        )
    };
    let nr: Vec<&str> = names.iter().map(String::as_str).collect();
    // makeRangeVarFromNameList, then RangeVarGetRelid's database check
    let relation = |nr: &[&str]| -> Result<Oid> {
        let nr = match nr {
            [db, rest @ ..] if nr.len() == 3 => {
                if cat.database(cat.db.oid).is_none_or(|d| d.datname != *db) {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "cross-database references are not implemented: \"%s.%s.%s\"",
                        nr[0],
                        nr[1],
                        nr[2]
                    ));
                }
                rest
            }
            _ if nr.len() > 3 => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "improper relation name (too many dotted names): %s",
                    nr.join(".")
                ));
            }
            _ => nr,
        };
        let (schema, name) = cat.deconstruct_qualified_name(nr)?;
        cat.range_var_get_relid(sp, None, schema, name, false)
            .map(|r| r.unwrap())
    };
    let type_oid = |s: &str| -> Result<Oid> { Ok(parse_type_string(cat, sp, s)?.0) };
    let addr = |class: Oid, o: Oid, sub: i32| -> Result<Vec<Option<Datum>>> {
        Ok(vec![
            Some(Datum::from_oid(class)),
            Some(Datum::from_oid(o)),
            Some(Datum::from_i32(sub)),
        ])
    };
    let n0 = names.first().map(String::as_str).unwrap_or("");
    // get_object_address_unqualified and friends: `what "name" does not exist`
    let one = |what: &str, found: Option<Oid>| found.ok_or_else(|| missing(what, n0));
    // get_object_address_opcf
    let opcf = |class: Oid, n: &[String]| -> Result<Oid> {
        let am = crate::opcmds::index_am_oid(&cx, &n[0])?;
        Ok(crate::opcmds::lookup_opcf(&cx, class, am, &n[1..], false)?.unwrap())
    };
    let with_args = |name: &[String]| -> Result<ObjectWithArgs> {
        let mut objargs = Vec::new();
        for s in &args {
            objargs.push(Some(type_name_of(cat, type_oid(s)?)));
        }
        Ok(ObjectWithArgs {
            objname: name.to_vec(),
            objargs,
            objfuncargs: Vec::new(),
            args_unspecified: false,
        })
    };
    match ty {
        "table" | "index" | "sequence" | "view" | "materialized view" | "foreign table" => {
            let r = relation(&nr)?;
            let rel = cat.rel(r).unwrap();
            let name = rel.relname.as_str();
            let k = rel.relkind;
            if ty == "index" && !matches!(k, b'i' | b'I') {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not an index", name
                ));
            } else if ty == "sequence" && k != b'S' {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a sequence", name
                ));
            } else if ty == "table" && !matches!(k, b'r' | b'p') {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a table", name
                ));
            } else if ty == "view" && k != b'v' {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a view", name
                ));
            } else if ty == "materialized view" && k != b'm' {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a materialized view", name
                ));
            } else if ty == "foreign table" && k != b'f' {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a foreign table", name
                ));
            }
            addr(PG_CLASS_RELID, r, 0)
        }
        "table column" | "foreign table column" | "default value" => {
            let Some((col, rel)) = nr.split_last().filter(|(_, r)| !r.is_empty()) else {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "column name must be qualified"
                ));
            };
            let r = relation(rel)?;
            let att = cat.attribute_by_name(r, col).filter(|c| !c.attisdropped);
            if ty == "default value" {
                let d = att
                    .and_then(|a| {
                        cat.rows
                            .attrdef
                            .iter()
                            .find(|d| d.adrelid == r && d.adnum == a.attnum)
                    })
                    .ok_or_else(|| {
                        error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "default value for column \"%s\" of relation \"%s\" does not exist",
                            *col,
                            rel.join(".")
                        )
                    })?;
                return addr(PG_ATTRDEF, d.oid, 0);
            }
            let att = att.ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_COLUMN,
                    "column \"%s\" of relation \"%s\" does not exist",
                    *col,
                    rel.join(".")
                )
            })?;
            addr(PG_CLASS_RELID, r, att.attnum as i32)
        }
        "trigger" | "policy" | "table constraint" | "rule" => {
            // get_object_address_relobject
            let Some((name, rel)) = nr.split_last().filter(|(_, r)| !r.is_empty()) else {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "must specify relation and object name"
                ));
            };
            let r = relation(rel)?;
            let relname = cat.rel(r).map_or("", |r| r.relname.as_str());
            let (class, found) = match ty {
                "trigger" => (
                    PG_TRIGGER,
                    cat.rows
                        .trigger
                        .iter()
                        .find(|t| t.tgrelid == r && t.tgname == *name)
                        .map(|t| t.oid),
                ),
                "policy" => (
                    PG_POLICY,
                    cat.policies(r)
                        .into_iter()
                        .find(|p| p.polname == *name)
                        .map(|p| p.oid),
                ),
                "rule" => (
                    PG_REWRITE_RELID,
                    cat.rows
                        .rewrite
                        .iter()
                        .find(|p| p.ev_class == r && p.rulename == *name)
                        .map(|p| p.oid),
                ),
                _ => (
                    PG_CONSTRAINT,
                    cat.rows
                        .constraint
                        .iter()
                        .find(|c| c.conrelid == r && c.conname == *name)
                        .map(|c| c.oid),
                ),
            };
            let o = found.ok_or_else(|| match ty {
                "trigger" => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "trigger \"%s\" for table \"%s\" does not exist", *name, relname
                ),
                "policy" => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "policy \"%s\" for table \"%s\" does not exist", *name, relname
                ),
                "rule" => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "rule \"%s\" for relation \"%s\" does not exist", *name, relname
                ),
                _ => error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "constraint \"%s\" for table \"%s\" does not exist", *name, relname
                ),
            })?;
            addr(class, o, 0)
        }
        "type" => addr(PG_TYPE_RELID, type_oid(n0)?, 0),
        "domain constraint" => {
            // get_object_address_type(OBJECT_DOMAIN), get_domain_constraint_oid
            let t = type_oid(n0)?;
            if cat.typ(t).is_some_and(|t| t.typtype != b'd') {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a domain", n0
                ));
            }
            let con = &args[0];
            let k = (cat.rows.constraint.iter())
                .find(|k| k.contypid == t && k.conname == *con)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "constraint \"%s\" for domain %s does not exist",
                        con.as_str(),
                        format_type_be(cat, sp, t)
                    )
                })?;
            addr(PG_CONSTRAINT, k.oid, 0)
        }
        "cast" => {
            let (st, tt) = (type_oid(n0)?, type_oid(&args[0])?);
            let c = cat.cast(st, tt).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "cast from type %s to type %s does not exist",
                    format_type_be(cat, sp, st),
                    format_type_be(cat, sp, tt)
                )
            })?;
            addr(PG_CAST, c.oid, 0)
        }
        "transform" => {
            let t = type_oid(n0)?;
            let Some(l) = cat.language_by_name(&args[0]) else {
                return Err(missing("language", &args[0]));
            };
            let trf = cat.transform_by_type_lang(t, l.oid).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "transform for type %s language \"%s\" does not exist",
                    format_type_be(cat, sp, t),
                    args[0].as_str()
                )
            })?;
            addr(catalog::PG_TRANSFORM, trf.oid, 0)
        }
        "aggregate" | "function" | "procedure" => {
            let ot = match ty {
                "aggregate" => ObjectType::Aggregate,
                "procedure" => ObjectType::Procedure,
                _ => ObjectType::Function,
            };
            let f = with_args(&names)?;
            let p = crate::funccmds::lookup_func_with_args(&cx, ot, &f, false)?.unwrap();
            addr(PG_PROC_RELID, p, 0)
        }
        "operator" => {
            let f = with_args(&names)?;
            addr(PG_OPERATOR, crate::comment::lookup_operator(&cx, &f)?, 0)
        }
        "collation" => {
            let c = crate::indexcmds::collation_oid(cat, sp, &names)?;
            addr(PG_COLLATION, c, 0)
        }
        "conversion" => {
            let c = crate::conversioncmds::lookup(&cx, &names, false)?.unwrap();
            addr(PG_CONVERSION, c, 0)
        }
        "statistics object" => {
            let s = crate::statscmds::lookup(&cx, &names, false)?.unwrap();
            addr(PG_STATISTIC_EXT, s, 0)
        }
        "text search parser"
        | "text search dictionary"
        | "text search template"
        | "text search configuration" => {
            let class = match ty {
                "text search parser" => PG_TS_PARSER,
                "text search dictionary" => PG_TS_DICT,
                "text search template" => PG_TS_TEMPLATE,
                _ => PG_TS_CONFIG,
            };
            let o = crate::tsearchcmds::lookup(&cx, class, &names, false)?.unwrap();
            addr(class, o, 0)
        }
        "operator class" => addr(PG_OPCLASS, opcf(PG_OPCLASS, &names)?, 0),
        "operator family" => addr(PG_OPFAMILY, opcf(PG_OPFAMILY, &names)?, 0),
        "operator of access method" | "function of access method" => {
            // get_object_address_opf_member: the last name is the number
            let membernum = atoi(names.last().map_or("", String::as_str));
            let fam = opcf(PG_OPFAMILY, &names[..names.len() - 1])?;
            let (l, r) = (type_oid(&args[0])?, type_oid(&args[1])?);
            let amop = ty == "operator of access method";
            let found = if amop {
                cat.amop(fam, l, r, membernum as i16).map(|o| o.oid)
            } else {
                cat.amproc(fam, l, r, membernum as i16).map(|o| o.oid)
            };
            let Some(o) = found else {
                let fd = crate::typecmds::describe(&cx, (PG_OPFAMILY, fam, 0)).render();
                return Err(if amop {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "operator %d (%s, %s) of %s does not exist",
                        membernum,
                        args[0].as_str(),
                        args[1].as_str(),
                        fd
                    )
                } else {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "function %d (%s, %s) of %s does not exist",
                        membernum,
                        args[0].as_str(),
                        args[1].as_str(),
                        fd
                    )
                });
            };
            addr(if amop { PG_AMOP } else { PG_AMPROC }, o, 0)
        }
        "large object" => {
            let id = types::oidin(n0)?;
            let exists =
                x.is_some_and(|x| cat.lo_meta(x, &x.snapshot(), id).ok().flatten().is_some());
            if !exists {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "large object %u does not exist", id
                ));
            }
            addr(PG_LARGEOBJECT, id, 0)
        }
        "schema" => addr(
            PG_NAMESPACE_RELID,
            cat.get_namespace_oid(n0, false)?.unwrap(),
            0,
        ),
        "extension" => addr(
            PG_EXTENSION,
            one("extension", cat.extension_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "role" => addr(1260, one("role", cat.authid_by_name(n0).map(|e| e.oid))?, 0),
        "database" => addr(
            PG_DATABASE_RELID,
            one("database", cat.database_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "tablespace" => {
            let t = match x {
                Some(x) => cat.tablespace_by_name(x, n0)?.map(|t| t.oid),
                None => None,
            };
            addr(PG_TABLESPACE_RELID, one("tablespace", t)?, 0)
        }
        "access method" => addr(
            PG_AM,
            one("access method", cat.am_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "event trigger" => addr(
            PG_EVENT_TRIGGER,
            one(
                "event trigger",
                cat.event_trigger_by_name(n0).map(|e| e.oid),
            )?,
            0,
        ),
        "language" => addr(
            PG_LANGUAGE_RELID,
            one("language", cat.language_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "foreign-data wrapper" => addr(
            PG_FOREIGN_DATA_WRAPPER,
            one("foreign-data wrapper", cat.fdw_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "server" => addr(
            PG_FOREIGN_SERVER,
            one("server", cat.server_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "subscription" => addr(
            PG_SUBSCRIPTION,
            one("subscription", cat.subscription_by_name(n0).map(|e| e.oid))?,
            0,
        ),
        "parameter ACL" => {
            let canon = guc::name_for_parameter_acl(n0);
            let id = (cat.rows.parameter_acl.iter())
                .find(|p| p.parname == canon)
                .map(|p| p.oid);
            addr(catalog::PG_PARAMETER_ACL, one("parameter ACL", id)?, 0)
        }
        // get_object_address_usermapping
        "user mapping" => {
            let (user, srv) = (n0, args[0].as_str());
            let nf = || {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "user mapping for user \"%s\" on server \"%s\" does not exist", user, srv
                )
            };
            let uid = if user == "public" {
                0
            } else {
                cat.authid_by_name(user).ok_or_else(nf)?.oid
            };
            let s = cat
                .server_by_name(srv)
                .ok_or_else(|| missing("server", srv))?;
            addr(
                PG_USER_MAPPING,
                cat.user_mapping(uid, s.oid).ok_or_else(nf)?.oid,
                0,
            )
        }
        // get_object_address_defacl: names are [user, schema?], args[0] the type
        "default acl" => {
            let username = n0;
            let schema = names.get(1).map(String::as_str);
            let objtype = args[0].chars().next().unwrap_or('\0');
            let objtype_str = match objtype {
                'r' => "tables",
                'S' => "sequences",
                'f' => "functions",
                'T' => "types",
                'n' => "schemas",
                'L' => "large objects",
                _ => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "unrecognized default ACL object type \"%c\"", objtype
                    )
                    .hint(
                        "Valid object types are \"%c\", \"%c\", \"%c\", \"%c\", \"%c\", \"%c\".",
                        vec!['r', 'S', 'f', 'T', 'n', 'L']
                            .into_iter()
                            .map(Into::into)
                            .collect(),
                    ));
                }
            };
            let found = (|| {
                let uid = cat.authid_by_name(username)?.oid;
                let nsp = match schema {
                    Some(s) => cat.namespace_by_name(s)?.oid,
                    None => 0,
                };
                cat.default_acl_row(uid, nsp, objtype as u8).map(|d| d.oid)
            })();
            match found {
                Some(o) => addr(PG_DEFAULT_ACL, o, 0),
                None => Err(match schema {
                    Some(s) => error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "default ACL for user \"%s\" in schema \"%s\" on %s does not exist",
                        username,
                        s,
                        objtype_str
                    ),
                    None => error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "default ACL for user \"%s\" on %s does not exist", username, objtype_str
                    ),
                }),
            }
        }
        // objectaddress.c get_object_address_publication_*
        "publication" => addr(
            PG_PUBLICATION,
            one("publication", cat.publication_by_name(n0).map(|p| p.oid))?,
            0,
        ),
        "publication namespace" => {
            let pubname = args[0].as_str();
            let nsp = cat.get_namespace_oid(n0, false)?.unwrap();
            let pubid = cat
                .publication_by_name(pubname)
                .map(|p| p.oid)
                .ok_or_else(|| missing("publication", pubname))?;
            let found = cat.publication_namespace(nsp, pubid).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "publication schema \"%s\" in publication \"%s\" does not exist", n0, pubname
                )
            })?;
            addr(PG_PUBLICATION_NAMESPACE, found.oid, 0)
        }
        _ => {
            // publication relation / publication excluded relation
            let pubname = args[0].as_str();
            let excluded = ty == "publication excluded relation";
            let r = relation(&nr)?;
            let relname = cat.rel(r).map_or("", |r| r.relname.as_str());
            let pubid = cat
                .publication_by_name(pubname)
                .map(|p| p.oid)
                .ok_or_else(|| missing("publication", pubname))?;
            let Some(pr) = cat.publication_rel(r, pubid) else {
                return Err(if excluded {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "publication excluded relation \"%s\" in publication \"%s\" does not exist",
                        relname,
                        pubname
                    )
                } else {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "publication relation \"%s\" in publication \"%s\" does not exist",
                        relname,
                        pubname
                    )
                });
            };
            if excluded && !pr.prexcept {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not an excluded relation of publication \"%s\"", relname, pubname
                ));
            } else if !excluded && pr.prexcept {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a published relation of publication \"%s\"", relname, pubname
                ));
            }
            addr(PG_PUBLICATION_REL, pr.oid, 0)
        }
    }
}
