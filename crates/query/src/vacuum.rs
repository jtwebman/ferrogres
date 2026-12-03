//! VACUUM and ANALYZE (src/backend/commands/vacuum.c `ExecVacuum`, `vacuum`,
//! `expand_vacuum_rel`, `get_all_vacuum_rels`, `vacuum_rel`; analyze.c
//! `analyze_rel`, `do_analyze_rel`'s `pg_class` update) and CREATE/DROP
//! TABLESPACE (tablespace.c `CreateTableSpace`, `DropTableSpace`).
//!
//! What VACUUM/ANALYZE leave behind is `pg_class.relpages`, `reltuples`,
//! `relallvisible` and `relallfrozen`, computed by counting the live
//! tuples; the catalog write is `catalog::set_rel_stats`.
//!
//! ponytail: no dead-tuple removal, page pruning, freezing, relation
//! truncation or visibility map (P2-9): every page counts as all-visible
//! after VACUUM, and all-frozen with FREEZE. No `pg_statistic` rows (P2-9),
//! so column lists are only validated. VACUUM FULL, index stats, the
//! inheritance children of `VACUUM parent` and `VERBOSE` output are left out.
//! The whole command runs in the statement's transaction, not one per table.

use crate::QueryCtx;
use crate::analyze::Cx;
use crate::tablecmds::others_temp;
use catalog::CatalogSnapshot;
use errors::{PgError, Result, args, error, report, sqlstate};
use parser::ast::{self, DefElem, Node, Stmt};
use storage::Oid;

const MIN_BAS_VAC_RING_SIZE_KB: i32 = 128;
const MAX_BAS_VAC_RING_SIZE_KB: i32 = 16 * 1024 * 1024;
const MAX_PARALLEL_WORKER_LIMIT: i32 = 1024;

pub(crate) fn handles(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::Vacuum(_) | Stmt::CreateTableSpace(_) | Stmt::DropTableSpace(_) | Stmt::CheckPoint(_)
    )
}

/// The `PreventInTransactionBlock` name of statements that must run at top
/// level outside a transaction block.
pub(crate) fn top_level_only(stmt: &Stmt) -> Option<&'static str> {
    match stmt {
        Stmt::Vacuum(v) if v.is_vacuumcmd => Some("VACUUM"),
        Stmt::CreateTableSpace(_) => Some("CREATE TABLESPACE"),
        Stmt::DropTableSpace(_) => Some("DROP TABLESPACE"),
        _ => None,
    }
}

pub(crate) fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::Vacuum(v) if v.is_vacuumcmd => "VACUUM",
        Stmt::Vacuum(_) => "ANALYZE",
        Stmt::CreateTableSpace(_) => "CREATE TABLESPACE",
        Stmt::CheckPoint(_) => "CHECKPOINT",
        _ => "DROP TABLESPACE",
    }
}

pub(crate) fn run(
    cx: &Cx,
    stmt: &Stmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    match stmt {
        Stmt::Vacuum(v) => exec_vacuum(cx, v, ctx, notices),
        Stmt::CreateTableSpace(c) => create_tablespace(cx, c, ctx, notices).map(|()| None),
        Stmt::DropTableSpace(d) => drop_tablespace(cx, d, ctx, notices).map(|()| None),
        Stmt::CheckPoint(_) => checkpoint(ctx).map(|()| None),
        _ => unreachable!(),
    }
}

/// checkpointer.c `ExecCheckpoint`: an immediate online checkpoint.
// ponytail: MODE/FLUSH_UNLOGGED options are accepted unchecked (every
// checkpoint here is immediate and there is nothing unlogged to skip).
fn checkpoint(ctx: &QueryCtx) -> Result<()> {
    const ROLE_PG_CHECKPOINT: Oid = 4544;
    if !ctx.superuser && !ctx.catalog.has_privs_of_role(ctx.role, ROLE_PG_CHECKPOINT) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to execute %s command", "CHECKPOINT"
        )
        .detail(
            "Only roles with privileges of the \"%s\" role may execute this command.",
            args!["pg_checkpoint"],
        ));
    }
    ctx.xact.cluster().checkpoint()
}

