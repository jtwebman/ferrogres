//! CREATE TABLE and DROP TABLE: the analysis side of parse_utilcmd.c
//! (`transformCreateStmt`, `transformColumnDefinition`), tablecmds.c
//! (`DefineRelation`, `RemoveRelations`, `DropErrorMsgNonExistent`,
//! `DropErrorMsgWrongType`), namespace.c (`RangeVarGetCreationNamespace`,
//! `RangeVarAdjustRelationPersistence`), reloptions.c and heap.c
//! `cookDefault`; the catalog rows are written by `catalog::ddl`. ALTER
//! TABLE, RENAME, SET SCHEMA, TRUNCATE and CREATE TABLE AS are in the
//! `tablecmds` module.
//!
//! The new catalog snapshot comes back to the caller, who uses it for the
//! rest of the transaction and publishes it at commit. TEMP tables go in
//! the session's `pg_temp_N`, made on first use (see [`crate::Session`]).
//!
//! INHERITS column merging is in the `inherit` module.
//!
//! Not here yet: table constraints, CHECK/UNIQUE/PRIMARY KEY,
//! COLLATE, identity and generated columns, DROP ... CASCADE of
//! dependents (P2-10), `toast.` reloptions.

use crate::QueryCtx;
use crate::analyze::collate::assign_expr_collations;
use crate::analyze::{Cx, ParseState, not_supported};
use crate::exec::typeio::oid::UNKNOWN;
use crate::nodes::{Expr, out::node_to_string};
use crate::tablecmds;
pub use crate::tablecmds::{pre_commit, remove_temp_relations};
use catalog::CatalogSnapshot;
use catalog::{ColumnDef, CreateTable};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, ConstrType, Node, ObjectType, OnCommitAction, Stmt, TableElt};
use storage::Oid;

/// Result columns and text-format rows.
pub type ResultRows = (Vec<crate::Column>, Vec<Vec<Option<String>>>);

/// A finished utility statement.
pub struct UtilityResult {
    pub tag: String,
    /// The catalogs after this statement, if it changed them.
    pub catalog: Option<CatalogSnapshot>,
    pub notices: Vec<PgError>,
    /// Rows to send (CALL with OUT parameters).
    pub rows: Option<ResultRows>,
}

/// Whether [`utility`] runs `stmt`.
pub fn handles_utility(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Explain(_) | Stmt::ConstraintsSet(_))
        || crate::preparecmds::handles(stmt)
        || crate::portalcmds::handles(stmt)
        || crate::vacuum::handles(stmt)
        || crate::funccmds::handles(stmt)
        || crate::extension::handles(stmt)
        || crate::castagg::handles(stmt)
        || crate::indexcmds::handles(stmt)
        || crate::typecmds::handles(stmt)
        || crate::opcmds::handles(stmt)
        || crate::tsearchcmds::handles(stmt)
        || crate::collationcmds::handles(stmt)
        || crate::conversioncmds::handles(stmt)
        || crate::locmds::handles(stmt)
        || crate::sessioncmds::handles(stmt)
        || crate::grantcmds::handles(stmt)
        || crate::lockcmds::handles(stmt)
        || crate::cluster::handles(stmt)
        || crate::rolecmds::handles(stmt)
        || crate::settingcmds::handles(stmt)
        || crate::schemacmds::handles(stmt)
        || crate::comment::handles(stmt)
        || crate::seqcmds::handles(stmt)
        || crate::trigger::handles(stmt)
        || crate::rulecmds::handles(stmt)
        || crate::policycmds::handles(stmt)
        || crate::statscmds::handles(stmt)
        || crate::foreigncmds::handles(stmt)
        || crate::evtrig::handles(stmt)
        || crate::publicationcmds::handles(stmt)
        || crate::subscriptioncmds::handles(stmt)
        || crate::misccmds::handles(stmt)
        || crate::waitcmd::handles(stmt)
        || handles_table_utility(stmt)
}

/// The table statements of [`handles_utility`].
fn handles_table_utility(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Create(_) | Stmt::CreateForeignTable(_) | Stmt::Truncate(_) | Stmt::View(_) => true,
        Stmt::CreateTableAs(c) => matches!(c.objtype, ObjectType::Table | ObjectType::Matview),
        Stmt::RefreshMatView(_) => true,
        Stmt::Drop(d) => matches!(
            d.remove_type,
            ObjectType::Table | ObjectType::View | ObjectType::Matview | ObjectType::ForeignTable
        ),
        Stmt::AlterTable(a) => {
            matches!(
                a.objtype,
                ObjectType::Table
                    | ObjectType::Matview
                    | ObjectType::Index
                    | ObjectType::View
                    | ObjectType::ForeignTable
                    | ObjectType::Type
            )
        }
        Stmt::Rename(r) => {
            matches!(
                r.rename_type,
                ObjectType::Attribute
                    | ObjectType::Index
                    | ObjectType::Table
                    | ObjectType::View
                    | ObjectType::Matview
                    | ObjectType::ForeignTable
                    | ObjectType::Tabconstraint
            ) || (r.rename_type == ObjectType::Column
                && matches!(
                    r.relation_type,
                    ObjectType::Table
                        | ObjectType::View
                        | ObjectType::Matview
                        | ObjectType::ForeignTable
                ))
        }
        Stmt::AlterObjectSchema(a) => {
            matches!(
                a.object_type,
                ObjectType::Table | ObjectType::Matview | ObjectType::ForeignTable
            )
        }
        Stmt::Select(_) => tablecmds::select_into(stmt).is_some(),
        _ => false,
    }
}

/// Whether `stmt` creates an object in (or moves one to) a schema named
/// `pg_temp`: the statements whose stock code calls
/// QualifiedNameGetCreationNamespace / LookupCreationNamespace /
/// RangeVarGetCreationNamespace with it.
pub(crate) fn creates_in_pg_temp(stmt: &Stmt) -> bool {
    // a qualified name's schema: `schema.name` or `db.schema.name`
    let named = |n: &[String]| n.len() >= 2 && n[n.len() - 2] == "pg_temp";
    let rv = |r: &ast::RangeVar| r.schemaname.as_deref() == Some("pg_temp");
    match stmt {
        Stmt::CreateFunction(c) => named(&c.funcname),
        Stmt::Define(d) => named(&d.defnames),
        Stmt::CreateEnum(c) => named(&c.type_name),
        Stmt::CreateRange(c) => named(&c.type_name),
        Stmt::CreateDomain(c) => named(&c.domainname),
        Stmt::CreateOpClass(c) => named(&c.opclassname),
        Stmt::CreateOpFamily(c) => named(&c.opfamilyname),
        Stmt::CreateStats(c) => named(&c.defnames),
        Stmt::CreateConversion(c) => named(&c.conversion_name),
        Stmt::AlterObjectSchema(a) => a.newschema == "pg_temp",
        Stmt::CompositeType(c) => rv(&c.typevar),
        Stmt::Create(c) => rv(&c.relation),
        Stmt::View(v) => rv(&v.view),
        Stmt::CreateSeq(c) => rv(&c.sequence),
        Stmt::CreateTableAs(c) => rv(&c.into.rel),
        Stmt::CreateForeignTable(c) => rv(&c.base.relation),
        _ => false,
    }
}

/// The query a utility statement analyzes with its portal's `$n` (stock
/// hands the Parse's parameter hooks to the query of DECLARE, EXPLAIN and
/// CREATE TABLE AS; CALL resolves its own).
pub fn param_query(stmt: &Stmt) -> Option<&Stmt> {
    match stmt {
        Stmt::DeclareCursor(d) => Some(&d.query),
        Stmt::CreateTableAs(c) => Some(&c.query),
        Stmt::Explain(e) => Some(param_query(&e.query).unwrap_or(&e.query)),
        _ => None,
    }
}

/// Whether Execute of `stmt` hands its portal's parameters to the
/// statement (through `Session::call_params`).
pub fn takes_params(stmt: &Stmt) -> bool {
    param_query(stmt).is_some()
        || matches!(stmt, Stmt::Call(_))
        || tablecmds::select_into(stmt).is_some()
}

/// Parse of such a utility statement: the types of the `$n` of its query
/// (`None`: nothing to infer).
pub fn param_types(
    sql: &str,
    stmt: &Stmt,
    ctx: &QueryCtx,
    given: &[Oid],
) -> Result<Option<Vec<Oid>>> {
    // (SELECT INTO: the query without its INTO)
    let stripped;
    let q = match param_query(stmt) {
        Some(q) => q,
        None if tablecmds::select_into(stmt).is_some() => {
            stripped = tablecmds::strip_into(stmt);
            &stripped
        }
        None => return Ok(None),
    };
    if !crate::handles(q) {
        return Ok(None);
    }
    let raw = parser::ast::RawStmt {
        stmt: q.clone(),
        stmt_location: 0,
        stmt_len: 0,
    };
    crate::prepare_for_bind_params(sql, &raw, ctx, given).map(|(_, t)| Some(t))
}

/// The portal's `$n` hooks and values Execute left in `call_params` for the
/// statement (none: no parameters).
pub(crate) fn bound_params(
    ctx: &QueryCtx,
) -> (crate::analyze::ParseParams, Vec<Option<types::Datum>>) {
    let (types, vals) = ctx.session.call_params.take().unwrap_or_default();
    let pp = crate::analyze::ParseParams {
        types: std::cell::RefCell::new(types),
        variable: false,
    };
    (pp, vals)
}

/// Parse analysis of a utility statement (`transformStmt`): CREATE TABLE
/// AS and SELECT INTO analyze their query, locking what it reads; the
/// others wait for execution.
pub fn parse_analyze(sql: &str, stmt: &Stmt, ctx: &QueryCtx, types: &[Oid]) -> Result<()> {
    let pp = crate::analyze::ParseParams {
        types: std::cell::RefCell::new(types.to_vec()),
        variable: false,
    };
    let cx = Cx {
        cat: ctx.catalog,
        sp: ctx.search_path,
        dt: ctx.dt,
        sql,
        params: (!types.is_empty()).then_some(&pp as &dyn crate::analyze::ParamHooks),
        warnings: Default::default(),
        opened: Default::default(),
    };
    match tablecmds::analyze_ctas(&cx, stmt)? {
        Some(q) => crate::lockcmds::lock_query(ctx, &q, Some(&cx)),
        None => Ok(()),
    }
}

