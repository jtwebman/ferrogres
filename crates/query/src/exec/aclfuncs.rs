//! The ACL SQL functions of acl.c: `has_*_privilege`, `pg_has_role`,
//! `aclexplode`, `makeaclitem`, `acldefault`, `aclcontains` (`aclitem_eq` and its hashes are catalog-free builtins).
//! Looked up by `pg_proc.prosrc` from [`super::funcs::native`].

use super::funcs::{FnCx, Native, Rows};
use super::typeio::{self, oid};
use catalog::*;
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::Datum;

fn text_of(d: &Datum) -> String {
    String::from_utf8_lossy(d.as_bytes()).into_owned()
}

fn name_of(d: &Datum) -> String {
    let b = d.as_bytes();
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// `convert_any_priv_string`: the OR of the privileges named in the
/// comma-separated `s`.
fn priv_string(s: &str, map: &[(&str, AclMode)]) -> Result<AclMode> {
    let mut result = 0;
    for tok in s.split(',') {
        let t = tok.trim();
        match map.iter().find(|(n, _)| n.eq_ignore_ascii_case(t)) {
            Some((_, m)) => result |= m,
            None => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized privilege type: \"%s\"", t
                ));
            }
        }
    }
    Ok(result)
}

/// `{"X", ACL_X}` and `{"X WITH GRANT OPTION", grant option of X}` items.
fn with_options(base: &[(&'static str, AclMode)]) -> Vec<(String, AclMode)> {
    let mut v = Vec::new();
    for &(n, m) in base {
        v.push((n.to_string(), m));
    }
    for &(n, m) in base {
        v.push((format!("{n} WITH GRANT OPTION"), grant_option_for(m)));
    }
    v
}

fn parse(s: &str, base: &[(&'static str, AclMode)]) -> Result<AclMode> {
    let v = with_options(base);
    let m: Vec<(&str, AclMode)> = v.iter().map(|(n, m)| (n.as_str(), *m)).collect();
    priv_string(s, &m)
}

const TABLE: &[(&str, AclMode)] = &[
    ("SELECT", ACL_SELECT),
    ("INSERT", ACL_INSERT),
    ("UPDATE", ACL_UPDATE),
    ("DELETE", ACL_DELETE),
    ("TRUNCATE", ACL_TRUNCATE),
    ("REFERENCES", ACL_REFERENCES),
    ("TRIGGER", ACL_TRIGGER),
    ("MAINTAIN", ACL_MAINTAIN),
];
const SEQUENCE: &[(&str, AclMode)] = &[
    ("USAGE", ACL_USAGE),
    ("SELECT", ACL_SELECT),
    ("UPDATE", ACL_UPDATE),
];
const COLUMN: &[(&str, AclMode)] = &[
    ("SELECT", ACL_SELECT),
    ("INSERT", ACL_INSERT),
    ("UPDATE", ACL_UPDATE),
    ("REFERENCES", ACL_REFERENCES),
];
const DATABASE: &[(&str, AclMode)] = &[
    ("CREATE", ACL_CREATE),
    ("TEMPORARY", ACL_CREATE_TEMP),
    ("TEMP", ACL_CREATE_TEMP),
    ("CONNECT", ACL_CONNECT),
];
const FUNCTION: &[(&str, AclMode)] = &[("EXECUTE", ACL_EXECUTE)];
const LANGUAGE: &[(&str, AclMode)] = &[("USAGE", ACL_USAGE)];
const SCHEMA: &[(&str, AclMode)] = &[("CREATE", ACL_CREATE), ("USAGE", ACL_USAGE)];
const TYPE: &[(&str, AclMode)] = &[("USAGE", ACL_USAGE)];
const TABLESPACE: &[(&str, AclMode)] = &[("CREATE", ACL_CREATE)];
const PARAMETER: &[(&str, AclMode)] = &[("SET", ACL_SET), ("ALTER SYSTEM", ACL_ALTER_SYSTEM)];
const USAGE_ONLY: &[(&str, AclMode)] = &[("USAGE", ACL_USAGE)];

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Table,
    Sequence,
    AnyColumn,
    Column,
    Database,
    Function,
    Language,
    Schema,
    Type,
    Fdw,
    Server,
    Tablespace,
    Parameter,
}

fn role_oid(cx: &FnCx, d: &Datum, by_name: bool) -> Result<Oid> {
    if !by_name {
        return Ok(d.as_oid());
    }
    let n = name_of(d);
    // get_role_oid_or_public
    if n == "public" {
        return Ok(0);
    }
    match cx.io.cat.authid_by_name(&n) {
        Some(a) => Ok(a.oid),
        None => Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "role \"%s\" does not exist",
            n.as_str()
        )),
    }
}

/// An object named by text or given by OID: `Ok(None)` if an OID names
/// nothing (the function then returns NULL).
fn object_oid(cx: &FnCx, kind: Kind, d: &Datum, by_name: bool) -> Result<Option<Oid>> {
    let cat = cx.io.cat;
    if !by_name {
        let o = d.as_oid();
        let exists = match kind {
            Kind::Table | Kind::Sequence | Kind::AnyColumn | Kind::Column => cat.rel(o).is_some(),
            Kind::Database => cat.database(o).is_some(),
            Kind::Function => cat.proc(o).is_some(),
            Kind::Language => cat.rows.language.iter().any(|l| l.oid == o),
            Kind::Schema => cat.namespace(o).is_some(),
            Kind::Type => cat.typ(o).is_some(),
            Kind::Fdw => cat.fdw_by_oid(o).is_some(),
            Kind::Server => cat.server_by_oid(o).is_some(),
            Kind::Tablespace => cat.tablespace_by_oid(cx.env()?.xact, o)?.is_some(),
            Kind::Parameter => true,
        };
        return Ok(exists.then_some(o));
    }
    let n = text_of(d);
    Ok(Some(match kind {
        Kind::Table | Kind::Sequence | Kind::AnyColumn | Kind::Column => {
            typeio::input(cx.io, oid::REGCLASS, &n, -1)?.as_oid()
        }
        Kind::Database => match cat.database_by_name(&n) {
            Some(d) => d.oid,
            None => {
                return Err(error!(
                    sqlstate::UNDEFINED_DATABASE,
                    "database \"%s\" does not exist",
                    n.as_str()
                ));
            }
        },
        // convert_function_name: regprocedurein
        Kind::Function => typeio::input(cx.io, oid::REGPROCEDURE, &n, -1)?.as_oid(),
        Kind::Language => match cat.rows.language.iter().find(|l| l.lanname == n) {
            Some(l) => l.oid,
            None => {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "language \"%s\" does not exist",
                    n.as_str()
                ));
            }
        },
        Kind::Schema => match cat.namespace_by_name(&n) {
            Some(s) => s.oid,
            None => {
                return Err(error!(
                    sqlstate::UNDEFINED_SCHEMA,
                    "schema \"%s\" does not exist",
                    n.as_str()
                ));
            }
        },
        Kind::Fdw => match cat.fdw_by_name(&n) {
            Some(f) => f.oid,
            None => {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "foreign-data wrapper \"%s\" does not exist",
                    n.as_str()
                ));
            }
        },
        Kind::Server => match cat.server_by_name(&n) {
            Some(f) => f.oid,
            None => {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "server \"%s\" does not exist",
                    n.as_str()
                ));
            }
        },
        // get_tablespace_oid
        Kind::Tablespace => match cat.tablespace_by_name(cx.env()?.xact, &n)? {
            Some(t) => t.oid,
            None => {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablespace \"%s\" does not exist",
                    n.as_str()
                ));
            }
        },
        Kind::Parameter => 0,
        Kind::Type => {
            let names = guc::split_identifier_string(&n, b'.', cat.encoding()).unwrap_or_default();
            let v: Vec<&str> = names.iter().map(String::as_str).collect();
            match cat.lookup_type_name(cx.io.sp, &v, false, true)? {
                Some(t) => t,
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "type \"%s\" does not exist",
                        n.as_str()
                    ));
                }
            }
        }
    }))
}

