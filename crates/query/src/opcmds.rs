//! CREATE/ALTER/DROP OPERATOR, OPERATOR CLASS and OPERATOR FAMILY: the
//! analysis side of src/backend/commands/operatorcmds.c (`DefineOperator`,
//! `AlterOperator`), src/backend/catalog/pg_operator.c (`OperatorCreate`,
//! `UpdateOperatorLinks`, `OperatorValidateParams`), opclasscmds.c
//! (`DefineOpClass`, `DefineOpFamily`, `AlterOpFamily`, `assignOperTypes`,
//! `assignProcTypes`) and the operator/opclass/opfamily cases of alter.c;
//! rows are written by `catalog::opcmds`.
//!
//! Only btree and hash (`amstrategies`, `amsupport`, ... as their
//! `IndexAmRoutine`s say) are known as access methods. ACL checks are the
//! ones upstream makes, except USAGE on a type is not checked for the
//! members of an operator class (upstream doesn't either).

use crate::QueryCtx;
use crate::analyze::{Cx, format_type_be, not_supported};
use crate::funccmds::{format_procedure, lookup_func_with_args, type_name_to_string};
use crate::utility::UtilityResult;
use catalog::{
    ACL_CREATE, ACL_EXECUTE, ACL_USAGE, CatalogSnapshot, FamilyMember, ObjAddr, OpclassDef,
    PG_AMOP, PG_AMPROC, PG_NAMESPACE_RELID, PG_OPCLASS, PG_OPERATOR, PG_OPFAMILY, PG_PROC_RELID,
    PG_TYPE_RELID, PgOperator,
};
use errors::{Arg, Msg, PgError, Result, args, error, report, sqlstate};
use parser::ast::{self, DefElem, DropBehavior, Node, ObjectType, ObjectWithArgs, Stmt, TypeName};
use storage::Oid;
use types::Datum;

const BTREE_AM: Oid = 403;
const HASH_AM: Oid = 405;
const GIST_AM: Oid = 783;
const GIN_AM: Oid = 2742;
const BOOL: Oid = 16;
const INT2: Oid = 21;
const INT4: Oid = 23;
const INT8: Oid = 20;
const OID: Oid = 26;
const FLOAT8: Oid = 701;
const VOID: Oid = 2278;
const INTERNAL: Oid = 2281;
const FIRST_GENBKI_OBJECT_ID: Oid = 10000;

fn is_op_type(t: ObjectType) -> bool {
    matches!(
        t,
        ObjectType::Operator | ObjectType::Opclass | ObjectType::Opfamily
    )
}

/// Whether [`run`] handles `stmt`.
pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Define(d) => d.kind == ObjectType::Operator,
        Stmt::AlterOperator(_)
        | Stmt::CreateOpClass(_)
        | Stmt::CreateOpFamily(_)
        | Stmt::AlterOpFamily(_) => true,
        Stmt::Drop(d) => is_op_type(d.remove_type),
        Stmt::Rename(r) => {
            matches!(r.rename_type, ObjectType::Opclass | ObjectType::Opfamily)
                || crate::tsearchcmds::is_ts_type(r.rename_type)
                || r.rename_type == ObjectType::Collation
                || r.rename_type == ObjectType::Conversion
        }
        Stmt::AlterOwner(a) => {
            is_op_type(a.object_type)
                || crate::tsearchcmds::is_ts_type(a.object_type)
                || a.object_type == ObjectType::Collation
                || a.object_type == ObjectType::Conversion
        }
        Stmt::AlterObjectSchema(a) => {
            is_op_type(a.object_type)
                || crate::tsearchcmds::is_ts_type(a.object_type)
                || a.object_type == ObjectType::Collation
                || a.object_type == ObjectType::Conversion
        }
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    let pick = |t: ObjectType, v: [&'static str; 3]| match t {
        ObjectType::Operator => v[0],
        ObjectType::Opclass => v[1],
        _ => v[2],
    };
    let alter = [
        "ALTER OPERATOR",
        "ALTER OPERATOR CLASS",
        "ALTER OPERATOR FAMILY",
    ];
    match stmt {
        Stmt::Rename(r) if crate::tsearchcmds::is_ts_type(r.rename_type) => {
            crate::tsearchcmds::alter_tag(r.rename_type)
        }
        Stmt::AlterOwner(a) if crate::tsearchcmds::is_ts_type(a.object_type) => {
            crate::tsearchcmds::alter_tag(a.object_type)
        }
        Stmt::AlterObjectSchema(a) if crate::tsearchcmds::is_ts_type(a.object_type) => {
            crate::tsearchcmds::alter_tag(a.object_type)
        }
        Stmt::Define(_) => "CREATE OPERATOR",
        Stmt::AlterOperator(_) => "ALTER OPERATOR",
        Stmt::CreateOpClass(_) => "CREATE OPERATOR CLASS",
        Stmt::CreateOpFamily(_) => "CREATE OPERATOR FAMILY",
        Stmt::AlterOpFamily(_) => "ALTER OPERATOR FAMILY",
        Stmt::Drop(d) => pick(
            d.remove_type,
            [
                "DROP OPERATOR",
                "DROP OPERATOR CLASS",
                "DROP OPERATOR FAMILY",
            ],
        ),
        Stmt::Rename(r) if r.rename_type == ObjectType::Collation => "ALTER COLLATION",
        Stmt::AlterOwner(a) if a.object_type == ObjectType::Collation => "ALTER COLLATION",
        Stmt::AlterObjectSchema(a) if a.object_type == ObjectType::Collation => "ALTER COLLATION",
        Stmt::Rename(r) if r.rename_type == ObjectType::Conversion => "ALTER CONVERSION",
        Stmt::AlterOwner(a) if a.object_type == ObjectType::Conversion => "ALTER CONVERSION",
        Stmt::AlterObjectSchema(a) if a.object_type == ObjectType::Conversion => "ALTER CONVERSION",
        Stmt::Rename(r) => pick(r.rename_type, alter),
        Stmt::AlterOwner(a) => pick(a.object_type, alter),
        Stmt::AlterObjectSchema(a) => pick(a.object_type, alter),
        _ => "???",
    }
}

/// Run an operator statement in `ctx.xact`.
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
    let catalog = match stmt {
        Stmt::Define(d) => Some(define_operator(&cx, ctx, d)?),
        Stmt::AlterOperator(a) => Some(alter_operator(&cx, ctx, a)?),
        Stmt::CreateOpClass(c) => Some(define_opclass(&cx, ctx, c)?),
        Stmt::CreateOpFamily(f) => Some(define_opfamily(&cx, ctx, f)?),
        Stmt::AlterOpFamily(a) => Some(alter_opfamily(&cx, ctx, a, &mut notices)?),
        Stmt::Drop(d) => drop_objects(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename(&cx, ctx, r)?),
        Stmt::AlterOwner(a) => Some(alter_owner(&cx, ctx, a)?),
        Stmt::AlterObjectSchema(a) => alter_schema(&cx, ctx, a)?,
        _ => unreachable!(),
    };
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

// --- lookups ----------------------------------------------------------------

/// `NameListToString`.
pub(crate) fn name_list(n: &[String]) -> String {
    n.join(".")
}

fn name_datum(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(types::name_padded(s)))
}

fn oid_datum(o: Oid) -> Option<Datum> {
    Some(Datum::from_oid(o))
}

pub(crate) fn names_ref(n: &[String]) -> Vec<&str> {
    n.iter().map(String::as_str).collect()
}

/// `QualifiedNameGetCreationNamespace`.
pub(crate) fn creation_namespace(cx: &Cx, names: &[String]) -> Result<(Oid, String)> {
    let (schema, name) = cx.cat.deconstruct_qualified_name(&names_ref(names))?;
    let ns = match schema {
        Some(s) => cx.cat.lookup_explicit_namespace(cx.sp, s, false)?.unwrap(),
        None => cx.sp.creation.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_SCHEMA,
                "no schema has been selected to create in"
            )
        })?,
    };
    Ok((ns, name.to_string()))
}

/// `object_aclcheck(NamespaceRelationId, ns, GetUserId(), ACL_CREATE)`
/// and the error for a denial.
pub(crate) fn check_schema_create(cat: &CatalogSnapshot, ctx: &QueryCtx, ns: Oid) -> Result<()> {
    let temp = ctx.session.temp_namespace(ctx.xact) == Some(ns);
    if temp {
        // AccessTempTableNamespace
        ctx.xact.note_temp_access();
    }
    if ctx.superuser || temp || cat.object_aclcheck(PG_NAMESPACE_RELID, ns, ctx.role, ACL_CREATE) {
        return Ok(());
    }
    let n = cat.namespace(ns).map_or("", |n| n.nspname.as_str());
    Err(crate::aclchk::aclcheck_error(ObjectType::Schema, n))
}

pub(crate) fn check_type_usage(cx: &Cx, ctx: &QueryCtx, typ: Oid) -> Result<()> {
    if ctx.superuser
        || cx
            .cat
            .object_aclcheck(PG_TYPE_RELID, typ, ctx.role, ACL_USAGE)
    {
        return Ok(());
    }
    // aclcheck_error_type: arrays report their element type
    let t = match cx.cat.element_type(typ) {
        0 => typ,
        e => e,
    };
    Err(crate::aclchk::aclcheck_error(
        ObjectType::Type,
        &cx.format_type(t),
    ))
}

