//! Event triggers (src/backend/commands/event_trigger.c): CREATE / ALTER /
//! DROP EVENT TRIGGER, firing around utility commands
//! (`EventTriggerDDLCommandStart`, `EventTriggerSQLDrop`,
//! `EventTriggerDDLCommandEnd`, `EventTriggerTableRewrite`), and
//! `pg_event_trigger_ddl_commands`, `pg_event_trigger_dropped_objects` and
//! the table rewrite functions.
//!
//! Stock collects commands and dropped objects from inside each command
//! (`EventTriggerCollectSimpleCommand`, `EventTriggerSQLDropAddObject`).
//! Here the commands don't know about event triggers: [`process`] compares
//! the catalogs before and after (the objects that appeared are what a
//! CREATE made; the ones that went, walked through the old pg_depend rows,
//! are what a DROP took).
// ponytail: ALTER and the other non-CREATE commands report only the object
// the statement names, for tables, indexes, sequences, views and
// materialized views; REINDEX and GRANT entries are not collected.

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::evtrig_tags::TAGS;
use crate::objaddr::{Ident, ObjAddr, identify, object_namespace};
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, PG_EVENT_TRIGGER};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, DropBehavior, Node, ObjectType, Stmt};
use std::collections::HashSet;
use std::sync::Arc;
use storage::Oid;

/// One collected command (`CollectedCommand`, simple ones).
#[derive(Clone, Debug)]
pub(crate) struct Cmd {
    addr: ObjAddr,
    tag: String,
    ident: Ident,
    in_extension: bool,
}

/// One object a command dropped (`SQLDropObject`).
#[derive(Clone, Debug)]
pub(crate) struct Dropped {
    addr: ObjAddr,
    original: bool,
    normal: bool,
    temp: bool,
    ident: Ident,
}

/// `EventTriggerQueryState`.
#[derive(Default)]
pub(crate) struct Frame {
    tag: String,
    cmds: Vec<Cmd>,
    /// Commands stock runs after the rest of a CREATE SCHEMA's elements.
    deferred: Vec<Cmd>,
    dropped: Vec<Dropped>,
    in_sql_drop: bool,
    rewrite: Option<(Oid, i32)>,
}

/// The session's stack of states (`currentEventTriggerState`) and whether
/// the running statement is a sub-command (`PROCESS_UTILITY_SUBCOMMAND`).
#[derive(Default)]
pub(crate) struct State {
    frames: Vec<Frame>,
    subcommand: bool,
}

struct PopGuard<'a>(&'a crate::Session, bool);

impl Drop for PopGuard<'_> {
    fn drop(&mut self) {
        if self.1 {
            self.0.evt.borrow_mut().frames.pop();
        }
    }
}

/// CREATE SCHEMA runs its elements as sub-commands.
pub(crate) fn set_subcommand(s: &crate::Session, on: bool) -> bool {
    std::mem::replace(&mut s.evt.borrow_mut().subcommand, on)
}

// --- the command tags ------------------------------------------------------------

fn type_name(t: ObjectType) -> Option<&'static str> {
    use ObjectType as O;
    Some(match t {
        O::AccessMethod => "ACCESS METHOD",
        O::Aggregate => "AGGREGATE",
        O::Cast => "CAST",
        O::Collation => "COLLATION",
        O::Conversion => "CONVERSION",
        O::Database => "DATABASE",
        O::Domain => "DOMAIN",
        O::EventTrigger => "EVENT TRIGGER",
        O::Extension => "EXTENSION",
        O::Fdw => "FOREIGN DATA WRAPPER",
        O::ForeignServer => "SERVER",
        O::ForeignTable => "FOREIGN TABLE",
        O::Function => "FUNCTION",
        O::Index => "INDEX",
        O::Language => "LANGUAGE",
        O::Matview => "MATERIALIZED VIEW",
        O::Opclass => "OPERATOR CLASS",
        O::Operator => "OPERATOR",
        O::Opfamily => "OPERATOR FAMILY",
        O::Policy => "POLICY",
        O::Procedure => "PROCEDURE",
        O::Publication => "PUBLICATION",
        O::Role => "ROLE",
        O::Routine => "ROUTINE",
        O::Rule => "RULE",
        O::Schema => "SCHEMA",
        O::Sequence => "SEQUENCE",
        O::Subscription => "SUBSCRIPTION",
        O::StatisticExt => "STATISTICS",
        O::Table | O::Tabconstraint => "TABLE",
        O::Tablespace => "TABLESPACE",
        O::Transform => "TRANSFORM",
        O::Trigger => "TRIGGER",
        O::TsConfiguration => "TEXT SEARCH CONFIGURATION",
        O::TsDictionary => "TEXT SEARCH DICTIONARY",
        O::TsParser => "TEXT SEARCH PARSER",
        O::TsTemplate => "TEXT SEARCH TEMPLATE",
        O::Type => "TYPE",
        O::View => "VIEW",
        _ => return None,
    })
}

/// `EventTriggerSupportsObjectType`.
fn supports_type(t: ObjectType) -> bool {
    !matches!(
        t,
        ObjectType::Database
            | ObjectType::Tablespace
            | ObjectType::Role
            | ObjectType::ParameterAcl
            | ObjectType::EventTrigger
    )
}