/// Whether `stmt` writes shared catalogs (roles, ACLs of databases), so
/// other sessions must reload them after commit.
pub fn changes_shared_catalogs(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::CreateRole(_)
        | Stmt::AlterRole(_)
        | Stmt::DropRole(_)
        | Stmt::GrantRole(_)
        | Stmt::DropOwned(_)
        | Stmt::ReassignOwned(_)
        | Stmt::AlterRoleSet(_)
        | Stmt::AlterDatabase(_)
        | Stmt::AlterDatabaseRefreshColl(_)
        | Stmt::AlterDatabaseSet(_)
        | Stmt::CreateTableSpace(_)
        | Stmt::DropTableSpace(_)
        | Stmt::AlterTableSpaceOptions(_)
        | Stmt::CreateSubscription(_)
        | Stmt::AlterSubscription(_)
        | Stmt::DropSubscription(_) => true,
        Stmt::Rename(r) => matches!(
            r.rename_type,
            ObjectType::Role | ObjectType::Database | ObjectType::Tablespace
        ),
        Stmt::Grant(g) => matches!(
            g.objtype,
            ObjectType::Database | ObjectType::Tablespace | ObjectType::ParameterAcl
        ),
        Stmt::AlterOwner(a) => {
            matches!(a.object_type, ObjectType::Database | ObjectType::Tablespace)
        }
        _ => false,
    }
}

/// The `PreventInTransactionBlock` name of a statement that can't run
/// in a transaction block or a function (VACUUM, CREATE/DROP TABLESPACE).
pub fn top_level_only(stmt: &Stmt, cat: &CatalogSnapshot) -> Option<&'static str> {
    crate::vacuum::top_level_only(stmt)
        .or_else(|| crate::indexcmds::top_level_only(stmt))
        .or_else(|| crate::cluster::top_level_only(stmt, cat))
        .or_else(|| crate::subscriptioncmds::top_level_only(stmt, cat))
}

/// `CreateCommandName`.
fn command_name(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::Vacuum(_)
        | Stmt::CreateTableSpace(_)
        | Stmt::DropTableSpace(_)
        | Stmt::CheckPoint(_)
        | Stmt::AlterTableMoveAll(_) => crate::vacuum::tag(stmt),
        Stmt::Create(_) => "CREATE TABLE",
        Stmt::CreateForeignTable(_) => "CREATE FOREIGN TABLE",
        Stmt::View(_) => "CREATE VIEW",
        Stmt::Drop(d) if d.remove_type == ObjectType::ForeignTable => "DROP FOREIGN TABLE",
        Stmt::AlterTable(a) if a.objtype == ObjectType::ForeignTable => "ALTER FOREIGN TABLE",
        Stmt::AlterObjectSchema(a) if a.object_type == ObjectType::ForeignTable => {
            "ALTER FOREIGN TABLE"
        }
        Stmt::Rename(r)
            if r.rename_type == ObjectType::ForeignTable
                || (r.rename_type == ObjectType::Column
                    && r.relation_type == ObjectType::ForeignTable) =>
        {
            "ALTER FOREIGN TABLE"
        }
        Stmt::Drop(d) if d.remove_type == ObjectType::View => "DROP VIEW",
        Stmt::Drop(d) if d.remove_type == ObjectType::Matview => "DROP MATERIALIZED VIEW",
        Stmt::RefreshMatView(_) => "REFRESH MATERIALIZED VIEW",
        Stmt::CreateTableAs(c) if c.objtype == ObjectType::Matview => "CREATE MATERIALIZED VIEW",
        Stmt::AlterTable(a) if a.objtype == ObjectType::Matview => "ALTER MATERIALIZED VIEW",
        Stmt::AlterTable(a) if a.objtype == ObjectType::View => "ALTER VIEW",
        Stmt::AlterObjectSchema(a) if a.object_type == ObjectType::Matview => {
            "ALTER MATERIALIZED VIEW"
        }
        Stmt::Rename(r)
            if r.rename_type == ObjectType::Matview
                || (r.rename_type == ObjectType::Column
                    && r.relation_type == ObjectType::Matview) =>
        {
            "ALTER MATERIALIZED VIEW"
        }
        Stmt::Drop(_) => "DROP TABLE",
        Stmt::Rename(r)
            if r.rename_type == ObjectType::View
                || (r.rename_type == ObjectType::Column && r.relation_type == ObjectType::View) =>
        {
            "ALTER VIEW"
        }
        Stmt::CreateTableAs(c) if c.is_select_into => "SELECT INTO",
        Stmt::CreateTableAs(_) => "CREATE TABLE AS",
        Stmt::Select(_) => "SELECT INTO",
        Stmt::Truncate(_) => "TRUNCATE TABLE",
        Stmt::AlterTable(a) if a.objtype == ObjectType::Index => "ALTER INDEX",
        Stmt::AlterTable(a) if a.objtype == ObjectType::Type => "ALTER TYPE",
        Stmt::Rename(r) if r.rename_type == ObjectType::Attribute => "ALTER TYPE",
        Stmt::Rename(r) if r.rename_type == ObjectType::Index => "ALTER INDEX",
        _ => "ALTER TABLE",
    }
}

/// Run a utility statement in `ctx.xact`, with the event triggers around it.
pub fn utility(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    // The maintenance commands run user functions (index expressions,
    // matview queries) with search_path = pg_catalog, pg_temp
    // (RestrictSearchPath in vacuum.c, analyze.c, indexcmds.c, matview.c, repack.c).
    let restricted = matches!(
        stmt,
        Stmt::Vacuum(_)
            | Stmt::RefreshMatView(_)
            | Stmt::Index(_)
            | Stmt::Reindex(_)
            | Stmt::Repack(_)
    ) || matches!(stmt, Stmt::CreateTableAs(c) if c.objtype == ObjectType::Matview);
    let level = restricted.then(|| {
        let mut g = ctx.guc.guc();
        let level = g.new_nest_level();
        let _ = g.set(
            "search_path",
            Some("pg_catalog, pg_temp"),
            guc::Context::Userset,
            guc::Source::Session,
            guc::Action::Save,
        );
        level
    });
    if changes_shared_catalogs(stmt) {
        ctx.xact.note_shared_catalogs();
    }
    let before = ctx.session.catalog.borrow().clone();
    let run = |ctx: &QueryCtx| {
        if crate::evtrig::applies(stmt, ctx) {
            crate::evtrig::process(sql, stmt, ctx)
        } else {
            utility_inner(sql, stmt, ctx)
        }
    };
    // LookupCreationNamespace / QualifiedNameGetCreationNamespace call
    // AccessTempTableNamespace for `pg_temp`; our lookups only see
    // `ctx.search_path`, so a statement creating into pg_temp makes the
    // session's temp namespace first and runs with it in the path.
    let made_temp = if ctx.search_path.temp.is_none() && creates_in_pg_temp(stmt) {
        access_temp_in(ctx.session, ctx.xact, ctx.catalog).map(|(nsp, snap)| {
            let mut p = ctx.search_path.clone();
            p.temp = Some(nsp);
            p.temp_creation_pending = false;
            (snap, ctx.session.intern_search_path(p))
        })
    } else {
        Ok((None, ctx.search_path))
    };
    let r = made_temp.and_then(|(snap, sp)| {
        run(&QueryCtx {
            catalog: snap.as_ref().unwrap_or(ctx.catalog),
            search_path: sp,
            ..*ctx
        })
    });
    if let Some(level) = level {
        ctx.guc.guc().end_nest_level(false, level);
    }
    let mut r = r?;
    // Procedural code the statement ran (an index expression's function)
    // did DDL: the statement built its catalogs on the older ones, so its
    // changes go on top of the session's. Not when the session only took
    // up committed catalogs at a relation lock (Session::accept_invalidations):
    // those lack what this statement did before (CREATE SCHEMA's schema
    // under its elements), and `ours` already builds on what it read.
    let now = ctx.session.catalog.borrow().clone();
    let accepted = ctx.session.accepted_catalog(ctx.catalog);
    if let (Some(ours), Some(now)) = (&r.catalog, now)
        && ctx.session.xact_restarts.get() == 0
        && !before.is_some_and(|b| std::sync::Arc::ptr_eq(&b, &now))
        && !accepted.is_some_and(|a| std::sync::Arc::ptr_eq(&a, &now))
    {
        r.catalog = Some(now.reread_changed(ctx.xact, ctx.catalog, ours)?);
    }
    Ok(r)
}