/// The result of one `has_*_privilege` call, from the prosrc suffix.
fn call(cx: &FnCx, kind: Kind, variant: &str, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let cat = cx.io.cat;
    let parts: Vec<&str> = variant.split('_').collect();
    // Variants: [user,]object[,column] with each part `name`, `id` or
    // `attnum`; the privilege is the last argument.
    let nobj = if kind == Kind::Column { 2 } else { 1 };
    let has_user = parts.len() == nobj + 1;
    let mut i = 0;
    let user = if has_user {
        let u = role_oid(cx, a[0].as_ref().unwrap(), parts[0] == "name")?;
        i += 1;
        u
    } else {
        cx.io.env.map_or(0, |e| e.role)
    };
    let pi = if has_user { 1 } else { 0 };
    let Some(obj) = object_oid(cx, kind, a[i].as_ref().unwrap(), parts[pi] == "name")? else {
        // pg_tablespace_aclmask_ext: superusers pass before the lookup
        return Ok(
            (kind == Kind::Tablespace && cat.is_superuser(user)).then(|| Datum::from_bool(true))
        );
    };
    i += 1;
    let privs = a[a.len() - 1].as_ref().map(text_of).unwrap_or_default();
    let ok = match kind {
        Kind::Table | Kind::Sequence => {
            let mode = parse(&privs, if kind == Kind::Table { TABLE } else { SEQUENCE })?;
            if kind == Kind::Sequence && cat.rel(obj).is_some_and(|r| r.relkind != b'S') {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a sequence",
                    cat.rel(obj).map_or("", |r| r.relname.as_str())
                ));
            }
            cat.pg_class_aclmask(obj, user, mode, MaskHow::Any) != 0
        }
        Kind::AnyColumn => {
            let mode = parse(&privs, COLUMN)?;
            cat.pg_class_aclmask(obj, user, mode, MaskHow::Any) != 0
                || cat.pg_attribute_aclcheck_all(obj, user, mode, MaskHow::Any)
        }
        Kind::Column => {
            let mode = parse(&privs, COLUMN)?;
            let colarg = a[i].as_ref().unwrap();
            let col_by_name = parts[pi + 1] == "name";
            let attnum = if col_by_name {
                let n = text_of(colarg);
                match cat.attribute_by_name(obj, &n) {
                    Some(at) => at.attnum,
                    None => {
                        return Err(error!(
                            sqlstate::UNDEFINED_COLUMN,
                            "column \"%s\" of relation \"%s\" does not exist",
                            n.as_str(),
                            cat.rel(obj).map_or("", |r| r.relname.as_str())
                        ));
                    }
                }
            } else {
                colarg.as_i16()
            };
            // column_privilege_check: a missing or dropped column is NULL
            match cat.attribute(obj, attnum) {
                Some(at) if !at.attisdropped => {
                    cat.pg_class_aclmask(obj, user, mode, MaskHow::Any) != 0
                        || cat.pg_attribute_aclmask(obj, attnum, user, mode, MaskHow::Any) != 0
                }
                _ => return Ok(None),
            }
        }
        Kind::Database => {
            let mode = parse(&privs, DATABASE)?;
            cat.object_aclcheck(PG_DATABASE_RELID, obj, user, mode)
        }
        Kind::Function => {
            let mode = parse(&privs, FUNCTION)?;
            cat.object_aclcheck(PG_PROC_RELID, obj, user, mode)
        }
        Kind::Language => {
            let mode = parse(&privs, LANGUAGE)?;
            cat.object_aclcheck(PG_LANGUAGE_RELID, obj, user, mode)
        }
        Kind::Schema => {
            let mode = parse(&privs, SCHEMA)?;
            !cat.others_temp(cx.io.sp, obj, user)
                && cat.object_aclcheck(PG_NAMESPACE_RELID, obj, user, mode)
        }
        Kind::Type => {
            let mode = parse(&privs, TYPE)?;
            cat.object_aclcheck(PG_TYPE_RELID, obj, user, mode)
        }
        Kind::Fdw => {
            let mode = parse(&privs, USAGE_ONLY)?;
            cat.object_aclcheck(PG_FDW_RELID, obj, user, mode)
        }
        Kind::Server => {
            let mode = parse(&privs, USAGE_ONLY)?;
            cat.object_aclcheck(PG_FOREIGN_SERVER_RELID, obj, user, mode)
        }
        // pg_tablespace_aclmask
        Kind::Tablespace => {
            let mode = parse(&privs, TABLESPACE)?;
            match cat.tablespace_by_oid(cx.env()?.xact, obj)? {
                None => return Ok(None),
                Some(t) => {
                    cat.is_superuser(user) || {
                        let acl = (cat.acl(PG_TABLESPACE_RELID, obj, 0).cloned())
                            .unwrap_or_else(|| acl_default(AclKind::Tablespace, t.spcowner));
                        cat.aclmask(&acl, user, t.spcowner, mode, MaskHow::Any) != 0
                    }
                }
            }
        }
        // pg_parameter_aclmask (a NULL ACL or no row: nothing for non-superusers)
        Kind::Parameter => {
            let mode = parse(&privs, PARAMETER)?;
            cat.is_superuser(user) || {
                let name = guc::name_for_parameter_acl(&text_of(a[i - 1].as_ref().unwrap()));
                (cat.parameter_acls(cx.env()?.xact)?.into_iter())
                    .find(|r| r.1 == name)
                    .and_then(|r| r.2)
                    .is_some_and(|acl| cat.aclmask(&acl, user, 10, mode, MaskHow::Any) != 0)
            }
        }
    };
    Ok(Some(Datum::from_bool(ok)))
}

