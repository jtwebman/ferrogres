//! SECURITY LABEL (seclabel.c `ExecSecLabelStmt`: no label providers),
//! CREATE ACCESS METHOD (amcmds.c), CREATE/ALTER/DROP LANGUAGE
//! (proclang.c, alter.c) and DROP ACCESS METHOD. The rows are written by
//! `catalog::misccmds`.

use crate::QueryCtx;
use crate::analyze::{Cx, not_supported};
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, PG_AM, PG_LANGUAGE};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, Stmt};
use storage::Oid;

const INTERNAL: Oid = 2281;
const OID: Oid = 26;
const LANGUAGE_HANDLER: Oid = 2280;
const INDEX_AM_HANDLER: Oid = 325;
const TABLE_AM_HANDLER: Oid = 269;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::SecLabel(_) | Stmt::CreatePLang(_) | Stmt::CreateAm(_) => true,
        Stmt::Drop(d) => matches!(
            d.remove_type,
            ObjectType::Language | ObjectType::AccessMethod
        ),
        Stmt::Rename(r) => r.rename_type == ObjectType::Language,
        Stmt::AlterOwner(a) => a.object_type == ObjectType::Language,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::SecLabel(_) => "SECURITY LABEL",
        Stmt::CreatePLang(_) => "CREATE LANGUAGE",
        Stmt::CreateAm(_) => "CREATE ACCESS METHOD",
        Stmt::Drop(d) if d.remove_type == ObjectType::Language => "DROP LANGUAGE",
        Stmt::Drop(_) => "DROP ACCESS METHOD",
        _ => "ALTER LANGUAGE",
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
        Stmt::SecLabel(s) => {
            sec_label(sql, ctx, s)?;
            None
        }
        Stmt::CreatePLang(s) => Some(create_language(&cx, ctx, s)?),
        Stmt::CreateAm(s) => Some(create_am(&cx, ctx, s)?),
        Stmt::Drop(d) => drop_objects(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename_language(&cx, ctx, r)?),
        Stmt::AlterOwner(a) => alter_language_owner(&cx, ctx, a)?,
        _ => unreachable!(),
    };
    ctx.xact.command_counter_increment()?;
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

/// `ExecSecLabelStmt` (commands/seclabel.c): pick the provider among the
/// loaded libraries, check ownership as COMMENT does, let the provider
/// vet the label, then store it.
fn sec_label(sql: &str, ctx: &QueryCtx, s: &ast::SecLabelStmt) -> Result<()> {
    let providers = crate::modules::label_providers(&ctx.catalog.rows.libraries, &ctx.guc.guc());
    let (pname, prov) = match &s.provider {
        Some(p) => *providers
            .iter()
            .find(|(n, _)| *n == p.as_str())
            .ok_or_else(|| {
                error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "security label provider \"%s\" is not loaded",
                    p.as_str()
                )
            })?,
        None => match providers.as_slice() {
            [] => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "no security label providers have been loaded"
                ));
            }
            [p] => *p,
            _ => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "must specify provider when multiple security label providers have been loaded"
                ));
            }
        },
    };
    let cx = crate::analyze::Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: None,
        warnings: Default::default(),
        opened: Default::default(),
    };
    let c = ast::CommentStmt {
        objtype: s.objtype,
        object: s.object.clone(),
        comment: None,
    };
    let (class, obj, sub) = crate::comment::resolve_as(&cx, ctx, &c, true)?;
    // Labels only on columns of tables, views, matviews, composite types and
    // foreign tables (the relkinds pg_dump dumps labels for).
    if s.objtype == ast::ObjectType::Column
        && let Some(r) = ctx.catalog.rel(obj)
        && !matches!(r.relkind, b'r' | b'v' | b'm' | b'c' | b'f' | b'p')
    {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot set security label on relation \"%s\"",
            r.relname.as_str()
        )
        .detail(crate::tablecmds::relkind_detail(r.relkind), vec![]));
    }
    let spi = crate::spi::Spi::from_ctx(ctx);
    let io = spi.io(ctx.catalog);
    let ecx = crate::funccmds::ExtCx::statement(ctx, &io, 0);
    ext::host::host_result(prov.relabel(&ecx, class, obj, sub, s.label.as_deref()))?;
    let shared = matches!(
        s.objtype,
        ast::ObjectType::Database
            | ast::ObjectType::Tablespace
            | ast::ObjectType::Role
            | ast::ObjectType::Subscription
    );
    ctx.catalog.set_security_label(
        ctx.xact,
        shared,
        (class, obj, sub),
        pname,
        s.label.as_deref(),
    )?;
    Ok(())
}

/// `CreateAccessMethod`.
fn create_am(cx: &Cx, ctx: &QueryCtx, s: &ast::CreateAmStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to create access method \"%s\"",
            s.amname.as_str()
        )
        .hint("Must be superuser to create an access method.", vec![]));
    }
    if cat.am_by_name(&s.amname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "access method \"%s\" already exists",
            s.amname.as_str()
        ));
    }
    // lookup_am_handler_func
    if s.handler_name.is_empty() {
        return Err(error!(
            sqlstate::UNDEFINED_FUNCTION,
            "handler function is not specified"
        ));
    }
    let handler =
        crate::opcmds::lookup_func_name(cx, &s.handler_name, &[INTERNAL], false)?.unwrap();
    let (expected, tname) = match s.amtype {
        b'i' => (INDEX_AM_HANDLER, "index_am_handler"),
        _ => (TABLE_AM_HANDLER, "table_am_handler"),
    };
    if crate::opcmds::rettype(cat, handler) != expected {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "function %s must return type %s",
            cat.proc(handler).map_or("", |p| p.proname.as_str()),
            tname
        ));
    }
    Ok(cat.am_insert(ctx.xact, &s.amname, handler, s.amtype)?.1)
}