/// `LookupFuncName` with exact argument types.
pub(crate) fn lookup_func_name(
    cx: &Cx,
    names: &[String],
    argtypes: &[Oid],
    missing_ok: bool,
) -> Result<Option<Oid>> {
    let opts = catalog::FuncOpts {
        missing_ok,
        ..Default::default()
    };
    let (cands, _) =
        cx.cat
            .func_candidates(cx.sp, &names_ref(names), Some(argtypes.len()), opts)?;
    let mut hits = cands.iter().filter(|c| c.args == argtypes);
    match (hits.next(), hits.next()) {
        (Some(c), None) => Ok(Some(c.oid)),
        (Some(_), Some(_)) => Err(error!(
            sqlstate::AMBIGUOUS_FUNCTION,
            "function name \"%s\" is not unique",
            name_list(names)
        )
        .hint(
            "Specify the argument list to select the function unambiguously.",
            vec![],
        )),
        _ if missing_ok => Ok(None),
        _ => {
            let a: Vec<String> = argtypes.iter().map(|&t| cx.format_type(t)).collect();
            Err(error!(
                sqlstate::UNDEFINED_FUNCTION,
                "function %s does not exist",
                format!("{}({})", name_list(names), a.join(", "))
            ))
        }
    }
}

pub(crate) fn rettype(cat: &CatalogSnapshot, f: Oid) -> Oid {
    cat.proc(f).map_or(0, |p| p.prorettype)
}

/// `op_signature_string`.
fn op_signature(cx: &Cx, op: &[String], left: Oid, right: Oid) -> String {
    let mut s = String::new();
    if left != 0 {
        s.push_str(&cx.format_type(left));
        s.push(' ');
    }
    s.push_str(&name_list(op));
    if right != 0 {
        s.push(' ');
        s.push_str(&cx.format_type(right));
    }
    s
}

/// `LookupOperName`.
fn lookup_oper_name(
    cx: &Cx,
    names: &[String],
    left: Oid,
    right: Oid,
    missing_ok: bool,
) -> Result<Option<Oid>> {
    if let Some(o) = cx
        .cat
        .oper_get_oprid(cx.sp, &names_ref(names), left, right)?
    {
        return Ok(Some(o));
    }
    if missing_ok {
        return Ok(None);
    }
    if right == 0 {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "postfix operators are not supported"
        ));
    }
    Err(error!(
        sqlstate::UNDEFINED_FUNCTION,
        "operator does not exist: %s",
        op_signature(cx, names, left, right)
    ))
}

/// `LookupOperWithArgs`.
fn lookup_oper_with_args(cx: &Cx, owa: &ObjectWithArgs, missing_ok: bool) -> Result<Option<Oid>> {
    let mut ids = [0, 0];
    for (i, t) in owa.objargs.iter().take(2).enumerate() {
        if let Some(t) = t {
            ids[i] = lookup_type_oid(cx, t, missing_ok)?;
        }
    }
    lookup_oper_name(cx, &owa.objname, ids[0], ids[1], missing_ok)
}

/// `LookupTypeNameOid`.
fn lookup_type_oid(cx: &Cx, t: &TypeName, missing_ok: bool) -> Result<Oid> {
    let names = names_ref(&t.names);
    match cx
        .cat
        .lookup_type_name(cx.sp, &names, !t.array_bounds.is_empty(), missing_ok)?
    {
        Some(o) => Ok(o),
        None if missing_ok => Ok(0),
        None => Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "type \"%s\" does not exist",
            type_name_to_string(t)
        )),
    }
}

fn type_id(cx: &Cx, t: &TypeName) -> Result<Oid> {
    cx.cat
        .typename_type_id(cx.sp, &names_ref(&t.names), !t.array_bounds.is_empty())
}

/// `OperatorLookup`: the operator's OID and whether it is defined (not a
/// shell).
fn operator_lookup(
    cx: &Cx,
    cat: &CatalogSnapshot,
    names: &[String],
    l: Oid,
    r: Oid,
) -> Result<(Oid, bool)> {
    let o = cat.oper_get_oprid(cx.sp, &names_ref(names), l, r)?;
    Ok(o.map_or((0, false), |o| {
        (o, cat.oper(o).is_some_and(|o| o.oprcode != 0))
    }))
}

/// `get_opname`.
fn opname(cat: &CatalogSnapshot, o: Oid) -> Option<String> {
    cat.oper(o).map(|o| o.oprname.clone())
}

/// `DefGetTypeName`-like: the argument as a type name.
fn def_type_name(d: &DefElem) -> Result<&TypeName> {
    match &d.arg {
        Some(Node::TypeName(t)) => Ok(t),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "argument of %s must be a type name", &d.defname
        )),
    }
}

/// `defGetQualifiedName`.
fn def_qualified_name(d: &DefElem) -> Result<Vec<String>> {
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

/// `validOperatorName`.
fn valid_operator_name(n: &str) -> bool {
    if n.is_empty() || n.len() >= 64 {
        return false;
    }
    if !n.bytes().all(|c| b"~!@#^&|`?+-*/%<>=".contains(&c)) {
        return false;
    }
    if n.contains("/*") || n.contains("--") {
        return false;
    }
    let b = n.as_bytes();
    if b.len() > 1 && matches!(b[b.len() - 1], b'+' | b'-') {
        // only if the name has a character that isn't a plain SQL operator's
        if !b[..b.len() - 1].iter().any(|c| b"~!@#^&|`?%".contains(c)) {
            return false;
        }
    }
    n != "!="
}

fn owns_oper(ctx: &QueryCtx, cat: &CatalogSnapshot, o: Oid) -> bool {
    cat.oper(o)
        .is_some_and(|o| crate::aclchk::owns(ctx, o.oprowner))
}

// --- CREATE OPERATOR -----------------------------------------------------------

struct OprParams {
    name: String,
    ns: Oid,
    left: Oid,
    right: Oid,
    proc: Oid,
    com: Option<Vec<String>>,
    neg: Option<Vec<String>>,
    rest: Oid,
    join: Oid,
    canmerge: bool,
    canhash: bool,
}

fn define_operator(cx: &Cx, ctx: &QueryCtx, d: &ast::DefineStmt) -> Result<CatalogSnapshot> {
    let (ns, oprname) = creation_namespace(cx, &d.defnames)?;
    check_schema_create(cx.cat, ctx, ns)?;
    let (mut canmerge, mut canhash) = (false, false);
    let (mut fname, mut com, mut neg, mut rest, mut join) = (None, None, None, None, None);
    let (mut t1, mut t2): (Option<&TypeName>, Option<&TypeName>) = (None, None);
    for defel in &d.definition {
        let setof = |t: &TypeName| -> Result<()> {
            if t.setof {
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "SETOF type not allowed for operator argument"
                ));
            }
            Ok(())
        };
        match defel.defname.as_str() {
            "leftarg" => {
                let t = def_type_name(defel)?;
                setof(t)?;
                t1 = Some(t);
            }
            "rightarg" => {
                let t = def_type_name(defel)?;
                setof(t)?;
                t2 = Some(t);
            }
            "function" | "procedure" => fname = Some(def_qualified_name(defel)?),
            "commutator" => com = Some(def_qualified_name(defel)?),
            "negator" => neg = Some(def_qualified_name(defel)?),
            "restrict" => rest = Some(def_qualified_name(defel)?),
            "join" => join = Some(def_qualified_name(defel)?),
            "hashes" => canhash = crate::copy::def_bool(defel)?,
            "merges" => canmerge = crate::copy::def_bool(defel)?,
            "sort1" | "sort2" | "ltcmp" | "gtcmp" => canmerge = true,
            // sent even if the statement fails later
            other => ctx.session.notices.borrow_mut().push(report!(
                Warning,
                sqlstate::SYNTAX_ERROR,
                "operator attribute \"%s\" not recognized",
                other
            )),
        }
    }
    let Some(fname) = fname else {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "operator function must be specified"
        ));
    };
    let left = t1.map(|t| type_id(cx, t)).transpose()?.unwrap_or(0);
    let right = t2.map(|t| type_id(cx, t)).transpose()?.unwrap_or(0);
    if left == 0 && right == 0 {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "operator argument types must be specified"
        ));
    }
    if right == 0 {
        return Err(error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "operator right argument type must be specified"
        )
        .detail("Postfix operators are not supported.", vec![]));
    }
    for t in [left, right] {
        if t != 0 {
            check_type_usage(cx, ctx, t)?;
        }
    }
    let argtypes: Vec<Oid> = if left == 0 {
        vec![right]
    } else {
        vec![left, right]
    };
    let proc = lookup_func_name(cx, &fname, &argtypes, false)?.unwrap();
    if !ctx.superuser
        && !cx
            .cat
            .object_aclcheck(PG_PROC_RELID, proc, ctx.role, ACL_EXECUTE)
    {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::Function,
            &name_list(&fname),
        ));
    }
    check_type_usage(cx, ctx, rettype(cx.cat, proc))?;
    let rest = rest
        .map(|n| validate_restriction_estimator(cx, ctx, &n))
        .transpose()?
        .unwrap_or(0);
    let join = join
        .map(|n| validate_join_estimator(cx, ctx, &n))
        .transpose()?
        .unwrap_or(0);
    operator_create(
        cx,
        ctx,
        OprParams {
            name: oprname,
            ns,
            left,
            right,
            proc,
            com,
            neg,
            rest,
            join,
            canmerge,
            canhash,
        },
    )
}

fn estimator_checks(
    cx: &Cx,
    ctx: &QueryCtx,
    oid: Oid,
    names: &[String],
    what: &'static str,
) -> Result<()> {
    if rettype(cx.cat, oid) != FLOAT8 {
        return Err(if what == "restriction" {
            error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "restriction estimator function %s must return type %s",
                name_list(names),
                "float8"
            )
        } else {
            error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "join estimator function %s must return type %s",
                name_list(names),
                "float8"
            )
        });
    }
    if oid >= FIRST_GENBKI_OBJECT_ID {
        if !ctx.superuser {
            return Err(if what == "restriction" {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be superuser to specify a non-built-in restriction estimator function"
                )
            } else {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be superuser to specify a non-built-in join estimator function"
                )
            });
        }
    } else if !ctx.superuser
        && !cx
            .cat
            .object_aclcheck(PG_PROC_RELID, oid, ctx.role, ACL_EXECUTE)
    {
        return Err(crate::aclchk::aclcheck_error(
            ObjectType::Function,
            &name_list(names),
        ));
    }
    Ok(())
}