fn pg_has_role(cx: &FnCx, variant: &str, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let cat = cx.io.cat;
    let parts: Vec<&str> = variant.split('_').collect();
    let has_user = parts.len() == 2;
    let (user, k) = if has_user {
        (role_oid(cx, a[0].as_ref().unwrap(), parts[0] == "name")?, 1)
    } else {
        (cx.io.env.map_or(0, |e| e.role), 0)
    };
    let role = role_oid(cx, a[k].as_ref().unwrap(), parts[parts.len() - 1] == "name")?;
    let privs = text_of(a[a.len() - 1].as_ref().unwrap());
    let base = [
        ("USAGE", ACL_USAGE),
        ("MEMBER", ACL_CREATE),
        ("SET", ACL_SET),
    ];
    let mut v: Vec<(String, AclMode)> = base.iter().map(|(n, m)| (n.to_string(), *m)).collect();
    for (n, _) in base {
        for w in ["GRANT", "ADMIN"] {
            v.push((format!("{n} WITH {w} OPTION"), grant_option_for(ACL_CREATE)));
        }
    }
    let m: Vec<(&str, AclMode)> = v.iter().map(|(n, m)| (n.as_str(), *m)).collect();
    let mode = priv_string(&privs, &m)?;
    let ok = (mode & grant_option_for(ACL_CREATE) != 0 && cat.is_admin_of_role(user, role))
        || (mode & ACL_CREATE != 0 && cat.is_member_of_role(user, role))
        || (mode & ACL_USAGE != 0 && cat.has_privs_of_role(user, role))
        || (mode & ACL_SET != 0 && cat.member_can_set_role(user, role));
    Ok(Some(Datum::from_bool(ok)))
}

