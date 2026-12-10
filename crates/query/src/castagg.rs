//! `CREATE CAST` (functioncmds.c `CreateCast`), `CREATE TRANSFORM`
//! (`CreateTransform`) and `CREATE [OR REPLACE]
//! AGGREGATE` (aggregatecmds.c `DefineAggregate`, pg_aggregate.c
//! `AggregateCreate`). The rows are written by `catalog::castagg`.
//!
//! Not here: the btree check of `SORTOP`, ACL checks on the support
//! functions and types.

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_be, not_supported};
use crate::typecmds::{creation_namespace, func_signature, no_function, qualified_name};
use crate::utility::UtilityResult;
use catalog::{AggDef, CatalogSnapshot};
use errors::{Arg, PgError, Result, Severity, args, error, report, sqlstate};
use parser::ast::{self, DefElem, Node, ObjectType, Stmt, TypeName};
use storage::Oid;

const BOOL: Oid = 16;
const INT4: Oid = 23;
const INTERNAL: Oid = 2281;
const BYTEA: Oid = 17;
const ANY: Oid = 2276;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateCast(_) | Stmt::CreateTransform(_) => true,
        Stmt::Drop(d) => matches!(d.remove_type, ObjectType::Cast | ObjectType::Transform),
        Stmt::Define(d) => d.kind == ObjectType::Aggregate,
        _ => false,
    }
}

pub fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateCast(_) => "CREATE CAST",
        Stmt::CreateTransform(_) => "CREATE TRANSFORM",
        Stmt::Drop(d) if d.remove_type == ObjectType::Transform => "DROP TRANSFORM",
        Stmt::Drop(_) => "DROP CAST",
        _ => "CREATE AGGREGATE",
    }
}

pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            tag(stmt)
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
    let catalog = match stmt {
        Stmt::CreateCast(c) => Some(create_cast(&cx, ctx, c)?),
        Stmt::CreateTransform(t) => Some(create_transform(&cx, ctx, t)?),
        Stmt::Drop(d) if d.remove_type == ObjectType::Transform => {
            drop_transforms(&cx, ctx, d, &mut notices)?
        }
        Stmt::Drop(d) => drop_casts(&cx, ctx, d, &mut notices)?,
        Stmt::Define(d) => Some(define_aggregate(&cx, ctx, d)?),
        _ => unreachable!(),
    };
    notices.extend(cx.take_warnings());
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

fn type_id(cx: &Cx, t: &TypeName) -> Result<Oid> {
    let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
    // typenameTypeId(NULL, ...): no error position
    cx.cat
        .typename_type_id(cx.sp, &names, !t.array_bounds.is_empty())
}

/// An argument type of CREATE AGGREGATE (`interpret_function_parameter_list`).
fn arg_type_id(cx: &Cx, t: &TypeName) -> Result<Oid> {
    let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
    if cx
        .cat
        .lookup_type_name(cx.sp, &names, !t.array_bounds.is_empty(), false)?
        .is_none()
    {
        return Err(cx.pos(
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "type %s does not exist",
                type_str(t)
            ),
            t.location,
        ));
    }
    type_id(cx, t).map_err(|e| cx.pos(e, t.location))
}

fn type_str(t: &TypeName) -> String {
    t.names.join(".") + if t.array_bounds.is_empty() { "" } else { "[]" }
}

/// `IsBinaryCoercibleWithCast`: whether, and through which cast.
fn binary_coercible(cat: &CatalogSnapshot, from: Oid, to: Oid) -> Option<Oid> {
    if from == to {
        return Some(0);
    }
    if !cat.is_binary_coercible(from, to) {
        return None;
    }
    Some(
        cat.cast(from, to)
            .filter(|c| c.castmethod == b'b')
            .map_or(0, |c| c.oid),
    )
}