/// Run a table utility statement in `ctx.xact`.
pub(crate) fn utility_inner(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    if let Stmt::Explain(e) = stmt {
        return crate::explain::explain(sql, e, ctx);
    }
    if crate::portalcmds::handles(stmt) {
        return crate::portalcmds::run(sql, stmt, ctx);
    }
    if crate::locmds::handles(stmt) {
        return crate::locmds::run(sql, stmt, ctx);
    }
    if crate::preparecmds::handles(stmt) {
        return crate::preparecmds::run(sql, stmt, ctx);
    }
    if crate::funccmds::handles(stmt) {
        return crate::funccmds::run(sql, stmt, ctx);
    }
    if crate::extension::handles(stmt) {
        return crate::extension::run(sql, stmt, ctx);
    }
    if crate::castagg::handles(stmt) {
        return crate::castagg::run(sql, stmt, ctx);
    }
    if crate::collationcmds::handles(stmt) {
        return crate::collationcmds::run(sql, stmt, ctx);
    }
    if crate::sessioncmds::handles(stmt) {
        return crate::sessioncmds::run(sql, stmt, ctx);
    }
    if crate::conversioncmds::handles(stmt) {
        return crate::conversioncmds::run(sql, stmt, ctx);
    }
    if crate::indexcmds::handles(stmt) {
        return crate::indexcmds::run(sql, stmt, ctx);
    }
    if crate::typecmds::handles(stmt) {
        return crate::typecmds::run(sql, stmt, ctx);
    }
    if crate::tsearchcmds::handles(stmt) {
        return crate::tsearchcmds::run(sql, stmt, ctx);
    }
    if crate::opcmds::handles(stmt) {
        return crate::opcmds::run(sql, stmt, ctx);
    }
    if crate::grantcmds::handles(stmt) {
        return crate::grantcmds::run(sql, stmt, ctx);
    }
    if crate::lockcmds::handles(stmt) {
        return crate::lockcmds::run(sql, stmt, ctx);
    }
    if crate::cluster::handles(stmt) {
        return crate::cluster::run(sql, stmt, ctx);
    }
    if crate::settingcmds::handles(stmt) {
        return crate::settingcmds::run(stmt, ctx);
    }
    if crate::rolecmds::handles(stmt) {
        return crate::rolecmds::run(sql, stmt, ctx);
    }
    if crate::schemacmds::handles(stmt) {
        return crate::schemacmds::run(sql, stmt, ctx);
    }
    if crate::comment::handles(stmt) {
        return crate::comment::run(sql, stmt, ctx);
    }
    if crate::seqcmds::handles(stmt) {
        return crate::seqcmds::run(sql, stmt, ctx);
    }
    if crate::trigger::handles(stmt) {
        return crate::trigger::run(sql, stmt, ctx);
    }
    if crate::rulecmds::handles(stmt) {
        return crate::rulecmds::run(sql, stmt, ctx);
    }
    if crate::statscmds::handles(stmt) {
        return crate::statscmds::run(sql, stmt, ctx);
    }
    if crate::policycmds::handles(stmt) {
        return crate::policycmds::run(sql, stmt, ctx);
    }
    if crate::foreigncmds::handles(stmt) {
        return crate::foreigncmds::run(sql, stmt, ctx);
    }
    if crate::evtrig::handles(stmt) {
        return crate::evtrig::run(sql, stmt, ctx);
    }
    if crate::publicationcmds::handles(stmt) {
        return crate::publicationcmds::run(sql, stmt, ctx);
    }
    if crate::subscriptioncmds::handles(stmt) {
        return crate::subscriptioncmds::run(sql, stmt, ctx);
    }
    if crate::misccmds::handles(stmt) {
        return crate::misccmds::run(sql, stmt, ctx);
    }
    // WAIT is allowed in read-only transactions (it's how a standby is used)
    if crate::waitcmd::handles(stmt) {
        return crate::waitcmd::run(sql, stmt, ctx);
    }
    if let Stmt::ConstraintsSet(s) = stmt {
        crate::trigger::set_constraints(ctx, s)?;
        return Ok(UtilityResult {
            tag: "SET CONSTRAINTS".into(),
            catalog: None,
            notices: Vec::new(),
            rows: None,
        });
    }
    let tag = command_name(stmt);
    // CHECKPOINT is strictly read-only (a restartpoint in recovery)
    if ctx.read_only && !matches!(stmt, Stmt::CheckPoint(_)) {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction", tag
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
    let n = &mut notices;
    let (tag, catalog) = match stmt {
        Stmt::Create(c) => (tag.to_string(), create_table(&cx, c, ctx, n)?),
        Stmt::CreateForeignTable(c) if crate::seqcmds::has_serial(&c.base, true) => (
            tag.to_string(),
            crate::seqcmds::create_serial_table(&cx, &c.base, ctx, n, b'f', Some(c))?,
        ),
        Stmt::CreateForeignTable(c) => (
            tag.to_string(),
            create_relation_ext(&cx, &c.base, ctx, n, b'f', Some(c))?,
        ),
        Stmt::View(v) => (tag.to_string(), crate::view::create_view(&cx, v, ctx, n)?),
        Stmt::Drop(d) => (tag.to_string(), drop_table(&cx, d, ctx, n)?),
        Stmt::CreateTableAs(c) if c.objtype == ObjectType::Matview => {
            crate::matview::create(&cx, c, ctx, n)?
        }
        Stmt::RefreshMatView(r) => (tag.to_string(), crate::matview::refresh(&cx, r, ctx, n)?),
        Stmt::CreateTableAs(_) | Stmt::Select(_) => {
            let (pp, vals) = bound_params(ctx);
            let pcx = Cx {
                params: Some(&pp),
                warnings: Default::default(),
                opened: Default::default(),
                ..cx
            };
            tablecmds::ctas(&pcx, stmt, ctx, n, vals)?
        }
        Stmt::AlterTable(a)
            if a.objtype == ObjectType::Index
                && (a.cmds.iter()).all(|c| c.subtype == ast::AlterTableType::AttachPartition) =>
        {
            (
                tag.to_string(),
                crate::partcmds::alter_index_attach(&cx, ctx, a)?,
            )
        }
        Stmt::AlterTable(a) => (tag.to_string(), tablecmds::alter_table(&cx, a, ctx, n)?),
        Stmt::Rename(r) => (tag.to_string(), tablecmds::rename(&cx, r, ctx, n)?),
        Stmt::AlterObjectSchema(a) => (tag.to_string(), tablecmds::set_schema(&cx, a, ctx, n)?),
        Stmt::Truncate(t) => (tag.to_string(), tablecmds::truncate(&cx, t, ctx)?),
        Stmt::Vacuum(_)
        | Stmt::CreateTableSpace(_)
        | Stmt::DropTableSpace(_)
        | Stmt::CheckPoint(_)
        | Stmt::AlterTableMoveAll(_) => (tag.to_string(), crate::vacuum::run(&cx, stmt, ctx, n)?),
        _ => unreachable!(),
    };
    // Typmod WARNINGs; CREATE TABLE resolves each column type twice
    // (transformColumnDefinition, then DefineRelation without a position).
    let warnings = cx.take_warnings();
    if matches!(stmt, Stmt::Create(_) | Stmt::CreateForeignTable(_)) {
        let again = warnings.iter().cloned().map(|mut w| {
            w.position = None;
            w
        });
        let again: Vec<_> = again.collect();
        notices.extend(warnings);
        notices.extend(again);
    } else {
        notices.extend(warnings);
    }
    Ok(UtilityResult {
        tag,
        catalog,
        notices,
        rows: None,
    })
}

/// `AccessTempTableNamespace`: the session's temp namespace, made now
/// (`InitTempTableNamespace`) if it has none; `made` gets the catalogs
/// with it.
pub(crate) fn access_temp(
    cx: &Cx,
    ctx: &QueryCtx,
    made: &mut Option<CatalogSnapshot>,
) -> Result<Oid> {
    let (nsp, snap) = access_temp_in(ctx.session, ctx.xact, made.as_ref().unwrap_or(cx.cat))?;
    if snap.is_some() {
        *made = snap;
    }
    Ok(nsp)
}

/// [`access_temp`] over `cat`: the catalogs with a namespace made now.
// matches src/backend/catalog/namespace.c AccessTempTableNamespace
pub(crate) fn access_temp_in(
    session: &crate::Session,
    x: &storage::Transaction,
    cat: &CatalogSnapshot,
) -> Result<(Oid, Option<CatalogSnapshot>)> {
    x.note_temp_access();
    if let Some(n) = session.temp_namespace(x) {
        return Ok((n, None));
    }
    let (nsp, toast, snap) = cat.init_temp_namespace(x, session.proc_number)?;
    session.temp.set(Some(crate::TempNamespace {
        nsp,
        toast,
        xid: x.xid()?,
        committed: false,
    }));
    Ok((nsp, Some(snap)))
}

/// `RangeVarGetCreationNamespace`: where a new relation named `rv` goes,
/// if the current user may create there.
pub(crate) fn creation_namespace_only(
    cx: &Cx,
    ctx: &QueryCtx,
    rv: &ast::RangeVar,
    made: &mut Option<CatalogSnapshot>,
) -> Result<Oid> {
    let nsp = creation_namespace_unchecked(cx, ctx, rv, made)?;
    let cat = made.as_ref().unwrap_or(cx.cat);
    // (our temp namespace: TEMP on the database, pg_namespace_aclmask;
    // another session's: owner only)
    if !ctx.superuser
        && (cat.temp_backend(nsp).is_some() && ctx.session.temp_namespace(ctx.xact) != Some(nsp)
            || !cat.object_aclcheck(
                catalog::PG_NAMESPACE_RELID,
                nsp,
                ctx.role,
                catalog::ACL_CREATE,
            ))
    {
        let name = cat.namespace(nsp).map_or("", |n| n.nspname.as_str());
        return Err(crate::aclchk::aclcheck_error(ObjectType::Schema, name));
    }
    Ok(nsp)
}

fn creation_namespace_unchecked(
    cx: &Cx,
    ctx: &QueryCtx,
    rv: &ast::RangeVar,
    made: &mut Option<CatalogSnapshot>,
) -> Result<Oid> {
    if let Some(c) = &rv.catalogname
        && Some(c.as_str()) != cx.cat.database(cx.cat.db.oid).map(|d| d.datname.as_str())
    {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cross-database references are not implemented: \"%s.%s.%s\"",
            c,
            rv.schemaname.as_deref().unwrap_or_default(),
            &rv.relname
        ));
    }
    match &rv.schemaname {
        Some(s) if s == "pg_temp" => access_temp(cx, ctx, made),
        Some(s) => Ok(cx
            .cat
            .get_namespace_oid(s, false)
            .map_err(|e| cx.pos(e, rv.location))?
            .unwrap()),
        None if rv.relpersistence == b't' || cx.sp.temp_creation_pending => {
            access_temp(cx, ctx, made)
        }
        None => cx.sp.creation.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_SCHEMA,
                "no schema has been selected to create in"
            )
        }),
    }
}

/// `RangeVarGetCreationNamespace` + `RangeVarAdjustRelationPersistence`:
/// the namespace and the persistence the relation really gets.
pub(crate) fn creation_namespace(
    cx: &Cx,
    ctx: &QueryCtx,
    rv: &ast::RangeVar,
    made: &mut Option<CatalogSnapshot>,
) -> Result<(Oid, u8)> {
    let nsp = creation_namespace_only(cx, ctx, rv, made)?;
    let cat = made.as_ref().unwrap_or(cx.cat);
    let mine = ctx.session.temp_namespace(ctx.xact) == Some(nsp);
    let any_temp = cat.temp_backend(nsp).is_some();
    let other = || {
        error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "cannot create relations in temporary schemas of other sessions"
        )
    };
    let persistence = match rv.relpersistence {
        b't' if !mine && any_temp => return Err(other()),
        b't' if !mine => {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "cannot create temporary relation in non-temporary schema"
            ));
        }
        b'p' if mine => b't',
        b'p' if any_temp => return Err(other()),
        b'u' if any_temp => {
            return Err(error!(
                sqlstate::INVALID_TABLE_DEFINITION,
                "only temporary relations may be created in temporary schemas"
            ));
        }
        p => p,
    };
    Ok((nsp, persistence))
}

/// `DefineRelation`'s ON COMMIT check.
pub(crate) fn check_on_commit(oc: OnCommitAction, persistence: u8) -> Result<()> {
    if oc != OnCommitAction::Noop && persistence != b't' {
        return Err(error!(
            sqlstate::INVALID_TABLE_DEFINITION,
            "ON COMMIT can only be used on temporary tables"
        ));
    }
    Ok(())
}

/// `register_on_commit_action`.
pub(crate) fn register_on_commit(ctx: &QueryCtx, relid: Oid, oc: OnCommitAction) -> Result<()> {
    let drop = match oc {
        OnCommitAction::Noop | OnCommitAction::PreserveRows => return Ok(()),
        OnCommitAction::DeleteRows => false,
        OnCommitAction::Drop => true,
    };
    ctx.session.on_commit.borrow_mut().push(crate::OnCommit {
        relid,
        drop,
        xid: ctx.xact.xid()?,
    });
    Ok(())
}

/// `defGetString` of a reloption's value (`transformRelOptions`: no value
/// is `true`).
pub(crate) fn option_value(d: &ast::DefElem) -> String {
    match &d.arg {
        None => "true".into(),
        Some(Node::Integer(i)) => i.to_string(),
        Some(Node::Float(s) | Node::String(s)) => s.clone(),
        Some(Node::Boolean(b)) => if *b { "true" } else { "false" }.into(),
        Some(Node::TypeName(t)) => t.names.join("."),
        Some(_) => String::new(),
    }
}