/// `defGetBoolean`.
fn def_bool(d: &DefElem) -> Result<bool> {
    crate::copy::def_bool(d)
}

/// `defGetString`.
pub(crate) fn def_string(d: &DefElem) -> Result<String> {
    Ok(match &d.arg {
        Some(Node::String(s)) | Some(Node::Float(s)) => s.clone(),
        Some(Node::Integer(i)) => i.to_string(),
        Some(Node::Boolean(b)) => b.to_string(),
        _ => {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "%s requires a parameter", &d.defname
            ));
        }
    })
}

/// `defGetInt32`.
fn def_int32(d: &DefElem) -> Result<i32> {
    match &d.arg {
        Some(Node::Integer(i)) => Ok(*i),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires an integer value", &d.defname
        )),
    }
}

#[derive(Default)]
struct Opts {
    vacuum: bool,
    analyze: bool,
    freeze: bool,
    full: bool,
    skip_locked: bool,
    process_main: bool,
    process_toast: bool,
}

/// `ExecVacuum`'s option parsing and sanity checks.
fn parse_options(cx: &Cx, stmt: &ast::VacuumStmt) -> Result<Opts> {
    let (mut verbose, mut skip_locked, mut analyze, mut freeze, mut full) =
        (false, false, false, false, false);
    let (mut disable_page_skipping, mut process_main, mut process_toast) = (false, true, true);
    let (mut skip_database_stats, mut only_database_stats) = (false, false);
    let mut nworkers = 0;
    let mut ring_size = -1;
    for opt in &stmt.options {
        let pos = |e: PgError| cx.pos(e, opt.location);
        let name = opt.defname.as_str();
        if name == "verbose" {
            verbose = def_bool(opt)?;
        } else if name == "skip_locked" {
            skip_locked = def_bool(opt)?;
        } else if name == "buffer_usage_limit" {
            let v = def_string(opt)?;
            let r = guc::parse_int(&v, guc::GUC_UNIT_KB);
            let bad = match &r {
                Ok(n) => {
                    *n != 0 && !(MIN_BAS_VAC_RING_SIZE_KB..=MAX_BAS_VAC_RING_SIZE_KB).contains(n)
                }
                Err(_) => true,
            };
            if bad {
                let mut e = error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "%s option must be 0 or between %d kB and %d kB",
                    "BUFFER_USAGE_LIMIT",
                    MIN_BAS_VAC_RING_SIZE_KB,
                    MAX_BAS_VAC_RING_SIZE_KB
                );
                if let Err(Some(h)) = r {
                    e = e.hint("%s", args![h]);
                }
                return Err(e);
            }
            ring_size = r.unwrap();
        } else if !stmt.is_vacuumcmd {
            return Err(pos(error!(
                sqlstate::SYNTAX_ERROR,
                "unrecognized %s option \"%s\"", "ANALYZE", name
            )));
        } else if name == "analyze" {
            analyze = def_bool(opt)?;
        } else if name == "freeze" {
            freeze = def_bool(opt)?;
        } else if name == "full" {
            full = def_bool(opt)?;
        } else if name == "disable_page_skipping" {
            disable_page_skipping = def_bool(opt)?;
        } else if name == "index_cleanup" {
            if opt.arg.is_some() && !def_string(opt)?.eq_ignore_ascii_case("auto") {
                vacopt_bool(opt)?;
            }
        } else if name == "process_main" {
            process_main = def_bool(opt)?;
        } else if name == "process_toast" {
            process_toast = def_bool(opt)?;
        } else if name == "truncate" {
            vacopt_bool(opt)?;
        } else if name == "parallel" {
            nworkers = def_int32(opt)?;
            if !(0..=MAX_PARALLEL_WORKER_LIMIT).contains(&nworkers) {
                return Err(pos(error!(
                    sqlstate::SYNTAX_ERROR,
                    "%s option must be between 0 and %d", "PARALLEL", MAX_PARALLEL_WORKER_LIMIT
                )));
            }
        } else if name == "skip_database_stats" {
            skip_database_stats = def_bool(opt)?;
        } else if name == "only_database_stats" {
            only_database_stats = def_bool(opt)?;
        } else {
            return Err(pos(error!(
                sqlstate::SYNTAX_ERROR,
                "unrecognized %s option \"%s\"", "VACUUM", name
            )));
        }
    }
    let o = Opts {
        vacuum: stmt.is_vacuumcmd,
        analyze: analyze || !stmt.is_vacuumcmd,
        freeze,
        full,
        skip_locked,
        process_main,
        process_toast,
    };
    if full && nworkers > 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "VACUUM FULL cannot be performed in parallel"
        ));
    }
    if ring_size != -1 && full && !o.analyze {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "BUFFER_USAGE_LIMIT cannot be specified for VACUUM FULL"
        ));
    }
    if !o.analyze && stmt.rels.iter().any(|r| !r.va_cols.is_empty()) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "ANALYZE option must be specified when a column list is provided"
        ));
    }
    if full && disable_page_skipping {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "VACUUM option DISABLE_PAGE_SKIPPING cannot be used with FULL"
        ));
    }
    if full && !process_toast {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "PROCESS_TOAST required with VACUUM FULL"
        ));
    }
    if only_database_stats {
        if !stmt.rels.is_empty() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "ONLY_DATABASE_STATS cannot be specified with a list of tables"
            ));
        }
        // anything but VERBOSE, PROCESS_MAIN/TOAST, ONLY_DATABASE_STATS
        if o.analyze
            || freeze
            || full
            || skip_locked
            || disable_page_skipping
            || skip_database_stats
        {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "ONLY_DATABASE_STATS cannot be specified with other VACUUM options"
            ));
        }
    }
    let _ = verbose;
    Ok(o)
}