/// DROP CAST (`RemoveObjects`: `get_object_address` for a cast,
/// `check_object_ownership`, `performMultipleDeletions`).
fn drop_casts(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut roots = Vec::new();
    for obj in &s.objects {
        let Node::List(l) = obj else {
            return Err(not_supported("this DROP target"));
        };
        let [Node::TypeName(src), Node::TypeName(tgt)] = &l[..] else {
            return Err(not_supported("this DROP target"));
        };
        let lookup = |t: &TypeName| {
            let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
            cat.lookup_type_name(cx.sp, &names, !t.array_bounds.is_empty(), s.missing_ok)
        };
        let (a, b) = (lookup(src)?, lookup(tgt)?);
        if !s.missing_ok {
            for (t, id) in [(src, a), (tgt, b)] {
                if id.is_none() {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "type \"%s\" does not exist",
                        t.names.join(".")
                    ));
                }
            }
        }
        let cast = match (a, b) {
            (Some(a), Some(b)) => match cat.cast(a, b) {
                Some(c) => Some(c.oid),
                None if s.missing_ok => None,
                None => {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "cast from type %s to type %s does not exist",
                        format_type_be(cat, cx.sp, a),
                        format_type_be(cat, cx.sp, b)
                    ));
                }
            },
            _ => None,
        };
        let Some(cast) = cast else {
            // does_not_exist_skipping
            let skip = |id: &'static str, a: Vec<errors::Arg>| {
                PgError::new(
                    errors::Severity::Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    id,
                    a,
                )
            };
            let missing = |t: &TypeName| -> Option<PgError> {
                let names: Vec<&str> = t.names.iter().map(String::as_str).collect();
                let found = cat
                    .lookup_type_name(cx.sp, &names, !t.array_bounds.is_empty(), true)
                    .ok()
                    .flatten();
                if found.is_some() {
                    return None;
                }
                let n = t.names.len();
                if n >= 2 && cat.namespace_by_name(&t.names[n - 2]).is_none() {
                    return Some(skip(
                        "schema \"%s\" does not exist, skipping",
                        args![t.names[n - 2].clone()],
                    ));
                }
                Some(skip(
                    "type \"%s\" does not exist, skipping",
                    args![crate::funccmds::type_name_to_string(t)],
                ))
            };
            notices.push(missing(src).or_else(|| missing(tgt)).unwrap_or_else(|| {
                skip(
                    "cast from type %s to type %s does not exist, skipping",
                    args![
                        crate::funccmds::type_name_to_string(src),
                        crate::funccmds::type_name_to_string(tgt)
                    ],
                )
            }));
            continue;
        };
        let (a, b) = (a.unwrap(), b.unwrap());
        if !crate::aclchk::owns(ctx, cat.typ(a).unwrap().typowner)
            && !crate::aclchk::owns(ctx, cat.typ(b).unwrap().typowner)
        {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be owner of type %s or type %s",
                format_type_be(cat, cx.sp, a),
                format_type_be(cat, cx.sp, b)
            ));
        }
        let root = (2605, cast, 0);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    crate::typecmds::perform_deletion(
        cx,
        ctx,
        &roots,
        s.behavior == ast::DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}

/// `CreateCast`.
fn create_cast(cx: &Cx, ctx: &QueryCtx, s: &ast::CreateCastStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let (src, tgt) = (type_id(cx, &s.sourcetype)?, type_id(cx, &s.targettype)?);
    let (st, tt) = (cat.typ(src).unwrap(), cat.typ(tgt).unwrap());
    if st.typtype == b'p' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "source data type %s is a pseudo-type",
            type_str(&s.sourcetype)
        ));
    }
    if tt.typtype == b'p' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "target data type %s is a pseudo-type",
            type_str(&s.targettype)
        ));
    }
    if !crate::aclchk::owns(ctx, st.typowner) && !crate::aclchk::owns(ctx, tt.typowner) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of type %s or type %s",
            format_type_be(cat, cx.sp, src),
            format_type_be(cat, cx.sp, tgt)
        ));
    }
    for t in [src, tgt] {
        if !ctx.superuser && !cat.object_aclcheck(1247, t, ctx.role, catalog::ACL_USAGE) {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied for type %s",
                format_type_be(cat, cx.sp, t)
            ));
        }
    }
    if st.typtype == b'd' {
        cx.warnings.borrow_mut().push(report!(
            Warning,
            sqlstate::WRONG_OBJECT_TYPE,
            "cast will be ignored because the source data type is a domain"
        ));
    } else if tt.typtype == b'd' {
        cx.warnings.borrow_mut().push(report!(
            Warning,
            sqlstate::WRONG_OBJECT_TYPE,
            "cast will be ignored because the target data type is a domain"
        ));
    }
    let method = if s.func.is_some() {
        b'f'
    } else if s.inout {
        b'i'
    } else {
        b'b'
    };
    let (mut funcid, mut nargs, mut incast, mut outcast) = (0, 0, 0, 0);
    let bad = |msg: &'static str| {
        PgError::new(
            errors::Severity::Error,
            sqlstate::INVALID_OBJECT_DEFINITION,
            msg,
            args![],
        )
    };
    if let Some(f) = &s.func {
        funcid =
            crate::funccmds::lookup_func_with_args(cx, ObjectType::Function, f, false)?.unwrap();
        let p = cat.proc(funcid).unwrap();
        nargs = p.proargtypes.len();
        if !(1..=3).contains(&nargs) {
            return Err(bad("cast function must take one to three arguments"));
        }
        incast = binary_coercible(cat, src, p.proargtypes[0]).ok_or_else(|| {
            bad("argument of cast function must match or be binary-coercible from source data type")
        })?;
        if nargs > 1 && p.proargtypes[1] != INT4 {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "second argument of cast function must be type %s", "integer"
            ));
        }
        if nargs > 2 && p.proargtypes[2] != BOOL {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "third argument of cast function must be type %s", "boolean"
            ));
        }
        outcast = binary_coercible(cat, p.prorettype, tgt).ok_or_else(|| {
            bad("return data type of cast function must match or be binary-coercible to target data type")
        })?;
        if p.prokind != b'f' {
            return Err(bad("cast function must be a normal function"));
        }
        if p.proretset {
            return Err(bad("cast function must not return a set"));
        }
    }
    if method == b'b' {
        if !ctx.superuser {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be superuser to create a cast WITHOUT FUNCTION"
            ));
        }
        if (st.typlen, st.typbyval, st.typalign) != (tt.typlen, tt.typbyval, tt.typalign) {
            return Err(bad(
                "source and target data types are not physically compatible",
            ));
        }
        let kinds = |k: &[u8]| k.contains(&st.typtype) || k.contains(&tt.typtype);
        if kinds(b"c") {
            return Err(bad("composite data types are not binary-compatible"));
        }
        if st.typelem != 0 && st.typlen == -1 || tt.typelem != 0 && tt.typlen == -1 {
            return Err(bad("array data types are not binary-compatible"));
        }
        if kinds(b"rm") {
            return Err(bad("range data types are not binary-compatible"));
        }
        if kinds(b"e") {
            return Err(bad("enum data types are not binary-compatible"));
        }
        if kinds(b"d") {
            return Err(bad(
                "domain data types must not be marked binary-compatible",
            ));
        }
    }
    if src == tgt && nargs < 2 {
        return Err(bad("source data type and target data type are the same"));
    }
    let context = match s.context {
        ast::CoercionContext::Implicit => b'i',
        ast::CoercionContext::Assignment => b'a',
        _ => b'e',
    };
    if cat.cast(src, tgt).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "cast from type %s to type %s already exists",
            format_type_be(cat, cx.sp, src),
            format_type_be(cat, cx.sp, tgt)
        ));
    }
    Ok(cat
        .cast_create(ctx.xact, src, tgt, funcid, incast, outcast, context, method)?
        .1)
}