fn aclexplode(_cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let acl = acl_from_datum(a[0].as_ref().unwrap()).ok_or_else(|| {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "ACL array contains wrong data type"
        )
    })?;
    const NAMES: [&str; 15] = [
        "INSERT",
        "SELECT",
        "UPDATE",
        "DELETE",
        "TRUNCATE",
        "REFERENCES",
        "TRIGGER",
        "EXECUTE",
        "USAGE",
        "CREATE",
        "TEMPORARY",
        "CONNECT",
        "SET",
        "ALTER SYSTEM",
        "MAINTAIN",
    ];
    let mut rows = Vec::new();
    for it in acl {
        for (i, n) in NAMES.iter().enumerate() {
            if it.privs32() & (1 << i) != 0 {
                rows.push(Ok(vec![
                    Some(Datum::from_oid(it.grantor)),
                    Some(Datum::from_oid(it.grantee)),
                    Some(Datum::from_bytes(n.as_bytes())),
                    Some(Datum::from_bool(it.goptions() & (1 << i) != 0)),
                ]));
            }
        }
    }
    Ok(Box::new(rows.into_iter()))
}

fn makeaclitem(_cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let grantee = a[0].as_ref().unwrap().as_oid();
    let grantor = a[1].as_ref().unwrap().as_oid();
    let privs = text_of(a[2].as_ref().unwrap());
    let grantable = a[3].as_ref().unwrap().as_bool();
    let all: Vec<(String, AclMode)> = [
        ("INSERT", ACL_INSERT),
        ("SELECT", ACL_SELECT),
        ("UPDATE", ACL_UPDATE),
        ("DELETE", ACL_DELETE),
        ("TRUNCATE", ACL_TRUNCATE),
        ("REFERENCES", ACL_REFERENCES),
        ("TRIGGER", ACL_TRIGGER),
        ("EXECUTE", ACL_EXECUTE),
        ("USAGE", ACL_USAGE),
        ("CREATE", ACL_CREATE),
        ("TEMPORARY", ACL_CREATE_TEMP),
        ("TEMP", ACL_CREATE_TEMP),
        ("CONNECT", ACL_CONNECT),
        ("SET", ACL_SET),
        ("ALTER SYSTEM", ACL_ALTER_SYSTEM),
        ("MAINTAIN", ACL_MAINTAIN),
    ]
    .iter()
    .map(|(n, m)| (n.to_string(), *m))
    .collect();
    let m: Vec<(&str, AclMode)> = all.iter().map(|(n, m)| (n.as_str(), *m)).collect();
    let p = priv_string(&privs, &m)?;
    let item = AclItem {
        grantee,
        grantor,
        privs: p | if grantable { grant_option_for(p) } else { 0 },
    };
    Ok(Some(item.to_datum()))
}

