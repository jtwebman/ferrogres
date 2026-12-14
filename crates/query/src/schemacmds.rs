//! CREATE SCHEMA, ALTER SCHEMA ... RENAME / OWNER TO and DROP SCHEMA
//! (src/backend/commands/schemacmds.c `CreateSchemaCommand`,
//! `RenameSchema`, `AlterSchemaOwner_internal`; parse_utilcmd.c
//! `transformCreateSchemaStmtElements`; dependency.c for DROP).
//!
//! Not here: schema elements the engine can't run yet (CREATE
//! SEQUENCE/INDEX/TRIGGER give their own "not implemented" errors),
//! foreign-key clauses of embedded CREATE TABLEs, event triggers.

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::grantcmds::rolespec_oid;
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, ObjAddr};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, Stmt};
use std::sync::Arc;
use storage::Oid;

const PG_NAMESPACE: Oid = 2615;

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateSchema(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::Schema,
        Stmt::Rename(r) => r.rename_type == ObjectType::Schema,
        Stmt::AlterOwner(a) => a.object_type == ObjectType::Schema,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateSchema(_) => "CREATE SCHEMA",
        Stmt::Drop(_) => "DROP SCHEMA",
        _ => "ALTER SCHEMA",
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
        Stmt::CreateSchema(s) => create_schema(sql, &cx, ctx, s, &mut notices)?,
        Stmt::Drop(d) => drop_schemas(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename_schema(ctx, r)?),
        Stmt::AlterOwner(a) => alter_owner(ctx, a)?,
        _ => unreachable!(),
    };
    Ok(UtilityResult {
        tag: tag(stmt).into(),
        catalog,
        notices,
        rows: None,
    })
}

/// `object_aclcheck(DatabaseRelationId, MyDatabaseId, role, ACL_CREATE)`.
fn check_database_create(ctx: &QueryCtx) -> Result<()> {
    let cat = ctx.catalog;
    if ctx.superuser
        || cat.object_aclcheck(
            catalog::PG_DATABASE_RELID,
            cat.db.oid,
            ctx.role,
            catalog::ACL_CREATE,
        )
    {
        return Ok(());
    }
    let name = cat.database(cat.db.oid).map_or("", |d| d.datname.as_str());
    Err(crate::aclchk::aclcheck_error(ObjectType::Database, name))
}

fn check_can_set_role(ctx: &QueryCtx, role: Oid) -> Result<()> {
    if ctx.superuser || ctx.catalog.member_can_set_role(ctx.role, role) {
        return Ok(());
    }
    Err(error!(
        sqlstate::INSUFFICIENT_PRIVILEGE,
        "must be able to SET ROLE \"%s\"",
        ctx.catalog.authid(role).map_or("", |a| a.rolname.as_str())
    ))
}

fn check_reserved(ctx: &QueryCtx, name: &str) -> Result<()> {
    if name.starts_with("pg_") && !ctx.guc.guc().bool("allow_system_table_mods") {
        return Err(error!(
            sqlstate::RESERVED_NAME,
            "unacceptable schema name \"%s\"", name
        )
        .detail("The prefix \"pg_\" is reserved for system schemas.", vec![]));
    }
    Ok(())
}

/// `setSchemaNameRV`.
fn set_schema_name(cx: &Cx, rv: &mut ast::RangeVar, schema: &str) -> Result<()> {
    match &rv.schemaname {
        None => rv.schemaname = Some(schema.to_string()),
        Some(s) if s != schema => {
            return Err(cx.pos(
                error!(
                    sqlstate::INVALID_SCHEMA_DEFINITION,
                    "CREATE specifies a schema (%s) different from the one being created (%s)",
                    s.as_str(),
                    schema
                ),
                rv.location,
            ));
        }
        _ => {}
    }
    if rv.relpersistence == b't' {
        return Err(cx.pos(
            error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot create temporary relation in non-temporary schema"
            ),
            rv.location,
        ));
    }
    Ok(())
}