/// `ValidateRestrictionEstimator`.
fn validate_restriction_estimator(cx: &Cx, ctx: &QueryCtx, names: &[String]) -> Result<Oid> {
    let f = lookup_func_name(cx, names, &[INTERNAL, OID, INTERNAL, INT4], false)?.unwrap();
    estimator_checks(cx, ctx, f, names, "restriction")?;
    Ok(f)
}

/// `ValidateJoinEstimator`.
fn validate_join_estimator(cx: &Cx, ctx: &QueryCtx, names: &[String]) -> Result<Oid> {
    let five = [INTERNAL, OID, INTERNAL, INT2, INTERNAL];
    let f5 = lookup_func_name(cx, names, &five, true)?;
    let f4 = lookup_func_name(cx, names, &five[..4], true)?;
    let f = match (f5, f4) {
        (Some(_), Some(_)) => {
            return Err(error!(
                sqlstate::AMBIGUOUS_FUNCTION,
                "join estimator function %s has multiple matches",
                name_list(names)
            ));
        }
        (Some(f), None) | (None, Some(f)) => f,
        (None, None) => lookup_func_name(cx, names, &five, false)?.unwrap(),
    };
    estimator_checks(cx, ctx, f, names, "join")?;
    Ok(f)
}

/// `OperatorValidateParams`.
#[allow(clippy::too_many_arguments)]
fn validate_params(
    left: Oid,
    right: Oid,
    result: Oid,
    has_com: bool,
    has_neg: bool,
    has_rest: bool,
    has_join: bool,
    can_merge: bool,
    can_hash: bool,
) -> Result<()> {
    let bad = |m: PgError| Err(m);
    if left == 0 || right == 0 {
        if has_com {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only binary operators can have commutators"
            ));
        }
        if has_join {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only binary operators can have join selectivity"
            ));
        }
        if can_merge {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only binary operators can merge join"
            ));
        }
        if can_hash {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only binary operators can hash"
            ));
        }
    }
    if result != BOOL {
        if has_neg {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only boolean operators can have negators"
            ));
        }
        if has_rest {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only boolean operators can have restriction selectivity"
            ));
        }
        if has_join {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only boolean operators can have join selectivity"
            ));
        }
        if can_merge {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only boolean operators can merge join"
            ));
        }
        if can_hash {
            return bad(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "only boolean operators can hash"
            ));
        }
    }
    Ok(())
}

fn shell_row(name: &str, ns: Oid, owner: Oid, left: Oid, right: Oid) -> PgOperator {
    PgOperator {
        oid: 0,
        oprname: name.into(),
        oprnamespace: ns,
        oprowner: owner,
        oprkind: if left != 0 { b'b' } else { b'l' },
        oprcanmerge: false,
        oprcanhash: false,
        oprleft: left,
        oprright: right,
        oprresult: 0,
        oprcom: 0,
        oprnegate: 0,
        oprcode: 0,
        oprrest: 0,
        oprjoin: 0,
    }
}

/// `get_other_operator`: the other operator of a pair, made as a shell
/// if it doesn't exist; `Ok(0)` for the new operator itself.
#[allow(clippy::too_many_arguments)]
fn get_other_operator(
    cx: &Cx,
    ctx: &QueryCtx,
    cur: &mut CatalogSnapshot,
    other: &[String],
    ol: Oid,
    or: Oid,
    me: &OprParams,
) -> Result<Oid> {
    let (found, _) = operator_lookup(cx, cur, other, ol, or)?;
    if found != 0 {
        return Ok(found);
    }
    let (ns, oname) = creation_namespace(cx, other)?;
    if oname == me.name && ns == me.ns && ol == me.left && or == me.right {
        return Ok(0);
    }
    // a shell, perhaps one an earlier link of this command made
    if let Some(o) = cur.oper_by_key(&oname, ol, or, ns) {
        return Ok(o.oid);
    }
    check_schema_create(cur, ctx, ns)?;
    if !valid_operator_name(&oname) {
        return Err(error!(
            sqlstate::INVALID_NAME,
            "\"%s\" is not a valid operator name", &oname
        ));
    }
    let (id, snap) = cur.operator_insert(ctx.xact, &shell_row(&oname, ns, ctx.role, ol, or))?;
    *cur = snap;
    Ok(id)
}

/// `OperatorCreate`.
fn operator_create(cx: &Cx, ctx: &QueryCtx, p: OprParams) -> Result<CatalogSnapshot> {
    let mut cur = cx.cat.clone_snapshot();
    if !valid_operator_name(&p.name) {
        return Err(error!(
            sqlstate::INVALID_NAME,
            "\"%s\" is not a valid operator name", &p.name
        ));
    }
    let result = rettype(&cur, p.proc);
    let existing = cur.oper_by_key(&p.name, p.left, p.right, p.ns).cloned();
    if existing.as_ref().is_some_and(|o| o.oprcode != 0) {
        return Err(error!(
            sqlstate::DUPLICATE_FUNCTION,
            "operator %s already exists", &p.name
        ));
    }
    if let Some(e) = &existing
        && e.oprowner != ctx.role
    {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Operator,
            &p.name,
        ));
    }
    let shell_id = existing.as_ref().map_or(0, |e| e.oid);
    let (old_com, old_neg) = existing
        .as_ref()
        .map_or((0, 0), |e| (e.oprcom, e.oprnegate));
    let mut self_commutator = false;
    let mut com_id = 0;
    if let Some(c) = &p.com {
        com_id = get_other_operator(cx, ctx, &mut cur, c, p.right, p.left, &p)?;
        if com_id != 0 && !owns_oper(ctx, &cur, com_id) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Operator,
                &name_list(c),
            ));
        }
        if com_id == 0 {
            self_commutator = true;
        }
    }
    let mut neg_id = 0;
    if let Some(n) = &p.neg {
        neg_id = get_other_operator(cx, ctx, &mut cur, n, p.left, p.right, &p)?;
        if neg_id != 0 && !owns_oper(ctx, &cur, neg_id) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Operator,
                &name_list(n),
            ));
        }
        if neg_id == 0 || neg_id == shell_id {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "operator cannot be its own negator"
            ));
        }
    }
    if old_com != 0 {
        if com_id == 0 {
            com_id = old_com;
        } else if old_com != com_id {
            return Err(match opname(&cur, old_com) {
                Some(o) => error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "commutator operator %s is already the commutator of operator %s", o, &p.name
                ),
                None => error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "commutator operator %u is already the commutator of operator %s",
                    old_com,
                    &p.name
                ),
            });
        }
    }
    if old_neg != 0 {
        if neg_id == 0 {
            neg_id = old_neg;
        } else if old_neg != neg_id {
            return Err(match opname(&cur, old_neg) {
                Some(o) => error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "negator operator %s is already the negator of operator %s", o, &p.name
                ),
                None => error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "negator operator %u is already the negator of operator %s", old_neg, &p.name
                ),
            });
        }
    }
    validate_params(
        p.left,
        p.right,
        result,
        com_id != 0,
        neg_id != 0,
        p.rest != 0,
        p.join != 0,
        p.canmerge,
        p.canhash,
    )?;
    let mut row = shell_row(&p.name, p.ns, ctx.role, p.left, p.right);
    row.oprcanmerge = p.canmerge;
    row.oprcanhash = p.canhash;
    row.oprresult = result;
    row.oprcom = com_id;
    row.oprnegate = neg_id;
    row.oprcode = p.proc;
    row.oprrest = p.rest;
    row.oprjoin = p.join;
    let oprid = if shell_id != 0 {
        row.oid = shell_id;
        cur = cur.operator_update(ctx.xact, &row, true)?;
        shell_id
    } else {
        let (id, snap) = cur.operator_insert(ctx.xact, &row)?;
        cur = snap;
        id
    };
    if self_commutator {
        com_id = oprid;
    }
    if com_id != 0 || neg_id != 0 {
        cur = update_operator_links(ctx, cur, oprid, com_id, neg_id, result)?;
    }
    Ok(cur)
}

/// `UpdateOperatorLinks` (not for deletion): make the commutator and
/// negator point back at `base`.
fn update_operator_links(
    ctx: &QueryCtx,
    mut cur: CatalogSnapshot,
    base: Oid,
    com: Oid,
    neg: Oid,
    result: Oid,
) -> Result<CatalogSnapshot> {
    if com != 0
        && let Some(mut t) = cur.oper(com).cloned()
    {
        let mut update = false;
        if t.oprcom != base {
            if t.oprcom != 0 {
                return Err(match opname(&cur, t.oprcom) {
                    Some(third) => error!(
                        sqlstate::INVALID_FUNCTION_DEFINITION,
                        "commutator operator %s is already the commutator of operator %s",
                        &t.oprname,
                        third
                    ),
                    None => error!(
                        sqlstate::INVALID_FUNCTION_DEFINITION,
                        "commutator operator %s is already the commutator of operator %u",
                        &t.oprname,
                        t.oprcom
                    ),
                });
            }
            t.oprcom = base;
            update = true;
        }
        if t.oprcom == base && result != 0 && t.oprresult != 0 && result != t.oprresult {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "commutator operator %s does not return the same data type as operator %s",
                &t.oprname,
                opname(&cur, base).unwrap_or_default()
            ));
        }
        if update {
            cur = cur.operator_update(ctx.xact, &t, false)?;
        }
    }
    if neg != 0
        && let Some(mut t) = cur.oper(neg).cloned()
    {
        let mut update = false;
        if t.oprnegate != base {
            if t.oprnegate != 0 {
                return Err(match opname(&cur, t.oprnegate) {
                    Some(third) => error!(
                        sqlstate::INVALID_FUNCTION_DEFINITION,
                        "negator operator %s is already the negator of operator %s",
                        &t.oprname,
                        third
                    ),
                    None => error!(
                        sqlstate::INVALID_FUNCTION_DEFINITION,
                        "negator operator %s is already the negator of operator %u",
                        &t.oprname,
                        t.oprnegate
                    ),
                });
            }
            t.oprnegate = base;
            update = true;
        }
        if t.oprnegate == base && result != 0 && t.oprresult != 0 && result != t.oprresult {
            return Err(error!(
                sqlstate::INVALID_FUNCTION_DEFINITION,
                "negator operator %s does not return the same data type as operator %s",
                &t.oprname,
                opname(&cur, base).unwrap_or_default()
            ));
        }
        if update {
            cur = cur.operator_update(ctx.xact, &t, false)?;
        }
    }
    Ok(cur)
}

