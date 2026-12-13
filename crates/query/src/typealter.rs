//! ALTER TYPE / ALTER DOMAIN ... OWNER TO and SET SCHEMA (typecmds.c
//! `AlterTypeOwner`, `AlterTypeNamespace`), and tablecmds.c
//! `find_composite_type_dependencies` for ALTER TYPE ... ALTER ATTRIBUTE.
//! The rows are written by `catalog::tablecmds`.

use crate::QueryCtx;
use crate::analyze::{Cx, not_supported};
use catalog::{CatalogSnapshot, ObjAddr};
use errors::{Arg, Result, error, sqlstate};
use parser::ast::{self, Node, ObjectType};
use storage::Oid;

const PG_CLASS: Oid = 1259;
const PG_TYPE: Oid = 1247;
const PG_PROC: Oid = 1255;
const PG_OPERATOR: Oid = 2617;
const PG_CAST: Oid = 2605;
const PG_CONSTRAINT: Oid = 2606;

/// The type name of an ALTER TYPE/DOMAIN statement's object.
fn type_names(obj: &Option<Node>) -> Result<Vec<String>> {
    match obj {
        Some(Node::List(l)) => Ok(l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect()),
        Some(Node::TypeName(t)) => Ok(t.names.clone()),
        _ => Err(not_supported("this ALTER TYPE")),
    }
}

/// The checks `AlterTypeOwner` and `AlterTypeNamespace` share after the
/// lookup: a domain statement needs a domain, a table's row type goes
/// through ALTER TABLE, array types follow their element type.
fn check_target(cx: &Cx, typ: Oid, objtype: ObjectType, owner_stmt: bool) -> Result<()> {
    let cat = cx.cat;
    let t = cat.typ(typ).unwrap();
    if objtype == ObjectType::Domain && t.typtype != b'd' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "%s is not a domain",
            cx.format_type(typ)
        ));
    }
    // (AlterTypeNamespace checks the owner before the array type)
    if t.typtype == b'c' && cat.rel(t.typrelid).is_some_and(|r| r.relkind != b'c') && owner_stmt {
        return Err(table_row_type(cx, typ));
    }
    if cat.element_type(typ) != 0 {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot alter array type %s",
            cx.format_type(typ)
        )
        .hint(
            "You can alter type %s, which will alter the array type as well.",
            vec![Arg::from(cx.format_type(cat.element_type(typ)))],
        ));
    }
    Ok(())
}

fn table_row_type(cx: &Cx, typ: Oid) -> errors::PgError {
    error!(
        sqlstate::WRONG_OBJECT_TYPE,
        "%s is a table's row type",
        cx.format_type(typ)
    )
    .hint("Use %s instead.", vec![Arg::from("ALTER TABLE")])
}

/// `ExecAlterOwnerStmt` for a type or domain.
pub(crate) fn alter_owner(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterOwnerStmt,
) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let new = crate::tablecmds::role_oid(cat, ctx, &a.newowner)?;
    let names = type_names(&a.object)?;
    let n: Vec<&str> = names.iter().map(String::as_str).collect();
    // matches src/backend/commands/typecmds.c AlterTypeOwner: LookupTypeName
    // (a shell type too: pg_dump sets the owner of one)
    let Some(typ) = cat.lookup_type_name(cx.sp, &n, false, false)? else {
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "type \"%s\" does not exist",
            n.join(".")
        ));
    };
    check_target(cx, typ, a.object_type, true)?;
    let t = cat.typ(typ).unwrap();
    if t.typtype == b'm' {
        let range = (cat.rows.range.iter())
            .find(|r| r.rngmultitypid == typ)
            .map(|r| r.rngtypid);
        let mut e = error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot alter multirange type %s",
            cx.format_type(typ)
        );
        if let Some(r) = range {
            e = e.hint(
                "You can alter type %s, which will alter the multirange type as well.",
                vec![Arg::from(cx.format_type(r))],
            );
        }
        return Err(e);
    }
    if t.typowner == new {
        return Ok(cat.clone_snapshot());
    }
    if !ctx.superuser {
        if !cat.has_privs_of_role(ctx.role, t.typowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::Type,
                &cx.format_type(typ),
            ));
        }
        if !cat.member_can_set_role(ctx.role, new) {
            let n = cat.authid(new).map_or(String::new(), |r| r.rolname.clone());
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be able to SET ROLE \"%s\"", n
            ));
        }
        if !cat.object_aclcheck(
            catalog::PG_NAMESPACE_RELID,
            t.typnamespace,
            new,
            catalog::ACL_CREATE,
        ) {
            let ns = cat
                .namespace(t.typnamespace)
                .map_or("", |n| n.nspname.as_str());
            return Err(crate::aclchk::aclcheck_error(ObjectType::Schema, ns));
        }
    }
    let snap = cat.set_type_owner(ctx.xact, typ, new)?;
    ctx.xact.command_counter_increment()?;
    Ok(snap)
}

