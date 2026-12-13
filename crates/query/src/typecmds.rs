//! CREATE TYPE (enum, range, composite, shell), ALTER TYPE ... ADD/RENAME
//! VALUE and DROP TYPE: the analysis side of src/backend/commands/typecmds.c
//! (`DefineEnum`, `DefineRange` and its `findRange*` helpers,
//! `DefineCompositeType`, `AlterEnum`), `DefineType`'s shell case and
//! dependency.c's reporting for DROP; the rows are written by
//! `catalog::typecmds`.
//!
//! Not here: base types (`CREATE TYPE t (INPUT = ...)`), domains, ALTER TYPE
//! for attributes/owner/schema/options, ACL checks (every check acts as
//! superuser or owner).

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_be, not_supported};
use crate::funccmds::format_procedure;
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, ObjAddr, RangeDef};
use errors::{Arg, Msg, PgError, Result, args, error, report, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, Stmt};
use storage::Oid;

const PG_TYPE: Oid = 1247;
const PG_PROC: Oid = 1255;
const PG_CLASS: Oid = 1259;
const PG_ATTRDEF: Oid = 2604;
const PG_CAST: Oid = 2605;
const PG_NAMESPACE: Oid = 2615;
const PG_REWRITE: Oid = 2618;
const PG_CONSTRAINT: Oid = 2606;
const BTREE_AM: Oid = 403;

/// Whether [`run`] handles `stmt`.
pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateEnum(_)
        | Stmt::CreateRange(_)
        | Stmt::CompositeType(_)
        | Stmt::CreateDomain(_)
        | Stmt::AlterDomain(_)
        | Stmt::AlterEnum(_)
        | Stmt::AlterType(_) => true,
        Stmt::AlterOwner(a) => matches!(a.object_type, ObjectType::Type | ObjectType::Domain),
        Stmt::AlterObjectSchema(a) => {
            matches!(a.object_type, ObjectType::Type | ObjectType::Domain)
        }
        Stmt::Define(d) => d.kind == ObjectType::Type,
        Stmt::Rename(r) => matches!(
            r.rename_type,
            ObjectType::Type | ObjectType::Domain | ObjectType::Domconstraint
        ),
        Stmt::Drop(d) => matches!(d.remove_type, ObjectType::Type | ObjectType::Domain),
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::AlterEnum(_) | Stmt::AlterType(_) => "ALTER TYPE",
        Stmt::AlterOwner(a) if a.object_type == ObjectType::Domain => "ALTER DOMAIN",
        Stmt::AlterObjectSchema(a) if a.object_type == ObjectType::Domain => "ALTER DOMAIN",
        Stmt::AlterOwner(_) | Stmt::AlterObjectSchema(_) => "ALTER TYPE",
        Stmt::CreateDomain(_) => "CREATE DOMAIN",
        Stmt::Rename(r) if r.rename_type == ObjectType::Type => "ALTER TYPE",
        Stmt::Rename(_) => "ALTER DOMAIN",
        Stmt::AlterDomain(_) => "ALTER DOMAIN",
        Stmt::Drop(d) if d.remove_type == ObjectType::Domain => "DROP DOMAIN",
        Stmt::Drop(_) => "DROP TYPE",
        _ => "CREATE TYPE",
    }
}

/// Run a type statement in `ctx.xact`.
pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
        ));
    }
    let mut notices = Vec::new();
    let res = (|| -> Result<Option<CatalogSnapshot>> {
        Ok(match stmt {
            Stmt::CreateEnum(e) => Some(create_enum(&cx, ctx, e)?),
            Stmt::CreateRange(r) => Some(create_range(&cx, ctx, r)?),
            Stmt::CompositeType(c) => crate::utility::create_composite(&cx, ctx, c, &mut notices)?,
            Stmt::AlterEnum(a) => alter_enum(&cx, ctx, a, &mut notices)?,
            Stmt::AlterType(a) => Some(crate::basetype::alter_type(&cx, ctx, a)?),
            Stmt::AlterOwner(a) => Some(crate::typealter::alter_owner(&cx, ctx, a)?),
            Stmt::AlterObjectSchema(a) => crate::typealter::alter_schema(&cx, ctx, a)?,
            Stmt::CreateDomain(d) => Some(crate::domaincmds::create_domain(&cx, ctx, d)?),
            Stmt::Rename(r) => Some(crate::domaincmds::rename(&cx, ctx, r)?),
            Stmt::AlterDomain(a) => crate::domaincmds::alter_domain(&cx, ctx, a, &mut notices)?,
            Stmt::Define(d) => Some(define_type(&cx, ctx, d)?),
            Stmt::Drop(d) => drop_types(&cx, ctx, d, &mut notices)?,
            _ => unreachable!(),
        })
    })();
    // WARNINGs raised before an error still go out (DefineType's unrecognized
    // attributes).
    let catalog = match res {
        Ok(c) => c,
        Err(e) => {
            ctx.session.notices.borrow_mut().extend(cx.take_warnings());
            return Err(e);
        }
    };
    notices.extend(cx.take_warnings());
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