// --- ALTER OPERATOR ------------------------------------------------------------

/// `ValidateOperatorReference`.
fn validate_operator_reference(
    cx: &Cx,
    ctx: &QueryCtx,
    names: &[String],
    l: Oid,
    r: Oid,
) -> Result<Oid> {
    let (o, defined) = operator_lookup(cx, cx.cat, names, l, r)?;
    if o == 0 {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "operator does not exist: %s",
            op_signature(cx, names, l, r)
        ));
    }
    if !defined {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "operator is only a shell: %s",
            op_signature(cx, names, l, r)
        ));
    }
    if !owns_oper(ctx, cx.cat, o) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Operator,
            &name_list(names),
        ));
    }
    Ok(o)
}

fn alter_operator(cx: &Cx, ctx: &QueryCtx, s: &ast::AlterOperatorStmt) -> Result<CatalogSnapshot> {
    let opr_id = lookup_oper_with_args(cx, &s.opername, false)?.unwrap();
    let old = cx.cat.oper(opr_id).unwrap().clone();
    let (mut rest_name, mut join_name, mut com_name, mut neg_name) = (None, None, None, None);
    let (mut update_rest, mut update_join) = (false, false);
    let (mut can_merge, mut can_hash) = (false, false);
    let (mut update_merges, mut update_hashes) = (false, false);
    for d in &s.options {
        let param = if d.arg.is_none() {
            Vec::new()
        } else {
            def_qualified_name(d)?
        };
        match d.defname.as_str() {
            "restrict" => {
                rest_name = (!param.is_empty()).then_some(param);
                update_rest = true;
            }
            "join" => {
                join_name = (!param.is_empty()).then_some(param);
                update_join = true;
            }
            "commutator" => com_name = Some(def_qualified_name(d)?),
            "negator" => neg_name = Some(def_qualified_name(d)?),
            "merges" => {
                can_merge = crate::copy::def_bool(d)?;
                update_merges = true;
            }
            "hashes" => {
                can_hash = crate::copy::def_bool(d)?;
                update_hashes = true;
            }
            "leftarg" | "rightarg" | "function" | "procedure" => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "operator attribute \"%s\" cannot be changed", &d.defname
                ));
            }
            _ => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "operator attribute \"%s\" not recognized", &d.defname
                ));
            }
        }
    }
    if !owns_oper(ctx, cx.cat, opr_id) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Operator,
            &old.oprname,
        ));
    }
    let rest = rest_name
        .map(|n| validate_restriction_estimator(cx, ctx, &n))
        .transpose()?
        .unwrap_or(0);
    let join = join_name
        .map(|n| validate_join_estimator(cx, ctx, &n))
        .transpose()?
        .unwrap_or(0);
    let com = match &com_name {
        Some(n) => validate_operator_reference(cx, ctx, n, old.oprright, old.oprleft)?,
        None => 0,
    };
    let neg = match &neg_name {
        Some(n) => {
            let o = validate_operator_reference(cx, ctx, n, old.oprleft, old.oprright)?;
            if o == old.oid {
                return Err(error!(
                    sqlstate::INVALID_FUNCTION_DEFINITION,
                    "operator cannot be its own negator"
                ));
            }
            o
        }
        None => 0,
    };
    let cannot = |what: &'static str| {
        error!(
            sqlstate::INVALID_FUNCTION_DEFINITION,
            "operator attribute \"%s\" cannot be changed if it has already been set", what
        )
    };
    if com != 0 && old.oprcom != 0 && com != old.oprcom {
        return Err(cannot("commutator"));
    }
    if neg != 0 && old.oprnegate != 0 && neg != old.oprnegate {
        return Err(cannot("negator"));
    }
    if update_merges && old.oprcanmerge && !can_merge {
        return Err(cannot("merges"));
    }
    if update_hashes && old.oprcanhash && !can_hash {
        return Err(cannot("hashes"));
    }
    validate_params(
        old.oprleft,
        old.oprright,
        old.oprresult,
        com != 0,
        neg != 0,
        rest != 0,
        join != 0,
        can_merge,
        can_hash,
    )?;
    let mut row = old.clone();
    if update_rest {
        row.oprrest = rest;
    }
    if update_join {
        row.oprjoin = join;
    }
    if com != 0 {
        row.oprcom = com;
    }
    if neg != 0 {
        row.oprnegate = neg;
    }
    if update_merges {
        row.oprcanmerge = can_merge;
    }
    if update_hashes {
        row.oprcanhash = can_hash;
    }
    let mut cur = cx.cat.operator_update(ctx.xact, &row, true)?;
    if com != 0 || neg != 0 {
        cur = update_operator_links(ctx, cur, opr_id, com, neg, old.oprresult)?;
    }
    Ok(cur)
}

// --- access methods, operator classes and families ---------------------------------

struct AmProps {
    name: String,
    strategies: i32,
    support: i32,
    optsproc: i32,
    canorder: bool,
    canorderbyop: bool,
    canhash: bool,
    storage: bool,
}

/// `get_index_am_oid`.
pub(crate) fn index_am_oid(cx: &Cx, amname: &str) -> Result<Oid> {
    let Some(am) = cx.cat.am_by_name(amname) else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "access method \"%s\" does not exist", amname
        ));
    };
    if am.amtype != b'i' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "access method \"%s\" is not of type %s", amname, "INDEX"
        ));
    }
    Ok(am.oid)
}

/// What `GetIndexAmRoutineByAmId` gives for the access methods we have.
fn am_props(cx: &Cx, am: Oid) -> Result<AmProps> {
    let name = cx.cat.am(am).map_or(String::new(), |a| a.amname.clone());
    let p = |strategies, support, optsproc, canorder, canhash| AmProps {
        name: name.clone(),
        strategies,
        support,
        optsproc,
        canorder,
        canorderbyop: false,
        canhash,
        storage: false,
    };
    match cx.cat.am_kind(am) {
        BTREE_AM => Ok(p(5, 6, 5, true, false)),
        HASH_AM => Ok(p(1, 3, 3, false, true)),
        // gist.c / ginutil.c (the AMs themselves are Phase 4)
        GIST_AM => Ok(AmProps {
            canorderbyop: true,
            storage: true,
            ..p(0, 12, 10, false, false)
        }),
        GIN_AM => Ok(AmProps {
            storage: true,
            ..p(0, 7, 7, false, false)
        }),
        // spgutils.c, brin.c
        4000 => Ok(AmProps {
            canorderbyop: true,
            storage: true,
            ..p(0, 7, 7, false, false)
        }),
        3580 => Ok(AmProps {
            storage: true,
            ..p(0, 15, 5, false, false)
        }),
        catalog::EXT_AM_KIND => {
            let f = (cx.cat.index_am(am).map(|a| a.flags())).unwrap_or_default();
            Ok(AmProps {
                canorderbyop: f.canorderbyop,
                storage: f.storage,
                ..p(
                    f.strategies.into(),
                    f.support.into(),
                    f.optsprocnum.into(),
                    f.canorder,
                    f.canhash,
                )
            })
        }
        _ => Err(not_supported("operator classes for this access method")),
    }
}

fn am_name(cat: &CatalogSnapshot, am: Oid) -> String {
    cat.am(am).map_or(String::new(), |a| a.amname.clone())
}

fn ns_name(cat: &CatalogSnapshot, ns: Oid) -> String {
    cat.namespace(ns)
        .map_or(String::new(), |n| n.nspname.clone())
}

/// `OpfamilynameGetOpfid` / `OpclassnameGetOpcid` and the explicit-schema
/// lookups of `OpFamilyCacheLookup` / `OpClassCacheLookup`: `names` is the
/// possibly-qualified name; `Ok(None)` if missing and `missing_ok`.
pub(crate) fn lookup_opcf(
    cx: &Cx,
    class: Oid,
    am: Oid,
    names: &[String],
    missing_ok: bool,
) -> Result<Option<Oid>> {
    let (schema, name) = cx.cat.deconstruct_qualified_name(&names_ref(names))?;
    let find = |nsp: Oid| -> Option<Oid> {
        if class == PG_OPCLASS {
            cx.cat.opclass_by_name(am, name, nsp).map(|o| o.oid)
        } else {
            cx.cat.opfamily_by_name(am, name, nsp).map(|o| o.oid)
        }
    };
    let found = match schema {
        Some(s) => cx
            .cat
            .lookup_explicit_namespace(cx.sp, s, missing_ok)?
            .and_then(find),
        None => cx
            .sp
            .path
            .iter()
            .filter(|&&n| Some(n) != cx.sp.temp)
            .find_map(|&n| find(n)),
    };
    if found.is_none() && !missing_ok {
        let what = if class == PG_OPCLASS {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "operator class \"%s\" does not exist for access method \"%s\"",
                name_list(names),
                am_name(cx.cat, am)
            )
        } else {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "operator family \"%s\" does not exist for access method \"%s\"",
                name_list(names),
                am_name(cx.cat, am)
            )
        };
        return Err(what);
    }
    Ok(found)
}