/// `get_vacoptval_from_boolean`'s argument check (the value is unused).
fn vacopt_bool(d: &DefElem) -> Result<bool> {
    def_bool(d)
}

/// `vacuum_is_permitted_for_relation`.
fn permitted(cat: &CatalogSnapshot, ctx: &QueryCtx, relid: Oid, vacuum: bool) -> Option<PgError> {
    let r = cat.rel(relid)?;
    let db_owner = cat
        .database(cat.db.oid)
        .is_some_and(|d| d.datdba == ctx.role);
    let maintain = cat.pg_class_aclmask(
        relid,
        ctx.role,
        catalog::ACL_MAINTAIN,
        catalog::MaskHow::Any,
    ) != 0;
    if maintain || (db_owner && !r.relisshared) {
        return None;
    }
    Some(if vacuum {
        report!(
            Warning,
            sqlstate::WARNING,
            "permission denied to vacuum \"%s\", skipping it",
            &r.relname
        )
    } else {
        report!(
            Warning,
            sqlstate::WARNING,
            "permission denied to analyze \"%s\", skipping it",
            &r.relname
        )
    })
}

fn warning(msg: PgError, notices: &mut Vec<PgError>) {
    notices.push(msg);
}

/// `vacuum` with the work of `vacuum_rel`/`analyze_rel` that ends in
/// `pg_class`.
pub(crate) fn exec_vacuum(
    cx: &Cx,
    stmt: &ast::VacuumStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    let o = parse_options(cx, stmt)?;
    let cat = cx.cat;
    let stmttype = if o.vacuum { "VACUUM" } else { "ANALYZE" };
    let _ = stmttype;
    // (relid, column list)
    let mut rels: Vec<(Oid, &[String])> = Vec::new();
    if stmt.rels.is_empty() {
        // get_all_vacuum_rels
        for r in &cat.rows.class {
            if !matches!(r.relkind, b'r' | b'm' | b'p') {
                continue;
            }
            if r.relpersistence == b't' && others_temp(cat, ctx, r.oid) {
                continue;
            }
            if let Some(w) = permitted(cat, ctx, r.oid, o.vacuum) {
                warning(w, notices);
                continue;
            }
            rels.push((r.oid, &[]));
        }
    } else {
        for vr in &stmt.rels {
            let rv = &vr.relation;
            let relid = cat
                .range_var_get_relid(
                    cx.sp,
                    rv.catalogname.as_deref(),
                    rv.schemaname.as_deref(),
                    &rv.relname,
                    false,
                )?
                .unwrap();
            if let Some(w) = permitted(cat, ctx, relid, o.vacuum) {
                warning(w, notices);
                continue;
            }
            let r = cat.rel(relid).unwrap();
            if o.vacuum && r.relkind == b'p' && !rv.inh {
                warning(
                    report!(
                        Warning,
                        sqlstate::WARNING,
                        "VACUUM ONLY of partitioned table \"%s\" has no effect",
                        &rv.relname
                    ),
                    notices,
                );
            }
            rels.push((relid, &vr.va_cols));
        }
    }
    if o.skip_locked {
        // ponytail: SKIP_LOCKED waits like a plain VACUUM; stock skips with
        // "skipping vacuum of \"%s\" --- lock not available".
    }

    let mut cur: Option<CatalogSnapshot> = None;
    let set_stats = |cur: &mut Option<CatalogSnapshot>,
                     relid: Oid,
                     pages: i32,
                     tuples: f32,
                     visible: Option<(i32, i32)>|
     -> Result<()> {
        let base = cur.as_ref().unwrap_or(cat);
        if let Some(n) = base.set_rel_stats(ctx.xact, relid, pages, tuples, visible)? {
            *cur = Some(n);
            ctx.xact.command_counter_increment()?;
        }
        Ok(())
    };
    for (relid, va_cols) in rels {
        let r = cat.rel(relid).unwrap();
        // vacuum_rel / analyze_rel
        let mode = if o.vacuum && o.full && r.relkind != b'p' {
            storage::lmgr::ACCESS_EXCLUSIVE
        } else {
            storage::lmgr::SHARE_UPDATE_EXCLUSIVE
        };
        crate::lockcmds::lock_rel(ctx, relid, mode)?;
        if o.vacuum {
            if !matches!(r.relkind, b'r' | b'm' | b't' | b'p') {
                warning(
                    report!(
                        Warning,
                        sqlstate::WARNING,
                        "skipping \"%s\" --- cannot vacuum non-tables or special system tables",
                        &r.relname
                    ),
                    notices,
                );
                continue;
            }
            if r.relpersistence == b't' && others_temp(cat, ctx, relid) {
                continue;
            }
            if r.relkind != b'p' {
                if o.full {
                    let base = cur.as_ref().unwrap_or(cat);
                    if let Some(n) = crate::cluster::vacuum_full(ctx, base, relid, notices)? {
                        cur = Some(n);
                    }
                    continue;
                }
                // The numbers VACUUM would write (a combined VACUUM ANALYZE
                // writes ANALYZE's, which are the same ones here).
                if o.process_main {
                    let (pages, live) = count(ctx, cat, relid, true)?;
                    let frozen = if o.freeze { pages } else { 0 };
                    set_stats(&mut cur, relid, pages, live, Some((pages, frozen)))?;
                    hash_bulk_delete(ctx, cat, relid)?;
                }
                if o.process_toast && r.reltoastrelid != 0 {
                    let t = r.reltoastrelid;
                    let (pages, live) = count(ctx, cat, t, true)?;
                    let frozen = if o.freeze { pages } else { 0 };
                    set_stats(&mut cur, t, pages, live, Some((pages, frozen)))?;
                }
            }
        }
        if o.analyze {
            if o.vacuum && o.full {
                continue;
            }
            if !matches!(r.relkind, b'r' | b'm' | b'p' | b'f') {
                if !o.vacuum {
                    warning(
                        report!(
                            Warning,
                            sqlstate::WARNING,
                            "skipping \"%s\" --- cannot analyze non-tables or special system tables",
                            &r.relname
                        ),
                        notices,
                    );
                }
                continue;
            }
            if r.relpersistence == b't' && others_temp(cat, ctx, relid) {
                continue;
            }
            if !va_cols.is_empty() {
                validate_va_cols(cat, relid, &r.relname, va_cols)?;
            }
            if r.relkind == b'f' {
                // analyze_rel: the wrapper's AnalyzeForeignTable hook
                return Err(crate::foreigncmds::fdw_routine_error(cat, relid));
            }
            if matches!(r.relkind, b'r' | b'm') {
                // ponytail: relallvisible/relallfrozen as VACUUM (or a
                // former one) left them: there is no visibility map to count.
                let (pages, live) = count(ctx, cat, relid, false)?;
                set_stats(&mut cur, relid, pages, live, None)?;
            }
        }
    }
    Ok(cur)
}