/// `QualifiedNameGetCreationNamespace`: the schema a new object named by
/// `names` goes in, and its name.
pub(crate) fn creation_namespace(cx: &Cx, names: &[String]) -> Result<(Oid, String)> {
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (schema, name) = cx.cat.deconstruct_qualified_name(&names)?;
    let ns = match schema {
        // (no USAGE check: only CREATE matters)
        Some("pg_temp") if cx.sp.temp.is_some() => cx.sp.temp.unwrap(),
        Some(s) => cx.cat.get_namespace_oid(s, false)?.unwrap(),
        None => cx.sp.creation.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_SCHEMA,
                "no schema has been selected to create in"
            )
        })?,
    };
    Ok((ns, name.to_string()))
}

/// [`creation_namespace`] for a new type: `InSecurityRestrictedOperation()
/// && isAnyTempNamespace(namespace)` is an error (DefineDomain, DefineEnum,
/// DefineRange).
// matches src/backend/commands/typecmds.c DefineEnum
pub(crate) fn type_creation_namespace(
    cx: &Cx,
    ctx: &QueryCtx,
    names: &[String],
) -> Result<(Oid, String)> {
    if ctx.session.in_security_restricted() {
        let n: Vec<&str> = names.iter().map(String::as_str).collect();
        let (schema, _) = cx.cat.deconstruct_qualified_name(&n)?;
        let temp = match schema {
            Some("pg_temp") => true,
            Some(s) => cx
                .cat
                .get_namespace_oid(s, true)?
                .is_some_and(|o| cx.cat.temp_backend(o).is_some()),
            None => cx
                .sp
                .creation
                .is_some_and(|o| cx.cat.temp_backend(o).is_some()),
        };
        if temp {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "cannot create a type in a temporary schema within security-restricted operation"
            ));
        }
    }
    creation_namespace(cx, names)
}

/// [`type_creation_namespace`] that makes the session's temp namespace for
/// `pg_temp.name` (QualifiedNameGetCreationNamespace's
/// `AccessTempTableNamespace`); `made` gets the catalogs with it.
pub(crate) fn type_creation_namespace_temp(
    cx: &Cx,
    ctx: &QueryCtx,
    names: &[String],
    made: &mut Option<CatalogSnapshot>,
) -> Result<(Oid, String)> {
    match names {
        [s, n] if s == "pg_temp" && cx.sp.temp.is_none() => {
            // (the security-restricted check first; then "pg_temp" isn't there yet)
            type_creation_namespace(cx, ctx, names).or_else(|e| {
                if e.code != sqlstate::UNDEFINED_SCHEMA {
                    return Err(e);
                }
                Ok((crate::utility::access_temp(cx, ctx, made)?, n.clone()))
            })
        }
        _ => type_creation_namespace(cx, ctx, names),
    }
}

/// What `DefineEnum` and friends do about an existing type of the name:
/// move an automatic array type out of the way (`moveArrayTypeName`), else
/// fail. A shell type is left for the caller.
pub(crate) fn make_room(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    name: &str,
    ns: Oid,
) -> Result<Option<CatalogSnapshot>> {
    match cat.typ_by_name(name, ns) {
        Some(t) if t.typisdefined => match cat.move_array_type_name(ctx.xact, t.oid, name, ns)? {
            Some(s) => {
                ctx.xact.command_counter_increment()?;
                Ok(Some(s))
            }
            None => Err(already_exists(name)),
        },
        _ => Ok(None),
    }
}

pub(crate) fn already_exists(name: &str) -> PgError {
    error!(
        sqlstate::DUPLICATE_OBJECT,
        "type \"%s\" already exists", name
    )
}

fn create_enum(cx: &Cx, ctx: &QueryCtx, s: &ast::CreateEnumStmt) -> Result<CatalogSnapshot> {
    let mut made = None;
    let (ns, name) = type_creation_namespace_temp(cx, ctx, &s.type_name, &mut made)?;
    let base = made.as_ref().unwrap_or(cx.cat);
    let moved = make_room(base, ctx, &name, ns)?;
    let cat = moved.as_ref().unwrap_or(base);
    // an existing shell type is filled in
    if cat.typ_by_name(&name, ns).is_some_and(|t| t.typisdefined) {
        return Err(already_exists(&name));
    }
    let (typ, snap) = cat.create_enum(ctx.xact, &name, ns, ctx.role, &s.vals)?;
    ctx.session.enum_type_created(typ);
    Ok(snap)
}