fn acldefault(_cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let t = a[0].as_ref().unwrap().as_char();
    let owner = a[1].as_ref().unwrap().as_oid();
    let kind = match t {
        b'c' => AclKind::Column,
        b'r' => AclKind::Table,
        b's' => AclKind::Sequence,
        b'd' => AclKind::Database,
        b'f' => AclKind::Function,
        b'l' => AclKind::Language,
        b'L' => AclKind::LargeObject,
        b'n' => AclKind::Schema,
        b't' => AclKind::Tablespace,
        b'F' => AclKind::Fdw,
        b'S' => AclKind::ForeignServer,
        b'T' => AclKind::Type,
        b'p' => AclKind::Parameter,
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized object type abbreviation: %c", t as char
            ));
        }
    };
    Ok(Some(acl_to_datum(&acl_default(kind, owner))))
}

fn aclcontains(_cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let acl = acl_from_datum(a[0].as_ref().unwrap()).unwrap_or_default();
    let it = AclItem::from_bytes(a[1].as_ref().unwrap().as_bytes()).unwrap();
    Ok(Some(Datum::from_bool(acl.iter().any(|x| {
        x.grantee == it.grantee
            && x.grantor == it.grantor
            && x.rights() & it.rights() == it.rights()
    }))))
}

/// `has_largeobject_privilege_*` (acl.c `has_lo_priv_byid`).
fn has_largeobject(cx: &FnCx, variant: &str, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let (user, lo) = match variant {
        "name_id" => (role_oid(cx, a[0].as_ref().unwrap(), true)?, 1),
        "id_id" => (a[0].as_ref().unwrap().as_oid(), 1),
        _ => (env.role, 0),
    };
    let mode = parse(
        &text_of(a[lo + 1].as_ref().unwrap()),
        &[("SELECT", ACL_SELECT), ("UPDATE", ACL_UPDATE)],
    )?;
    let id = a[lo].as_ref().unwrap().as_oid();
    let Some(m) = cx.io.cat.lo_meta(env.xact, &env.xact.snapshot(), id)? else {
        return Ok(None);
    };
    Ok(Some(Datum::from_bool(
        super::lofuncs::compat(&env) || super::lofuncs::has_priv(cx.io.cat, user, &m, mode),
    )))
}

macro_rules! has {
    ($kind:expr, $v:literal) => {
        Native::Scalar(|cx, a| call(cx, $kind, $v, a))
    };
}

