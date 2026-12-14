//! COMMENT ON (src/backend/commands/comment.c `CommentObject`;
//! catalog/objectaddress.c `get_object_address`, `check_object_ownership`).
//! The rows are written by `catalog::schema`.
//!
//! Not here: comments on collations, operator classes and
//! families, text search objects, extensions, foreign-data objects,
//! publications, large objects, rules and policies (the catalogs
//! or the DDL for them don't exist yet).

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_be, not_supported};
use crate::utility::UtilityResult;
use errors::{Arg, PgError, Result, args, error, report, sqlstate};
use parser::ast::{self, Node, ObjectType, ObjectWithArgs, Stmt, TypeName};
use storage::Oid;

const PG_CLASS: Oid = 1259;
const PG_TYPE: Oid = 1247;
const PG_PROC: Oid = 1255;
const PG_CAST: Oid = 2605;
const PG_CONSTRAINT: Oid = 2606;
const PG_CONVERSION: Oid = 2607;
const PG_NAMESPACE: Oid = 2615;
const PG_OPERATOR: Oid = 2617;
const PG_LANGUAGE: Oid = 2612;
const PG_AUTHID: Oid = 1260;
const PG_DATABASE: Oid = 1262;
const PG_TABLESPACE: Oid = 1213;

pub fn handles(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Comment(_))
}

/// What a COMMENT names: `(classoid, objoid, objsubid)`.
type Addr = (Oid, Oid, i32);

fn names(n: &Node) -> Vec<&str> {
    match n {
        Node::List(l) => l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.as_str()),
                _ => None,
            })
            .collect(),
        Node::String(s) => vec![s.as_str()],
        _ => Vec::new(),
    }
}

fn type_names(t: &TypeName) -> Vec<&str> {
    t.names.iter().map(String::as_str).collect()
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let Stmt::Comment(c) = stmt else {
        unreachable!()
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", "COMMENT"
        ));
    }
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let mut notices = Vec::new();
    // A wrong database name is a WARNING (restoring dumps).
    if c.objtype == ObjectType::Database
        && let Node::String(d) = &c.object
        && ctx.catalog.database_by_name(d).is_none()
    {
        notices.push(report!(
            Warning,
            sqlstate::UNDEFINED_DATABASE,
            "database \"%s\" does not exist",
            d.as_str()
        ));
        return Ok(UtilityResult {
            tag: "COMMENT".into(),
            catalog: None,
            notices,
            rows: None,
        });
    }
    let (class, obj, sub) = resolve(&cx, ctx, c)?;
    let cat = ctx.catalog;
    if matches!(
        c.objtype,
        ObjectType::Database | ObjectType::Tablespace | ObjectType::Role
    ) {
        cat.set_shared_comment(ctx.xact, class, obj, c.comment.as_deref())?;
    } else {
        cat.set_comment(ctx.xact, class, obj, sub, c.comment.as_deref())?;
    }
    Ok(UtilityResult {
        tag: "COMMENT".into(),
        catalog: None,
        notices,
        rows: None,
    })
}

fn not_owner(ctx: &QueryCtx, owner: Oid, t: ObjectType, name: &str) -> Result<()> {
    if crate::aclchk::owns(ctx, owner) {
        Ok(())
    } else {
        Err(crate::aclchk::not_owner_error(t, name))
    }
}

/// `aclcheck_error_type(ACLCHECK_NOT_OWNER, typid)`.
fn type_owner(cx: &Cx, ctx: &QueryCtx, typid: Oid) -> Result<()> {
    let owner = cx.cat.typ(typid).map_or(0, |t| t.typowner);
    if crate::aclchk::owns(ctx, owner) {
        return Ok(());
    }
    // aclcheck_error_type reports the array's element type
    let t = cx.cat.typ(typid);
    let base = match t {
        Some(t) if t.typelem != 0 && t.typlen == -1 => t.typelem,
        _ => typid,
    };
    Err(error!(
        sqlstate::INSUFFICIENT_PRIVILEGE,
        "must be owner of type %s",
        format_type_be(cx.cat, cx.sp, base)
    ))
}