/// `ExecAlterObjectSchemaStmt` for a type or domain: the catalogs after
/// it (`None`: already in that schema).
pub(crate) fn alter_schema(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterObjectSchemaStmt,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let names = type_names(&a.object)?;
    let n: Vec<&str> = names.iter().map(String::as_str).collect();
    let typ = cat.typename_type_id(cx.sp, &n, false)?;
    let t = cat.typ(typ).unwrap();
    if a.object_type == ObjectType::Domain && t.typtype != b'd' {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "%s is not a domain",
            cx.format_type(typ)
        ));
    }
    // LookupCreationNamespace
    let new = cat
        .lookup_explicit_namespace(cx.sp, &a.newschema, false)?
        .unwrap();
    crate::opcmds::check_schema_create(cat, ctx, new)?;
    // AlterTypeNamespace_oid
    if !crate::aclchk::owns(ctx, t.typowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::Type,
            &cx.format_type(typ),
        ));
    }
    check_target(cx, typ, ObjectType::Type, false)?;
    let old = t.typnamespace;
    // CheckSetNamespace
    if old != new {
        if cat.temp_backend(new).is_some() || cat.temp_backend(old).is_some() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot move objects into or out of temporary schemas"
            ));
        }
        if new == 99 || old == 99 {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot move objects into or out of TOAST schema"
            ));
        }
        if cat.typ_by_name(&t.typname, new).is_some() {
            let ns = cat.namespace(new).map_or("", |n| n.nspname.as_str());
            return Err(error!(
                sqlstate::DUPLICATE_OBJECT,
                "type \"%s\" already exists in schema \"%s\"", &t.typname, ns
            ));
        }
    }
    if t.typtype == b'c' && cat.rel(t.typrelid).is_some_and(|r| r.relkind != b'c') {
        return Err(table_row_type(cx, typ));
    }
    if old == new {
        return Ok(None);
    }
    let snap = cat.set_type_namespace(ctx.xact, typ, new)?;
    ctx.xact.command_counter_increment()?;
    Ok(Some(snap))
}

/// `find_composite_type_dependencies`: nothing may store `typ` (a
/// composite type's row type) in a column, so its attributes can change
/// type. `orig` is the composite type's relation.
pub(crate) fn find_composite_type_dependencies(
    cx: &Cx,
    ctx: &QueryCtx,
    typ: Oid,
    orig: Oid,
) -> Result<()> {
    // the row type is locked before pg_depend is read (see recurse)
    lock_type(cx, ctx, typ)?;
    let deps = cx.cat.all_deps(ctx.xact)?;
    let mut visited = Vec::new();
    recurse(cx, ctx, &deps, typ, orig, &mut visited)
}

/// tablecmds.c find_composite_type_dependencies: lock the ALTERed
/// relation's rowtype and the types that depend on it, so a concurrent
/// command adding a new dependency on any of them is seen (ours: a wait
/// before the statement wrote anything retries it).
fn lock_type(cx: &Cx, ctx: &QueryCtx, typ: Oid) -> Result<()> {
    cx.cat
        .lock_object(ctx.xact, PG_TYPE, typ, storage::lmgr::ACCESS_EXCLUSIVE)
        .map(drop)
}