/// `check_transform_function`.
fn check_transform_function(p: &catalog::PgProc) -> Result<()> {
    let bad = |msg: &'static str| {
        PgError::new(
            Severity::Error,
            sqlstate::INVALID_OBJECT_DEFINITION,
            msg,
            args![],
        )
    };
    if p.provolatile == b'v' {
        return Err(bad("transform function must not be volatile"));
    }
    if p.prokind != b'f' {
        return Err(bad("transform function must be a normal function"));
    }
    if p.proretset {
        return Err(bad("transform function must not return a set"));
    }
    if p.proargtypes.len() != 1 {
        return Err(bad("transform function must take one argument"));
    }
    if p.proargtypes[0] != INTERNAL {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "first argument of transform function must be type %s", "internal"
        ));
    }
    Ok(())
}

/// `CreateTransform`.
fn create_transform(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateTransformStmt,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    // typenameTypeId(NULL, ...): no error position
    let names: Vec<&str> = s.type_name.names.iter().map(String::as_str).collect();
    let typeid = cat.typename_type_id(cx.sp, &names, !s.type_name.array_bounds.is_empty())?;
    let t = cat.typ(typeid).unwrap();
    if t.typtype == b'p' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "data type %s is a pseudo-type",
            crate::funccmds::type_name_to_string(&s.type_name)
        ));
    }
    if t.typtype == b'd' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "data type %s is a domain",
            crate::funccmds::type_name_to_string(&s.type_name)
        ));
    }
    if !crate::aclchk::owns(ctx, t.typowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Type,
            &format_type_be(cat, cx.sp, typeid),
        ));
    }
    if !ctx.superuser && !cat.object_aclcheck(1247, typeid, ctx.role, catalog::ACL_USAGE) {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::Type,
            &format_type_be(cat, cx.sp, typeid),
        ));
    }
    let lang = cat.language_by_name(&s.lang).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "language \"%s\" does not exist",
            s.lang.as_str()
        )
    })?;
    let langid = lang.oid;
    if !ctx.superuser && !cat.object_aclcheck(2612, langid, ctx.role, catalog::ACL_USAGE) {
        return Err(crate::aclchk::aclcheck_error(ObjectType::Language, &s.lang));
    }
    // each function: ownership, EXECUTE, the return type, its shape
    let func = |f: &Option<ast::ObjectWithArgs>, from: bool| -> Result<Oid> {
        let Some(f) = f else { return Ok(0) };
        let id =
            crate::funccmds::lookup_func_with_args(cx, ObjectType::Function, f, false)?.unwrap();
        let p = cat.proc(id).unwrap();
        let name = f.objname.join(".");
        if !crate::aclchk::owns(ctx, p.proowner) {
            return Err(crate::aclchk::not_owner_error(ObjectType::Function, &name));
        }
        if !ctx.superuser && !cat.object_aclcheck(1255, id, ctx.role, catalog::ACL_EXECUTE) {
            return Err(crate::aclchk::aclcheck_error(ObjectType::Function, &name));
        }
        if from && p.prorettype != INTERNAL {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "return data type of FROM SQL function must be %s", "internal"
            ));
        }
        if !from && p.prorettype != typeid {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "return data type of TO SQL function must be the transform data type"
            ));
        }
        check_transform_function(p)?;
        Ok(id)
    };
    let fromsql = func(&s.fromsql, true)?;
    let tosql = func(&s.tosql, false)?;
    let old = cat.transform_by_type_lang(typeid, langid).map(|t| t.oid);
    if old.is_some() && !s.replace {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "transform for type %s language \"%s\" already exists",
            format_type_be(cat, cx.sp, typeid),
            s.lang.as_str()
        ));
    }
    Ok(cat
        .transform_create(ctx.xact, typeid, langid, fromsql, tosql, old)?
        .1)
}