/// Heap reloptions (reloptions.c `boolRelOpts`, `intRelOpts`,
/// `realRelOpts`, `enumRelOpts` for `RELOPT_KIND_HEAP`): kind and, for
/// numbers, bounds.
fn heap_option(name: &str) -> Option<(u8, f64, f64)> {
    const I: f64 = i32::MAX as f64;
    Some(match name {
        "autovacuum_enabled" | "user_catalog_table" | "vacuum_truncate" => (b'b', 0.0, 0.0),
        "vacuum_index_cleanup" => (b'e', 0.0, 0.0),
        "fillfactor" => (b'i', 10.0, 100.0),
        "autovacuum_parallel_workers" => (b'i', -1.0, 1024.0),
        "autovacuum_vacuum_threshold" | "autovacuum_analyze_threshold" => (b'i', 0.0, I),
        "autovacuum_vacuum_max_threshold" | "autovacuum_vacuum_insert_threshold" => (b'i', -1.0, I),
        "autovacuum_vacuum_cost_limit" => (b'i', 1.0, 10000.0),
        "autovacuum_freeze_min_age" | "autovacuum_multixact_freeze_min_age" => (b'i', 0.0, 1e9),
        "autovacuum_freeze_max_age" => (b'i', 100000.0, 2e9),
        "autovacuum_multixact_freeze_max_age" => (b'i', 10000.0, 2e9),
        "autovacuum_freeze_table_age" | "autovacuum_multixact_freeze_table_age" => (b'i', 0.0, 2e9),
        "log_autovacuum_min_duration" | "log_autoanalyze_min_duration" => (b'i', -1.0, I),
        "toast_tuple_target" => (b'i', 128.0, 8160.0),
        "parallel_workers" => (b'i', 0.0, 1024.0),
        "autovacuum_vacuum_cost_delay"
        | "autovacuum_vacuum_scale_factor"
        | "autovacuum_vacuum_insert_scale_factor"
        | "autovacuum_analyze_scale_factor" => (b'r', 0.0, 100.0),
        "vacuum_max_eager_freeze_failure_rate" => (b'r', 0.0, 1.0),
        _ => return None,
    })
}

/// `transformRelOptions` + `heap_reloptions(validate)`: the new
/// `reloptions` items from the old ones and SET (or RESET) `defs`.
pub(crate) fn reloptions(
    old: &[String],
    defs: &[ast::DefElem],
    reset: bool,
) -> Result<Vec<String>> {
    check_namespaces(defs)?;
    let main: Vec<_> = (defs.iter())
        .filter(|d| d.defnamespace.is_none())
        .cloned()
        .collect();
    reloptions_for(old, &main, reset, &heap_option)
}

/// transformRelOptions' `validnsps` check for a table: only `toast`.
fn check_namespaces(defs: &[ast::DefElem]) -> Result<()> {
    match defs
        .iter()
        .filter_map(|d| d.defnamespace.as_deref())
        .find(|n| *n != "toast")
    {
        Some(n) => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "unrecognized parameter namespace \"%s\"", n
        )),
        None => Ok(()),
    }
}

/// The `toast.` options of a table's `defs` merged into the TOAST table's
/// `old` reloptions (`transformRelOptions` with namespace `toast`, then
/// `heap_reloptions` for `RELKIND_TOASTVALUE`).
pub(crate) fn toast_reloptions(
    old: &[String],
    defs: &[ast::DefElem],
    reset: bool,
) -> Result<Vec<String>> {
    check_namespaces(defs)?;
    let toast: Vec<_> = (defs.iter())
        .filter(|d| d.defnamespace.is_some())
        .map(|d| ast::DefElem {
            defnamespace: None,
            ..d.clone()
        })
        .collect();
    reloptions_for(old, &toast, reset, &|n| {
        heap_option(n).filter(|_| {
            !matches!(
                n,
                "fillfactor"
                    | "user_catalog_table"
                    | "toast_tuple_target"
                    | "parallel_workers"
                    | "autovacuum_parallel_workers"
                    | "autovacuum_analyze_threshold"
                    | "autovacuum_analyze_scale_factor"
                    | "log_autoanalyze_min_duration"
            )
        })
    })
}

/// [`reloptions`] for CREATE TABLE and CREATE TABLE AS (`acceptOidsOff`):
/// `oids = false` is accepted and skipped, `oids = true` is an error.
pub(crate) fn reloptions_create(defs: &[ast::DefElem]) -> Result<Vec<String>> {
    let mut rest = Vec::new();
    for d in defs {
        if d.defnamespace.is_none() && d.defname == "oids" {
            if crate::basetype::def_get_boolean(d)? {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "tables declared WITH OIDS are not supported"
                ));
            }
        } else {
            rest.push(d.clone());
        }
    }
    reloptions(&[], &rest, false)
}

/// What a relation kind knows of an option name: (kind, bounds).
pub(crate) type OptionKind = dyn Fn(&str) -> Option<(u8, f64, f64)>;

/// [`reloptions`] for the options `kind` knows (kind, bounds).
pub(crate) fn reloptions_for(
    old: &[String],
    defs: &[ast::DefElem],
    reset: bool,
    kind: &OptionKind,
) -> Result<Vec<String>> {
    let mut out: Vec<String> = (old.iter())
        .filter(|o| {
            let n = o.split('=').next().unwrap_or_default();
            !defs
                .iter()
                .any(|d| d.defname == n && d.defnamespace.is_none())
        })
        .cloned()
        .collect();
    for d in defs {
        if let Some(ns) = &d.defnamespace {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized parameter namespace \"%s\"", ns
            ));
        }
        if reset {
            if d.arg.is_some() {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "RESET must not include values for parameters"
                ));
            }
            continue;
        }
        if d.defname.contains('=') {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid option name \"%s\": must not contain \"=\"", &d.defname
            ));
        }
        let value = option_value(d);
        out.push(format!("{}={value}", d.defname));
    }
    for (k, o) in out.iter().enumerate() {
        let (name, value) = o.split_once('=').unwrap_or((o, ""));
        let Some((kind, lo, hi)) = kind(name) else {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "unrecognized parameter \"%s\"", name
            ));
        };
        // parseRelOptionsInternal
        if out[..k].iter().any(|p| p.split('=').next() == Some(name)) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "parameter \"%s\" specified more than once", name
            ));
        }
        match kind {
            b'b' if guc_bool(value).is_none() => {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid value for boolean option \"%s\": %s", name, value
                ));
            }
            b'i' => {
                // parse_int: a fraction rounds (rint)
                let v = value.trim().parse::<i64>().ok().or_else(|| {
                    let f = value.trim().parse::<f64>().ok()?;
                    (f.abs() < 2147483648.0).then(|| f.round_ties_even() as i64)
                });
                let Some(v) = v else {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid value for integer option \"%s\": %s", name, value
                    ));
                };
                if (v as f64) < lo || (v as f64) > hi {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "value %s out of bounds for option \"%s\"", value, name
                    )
                    .detail(
                        "Valid values are between \"%d\" and \"%d\".",
                        errors::args![lo as i64, hi as i64],
                    ));
                }
            }
            b'r' => {
                let Ok(v) = value.trim().parse::<f64>() else {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid value for floating point option \"%s\": %s", name, value
                    ));
                };
                if v < lo || v > hi {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "value %s out of bounds for option \"%s\"", value, name
                    )
                    .detail(
                        "Valid values are between \"%f\" and \"%f\".",
                        errors::args![lo, hi],
                    ));
                }
            }
            // ponytail: the only enum option so far is GiST's buffering
            // StdRdOptIndexCleanupValues also has the boolean spellings
            b'e' if !["on", "off", "auto"]
                .iter()
                .chain(if name == "vacuum_index_cleanup" {
                    &["true", "false", "yes", "no", "1", "0"][..]
                } else {
                    &[]
                })
                .any(|v| v.eq_ignore_ascii_case(value)) =>
            {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid value for enum option \"%s\": %s", name, value
                )
                .detail("Valid values are \"on\", \"off\", and \"auto\".", vec![]));
            }
            _ => {}
        }
    }
    Ok(out)
}

/// `parse_bool`.
pub fn guc_bool(v: &str) -> Option<bool> {
    let v = v.to_ascii_lowercase();
    match v.as_str() {
        "t" | "tr" | "tru" | "true" | "y" | "ye" | "yes" | "on" | "1" => Some(true),
        "f" | "fa" | "fal" | "fals" | "false" | "n" | "no" | "of" | "off" | "0" => Some(false),
        _ => None,
    }
}

/// `transformColumnDefinition` + `transformColumnType` for one column:
/// the catalog column (without the default's text) and the cooked
/// default.
/// `GetColumnDefCollation`: the `COLLATE` clause, else `default_coll`, else
/// the type's collation. `positioned`: errors point at the clause (upstream
/// passes a NULL ParseState from ALTER COLUMN TYPE).
pub(crate) fn get_column_def_collation(
    cx: &Cx,
    col: &ast::ColumnDef,
    default_coll: Option<Oid>,
    typid: Oid,
    positioned: bool,
) -> Result<Oid> {
    let typcoll = cx.cat.typ(typid).map_or(0, |t| t.typcollation);
    let mut loc = col.location;
    let coll = match &col.coll_clause {
        Some(c) => {
            loc = c.location;
            crate::indexcmds::collation_oid(cx.cat, cx.sp, &c.collname)
                .map_err(|e| if positioned { cx.pos(e, loc) } else { e })?
        }
        None => default_coll.unwrap_or(typcoll),
    };
    if coll != 0 && typcoll == 0 {
        let e = error!(
            sqlstate::DATATYPE_MISMATCH,
            "collations are not supported by type %s",
            cx.format_type(typid)
        );
        return Err(if positioned { cx.pos(e, loc) } else { e });
    }
    Ok(coll)
}