/// `DefineType` for `CREATE TYPE name;`.
fn define_type(cx: &Cx, ctx: &QueryCtx, d: &ast::DefineStmt) -> Result<CatalogSnapshot> {
    let (ns, name) = creation_namespace(cx, &d.defnames)?;
    let moved = make_room(cx.cat, ctx, &name, ns)?;
    let cat = moved.as_ref().unwrap_or(cx.cat);
    let existing = cat.typ_by_name(&name, ns).map(|t| t.oid);
    if !d.definition.is_empty() {
        return crate::basetype::define(cx, ctx, d, cat, &name, ns, existing);
    }
    if existing.is_some() {
        return Err(already_exists(&name));
    }
    Ok(cat.create_shell_type(ctx.xact, &name, ns, ctx.role)?.1)
}

/// `defGetQualifiedName`.
pub(crate) fn qualified_name(d: &ast::DefElem) -> Result<Vec<String>> {
    match &d.arg {
        Some(Node::TypeName(t)) => Ok(t.names.clone()),
        Some(Node::String(s)) => Ok(vec![s.clone()]),
        Some(Node::List(l)) => Ok(l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect()),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "argument of %s must be a name", &d.defname
        )),
    }
}

pub(crate) fn conflicting(cx: &Cx, d: &ast::DefElem) -> PgError {
    cx.pos(
        error!(sqlstate::SYNTAX_ERROR, "conflicting or redundant options"),
        d.location,
    )
}

/// The proc named by `names` taking `argtypes`, as `LookupFuncName`.
pub(crate) fn lookup_func(cx: &Cx, names: &[String], argtypes: &[Oid]) -> Option<Oid> {
    let (schema, n) = match names {
        [n] => (None, n),
        [s, n] => (Some(s), n),
        _ => return None,
    };
    let nsp = schema
        .and_then(|s| cx.cat.namespace_by_name(s))
        .map(|n| n.oid);
    cx.cat
        .procs_named(n)
        .find(|p| p.proargtypes == argtypes && (schema.is_none() || Some(p.pronamespace) == nsp))
        .map(|p| p.oid)
}

pub(crate) fn func_signature(cx: &Cx, names: &[String], argtypes: &[Oid]) -> Msg {
    let args: Vec<String> = argtypes
        .iter()
        .map(|&t| format_type_be(cx.cat, cx.sp, t))
        .collect();
    Msg {
        id: "%s",
        args: args![format!("{}({})", names.join("."), args.join(", "))],
    }
}

pub(crate) fn no_function(cx: &Cx, names: &[String], argtypes: &[Oid]) -> PgError {
    error!(
        sqlstate::UNDEFINED_FUNCTION,
        "function %s does not exist",
        Arg::Msg(func_signature(cx, names, argtypes))
    )
}

