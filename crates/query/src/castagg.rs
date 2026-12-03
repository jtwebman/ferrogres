//! `CREATE CAST` (functioncmds.c `CreateCast`) and `CREATE AGGREGATE`
//! for normal aggregates (aggregatecmds.c `DefineAggregate`, pg_aggregate.c
//! `AggregateCreate`). The rows are written by `catalog::castagg`.
//!
//! Not here: ordered-set and hypothetical aggregates, moving-aggregate
//! parameters, polymorphic transition functions, the btree check of
//! `SORTOP`, `DROP CAST`.

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_be, not_supported};
use crate::typecmds::{conflicting, creation_namespace, lookup_func, no_function, qualified_name};
use crate::utility::UtilityResult;
use catalog::{AggDef, CatalogSnapshot};
use errors::{PgError, Result, args, error, report, sqlstate};
use parser::ast::{self, DefElem, Node, ObjectType, Stmt, TypeName};
use storage::Oid;

const BOOL: Oid = 16;
const INT4: Oid = 23;
const INTERNAL: Oid = 2281;
const ANY: Oid = 2276;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateCast(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Cast,
        Stmt::Define(d) => d.kind == ObjectType::Aggregate,
        _ => false,
    }
}

pub fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateCast(_) => "CREATE CAST",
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
    cx.cat
        .typename_type_id(cx.sp, &names, !t.array_bounds.is_empty())
        .map_err(|e| cx.pos(e, t.location))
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
                .map_err(|e| cx.pos(e, t.location))
        };
        let (a, b) = (lookup(src)?, lookup(tgt)?);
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

/// `lookup_agg_function`: the function `names` taking `argtypes` (exactly
/// or binary-coercibly), and its return type.
fn lookup_agg_function(cx: &Cx, names: &[String], argtypes: &[Oid]) -> Result<(Oid, Oid)> {
    let cat = cx.cat;
    let found = lookup_func(cx, names, argtypes).or_else(|| {
        let n = names.last()?;
        cat.procs_named(n)
            .find(|p| {
                p.proargtypes.len() == argtypes.len()
                    && p.proargtypes
                        .iter()
                        .zip(argtypes)
                        .all(|(&a, &b)| binary_coercible(cat, b, a).is_some())
            })
            .map(|p| p.oid)
    });
    let f = found.ok_or_else(|| no_function(cx, names, argtypes))?;
    let p = cat.proc(f).unwrap();
    if p.proretset {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "function %s returns a set",
            names.join(".")
        ));
    }
    Ok((f, p.prorettype))
}