pub(crate) fn column_def(
    ps: &mut ParseState,
    col: &ast::ColumnDef,
    relname: &str,
    alter: bool,
) -> Result<(ColumnDef, Option<Expr>)> {
    let (typid, typmod) = ps.typename_type_id_and_mod(&col.type_name)?;
    let collation = get_column_def_collation(ps.cx, col, None, typid, true)?;
    let (mut not_null, mut nullable, mut saw_default) = (false, false, false);
    let mut generated = 0u8;
    let mut not_null_name: Option<String> = None;
    let mut nn_no_inherit = false;
    let folded = crate::constraints::constraint_attrs(ps.cx, &col.constraints)?;
    for c in &folded {
        let conflict = || {
            ps.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "conflicting NULL/NOT NULL declarations for column \"%s\" of table \"%s\"",
                    &col.colname,
                    relname
                ),
                c.location,
            )
        };
        match c.contype {
            ConstrType::Null => {
                if not_null {
                    return Err(conflict());
                }
                nullable = true;
            }
            // matches parser/parse_utilcmd.c transformColumnDefinition
            ConstrType::NotNull => {
                if nullable {
                    return Err(conflict());
                }
                let no_inh = || {
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "conflicting NO INHERIT declarations for not-null constraints on column \"%s\"",
                        &col.colname
                    )
                };
                if c.is_no_inherit && folded.iter().any(|k| k.contype == ConstrType::Primary) {
                    return Err(no_inh());
                }
                if not_null {
                    if let (Some(a), Some(b)) = (&not_null_name, &c.conname)
                        && a != b
                    {
                        return Err(error!(
                            sqlstate::INTERNAL_ERROR,
                            "conflicting not-null constraint names \"%s\" and \"%s\"", a, b
                        ));
                    }
                    if nn_no_inherit != c.is_no_inherit {
                        return Err(no_inh());
                    }
                    if not_null_name.is_none() {
                        not_null_name = c.conname.clone();
                    }
                } else {
                    not_null = true;
                    not_null_name = c.conname.clone();
                    nn_no_inherit = c.is_no_inherit;
                }
            }
            ConstrType::Default => {
                if saw_default {
                    return Err(ps.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "multiple default values specified for column \"%s\" of table \"%s\"",
                            &col.colname,
                            relname
                        ),
                        c.location,
                    ));
                }
                saw_default = true;
            }
            ConstrType::Generated => {
                if generated != 0 {
                    return Err(ps.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "multiple generation clauses specified for column \"%s\" of table \"%s\"",
                            &col.colname,
                            relname
                        ),
                        c.location,
                    ));
                }
                generated = c.generated_kind;
            }
            // CHECK, PRIMARY KEY and UNIQUE are the caller's (after the table
            // exists); the folded ATTR clauses are gone.
            ConstrType::Check | ConstrType::Primary | ConstrType::Unique | ConstrType::Foreign => {}
            _ => return Err(ps.pos(not_supported("this column constraint"), c.location)),
        }
        if saw_default && generated != 0 {
            return Err(ps.pos(
                error!(
                    sqlstate::SYNTAX_ERROR,
                    "both default and generation expression specified for column \"%s\" of table \"%s\"",
                    &col.colname,
                    relname
                ),
                c.location,
            ));
        }
    }
    if generated == b'v' {
        crate::generated::check_virtual_type(ps.cx.cat, &col.colname, typid)?;
    }
    let mut default = None;
    for c in &col.constraints {
        if c.contype == ConstrType::Default
            && let Some(raw) = &c.raw_expr
        {
            default = cook_default(ps, raw, &col.colname, typid, typmod).map_err(|mut e| {
                // ALTER TABLE cooks without the query text.
                if alter {
                    e.position = None;
                }
                e
            })?;
        }
    }
    let compression = match &col.compression {
        Some(m) => {
            crate::tablecmds::altertable::attribute_compression(ps.cx.cat, ps.cx.sp, typid, m)?
        }
        None => 0,
    };
    let storage = match &col.storage_name {
        Some(s) => crate::tablecmds::altertable::attribute_storage(ps.cx.cat, ps.cx.sp, typid, s)?,
        None => 0,
    };
    Ok((
        ColumnDef {
            name: col.colname.clone(),
            typid,
            typmod,
            ndims: col.type_name.array_bounds.len() as i16,
            collation: Some(collation),
            not_null,
            not_null_name,
            default_deps: Vec::new(),
            generated,
            default: None,
            inhcount: 0,
            is_local: true,
            compression,
            storage: 0,
            storage_clause: storage,
        },
        default,
    ))
}

fn create_table(
    cx: &Cx,
    stmt: &ast::CreateStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    if crate::seqcmds::has_serial(stmt, false) {
        return crate::seqcmds::create_serial_table(cx, stmt, ctx, notices, b'r', None);
    }
    create_relation(cx, stmt, ctx, notices, b'r')
}

/// `DefineCompositeType`.
pub(crate) fn create_composite(
    cx: &Cx,
    ctx: &QueryCtx,
    c: &ast::CompositeTypeStmt,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let mut made = None;
    let (ns, _) = creation_namespace(cx, ctx, &c.typevar, &mut made)
        .map_err(|e| cx.pos(e, c.typevar.location))?;
    if let Some(t) = cx.cat.typ_by_name(&c.typevar.relname, ns) {
        let _ = t;
        // an automatic array type of that name is renamed instead
        if let Some(moved) = crate::typecmds::make_room(cx.cat, ctx, &c.typevar.relname, ns)? {
            let cx2 = Cx {
                cat: &moved,
                sp: cx.sp,
                dt: cx.dt,
                sql: cx.sql,
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
            };
            let stmt = composite_stmt(c);
            let r = create_relation(&cx2, &stmt, ctx, notices, b'c')?;
            return Ok(r);
        }
        return Err(error!(
            sqlstate::DUPLICATE_OBJECT,
            "type \"%s\" already exists", &c.typevar.relname
        ));
    }
    create_relation(cx, &composite_stmt(c), ctx, notices, b'c')
}

/// The CREATE TABLE `DefineCompositeType` makes of `c`.
fn composite_stmt(c: &ast::CompositeTypeStmt) -> ast::CreateStmt {
    ast::CreateStmt {
        relation: c.typevar.clone(),
        // stock reports errors in a composite type's columns without a position
        table_elts: c
            .coldeflist
            .iter()
            .cloned()
            .map(|mut col| {
                col.type_name.location = -1;
                TableElt::ColumnDef(col)
            })
            .collect(),
        inh_relations: Vec::new(),
        if_not_exists: false,
        partbound: None,
        partspec: None,
        of_typename: None,
        options: Vec::new(),
        oncommit: OnCommitAction::Noop,
        tablespacename: None,
        access_method: None,
    }
}

/// `DefineRelation` for relkind `kind`: `r`, or `c` (a composite type).
pub(crate) fn create_relation(
    cx: &Cx,
    stmt: &ast::CreateStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    kind: u8,
) -> Result<Option<CatalogSnapshot>> {
    create_relation_ext(cx, stmt, ctx, notices, kind, None)
}