fn recurse(
    cx: &Cx,
    ctx: &QueryCtx,
    deps: &[(ObjAddr, ObjAddr, u8)],
    typ: Oid,
    orig: Oid,
    visited: &mut Vec<Oid>,
) -> Result<()> {
    if visited.contains(&typ) {
        return Ok(());
    }
    visited.push(typ);
    lock_type(cx, ctx, typ)?;
    let cat = cx.cat;
    let orig_rel = cat.rel(orig).unwrap();
    for &(dep, refd, _) in deps {
        if (refd.0, refd.1) != (PG_TYPE, typ) {
            continue;
        }
        match dep.0 {
            // operators and casts using the type are fine
            PG_OPERATOR | PG_CAST => {}
            // so are functions, unless argument defaults or a SQL body (stored
            // parse-analyzed) mention it
            PG_PROC => {
                let Some(p) = cat.proc(dep.1) else { continue };
                let mut uses = match &p.proargdefaults {
                    Some(s) => (crate::nodes::read::string_to_list(s)?.iter())
                        .any(|e| expr_uses_type(e, typ)),
                    None => false,
                };
                if let Some(Some(b)) = cat.rows.sqlbody.get(&dep.1) {
                    uses |= (crate::nodes::read::string_to_body(b)?.iter())
                        .any(|q| q.exprs().into_iter().any(|e| expr_uses_type(e, typ)));
                }
                if uses {
                    return Err(report_expr(cx, dep, orig_rel));
                }
            }
            PG_TYPE => {
                recurse(cx, ctx, deps, dep.1, orig, visited)?;
                // a domain's default expression
                if let Some(s) = cat.typ(dep.1).and_then(|t| t.typdefaultbin.as_ref())
                    && expr_uses_type(&crate::nodes::read::string_to_node(s)?, typ)
                {
                    return Err(report_expr(cx, dep, orig_rel));
                }
            }
            PG_CLASS => {
                let Some(rel) = cat.rel(dep.1) else { continue };
                let att = if dep.2 > 0 {
                    cat.attribute(dep.1, dep.2 as i16)
                } else {
                    (cat.attributes(dep.1).iter()).find(|a| a.atttypid == typ && !a.attisdropped)
                };
                if let Some(att) = att {
                    // RELKIND_HAS_STORAGE, RELKIND_HAS_PARTITIONS, foreign tables
                    if matches!(
                        rel.relkind,
                        b'r' | b'i' | b'S' | b't' | b'm' | b'p' | b'I' | b'f'
                    ) {
                        let (what, tail) = match orig_rel.relkind {
                            b'c' => ("type", "uses it"),
                            b'f' => ("foreign table", "uses its row type"),
                            _ => ("table", "uses its row type"),
                        };
                        return Err(report_column(
                            what,
                            tail,
                            &orig_rel.relname,
                            &rel.relname,
                            &att.attname,
                        ));
                    }
                    if rel.reltype != 0 && rel.reltype != typ {
                        recurse(cx, ctx, deps, rel.reltype, orig, visited)?;
                    }
                }
                // A use as a whole (not a column): an index or partition key
                // expression of the type needs a closer look.
                if dep.2 == 0 {
                    let mut exprs = Vec::new();
                    if let Some(i) = cat.index(dep.1) {
                        exprs.extend(i.indexprs.iter().chain(i.indpred.iter()));
                    }
                    if let Some(p) = cat.partitioned_table(dep.1) {
                        exprs.extend(p.partexprs.iter());
                    }
                    for s in exprs {
                        let l = match crate::nodes::read::string_to_list(s) {
                            Ok(l) => l,
                            Err(_) => vec![crate::nodes::read::string_to_node(s)?],
                        };
                        if l.iter().any(|e| expr_uses_type(e, typ)) {
                            return Err(report_expr(cx, dep, orig_rel));
                        }
                    }
                }
            }
            // A CHECK constraint on a domain over the type only blocks the
            // change if its expression refers to the type itself.
            PG_CONSTRAINT => {
                let Some(c) = cat.constraint(dep.1) else {
                    continue;
                };
                let uses = c.contypid != typ
                    || c.conbin.as_ref().is_some_and(|s| {
                        crate::nodes::read::string_to_node(s).is_ok_and(|e| expr_uses_type(&e, typ))
                    });
                if uses {
                    return Err(report_expr(cx, dep, orig_rel));
                }
            }
            _ => return Err(report_expr(cx, dep, orig_rel)),
        }
    }
    Ok(())
}

/// `report_type_used_in_column`.
fn report_column(what: &str, _tail: &str, orig: &str, rel: &str, att: &str) -> errors::PgError {
    match what {
        "type" => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter type \"%s\" because column \"%s.%s\" uses it", orig, rel, att
        ),
        "foreign table" => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter foreign table \"%s\" because column \"%s.%s\" uses its row type",
            orig,
            rel,
            att
        ),
        _ => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter table \"%s\" because column \"%s.%s\" uses its row type", orig, rel, att
        ),
    }
}

/// `report_type_used_in_expr`.
fn report_expr(cx: &Cx, dep: ObjAddr, orig_rel: &catalog::PgClass) -> errors::PgError {
    let what = crate::typecmds::describe(cx, dep);
    let name = orig_rel.relname.as_str();
    match orig_rel.relkind {
        b'c' => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter type \"%s\" because %s uses it",
            name,
            Arg::Msg(what)
        ),
        b'f' => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter foreign table \"%s\" because %s uses its row type",
            name,
            Arg::Msg(what)
        ),
        _ => error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot alter table \"%s\" because %s uses its row type",
            name,
            Arg::Msg(what)
        ),
    }
}

/// `CheckTypeDependencyInExpr`: some subexpression has the type `typ`.
fn expr_uses_type(e: &crate::nodes::Expr, typ: Oid) -> bool {
    e.typ() == typ || e.children().into_iter().any(|c| expr_uses_type(c, typ))
}