fn opfamily_oid(cx: &Cx, am: Oid, names: &[String]) -> Result<Oid> {
    Ok(lookup_opcf(cx, PG_OPFAMILY, am, names, false)?.unwrap())
}

/// `CreateOpFamily`.
fn create_opfamily(
    cx: &Cx,
    ctx: &QueryCtx,
    amname: &str,
    am: Oid,
    name: &str,
    ns: Oid,
) -> Result<(Oid, CatalogSnapshot)> {
    if cx.cat.opfamily_by_name(am, name, ns).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "operator family \"%s\" for access method \"%s\" already exists", name, amname
        ));
    }
    cx.cat.opfamily_insert(ctx.xact, am, name, ns, ctx.role)
}

fn define_opfamily(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateOpFamilyStmt,
) -> Result<CatalogSnapshot> {
    let (ns, name) = creation_namespace(cx, &s.opfamilyname)?;
    check_schema_create(cx.cat, ctx, ns)?;
    let am = index_am_oid(cx, &s.amname)?;
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to create an operator family"
        ));
    }
    Ok(create_opfamily(cx, ctx, &s.amname, am, &name, ns)?.1)
}

/// `processTypesSpec`.
fn process_types_spec(cx: &Cx, a: &[TypeName]) -> Result<(Oid, Oid)> {
    let l = type_id(cx, &a[0])?;
    let r = if a.len() > 1 { type_id(cx, &a[1])? } else { l };
    if a.len() > 2 {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "one or two argument types must be specified"
        ));
    }
    Ok((l, r))
}

fn invalid(msg: PgError) -> PgError {
    msg
}

/// `assignOperTypes`.
fn assign_oper_types(cx: &Cx, am: &AmProps, m: &mut FamilyMember) -> Result<()> {
    let o = cx.cat.oper(m.object).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for operator %u", m.object
        )
    })?;
    if o.oprkind != b'b' {
        return Err(invalid(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "index operators must be binary"
        )));
    }
    if m.sortfamily != 0 {
        if !am.canorderbyop {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "access method \"%s\" does not support ordering operators", &am.name
            ));
        }
    } else if o.oprresult != BOOL {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "index search operators must return boolean"
        ));
    }
    if m.lefttype == 0 {
        m.lefttype = o.oprleft;
    }
    if m.righttype == 0 {
        m.righttype = o.oprright;
    }
    Ok(())
}

/// `assignProcTypes`.
fn assign_proc_types(cx: &Cx, am: &AmProps, m: &mut FamilyMember, typeoid: Oid) -> Result<()> {
    let p = cx.cat.proc(m.object).ok_or_else(|| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "cache lookup failed for function %u", m.object
        )
    })?;
    let arg = |i: usize| p.proargtypes.get(i).copied().unwrap_or(0);
    let def = |msg: PgError| -> Result<()> { Err(msg) };
    let (nargs, ret) = (p.pronargs as i32, p.prorettype);
    if m.number == am.optsproc {
        if typeoid != 0 {
            if (m.lefttype != 0 && m.lefttype != typeoid)
                || (m.righttype != 0 && m.righttype != typeoid)
            {
                return def(error!(
                    sqlstate::INVALID_OBJECT_DEFINITION,
                    "associated data types for operator class options parsing functions must match opclass input type"
                ));
            }
        } else if m.lefttype != m.righttype {
            return def(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "left and right associated data types for operator class options parsing functions must match"
            ));
        }
        if ret != VOID || nargs != 1 || arg(0) != INTERNAL {
            return def(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "invalid operator class options parsing function"
            )
            .hint(
                "Valid signature of operator class options parsing function is %s.",
                args!["(internal) RETURNS void"],
            ));
        }
    } else if am.canorder {
        let bad = |msg: PgError| -> Result<()> { Err(msg) };
        match m.number {
            1 => {
                if nargs != 2 {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering comparison functions must have two arguments"
                    ));
                }
                if ret != INT4 {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering comparison functions must return integer"
                    ));
                }
                if m.lefttype == 0 {
                    m.lefttype = arg(0);
                }
                if m.righttype == 0 {
                    m.righttype = arg(1);
                }
            }
            2 => {
                if nargs != 1 || arg(0) != INTERNAL {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering sort support functions must accept type \"internal\""
                    ));
                }
                if ret != VOID {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering sort support functions must return void"
                    ));
                }
            }
            3 => {
                if nargs != 5 {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering in_range functions must have five arguments"
                    ));
                }
                if ret != BOOL {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering in_range functions must return boolean"
                    ));
                }
                if m.lefttype == 0 {
                    m.lefttype = arg(0);
                }
                if m.righttype == 0 {
                    m.righttype = arg(2);
                }
            }
            4 => {
                if nargs != 1 {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering equal image functions must have one argument"
                    ));
                }
                if ret != BOOL {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering equal image functions must return boolean"
                    ));
                }
                if m.lefttype != m.righttype {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "ordering equal image functions must not be cross-type"
                    ));
                }
            }
            6 => {
                if nargs != 1 || arg(0) != INTERNAL {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "btree skip support functions must accept type \"internal\""
                    ));
                }
                if ret != VOID {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "btree skip support functions must return void"
                    ));
                }
                if m.lefttype != m.righttype {
                    return bad(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "btree skip support functions must not be cross-type"
                    ));
                }
            }
            _ => {}
        }
    } else if am.canhash {
        match m.number {
            1 => {
                if nargs != 1 {
                    return def(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "hash function 1 must have one argument"
                    ));
                }
                if ret != INT4 {
                    return def(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "hash function 1 must return integer"
                    ));
                }
            }
            2 => {
                if nargs != 2 {
                    return def(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "hash function 2 must have two arguments"
                    ));
                }
                if ret != INT8 {
                    return def(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "hash function 2 must return bigint"
                    ));
                }
            }
            _ => {}
        }
        if m.lefttype == 0 {
            m.lefttype = arg(0);
        }
        if m.righttype == 0 {
            m.righttype = arg(0);
        }
    }
    if m.lefttype == 0 {
        m.lefttype = typeoid;
    }
    if m.righttype == 0 {
        m.righttype = typeoid;
    }
    if m.lefttype == 0 || m.righttype == 0 {
        return def(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "associated data types must be specified for index support function"
        ));
    }
    Ok(())
}

/// `addFamilyMember`: no two members with the same number and types.
fn add_family_member(cx: &Cx, list: &mut Vec<FamilyMember>, m: FamilyMember) -> Result<()> {
    if list
        .iter()
        .any(|o| o.number == m.number && o.lefttype == m.lefttype && o.righttype == m.righttype)
    {
        let (l, r) = (cx.format_type(m.lefttype), cx.format_type(m.righttype));
        return Err(if m.is_func {
            error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "function number %d for (%s,%s) appears more than once", m.number, l, r
            )
        } else {
            error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "operator number %d for (%s,%s) appears more than once", m.number, l, r
            )
        });
    }
    list.push(m);
    Ok(())
}

fn check_oper_number(n: i32, max: i32) -> Result<()> {
    if n <= 0 || n > max {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "invalid operator number %d, must be between 1 and %d", n, max
        ));
    }
    Ok(())
}

fn check_func_number(n: i32, max: i32) -> Result<()> {
    if n <= 0 || n > max {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "invalid function number %d, must be between 1 and %d", n, max
        ));
    }
    Ok(())
}

fn define_opclass(cx: &Cx, ctx: &QueryCtx, s: &ast::CreateOpClassStmt) -> Result<CatalogSnapshot> {
    let (ns, opcname) = creation_namespace(cx, &s.opclassname)?;
    check_schema_create(cx.cat, ctx, ns)?;
    let am_oid = cx.cat.am_by_name(&s.amname).map(|a| a.oid).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "access method \"%s\" does not exist", &s.amname
        )
    })?;
    let am = am_props(cx, am_oid)?;
    let max_op = if am.strategies <= 0 {
        i16::MAX as i32
    } else {
        am.strategies
    };
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to create an operator class"
        ));
    }
    let typeoid = type_id(cx, &s.datatype)?;
    let mut cur = cx.cat.clone_snapshot();
    let family = if !s.opfamilyname.is_empty() {
        opfamily_oid(cx, am_oid, &s.opfamilyname)?
    } else if let Some(f) = cur.opfamily_by_name(am_oid, &opcname, ns) {
        f.oid
    } else {
        let (f, snap) = create_opfamily(cx, ctx, &s.amname, am_oid, &opcname, ns)?;
        cur = snap;
        f
    };
    let (mut operators, mut procs) = (Vec::new(), Vec::new());
    let mut storage = 0;
    for item in &s.items {
        match item.itemtype {
            ast::OPCLASS_ITEM_OPERATOR => {
                check_oper_number(item.number, max_op)?;
                let owa = item.name.as_ref().unwrap();
                let opr = if !owa.objargs.is_empty() {
                    lookup_oper_with_args(cx, owa, false)?.unwrap()
                } else {
                    lookup_oper_name(cx, &owa.objname, typeoid, typeoid, false)?.unwrap()
                };
                let sortfamily = if item.order_family.is_empty() {
                    0
                } else {
                    opfamily_oid(cx, BTREE_AM, &item.order_family)?
                };
                let mut m = FamilyMember {
                    is_func: false,
                    object: opr,
                    number: item.number,
                    sortfamily,
                    ..Default::default()
                };
                assign_oper_types(cx, &am, &mut m)?;
                add_family_member(cx, &mut operators, m)?;
            }
            ast::OPCLASS_ITEM_FUNCTION => {
                check_func_number(item.number, am.support)?;
                let owa = item.name.as_ref().unwrap();
                let f = lookup_func_with_args(cx, ObjectType::Function, owa, false)?.unwrap();
                let mut m = FamilyMember {
                    is_func: true,
                    object: f,
                    number: item.number,
                    ..Default::default()
                };
                if !item.class_args.is_empty() {
                    (m.lefttype, m.righttype) = process_types_spec(cx, &item.class_args)?;
                }
                assign_proc_types(cx, &am, &mut m, typeoid)?;
                add_family_member(cx, &mut procs, m)?;
            }
            ast::OPCLASS_ITEM_STORAGETYPE => {
                if storage != 0 {
                    return Err(error!(
                        sqlstate::INVALID_OBJECT_DEFINITION,
                        "storage type specified more than once"
                    ));
                }
                storage = type_id(cx, item.storedtype.as_ref().unwrap())?;
            }
            _ => unreachable!(),
        }
    }
    if storage != 0 {
        if storage == typeoid {
            storage = 0;
        } else if !am.storage {
            return Err(error!(
                sqlstate::INVALID_OBJECT_DEFINITION,
                "storage type cannot be different from data type for access method \"%s\"",
                &s.amname
            ));
        }
    }
    if cur.opclass_by_name(am_oid, &opcname, ns).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "operator class \"%s\" for access method \"%s\" already exists", &opcname, &s.amname
        ));
    }
    if s.is_default
        && let Some(c) = cur
            .rows
            .opclass
            .iter()
            .find(|c| c.opcmethod == am_oid && c.opcintype == typeoid && c.opcdefault)
    {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "could not make operator class \"%s\" be default for type %s",
            &opcname,
            type_name_to_string(&s.datatype)
        )
        .detail(
            "Operator class \"%s\" already is the default.",
            args![&c.opcname],
        ));
    }
    let def = OpclassDef {
        name: opcname,
        namespace: ns,
        owner: ctx.role,
        am: am_oid,
        family,
        intype: typeoid,
        is_default: s.is_default,
        keytype: storage,
        operators,
        procs,
    };
    Ok(cur.create_opclass(ctx.xact, &def)?.1)
}