/// `CreateCommandTag`, for the statements event triggers see.
pub(crate) fn create_command_tag(stmt: &Stmt) -> Option<String> {
    use ObjectType as O;
    let with = |verb: &str, t: ObjectType| type_name(t).map(|n| format!("{verb} {n}"));
    Some(match stmt {
        Stmt::Create(_) => "CREATE TABLE".into(),
        Stmt::CreateForeignTable(_) => "CREATE FOREIGN TABLE".into(),
        Stmt::CreateSchema(_) => "CREATE SCHEMA".into(),
        Stmt::CreateExtension(_) => "CREATE EXTENSION".into(),
        Stmt::AlterExtension(_) | Stmt::AlterExtensionContents(_) => "ALTER EXTENSION".into(),
        Stmt::CreateFdw(_) => "CREATE FOREIGN DATA WRAPPER".into(),
        Stmt::AlterFdw(_) => "ALTER FOREIGN DATA WRAPPER".into(),
        Stmt::CreateForeignServer(_) => "CREATE SERVER".into(),
        Stmt::AlterForeignServer(_) => "ALTER SERVER".into(),
        Stmt::CreateUserMapping(_) => "CREATE USER MAPPING".into(),
        Stmt::AlterUserMapping(_) => "ALTER USER MAPPING".into(),
        Stmt::DropUserMapping(_) => "DROP USER MAPPING".into(),
        Stmt::ImportForeignSchema(_) => "IMPORT FOREIGN SCHEMA".into(),
        Stmt::Drop(d) if supports_type(d.remove_type) => with("DROP", d.remove_type)?,
        Stmt::Comment(c) if supports_type(c.objtype) => "COMMENT".into(),
        Stmt::SecLabel(c) if supports_type(c.objtype) => "SECURITY LABEL".into(),
        Stmt::Rename(r) if supports_type(r.rename_type) => with(
            "ALTER",
            if r.rename_type == O::Column {
                r.relation_type
            } else {
                r.rename_type
            },
        )?,
        Stmt::AlterObjectDepends(a) if supports_type(a.object_type) => {
            with("ALTER", a.object_type)?
        }
        Stmt::AlterObjectSchema(a) if supports_type(a.object_type) => with("ALTER", a.object_type)?,
        Stmt::AlterOwner(a) if supports_type(a.object_type) => with("ALTER", a.object_type)?,
        Stmt::AlterTableMoveAll(a) if supports_type(a.objtype) => with("ALTER", a.objtype)?,
        Stmt::AlterTable(a) if supports_type(a.objtype) => with("ALTER", a.objtype)?,
        Stmt::AlterDomain(_) => "ALTER DOMAIN".into(),
        Stmt::AlterFunction(a) => with("ALTER", a.objtype)?,
        Stmt::Grant(g) if supports_type(g.objtype) => {
            if g.is_grant { "GRANT" } else { "REVOKE" }.into()
        }
        Stmt::AlterDefaultPrivileges(_) => "ALTER DEFAULT PRIVILEGES".into(),
        Stmt::Define(d) => with("CREATE", d.kind)?,
        Stmt::CompositeType(_) | Stmt::CreateEnum(_) | Stmt::CreateRange(_) => "CREATE TYPE".into(),
        Stmt::AlterEnum(_) | Stmt::AlterType(_) => "ALTER TYPE".into(),
        Stmt::View(_) => "CREATE VIEW".into(),
        Stmt::CreateFunction(f) => if f.is_procedure {
            "CREATE PROCEDURE"
        } else {
            "CREATE FUNCTION"
        }
        .into(),
        Stmt::CreateDomain(_) => "CREATE DOMAIN".into(),
        Stmt::Index(_) => "CREATE INDEX".into(),
        Stmt::Rule(_) => "CREATE RULE".into(),
        Stmt::CreateSeq(_) => "CREATE SEQUENCE".into(),
        Stmt::AlterSeq(_) => "ALTER SEQUENCE".into(),
        Stmt::CreateTableAs(c) => match c.objtype {
            O::Matview => "CREATE MATERIALIZED VIEW".into(),
            _ if c.is_select_into => "SELECT INTO".into(),
            _ => "CREATE TABLE AS".into(),
        },
        Stmt::RefreshMatView(_) => "REFRESH MATERIALIZED VIEW".into(),
        Stmt::CreateTrig(_) => "CREATE TRIGGER".into(),
        Stmt::CreatePLang(_) => "CREATE LANGUAGE".into(),
        Stmt::DropOwned(_) => "DROP OWNED".into(),
        Stmt::ReassignOwned(_) => "REASSIGN OWNED".into(),
        Stmt::Reindex(_) => "REINDEX".into(),
        Stmt::CreateConversion(_) => "CREATE CONVERSION".into(),
        Stmt::CreateCast(_) => "CREATE CAST".into(),
        Stmt::CreateOpClass(_) => "CREATE OPERATOR CLASS".into(),
        Stmt::CreateOpFamily(_) => "CREATE OPERATOR FAMILY".into(),
        Stmt::AlterOpFamily(_) => "ALTER OPERATOR FAMILY".into(),
        Stmt::AlterOperator(_) => "ALTER OPERATOR".into(),
        Stmt::AlterTSDictionary(_) => "ALTER TEXT SEARCH DICTIONARY".into(),
        Stmt::AlterTSConfiguration(_) => "ALTER TEXT SEARCH CONFIGURATION".into(),
        Stmt::CreatePolicy(_) => "CREATE POLICY".into(),
        Stmt::AlterPolicy(_) => "ALTER POLICY".into(),
        Stmt::CreateAm(_) => "CREATE ACCESS METHOD".into(),
        Stmt::CreatePublication(_) => "CREATE PUBLICATION".into(),
        Stmt::AlterPublication(_) => "ALTER PUBLICATION".into(),
        Stmt::AlterCollation(_) => "ALTER COLLATION".into(),
        Stmt::CreateStats(_) => "CREATE STATISTICS".into(),
        Stmt::AlterStats(_) => "ALTER STATISTICS".into(),
        Stmt::CreateTransform(_) => "CREATE TRANSFORM".into(),
        _ => return None,
    })
}

/// `GetCommandTagEnum` (case-insensitive): `(event_trigger_ok,
/// table_rewrite_ok)`.
fn tag_flags(tag: &str) -> Option<(bool, bool)> {
    TAGS.iter()
        .find(|t| t.0.eq_ignore_ascii_case(tag))
        .map(|t| (t.1, t.2))
}

/// The tag to fire event triggers for `stmt` under, if it has event
/// trigger support.
fn event_tag(stmt: &Stmt) -> Option<String> {
    let tag = create_command_tag(stmt)?;
    tag_flags(&tag)?.0.then_some(tag)
}

// --- CREATE / ALTER / DROP EVENT TRIGGER ---------------------------------------

pub fn handles(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateEventTrig(_) | Stmt::AlterEventTrig(_) => true,
        Stmt::Drop(d) => d.remove_type == ObjectType::EventTrigger,
        Stmt::Rename(r) => r.rename_type == ObjectType::EventTrigger,
        Stmt::AlterOwner(a) => a.object_type == ObjectType::EventTrigger,
        _ => false,
    }
}

fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::CreateEventTrig(_) => "CREATE EVENT TRIGGER",
        Stmt::Drop(_) => "DROP EVENT TRIGGER",
        _ => "ALTER EVENT TRIGGER",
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
        Stmt::CreateEventTrig(s) => Some(create(&cx, ctx, s)?),
        Stmt::AlterEventTrig(s) => Some(alter(ctx, s)?),
        Stmt::Drop(d) => drop_triggers(&cx, ctx, d, &mut notices)?,
        Stmt::Rename(r) => Some(rename(ctx, r)?),
        Stmt::AlterOwner(a) => alter_owner(ctx, a)?,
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