/// `validate_va_cols_list`.
/// `lazy_vacuum_all_indexes` for the table's hash and SP-GiST indexes
/// (`hashbulkdelete`, `spgbulkdelete`); other AMs' entries stay.
fn hash_bulk_delete(ctx: &QueryCtx, cat: &CatalogSnapshot, relid: Oid) -> Result<()> {
    let c = ctx.xact.cluster();
    let hash: Vec<Oid> = (cat.indexes_of(relid))
        .map(|i| i.indexrelid)
        .filter(|&i| {
            cat.rel(i).is_some_and(|r| {
                r.relam == storage::hash::HASH_AM_OID || r.relam == storage::spgist::SPGIST_AM_OID
            })
        })
        .collect();
    if hash.is_empty() {
        return Ok(());
    }
    let dead = storage::hash::vacuum::dead_heap_tids(c, cat.locator(c, relid)?)?;
    for i in hash {
        if cat
            .rel(i)
            .is_some_and(|r| r.relam == storage::spgist::SPGIST_AM_OID)
        {
            let s = crate::spgistutil::spgist_index(cat, c, i)?;
            storage::spgist::vacuum::bulk_delete(ctx.xact, &s, &dead)?;
            continue;
        }
        let h = crate::hashutil::hash_index(cat, c, i)?;
        storage::hash::vacuum::bulk_delete(ctx.xact, &h.ix, &dead)?;
    }
    Ok(())
}