fn alter_opfamily(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::AlterOpFamilyStmt,
    notices: &mut Vec<PgError>,
) -> Result<CatalogSnapshot> {
    let am_oid = cx.cat.am_by_name(&s.amname).map(|a| a.oid).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "access method \"%s\" does not exist", &s.amname
        )
    })?;
    let am = am_props(cx, am_oid)?;
    let max_op = if am.strategies <= 0 {
        i16::MAX as i32
    } else {
        am.strategies
    };
    let family = opfamily_oid(cx, am_oid, &s.opfamilyname)?;
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to alter an operator family"
        ));
    }
    let (mut operators, mut procs) = (Vec::new(), Vec::new());
    if s.is_drop {
        for item in &s.items {
            let (is_func, max) = match item.itemtype {
                ast::OPCLASS_ITEM_OPERATOR => (false, max_op),
                _ => (true, am.support),
            };
            if is_func {
                check_func_number(item.number, max)?;
            } else {
                check_oper_number(item.number, max)?;
            }
            let (l, r) = process_types_spec(cx, &item.class_args)?;
            let m = FamilyMember {
                is_func,
                number: item.number,
                lefttype: l,
                righttype: r,
                ..Default::default()
            };
            add_family_member(cx, if is_func { &mut procs } else { &mut operators }, m)?;
        }
        // dropOperators, dropProcedures
        let mut cur = cx.cat.clone_snapshot();
        for (list, is_func) in [(&operators, false), (&procs, true)] {
            for m in list {
                let id = if is_func {
                    cur.amproc(family, m.lefttype, m.righttype, m.number as i16)
                        .map(|a| a.oid)
                } else {
                    cur.amop(family, m.lefttype, m.righttype, m.number as i16)
                        .map(|a| a.oid)
                };
                let Some(id) = id else {
                    let what = if is_func {
                        error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "function %d(%s,%s) does not exist in operator family \"%s\"",
                            m.number,
                            cx.format_type(m.lefttype),
                            cx.format_type(m.righttype),
                            name_list(&s.opfamilyname)
                        )
                    } else {
                        error!(
                            sqlstate::UNDEFINED_OBJECT,
                            "operator %d(%s,%s) does not exist in operator family \"%s\"",
                            m.number,
                            cx.format_type(m.lefttype),
                            cx.format_type(m.righttype),
                            name_list(&s.opfamilyname)
                        )
                    };
                    return Err(what);
                };
                let class = if is_func { PG_AMPROC } else { PG_AMOP };
                let cx2 = Cx {
                    cat: &cur,
                    sp: cx.sp,
                    dt: cx.dt,
                    sql: cx.sql,
                    params: None,
                    warnings: Default::default(),
                    opened: Default::default(),
                };
                cur = crate::typecmds::perform_deletion(
                    &cx2,
                    ctx,
                    &[(class, id, 0)],
                    false,
                    notices,
                )?;
            }
        }
        return Ok(cur);
    }
    for item in &s.items {
        match item.itemtype {
            ast::OPCLASS_ITEM_OPERATOR => {
                check_oper_number(item.number, max_op)?;
                let owa = item.name.as_ref().unwrap();
                if owa.objargs.is_empty() {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "operator argument types must be specified in ALTER OPERATOR FAMILY"
                    ));
                }
                let opr = lookup_oper_with_args(cx, owa, false)?.unwrap();
                let sortfamily = if item.order_family.is_empty() {
                    0
                } else {
                    opfamily_oid(cx, BTREE_AM, &item.order_family)?
                };
                let mut m = FamilyMember {
                    object: opr,
                    number: item.number,
                    sortfamily,
                    ..Default::default()
                };
                assign_oper_types(cx, &am, &mut m)?;
                add_family_member(cx, &mut operators, m)?;
            }
            ast::OPCLASS_ITEM_FUNCTION => {
                check_func_number(item.number, am.support)?;
                let owa = item.name.as_ref().unwrap();
                let f = lookup_func_with_args(cx, ObjectType::Function, owa, false)?.unwrap();
                let mut m = FamilyMember {
                    is_func: true,
                    object: f,
                    number: item.number,
                    ..Default::default()
                };
                if !item.class_args.is_empty() {
                    (m.lefttype, m.righttype) = process_types_spec(cx, &item.class_args)?;
                }
                assign_proc_types(cx, &am, &mut m, 0)?;
                add_family_member(cx, &mut procs, m)?;
            }
            _ => {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "STORAGE cannot be specified in ALTER OPERATOR FAMILY"
                ));
            }
        }
    }
    // storeOperators / storeProcedures: duplicates in the family
    for m in &operators {
        if cx
            .cat
            .amop(family, m.lefttype, m.righttype, m.number as i16)
            .is_some()
        {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "operator %d(%s,%s) already exists in operator family \"%s\"",
                m.number,
                cx.format_type(m.lefttype),
                cx.format_type(m.righttype),
                name_list(&s.opfamilyname)
            ));
        }
    }
    for m in &procs {
        if cx
            .cat
            .amproc(family, m.lefttype, m.righttype, m.number as i16)
            .is_some()
        {
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "function %d(%s,%s) already exists in operator family \"%s\"",
                m.number,
                cx.format_type(m.lefttype),
                cx.format_type(m.righttype),
                name_list(&s.opfamilyname)
            ));
        }
    }
    cx.cat
        .add_family_members(ctx.xact, am_oid, family, &operators, &procs)
}

// --- DROP -----------------------------------------------------------------------

pub(crate) fn schema_missing(cx: &Cx, names: &[String]) -> Option<String> {
    (names.len() >= 2)
        .then(|| names[names.len() - 2].clone())
        .filter(|s| cx.cat.namespace_by_name(s).is_none() && s != "pg_temp")
}

pub(crate) fn skip(id: &'static str, a: Vec<Arg>) -> PgError {
    PgError::new(
        errors::Severity::Notice,
        sqlstate::SUCCESSFUL_COMPLETION,
        id,
        a,
    )
}

/// `does_not_exist_skipping` for operators.
fn operator_skipping(cx: &Cx, owa: &ObjectWithArgs) -> PgError {
    if let Some(s) = schema_missing(cx, &owa.objname) {
        return skip("schema \"%s\" does not exist, skipping", args![s]);
    }
    for tn in owa.objargs.iter().flatten() {
        let names = names_ref(&tn.names);
        if cx
            .cat
            .lookup_type_name(cx.sp, &names, !tn.array_bounds.is_empty(), true)
            .ok()
            .flatten()
            .is_none()
        {
            if let Some(s) = schema_missing(cx, &tn.names) {
                return skip("schema \"%s\" does not exist, skipping", args![s]);
            }
            return skip(
                "type \"%s\" does not exist, skipping",
                args![type_name_to_string(tn)],
            );
        }
    }
    skip(
        "operator %s does not exist, skipping",
        args![name_list(&owa.objname)],
    )
}