fn strings(d: &ast::DefElem) -> Vec<String> {
    match &d.arg {
        Some(Node::List(l)) => l
            .iter()
            .filter_map(|n| match n {
                Node::String(s) => Some(s.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// `CreateEventTrigger`.
fn create(cx: &Cx, ctx: &QueryCtx, s: &ast::CreateEventTrigStmt) -> Result<CatalogSnapshot> {
    let cat = cx.cat;
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to create event trigger \"%s\"",
            s.trigname.as_str()
        )
        .hint("Must be superuser to create an event trigger.", vec![]));
    }
    let event = s.eventname.as_str();
    if !matches!(
        event,
        "ddl_command_start" | "ddl_command_end" | "sql_drop" | "login" | "table_rewrite"
    ) {
        return Err(error!(
            sqlstate::SYNTAX_ERROR,
            "unrecognized event name \"%s\"", event
        ));
    }
    let mut tags: Option<Vec<String>> = None;
    for d in &s.whenclause {
        if d.defname == "tag" {
            if tags.is_some() {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "filter variable \"%s\" specified more than once",
                    d.defname.as_str()
                ));
            }
            tags = Some(strings(d));
        } else {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "unrecognized filter variable \"%s\"",
                d.defname.as_str()
            ));
        }
    }
    if let Some(t) = &tags {
        match event {
            "ddl_command_start" | "ddl_command_end" | "sql_drop" => {
                for tg in t {
                    let Some((ok, _)) = tag_flags(tg) else {
                        return Err(error!(
                            sqlstate::SYNTAX_ERROR,
                            "filter value \"%s\" not recognized for filter variable \"%s\"",
                            tg.as_str(),
                            "tag"
                        ));
                    };
                    if !ok {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "event triggers are not supported for %s",
                            tg.as_str()
                        ));
                    }
                }
            }
            "table_rewrite" => {
                for tg in t {
                    if !tag_flags(tg).is_some_and(|f| f.1) {
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "event triggers are not supported for %s",
                            tg.as_str()
                        ));
                    }
                }
            }
            _ => {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "tag filtering is not supported for login event triggers"
                ));
            }
        }
    }
    if cat.event_trigger_by_name(&s.trigname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "event trigger \"%s\" already exists",
            s.trigname.as_str()
        ));
    }
    let func = crate::opcmds::lookup_func_name(cx, &s.funcname, &[], false)?.unwrap();
    if crate::opcmds::rettype(cat, func) != EVENT_TRIGGER {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "function %s must return type %s",
            crate::opcmds::name_list(&s.funcname),
            "event_trigger"
        ));
    }
    let tags = tags.unwrap_or_default();
    let (_, snap) = cat.evt_insert(ctx.xact, &s.trigname, event, ctx.role, func, &tags)?;
    if event == "login" {
        cat.set_database_has_login_evt(ctx.xact, cat.db.oid, true)?;
    }
    Ok(snap)
}

const EVENT_TRIGGER: Oid = 3838;

fn missing(name: &str) -> PgError {
    error!(
        sqlstate::UNDEFINED_OBJECT,
        "event trigger \"%s\" does not exist", name
    )
}

/// `AlterEventTrigger`.
fn alter(ctx: &QueryCtx, s: &ast::AlterEventTrigStmt) -> Result<CatalogSnapshot> {
    let cat = ctx.catalog;
    let Some(e) = cat.event_trigger_by_name(&s.trigname) else {
        return Err(missing(&s.trigname));
    };
    if !crate::aclchk::owns(ctx, e.evtowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::EventTrigger,
            &s.trigname,
        ));
    }
    let snap = cat.evt_set_enabled(ctx.xact, e.oid, s.tgenabled)?;
    if e.evtevent == "login" && s.tgenabled != b'D' {
        cat.set_database_has_login_evt(ctx.xact, cat.db.oid, true)?;
    }
    Ok(snap)
}

/// `EventTriggerOnLogin`: run the login event triggers of the session's
/// database, in the transaction the caller started. The catalogs after, if
/// a trigger changed them.
pub fn on_login(ctx: &QueryCtx) -> Result<Option<CatalogSnapshot>> {
    let cat = ctx.catalog;
    if !enabled(ctx) {
        return Ok(None);
    }
    let funcs = matching(ctx, cat, "login", "login");
    if !funcs.is_empty() {
        return invoke(ctx, cat, &funcs, "login", "login");
    }
    // no login trigger left (not even a disabled one): unset the flag (not
    // on a hot standby: replay clears it once the primary does)
    if !exists(cat, "login")
        && !ctx.xact.cluster().in_recovery()
        && cat.database(cat.db.oid).is_some_and(|d| d.dathasloginevt)
    {
        cat.set_database_has_login_evt(ctx.xact, cat.db.oid, false)?;
    }
    Ok(None)
}

fn node_name(n: &Option<Node>) -> &str {
    match n {
        Some(Node::String(s)) => s,
        _ => "",
    }
}

/// `RenameEventTrigger` (alter.c `AlterObjectRename_internal`).
fn rename(ctx: &QueryCtx, r: &ast::RenameStmt) -> Result<CatalogSnapshot> {
    let cat = ctx.catalog;
    let name = node_name(&r.object);
    let Some(e) = cat.event_trigger_by_name(name) else {
        return Err(missing(name));
    };
    if !crate::aclchk::owns(ctx, e.evtowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::EventTrigger,
            name,
        ));
    }
    if cat.event_trigger_by_name(&r.newname).is_some() {
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "event trigger \"%s\" already exists",
            r.newname.as_str()
        ));
    }
    cat.evt_rename(ctx.xact, e.oid, &r.newname)
}

/// `AlterEventTriggerOwner`.
fn alter_owner(ctx: &QueryCtx, a: &ast::AlterOwnerStmt) -> Result<Option<CatalogSnapshot>> {
    let cat = ctx.catalog;
    let name = node_name(&a.object);
    let new_owner = crate::tablecmds::role_oid(cat, ctx, &a.newowner)?;
    let Some(e) = cat.event_trigger_by_name(name) else {
        return Err(missing(name));
    };
    if e.evtowner == new_owner {
        return Ok(None);
    }
    if !crate::aclchk::owns(ctx, e.evtowner) {
        return Err(crate::aclchk::not_owner_error(
            ObjectType::EventTrigger,
            name,
        ));
    }
    if !cat.is_superuser(new_owner) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to change owner of event trigger \"%s\"", name
        )
        .hint("The owner of an event trigger must be a superuser.", vec![]));
    }
    cat.evt_set_owner(ctx.xact, e.oid, new_owner).map(Some)
}

/// DROP EVENT TRIGGER (`RemoveObjects`).
fn drop_triggers(
    cx: &Cx,
    ctx: &QueryCtx,
    d: &ast::DropStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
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
        let Some(e) = cat.event_trigger_by_name(name) else {
            if d.missing_ok {
                notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "event trigger \"%s\" does not exist, skipping",
                    name
                ));
                continue;
            }
            return Err(missing(name));
        };
        if !crate::aclchk::owns(ctx, e.evtowner) {
            return Err(crate::aclchk::not_owner_error(
                ObjectType::EventTrigger,
                name,
            ));
        }
        roots.push((PG_EVENT_TRIGGER, e.oid, 0));
    }
    if roots.is_empty() {
        return Ok(None);
    }
    let cascade = d.behavior == DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}

// --- firing -----------------------------------------------------------------------

/// `event_triggers` (a superuser-only GUC).
fn enabled(ctx: &QueryCtx) -> bool {
    ctx.guc.guc().get("event_triggers").as_deref() != Some("off")
}