/// DROP TRANSFORM (`get_object_address` for a transform, ownership of its
/// type, `performMultipleDeletions`).
fn drop_transforms(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let mut roots = Vec::new();
    for obj in &s.objects {
        let Node::List(l) = obj else {
            return Err(not_supported("this DROP target"));
        };
        let [Node::TypeName(tn), Node::String(lang)] = &l[..] else {
            return Err(not_supported("this DROP target"));
        };
        let names: Vec<&str> = tn.names.iter().map(String::as_str).collect();
        let array = !tn.array_bounds.is_empty();
        let typ = if s.missing_ok {
            cat.lookup_type_name(cx.sp, &names, array, true)
        } else {
            cat.typename_type_id(cx.sp, &names, array).map(Some)
        }?;
        let langid = match cat.language_by_name(lang) {
            Some(l) => Some(l.oid),
            None if s.missing_ok => None,
            None => {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "language \"%s\" does not exist",
                    lang.as_str()
                ));
            }
        };
        let found = typ
            .zip(langid)
            .and_then(|(t, l)| Some((t, cat.transform_by_type_lang(t, l)?.oid)));
        let Some((typ, trf)) = found else {
            if !s.missing_ok {
                return Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "transform for type %s language \"%s\" does not exist",
                    format_type_be(cat, cx.sp, typ.unwrap_or(0)),
                    lang.as_str()
                ));
            }
            // does_not_exist_skipping
            let skip = |id: &'static str, a: Vec<Arg>| {
                PgError::new(Severity::Notice, sqlstate::SUCCESSFUL_COMPLETION, id, a)
            };
            let n = tn.names.len();
            notices.push(if typ.is_some() {
                skip(
                    "transform for type %s language \"%s\" does not exist, skipping",
                    args![crate::funccmds::type_name_to_string(tn), lang.as_str()],
                )
            } else if n >= 2 && cat.namespace_by_name(&tn.names[n - 2]).is_none() {
                skip(
                    "schema \"%s\" does not exist, skipping",
                    args![tn.names[n - 2].clone()],
                )
            } else {
                skip(
                    "type \"%s\" does not exist, skipping",
                    args![crate::funccmds::type_name_to_string(tn)],
                )
            });
            continue;
        };
        if !crate::aclchk::owns(ctx, cat.typ(typ).unwrap().typowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Type,
                &format_type_be(cat, cx.sp, typ),
            ));
        }
        let root = (catalog::PG_TRANSFORM, trf, 0);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    crate::typecmds::perform_deletion(
        cx,
        ctx,
        &roots,
        s.behavior == ast::DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}

/// `lookup_agg_function`: the function `names` taking `argtypes` (VARIADIC
/// not expanded, polymorphic inputs allowed), and its result type refined
/// by `enforce_generic_type_consistency`.
fn lookup_agg_function(
    cx: &Cx,
    names: &[String],
    argtypes: &[Oid],
    variadic: Oid,
) -> Result<(Oid, Oid)> {
    let sig = |t: &[Oid]| Arg::Msg(func_signature(cx, names, t));
    let Some((f, rettype, retset, vatype, mut true_types)) = cx.agg_func_detail(names, argtypes)?
    else {
        return Err(no_function(cx, names, argtypes));
    };
    if retset {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "function %s returns a set",
            sig(argtypes)
        ));
    }
    if variadic == ANY && vatype != ANY {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "function %s must accept VARIADIC ANY to be used in this aggregate",
            sig(argtypes)
        ));
    }
    let rettype =
        cx.enforce_generic_type_consistency_poly(argtypes, &mut true_types, rettype, true)?;
    if argtypes
        .iter()
        .zip(&true_types)
        .any(|(&a, &t)| !cx.cat.is_binary_coercible(a, t))
    {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "function %s requires run-time type coercion",
            sig(&true_types)
        ));
    }
    Ok((f, rettype))
}

/// `[m]finalfunc_modify`'s catalog value.
fn modify_flag(e: &DefElem, s: &str) -> Result<u8> {
    match s {
        "read_only" => Ok(b'r'),
        "shareable" => Ok(b's'),
        "read_write" => Ok(b'w'),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "parameter \"%s\" must be READ_ONLY, SHAREABLE, or READ_WRITE",
            e.defname.as_str()
        )),
    }
}