pub(crate) fn names_of(n: &Node) -> Vec<String> {
    match n {
        Node::List(l) => l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        Node::String(s) => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn drop_objects(
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let mut roots: Vec<ObjAddr> = Vec::new();
    for obj in &s.objects {
        let root = match s.remove_type {
            ObjectType::Operator => {
                let Node::ObjectWithArgs(owa) = obj else {
                    return Err(not_supported("this DROP target"));
                };
                match lookup_oper_with_args(cx, owa, s.missing_ok)? {
                    Some(o) if o != 0 => {
                        if !owns_oper(ctx, cx.cat, o) {
                            return Err(crate::aclchk::not_owner_error(
                                ObjectType::Operator,
                                &name_list(&owa.objname),
                            ));
                        }
                        (PG_OPERATOR, o, 0)
                    }
                    _ => {
                        notices.push(operator_skipping(cx, owa));
                        continue;
                    }
                }
            }
            t => {
                let list = names_of(obj);
                let (class, kind) = if t == ObjectType::Opclass {
                    (PG_OPCLASS, "operator class")
                } else {
                    (PG_OPFAMILY, "operator family")
                };
                let am = index_am_oid(cx, &list[0])?;
                let names = &list[1..];
                match lookup_opcf(cx, class, am, names, s.missing_ok)? {
                    Some(o) => {
                        let owner = if class == PG_OPCLASS {
                            cx.cat.opclass(o).map_or(0, |c| c.opcowner)
                        } else {
                            cx.cat.opfamily(o).map_or(0, |c| c.opfowner)
                        };
                        if !crate::aclchk::owns(ctx, owner) {
                            return Err(crate::aclchk::not_owner_error(t, &name_list(&list)));
                        }
                        (class, o, 0)
                    }
                    None => {
                        notices.push(match schema_missing(cx, names) {
                            Some(sch) => skip("schema \"%s\" does not exist, skipping", args![sch]),
                            None if class == PG_OPCLASS => skip(
                                "operator class \"%s\" does not exist for access method \"%s\", skipping",
                                args![name_list(names), list[0].clone()],
                            ),
                            None => skip(
                                "operator family \"%s\" does not exist for access method \"%s\", skipping",
                                args![name_list(names), list[0].clone()],
                            ),
                        });
                        let _ = kind;
                        continue;
                    }
                }
            }
        };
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
        s.behavior == DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}

// --- ALTER ... RENAME / OWNER / SET SCHEMA -----------------------------------------

/// The class and OID an ALTER names, with its name, namespace and owner.
struct Target {
    class: Oid,
    id: Oid,
    name: String,
    ns: Oid,
    owner: Oid,
    am: Oid,
    objtype: ObjectType,
}

fn alter_target(cx: &Cx, t: ObjectType, obj: &Node, missing_ok: bool) -> Result<Option<Target>> {
    if t == ObjectType::Operator {
        let Node::ObjectWithArgs(owa) = obj else {
            return Err(not_supported("this ALTER"));
        };
        let Some(id) = lookup_oper_with_args(cx, owa, missing_ok)? else {
            return Ok(None);
        };
        let o = cx.cat.oper(id).unwrap();
        return Ok(Some(Target {
            class: PG_OPERATOR,
            id,
            name: o.oprname.clone(),
            ns: o.oprnamespace,
            owner: o.oprowner,
            am: 0,
            objtype: t,
        }));
    }
    if t == ObjectType::Collation {
        let names = names_of(obj);
        let Some(id) = crate::collationcmds::lookup(cx, &names, missing_ok)? else {
            return Ok(None);
        };
        let c = cx.cat.collation(id).unwrap();
        return Ok(Some(Target {
            class: catalog::PG_COLLATION,
            id,
            name: c.collname.clone(),
            ns: c.collnamespace,
            owner: c.collowner,
            am: 0,
            objtype: t,
        }));
    }
    if t == ObjectType::Conversion {
        let names = names_of(obj);
        let Some(id) = crate::conversioncmds::lookup(cx, &names, missing_ok)? else {
            return Ok(None);
        };
        let c = cx.cat.conversion(id).unwrap();
        return Ok(Some(Target {
            class: catalog::PG_CONVERSION,
            id,
            name: c.conname.clone(),
            ns: c.connamespace,
            owner: c.conowner,
            am: 0,
            objtype: t,
        }));
    }
    if let Some(class) = crate::tsearchcmds::class_of(t) {
        let names = names_of(obj);
        let Some(id) = crate::tsearchcmds::lookup(cx, class, &names, missing_ok)? else {
            return Ok(None);
        };
        let (name, ns, owner) = crate::tsearchcmds::row_info(cx.cat, class, id);
        return Ok(Some(Target {
            class,
            id,
            name,
            ns,
            owner,
            am: 0,
            objtype: t,
        }));
    }
    let list = names_of(obj);
    let am = index_am_oid(cx, &list[0])?;
    let class = if t == ObjectType::Opclass {
        PG_OPCLASS
    } else {
        PG_OPFAMILY
    };
    let Some(id) = lookup_opcf(cx, class, am, &list[1..], missing_ok)? else {
        return Ok(None);
    };
    let (name, ns, owner) = if class == PG_OPCLASS {
        let c = cx.cat.opclass(id).unwrap();
        (c.opcname.clone(), c.opcnamespace, c.opcowner)
    } else {
        let c = cx.cat.opfamily(id).unwrap();
        (c.opfname.clone(), c.opfnamespace, c.opfowner)
    };
    Ok(Some(Target {
        class,
        id,
        name,
        ns,
        owner,
        am,
        objtype: t,
    }))
}

/// `IsThereOpClassInNamespace` / `IsThereOpFamilyInNamespace`.
fn check_no_opcf_conflict(cx: &Cx, t: &Target, name: &str, ns: Oid) -> Result<()> {
    if t.class == catalog::PG_COLLATION {
        return crate::collationcmds::is_there_in_namespace(cx.cat, name, ns);
    }
    if t.class == catalog::PG_CONVERSION {
        // report_namespace_conflict
        return if cx.cat.conversion_by_name(name, ns).is_some() {
            Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "conversion \"%s\" already exists in schema \"%s\"",
                name,
                ns_name(cx.cat, ns)
            ))
        } else {
            Ok(())
        };
    }
    if crate::tsearchcmds::is_ts_class(t.class) {
        return if crate::tsearchcmds::exists_in(cx.cat, t.class, name, ns) {
            Err(crate::tsearchcmds::namespace_conflict(
                cx.cat, t.class, name, ns,
            ))
        } else {
            Ok(())
        };
    }
    let exists = if t.class == PG_OPCLASS {
        cx.cat.opclass_by_name(t.am, name, ns).is_some()
    } else {
        cx.cat.opfamily_by_name(t.am, name, ns).is_some()
    };
    if !exists {
        return Ok(());
    }
    let (a, n) = (am_name(cx.cat, t.am), ns_name(cx.cat, ns));
    Err(if t.class == PG_OPCLASS {
        error!(
            sqlstate::DUPLICATE_OBJECT,
            "operator class \"%s\" for access method \"%s\" already exists in schema \"%s\"",
            name,
            a,
            n
        )
    } else {
        error!(
            sqlstate::DUPLICATE_OBJECT,
            "operator family \"%s\" for access method \"%s\" already exists in schema \"%s\"",
            name,
            a,
            n
        )
    })
}

/// `alter_op_object` or `alter_ts_object` by class.
fn alter_any(
    cat: &CatalogSnapshot,
    x: &storage::Transaction,
    class: Oid,
    id: Oid,
    vals: &Vec<(&'static str, Option<Datum>)>,
) -> Result<CatalogSnapshot> {
    if class == catalog::PG_COLLATION {
        cat.alter_collation_object(x, id, vals)
    } else if class == catalog::PG_CONVERSION {
        cat.alter_conversion_object(x, id, vals)
    } else if crate::tsearchcmds::is_ts_class(class) {
        cat.alter_ts_object(x, class, id, vals)
    } else {
        cat.alter_op_object(x, class, id, vals)
    }
}

fn rename(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let obj = r
        .object
        .as_ref()
        .ok_or_else(|| not_supported("this ALTER"))?;
    let t = alter_target(cx, r.rename_type, obj, false)?.unwrap();
    if !ctx.superuser {
        if crate::tsearchcmds::is_ts_class(t.class) && t.owner == 0 {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be superuser to rename %s",
                Arg::Msg(crate::tsearchcmds::describe(cx, t.class, t.id))
            ));
        }
        if !cx.cat.has_privs_of_role(ctx.role, t.owner) {
            return Err(crate::aclchk::not_owner_error(t.objtype, &t.name));
        }
        check_schema_create(cx.cat, ctx, t.ns)?;
    }
    check_no_opcf_conflict(cx, &t, &r.newname, t.ns)?;
    let col = if t.class == catalog::PG_COLLATION {
        "collname"
    } else if t.class == catalog::PG_CONVERSION {
        "conname"
    } else if crate::tsearchcmds::is_ts_class(t.class) {
        crate::tsearchcmds::columns(t.class).0
    } else if t.class == PG_OPCLASS {
        "opcname"
    } else {
        "opfname"
    };
    alter_any(
        cx.cat,
        ctx.xact,
        t.class,
        t.id,
        &vec![(col, name_datum(&r.newname))],
    )
}

fn alter_owner(cx: &Cx, ctx: &QueryCtx, a: &ast::AlterOwnerStmt) -> Result<CatalogSnapshot> {
    let obj = a
        .object
        .as_ref()
        .ok_or_else(|| not_supported("this ALTER"))?;
    // the new owner is looked up first (ExecAlterOwnerStmt)
    let new = match a.newowner.roletype {
        ast::RoleSpecType::CString => {
            let n = a.newowner.rolename.as_deref().unwrap_or_default();
            cx.cat.authid_by_name(n).map(|r| r.oid).ok_or_else(|| {
                error!(sqlstate::UNDEFINED_OBJECT, "role \"%s\" does not exist", n)
            })?
        }
        ast::RoleSpecType::Public => {
            return Err(error!(
                sqlstate::RESERVED_NAME,
                "role name \"%s\" is reserved", "public"
            ));
        }
        _ => ctx.role,
    };
    let t = alter_target(cx, a.object_type, obj, false)?.unwrap();
    if t.owner == new {
        return Ok(cx.cat.clone_snapshot());
    }
    if !ctx.superuser {
        if !cx.cat.has_privs_of_role(ctx.role, t.owner) {
            return Err(crate::aclchk::not_owner_error(t.objtype, &t.name));
        }
        if !cx.cat.member_can_set_role(ctx.role, new) {
            let n = cx
                .cat
                .authid(new)
                .map_or(String::new(), |r| r.rolname.clone());
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be able to SET ROLE \"%s\"", n
            ));
        }
        if !cx
            .cat
            .object_aclcheck(PG_NAMESPACE_RELID, t.ns, new, ACL_CREATE)
        {
            return Err(crate::aclchk::aclcheck_error(
                ObjectType::Schema,
                &ns_name(cx.cat, t.ns),
            ));
        }
    }
    let col = match t.class {
        catalog::PG_COLLATION => "collowner",
        catalog::PG_CONVERSION => "conowner",
        c if crate::tsearchcmds::is_ts_class(c) => crate::tsearchcmds::columns(c).2,
        PG_OPERATOR => "oprowner",
        PG_OPCLASS => "opcowner",
        _ => "opfowner",
    };
    alter_any(
        cx.cat,
        ctx.xact,
        t.class,
        t.id,
        &vec![(col, oid_datum(new))],
    )
}