fn validate_va_cols(
    cat: &CatalogSnapshot,
    relid: Oid,
    relname: &str,
    cols: &[String],
) -> Result<()> {
    let mut seen: Vec<i16> = Vec::new();
    for c in cols {
        let Some(a) = cat
            .columns(relid)
            .iter()
            .find(|a| a.attname == *c && !a.attisdropped)
        else {
            return Err(error!(
                sqlstate::UNDEFINED_COLUMN,
                "column \"%s\" of relation \"%s\" does not exist", c, relname
            ));
        };
        if seen.contains(&a.attnum) {
            return Err(error!(
                sqlstate::DUPLICATE_COLUMN,
                "column \"%s\" of relation \"%s\" appears more than once", c, relname
            ));
        }
        seen.push(a.attnum);
    }
    Ok(())
}

/// A heap's length in blocks and its live tuples: what committed (VACUUM:
/// `HeapTupleSatisfiesVacuum` with nothing else running) or what this
/// transaction's snapshot sees (ANALYZE, which counts its own inserts).
fn count(ctx: &QueryCtx, cat: &CatalogSnapshot, relid: Oid, vacuum: bool) -> Result<(i32, f32)> {
    let c = ctx.xact.cluster();
    let loc = cat.locator(c, relid)?;
    let pages = c.nblocks(loc)?;
    let mut live = 0u64;
    if vacuum {
        for t in c.scan(loc)? {
            t?;
            live += 1;
        }
    } else {
        let snap = ctx.xact.snapshot();
        for t in ctx.xact.scan(loc, &snap)? {
            t?;
            live += 1;
        }
    }
    Ok((pages as i32, live as f32))
}

// --- CREATE TABLESPACE, DROP TABLESPACE ---

/// `tablespace_reloptions`' names.
pub(crate) const TABLESPACE_OPTIONS: [&str; 4] = [
    "random_page_cost",
    "seq_page_cost",
    "effective_io_concurrency",
    "maintenance_io_concurrency",
];