/// `CreateProceduralLanguage`.
fn create_language(cx: &Cx, ctx: &QueryCtx, s: &ast::CreatePLangStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be superuser to create custom procedural language"
        ));
    }
    let handler = crate::opcmds::lookup_func_name(cx, &s.plhandler, &[], false)?.unwrap();
    if crate::opcmds::rettype(cat, handler) != LANGUAGE_HANDLER {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "function %s must return type %s",
            crate::opcmds::name_list(&s.plhandler),
            "language_handler"
        ));
    }
    let inline = if s.plinline.is_empty() {
        0
    } else {
        crate::opcmds::lookup_func_name(cx, &s.plinline, &[INTERNAL], false)?.unwrap()
    };
    let validator = if s.plvalidator.is_empty() {
        0
    } else {
        crate::opcmds::lookup_func_name(cx, &s.plvalidator, &[OID], false)?.unwrap()
    };
    let existing = cat.language_by_name(&s.plname).map(|l| l.oid);
    if existing.is_some() && !s.replace {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "language \"%s\" already exists",
            s.plname.as_str()
        ));
    }
    Ok(cat
        .language_insert(
            ctx.xact,
            &s.plname,
            ctx.role,
            s.pltrusted,
            handler,
            inline,
            validator,
            existing,
        )?
        .1)
}

fn node_name(n: &Option<Node>) -> Result<&str> {
    match n {
        Some(Node::String(s)) => Ok(s),
        Some(Node::List(l)) => match l.first() {
            Some(Node::String(s)) => Ok(s),
            _ => Err(not_supported("this ALTER")),
        },
        _ => Err(not_supported("this ALTER")),
    }
}

fn lang_missing(name: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_OBJECT,
        "language \"%s\" does not exist", name
    )
}

/// ALTER LANGUAGE ... RENAME TO (`AlterObjectRename_internal`).
fn rename_language(cx: &Cx, ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    let name = node_name(&r.object)?;
    let Some(l) = cat.language_by_name(name) else {
        return Err(lang_missing(name));
    };
    if cat.language_by_name(&r.newname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "language \"%s\" already exists",
            r.newname.as_str()
        ));
    }
    if !crate::aclchk::owns(ctx, l.lanowner) {
        return Err(crate::aclchk::not_owner_error(ObjectType::Language, name));
    }
    cat.language_rename(ctx.xact, l.oid, &r.newname)
}

/// ALTER LANGUAGE ... OWNER TO (`AlterObjectOwner_internal`).
fn alter_language_owner(
    cx: &Cx,
    ctx: &QueryCtx,
    a: &ast::AlterOwnerStmt,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let new = crate::tablecmds::role_oid(cat, ctx, &a.newowner)?;
    let name = node_name(&a.object)?;
    let Some(l) = cat.language_by_name(name) else {
        return Err(lang_missing(name));
    };
    if l.lanowner == new {
        return Ok(None);
    }
    if !ctx.superuser {
        if !cat.has_privs_of_role(ctx.role, l.lanowner) {
            return Err(crate::aclchk::not_owner_error(ObjectType::Language, name));
        }
        if !cat.member_can_set_role(ctx.role, new) {
            let n = cat.authid(new).map_or(String::new(), |r| r.rolname.clone());
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "must be able to SET ROLE \"%s\"", n
            ));
        }
    }
    cat.language_set_owner(ctx.xact, l.oid, new).map(Some)
}

/// DROP LANGUAGE / DROP ACCESS METHOD (`RemoveObjects`).
fn drop_objects(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let is_lang = d.remove_type == ObjectType::Language;
    let mut roots = Vec::new();
    for obj in &d.objects {
        let name = match obj {
            Node::String(s) => s.as_str(),
            Node::List(l) => match l.first() {
                Some(Node::String(s)) => s.as_str(),
                _ => continue,
            },
            _ => continue,
        };
        let found = if is_lang {
            (cat.language_by_name(name)).map(|l| (PG_LANGUAGE, l.oid, l.lanowner))
        } else {
            // access methods have no owner: superuser only
            cat.am_by_name(name).map(|a| (PG_AM, a.oid, 0))
        };
        let Some((class, id, owner)) = found else {
            if d.missing_ok {
                notices.push(if is_lang {
                    report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "language \"%s\" does not exist, skipping",
                        name
                    )
                } else {
                    report!(
                        Notice,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "access method \"%s\" does not exist, skipping",
                        name
                    )
                });
                continue;
            }
            return Err(if is_lang {
                lang_missing(name)
            } else {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "access method \"%s\" does not exist", name
                )
            });
        };
        let allowed = if is_lang {
            crate::aclchk::owns(ctx, owner)
        } else {
            ctx.superuser
        };
        if !allowed {
            return Err(if is_lang {
                crate::aclchk::not_owner_error(ObjectType::Language, name)
            } else {
                error!(sqlstate::INSUFFICIENT_PRIVILEGE, "must be superuser")
            });
        }
        roots.push((class, id, 0));
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = d.behavior == DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}