/// `DefineRange`.
fn create_range(cx: &Cx, ctx: &QueryCtx, s: &ast::CreateRangeStmt) -> Result<CatalogSnapshot> {
    let (ns, name) = type_creation_namespace(cx, ctx, &s.type_name)?;
    crate::opcmds::check_schema_create(cx.cat, ctx, ns)?;
    let mut moved = make_room(cx.cat, ctx, &name, ns)?;
    let shell = match moved.as_ref().unwrap_or(cx.cat).typ_by_name(&name, ns) {
        Some(t) if t.typisdefined => return Err(already_exists(&name)),
        Some(t) => Some(t.oid),
        None => None,
    };
    let cat = cx.cat;
    let mut subtype = None;
    let (mut opc, mut coll, mut canon, mut diff, mut mr) = (None, None, None, None, None);
    for d in &s.params {
        let dup = |present: bool| {
            if present {
                Err(conflicting(cx, d))
            } else {
                Ok(())
            }
        };
        match d.defname.as_str() {
            "subtype" => {
                dup(subtype.is_some())?;
                let Some(Node::TypeName(t)) = &d.arg else {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "%s requires a parameter", "subtype"
                    ));
                };
                let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
                subtype = Some(
                    cat.typename_type_id(cx.sp, &names, !t.array_bounds.is_empty())
                        .map_err(|e| cx.pos(e, t.location))?,
                );
            }
            "subtype_opclass" => {
                dup(opc.is_some())?;
                opc = Some(qualified_name(d)?);
            }
            "collation" => {
                dup(coll.is_some())?;
                coll = Some(qualified_name(d)?);
            }
            "canonical" => {
                dup(canon.is_some())?;
                canon = Some(qualified_name(d)?);
            }
            "subtype_diff" => {
                dup(diff.is_some())?;
                diff = Some(qualified_name(d)?);
            }
            "multirange_type_name" => {
                dup(mr.is_some())?;
                let (mns, mname) = type_creation_namespace(cx, ctx, &qualified_name(d)?)?;
                crate::opcmds::check_schema_create(cat, ctx, mns)?;
                mr = Some((mname, mns));
            }
            other => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "type attribute \"%s\" not recognized", other
                ));
            }
        }
    }
    let subtype = subtype.ok_or_else(|| {
        error!(
            sqlstate::SYNTAX_ERROR,
            "type attribute \"subtype\" is required"
        )
    })?;
    let st = cat.typ(subtype).unwrap();
    if st.typtype == b'p' {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "range subtype cannot be %s",
            format_type_be(cat, cx.sp, subtype)
        ));
    }
    if !ctx.superuser && !cat.object_aclcheck(1247, subtype, ctx.role, catalog::ACL_USAGE) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for type %s",
            format_type_be(cat, cx.sp, subtype)
        ));
    }
    // findRangeSubOpclass
    let subopclass = match &opc {
        Some(names) => {
            let n = names.last().unwrap();
            let o = cat
                .rows
                .opclass
                .iter()
                .find(|o| o.opcmethod == BTREE_AM && &o.opcname == n)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "operator class \"%s\" does not exist for access method \"%s\"",
                        n,
                        "btree"
                    )
                })?;
            if !cat.is_binary_coercible(subtype, o.opcintype) {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "operator class \"%s\" does not accept data type %s",
                    names.join("."),
                    format_type_be(cat, cx.sp, subtype)
                ));
            }
            o.oid
        }
        None => cat.default_opclass(subtype, BTREE_AM)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "data type %s has no default operator class for access method \"%s\"",
                format_type_be(cat, cx.sp, subtype),
                "btree"
            )
            .hint(
                "You must specify an operator class for the range type or define a default operator class for the subtype.",
                args![],
            )
        })?,
    };
    let collation = if st.typcollation != 0 {
        match &coll {
            Some(names) => {
                let n = names.last().unwrap();
                let enc = cat.database(cat.db.oid).map_or(6, |d| d.encoding);
                cat.rows
                    .collation
                    .iter()
                    .find(|c| &c.collname == n && (c.collencoding == -1 || c.collencoding == enc))
                    .map(|c| c.oid)
                    .ok_or_else(|| {
                        error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "collation \"%s\" for encoding \"%s\" does not exist",
                            n,
                            catalog::encoding_name(enc)
                        )
                    })?
            }
            None => st.typcollation,
        }
    } else {
        if coll.is_some() {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "range collation specified but subtype does not support collation"
            ));
        }
        0
    };
    let canonical = match &canon {
        Some(names) => {
            let Some(shell) = shell else {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "cannot specify a canonical function without a pre-created shell type"
                )
                .hint(
                    "Create the type as a shell type, then create its canonicalization function, then do a full CREATE TYPE.",
                    args![],
                ));
            };
            let f =
                lookup_func(cx, names, &[shell]).ok_or_else(|| no_function(cx, names, &[shell]))?;
            let p = cat.proc(f).unwrap();
            if p.prorettype != shell {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "range canonical function %s must return range type",
                    Arg::Msg(func_signature(cx, names, &[shell]))
                ));
            }
            if p.provolatile != b'i' {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "range canonical function %s must be immutable",
                    Arg::Msg(func_signature(cx, names, &[shell]))
                ));
            }
            f
        }
        None => 0,
    };
    let subdiff = match &diff {
        Some(names) => {
            let a = [subtype, subtype];
            let f = lookup_func(cx, names, &a).ok_or_else(|| no_function(cx, names, &a))?;
            let p = cat.proc(f).unwrap();
            if p.prorettype != 701 {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "range subtype diff function %s must return type %s",
                    Arg::Msg(func_signature(cx, names, &a)),
                    "double precision"
                ));
            }
            if p.provolatile != b'i' {
                return Err(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "range subtype diff function %s must be immutable",
                    Arg::Msg(func_signature(cx, names, &a))
                ));
            }
            f
        }
        None => 0,
    };
    if let Some((n, mns)) = &mr
        && let Some(m2) = make_room(moved.as_ref().unwrap_or(cx.cat), ctx, n, *mns)?
    {
        moved = Some(m2);
    }
    let cat = moved.as_ref().unwrap_or(cx.cat);
    let def = RangeDef {
        name,
        namespace: ns,
        owner: ctx.role,
        subtype,
        subopclass,
        collation,
        canonical,
        subdiff,
        multirange_name: mr,
    };
    Ok(cat.create_range(ctx.xact, &def)?.1)
}

/// The type named by `names`, which must exist.
fn type_by_names(cx: &Cx, names: &[String]) -> Result<Oid> {
    let n: Vec<&str> = names.iter().map(String::as_str).collect();
    cx.cat.typename_type_id(cx.sp, &n, false)
}