/// The implementation of `prosrc`, if it is one of these.
pub fn native(prosrc: &str) -> Option<Native> {
    if let Some(v) = prosrc.strip_prefix("pg_has_role_") {
        return Some(match v {
            "name_name" => Native::Scalar(|cx, a| pg_has_role(cx, "name_name", a)),
            "name_id" => Native::Scalar(|cx, a| pg_has_role(cx, "name_id", a)),
            "id_name" => Native::Scalar(|cx, a| pg_has_role(cx, "id_name", a)),
            "id_id" => Native::Scalar(|cx, a| pg_has_role(cx, "id_id", a)),
            "name" => Native::Scalar(|cx, a| pg_has_role(cx, "name", a)),
            "id" => Native::Scalar(|cx, a| pg_has_role(cx, "id", a)),
            _ => return None,
        });
    }
    Some(match prosrc {
        "row_security_active" => Native::Scalar(|cx, a| {
            let relid = a[0].as_ref().map_or(0, |d| d.as_oid());
            Ok(Some(Datum::from_bool(crate::rowsecurity::hides(
                cx.io, relid,
            ))))
        }),
        "row_security_active_name" => Native::Scalar(|cx, a| {
            let name = String::from_utf8_lossy(a[0].as_ref().unwrap().as_bytes()).into_owned();
            let relid = crate::exec::typeio::input(cx.io, 2205, &name, -1)?.as_oid();
            Ok(Some(Datum::from_bool(crate::rowsecurity::hides(
                cx.io, relid,
            ))))
        }),
        "aclexplode" => Native::Set(aclexplode),
        "has_largeobject_privilege_name_id" => {
            Native::Scalar(|cx, a| has_largeobject(cx, "name_id", a))
        }
        "has_largeobject_privilege_id_id" => {
            Native::Scalar(|cx, a| has_largeobject(cx, "id_id", a))
        }
        "has_largeobject_privilege_id" => Native::Scalar(|cx, a| has_largeobject(cx, "id", a)),
        "makeaclitem" => Native::Scalar(makeaclitem),
        "acldefault_sql" => Native::Scalar(acldefault),
        "aclcontains" => Native::Scalar(aclcontains),
        "has_table_privilege_name_name" => has!(Kind::Table, "name_name"),
        "has_table_privilege_name_id" => has!(Kind::Table, "name_id"),
        "has_table_privilege_id_name" => has!(Kind::Table, "id_name"),
        "has_table_privilege_id_id" => has!(Kind::Table, "id_id"),
        "has_table_privilege_name" => has!(Kind::Table, "name"),
        "has_table_privilege_id" => has!(Kind::Table, "id"),
        "has_sequence_privilege_name_name" => has!(Kind::Sequence, "name_name"),
        "has_sequence_privilege_name_id" => has!(Kind::Sequence, "name_id"),
        "has_sequence_privilege_id_name" => has!(Kind::Sequence, "id_name"),
        "has_sequence_privilege_id_id" => has!(Kind::Sequence, "id_id"),
        "has_sequence_privilege_name" => has!(Kind::Sequence, "name"),
        "has_sequence_privilege_id" => has!(Kind::Sequence, "id"),
        "has_any_column_privilege_name_name" => has!(Kind::AnyColumn, "name_name"),
        "has_any_column_privilege_name_id" => has!(Kind::AnyColumn, "name_id"),
        "has_any_column_privilege_id_name" => has!(Kind::AnyColumn, "id_name"),
        "has_any_column_privilege_id_id" => has!(Kind::AnyColumn, "id_id"),
        "has_any_column_privilege_name" => has!(Kind::AnyColumn, "name"),
        "has_any_column_privilege_id" => has!(Kind::AnyColumn, "id"),
        "has_column_privilege_name_name_name" => has!(Kind::Column, "name_name_name"),
        "has_column_privilege_name_name_attnum" => has!(Kind::Column, "name_name_attnum"),
        "has_column_privilege_name_id_name" => has!(Kind::Column, "name_id_name"),
        "has_column_privilege_name_id_attnum" => has!(Kind::Column, "name_id_attnum"),
        "has_column_privilege_id_name_name" => has!(Kind::Column, "id_name_name"),
        "has_column_privilege_id_name_attnum" => has!(Kind::Column, "id_name_attnum"),
        "has_column_privilege_id_id_name" => has!(Kind::Column, "id_id_name"),
        "has_column_privilege_id_id_attnum" => has!(Kind::Column, "id_id_attnum"),
        "has_column_privilege_name_name" => has!(Kind::Column, "name_name"),
        "has_column_privilege_name_attnum" => has!(Kind::Column, "name_attnum"),
        "has_column_privilege_id_name" => has!(Kind::Column, "id_name"),
        "has_column_privilege_id_attnum" => has!(Kind::Column, "id_attnum"),
        "has_database_privilege_name_name" => has!(Kind::Database, "name_name"),
        "has_database_privilege_name_id" => has!(Kind::Database, "name_id"),
        "has_database_privilege_id_name" => has!(Kind::Database, "id_name"),
        "has_database_privilege_id_id" => has!(Kind::Database, "id_id"),
        "has_database_privilege_name" => has!(Kind::Database, "name"),
        "has_database_privilege_id" => has!(Kind::Database, "id"),
        "has_function_privilege_name_name" => has!(Kind::Function, "name_name"),
        "has_function_privilege_name_id" => has!(Kind::Function, "name_id"),
        "has_function_privilege_id_name" => has!(Kind::Function, "id_name"),
        "has_function_privilege_id_id" => has!(Kind::Function, "id_id"),
        "has_function_privilege_name" => has!(Kind::Function, "name"),
        "has_function_privilege_id" => has!(Kind::Function, "id"),
        "has_language_privilege_name_name" => has!(Kind::Language, "name_name"),
        "has_language_privilege_name_id" => has!(Kind::Language, "name_id"),
        "has_language_privilege_id_name" => has!(Kind::Language, "id_name"),
        "has_language_privilege_id_id" => has!(Kind::Language, "id_id"),
        "has_language_privilege_name" => has!(Kind::Language, "name"),
        "has_language_privilege_id" => has!(Kind::Language, "id"),
        "has_schema_privilege_name_name" => has!(Kind::Schema, "name_name"),
        "has_schema_privilege_name_id" => has!(Kind::Schema, "name_id"),
        "has_schema_privilege_id_name" => has!(Kind::Schema, "id_name"),
        "has_schema_privilege_id_id" => has!(Kind::Schema, "id_id"),
        "has_schema_privilege_name" => has!(Kind::Schema, "name"),
        "has_schema_privilege_id" => has!(Kind::Schema, "id"),
        "has_foreign_data_wrapper_privilege_name_name" => has!(Kind::Fdw, "name_name"),
        "has_foreign_data_wrapper_privilege_name_id" => has!(Kind::Fdw, "name_id"),
        "has_foreign_data_wrapper_privilege_id_name" => has!(Kind::Fdw, "id_name"),
        "has_foreign_data_wrapper_privilege_id_id" => has!(Kind::Fdw, "id_id"),
        "has_foreign_data_wrapper_privilege_name" => has!(Kind::Fdw, "name"),
        "has_foreign_data_wrapper_privilege_id" => has!(Kind::Fdw, "id"),
        "has_server_privilege_name_name" => has!(Kind::Server, "name_name"),
        "has_server_privilege_name_id" => has!(Kind::Server, "name_id"),
        "has_server_privilege_id_name" => has!(Kind::Server, "id_name"),
        "has_server_privilege_id_id" => has!(Kind::Server, "id_id"),
        "has_server_privilege_name" => has!(Kind::Server, "name"),
        "has_server_privilege_id" => has!(Kind::Server, "id"),
        "has_tablespace_privilege_name_name" => has!(Kind::Tablespace, "name_name"),
        "has_tablespace_privilege_name_id" => has!(Kind::Tablespace, "name_id"),
        "has_tablespace_privilege_id_name" => has!(Kind::Tablespace, "id_name"),
        "has_tablespace_privilege_id_id" => has!(Kind::Tablespace, "id_id"),
        "has_tablespace_privilege_name" => has!(Kind::Tablespace, "name"),
        "has_tablespace_privilege_id" => has!(Kind::Tablespace, "id"),
        "has_parameter_privilege_name_name" => has!(Kind::Parameter, "name_name"),
        "has_parameter_privilege_id_name" => has!(Kind::Parameter, "id_name"),
        "has_parameter_privilege_name" => has!(Kind::Parameter, "name"),
        "has_type_privilege_name_name" => has!(Kind::Type, "name_name"),
        "has_type_privilege_name_id" => has!(Kind::Type, "name_id"),
        "has_type_privilege_id_name" => has!(Kind::Type, "id_name"),
        "has_type_privilege_id_id" => has!(Kind::Type, "id_id"),
        "has_type_privilege_name" => has!(Kind::Type, "name"),
        "has_type_privilege_id" => has!(Kind::Type, "id"),
        _ => return None,
    })
}