/// The functions to run for `event` and `tag` (`EventTriggerCommonSetup`,
/// `filter_event_trigger`), in name order.
fn matching(ctx: &QueryCtx, cat: &CatalogSnapshot, event: &str, tag: &str) -> Vec<Oid> {
    let replica = ctx.guc.guc().get("session_replication_role").as_deref() == Some("replica");
    let mut v: Vec<&catalog::PgEventTrigger> = (cat.rows.event_trigger.iter())
        .filter(|e| e.evtevent == event && e.evtenabled != b'D')
        .filter(|e| {
            if replica {
                e.evtenabled != b'O'
            } else {
                e.evtenabled != b'R'
            }
        })
        .filter(|e| match &e.evttags {
            Some(t) if !t.is_empty() => t.iter().any(|x| x.eq_ignore_ascii_case(tag)),
            _ => true,
        })
        .collect();
    v.sort_by(|a, b| a.evtname.as_bytes().cmp(b.evtname.as_bytes()));
    v.into_iter().map(|e| e.evtfoid).collect()
}

/// `trackDroppedObjectsNeeded` for one event.
fn exists(cat: &CatalogSnapshot, event: &str) -> bool {
    cat.rows.event_trigger.iter().any(|e| e.evtevent == event)
}

fn with_catalog<'a>(ctx: &QueryCtx<'a>, cat: &'a CatalogSnapshot) -> QueryCtx<'a> {
    QueryCtx {
        xact: ctx.xact,
        snapshot: ctx.snapshot,
        xact_snapshot: ctx.xact_snapshot,
        read_only: ctx.read_only,
        role: ctx.role,
        superuser: ctx.superuser,
        catalog: cat,
        search_path: ctx.search_path,
        output: ctx.output,
        cancel: ctx.cancel,
        guc: ctx.guc,
        session: ctx.session,
        dt: ctx.dt,
    }
}

/// `EventTriggerInvoke`: run `funcs` for `event` (with the session's
/// catalogs at `cat`). The catalogs after, if a trigger changed them.
fn invoke(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    funcs: &[Oid],
    event: &str,
    tag: &str,
) -> Result<Option<CatalogSnapshot>> {
    let s = ctx.session;
    let mine = {
        let cur = s.catalog.borrow();
        match &*cur {
            Some(a) if std::ptr::eq(Arc::as_ptr(a), cat) => a.clone(),
            _ => Arc::new(cat.clone_snapshot()),
        }
    };
    let saved = (
        s.catalog.borrow_mut().replace(mine.clone()),
        s.catalog_changed.replace(false),
    );
    let was_sub = set_subcommand(s, false);
    let run = || -> Result<()> {
        for (i, &f) in funcs.iter().enumerate() {
            if i > 0 {
                ctx.xact.command_counter_increment()?;
            }
            let p = cat.proc(f).ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for function %u", f
                )
            })?;
            crate::modules::load_for_lang(cat, ctx.guc, p.prolang);
            let Some(pl) = crate::spi::language_handler(cat, Some(s), p.prolang) else {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "event trigger functions in language %s are not supported yet",
                    cat.language(p.prolang).map_or("?", |l| l.lanname.as_str())
                ));
            };
            pl.event_trigger(ctx, f, event, tag)?;
        }
        Ok(())
    };
    let r = run();
    set_subcommand(s, was_sub);
    let changed = s.catalog_changed.replace(saved.1);
    let after = s.catalog.borrow().clone();
    // keep what the trigger left, even if it failed (the transaction ends)
    if r.is_err() || !changed {
        *s.catalog.borrow_mut() = saved.0;
    }
    r?;
    Ok(if changed {
        after.map(|a| a.clone_snapshot())
    } else {
        None
    })
}

/// Whether event triggers apply to `stmt` at all.
pub(crate) fn applies(stmt: &Stmt, ctx: &QueryCtx) -> bool {
    !ctx.catalog.rows.event_trigger.is_empty() && enabled(ctx) && event_tag(stmt).is_some()
}

/// `ProcessUtilitySlow`'s event trigger steps around running `stmt`.
pub(crate) fn process(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let s = ctx.session;
    let tag = event_tag(stmt).unwrap();
    let sub = s.evt.borrow().subcommand;
    let pre = ctx.catalog;
    let track =
        exists(pre, "sql_drop") || exists(pre, "table_rewrite") || exists(pre, "ddl_command_end");
    if !sub && track {
        s.evt.borrow_mut().frames.push(Frame {
            tag: tag.clone(),
            ..Default::default()
        });
    }
    let _guard = PopGuard(s, !sub && track);
    let mut start_cat: Option<CatalogSnapshot> = None;
    if !sub {
        let funcs = matching(ctx, pre, "ddl_command_start", &tag);
        if !funcs.is_empty() {
            start_cat = invoke(ctx, pre, &funcs, "ddl_command_start", &tag)?;
            ctx.xact.command_counter_increment()?;
        }
    }
    let pre: &CatalogSnapshot = start_cat.as_ref().unwrap_or(pre);
    let ctx1 = with_catalog(ctx, pre);
    let ctx1 = &ctx1;
    let have_frame = !s.evt.borrow().frames.is_empty() && track;
    let want_drops = have_frame && exists(pre, "sql_drop");
    let want_cmds = have_frame && exists(pre, "ddl_command_end");
    let pre_deps = if want_drops {
        Some(pre.all_deps(ctx.xact)?)
    } else {
        None
    };
    let pre_set = (want_drops || want_cmds).then(|| all_objects(pre));
    let start_len = s.evt.borrow().frames.last().map_or(0, |f| f.cmds.len());
    let sess_before = s.catalog.borrow().clone();
    let mut r = crate::utility::utility_inner(sql, stmt, ctx1)?;
    // A command that put its catalogs on the session (CREATE SCHEMA, so its
    // elements' procedural code sees the schema) returns none.
    let sess_after = s.catalog.borrow().clone();
    let sess_cat = sess_after.filter(|a| {
        r.catalog.is_none()
            && !sess_before
                .as_ref()
                .is_some_and(|b| std::sync::Arc::ptr_eq(a, b))
    });
    // the command's notices come before the triggers' (and survive their errors)
    if have_frame && !sub {
        s.notices.borrow_mut().append(&mut r.notices);
    }
    // what the command did
    if have_frame {
        let post: &CatalogSnapshot = r.catalog.as_ref().or(sess_cat.as_deref()).unwrap_or(pre);
        let post_set = pre_set.as_ref().map(|_| all_objects(post));
        let temp = s.temp.get().map(|t| t.nsp);
        if let (Some(a), Some(b)) = (&pre_set, &post_set) {
            if want_drops {
                let d = dropped(pre, post, temp, a, b, pre_deps.as_deref().unwrap_or(&[]));
                if let Some(f) = s.evt.borrow_mut().frames.last_mut() {
                    f.dropped.extend(d);
                }
            }
            if want_cmds {
                let in_ext = s.creating_extension.get() != 0;
                let mut c = collected(ctx, stmt, &tag, pre, post, temp, a, b, in_ext);
                let mut e = s.evt.borrow_mut();
                if let Some(f) = e.frames.last_mut() {
                    if matches!(stmt, Stmt::CreateSchema(_)) {
                        // the schema goes before its elements, the ALTERs
                        // for their foreign keys after them
                        for (i, x) in c.into_iter().enumerate() {
                            f.cmds.insert(start_len + i, x);
                        }
                        let d = std::mem::take(&mut f.deferred);
                        f.cmds.extend(d);
                    } else {
                        // a table's foreign keys are added by an ALTER TABLE after it
                        if has_foreign_key(stmt)
                            && let Some(t) = c.iter().find(|x| x.tag == "CREATE TABLE").cloned()
                        {
                            let alter = Cmd {
                                tag: "ALTER TABLE".into(),
                                ..t
                            };
                            if sub {
                                f.deferred.push(alter);
                            } else {
                                c.push(alter);
                            }
                        }
                        f.cmds.extend(c);
                    }
                }
            }
        }
    }
    if !sub && have_frame {
        // sql_drop, then ddl_command_end, with the catalogs as they are now
        let mut cur: Option<CatalogSnapshot> = r.catalog.take();
        let has_drops = s
            .evt
            .borrow()
            .frames
            .last()
            .is_some_and(|f| !f.dropped.is_empty());
        if has_drops {
            let base: &CatalogSnapshot = cur.as_ref().unwrap_or(pre);
            let funcs = matching(ctx, base, "sql_drop", &tag);
            if !funcs.is_empty() {
                ctx.xact.command_counter_increment()?;
                set_in_sql_drop(s, true);
                let out = invoke(ctx, base, &funcs, "sql_drop", &tag);
                set_in_sql_drop(s, false);
                if let Some(c) = out? {
                    cur = Some(c);
                }
            }
        }
        let base: &CatalogSnapshot = cur.as_ref().unwrap_or(pre);
        let funcs = matching(ctx, base, "ddl_command_end", &tag);
        if !funcs.is_empty() {
            ctx.xact.command_counter_increment()?;
            if let Some(c) = invoke(ctx, base, &funcs, "ddl_command_end", &tag)? {
                cur = Some(c);
            }
        }
        r.catalog = cur;
    }
    if r.catalog.is_none() && start_cat.is_some() {
        r.catalog = start_cat;
    }
    Ok(r)
}