/// `AlterEnum`.
fn alter_enum(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterEnumStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let typ = type_by_names(cx, &a.type_name)?;
    let t = cx.cat.typ(typ).unwrap();
    // checkEnumOwner
    if t.typtype != b'e' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "%s is not an enum",
            format_type_be(cx.cat, cx.sp, typ)
        ));
    }
    if !ctx.superuser && t.typowner != ctx.role {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of type %s",
            format_type_be(cx.cat, cx.sp, typ)
        ));
    }
    match &a.old_val {
        Some(old) => Ok(Some(
            cx.cat.rename_enum_label(ctx.xact, typ, old, &a.new_val)?,
        )),
        None => {
            let r = cx.cat.add_enum_label(
                ctx.xact,
                typ,
                &a.new_val,
                a.new_val_neighbor.as_deref(),
                a.new_val_is_after,
                a.skip_if_new_val_exists,
            )?;
            if let Some(snap) = &r
                && let Some(e) = snap.enums_of(typ).find(|e| e.enumlabel == a.new_val)
            {
                ctx.session.enum_value_added(typ, e.oid);
            }
            if r.is_none() {
                notices.push(report!(
                    Notice,
                    sqlstate::DUPLICATE_OBJECT,
                    "enum label \"%s\" already exists, skipping",
                    &a.new_val
                ));
            }
            Ok(r)
        }
    }
}

// --- DROP TYPE ---------------------------------------------------------------------