/// `transformCreateSchemaStmtElements`: fill in schema names and order the
/// elements (sequences, tables, views, indexes, triggers, grants).
fn schema_elements(cx: &Cx, elts: &[Stmt], schema: &str) -> Result<Vec<Stmt>> {
    let mut groups: [Vec<Stmt>; 7] = Default::default();
    for e in elts {
        let mut e = e.clone();
        let g = match &mut e {
            Stmt::CreateSeq(s) => {
                set_schema_name(cx, &mut s.sequence, schema)?;
                0
            }
            Stmt::Create(s) => {
                set_schema_name(cx, &mut s.relation, schema)?;
                // transformCreateSchemaCreateTable: foreign keys become
                // ALTER TABLE ADD CONSTRAINT after everything else
                let alter = |c: ast::Constraint| {
                    Stmt::AlterTable(Box::new(ast::AlterTableStmt {
                        relation: s.relation.clone(),
                        cmds: vec![ast::AlterTableCmd {
                            subtype: ast::AlterTableType::AddConstraint,
                            def: Some(ast::Node::Constraint(Box::new(c))),
                            ..Default::default()
                        }],
                        objtype: ast::ObjectType::Table,
                        missing_ok: false,
                    }))
                };
                let mut fks = Vec::new();
                let mut kept = Vec::new();
                for elt in std::mem::take(&mut s.table_elts) {
                    match elt {
                        ast::TableElt::Constraint(c) if c.contype == ast::ConstrType::Foreign => {
                            fks.push(alter(c));
                        }
                        ast::TableElt::ColumnDef(mut col) => {
                            let mut rest = Vec::new();
                            for mut c in crate::constraints::constraint_attrs(cx, &col.constraints)?
                            {
                                if c.contype == ast::ConstrType::Foreign {
                                    c.fk_attrs = vec![col.colname.clone()];
                                    fks.push(alter(c));
                                } else {
                                    rest.push(c);
                                }
                            }
                            col.constraints = rest;
                            kept.push(ast::TableElt::ColumnDef(col));
                        }
                        other => kept.push(other),
                    }
                }
                s.table_elts = kept;
                groups[6].extend(fks);
                1
            }
            Stmt::View(s) => {
                set_schema_name(cx, &mut s.view, schema)?;
                2
            }
            Stmt::Index(s) => {
                if let Some(r) = &mut s.relation {
                    set_schema_name(cx, r, schema)?;
                }
                3
            }
            Stmt::CreateTrig(s) => {
                set_schema_name(cx, &mut s.relation, schema)?;
                4
            }
            Stmt::Grant(_) => 5,
            _ => unreachable!("grammar only allows these schema elements"),
        };
        groups[g].push(e);
    }
    Ok(groups.into_iter().flatten().collect())
}

/// `CreateSchemaCommand`.
fn create_schema(
    sql: &str,
    cx: &Cx,
    ctx: &QueryCtx,
    s: &ast::CreateSchemaStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = ctx.catalog;
    let owner = match &s.authrole {
        Some(r) => rolespec_oid(ctx, r, false)?,
        None => ctx.role,
    };
    let name = match &s.schemaname {
        Some(n) => n.clone(),
        None => cat
            .authid(owner)
            .map_or(String::new(), |a| a.rolname.clone()),
    };
    check_database_create(ctx)?;
    check_can_set_role(ctx, owner)?;
    check_reserved(ctx, &name)?;
    if s.if_not_exists
        && let Some(n) = cat.namespace_by_name(&name)
    {
        crate::extension::check_membership_in_current_extension(cx, ctx, (2615, n.oid, 0))?;
        notices.push(report!(
            Notice,
            sqlstate::DUPLICATE_SCHEMA,
            "schema \"%s\" already exists, skipping",
            name.as_str()
        ));
        return Ok(None);
    }
    let (nsp, snap) = cat.create_schema(ctx.xact, &name, owner)?;
    let mut snap = Arc::new(snap);
    ctx.xact.command_counter_increment()?;
    let elts = schema_elements(cx, &s.schema_elts, &name)?;
    // The new schema goes first in the search path while the elements run,
    // and they are created as the new owner.
    // Procedural code an element calls reads the session's catalogs, which
    // must see the new schema (stock: plain catalog visibility).
    ctx.session.set_catalog(snap.clone());
    let mut sp = ctx.search_path.clone();
    sp.path.retain(|&p| p != nsp);
    sp.path.insert(0, nsp);
    sp.creation = Some(nsp);
    sp.temp_creation_pending = false;
    // matches schemacmds.c CreateSchemaCommand: search_path = new schema, old path,
    // at a new GUC nest level, restored afterwards (also on error).
    let level = {
        let mut g = ctx.guc.guc();
        let level = g.new_nest_level();
        let mut path = guc::quote_identifier(&name, false);
        let old = g.str("search_path").trim_start().to_string();
        if !old.is_empty() {
            path = format!("{path}, {old}");
        }
        let _ = g.set(
            "search_path",
            Some(&path),
            guc::Context::Userset,
            guc::Source::Session,
            guc::Action::Save,
        );
        level
    };
    let r = (|| -> Result<()> {
        for e in &elts {
            let sub = QueryCtx {
                xact: ctx.xact,
                snapshot: ctx.snapshot,
                xact_snapshot: ctx.xact_snapshot,
                read_only: ctx.read_only,
                role: owner,
                superuser: snap.is_superuser(owner),
                catalog: &snap,
                search_path: &sp,
                output: ctx.output,
                cancel: ctx.cancel,
                guc: ctx.guc,
                session: ctx.session,
                dt: ctx.dt,
            };
            if !crate::utility::handles_utility(e) {
                return Err(crate::analyze::not_supported("this CREATE SCHEMA element"));
            }
            let was = crate::evtrig::set_subcommand(ctx.session, true);
            let r = crate::utility::utility(sql, e, &sub);
            crate::evtrig::set_subcommand(ctx.session, was);
            let r = r?;
            notices.extend(r.notices);
            if let Some(c) = r.catalog {
                snap = Arc::new(c);
                ctx.session.set_catalog(snap.clone());
            }
            ctx.xact.command_counter_increment()?;
        }
        Ok(())
    })();
    ctx.guc.guc().end_nest_level(false, level);
    r?;
    // (the session already holds the result: Session::set_catalog)
    Ok(None)
}