fn set_in_sql_drop(s: &crate::Session, on: bool) {
    if let Some(f) = s.evt.borrow_mut().frames.last_mut() {
        f.in_sql_drop = on;
    }
}

/// `EventTriggerTableRewrite`: fire the table_rewrite triggers for the
/// ALTER TABLE running, if any.
pub(crate) fn table_rewrite(ctx: &QueryCtx, relid: Oid, reason: i32) -> Result<()> {
    let s = ctx.session;
    let Some(tag) = s.evt.borrow().frames.last().map(|f| f.tag.clone()) else {
        return Ok(());
    };
    if !enabled(ctx) {
        return Ok(());
    }
    let cat = ctx.catalog;
    let funcs = matching(ctx, cat, "table_rewrite", &tag);
    if funcs.is_empty() {
        return Ok(());
    }
    if let Some(f) = s.evt.borrow_mut().frames.last_mut() {
        f.rewrite = Some((relid, reason));
    }
    let r = invoke(ctx, cat, &funcs, "table_rewrite", &tag);
    if let Some(f) = s.evt.borrow_mut().frames.last_mut() {
        f.rewrite = None;
    }
    r?;
    ctx.xact.command_counter_increment()?;
    Ok(())
}

// --- finding what a command did -------------------------------------------------

/// The objects of the classes event triggers report, with the columns of
/// tables.
fn all_objects(cat: &CatalogSnapshot) -> HashSet<ObjAddr> {
    use catalog::*;
    let r = &cat.rows;
    let mut s = HashSet::new();
    s.extend(r.class.iter().map(|c| (PG_CLASS_RELID, c.oid, 0)));
    s.extend(
        (r.attribute.iter())
            .filter(|a| a.attnum > 0 && !a.attisdropped)
            .map(|a| (PG_CLASS_RELID, a.attrelid, a.attnum as i32)),
    );
    s.extend(r.typ.iter().map(|t| (PG_TYPE_RELID, t.oid, 0)));
    s.extend(r.proc.iter().map(|t| (PG_PROC_RELID, t.oid, 0)));
    s.extend(r.constraint.iter().map(|t| (PG_CONSTRAINT, t.oid, 0)));
    s.extend(r.attrdef.iter().map(|t| (PG_ATTRDEF, t.oid, 0)));
    s.extend(r.trigger.iter().map(|t| (PG_TRIGGER, t.oid, 0)));
    s.extend(r.policy.iter().map(|t| (PG_POLICY, t.oid, 0)));
    s.extend((r.statistic_ext.iter()).map(|t| (catalog::PG_STATISTIC_EXT, t.oid, 0)));
    s.extend(r.rewrite.iter().map(|t| (2618, t.oid, 0)));
    s.extend(r.namespace.iter().map(|t| (PG_NAMESPACE_RELID, t.oid, 0)));
    s.extend(r.cast.iter().map(|t| (PG_CAST, t.oid, 0)));
    s.extend(
        r.transform
            .iter()
            .map(|t| (catalog::PG_TRANSFORM, t.oid, 0)),
    );
    s.extend(r.opclass.iter().map(|t| (PG_OPCLASS, t.oid, 0)));
    s.extend(r.opfamily.iter().map(|t| (PG_OPFAMILY, t.oid, 0)));
    s.extend(r.operator.iter().map(|t| (PG_OPERATOR, t.oid, 0)));
    s.extend(r.collation.iter().map(|t| (PG_COLLATION, t.oid, 0)));
    s.extend(
        r.conversion
            .iter()
            .map(|t| (catalog::PG_CONVERSION, t.oid, 0)),
    );
    s.extend(r.extension.iter().map(|t| (PG_EXTENSION, t.oid, 0)));
    s.extend(r.fdw.iter().map(|t| (PG_FOREIGN_DATA_WRAPPER, t.oid, 0)));
    s.extend(
        r.foreign_server
            .iter()
            .map(|t| (PG_FOREIGN_SERVER, t.oid, 0)),
    );
    s.extend(r.user_mapping.iter().map(|t| (PG_USER_MAPPING, t.oid, 0)));
    s.extend(r.ts_parser.iter().map(|t| (PG_TS_PARSER, t.oid, 0)));
    s.extend(r.ts_dict.iter().map(|t| (PG_TS_DICT, t.oid, 0)));
    s.extend(r.ts_template.iter().map(|t| (PG_TS_TEMPLATE, t.oid, 0)));
    s.extend(r.ts_config.iter().map(|t| (PG_TS_CONFIG, t.oid, 0)));
    s.extend(r.language.iter().map(|t| (PG_LANGUAGE_RELID, t.oid, 0)));
    s
}

const PG_CONSTRAINT: Oid = 2606;
const PG_ATTRDEF: Oid = 2604;
const PG_CAST: Oid = 2605;