/// `getObjectDescription`.
pub(crate) fn describe(cx: &Cx, (class, obj, sub): ObjAddr) -> Msg {
    let cat = cx.cat;
    let rel = |relid: Oid| -> String {
        let Some(r) = cat.rel(relid) else {
            return relid.to_string();
        };
        let q = |s: &str| guc::quote_identifier(s, false);
        if cat.relation_is_visible(cx.sp, relid) {
            q(&r.relname)
        } else {
            let nsp = cat
                .namespace(r.relnamespace)
                .map_or("", |n| n.nspname.as_str());
            format!("{}.{}", q(nsp), q(&r.relname))
        }
    };
    match class {
        PG_TYPE => Msg {
            id: "type %s",
            args: args![format_type_be(cat, cx.sp, obj)],
        },
        PG_PROC => Msg {
            id: "function %s",
            args: args![format_procedure(cx, obj)],
        },
        PG_CAST => {
            let c = cat.rows.cast.iter().find(|c| c.oid == obj);
            Msg {
                id: "cast from %s to %s",
                args: args![
                    format_type_be(cat, cx.sp, c.map_or(0, |c| c.castsource)),
                    format_type_be(cat, cx.sp, c.map_or(0, |c| c.casttarget))
                ],
            }
        }
        catalog::PG_TRANSFORM => {
            let t = cat.transform(obj);
            Msg {
                id: "transform for %s language %s",
                args: args![
                    format_type_be(cat, cx.sp, t.map_or(0, |t| t.trftype)),
                    t.and_then(|t| cat.language(t.trflang))
                        .map_or(String::new(), |l| l.lanname.clone())
                ],
            }
        }
        PG_ATTRDEF => {
            let d = cat.rows.attrdef.iter().find(|d| d.oid == obj);
            let col = d
                .and_then(|d| cat.attribute(d.adrelid, d.adnum))
                .map_or(String::new(), |a| a.attname.clone());
            Msg {
                id: "default value for column %s of table %s",
                args: args![col, d.map_or(String::new(), |d| rel(d.adrelid))],
            }
        }
        PG_NAMESPACE => Msg {
            id: "schema %s",
            args: args![cat.namespace(obj).map_or("", |n| n.nspname.as_str())],
        },
        catalog::PG_EXTENSION => Msg {
            id: "extension %s",
            args: args![cat.extension_by_oid(obj).map_or("", |e| e.extname.as_str())],
        },
        catalog::PG_TRIGGER => {
            let t = cat.trigger(obj);
            Msg {
                id: "trigger %s on %s",
                args: vec![
                    Arg::from(t.map_or("", |t| t.tgname.as_str())),
                    Arg::Msg(describe(cx, (PG_CLASS, t.map_or(0, |t| t.tgrelid), 0))),
                ],
            }
        }
        catalog::PG_FOREIGN_DATA_WRAPPER
        | catalog::PG_FOREIGN_SERVER
        | catalog::PG_USER_MAPPING => crate::foreigncmds::describe(cx, class, obj),
        catalog::PG_DEFAULT_ACL => crate::grantcmds::describe_default_acl(cat, obj),
        catalog::PG_EVENT_TRIGGER => Msg {
            id: "event trigger %s",
            args: args![cat.event_trigger(obj).map_or("", |e| e.evtname.as_str())],
        },
        catalog::PG_PUBLICATION
        | catalog::PG_PUBLICATION_REL
        | catalog::PG_PUBLICATION_NAMESPACE => crate::publicationcmds::describe(cx, class, obj),
        catalog::PG_PARAMETER_ACL => Msg {
            id: "parameter %s",
            args: args![
                (cat.rows.parameter_acl.iter().find(|p| p.oid == obj))
                    .map_or("", |p| p.parname.as_str())
            ],
        },
        catalog::PG_SUBSCRIPTION => Msg {
            id: "subscription %s",
            args: args![
                cat.subscription_by_oid(obj)
                    .map_or("", |s| s.subname.as_str())
            ],
        },
        catalog::PG_STATISTIC_EXT => crate::statscmds::describe(cx, obj),
        catalog::PG_POLICY => {
            let p = cat.rows.policy.iter().find(|p| p.oid == obj);
            Msg {
                id: "policy %s on %s",
                args: vec![
                    Arg::from(p.map_or("", |p| p.polname.as_str())),
                    Arg::Msg(describe(cx, (PG_CLASS, p.map_or(0, |p| p.polrelid), 0))),
                ],
            }
        }
        PG_REWRITE => {
            let r = cat.rows.rewrite.iter().find(|r| r.oid == obj);
            Msg {
                id: "rule %s on %s",
                args: vec![
                    Arg::from(r.map_or("", |r| r.rulename.as_str())),
                    Arg::Msg(describe(cx, (PG_CLASS, r.map_or(0, |r| r.ev_class), 0))),
                ],
            }
        }
        PG_CONSTRAINT => {
            let c = cat.constraint(obj);
            let name = c.map_or("", |c| c.conname.as_str());
            match c {
                Some(c) if c.conrelid != 0 => Msg {
                    id: "constraint %s on %s",
                    args: vec![
                        Arg::from(name),
                        Arg::Msg(describe(cx, (PG_CLASS, c.conrelid, 0))),
                    ],
                },
                // domain constraints have no "on" part
                Some(_) | None => Msg {
                    id: "constraint %s",
                    args: args![name],
                },
            }
        }
        PG_CLASS if sub != 0 => {
            let col = cat
                .attribute(obj, sub as i16)
                .map_or(String::new(), |a| a.attname.clone());
            Msg {
                id: "column %s of %s",
                args: vec![Arg::from(col), Arg::Msg(describe(cx, (PG_CLASS, obj, 0)))],
            }
        }
        PG_CLASS => {
            let id = match cat.rel(obj).map(|r| r.relkind) {
                Some(b'c') => "composite type %s",
                Some(b'v') => "view %s",
                Some(b'm') => "materialized view %s",
                Some(b'i' | b'I') => "index %s",
                Some(b'S') => "sequence %s",
                Some(b'f') => "foreign table %s",
                _ => "table %s",
            };
            Msg {
                id,
                args: args![rel(obj)],
            }
        }
        catalog::PG_OPERATOR
        | catalog::PG_OPCLASS
        | catalog::PG_OPFAMILY
        | catalog::PG_AMOP
        | catalog::PG_AMPROC => crate::opcmds::describe(cx, class, obj),
        catalog::PG_COLLATION => crate::collationcmds::describe(cx, obj),
        catalog::PG_CONVERSION => crate::conversioncmds::describe(cx, obj),
        catalog::PG_LANGUAGE => Msg {
            id: "language %s",
            args: args![
                cat.language(obj)
                    .map_or(String::new(), |l| l.lanname.clone())
            ],
        },
        catalog::PG_AM => Msg {
            id: "access method %s",
            args: args![
                (cat.rows.am.iter())
                    .find(|a| a.oid == obj)
                    .map_or(String::new(), |a| a.amname.clone())
            ],
        },
        catalog::PG_TS_DICT
        | catalog::PG_TS_CONFIG
        | catalog::PG_TS_TEMPLATE
        | catalog::PG_TS_PARSER => crate::tsearchcmds::describe(cx, class, obj),
        1260 => Msg {
            id: "role %s",
            args: args![cat.authid(obj).map_or("", |r| r.rolname.as_str())],
        },
        1261 => {
            let m = cat.rows.auth_members.iter().find(|m| m.oid == obj);
            let role = |r: Oid| cat.authid(r).map_or(String::new(), |a| a.rolname.clone());
            Msg {
                id: "membership of role %s in role %s",
                args: args![
                    role(m.map_or(0, |m| m.member)),
                    role(m.map_or(0, |m| m.roleid))
                ],
            }
        }
        catalog::PG_DATABASE_RELID => Msg {
            id: "database %s",
            args: args![cat.database(obj).map_or("", |d| d.datname.as_str())],
        },
        _ => Msg {
            id: "object %u of catalog %u",
            args: args![obj, class],
        },
    }
}