/// [`create_relation`], and for a foreign table (`foreign`, kind `f`) the
/// `CreateForeignTable` that follows `DefineRelation`.
pub(crate) fn create_relation_ext(
    cx: &Cx,
    stmt: &ast::CreateStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    kind: u8,
    foreign: Option<&ast::CreateForeignTableStmt>,
) -> Result<Option<CatalogSnapshot>> {
    if foreign.is_some() {
        crate::foreigncmds::check_foreign_table_elts(cx, stmt)?;
    }
    let rv = &stmt.relation;
    // transformCreateStmt: the namespace (perhaps making the temp one),
    // then IF NOT EXISTS.
    let mut made = None;
    let (namespace, persistence) =
        creation_namespace(cx, ctx, rv, &mut made).map_err(|e| cx.pos(e, rv.location))?;
    // matches src/backend/catalog/heap.c heap_create
    if namespace == catalog::PG_CATALOG_NAMESPACE
        && kind != b'c'
        && !ctx.guc.guc().bool("allow_system_table_mods")
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to create \"%s.%s\"", "pg_catalog", &rv.relname
        )
        .detail(
            "System catalog modifications are currently disallowed.",
            errors::args![],
        ));
    }
    // matches src/backend/commands/tablecmds.c DefineRelation
    if persistence == b't' && ctx.session.in_security_restricted() {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "cannot create temporary table within security-restricted operation"
        ));
    }
    let cat = made.as_ref().unwrap_or(cx.cat);
    if stmt.if_not_exists
        && let Some(r) = cat.rel_by_name(&rv.relname, namespace)
    {
        crate::extension::check_membership_in_current_extension(cx, ctx, (1259, r.oid, 0))?;
        notices.push(report!(
            Notice,
            sqlstate::DUPLICATE_TABLE,
            "relation \"%s\" already exists, skipping",
            &rv.relname
        ));
        return Ok(made);
    }
    let mut ps = ParseState::new(cx);
    let mut columns = Vec::new();
    let mut raw_default_deps: Vec<Vec<(Oid, Oid, i32)>> = Vec::new();
    let mut late_defaults: Vec<(String, &ast::Node)> = Vec::new();
    let mut tcons = crate::constraints::TableConstraints::default();
    // A partition's `col WITH OPTIONS ...` (MergeAttributes' saved_columns).
    let mut part_opts: Vec<&ast::ColumnDef> = Vec::new();
    let mut likes: Vec<crate::likeclause::Like> = Vec::new();
    let kind = if stmt.partspec.is_some() { b'p' } else { kind };
    if kind == b'p' && !stmt.inh_relations.is_empty() && stmt.partbound.is_none() {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot create partitioned table as inheritance child"
        ));
    }
    if kind == b'p' && rv.relpersistence == b'u' {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "partitioned tables cannot be unlogged"
        ));
    }
    // transformOfType: the type's columns come first.
    let mut of_type = 0;
    if let Some(tn) = &stmt.of_typename {
        of_type = ps.typename_type_id_and_mod(tn)?.0;
        crate::tablecmds::check_of_type(cx, cat, of_type)?;
        crate::aclchk::check_type_usage(ctx, cat, of_type)?;
        let typ = cat.typ(of_type).unwrap();
        for a in cat.attributes(typ.typrelid) {
            if a.attnum > 0 && !a.attisdropped {
                columns.push(ColumnDef {
                    name: a.attname.clone(),
                    typid: a.atttypid,
                    typmod: a.atttypmod,
                    ndims: 0,
                    collation: Some(a.attcollation),
                    not_null: false,
                    not_null_name: None,
                    default_deps: Vec::new(),
                    generated: 0,
                    default: None,
                    inhcount: 0,
                    is_local: true,
                    compression: 0,
                    storage: 0,
                    storage_clause: 0,
                });
            }
        }
    }
    for elt in &stmt.table_elts {
        let col = match elt {
            TableElt::ColumnDef(c)
                if (stmt.partbound.is_some() || of_type != 0) && c.type_name.names.is_empty() =>
            {
                if of_type != 0 {
                    for k in &c.constraints {
                        let what = match k.contype {
                            ConstrType::Identity => "identity",
                            ConstrType::Generated => "generated",
                            _ => continue,
                        };
                        return Err(error!(
                            sqlstate::FEATURE_NOT_SUPPORTED,
                            "%s columns are not supported on typed tables", what
                        ));
                    }
                }
                let folded = crate::constraints::constraint_attrs(cx, &c.constraints)?;
                crate::constraints::collect_column(cx, &c.colname, &folded, &mut tcons)?;
                part_opts.push(c);
                continue;
            }
            TableElt::ColumnDef(c) => c,
            TableElt::Constraint(c) => {
                if !matches!(kind, b'r' | b'p' | b'f') {
                    return Err(ps.pos(not_supported("table constraints"), c.location));
                }
                crate::constraints::collect_table(cx, c, &mut tcons)?;
                continue;
            }
            TableElt::TableLikeClause(l) => {
                let like = crate::likeclause::transform(cx, ctx, l, foreign.is_some())?;
                columns.extend(like.columns.iter().cloned());
                likes.push(like);
                continue;
            }
        };
        let folded = crate::constraints::constraint_attrs(cx, &col.constraints)?;
        crate::constraints::collect_column(cx, &col.colname, &folded, &mut tcons)?;
        let (mut c, default) = match column_def(&mut ps, col, &rv.relname, false) {
            // A default naming the table's own rowtype can only be cooked
            // once the table exists (heap_create_with_catalog makes the
            // type first): retry without it, cook it below.
            Err(e)
                if e.code == sqlstate::UNDEFINED_OBJECT
                    && col
                        .constraints
                        .iter()
                        .any(|k| k.contype == ConstrType::Default) =>
            {
                let mut bare = col.clone();
                bare.constraints
                    .retain(|k| k.contype != ConstrType::Default);
                let r = column_def(&mut ps, &bare, &rv.relname, false).map_err(|_| e)?;
                late_defaults.extend(
                    col.constraints
                        .iter()
                        .filter(|k| k.contype == ConstrType::Default)
                        .filter_map(|k| k.raw_expr.as_ref())
                        .map(|raw| (col.colname.clone(), raw)),
                );
                r
            }
            r => r?,
        };
        c.default_deps = match &default {
            Some(e) => expr_references(cx.cat, e)?,
            None => Vec::new(),
        };
        raw_default_deps.push(c.default_deps.clone());
        c.default = default.as_ref().map(node_to_string);
        columns.push(c);
    }
    // DefineRelation
    check_on_commit(stmt.oncommit, persistence)?;
    let options = reloptions_create(&stmt.options)?;
    // partitioned_table_reloptions
    if kind == b'p' && !options.is_empty() {
        return Err(error!(
            sqlstate::WRONG_OBJECT_TYPE,
            "cannot specify storage parameters for a partitioned table"
        )
        .hint(
            "Specify storage parameters for its leaf partitions instead.",
            vec![],
        ));
    }
    let mut m = crate::inherit::merge_attributes(
        cx,
        ctx,
        &stmt.inh_relations,
        columns,
        persistence,
        stmt.partbound.is_some(),
    )?;
    // a partition without TABLESPACE goes where its parent is
    let parent_spc = (stmt.partbound.is_some())
        .then(|| m.parents.first().and_then(|&p| cx.cat.rel(p)))
        .flatten()
        .map(|p| p.reltablespace);
    let tablespace = if kind == b'f' {
        0
    } else {
        relation_tablespace_for(
            cx,
            ctx,
            stmt.tablespacename.as_deref(),
            persistence,
            kind == b'p',
            parent_spc,
            true,
        )?
    };
    // MergeAttributes: a partition's column options.
    for (i, o) in part_opts.iter().enumerate() {
        if part_opts[i + 1..].iter().any(|r| r.colname == o.colname) {
            return Err(error!(
                sqlstate::DUPLICATE_COLUMN,
                "column \"%s\" specified more than once", &o.colname
            ));
        }
    }
    let mut part_gens: Vec<(String, &ast::Node)> = Vec::new();
    for o in part_opts {
        let Some(c) = m.columns.iter_mut().find(|c| c.name == o.colname) else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" does not exist", &o.colname
            ));
        };
        for k in &o.constraints {
            match k.contype {
                ConstrType::NotNull => c.not_null = true,
                ConstrType::Generated => {
                    // same rules as MergeChildAttribute: generated-ness
                    // has to match the parent's
                    if c.generated == 0 {
                        return Err(error!(
                            sqlstate::INVALID_COLUMN_DEFINITION,
                            "child column \"%s\" specifies generation expression", &c.name
                        )
                        .hint(
                            "A child table column cannot be generated unless its parent column is.",
                            vec![],
                        ));
                    }
                    if k.generated_kind != c.generated {
                        let kind = |g| if g == b's' { "STORED" } else { "VIRTUAL" };
                        return Err(error!(
                            sqlstate::INVALID_COLUMN_DEFINITION,
                            "column \"%s\" inherits from generated column of different kind",
                            &c.name
                        )
                        .detail(
                            "Parent column is %s, child column is %s.",
                            errors::args![kind(c.generated), kind(k.generated_kind)],
                        ));
                    }
                    if let Some(raw) = &k.raw_expr {
                        part_gens.push((c.name.clone(), raw));
                        m.gen_exprs.retain(|g| g.0 != c.name);
                    }
                }
                ConstrType::Default => {
                    if c.generated != 0 {
                        return Err(error!(
                            sqlstate::INVALID_COLUMN_DEFINITION,
                            "column \"%s\" inherits from generated column but specifies default",
                            &c.name
                        ));
                    }
                    if let Some(raw) = &k.raw_expr {
                        let d = cook_default(&mut ps, raw, &c.name, c.typid, c.typmod)?;
                        c.default_deps = match &d {
                            Some(e) => expr_references(cx.cat, e)?,
                            None => Vec::new(),
                        };
                        raw_default_deps.push(c.default_deps.clone());
                        c.default = d.as_ref().map(node_to_string);
                    }
                }
                _ => {}
            }
        }
    }
    let mut noinh = not_null_constraints(stmt, &mut m, &tcons.not_nulls, kind)?;
    // transformTableLikeClause: a NO INHERIT NOT NULL is copied as such.
    for l in &likes {
        for col in &l.noinherit_nn {
            if kind == b'p' {
                return Err(error!(
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "not-null constraints on partitioned tables cannot be NO INHERIT"
                ));
            }
            if !noinh.contains(col) {
                noinh.push(col.clone());
            }
        }
    }
    // transformIndexConstraints: PRIMARY KEY columns are NOT NULL.
    let table_rv = ast::RangeVar {
        catalogname: None,
        schemaname: cat.namespace(namespace).map(|n| n.nspname.clone()),
        relname: rv.relname.clone(),
        inh: false,
        relpersistence: persistence,
        alias: None,
        location: -1,
    };
    let colnames: Vec<String> = m.columns.iter().map(|c| c.name.clone()).collect();
    let (ix_stmts, pk_cols) =
        crate::constraints::create_index_stmts(cx, &tcons.index_cons, &table_rv, &colnames)?;
    for c in m.columns.iter_mut().filter(|c| pk_cols.contains(&c.name)) {
        if noinh.contains(&c.name) {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "conflicting NO INHERIT declaration for not-null constraint on column \"%s\"",
                &c.name
            ));
        }
        c.not_null = true;
    }
    // BuildDescForRelation: USAGE on every column's type
    for c in &m.columns {
        crate::opcmds::check_type_usage(cx, ctx, c.typid)?;
    }
    // AddRelationNewConstraints: and on the types the new defaults use
    for d in &raw_default_deps {
        crate::aclchk::check_usage_on_types(ctx, cx.cat, d)?;
    }
    let inh_checks = std::mem::take(&mut m.checks);
    let inh_gens = std::mem::take(&mut m.gen_exprs);
    let parent = stmt.partbound.as_ref().and(m.parents.first().copied());
    let am = relation_am(cat, ctx, stmt.access_method.as_deref(), kind, parent)?;
    let def = CreateTable {
        name: rv.relname.clone(),
        namespace,
        owner: ctx.role,
        columns: m.columns,
        persistence,
        options,
        toast_options: toast_reloptions(&[], &stmt.options, false)?,
        tablespace,
        parents: m.parents,
        inherited_not_nulls: m.not_nulls,
        reserved_constraint_names: tcons
            .checks
            .iter()
            .filter_map(|c| c.conname.clone())
            .collect(),
        kind,
        am,
        allow_anyarray: ctx.guc.guc().bool("allow_system_table_mods"),
    };
    let (relid, mut snap) = cat.create_table(ctx.xact, &def)?;
    if of_type != 0 {
        ctx.xact.command_counter_increment()?;
        snap = snap.set_reloftype(ctx.xact, relid, of_type)?;
    }
    for col in &noinh {
        let attnum = snap.attribute_by_name(relid, col).map_or(0, |a| a.attnum);
        if let Some(con) = snap.not_null_constraint(relid, attnum).map(|c| c.oid) {
            ctx.xact.command_counter_increment()?;
            snap = snap.set_constraint_state(ctx.xact, con, (true, 0, true), false)?;
        }
    }
    for (name, raw) in &late_defaults {
        ctx.xact.command_counter_increment()?;
        let a = snap.attribute_by_name(relid, name).unwrap().clone();
        let pcx = Cx {
            cat: &snap,
            sp: cx.sp,
            sql: cx.sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
            dt: cx.dt,
        };
        let mut ps = ParseState::new(&pcx);
        if let Some(e) = cook_default(&mut ps, raw, name, a.atttypid, a.atttypmod)? {
            let deps = expr_references(&snap, &e)?;
            snap = snap.set_default_gen(
                ctx.xact,
                relid,
                a.attnum,
                Some((&node_to_string(&e), &deps)),
                0,
            )?;
        }
    }
    // The generation expressions need the table to exist.
    let mut own_gen: Vec<(String, &ast::Node)> = stmt
        .table_elts
        .iter()
        .filter_map(|e| match e {
            TableElt::ColumnDef(c) if !c.type_name.names.is_empty() => {
                crate::generated::raw_expr(c).map(|r| (c.colname.clone(), r))
            }
            _ => None,
        })
        .collect();
    own_gen.extend(part_gens);
    let copied_gen: Vec<_> = likes.iter().flat_map(|l| l.gens.iter().cloned()).collect();
    if !own_gen.is_empty() || !copied_gen.is_empty() || !inh_gens.is_empty() {
        ctx.xact.command_counter_increment()?;
        snap = crate::generated::store_new(cx, ctx, snap, relid, &own_gen, &copied_gen, &inh_gens)?;
    }
    if stmt.partbound.is_some() || stmt.partspec.is_some() {
        ctx.xact.command_counter_increment()?;
        snap = crate::partcmds::define_partitioning(cx, ctx, stmt, snap, relid)?;
    }
    if matches!(kind, b'r' | b'p' | b'f') {
        // DefineRelation: the inherited CHECKs, the table's own, then the
        // indexes of PRIMARY KEY and UNIQUE constraints.
        ctx.xact.command_counter_increment()?;
        snap = crate::constraints::add_inherited_checks(ctx, snap, relid, inh_checks)?;
        // transformCheckConstraints: a new table's checks need no scan and
        // are valid (if enforced), whatever NOT VALID said
        let mut owned = tcons.checks.clone();
        if kind != b'f' {
            for c in &mut owned {
                c.skip_validation = true;
                c.initially_valid = c.is_enforced;
            }
        }
        let checks: Vec<&ast::Constraint> = owned.iter().collect();
        let pcx = Cx {
            cat: &snap,
            sp: cx.sp,
            sql: cx.sql,
            params: None,
            warnings: Default::default(),
            opened: Default::default(),
            dt: cx.dt,
        };
        snap =
            crate::constraints::add_new_checks(&pcx, ctx, relid, &checks, (true, true), false)?.0;
        for s in &ix_stmts {
            let pcx = Cx {
                cat: &snap,
                sp: cx.sp,
                sql: cx.sql,
                params: None,
                warnings: Default::default(),
                opened: Default::default(),
                dt: cx.dt,
            };
            if let Some(n) = crate::indexcmds::define_index(&pcx, s, ctx, notices, false)? {
                snap = n;
            }
        }
        // LIKE's CHECKs and indexes come after the table's own indexes and
        // before its foreign keys (a self-referential one may need them).
        for like in &likes {
            ctx.xact.command_counter_increment()?;
            snap = crate::likeclause::expand(cx, ctx, snap, relid, like, notices)?;
        }
        if !tcons.fkeys.is_empty() {
            ctx.xact.command_counter_increment()?;
            snap = crate::fkeys::add_create_table_fks(cx, ctx, snap, relid, &tcons.fkeys)?;
        }
        for like in &likes {
            crate::likeclause::comments(ctx, &snap, relid, like)?;
        }
    }
    if let Some(ft) = foreign {
        ctx.xact.command_counter_increment()?;
        snap = crate::foreigncmds::create_foreign_table(cx, ctx, snap, relid, ft)?;
    }
    register_on_commit(ctx, relid, stmt.oncommit)?;
    if kind != b'c' {
        tablecmds::note_created(ctx, relid)?;
    }
    Ok(Some(snap))
}