fn relation(cx: &Cx, ns: &[&str]) -> Result<Oid> {
    let (schema, name) = cx.cat.deconstruct_qualified_name(ns)?;
    Ok(cx
        .cat
        .range_var_get_relid(cx.sp, None, schema, name, false)?
        .unwrap())
}

fn type_oid(cx: &Cx, t: &TypeName) -> Result<Oid> {
    let ns = type_names(t);
    cx.cat
        .lookup_type_name(cx.sp, &ns, !t.array_bounds.is_empty(), false)?
        .ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "type \"%s\" does not exist",
                t.names.join(".")
            )
        })
}

fn op_signature(cx: &Cx, name: &str, left: Oid, right: Oid) -> String {
    let t = |o| format_type_be(cx.cat, cx.sp, o);
    match left {
        0 => format!("{name} {}", t(right)),
        _ => format!("{} {name} {}", t(left), t(right)),
    }
}

/// `get_object_address` + `check_object_ownership` + the extra checks of
/// `CommentObject`.
pub(crate) fn resolve(cx: &Cx, ctx: &QueryCtx, c: &ast::CommentStmt) -> Result<Addr> {
    resolve_as(cx, ctx, c, false)
}

/// `resolve` for SECURITY LABEL (`seclabel`): the column relkind check is
/// ExecSecLabelStmt's own, not CommentObject's.
pub(crate) fn resolve_as(
    cx: &Cx,
    ctx: &QueryCtx,
    c: &ast::CommentStmt,
    seclabel: bool,
) -> Result<Addr> {
    use ObjectType as O;
    let cat = cx.cat;
    match c.objtype {
        O::Largeobject => {
            // matches src/backend/commands/comment.c CommentObject: in binary
            // upgrade a missing large object is fine (pg_upgrade copies
            // pg_largeobject_metadata later; it runs as superuser)
            if ctx.xact.binary_upgrade().is_some() {
                let id = crate::locmds::oidparse(&c.object)?;
                if cat.lo_meta(ctx.xact, &ctx.xact.snapshot(), id)?.is_none() {
                    return Ok((catalog::PG_LARGEOBJECT, id, 0));
                }
            }
            let (id, m) = crate::locmds::lookup(ctx, &c.object)?;
            if !crate::locmds::compat(ctx) && !cat.has_privs_of_role(ctx.role, m.owner) {
                return Err(crate::aclchk::not_owner_error(
                    O::Largeobject,
                    &id.to_string(),
                ));
            }
            Ok((catalog::PG_LARGEOBJECT, id, 0))
        }
        O::Table | O::View | O::Matview | O::Index | O::Sequence | O::ForeignTable => {
            let relid = relation(cx, &names(&c.object))?;
            let r = cat.rel(relid).unwrap();
            let (ok, msg): (bool, &'static str) = match c.objtype {
                O::Index => (matches!(r.relkind, b'i' | b'I'), "\"%s\" is not an index"),
                O::Sequence => (r.relkind == b'S', "\"%s\" is not a sequence"),
                O::Table => (matches!(r.relkind, b'r' | b'p'), "\"%s\" is not a table"),
                O::View => (r.relkind == b'v', "\"%s\" is not a view"),
                O::Matview => (r.relkind == b'm', "\"%s\" is not a materialized view"),
                _ => (r.relkind == b'f', "\"%s\" is not a foreign table"),
            };
            if !ok {
                return Err(PgError::new(
                    errors::Severity::Error,
                    sqlstate::WRONG_OBJECT_TYPE,
                    msg,
                    args![&r.relname],
                ));
            }
            not_owner(ctx, r.relowner, c.objtype, &r.relname)?;
            Ok((PG_CLASS, relid, 0))
        }
        O::Column => {
            let mut ns = names(&c.object);
            let col = ns.pop().unwrap_or("");
            if ns.is_empty() {
                // matches objectaddress.c get_object_address_attribute
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "column name must be qualified"
                ));
            }
            let relid = relation(cx, &ns)?;
            let r = cat.rel(relid).unwrap();
            let attnum = cat
                .columns(relid)
                .iter()
                .find(|a| a.attname == col && !a.attisdropped)
                .map(|a| a.attnum)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column \"%s\" of relation \"%s\" does not exist",
                        col,
                        ns.join(".")
                    )
                })?;
            not_owner(ctx, r.relowner, O::Column, &r.relname)?;
            if !seclabel && !matches!(r.relkind, b'r' | b'v' | b'm' | b'c' | b'f' | b'p') {
                let detail = match r.relkind {
                    b'i' => "This operation is not supported for indexes.",
                    b'I' => "This operation is not supported for partitioned indexes.",
                    b'S' => "This operation is not supported for sequences.",
                    _ => "This operation is not supported for TOAST tables.",
                };
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "cannot set comment on relation \"%s\"",
                    r.relname.as_str()
                )
                .detail(detail, vec![]));
            }
            Ok((PG_CLASS, relid, attnum as i32))
        }
        O::Type | O::Domain => {
            let Node::TypeName(t) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let typid = type_oid(cx, t)?;
            if c.objtype == O::Domain && cat.typ(typid).is_some_and(|t| t.typtype != b'd') {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a domain",
                    t.names.join(".")
                ));
            }
            type_owner(cx, ctx, typid)?;
            Ok((PG_TYPE, typid, 0))
        }
        O::Extension => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let e = cat.extension_by_name(n).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "extension \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            not_owner(ctx, e.extowner, O::Extension, n)?;
            Ok((catalog::PG_EXTENSION, e.oid, 0))
        }
        O::Fdw | O::ForeignServer => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            if c.objtype == O::Fdw {
                let f = cat.fdw_by_name(n).ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "foreign-data wrapper \"%s\" does not exist",
                        n.as_str()
                    )
                })?;
                not_owner(ctx, f.fdwowner, O::Fdw, n)?;
                Ok((catalog::PG_FOREIGN_DATA_WRAPPER, f.oid, 0))
            } else {
                let f = cat.server_by_name(n).ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "server \"%s\" does not exist",
                        n.as_str()
                    )
                })?;
                not_owner(ctx, f.srvowner, O::ForeignServer, n)?;
                Ok((catalog::PG_FOREIGN_SERVER, f.oid, 0))
            }
        }
        O::EventTrigger => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let e = cat.event_trigger_by_name(n).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "event trigger \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            not_owner(ctx, e.evtowner, O::EventTrigger, n)?;
            Ok((catalog::PG_EVENT_TRIGGER, e.oid, 0))
        }
        O::Publication => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let p = cat.publication_by_name(n).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "publication \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            not_owner(ctx, p.pubowner, O::Publication, n)?;
            Ok((catalog::PG_PUBLICATION, p.oid, 0))
        }
        O::Subscription => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let p = cat.subscription_by_name(n).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "subscription \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            not_owner(ctx, p.subowner, O::Subscription, n)?;
            Ok((catalog::PG_SUBSCRIPTION, p.oid, 0))
        }
        O::Schema => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let nsp = cat.namespace_by_name(n).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_SCHEMA,
                    "schema \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            not_owner(ctx, nsp.nspowner, O::Schema, n)?;
            Ok((PG_NAMESPACE, nsp.oid, 0))
        }
        O::Role => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let role = cat.authid_by_name(n).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "role \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            let denied = |attr: &'static str, args: Vec<Arg>| {
                error!(sqlstate::INSUFFICIENT_PRIVILEGE, "permission denied").detail(attr, args)
            };
            if cat.is_superuser(role.oid) {
                if !cat.is_superuser(ctx.role) {
                    return Err(denied(
                        "The current user must have the %s attribute.",
                        args!["SUPERUSER"],
                    ));
                }
            } else {
                if !cat.has_createrole_privilege(ctx.role) {
                    return Err(denied(
                        "The current user must have the %s attribute.",
                        args!["CREATEROLE"],
                    ));
                }
                if !cat.is_admin_of_role(ctx.role, role.oid) {
                    return Err(denied(
                        "The current user must have the %s option on role \"%s\".",
                        args!["ADMIN", role.rolname.as_str()],
                    ));
                }
            }
            Ok((PG_AUTHID, role.oid, 0))
        }
        O::Database => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let d = cat.database_by_name(n).unwrap();
            not_owner(ctx, d.datdba, O::Database, n)?;
            Ok((PG_DATABASE, d.oid, 0))
        }
        O::Tablespace => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let t = cat.tablespace_by_name(ctx.xact, n)?.ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablespace \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            not_owner(ctx, t.spcowner, O::Tablespace, n)?;
            Ok((PG_TABLESPACE, t.oid, 0))
        }
        O::Language => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let l = cat.language_by_name(n).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "language \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            not_owner(ctx, l.lanowner, O::Language, n)?;
            Ok((PG_LANGUAGE, l.oid, 0))
        }
        O::AccessMethod => {
            let Node::String(n) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let a = cat.am_by_name(n).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "access method \"%s\" does not exist",
                    n.as_str()
                )
            })?;
            if !ctx.superuser {
                return Err(crate::aclchk::not_owner_error(O::AccessMethod, n));
            }
            Ok((catalog::PG_AM, a.oid, 0))
        }
        O::Function | O::Procedure | O::Routine | O::Aggregate => {
            let Node::ObjectWithArgs(f) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let oid = crate::funccmds::lookup_func_with_args(cx, c.objtype, f, false)?.unwrap();
            let p = cat.proc(oid).unwrap();
            if c.objtype == O::Aggregate && p.prokind != b'a' {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "function %s is not an aggregate",
                    {
                        let argoids: Vec<Oid> = f
                            .objargs
                            .iter()
                            .flatten()
                            .map(|t| type_oid(cx, t))
                            .collect::<Result<_>>()?;
                        crate::funccmds::func_signature(cx, &f.objname, &argoids)
                    }
                ));
            }
            not_owner(ctx, p.proowner, c.objtype, &f.objname.join("."))?;
            Ok((PG_PROC, oid, 0))
        }
        O::Operator => {
            let Node::ObjectWithArgs(f) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let op = lookup_operator(cx, f)?;
            let o = cat.oper(op).unwrap();
            not_owner(ctx, o.oprowner, O::Operator, &f.objname.join("."))?;
            Ok((PG_OPERATOR, op, 0))
        }
        O::Cast => {
            let Node::List(l) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let (Some(Node::TypeName(s)), Some(Node::TypeName(t))) = (l.first(), l.get(1)) else {
                return Err(not_supported("this COMMENT target"));
            };
            let (st, tt) = (type_oid(cx, s)?, type_oid(cx, t)?);
            let cast = cat.cast(st, tt).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "cast from type %s to type %s does not exist",
                    format_type_be(cat, cx.sp, st),
                    format_type_be(cat, cx.sp, tt)
                )
            })?;
            let owns_type = |t| crate::aclchk::owns(ctx, cat.typ(t).map_or(0, |t| t.typowner));
            if !owns_type(st) && !owns_type(tt) {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be owner of type %s or type %s",
                    format_type_be(cat, cx.sp, st),
                    format_type_be(cat, cx.sp, tt)
                ));
            }
            Ok((PG_CAST, cast.oid, 0))
        }
        O::Transform => {
            let Node::List(l) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let (Some(Node::TypeName(t)), Some(Node::String(lang))) = (l.first(), l.get(1)) else {
                return Err(not_supported("this COMMENT target"));
            };
            let ty = type_oid(cx, t)?;
            let lid = cat
                .language_by_name(lang)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "language \"%s\" does not exist",
                        lang.as_str()
                    )
                })?
                .oid;
            let trf = cat.transform_by_type_lang(ty, lid).ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "transform for type %s language \"%s\" does not exist",
                    format_type_be(cat, cx.sp, ty),
                    lang.as_str()
                )
            })?;
            if !crate::aclchk::owns(ctx, cat.typ(ty).map_or(0, |t| t.typowner)) {
                return Err(crate::aclchk::not_owner_error(
                    ObjectType::Type,
                    &format_type_be(cat, cx.sp, ty),
                ));
            }
            Ok((catalog::PG_TRANSFORM, trf.oid, 0))
        }
        O::Tabconstraint => {
            let mut ns = names(&c.object);
            let con = ns.pop().unwrap_or("");
            let relid = relation(cx, &ns)?;
            let r = cat.rel(relid).unwrap();
            let k = cat
                .constraints_of(relid)
                .find(|k| k.conname == con)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "constraint \"%s\" for table \"%s\" does not exist",
                        con,
                        r.relname.as_str()
                    )
                })?;
            not_owner(ctx, r.relowner, O::Tabconstraint, &r.relname)?;
            Ok((PG_CONSTRAINT, k.oid, 0))
        }
        O::Trigger => {
            let mut ns = names(&c.object);
            let name = ns.pop().unwrap_or("");
            let relid = relation(cx, &ns)?;
            let r = cat.rel(relid).unwrap();
            let t = (cat.triggers(relid).into_iter())
                .find(|t| t.tgname == name)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "trigger \"%s\" for table \"%s\" does not exist",
                        name,
                        r.relname.as_str()
                    )
                })?;
            not_owner(ctx, r.relowner, O::Trigger, &r.relname)?;
            Ok((catalog::PG_TRIGGER, t.oid, 0))
        }
        O::Rule => {
            let mut ns = names(&c.object);
            let name = ns.pop().unwrap_or("");
            let relid = relation(cx, &ns)?;
            let r = cat.rel(relid).unwrap();
            let w = (cat.rules(relid).into_iter())
                .find(|w| w.rulename == name)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "rule \"%s\" for relation \"%s\" does not exist",
                        name,
                        r.relname.as_str()
                    )
                })?;
            not_owner(ctx, r.relowner, O::Rule, &r.relname)?;
            Ok((2618, w.oid, 0))
        }
        O::Policy => {
            let mut ns = names(&c.object);
            let name = ns.pop().unwrap_or("");
            let relid = relation(cx, &ns)?;
            let r = cat.rel(relid).unwrap();
            let p = (cat.policies(relid).into_iter())
                .find(|p| p.polname == name)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "policy \"%s\" for table \"%s\" does not exist",
                        name,
                        r.relname.as_str()
                    )
                })?;
            not_owner(ctx, r.relowner, O::Policy, &r.relname)?;
            Ok((catalog::PG_POLICY, p.oid, 0))
        }
        O::Domconstraint => {
            let Node::List(l) = &c.object else {
                return Err(not_supported("this COMMENT target"));
            };
            let (Some(Node::TypeName(t)), Some(Node::String(con))) = (l.first(), l.get(1)) else {
                return Err(not_supported("this COMMENT target"));
            };
            let typid = type_oid(cx, t)?;
            if cat.typ(typid).is_some_and(|t| t.typtype != b'd') {
                return Err(error!(
                    sqlstate::WRONG_OBJECT_TYPE,
                    "\"%s\" is not a domain",
                    t.names.join(".")
                ));
            }
            let k = cat
                .rows
                .constraint
                .iter()
                .find(|k| k.contypid == typid && k.conname == *con)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "constraint \"%s\" for domain %s does not exist",
                        con.as_str(),
                        format_type_be(cat, cx.sp, typid)
                    )
                })?;
            type_owner(cx, ctx, typid)?;
            Ok((PG_CONSTRAINT, k.oid, 0))
        }
        O::Conversion => {
            let ns: Vec<String> = names(&c.object).iter().map(|s| s.to_string()).collect();
            let id = crate::conversioncmds::lookup(cx, &ns, false)?.unwrap();
            let owner = cx.cat.conversion(id).map_or(0, |v| v.conowner);
            not_owner(ctx, owner, O::Conversion, &ns.join("."))?;
            Ok((PG_CONVERSION, id, 0))
        }
        O::Collation => {
            let ns: Vec<String> = names(&c.object).iter().map(|s| s.to_string()).collect();
            let id = crate::collationcmds::lookup(cx, &ns, false)?.unwrap();
            let owner = cx.cat.collation(id).map_or(0, |v| v.collowner);
            not_owner(ctx, owner, O::Collation, &ns.join("."))?;
            Ok((catalog::PG_COLLATION, id, 0))
        }
        O::StatisticExt => {
            let ns: Vec<String> = names(&c.object).iter().map(|s| s.to_string()).collect();
            let id = crate::statscmds::lookup(cx, &ns, false)?.unwrap();
            let st = cx.cat.statext(id).unwrap();
            if !crate::aclchk::owns(ctx, st.stxowner) {
                return Err(crate::aclchk::not_owner_error(
                    ObjectType::StatisticExt,
                    &ns.join("."),
                ));
            }
            Ok((catalog::PG_STATISTIC_EXT, id, 0))
        }
        O::TsDictionary | O::TsConfiguration | O::TsParser | O::TsTemplate => {
            let ns: Vec<String> = names(&c.object).iter().map(|s| s.to_string()).collect();
            let (class, id) = crate::tsearchcmds::comment_target(cx, ctx, c.objtype, &ns)?;
            Ok((class, id, 0))
        }
        // get_object_address_opcf: the access method, then the name
        O::Opclass | O::Opfamily => {
            use crate::opcmds::{index_am_oid, lookup_opcf, name_list, names_of};
            let list = names_of(&c.object);
            let Some((amname, names)) = list.split_first() else {
                return Err(not_supported("this COMMENT target"));
            };
            let am = index_am_oid(cx, amname)?;
            let opclass = c.objtype == O::Opclass;
            let class = if opclass {
                catalog::PG_OPCLASS
            } else {
                catalog::PG_OPFAMILY
            };
            let id = lookup_opcf(cx, class, am, names, false)?.unwrap_or(0);
            let owner = match opclass {
                true => cat.opclass(id).map_or(0, |c| c.opcowner),
                false => cat.opfamily(id).map_or(0, |f| f.opfowner),
            };
            not_owner(ctx, owner, c.objtype, &name_list(names))?;
            Ok((class, id, 0))
        }
        _ => Err(not_supported("COMMENT on this kind of object")),
    }
}

/// `LookupOperWithArgs`.
pub(crate) fn lookup_operator(cx: &Cx, f: &ObjectWithArgs) -> Result<Oid> {
    let side = |i: usize| -> Result<Oid> {
        match f.objargs.get(i) {
            Some(Some(t)) => type_oid(cx, t),
            _ => Ok(0),
        }
    };
    let (l, r) = (side(0)?, side(1)?);
    let ns: Vec<&str> = f.objname.iter().map(String::as_str).collect();
    cx.cat.oper_get_oprid(cx.sp, &ns, l, r)?.ok_or_else(|| {
        if r == 0 {
            // matches src/backend/parser/parse_oper.c LookupOperName
            return error!(
                sqlstate::SYNTAX_ERROR,
                "postfix operators are not supported"
            );
        }
        error!(
            sqlstate::UNDEFINED_FUNCTION,
            "operator does not exist: %s",
            op_signature(cx, ns.last().copied().unwrap_or(""), l, r)
        )
    })
}