/// `DROP TYPE` (`RemoveObjects` + `performMultipleDeletions`).
fn drop_types(
    cx: &Cx,
    ctx: &QueryCtx,
    stmt: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut roots: Vec<ObjAddr> = Vec::new();
    for obj in &stmt.objects {
        let Node::TypeName(t) = obj else {
            return Err(not_supported("this DROP target"));
        };
        let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
        let (schema, tname) = cat.deconstruct_qualified_name(&names)?;
        let nsp = match schema {
            Some(s) => cat.lookup_explicit_namespace(cx.sp, s, stmt.missing_ok)?,
            None => None,
        };
        let found = match (schema, nsp) {
            (Some(_), Some(_)) | (None, _) => {
                cat.lookup_type_name(cx.sp, &names, !t.array_bounds.is_empty(), stmt.missing_ok)?
            }
            (Some(_), None) => None,
        };
        let Some(typ) = found else {
            // DropErrorMsgNonExistent
            match (schema, nsp) {
                (Some(s), None) if stmt.missing_ok => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "schema \"%s\" does not exist, skipping",
                    s
                )),
                _ if stmt.missing_ok => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "type \"%s\" does not exist, skipping",
                    t.names.join(".")
                )),
                _ => {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "type \"%s\" does not exist",
                        t.names.join(".")
                    ));
                }
            }
            let _ = tname;
            continue;
        };
        let ty = cat.typ(typ).unwrap();
        if stmt.remove_type == ObjectType::Domain && ty.typtype != b'd' {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a domain",
                t.names.join(".")
            ));
        }
        if !ctx.superuser && ty.typowner != ctx.role {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be owner of type %s",
                format_type_be(cat, cx.sp, typ)
            ));
        }
        if !roots.contains(&(PG_TYPE, typ, 0)) {
            roots.push((PG_TYPE, typ, 0));
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = stmt.behavior == DropBehavior::Cascade;
    perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}