/// `get_object_address(OBJECT_SCHEMA, ...)`: `Ok(None)` (with a NOTICE) if
/// `missing_ok`.
fn lookup_schema(
    cat: &CatalogSnapshot,
    name: &str,
    missing_ok: bool,
    notices: Option<&mut Vec<PgError>>,
) -> Result<Option<Oid>> {
    match cat.namespace_by_name(name) {
        Some(n) => Ok(Some(n.oid)),
        None if missing_ok => {
            if let Some(n) = notices {
                n.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "schema \"%s\" does not exist, skipping",
                    name
                ));
            }
            Ok(None)
        }
        None => Err(error!(
            sqlstate::UNDEFINED_SCHEMA,
            "schema \"%s\" does not exist", name
        )),
    }
}

fn node_name(n: &Option<Node>) -> &str {
    match n {
        Some(Node::String(s)) => s,
        _ => "",
    }
}

/// `RenameSchema`.
fn rename_schema(ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = ctx.catalog;
    let old = r.subname.as_deref().unwrap_or_default();
    let nsp = lookup_schema(cat, old, false, None)?.unwrap();
    if cat.namespace_by_name(&r.newname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_SCHEMA,
            "schema \"%s\" already exists",
            r.newname.as_str()
        ));
    }
    if !crate::aclchk::owns(ctx, cat.namespace(nsp).unwrap().nspowner) {
        return Err(crate::aclchk::not_owner_error(ObjectType::Schema, old));
    }
    check_database_create(ctx)?;
    check_reserved(ctx, &r.newname)?;
    cat.rename_schema(ctx.xact, nsp, &r.newname)
}

/// `AlterSchemaOwner`.
fn alter_owner(ctx: &QueryCtx, a: &ast::AlterOwnerStmt) -> Result<Option<CatalogSnapshot>> {
    let cat = ctx.catalog;
    let name = node_name(&a.object);
    let nsp = lookup_schema(cat, name, false, None)?.unwrap();
    let new_owner = rolespec_oid(ctx, &a.newowner, false)?;
    let row = cat.namespace(nsp).unwrap();
    if row.nspowner == new_owner {
        return Ok(None);
    }
    if !crate::aclchk::owns(ctx, row.nspowner) {
        return Err(crate::aclchk::not_owner_error(ObjectType::Schema, name));
    }
    check_can_set_role(ctx, new_owner)?;
    check_database_create(ctx)?;
    Ok(Some(cat.change_namespace_owner(ctx.xact, nsp, new_owner)?))
}

/// `RemoveObjects` for schemas.
fn drop_schemas(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = ctx.catalog;
    let mut roots: Vec<ObjAddr> = Vec::new();
    for o in &d.objects {
        let Node::String(name) = o else {
            return Err(crate::analyze::not_supported("this DROP target"));
        };
        let Some(nsp) = lookup_schema(cat, name, d.missing_ok, Some(notices))? else {
            continue;
        };
        if !crate::aclchk::owns(ctx, cat.namespace(nsp).unwrap().nspowner) {
            return Err(crate::aclchk::not_owner_error(ObjectType::Schema, name));
        }
        if catalog::object_is_pinned(PG_NAMESPACE, nsp) {
            return Err(error!(
                sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
                "cannot drop schema %s because it is required by the database system",
                name.as_str()
            ));
        }
        if !roots.contains(&(PG_NAMESPACE, nsp, 0)) {
            roots.push((PG_NAMESPACE, nsp, 0));
        }
    }
    if roots.is_empty() {
        return Ok(None);
    }
    crate::typecmds::perform_deletion(
        cx,
        ctx,
        &roots,
        d.behavior == DropBehavior::Cascade,
        notices,
    )
    .map(Some)
}