/// The table-level NOT NULL constraints of CREATE TABLE onto `m`'s columns,
/// with the checks of `AddRelationNotNullConstraints` (catalog/heap.c) and
/// `transformTableConstraint`; returns the columns whose NOT NULL is NO
/// INHERIT.
fn not_null_constraints(
    stmt: &ast::CreateStmt,
    m: &mut crate::inherit::Merged,
    table: &[ast::Constraint],
    kind: u8,
) -> Result<Vec<String>> {
    let part_err = || {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "not-null constraints on partitioned tables cannot be NO INHERIT"
        )
    };
    let mut noinh: Vec<String> = Vec::new();
    for e in &stmt.table_elts {
        if let TableElt::ColumnDef(c) = e
            && c.constraints
                .iter()
                .any(|k| k.contype == ConstrType::NotNull && k.is_no_inherit)
        {
            if kind == b'p' {
                return Err(part_err());
            }
            noinh.push(c.colname.clone());
        }
    }
    for nn in table {
        if kind == b'p' && nn.is_no_inherit {
            return Err(part_err());
        }
    }
    for nn in table {
        let name = nn.keys.first().cloned().unwrap_or_default();
        let Some(c) = m.columns.iter_mut().find(|c| c.name == name) else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist", &name, &stmt.relation.relname
            ));
        };
        if c.not_null {
            if noinh.contains(&name) != nn.is_no_inherit {
                return Err(error!(
                    sqlstate::SYNTAX_ERROR,
                    "conflicting NO INHERIT declaration for not-null constraint on column \"%s\"",
                    &name
                ));
            }
            match (&c.not_null_name, &nn.conname) {
                (None, Some(n)) => c.not_null_name = Some(n.clone()),
                (Some(a), Some(b)) if a != b => {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "conflicting not-null constraint names \"%s\" and \"%s\"", a, b
                    ));
                }
                _ => {}
            }
        } else {
            c.not_null = true;
            c.not_null_name = nn.conname.clone();
            if nn.is_no_inherit {
                noinh.push(name);
            }
        }
    }
    let mut given: Vec<&str> = Vec::new();
    for (i, c) in m.columns.iter().enumerate() {
        if !c.not_null {
            continue;
        }
        if noinh.contains(&c.name) && m.not_nulls.iter().any(|n| n.0 == i as i16 + 1) {
            return Err(error!(
                sqlstate::DATATYPE_MISMATCH,
                "cannot define not-null constraint with NO INHERIT on column \"%s\"", &c.name
            )
            .detail("The column has an inherited not-null constraint.", vec![]));
        }
        if let Some(n) = &c.not_null_name {
            if given.contains(&n.as_str()) {
                return Err(error!(
                    sqlstate::DUPLICATE_OBJECT,
                    "constraint \"%s\" for relation \"%s\" already exists",
                    n,
                    &stmt.relation.relname
                ));
            }
            given.push(n);
        }
    }
    Ok(noinh)
}

/// `get_table_am_oid` (amcmds.c `get_am_type_oid`).
pub(crate) fn table_am_oid(cat: &CatalogSnapshot, name: &str) -> Result<Oid> {
    let am = cat.am_by_name(name).ok_or_else(|| {
        error!(
            sqlstate::UNDEFINED_OBJECT,
            "access method \"%s\" does not exist", name
        )
    })?;
    if am.amtype != b't' {
        return Err(error!(
            sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
            "access method \"%s\" is not of type %s", &am.amname, "TABLE"
        ));
    }
    Ok(am.oid)
}

/// `DefineRelation`'s access method: the one named, else a partition's
/// parent's, else (relkinds with a table AM) default_table_access_method.
pub(crate) fn relation_am(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    name: Option<&str>,
    kind: u8,
    parent: Option<Oid>,
) -> Result<Oid> {
    if let Some(n) = name {
        return table_am_oid(cat, n);
    }
    let has_am = matches!(kind, b'r' | b'm');
    if !has_am && kind != b'p' {
        return Ok(0);
    }
    let am = parent.and_then(|p| cat.rel(p)).map_or(0, |r| r.relam);
    if has_am && am == 0 {
        let d = ctx.guc.guc().str("default_table_access_method").to_string();
        return table_am_oid(cat, &d);
    }
    Ok(am)
}

/// The tablespace for a new table (tablecmds.c `DefineRelation`,
/// tablespace.c `GetDefaultTablespace`): 0 for the database's default.
// ponytail: temp tables use the first usable temp_tablespaces entry, not stock's round robin.
pub(crate) fn relation_tablespace(
    cx: &Cx,
    ctx: &QueryCtx,
    name: Option<&str>,
    persistence: u8,
) -> Result<Oid> {
    relation_tablespace_for(cx, ctx, name, persistence, false, None, true)
}

/// [`relation_tablespace`] for a `partitioned` relation, which may not name
/// the default tablespace, and `parent_spc`, a partition's parent's
/// `reltablespace` (used when `name` is absent and it is not 0).
pub(crate) fn relation_tablespace_for(
    cx: &Cx,
    ctx: &QueryCtx,
    name: Option<&str>,
    persistence: u8,
    partitioned: bool,
    parent_spc: Option<Oid>,
    check_rights: bool,
) -> Result<Oid> {
    let db_spc = cx.cat.db.tablespace;
    let no_default = || {
        error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot specify default tablespace for partitioned relations"
        )
    };
    let by_oid = |o: Oid| cx.cat.tablespace_by_oid(ctx.xact, o);
    let mut found = match name {
        Some(n) => {
            let t = cx.cat.tablespace_by_name(ctx.xact, n)?.ok_or_else(|| {
                error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "tablespace \"%s\" does not exist", n
                )
            })?;
            if partitioned && t.oid == db_spc {
                return Err(no_default());
            }
            Some(t)
        }
        None => match parent_spc.filter(|&o| o != 0) {
            Some(o) => by_oid(o)?,
            None => None,
        },
    };
    if found.is_none() && persistence == b't' {
        // PrepareTempTablespaces + GetNextTempTableSpace
        let names = ctx.guc.guc().str("temp_tablespaces").to_string();
        for n in guc::split_identifier_string(&names, b',', ctx.guc.guc().str("server_encoding"))
            .unwrap_or_default()
        {
            if n.is_empty() {
                return Ok(0);
            }
            let Some(t) = cx.cat.tablespace_by_name(ctx.xact, &n)? else {
                continue;
            };
            if t.oid == db_spc {
                return Ok(0);
            }
            if cx.cat.tablespace_create_ok(&t, ctx.role) {
                return Ok(t.oid);
            }
        }
    }
    if found.is_none() && persistence != b't' {
        let d = ctx.guc.guc().get("default_tablespace").unwrap_or_default();
        if !d.is_empty() {
            found = cx.cat.tablespace_by_name(ctx.xact, &d)?;
            if partitioned && found.as_ref().is_some_and(|t| t.oid == db_spc) {
                return Err(no_default());
            }
        }
    }
    let Some(t) = found else { return Ok(0) };
    if t.oid == db_spc {
        return Ok(0);
    }
    if check_rights && !cx.cat.tablespace_create_ok(&t, ctx.role) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for tablespace %s", &t.spcname
        ));
    }
    if t.oid == storage::smgr::GLOBAL_TABLESPACE {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "only shared relations can be placed in pg_global tablespace"
        ));
    }
    Ok(t.oid)
}

/// `cookDefault`. `None` for a NULL constant, which is no default at all
/// (`AddRelationNewConstraints` skips it).
pub(crate) fn cook_default(
    ps: &mut ParseState,
    raw: &ast::Node,
    col: &str,
    typid: u32,
    typmod: i32,
) -> Result<Option<Expr>> {
    let e = ps.with_kind(crate::analyze::ExprKind::ColumnDefault, |ps| {
        ps.transform_expr(raw)
    })?;
    let t = e.typ();
    let cooked = ps.cx.coerce_to_target_type(
        e,
        t,
        typid,
        typmod,
        crate::analyze::CoercionContext::Assignment,
        ast::CoercionForm::ImplicitCast,
        -1,
    )?;
    match cooked {
        // No position: cookDefault reports it without one.
        None => Err(error!(
            sqlstate::DATATYPE_MISMATCH,
            "column \"%s\" is of type %s but default expression is of type %s",
            col,
            ps.cx.format_type(typid),
            ps.cx.format_type(if t == 0 { UNKNOWN } else { t })
        )
        .hint("You will need to rewrite or cast the expression.", vec![])),
        Some(Expr::Const(c)) if c.value.is_none() => Ok(None),
        Some(mut e) => {
            assign_expr_collations(ps.cx.cat, &mut e);
            Ok(Some(e))
        }
    }
}