/// The objects of `pre` missing from `post`, in the order stock lists them
/// (`EventTriggerSQLDropAddObject`): the roots (those that need no other
/// dropped object) with what the old pg_depend rows say goes along.
fn dropped(
    pre: &CatalogSnapshot,
    post: &CatalogSnapshot,
    temp: Option<Oid>,
    a: &HashSet<ObjAddr>,
    b: &HashSet<ObjAddr>,
    deps: &[(ObjAddr, ObjAddr, u8)],
) -> Vec<Dropped> {
    let mut gone: Vec<ObjAddr> = a.difference(b).copied().collect();
    if gone.is_empty() {
        return Vec::new();
    }
    // the columns of dropped tables go with them
    let rels: HashSet<Oid> = gone
        .iter()
        .filter(|g| g.0 == 1259 && g.2 == 0)
        .map(|g| g.1)
        .collect();
    gone.retain(|g| !(g.0 == 1259 && g.2 != 0 && rels.contains(&g.1)));
    // a relation is in its schema (normal), as pg_depend should say
    let mut deps = deps.to_vec();
    let have: HashSet<Oid> = (deps.iter())
        .filter(|d| d.0.0 == 1259 && d.0.2 == 0 && d.1.0 == 2615)
        .map(|d| d.0.1)
        .collect();
    for c in &pre.rows.class {
        if !have.contains(&c.oid)
            && matches!(c.relkind, b'r' | b'p' | b'v' | b'm' | b'S' | b'f' | b'c')
        {
            deps.push(((1259, c.oid, 0), (2615, c.relnamespace, 0), b'n'));
        }
    }
    let deps = &deps[..];
    let relnames: HashSet<(Oid, String)> = gone
        .iter()
        .filter(|g| g.0 == 1259 && g.2 == 0)
        .filter_map(|g| pre.rel(g.1).map(|r| (r.relnamespace, r.relname.clone())))
        .collect();
    // a constraint ALTER COLUMN TYPE made anew is still there
    gone.retain(|g| {
        g.0 != PG_CONSTRAINT
            || !pre.constraint(g.1).is_some_and(|c| {
                post.rows
                    .constraint
                    .iter()
                    .any(|n| n.conrelid == c.conrelid && n.conname == c.conname && c.conrelid != 0)
            })
    });
    gone.sort_unstable();
    let goneset: HashSet<ObjAddr> = gone.iter().copied().collect();
    let is_gone = |o: ObjAddr| goneset.contains(&o) || (o.2 == 0 && goneset.contains(&o));
    let mut roots: Vec<ObjAddr> = gone
        .iter()
        .copied()
        .filter(|&g| {
            !deps.iter().any(|d| {
                d.0 == g
                    && d.1 != g
                    && (is_gone(d.1) || (d.1.2 != 0 && goneset.contains(&(d.1.0, d.1.1, 0))))
            })
        })
        .collect();
    // a whole table's column entry never roots, nor do a table's row type
    // and its array (whatever pg_depend says)
    roots.retain(|r| {
        !(r.0 == 1259 && r.2 != 0 && rels.contains(&r.1))
            && !(r.0 == 1247
                && pre.typ(r.1).is_some_and(|t| {
                    (t.typrelid != 0 && rels.contains(&t.typrelid))
                        || relnames.contains(&(t.typnamespace, t.typname.clone()))
                        || (t.typelem != 0
                            && t.typcategory == b'A'
                            && goneset.contains(&(1247, t.typelem, 0)))
                }))
    });
    let (plan, _) = CatalogSnapshot::find_dependent_objects_in(deps, &roots, true);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let inplan: HashSet<ObjAddr> = plan.objects.iter().map(|p| p.0).collect();
    for (addr, _from, kind) in &plan.objects {
        if !goneset.contains(addr) || !seen.insert(*addr) {
            continue;
        }
        // DEPFLAG_NORMAL is ORed over every way the object was reached
        let normal = *kind == b'I'
            || deps.iter().any(|d| {
                d.0 == *addr
                    && d.2 == b'n'
                    && (inplan.contains(&d.1)
                        || (d.1.2 != 0 && inplan.contains(&(d.1.0, d.1.1, 0))))
            });
        if let Some(d) = describe_dropped(pre, temp, *addr, roots.contains(addr), normal) {
            out.push(d);
        }
    }
    for addr in gone {
        if seen.insert(addr)
            && let Some(d) = describe_dropped(pre, temp, addr, false, false)
        {
            out.push(d);
        }
    }
    out
}

/// `EventTriggerSQLDropAddObject`'s description of one object (`None`: a
/// temporary object of another session, or one we can't identify).
fn describe_dropped(
    pre: &CatalogSnapshot,
    temp: Option<Oid>,
    addr: ObjAddr,
    original: bool,
    normal: bool,
) -> Option<Dropped> {
    let mut ident = identify(pre, temp, addr)?;
    // a default, trigger or policy is in its table's schema
    let nsp_of = object_namespace(pre, addr);
    if matches!(
        addr.0,
        PG_ATTRDEF | catalog::PG_TRIGGER | catalog::PG_POLICY
    ) {
        ident.schema = nsp_of
            .and_then(|n| pre.namespace(n))
            .map(|n| n.nspname.clone());
        ident.name = None;
    }
    // a column has no name of its own
    if addr.2 != 0 {
        ident.name = None;
    }
    let mut istemp = false;
    if addr.0 == catalog::PG_NAMESPACE_RELID {
        istemp = temp == Some(addr.1);
        if !istemp
            && pre
                .namespace(addr.1)
                .is_some_and(|n| n.nspname.starts_with("pg_temp_"))
        {
            return None;
        }
    } else if let Some(n) = nsp_of {
        if temp == Some(n) {
            istemp = true;
            ident.schema = Some("pg_temp".into());
        } else if pre
            .namespace(n)
            .is_some_and(|x| x.nspname.starts_with("pg_temp_"))
        {
            return None;
        }
    }
    Some(Dropped {
        addr,
        original,
        normal,
        temp: istemp,
        ident,
    })
}

/// `CREATE <thing>`'s tag for an object.
fn own_tag(cat: &CatalogSnapshot, a: ObjAddr, ident: &Ident) -> String {
    let t = ident.type_desc.as_str();
    let name = match t {
        "composite type" => "TYPE",
        "type" if cat.typ(a.1).is_some_and(|t| t.typtype == b'd') => "DOMAIN",
        "type" => "TYPE",
        "default acl" => "DEFAULT PRIVILEGES",
        "foreign-data wrapper" => "FOREIGN DATA WRAPPER",
        "statistics object" => "STATISTICS",
        t => return format!("CREATE {}", t.to_ascii_uppercase()),
    };
    format!("CREATE {name}")
}