fn alter_schema(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterObjectSchemaStmt,
) -> Result<Option<CatalogSnapshot>> {
    let obj = a
        .object
        .as_ref()
        .ok_or_else(|| not_supported("this ALTER"))?;
    let t = alter_target(cx, a.object_type, obj, a.missing_ok)?.unwrap();
    // LookupCreationNamespace
    let new = cx
        .cat
        .lookup_explicit_namespace(cx.sp, &a.newschema, false)?
        .unwrap();
    check_schema_create(cx.cat, ctx, new)?;
    // CheckSetNamespace
    if cx.cat.temp_backend(new).is_some() || cx.cat.temp_backend(t.ns).is_some() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move objects into or out of temporary schemas"
        ));
    }
    if new == 99 || t.ns == 99 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot move objects into or out of TOAST schema"
        ));
    }
    if new == t.ns {
        return Ok(None);
    }
    if !ctx.superuser && crate::tsearchcmds::is_ts_class(t.class) && t.owner == 0 {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to set schema of %s",
            Arg::Msg(crate::tsearchcmds::describe(cx, t.class, t.id))
        ));
    }
    if !ctx.superuser && !cx.cat.has_privs_of_role(ctx.role, t.owner) {
        return Err(crate::aclchk::not_owner_error(t.objtype, &t.name));
    }
    let col = match t.class {
        catalog::PG_COLLATION => {
            check_no_opcf_conflict(cx, &t, &t.name, new)?;
            "collnamespace"
        }
        catalog::PG_CONVERSION => {
            check_no_opcf_conflict(cx, &t, &t.name, new)?;
            "connamespace"
        }
        c if crate::tsearchcmds::is_ts_class(c) => {
            check_no_opcf_conflict(cx, &t, &t.name, new)?;
            crate::tsearchcmds::columns(c).1
        }
        PG_OPERATOR => {
            let o = cx.cat.oper(t.id).unwrap();
            if cx
                .cat
                .oper_by_key(&o.oprname, o.oprleft, o.oprright, new)
                .is_some()
            {
                // pg_operator's unique index
                let mut e = error!(
                    sqlstate::UNIQUE_VIOLATION,
                    "duplicate key value violates unique constraint \"%s\"",
                    "pg_operator_oprname_l_r_n_index"
                )
                .detail(
                    "Key (oprname, oprleft, oprright, oprnamespace)=(%s, %u, %u, %u) already exists.",
                    args![&o.oprname, o.oprleft, o.oprright, new],
                );
                e.schema = Some("pg_catalog".into());
                e.table = Some("pg_operator".into());
                e.constraint = Some("pg_operator_oprname_l_r_n_index".into());
                return Err(e);
            }
            "oprnamespace"
        }
        PG_OPCLASS => {
            check_no_opcf_conflict(cx, &t, &t.name, new)?;
            "opcnamespace"
        }
        _ => {
            check_no_opcf_conflict(cx, &t, &t.name, new)?;
            "opfnamespace"
        }
    };
    Ok(Some(alter_any(
        cx.cat,
        ctx.xact,
        t.class,
        t.id,
        &vec![(col, oid_datum(new))],
    )?))
}

/// The schema of an operator, operator class or family, collation or
/// conversion (None: another kind of object).
pub(crate) fn member_namespace(cat: &CatalogSnapshot, class: Oid, id: Oid) -> Option<Oid> {
    match class {
        PG_OPERATOR => cat.oper(id).map(|o| o.oprnamespace),
        PG_OPCLASS => cat.opclass(id).map(|o| o.opcnamespace),
        catalog::PG_OPFAMILY => cat.opfamily(id).map(|o| o.opfnamespace),
        catalog::PG_COLLATION => cat.collation(id).map(|o| o.collnamespace),
        catalog::PG_CONVERSION => cat.conversion(id).map(|o| o.connamespace),
        _ => None,
    }
}

/// `AlterObjectNamespace_internal` for [`member_namespace`]'s kinds
/// (`ALTER EXTENSION ... SET SCHEMA`: no name conflict check beyond
/// the catalogs' own).
pub(crate) fn move_member(
    cat: &CatalogSnapshot,
    x: &storage::Transaction,
    class: Oid,
    id: Oid,
    new: Oid,
) -> Result<CatalogSnapshot> {
    let col = match class {
        PG_OPERATOR => "oprnamespace",
        PG_OPCLASS => "opcnamespace",
        catalog::PG_OPFAMILY => "opfnamespace",
        catalog::PG_COLLATION => "collnamespace",
        _ => "connamespace",
    };
    alter_any(cat, x, class, id, &vec![(col, oid_datum(new))])
}

// --- descriptions -------------------------------------------------------------------

/// `format_operator`: `name(left,right)`, qualified if not visible.
pub(crate) fn format_operator(cx: &Cx, oid: Oid) -> String {
    let Some(o) = cx.cat.oper(oid) else {
        return oid.to_string();
    };
    let visible = cx
        .sp
        .path
        .iter()
        .filter(|&&n| Some(n) != cx.sp.temp)
        .find_map(|&n| cx.cat.oper_by_key(&o.oprname, o.oprleft, o.oprright, n))
        .is_some_and(|f| f.oid == oid);
    let mut s = String::new();
    if !visible {
        s.push_str(&String::from_utf8_lossy(&types::quote_identifier(
            ns_name(cx.cat, o.oprnamespace).as_bytes(),
        )));
        s.push('.');
    }
    s.push_str(&o.oprname);
    let ty = |t: Oid| {
        if t != 0 {
            format_type_be(cx.cat, cx.sp, t)
        } else {
            "NONE".into()
        }
    };
    format!("{s}({},{})", ty(o.oprleft), ty(o.oprright))
}

/// `getObjectDescription` of an operator, operator class or family, or
/// one of their members.
pub(crate) fn describe(cx: &Cx, class: Oid, obj: Oid) -> Msg {
    let cat = cx.cat;
    let qualified = |visible: bool, ns: Oid, name: &str| -> String {
        let q =
            |s: &str| String::from_utf8_lossy(&types::quote_identifier(s.as_bytes())).into_owned();
        if visible {
            q(name)
        } else {
            format!("{}.{}", q(&ns_name(cat, ns)), q(name))
        }
    };
    let visible = |class: Oid, am: Oid, name: &str, id: Oid| -> bool {
        cx.sp
            .path
            .iter()
            .filter(|&&n| Some(n) != cx.sp.temp)
            .find_map(|&n| {
                if class == PG_OPCLASS {
                    cat.opclass_by_name(am, name, n).map(|o| o.oid)
                } else {
                    cat.opfamily_by_name(am, name, n).map(|o| o.oid)
                }
            })
            == Some(id)
    };
    let family_msg = |f: Oid| -> Msg {
        match cat.opfamily(f) {
            Some(o) => Msg {
                id: "operator family %s for access method %s",
                args: args![
                    qualified(
                        visible(PG_OPFAMILY, o.opfmethod, &o.opfname, f),
                        o.opfnamespace,
                        &o.opfname
                    ),
                    am_name(cat, o.opfmethod)
                ],
            },
            None => Msg {
                id: "operator family %u",
                args: args![f],
            },
        }
    };
    match class {
        PG_OPERATOR => Msg {
            id: "operator %s",
            args: args![format_operator(cx, obj)],
        },
        PG_OPCLASS => match cat.opclass(obj) {
            Some(o) => Msg {
                id: "operator class %s for access method %s",
                args: args![
                    qualified(
                        visible(PG_OPCLASS, o.opcmethod, &o.opcname, obj),
                        o.opcnamespace,
                        &o.opcname
                    ),
                    am_name(cat, o.opcmethod)
                ],
            },
            None => Msg {
                id: "operator class %u",
                args: args![obj],
            },
        },
        PG_OPFAMILY => family_msg(obj),
        PG_AMOP => match cat.amop_by_id(obj) {
            Some(a) => Msg {
                id: "operator %d (%s, %s) of %s: %s",
                args: vec![
                    Arg::from(a.amopstrategy as i32),
                    Arg::from(cx.format_type(a.amoplefttype)),
                    Arg::from(cx.format_type(a.amoprighttype)),
                    Arg::Msg(family_msg(a.amopfamily)),
                    Arg::from(format_operator(cx, a.amopopr)),
                ],
            },
            None => Msg {
                id: "operator of access method %u",
                args: args![obj],
            },
        },
        _ => match cat.amproc_by_id(obj) {
            Some(a) => Msg {
                id: "function %d (%s, %s) of %s: %s",
                args: vec![
                    Arg::from(a.amprocnum as i32),
                    Arg::from(cx.format_type(a.amproclefttype)),
                    Arg::from(cx.format_type(a.amprocrighttype)),
                    Arg::Msg(family_msg(a.amprocfamily)),
                    Arg::from(format_procedure(cx, a.amproc)),
                ],
            },
            None => Msg {
                id: "function of access method %u",
                args: args![obj],
            },
        },
    }
}