/// `find_expr_references_walker` + `eliminate_duplicate_dependencies`
/// (dependency.c) for an expression without Vars: the objects it uses,
/// `(classid, objid, objsubid)`, sorted.
pub(crate) fn expr_references(cat: &CatalogSnapshot, e: &Expr) -> Result<Vec<(Oid, Oid, i32)>> {
    const PG_TYPE: Oid = 1247;
    const PG_PROC: Oid = 1255;
    const PG_CLASS: Oid = 1259;
    const PG_NAMESPACE: Oid = 2615;
    const PG_OPERATOR: Oid = 2617;
    const PG_COLLATION: Oid = 3456;
    const DEFAULT_COLLATION_OID: Oid = 100;
    fn walk(cat: &CatalogSnapshot, e: &Expr, out: &mut Vec<(Oid, Oid, i32)>) -> Result<()> {
        let mut add = |class, obj| out.push((class, obj, 0));
        let mut typ_coll = |t: Oid, c: Oid| {
            add(PG_TYPE, t);
            if c != 0 && c != DEFAULT_COLLATION_OID {
                add(PG_COLLATION, c);
            }
        };
        match e {
            Expr::Const(c) => {
                typ_coll(c.consttype, c.constcollid);
                if let Some(types::Datum::ByVal(w)) = &c.value {
                    let o = *w as Oid;
                    let found = match c.consttype {
                        24 | 2202 => cat.proc(o).map(|_| PG_PROC),
                        2203 | 2204 => cat.oper(o).map(|_| PG_OPERATOR),
                        2205 => cat.rel(o).map(|_| PG_CLASS),
                        2206 => cat.typ(o).map(|_| PG_TYPE),
                        4191 => cat.collation(o).map(|_| PG_COLLATION),
                        4089 => cat.namespace(o).map(|_| PG_NAMESPACE),
                        // ponytail: regconfig/regdictionary constants record no
                        // dependency (the text search catalogs aren't loaded).
                        4096 | 6490 => {
                            let t = if c.consttype == 4096 {
                                "regrole"
                            } else {
                                "regdatabase"
                            };
                            return Err(error!(
                                sqlstate::FEATURE_NOT_SUPPORTED,
                                "constant of the type %s cannot be used here", t
                            ));
                        }
                        _ => None,
                    };
                    if let Some(class) = found {
                        out.push((class, o, 0));
                    }
                }
            }
            Expr::Func(f) => add(PG_PROC, f.funcid),
            Expr::Op(o) => add(PG_OPERATOR, o.opno),
            Expr::ScalarArrayOp(o) => add(PG_OPERATOR, o.opno),
            Expr::Relabel(r) => typ_coll(r.resulttype, r.resultcollid),
            Expr::CoerceViaIO(r) => typ_coll(r.resulttype, r.resultcollid),
            Expr::ConvertRowtype(r) => add(PG_TYPE, r.resulttype),
            Expr::ArrayCoerce(r) => typ_coll(r.resulttype, r.resultcollid),
            Expr::CoerceToDomain(d) => add(PG_TYPE, d.resulttype),
            // an implicit RowExpr of a row type is an expanded whole-row Var,
            // which records no type dependency upstream
            Expr::Row(r) if r.row_format == parser::ast::CoercionForm::ImplicitCast => {}
            Expr::Row(r) => add(PG_TYPE, r.row_typeid),
            Expr::Param(p) => typ_coll(p.paramtype, p.paramcollid),
            // the named column, else (no row type) the result type
            Expr::FieldSelect(f) => {
                let rel = cat
                    .typ(cat.base_type(f.arg.typ()))
                    .map_or(0, |t| t.typrelid);
                if rel != 0 {
                    out.push((PG_CLASS, rel, f.fieldnum as i32));
                } else {
                    out.push((PG_TYPE, f.resulttype, 0));
                }
                if f.resultcollid != 0 && f.resultcollid != DEFAULT_COLLATION_OID {
                    out.push((PG_COLLATION, f.resultcollid, 0));
                }
            }
            Expr::NextValue(n) => add(PG_CLASS, n.seqid),
            Expr::Collate(c) => add(PG_COLLATION, c.coll_oid),
            _ => {}
        }
        for c in e.children() {
            walk(cat, c, out)?;
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(cat, e, &mut out)?;
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// `DropErrorMsgWrongType`'s hints, by the relkind found.
pub(crate) fn wrong_kind_hint(relkind: u8) -> Option<&'static str> {
    Some(match relkind {
        b'S' => "Use DROP SEQUENCE to remove a sequence.",
        b'v' => "Use DROP VIEW to remove a view.",
        b'm' => "Use DROP MATERIALIZED VIEW to remove a materialized view.",
        b'i' | b'I' => "Use DROP INDEX to remove an index.",
        b'c' => "Use DROP TYPE to remove a type.",
        b'f' => "Use DROP FOREIGN TABLE to remove a foreign table.",
        b'r' | b'p' => "Use DROP TABLE to remove a table.",
        _ => return None,
    })
}

/// `RemoveRelations` for DROP TABLE: look every name up, then drop them.
fn drop_table(
    cx: &Cx,
    stmt: &ast::DropStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let cat = cx.cat;
    let view = stmt.remove_type == ObjectType::View;
    let mview = stmt.remove_type == ObjectType::Matview;
    let ftable = stmt.remove_type == ObjectType::ForeignTable;
    let mut relids = Vec::new();
    for obj in &stmt.objects {
        // DROP TABLE objects are name lists (List of String).
        let ast::Node::List(names) = obj else {
            return Err(not_supported("this DROP target"));
        };
        let names: Vec<&str> = names
            .iter()
            .filter_map(|n| match n {
                ast::Node::String(s) => Some(s.as_str()),
                _ => None,
            })
            .collect();
        let (schema, relname) = cat.deconstruct_qualified_name(&names)?;
        let nsp = match schema {
            Some(s) => cat.lookup_explicit_namespace(cx.sp, s, true)?,
            None => None,
        };
        let relid = match (schema, nsp) {
            (Some(_), Some(n)) => cat.rel_by_name(relname, n).map(|r| r.oid),
            (Some(_), None) => None,
            (None, _) => cat.relname_get_relid(cx.sp, relname),
        };
        let Some(relid) = relid else {
            // DropErrorMsgNonExistent
            match (schema, nsp) {
                (Some(s), None) if stmt.missing_ok => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "schema \"%s\" does not exist, skipping",
                    s
                )),
                (Some(s), None) => {
                    return Err(error!(
                        sqlstate::UNDEFINED_SCHEMA,
                        "schema \"%s\" does not exist", s
                    ));
                }
                _ if stmt.missing_ok && ftable => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "foreign table \"%s\" does not exist, skipping",
                    relname
                )),
                _ if ftable => {
                    return Err(error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "foreign table \"%s\" does not exist", relname
                    ));
                }
                _ if stmt.missing_ok && mview => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "materialized view \"%s\" does not exist, skipping",
                    relname
                )),
                _ if stmt.missing_ok && view => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "view \"%s\" does not exist, skipping",
                    relname
                )),
                _ if stmt.missing_ok => notices.push(report!(
                    Notice,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "table \"%s\" does not exist, skipping",
                    relname
                )),
                _ if mview => {
                    return Err(error!(
                        sqlstate::UNDEFINED_TABLE,
                        "materialized view \"%s\" does not exist", relname
                    ));
                }
                _ if view => {
                    return Err(error!(
                        sqlstate::UNDEFINED_TABLE,
                        "view \"%s\" does not exist", relname
                    ));
                }
                _ => {
                    return Err(error!(
                        sqlstate::UNDEFINED_TABLE,
                        "table \"%s\" does not exist", relname
                    ));
                }
            }
            continue;
        };
        let rel = cat.rel(relid).unwrap();
        // RangeVarCallbackForDropRelation
        if view && rel.relkind != b'v' {
            let mut e = error!(sqlstate::WRONG_OBJECT_TYPE, "\"%s\" is not a view", relname);
            if let Some(h) = wrong_kind_hint(rel.relkind) {
                e = e.hint(h, vec![]);
            }
            return Err(e);
        }
        if mview && rel.relkind != b'm' {
            let mut e = error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a materialized view", relname
            );
            if let Some(h) = wrong_kind_hint(rel.relkind) {
                e = e.hint(h, vec![]);
            }
            return Err(e);
        }
        if ftable && rel.relkind != b'f' {
            let mut e = error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a foreign table", relname
            );
            if let Some(h) = wrong_kind_hint(rel.relkind) {
                e = e.hint(h, vec![]);
            }
            return Err(e);
        }
        if !view && !mview && !ftable && rel.relkind != b'r' && rel.relkind != b'p' {
            let mut e = error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a table", relname
            );
            if let Some(h) = wrong_kind_hint(rel.relkind) {
                e = e.hint(h, vec![]);
            }
            return Err(e);
        }
        if !crate::aclchk::owns(ctx, rel.relowner) {
            return Err(if mview {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be owner of materialized view %s", relname
                )
            } else if view {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be owner of view %s", relname
                )
            } else if ftable {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be owner of foreign table %s", relname
                )
            } else {
                error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "must be owner of table %s", relname
                )
            });
        }
        if crate::tablecmds::is_system_class(cat, relid)
            && !ctx.guc.guc().bool("allow_system_table_mods")
        {
            return Err(error!(
                sqlstate::INSUFFICIENT_PRIVILEGE,
                "permission denied: \"%s\" is a system catalog", relname
            ));
        }
        // RangeVarCallbackForDropRelation: a partition's parent first, also
        // while its detach is pending (a query may still list it;
        // get_partition_parent(relid, true))
        let parent = (rel.relispartition)
            .then(|| cat.partition_parent(relid))
            .flatten();
        if let Some(p) = parent {
            crate::lockcmds::lock_rel(ctx, p, storage::lmgr::ACCESS_EXCLUSIVE)?;
        }
        crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        // heap_drop_with_catalog: the default partition's constraint changes
        if let Some(def) = parent
            .and_then(|p| cat.partitioned_table(p))
            .map(|p| p.partdefid)
            .filter(|&d| d != 0 && d != relid)
        {
            crate::lockcmds::lock_rel(ctx, def, storage::lmgr::ACCESS_EXCLUSIVE)?;
        }
        // heap_drop_with_catalog: the TOAST table too
        if rel.reltoastrelid != 0 {
            crate::lockcmds::lock_rel(ctx, rel.reltoastrelid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        }
        crate::trigger::check_not_in_use(ctx, relid, "DROP TABLE")?;
        relids.push(relid);
    }
    // performMultipleDeletions: the shared dependency walk reports (or
    // refuses) what depends on the tables.
    let roots: Vec<_> = relids.iter().map(|&r| (1259, r, 0)).collect();
    let cascade = stmt.behavior == ast::DropBehavior::Cascade;
    crate::typecmds::perform_deletion(cx, ctx, &roots, cascade, notices).map(Some)
}