/// Whether a CREATE TABLE has FOREIGN KEY constraints (stock adds them by
/// ALTER TABLE after the table).
fn has_foreign_key(stmt: &Stmt) -> bool {
    let Stmt::Create(c) = stmt else { return false };
    let fk = |k: &ast::Constraint| k.contype == ast::ConstrType::Foreign;
    c.table_elts.iter().any(|e| match e {
        ast::TableElt::ColumnDef(d) => d.constraints.iter().any(fk),
        ast::TableElt::Constraint(k) => fk(k),
        _ => false,
    })
}

/// The index entries a table's CREATE doesn't report: a partition's are
/// attached from its parent's, a TOAST table's are internal.
fn skip_index(stmt: &Stmt, cat: &CatalogSnapshot, idx: Oid) -> bool {
    if matches!(stmt, Stmt::Create(c) if c.partbound.is_some()) {
        return true;
    }
    cat.rows
        .index
        .iter()
        .find(|i| i.indexrelid == idx)
        .and_then(|i| cat.rel(i.indrelid))
        .is_some_and(|r| r.relkind == b't')
}

/// The commands `stmt` collected for ddl_command_end.
#[allow(clippy::too_many_arguments)]
fn collected(
    ctx: &QueryCtx,
    stmt: &Stmt,
    tag: &str,
    pre: &CatalogSnapshot,
    post: &CatalogSnapshot,
    temp: Option<Oid>,
    a: &HashSet<ObjAddr>,
    b: &HashSet<ObjAddr>,
    in_extension: bool,
) -> Vec<Cmd> {
    let mk = |addr: ObjAddr, tag: String| -> Option<Cmd> {
        Some(Cmd {
            addr,
            tag,
            ident: identify(post, temp, addr)?,
            in_extension,
        })
    };
    let rel_of = |rv: &ast::RangeVar| {
        post.range_var_get_relid(
            ctx.search_path,
            rv.catalogname.as_deref(),
            rv.schemaname.as_deref(),
            &rv.relname,
            true,
        )
        .ok()
        .flatten()
    };
    if tag.starts_with("CREATE ") || tag == "SELECT INTO" {
        let mut new: Vec<ObjAddr> = b.difference(a).copied().filter(|x| x.2 == 0).collect();
        // an operator family comes before its class
        let rank = |c: Oid| match c {
            catalog::PG_OPCLASS => catalog::PG_OPFAMILY,
            catalog::PG_OPFAMILY => catalog::PG_OPCLASS,
            c => c,
        };
        new.sort_by_key(|x| (rank(x.0), x.1));
        // CREATE OR REPLACE of what is there: the object, again
        let mut mid = Vec::new();
        let mut again = 0;
        match stmt {
            Stmt::CreateFunction(f) if f.replace => {
                for p in &post.rows.proc {
                    if pre.proc(p.oid).is_some_and(|o| o != p) {
                        mid.push((catalog::PG_PROC_RELID, p.oid, 0));
                    }
                }
            }
            Stmt::View(v) if v.replace && new.is_empty() => {
                if let Some(r) = rel_of(&v.view) {
                    mid.push((catalog::PG_CLASS_RELID, r, 0));
                    // more columns: stock alters the view first
                    if post.columns(r).len() > pre.columns(r).len() {
                        again = 1;
                    }
                }
            }
            _ => {}
        }
        let schema_only = matches!(stmt, Stmt::CreateSchema(_));
        let mut seqs = Vec::new();
        let mut idx = Vec::new();
        for x in new {
            if schema_only && x.0 != catalog::PG_NAMESPACE_RELID {
                continue;
            }
            match x.0 {
                catalog::PG_CLASS_RELID => {
                    let Some(r) = post.rel(x.1) else { continue };
                    match r.relkind {
                        b't' => {}
                        b'c' if post.typ(r.reltype).is_some() => {}
                        b'S' => seqs.push(x),
                        b'i' | b'I' => {
                            if !skip_index(stmt, post, x.1) {
                                idx.push(x)
                            }
                        }
                        _ => mid.push(x),
                    }
                }
                catalog::PG_TYPE_RELID => {
                    let Some(t) = post.typ(x.1) else { continue };
                    let rel_composite =
                        t.typrelid != 0 && post.rel(t.typrelid).is_some_and(|r| r.relkind == b'c');
                    let auto_array = t.typcategory == b'A' && t.typelem != 0;
                    if t.typtype == b'm' || auto_array || (t.typrelid != 0 && !rel_composite) {
                        continue;
                    }
                    mid.push(x)
                }
                catalog::PG_TRIGGER => {
                    if post.trigger(x.1).is_some_and(|t| !t.tgisinternal) {
                        mid.push(x)
                    }
                }
                2618 => {
                    if post
                        .rows
                        .rewrite
                        .iter()
                        .any(|r| r.oid == x.1 && r.rulename != "_RETURN")
                    {
                        mid.push(x)
                    }
                }
                catalog::PG_PROC_RELID
                | catalog::PG_NAMESPACE_RELID
                | catalog::PG_POLICY
                | catalog::PG_STATISTIC_EXT
                | PG_CAST
                | catalog::PG_TRANSFORM
                | catalog::PG_OPCLASS
                | catalog::PG_OPFAMILY
                | catalog::PG_OPERATOR
                | catalog::PG_COLLATION
                | catalog::PG_CONVERSION
                | catalog::PG_EXTENSION
                | catalog::PG_FOREIGN_DATA_WRAPPER
                | catalog::PG_FOREIGN_SERVER
                | catalog::PG_USER_MAPPING
                | catalog::PG_TS_PARSER
                | catalog::PG_TS_DICT
                | catalog::PG_TS_TEMPLATE
                | catalog::PG_TS_CONFIG
                | catalog::PG_LANGUAGE_RELID => mid.push(x),
                _ => {}
            }
        }
        let table_like = tag == "CREATE TABLE";
        let mut out = Vec::new();
        for &x in seqs.iter().chain(&mid).chain(&idx) {
            let Some(id) = identify(post, temp, x) else {
                continue;
            };
            let own = own_tag(post, x, &id);
            let t = if own == tag
                || (own == "CREATE TABLE" && matches!(tag, "CREATE TABLE AS" | "SELECT INTO"))
            {
                tag.to_string()
            } else {
                own
            };
            for _ in 0..=again {
                out.push(Cmd {
                    addr: x,
                    tag: t.clone(),
                    ident: id.clone(),
                    in_extension,
                });
            }
        }
        if table_like {
            out.extend(seqs.iter().filter_map(|&x| mk(x, "ALTER SEQUENCE".into())));
        }
        return out;
    }
    if tag == "REINDEX" {
        let Stmt::Reindex(r) = stmt else {
            return Vec::new();
        };
        let tables_indexes = |tables: Vec<Oid>| -> Vec<Oid> {
            tables
                .into_iter()
                .flat_map(|t| {
                    let mut v: Vec<Oid> = post.indexes_of(t).map(|i| i.indexrelid).collect();
                    v.sort_unstable();
                    v
                })
                .collect()
        };
        let idxs: Vec<Oid> = if r.kind == ast::ReindexObjectType::Schema {
            let Some(n) = r.name.as_deref().and_then(|n| post.namespace_by_name(n)) else {
                return Vec::new();
            };
            tables_indexes(crate::indexcmds::schema_tables(post, n.oid))
        } else {
            let Some(rv) = &r.relation else {
                return Vec::new();
            };
            let Some(rel) = rel_of(rv) else {
                return Vec::new();
            };
            let kind = post.rel(rel).map_or(0, |c| c.relkind);
            match r.kind {
                ast::ReindexObjectType::Index if kind == b'I' => (post.find_all_inheritors(rel))
                    .into_iter()
                    .filter(|&i| post.rel(i).is_some_and(|c| c.relkind == b'i'))
                    .collect(),
                ast::ReindexObjectType::Index => vec![rel],
                ast::ReindexObjectType::Table if kind == b'p' => tables_indexes(
                    (post.find_all_inheritors(rel).into_iter())
                        .filter(|&t| {
                            post.rel(t)
                                .is_some_and(|c| matches!(c.relkind, b'r' | b'm'))
                        })
                        .collect(),
                ),
                ast::ReindexObjectType::Table => tables_indexes(vec![rel]),
                _ => Vec::new(),
            }
        };
        return idxs
            .into_iter()
            .filter_map(|i| mk((catalog::PG_CLASS_RELID, i, 0), "REINDEX".into()))
            .collect();
    }
    // ALTER on a relation: the relation
    if tag.starts_with("ALTER ") || tag == "REFRESH MATERIALIZED VIEW" {
        let rv = match stmt {
            Stmt::AlterTable(a) => Some(&a.relation),
            Stmt::AlterSeq(a) => Some(&a.sequence),
            Stmt::Rename(r) => r.relation.as_ref(),
            Stmt::AlterObjectSchema(a) => a.relation.as_ref(),
            Stmt::AlterOwner(a) => a.relation.as_ref(),
            Stmt::RefreshMatView(r) => Some(&r.relation),
            _ => None,
        };
        let relid = rv.and_then(rel_of);
        // a renamed or moved relation is found by its new name
        let relid = relid.or_else(|| match stmt {
            Stmt::Rename(r) if r.rename_type != ObjectType::Column => {
                let rv = r.relation.as_ref()?;
                post.range_var_get_relid(
                    ctx.search_path,
                    None,
                    rv.schemaname.as_deref(),
                    &r.newname,
                    true,
                )
                .ok()
                .flatten()
            }
            Stmt::AlterObjectSchema(o) => {
                let rv = o.relation.as_ref()?;
                post.range_var_get_relid(
                    ctx.search_path,
                    None,
                    Some(&o.newschema),
                    &rv.relname,
                    true,
                )
                .ok()
                .flatten()
            }
            _ => None,
        });
        let mut out = Vec::new();
        if let (Some(r), Stmt::AlterTable(at)) = (relid, stmt) {
            // a new column type goes on to an identity column's sequence
            for c in &at.cmds {
                if c.subtype == ast::AlterTableType::AlterColumnType
                    && let Some(col) = c.name.as_deref()
                    && let Some(att) = post.columns(r).iter().find(|x| x.attname == col)
                    && att.attidentity != 0
                    && let Some(&(seq, _, _)) = post
                        .rows
                        .identity_seqs
                        .iter()
                        .find(|s| s.1 == r && s.2 == att.attnum)
                    && let Some(c) = mk((catalog::PG_CLASS_RELID, seq, 0), "ALTER SEQUENCE".into())
                {
                    out.push(c);
                }
            }
        }
        if let Some(r) = relid
            && let Some(c) = mk((catalog::PG_CLASS_RELID, r, 0), tag.to_string())
        {
            out.push(c);
        }
        return out;
    }
    Vec::new()
}