fn create_tablespace(
    cx: &Cx,
    stmt: &ast::CreateTableSpaceStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    let name = stmt.tablespacename.as_str();
    if !ctx.superuser {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied to create tablespace \"%s\"", name
        )
        .hint("Must be superuser to create a tablespace.", args![]));
    }
    let owner = match &stmt.owner {
        Some(r) => crate::tablecmds::role_oid(cx.cat, ctx, r)?,
        None => ctx.role,
    };
    let location = canonicalize_path(&stmt.location);
    if location.contains('\'') {
        return Err(error!(
            sqlstate::INVALID_NAME,
            "tablespace location cannot contain single quotes"
        ));
    }
    if name.contains(['\n', '\r']) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "tablespace name \"%s\" contains a newline or carriage return character", name
        ));
    }
    let in_place = ctx
        .guc
        .guc()
        .get("allow_in_place_tablespaces")
        .is_some_and(|v| v == "on")
        && location.is_empty();
    if !in_place && !location.starts_with('/') {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "tablespace location must be an absolute path"
        ));
    }
    // 1 + strlen("PG_19_202610061") + 1 + 2 * OIDCHARS + FORKNAMECHARS + ...
    if location.len() + 1 + 15 + 1 + 10 + 1 + 10 + 1 + 4 + 1 + 10 > 1024 {
        return Err(error!(
            sqlstate::INVALID_OBJECT_DEFINITION,
            "tablespace location \"%s\" is too long",
            location.as_str()
        ));
    }
    if !location.is_empty() && is_inside_data_dir(ctx, &location) {
        notices.push(report!(
            Warning,
            sqlstate::INVALID_OBJECT_DEFINITION,
            "tablespace location should not be inside the data directory"
        ));
    }
    if name.starts_with("pg_") {
        return Err(error!(
            sqlstate::RESERVED_NAME,
            "unacceptable tablespace name \"%s\"", name
        )
        .detail(
            "The prefix \"pg_\" is reserved for system tablespaces.",
            args![],
        ));
    }
    let options = || {
        let mut v = Vec::new();
        for d in &stmt.options {
            if d.defnamespace.is_some() || !TABLESPACE_OPTIONS.contains(&d.defname.as_str()) {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "unrecognized parameter \"%s\"", &d.defname
                ));
            }
            v.push(format!("{}={}", d.defname, def_string(d)?));
        }
        Ok(v)
    };
    cx.cat
        .create_tablespace(ctx.xact, name, owner, &location, options)?;
    ctx.xact.command_counter_increment()?;
    Ok(())
}

fn drop_tablespace(
    cx: &Cx,
    stmt: &ast::DropTableSpaceStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    let name = stmt.tablespacename.as_str();
    let Some(spc) = cx.cat.tablespace_by_name(ctx.xact, name)? else {
        if stmt.missing_ok {
            notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "tablespace \"%s\" does not exist, skipping",
                name
            ));
            return Ok(());
        }
        return Err(error!(
            sqlstate::UNDEFINED_OBJECT,
            "tablespace \"%s\" does not exist", name
        ));
    };
    if !crate::aclchk::owns(ctx, spc.spcowner) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "must be owner of tablespace %s", name
        ));
    }
    // IsPinnedObject: pg_default and pg_global.
    if spc.oid < storage::xact::FIRST_NORMAL_OBJECT_ID {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for tablespace %s", name
        ));
    }
    cx.cat.drop_tablespace(ctx.xact, &spc)
}

/// `canonicalize_path` (port/path.c): no trailing slashes, `//` and `/./`
/// collapsed.
fn canonicalize_path(p: &str) -> String {
    let mut s = p.to_string();
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    s
}

fn is_inside_data_dir(ctx: &QueryCtx, location: &str) -> bool {
    let dir = ctx.xact.cluster().smgr.root();
    let dir = dir.to_string_lossy();
    location == dir || location.starts_with(&format!("{dir}/"))
}