/// `DefineAggregate` + `AggregateCreate`.
fn define_aggregate(cx: &Cx, ctx: &QueryCtx, d: &ast::DefineStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let (ns, name) = creation_namespace(cx, &d.defnames)?;
    if !ctx.superuser
        && ctx.session.temp_namespace(ctx.xact) != Some(ns)
        && !cat.object_aclcheck(
            catalog::PG_NAMESPACE_RELID,
            ns,
            ctx.role,
            catalog::ACL_CREATE,
        )
    {
        let n = cat.namespace(ns).map_or("", |n| n.nspname.as_str());
        return Err(crate::aclchk::aclcheck_error(ObjectType::Schema, n));
    }
    let (args, ndirect) = match &d.args {
        Some((a, n)) if !d.oldstyle => (&a[..], *n),
        _ => (&[][..], -1),
    };
    let mut kind = if ndirect >= 0 { b'o' } else { b'n' };
    let ndirect = ndirect.max(0) as usize;
    let str_of = |el: &DefElem| -> Result<String> {
        match &el.arg {
            Some(Node::String(s)) | Some(Node::Float(s)) => Ok(s.clone()),
            Some(Node::Integer(i)) => Ok(i.to_string()),
            Some(Node::TypeName(t)) => Ok(t.names.join(".")),
            _ => Err(error!(
                sqlstate::SYNTAX_ERROR,
                "%s requires a parameter",
                el.defname.as_str()
            )),
        }
    };
    let bool_of = |el: &DefElem| -> Result<bool> {
        match &el.arg {
            None => Ok(true),
            Some(Node::Boolean(b)) => Ok(*b),
            _ => match str_of(el)?.to_ascii_lowercase().as_str() {
                "true" | "t" | "yes" | "on" | "1" => Ok(true),
                "false" | "f" | "no" | "off" | "0" => Ok(false),
                _ => Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "%s requires a Boolean value",
                    el.defname.as_str()
                )),
            },
        }
    };
    // defGetTypeName: a type name, or a string naming one
    let type_name_of = |el: &DefElem| -> Result<TypeName> {
        match &el.arg {
            Some(Node::TypeName(t)) => Ok((**t).clone()),
            Some(Node::String(s)) => Ok(TypeName {
                names: vec![s.clone()],
                location: el.location,
                ..Default::default()
            }),
            _ => Err(error!(
                sqlstate::SYNTAX_ERROR,
                "argument of %s must be a type name",
                el.defname.as_str()
            )),
        }
    };
    // later settings win, as in DefineAggregate
    let mut p: std::collections::HashMap<&str, &DefElem> = Default::default();
    for el in &d.definition {
        let k = match el.defname.as_str() {
            "sfunc" | "finalfunc" | "combinefunc" | "serialfunc" | "deserialfunc" | "msfunc"
            | "minvfunc" | "mfinalfunc" | "finalfunc_extra" | "mfinalfunc_extra"
            | "finalfunc_modify" | "mfinalfunc_modify" | "sortop" | "support" | "basetype"
            | "stype" | "sspace" | "mstype" | "msspace" | "initcond" | "minitcond" | "parallel" => {
                el.defname.as_str()
            }
            "hypothetical" => {
                if bool_of(el)? {
                    if kind == b'n' {
                        return Err(error!(
                            sqlstate::INVALID_FUNCTION_DEFINITION,
                            "only ordered-set aggregates can be hypothetical"
                        ));
                    }
                    kind = b'h';
                }
                continue;
            }
            // obsolete spellings
            "sfunc1" => "sfunc",
            "stype1" => "stype",
            "initcond1" => "initcond",
            other => {
                // sent at once: an error may follow
                ctx.session.notices.borrow_mut().push(report!(
                    Warning,
                    sqlstate::SYNTAX_ERROR,
                    "aggregate attribute \"%s\" not recognized",
                    other
                ));
                continue;
            }
        };
        p.insert(k, el);
    }
    let Some(stype) = p.get("stype") else {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "aggregate stype must be specified"
        ));
    };
    let Some(sfunc) = p.get("sfunc") else {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "aggregate sfunc must be specified"
        ));
    };
    if p.contains_key("mstype") {
        if !p.contains_key("msfunc") {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "aggregate msfunc must be specified when mstype is specified"
            ));
        }
        if !p.contains_key("minvfunc") {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "aggregate minvfunc must be specified when mstype is specified"
            ));
        }
    } else {
        for (k, m) in [
            (
                "msfunc",
                "aggregate msfunc must not be specified without mstype",
            ),
            (
                "minvfunc",
                "aggregate minvfunc must not be specified without mstype",
            ),
            (
                "mfinalfunc",
                "aggregate mfinalfunc must not be specified without mstype",
            ),
            (
                "msspace",
                "aggregate msspace must not be specified without mstype",
            ),
            (
                "minitcond",
                "aggregate minitcond must not be specified without mstype",
            ),
        ] {
            if p.contains_key(k) {
                return Err(PgError::new(
                    Severity::Error,
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    m,
                    vec![],
                ));
            }
        }
    }
    let names = |k: &str| -> Result<Option<Vec<String>>> {
        p.get(k).map(|e| qualified_name(e)).transpose()
    };
    let flag = |k: &str| -> Result<bool> {
        Ok(p.get(k).map(|e| bool_of(e)).transpose()?.unwrap_or(false))
    };
    let finalextra = flag("finalfunc_extra")?;
    let mfinalextra = flag("mfinalfunc_extra")?;
    let default_modify = if kind == b'n' { b'r' } else { b'w' };
    let modify = |k: &str| -> Result<u8> {
        match p.get(k) {
            Some(e) => modify_flag(e, &str_of(e)?.to_ascii_lowercase()),
            None => Ok(default_modify),
        }
    };
    let finalmodify = modify("finalfunc_modify")?;
    let mfinalmodify = modify("mfinalfunc_modify")?;
    let space = |k: &str| -> Result<i32> {
        match p.get(k) {
            Some(e) => str_of(e)?
                .parse::<i32>()
                .map_err(|_| error!(sqlstate::SYNTAX_ERROR, "%s requires an integer value", k)),
            None => Ok(0),
        }
    };
    let sspace = space("sspace")?;
    let msspace = space("msspace")?;
    // the input types (interpret_function_parameter_list)
    let mut argmodes = Vec::new();
    let mut argnames = Vec::new();
    let mut variadic = 0;
    let argtypes: Vec<Oid> = if d.oldstyle {
        let Some(b) = p.get("basetype") else {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "aggregate input type must be specified"
            ));
        };
        let t = type_name_of(b)?;
        if t.names.join(".").eq_ignore_ascii_case("any") && t.array_bounds.is_empty() {
            Vec::new()
        } else {
            vec![type_id(cx, &t)?]
        }
    } else {
        if p.contains_key("basetype") {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "basetype is redundant with aggregate input type specification"
            ));
        }
        let mut v = Vec::new();
        for a in args {
            let mode = match a.mode {
                ast::FunctionParameterMode::In | ast::FunctionParameterMode::Default => b'i',
                ast::FunctionParameterMode::Variadic => b'v',
                _ => {
                    return Err(error!(
                        sqlstate::INVALID_FUNCTION_DEFINITION,
                        "aggregates cannot have output arguments"
                    ));
                }
            };
            let t = arg_type_id(cx, &a.arg_type)?;
            if mode == b'v' {
                variadic = match t {
                    ANY => ANY,
                    catalog::pseudo::ANYARRAY => catalog::pseudo::ANYELEMENT,
                    catalog::pseudo::ANYCOMPATIBLEARRAY => catalog::pseudo::ANYCOMPATIBLE,
                    _ => cat.element_type(t),
                };
            }
            argmodes.push(mode);
            argnames.push(a.name.clone().unwrap_or_default());
            v.push(t);
        }
        v
    };
    let type_of = |e: &DefElem| -> Result<Oid> {
        let tn = type_name_of(e)?;
        let names: Vec<&str> = tn.names.iter().map(String::as_str).collect();
        // typenameTypeId(NULL, ...): no error position
        let t = cx
            .cat
            .typename_type_id(cx.sp, &names, !tn.array_bounds.is_empty())?;
        if cat.typ(t).is_some_and(|t| t.typtype == b'p')
            && !crate::analyze::is_polymorphic(t)
            && !(t == INTERNAL && ctx.superuser)
        {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "aggregate transition data type cannot be %s",
                format_type_be(cat, cx.sp, t)
            ));
        }
        Ok(t)
    };
    let st = type_of(stype)?;
    match (p.contains_key("serialfunc"), p.contains_key("deserialfunc")) {
        (true, true) if st != INTERNAL => {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "serialization functions may be specified only when the aggregate transition data type is %s",
                format_type_be(cat, cx.sp, INTERNAL)
            ));
        }
        (true, false) | (false, true) => {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "must specify both or neither of serialization and deserialization functions"
            ));
        }
        _ => {}
    }
    let mst = p
        .get("mstype")
        .map(|e| type_of(e))
        .transpose()?
        .unwrap_or(0);
    let initval = p.get("initcond").map(|e| str_of(e)).transpose()?;
    let minitval = p.get("minitcond").map(|e| str_of(e)).transpose()?;
    // the initial values must be valid input for a non-pseudo type
    for (v, t) in [(&initval, st), (&minitval, mst)] {
        if let Some(v) = v
            && cat.typ(t).is_some_and(|t| t.typtype != b'p')
        {
            crate::bind_param(ctx, t, v)?;
        }
    }
    let parallel = match p.get("parallel") {
        None => b'u',
        Some(e) => match str_of(e)?.as_str() {
            "safe" => b's',
            "unsafe" => b'u',
            "restricted" => b'r',
            _ => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "parameter \"parallel\" must be SAFE, RESTRICTED, or UNSAFE"
                ));
            }
        },
    };
    // AggregateCreate
    let nargs = argtypes.len();
    let poly = |t: Oid, m: &'static str, code| -> Result<()> {
        match crate::funccmds::polymorphic_signature_detail(cx, t, &argtypes) {
            Some(d) => {
                Err(PgError::new(Severity::Error, code, m, vec![]).detail("%s", vec![Arg::Msg(d)]))
            }
            None => Ok(()),
        }
    };
    poly(
        st,
        "cannot determine transition data type",
        sqlstate::INVALID_FUNCTION_DEFINITION,
    )?;
    if mst != 0 {
        poly(
            mst,
            "cannot determine transition data type",
            sqlstate::INVALID_FUNCTION_DEFINITION,
        )?;
    }
    if kind != b'n' && variadic != 0 && variadic != ANY {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "a variadic ordered-set aggregate must use VARIADIC type ANY"
        ));
    }
    if kind == b'h' && ndirect < nargs {
        let nagg = nargs - ndirect;
        if variadic != 0
            || ndirect < nagg
            || argtypes[ndirect - nagg..ndirect] != argtypes[ndirect..]
        {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "a hypothetical-set aggregate must have direct arguments matching its aggregated arguments"
            ));
        }
    }
    // the transition function: (state, aggregated inputs)
    let tinputs: &[Oid] = if kind == b'n' {
        &argtypes
    } else if ndirect < nargs {
        &argtypes[ndirect..]
    } else {
        &argtypes[nargs - 1..]
    };
    let strict_of = |f: Oid| cat.proc(f).is_some_and(|f| f.proisstrict);
    let check_strict_init = |f: Oid, init: &Option<String>, t: Oid| -> Result<()> {
        if strict_of(f) && init.is_none() && (nargs < 1 || !cat.is_binary_coercible(argtypes[0], t))
        {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "must not omit initial value when transition function is strict and transition type is not compatible with input type"
            ));
        }
        Ok(())
    };
    let trans_lookup = |n: &[String], t: Oid, inverse: bool| -> Result<Oid> {
        let mut targs = vec![t];
        targs.extend(tinputs);
        let (f, r) = lookup_agg_function(cx, n, &targs, variadic)?;
        if r != t {
            let m = if inverse {
                "return type of inverse transition function %s is not %s"
            } else {
                "return type of transition function %s is not %s"
            };
            return Err(PgError::new(
                Severity::Error,
                sqlstate::DATATYPE_MISMATCH,
                m,
                args![n.join("."), format_type_be(cat, cx.sp, t)],
            ));
        }
        Ok(f)
    };
    let transfn = trans_lookup(&qualified_name(sfunc)?, st, false)?;
    check_strict_init(transfn, &initval, st)?;
    let mtransfn = match names("msfunc")? {
        Some(n) => {
            let f = trans_lookup(&n, mst, false)?;
            check_strict_init(f, &minitval, mst)?;
            f
        }
        None => 0,
    };
    let minvtransfn = match names("minvfunc")? {
        Some(n) => {
            let f = trans_lookup(&n, mst, true)?;
            if strict_of(f) != strict_of(mtransfn) {
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "strictness of aggregate's forward and inverse transition functions must match"
                ));
            }
            f
        }
        None => 0,
    };
    // a final function: (state, direct args) or with finalfunc_extra
    // (state, all args)
    let final_lookup = |n: &[String], t: Oid, extra: bool| -> Result<(Oid, Oid)> {
        let mut fargs = vec![t];
        let (k, va) = if extra {
            (nargs, variadic)
        } else if ndirect < nargs {
            (ndirect, 0)
        } else {
            (ndirect, variadic)
        };
        fargs.extend(&argtypes[..k]);
        let (f, r) = lookup_agg_function(cx, n, &fargs, va)?;
        if extra && strict_of(f) {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "final function with extra arguments must not be declared STRICT"
            ));
        }
        Ok((f, r))
    };
    let (finalfn, rettype) = match names("finalfunc")? {
        Some(n) => final_lookup(&n, st, finalextra)?,
        None => (0, st),
    };
    let combinefn = match names("combinefunc")? {
        Some(n) => {
            let (f, r) = lookup_agg_function(cx, &n, &[st, st], 0)?;
            if r != st {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "return type of combine function %s is not %s",
                    n.join("."),
                    format_type_be(cat, cx.sp, st)
                ));
            }
            if st == INTERNAL && strict_of(f) {
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "combine function with transition type %s must not be declared STRICT",
                    format_type_be(cat, cx.sp, st)
                ));
            }
            f
        }
        None => 0,
    };
    let serialfn = match names("serialfunc")? {
        Some(n) => {
            let (f, r) = lookup_agg_function(cx, &n, &[INTERNAL], 0)?;
            if r != BYTEA {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "return type of serialization function %s is not %s",
                    n.join("."),
                    format_type_be(cat, cx.sp, BYTEA)
                ));
            }
            f
        }
        None => 0,
    };
    let deserialfn = match names("deserialfunc")? {
        Some(n) => {
            let (f, r) = lookup_agg_function(cx, &n, &[BYTEA, INTERNAL], 0)?;
            if r != INTERNAL {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "return type of deserialization function %s is not %s",
                    n.join("."),
                    format_type_be(cat, cx.sp, INTERNAL)
                ));
            }
            f
        }
        None => 0,
    };
    poly(
        rettype,
        "cannot determine result data type",
        sqlstate::DATATYPE_MISMATCH,
    )?;
    if rettype == INTERNAL && !argtypes.contains(&INTERNAL) {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "unsafe use of pseudo-type \"internal\""
        )
        .detail(
            "%s",
            vec![Arg::Msg(errors::Msg::new(
                "A result of type internal requires at least one input of type internal.",
            ))],
        ));
    }
    let mut mfinalfn = 0;
    if mst != 0 {
        let mret = match names("mfinalfunc")? {
            Some(n) => {
                let (f, r) = final_lookup(&n, mst, mfinalextra)?;
                mfinalfn = f;
                r
            }
            None => mst,
        };
        if mret != rettype {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "moving-aggregate implementation returns type %s, but plain implementation returns type %s",
                format_type_be(cat, cx.sp, mret),
                format_type_be(cat, cx.sp, rettype)
            ));
        }
    }
    let sortop = match names("sortop")? {
        Some(n) => {
            if nargs != 1 {
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "sort operator can only be specified for single-argument aggregates"
                ));
            }
            let ns: Vec<&str> = n.iter().map(String::as_str).collect();
            cat.oper_get_oprid(cx.sp, &ns, argtypes[0], argtypes[0])?
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "operator does not exist: %s %s %s",
                        format_type_be(cat, cx.sp, argtypes[0]),
                        n.join("."),
                        format_type_be(cat, cx.sp, argtypes[0])
                    )
                })?
        }
        None => 0,
    };
    let support = match names("support")? {
        Some(n) => {
            let (f, r) = lookup_agg_function(cx, &n, &[INTERNAL], 0)?;
            if r != INTERNAL {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "return type of support function %s is not %s",
                    n.join("."),
                    format_type_be(cat, cx.sp, INTERNAL)
                ));
            }
            if !ctx.superuser {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be superuser to specify a support function"
                ));
            }
            f
        }
        None => 0,
    };
    // matches src/backend/catalog/pg_aggregate.c AggregateCreate: USAGE on used types
    for &t in argtypes
        .iter()
        .chain([&st])
        .chain((mst != 0).then_some(&mst))
    {
        crate::aclchk::check_type_usage(ctx, cat, t)?;
    }
    crate::aclchk::check_type_usage(ctx, cat, rettype)?;
    // ProcedureCreate's replace checks, then AggregateCreate's
    let replace = match cat.proc_by_signature(&name, &argtypes, ns) {
        None => None,
        Some(_) if !d.replace => {
            return Err(error!(
                sqlstate::DUPLICATE_FUNCTION,
                "function \"%s\" already exists with same argument types",
                name.as_str()
            ));
        }
        Some(old) => {
            if old.prokind != b'a' {
                let detail = match old.prokind {
                    b'f' => "\"%s\" is a function.",
                    b'p' => "\"%s\" is a procedure.",
                    _ => "\"%s\" is a window function.",
                };
                return Err(
                    error!(sqlstate::WRONG_OBJECT_TYPE, "cannot change routine kind")
                        .detail(detail, args![name.clone()]),
                );
            }
            if old.prorettype != rettype || old.proretset {
                let sig = crate::funccmds::format_procedure(cx, old.oid);
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "cannot change return type of existing function"
                )
                .hint("Use %s %s first.", args!["DROP AGGREGATE", sig]));
            }
            let oldagg = cat.aggregate(old.oid);
            let oldkind = oldagg.map_or(b'n', |a| a.aggkind);
            if oldkind != kind {
                let detail = match oldkind {
                    b'n' => "\"%s\" is an ordinary aggregate function.",
                    b'o' => "\"%s\" is an ordered-set aggregate.",
                    _ => "\"%s\" is a hypothetical-set aggregate.",
                };
                return Err(
                    error!(sqlstate::WRONG_OBJECT_TYPE, "cannot change routine kind")
                        .detail(detail, args![name.clone()]),
                );
            }
            if oldagg.is_some_and(|a| a.aggnumdirectargs as usize != ndirect) {
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "cannot change number of direct arguments of an aggregate function"
                ));
            }
            Some(old.oid)
        }
    };
    let named = argnames.iter().any(|n| !n.is_empty());
    let def = AggDef {
        name,
        namespace: ns,
        owner: ctx.role,
        rettype,
        parallel,
        transfn,
        finalfn,
        combinefn,
        serialfn,
        deserialfn,
        finalextra,
        finalmodify,
        sortop,
        transtype: st,
        transspace: sspace,
        initval,
        kind,
        numdirectargs: ndirect as i16,
        variadic,
        argmodes: (variadic != 0).then_some(argmodes),
        argnames: named.then_some(argnames),
        support,
        mtransfn,
        minvtransfn,
        mfinalfn,
        mfinalextra,
        mfinalmodify,
        mtranstype: mst,
        mtransspace: msspace,
        minitval,
        argtypes,
    };
    Ok(cat.aggregate_create(ctx.xact, &def, replace)?.1)
}