/// `performMultipleDeletions` of `roots`: what depends on them is an
/// error (or, with `cascade`, goes along with a NOTICE).
pub(crate) fn perform_deletion(
    cx: &Cx,
    ctx: &QueryCtx,
    roots: &[ObjAddr],
    cascade: bool,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    // an extension's member can only go with its extension (an extension
    // script may drop its own members)
    if ctx.session.creating_extension.get() == 0 {
        for &r in roots.iter().filter(|r| r.2 == 0) {
            if let Some(e) = cat.extension_of_object(ctx.xact, r)?
                && !roots.contains(&(catalog::PG_EXTENSION, e, 0))
            {
                let ext = (catalog::PG_EXTENSION, e, 0);
                return Err(error!(
                    sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                    "cannot drop %s because %s requires it",
                    Arg::Msg(describe(cx, r)),
                    Arg::Msg(describe(cx, ext))
                )
                .hint(
                    "You can drop %s instead.",
                    vec![Arg::Msg(describe(cx, ext))],
                ));
            }
        }
    }
    // dropcmds.c RemoveObjects: note a temp namespace's objects
    let temp = ctx.session.temp_namespace(ctx.xact);
    if temp.is_some() && (roots.iter()).any(|&r| crate::objaddr::object_namespace(cat, r) == temp) {
        ctx.xact.note_temp_access();
    }
    // dependency.c performMultipleDeletions / findDependentObjects:
    // AcquireDeletionLock on each object to delete. A wait before the
    // statement wrote anything retries it on the catalogs the holder
    // committed (stock rechecks the pg_depend tuple). Relations named
    // were locked by the caller (in the mode DROP ... CONCURRENTLY wants).
    for &r in roots.iter().filter(|r| r.0 != catalog::PG_CLASS_RELID) {
        cat.acquire_deletion_lock(ctx.xact, r)?;
    }
    let (plan, blocked) = cat.find_dependent_objects(ctx.xact, roots, cascade)?;
    for (o, _, _) in plan.objects.iter().filter(|p| !roots.contains(&p.0)) {
        cat.acquire_deletion_lock(ctx.xact, *o)?;
    }
    // findDependentObjects: IsPinnedObject
    // matches src/backend/catalog/dependency.c findDependentObjects
    if let Some((o, _, _)) = plan
        .objects
        .iter()
        // (a named object has its own permission and pinned checks first)
        .find(|(o, _, _)| !roots.contains(o) && catalog::object_is_pinned(o.0, o.1))
    {
        return Err(error!(
            sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
            "cannot drop %s because it is required by the database system",
            Arg::Msg(describe(cx, *o))
        ));
    }
    // An object that is internally part of another can't be dropped alone.
    for (o, from, k) in &plan.objects {
        if *k == b'I'
            && let Some(f) = from
            && roots.contains(f)
            && !roots.contains(o)
        {
            // `from` is the root, `o` its owner: "cannot drop X because Y requires it"
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop %s because %s requires it",
                Arg::Msg(describe(cx, *f)),
                Arg::Msg(describe(cx, *o))
            )
            .hint("You can drop %s instead.", vec![Arg::Msg(describe(cx, *o))]));
        }
    }
    // matches src/backend/catalog/dependency.c findDependentObjects: doDeletion
    // can't remove a dependent in a shared catalog (only subscriptions have
    // pg_depend dependents there)
    for (o, from, _) in &plan.objects {
        if o.0 == catalog::PG_SUBSCRIPTION
            && let Some(f) = from
        {
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop %s because %s depends on it",
                Arg::Msg(describe(cx, *f)),
                Arg::Msg(describe(cx, *o))
            )
            .hint("Drop %s first.", vec![Arg::Msg(describe(cx, *o))]));
        }
    }
    // a sub-object (a column) goes unreported with its whole object
    // (DEPFLAG_SUBOBJECT in reportDependentObjects)
    let blocked: Vec<_> = blocked
        .into_iter()
        .filter(|(o, _)| !(o.2 != 0 && plan.objects.iter().any(|p| p.0 == (o.0, o.1, 0))))
        .collect();
    if !blocked.is_empty() {
        let first = roots[0];
        let mut detail: Option<Arg> = None;
        for (dep, refd) in blocked.iter().take(100) {
            let line = Arg::Msg(Msg {
                id: "%s depends on %s",
                args: vec![Arg::Msg(describe(cx, *dep)), Arg::Msg(describe(cx, *refd))],
            });
            detail = Some(match detail {
                None => line,
                Some(d) => Arg::Msg(Msg {
                    id: "%s\n%s",
                    args: vec![d, line],
                }),
            });
        }
        if blocked.len() > 100 {
            let rest = (blocked.len() - 100) as i32;
            detail = detail.map(|d| {
                Arg::Msg(Msg {
                    id: "%s%s",
                    args: vec![
                        d,
                        Arg::Msg(Msg {
                            id: if rest == 1 {
                                "\nand %d other object (see server log for list)"
                            } else {
                                "\nand %d other objects (see server log for list)"
                            },
                            args: vec![Arg::from(rest)],
                        }),
                    ],
                })
            });
        }
        let e = if roots.len() == 1 {
            error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop %s because other objects depend on it",
                Arg::Msg(describe(cx, first))
            )
        } else {
            error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop desired object(s) because other objects depend on them"
            )
        };
        return Err(e.detail("%s", vec![detail.unwrap()]).hint(
            "Use DROP ... CASCADE to drop the dependent objects too.",
            args![],
        ));
    }
    // NOTICE for the objects CASCADE takes besides the ones named and
    // their automatic and internal parts.
    let extra: Vec<Msg> = plan
        .objects
        .iter()
        // a sub-object (a column) goes unreported with its whole object
        // (DEPFLAG_SUBOBJECT in reportDependentObjects)
        .filter(|(o, _, k)| {
            *k == b'n'
                && !roots.contains(o)
                && !(o.2 != 0 && plan.objects.iter().any(|p| p.0 == (o.0, o.1, 0)))
        })
        .map(|(o, _, _)| describe(cx, *o))
        .collect();
    match extra.len() {
        0 => {}
        1 => notices.push(report!(
            Notice,
            sqlstate::SUCCESSFUL_COMPLETION,
            "drop cascades to %s",
            Arg::Msg(extra[0].clone())
        )),
        n => {
            let mut detail: Option<Arg> = None;
            // reportDependentObjects: MAX_REPORTED_DEPS lines, then a count
            for m in extra.iter().take(100) {
                let line = Arg::Msg(Msg {
                    id: "drop cascades to %s",
                    args: vec![Arg::Msg(m.clone())],
                });
                detail = Some(match detail {
                    None => line,
                    Some(d) => Arg::Msg(Msg {
                        id: "%s\n%s",
                        args: vec![d, line],
                    }),
                });
            }
            if n > 100 {
                let rest = (n - 100) as i32;
                detail = detail.map(|d| {
                    Arg::Msg(Msg {
                        id: "%s%s",
                        args: vec![
                            d,
                            Arg::Msg(Msg {
                                id: if rest == 1 {
                                    "\nand %d other object (see server log for list)"
                                } else {
                                    "\nand %d other objects (see server log for list)"
                                },
                                args: vec![Arg::from(rest)],
                            }),
                        ],
                    })
                });
            }
            notices.push(
                report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "drop cascades to %d other objects",
                    n as i32
                )
                .detail("%s", vec![detail.unwrap()]),
            );
        }
    }
    let snap = cat.drop_type_objects(ctx.xact, &plan)?;
    ctx.xact.command_counter_increment()?;
    Ok(snap)
}