// --- SQL functions ------------------------------------------------------------------

fn not_in(func: &str, what: &str) -> PgError {
    error!(
        sqlstate::E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED,
        "%s can only be called in a %s event trigger function", func, what
    )
}

fn text(s: &str) -> Option<types::Datum> {
    Some(types::Datum::from_bytes(types::textin(s)))
}

fn text_array(v: &[String]) -> Option<types::Datum> {
    let e: Vec<types::Datum> = v
        .iter()
        .map(|s| types::Datum::from_bytes(types::textin(s)))
        .collect();
    Some(catalog::make_array(25, 1, &e, -1, b'i'))
}

type Row = Vec<Option<types::Datum>>;

/// `pg_event_trigger_ddl_commands`.
pub(crate) fn ddl_commands(s: &crate::Session) -> Result<Vec<Row>> {
    let e = s.evt.borrow();
    let Some(f) = e.frames.last() else {
        return Err(error!(
            sqlstate::E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED,
            "%s can only be called in an event trigger function", "pg_event_trigger_ddl_commands()"
        ));
    };
    Ok(f.cmds
        .iter()
        .map(|c| {
            vec![
                Some(types::Datum::from_oid(c.addr.0)),
                Some(types::Datum::from_oid(c.addr.1)),
                Some(types::Datum::from_i32(c.addr.2)),
                text(&c.tag),
                text(&c.ident.type_desc),
                c.ident.schema.as_deref().and_then(text),
                text(&c.ident.identity),
                Some(types::Datum::from_bool(c.in_extension)),
                None,
            ]
        })
        .collect())
}

/// `pg_event_trigger_dropped_objects`.
pub(crate) fn dropped_objects(s: &crate::Session) -> Result<Vec<Row>> {
    let e = s.evt.borrow();
    let Some(f) = e.frames.last().filter(|f| f.in_sql_drop) else {
        return Err(not_in("pg_event_trigger_dropped_objects()", "sql_drop"));
    };
    Ok(f.dropped
        .iter()
        .map(|d| {
            let i = &d.ident;
            vec![
                Some(types::Datum::from_oid(d.addr.0)),
                Some(types::Datum::from_oid(d.addr.1)),
                Some(types::Datum::from_i32(d.addr.2)),
                Some(types::Datum::from_bool(d.original)),
                Some(types::Datum::from_bool(d.normal)),
                Some(types::Datum::from_bool(d.temp)),
                text(&i.type_desc),
                i.schema.as_deref().and_then(text),
                i.name.as_deref().and_then(text),
                text(&i.identity),
                text_array(&i.names),
                text_array(&i.args),
            ]
        })
        .collect())
}

/// `pg_event_trigger_table_rewrite_oid` and `_reason`.
pub(crate) fn rewrite_info(s: &crate::Session, reason: bool) -> Result<types::Datum> {
    let e = s.evt.borrow();
    match e.frames.last().and_then(|f| f.rewrite) {
        Some((rel, r)) => Ok(if reason {
            types::Datum::from_i32(r)
        } else {
            types::Datum::from_oid(rel)
        }),
        None => Err(not_in(
            if reason {
                "pg_event_trigger_table_rewrite_reason()"
            } else {
                "pg_event_trigger_table_rewrite_oid()"
            },
            "table_rewrite",
        )),
    }
}