/// `DefineAggregate` + `AggregateCreate` for a normal aggregate.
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
    let mut p: std::collections::HashMap<&str, &DefElem> = Default::default();
    for el in &d.definition {
        let k = match el.defname.as_str() {
            "sfunc" | "stype" | "sspace" | "finalfunc" | "finalfunc_extra" | "finalfunc_modify"
            | "combinefunc" | "serialfunc" | "deserialfunc" | "initcond" | "sortop"
            | "parallel" | "basetype" | "hypothetical" => el.defname.as_str(),
            "msfunc" | "minvfunc" | "mstype" | "msspace" | "mfinalfunc" | "mfinalfunc_extra"
            | "mfinalfunc_modify" | "minitcond" => {
                return Err(not_supported(
                    "moving-aggregate parameters of CREATE AGGREGATE",
                ));
            }
            // old spellings
            "sfunc1" => "sfunc",
            "stype1" => "stype",
            "initcond1" => "initcond",
            other => {
                cx.warnings.borrow_mut().push(cx.pos(
                    report!(
                        Warning,
                        sqlstate::SYNTAX_ERROR,
                        "aggregate attribute \"%s\" not recognized",
                        other
                    ),
                    el.location,
                ));
                continue;
            }
        };
        if p.insert(k, el).is_some() {
            return Err(conflicting(cx, el));
        }
    }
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
    if p.get("hypothetical")
        .is_some_and(|e| bool_of(e).unwrap_or(true))
    {
        return Err(not_supported("hypothetical-set aggregates"));
    }
    // the input types
    let argtypes: Vec<Oid> = match (&d.args, d.oldstyle) {
        (Some((params, direct)), false) => {
            if *direct >= 0 {
                return Err(not_supported("ordered-set aggregates"));
            }
            let mut v = Vec::new();
            for a in params {
                if !matches!(
                    a.mode,
                    ast::FunctionParameterMode::In
                        | ast::FunctionParameterMode::Default
                        | ast::FunctionParameterMode::Variadic
                ) {
                    return Err(error!(
                        sqlstate::INVALID_FUNCTION_DEFINITION,
                        "aggregates cannot have output arguments"
                    ));
                }
                v.push(type_id(cx, &a.arg_type)?);
            }
            v
        }
        (_, true) => {
            let Some(b) = p.get("basetype") else {
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "aggregate input type must be specified"
                ));
            };
            let t = match &b.arg {
                Some(Node::TypeName(t)) => (**t).clone(),
                _ => {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "argument of %s must be a type name", "basetype"
                    ));
                }
            };
            if t.names.len() == 1 && t.names[0].eq_ignore_ascii_case("any") {
                vec![ANY]
            } else {
                vec![type_id(cx, &t)?]
            }
        }
        (None, false) => Vec::new(),
    };
    let Some(sfunc) = p.get("sfunc") else {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "aggregate sfunc must be specified"
        ));
    };
    let Some(stype) = p.get("stype") else {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "aggregate stype must be specified"
        ));
    };
    let st = match &stype.arg {
        Some(Node::TypeName(t)) => type_id(cx, t)?,
        _ => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "argument of %s must be a type name", "stype"
            ));
        }
    };
    if cat.typ(st).is_some_and(|t| t.typtype == b'p')
        && !matches!(
            st,
            INTERNAL | 2283 | 2277 | 2776 | 3115 | 3831 | 5077 | 5078 | 5079 | 4537
        )
    {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "aggregate transition data type cannot be %s",
            format_type_be(cat, cx.sp, st)
        ));
    }
    let initval = p.get("initcond").map(|e| str_of(e)).transpose()?;
    let sspace = match p.get("sspace") {
        Some(e) => str_of(e)?.parse::<i32>().map_err(|_| {
            error!(
                sqlstate::SYNTAX_ERROR,
                "%s requires an integer value", "sspace"
            )
        })?,
        None => 0,
    };
    if sspace < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "aggregate transition space must be positive"
        ));
    }
    let parallel = match p.get("parallel") {
        None => b'u',
        Some(e) => match str_of(e)?.to_ascii_lowercase().as_str() {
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
    let names = |k: &str| -> Result<Option<Vec<String>>> {
        p.get(k).map(|e| qualified_name(e)).transpose()
    };
    // transition function: (state, inputs...)
    let mut targs = vec![st];
    targs.extend(&argtypes);
    let sf_names = qualified_name(sfunc)?;
    let (transfn, trettype) = lookup_agg_function(cx, &sf_names, &targs)?;
    if trettype != st {
        return Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "return type of transition function %s is not %s",
            sf_names.join("."),
            format_type_be(cat, cx.sp, st)
        ));
    }
    if cat.proc(transfn).is_some_and(|f| f.proisstrict)
        && initval.is_none()
        && (argtypes.is_empty() || binary_coercible(cat, argtypes[0], st).is_none())
    {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "must not omit initial value when transition function is strict and transition type is not compatible with input type"
        ));
    }
    let finalextra = p
        .get("finalfunc_extra")
        .map(|e| bool_of(e))
        .transpose()?
        .unwrap_or(false);
    let (finalfn, mut rettype) = match names("finalfunc")? {
        Some(n) => {
            let mut fargs = vec![st];
            if finalextra {
                // the extra arguments: the input types
                fargs.extend(&argtypes);
            }
            lookup_agg_function(cx, &n, &fargs)?
        }
        None => (0, st),
    };
    if finalfn == 0 {
        rettype = st;
    }
    let finalmodify = match p.get("finalfunc_modify") {
        None => b'r',
        Some(e) => match str_of(e)?.to_ascii_lowercase().as_str() {
            "read_only" => b'r',
            "shareable" => b's',
            "read_write" => b'w',
            _ => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "parameter \"finalfunc_modify\" must be READ_ONLY, SHAREABLE, or READ_WRITE"
                ));
            }
        },
    };
    let combinefn = match names("combinefunc")? {
        Some(n) => {
            let (f, r) = lookup_agg_function(cx, &n, &[st, st])?;
            if r != st {
                return Err(error!(
                    sqlstate::DATATYPE_MISMATCH,
                    "return type of combine function %s is not %s",
                    n.join("."),
                    format_type_be(cat, cx.sp, st)
                ));
            }
            f
        }
        None => 0,
    };
    let serialfn = match names("serialfunc")? {
        Some(n) => lookup_agg_function(cx, &n, &[INTERNAL])?.0,
        None => 0,
    };
    let deserialfn = match names("deserialfunc")? {
        Some(n) => lookup_agg_function(cx, &n, &[17, INTERNAL])?.0,
        None => 0,
    };
    let sortop = match names("sortop")? {
        Some(n) => {
            if argtypes.len() != 1 {
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "a sort operator can only be specified for single-argument aggregates"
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
    if cat.proc_by_signature(&name, &argtypes, ns).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_FUNCTION,
            "function \"%s\" already exists with same argument types",
            name.as_str()
        ));
    }
    let def = AggDef {
        name,
        namespace: ns,
        owner: ctx.role,
        argtypes,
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
    };
    Ok(cat.aggregate_create(ctx.xact, &def)?.1)
}
