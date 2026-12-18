//! VACUUM and ANALYZE (src/backend/commands/vacuum.c `ExecVacuum`, `vacuum`,
//! `expand_vacuum_rel`, `get_all_vacuum_rels`, `vacuum_rel`; analyze.c
//! `analyze_rel`, `do_analyze_rel`'s `pg_class` update) and CREATE/DROP
//! TABLESPACE (tablespace.c `CreateTableSpace`, `DropTableSpace`).
//!
//! VACUUM is `heap_vacuum_rel` (`storage::vacuumlazy`: pruning, freezing,
//! the visibility map, the free space map, truncation) with each index's
//! bulk delete and cleanup between the heap passes; ANALYZE counts the live
//! tuples. Both leave `pg_class.relpages`, `reltuples`, `relallvisible` and
//! `relallfrozen` behind (`catalog::set_rel_stats`), VACUUM its indexes'
//! too.
//!
//! ponytail: no `pg_statistic` rows (P2-9), so column lists are only
//! validated; relfrozenxid isn't advanced. VACUUM FULL, the inheritance
//! children of `VACUUM parent` and `VERBOSE` output are left out.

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
        Stmt::Vacuum(_)
            | Stmt::CreateTableSpace(_)
            | Stmt::DropTableSpace(_)
            | Stmt::CheckPoint(_)
            | Stmt::AlterTableMoveAll(_)
    )
}

/// The `PreventInTransactionBlock` name of statements that must run at top
/// level outside a transaction block.
pub(crate) fn top_level_only(stmt: &Stmt) -> Option<&'static str> {
    match stmt {
        Stmt::Vacuum(v) if v.is_vacuumcmd => Some("VACUUM"),
        Stmt::CreateTableSpace(_) => Some("CREATE TABLESPACE"),
        Stmt::DropTableSpace(_) => Some("DROP TABLESPACE"),
        // matches src/backend/commands/indexcmds.c ExecReindex
        Stmt::Reindex(r) if r.params.iter().any(|p| p.defname == "concurrently") => {
            Some("REINDEX CONCURRENTLY")
        }
        // matches src/backend/tcop/utility.c ProcessUtilitySlow
        Stmt::AlterTable(a)
            if a.cmds.iter().any(|c| {
                c.subtype == ast::AlterTableType::DetachPartition
                    && matches!(&c.def, Some(ast::Node::PartitionCmd(pc)) if pc.concurrent)
            }) =>
        {
            Some("ALTER TABLE ... DETACH CONCURRENTLY")
        }
        _ => None,
    }
}

pub(crate) fn tag(stmt: &Stmt) -> &'static str {
    match stmt {
        Stmt::Vacuum(v) if v.is_vacuumcmd => "VACUUM",
        Stmt::Vacuum(_) => "ANALYZE",
        Stmt::CreateTableSpace(_) => "CREATE TABLESPACE",
        Stmt::CheckPoint(_) => "CHECKPOINT",
        Stmt::AlterTableMoveAll(a) => match a.objtype {
            ast::ObjectType::Index => "ALTER INDEX",
            ast::ObjectType::Matview => "ALTER MATERIALIZED VIEW",
            _ => "ALTER TABLE",
        },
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
        Stmt::Vacuum(v) => exec_vacuum(cx, v, ctx, notices, true),
        Stmt::CreateTableSpace(c) => create_tablespace(cx, c, ctx, notices).map(|()| None),
        Stmt::DropTableSpace(d) => drop_tablespace(cx, d, ctx, notices).map(|()| None),
        Stmt::CheckPoint(c) => checkpoint(cx, &c.options, ctx).map(|()| None),
        Stmt::AlterTableMoveAll(a) => alter_table_move_all(cx, a, ctx, notices),
        _ => unreachable!(),
    }
}

/// checkpointer.c `ExecCheckpoint`: an immediate online checkpoint.
// ponytail: MODE/FLUSH_UNLOGGED are checked but change nothing (every
// checkpoint here is immediate and there is nothing unlogged to skip).
fn checkpoint(cx: &Cx, options: &[DefElem], ctx: &QueryCtx) -> Result<()> {
    for opt in options {
        match opt.defname.as_str() {
            "mode" => {
                let mode = def_string(opt)?;
                if mode != "spread" && mode != "fast" {
                    return Err(cx.pos(
                        error!(
                            sqlstate::SYNTAX_ERROR,
                            "unrecognized value for %s option \"%s\": \"%s\"",
                            "CHECKPOINT",
                            "mode",
                            mode
                        ),
                        opt.location,
                    ));
                }
            }
            "flush_unlogged" => {
                def_bool(opt)?;
            }
            _ => {
                return Err(cx.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized %s option \"%s\"", "CHECKPOINT", &opt.defname
                    ),
                    opt.location,
                ));
            }
        }
    }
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
    let cluster = ctx.xact.cluster();
    // LogCheckpointStart / LogCheckpointEnd (stock's checkpointer runs it)
    // ponytail: a standby's restartpoint isn't logged
    let log = ctx.guc.guc().bool("log_checkpoints") && !cluster.in_recovery();
    const FLAGS: &str = " fast force wait";
    if log {
        let start = report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "checkpoint starting:%s",
            FLAGS
        );
        ctx.session.notices.borrow_mut().push(start);
    }
    let st = cluster.checkpoint_with(None)?;
    if let Some(h) = &ctx.session.stats_hub {
        h.count_checkpoint(st.bufs_written);
    }
    if log {
        let nbuf = ctx.guc.guc().int("shared_buffers");
        let end = checkpoint_complete(cluster, nbuf, FLAGS, &st);
        ctx.session.notices.borrow_mut().push(end);
    }
    Ok(())
}

/// xlog.c `LogCheckpointEnd`'s message for a checkpoint of `flags` that
/// did `st`, with `nbuf` shared buffers.
pub fn checkpoint_complete(
    cluster: &storage::Cluster,
    nbuf: i32,
    flags: &str,
    st: &storage::CheckpointStats,
) -> PgError {
    let ms = |d: std::time::Duration| d.as_millis() as i64;
    // (rounded up, as stock's microseconds to milliseconds)
    let ms_up = |d: std::time::Duration| d.as_micros().div_ceil(1000) as i64;
    let (write, sync, total) = (ms(st.write), ms(st.sync), ms(st.total));
    let longest = ms_up(st.longest_sync);
    let average = ms_up(st.agg_sync / st.sync_rels.max(1));
    let nbuf = i64::from(nbuf).max(1);
    let bufs = st.bufs_written;
    let (lsn, redo) = storage::control::ControlFile::read(&cluster.smgr)
        .map_or((0, 0), |c| (c.checkpoint, c.redo));
    report!(
        Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        "checkpoint complete:%s: wrote %d buffers (%.1f%%), wrote %d SLRU buffers; %d WAL file(s) added, %d removed, %d recycled; write=%ld.%03d s, sync=%ld.%03d s, total=%ld.%03d s; sync files=%d, longest=%ld.%03d s, average=%ld.%03d s; distance=%d kB, estimate=%d kB; lsn=%X/%08X, redo lsn=%X/%08X",
        flags,
        bufs,
        bufs as f64 * 100.0 / nbuf as f64,
        st.slru_written,
        st.segs_added,
        st.segs_removed,
        st.segs_recycled,
        write / 1000,
        write % 1000,
        sync / 1000,
        sync % 1000,
        total / 1000,
        total % 1000,
        st.sync_rels,
        longest / 1000,
        longest % 1000,
        average / 1000,
        average % 1000,
        (st.distance / 1024) as i32,
        (st.estimate / 1024) as i32,
        lsn >> 32,
        lsn & 0xffff_ffff,
        redo >> 32,
        redo & 0xffff_ffff
    )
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
    disable_page_skipping: bool,
    /// INDEX_CLEANUP: unset, AUTO (`Some(None)`), ON or OFF.
    index_cleanup: Option<Option<bool>>,
    truncate: Option<bool>,
    verbose: bool,
    /// ONLY_DATABASE_STATS: no relation is processed.
    only_database_stats: bool,
    skip_database_stats: bool,
    /// PARALLEL: -1 when not given.
    nworkers: i32,
    /// BUFFER_USAGE_LIMIT in kB: -1 when not given.
    ring_kb: i32,
}

/// `ExecVacuum`'s option parsing and sanity checks.
fn parse_options(cx: &Cx, stmt: &ast::VacuumStmt) -> Result<Opts> {
    let (mut verbose, mut skip_locked, mut analyze, mut freeze, mut full) =
        (false, false, false, false, false);
    let (mut disable_page_skipping, mut process_main, mut process_toast) = (false, true, true);
    let (mut skip_database_stats, mut only_database_stats) = (false, false);
    let mut nworkers = -1;
    let mut ring_size = -1;
    let (mut index_cleanup, mut truncate) = (None, None);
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
            index_cleanup = Some(None);
            if opt.arg.is_some() && !def_string(opt)?.eq_ignore_ascii_case("auto") {
                index_cleanup = Some(Some(vacopt_bool(opt)?));
            }
        } else if name == "process_main" {
            process_main = def_bool(opt)?;
        } else if name == "process_toast" {
            process_toast = def_bool(opt)?;
        } else if name == "truncate" {
            truncate = Some(vacopt_bool(opt)?);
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
        verbose,
        skip_locked,
        process_main,
        process_toast,
        disable_page_skipping,
        index_cleanup,
        truncate,
        only_database_stats,
        skip_database_stats,
        nworkers,
        ring_kb: ring_size,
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

/// SKIP_LOCKED's warning for `relname` (vacuum.c expand_vacuum_rel,
/// vacuum_open_relation); in an autovacuum worker a LOG, and only when
/// the table's log_auto*_min_duration is set.
fn lock_not_available(ctx: &QueryCtx, vacuum: bool, relname: &str, notices: &mut Vec<PgError>) {
    let (v, a) = ctx.session.autovacuum_log_ms.get();
    let sev = match ctx.session.autovacuum {
        false => errors::Severity::Warning,
        true if (if vacuum { v } else { a }) >= 0 => errors::Severity::Log,
        true => return,
    };
    let mut e = if vacuum {
        report!(
            Warning,
            sqlstate::LOCK_NOT_AVAILABLE,
            "skipping vacuum of \"%s\" --- lock not available",
            relname
        )
    } else {
        report!(
            Warning,
            sqlstate::LOCK_NOT_AVAILABLE,
            "skipping analyze of \"%s\" --- lock not available",
            relname
        )
    };
    e.severity = sev;
    notices.push(e);
}

/// `vacuum`: refuses recursive calls, then [`exec_vacuum_inner`].
pub(crate) fn exec_vacuum(
    cx: &Cx,
    stmt: &ast::VacuumStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    own_ok: bool,
) -> Result<Option<CatalogSnapshot>> {
    parse_options(cx, stmt)?;
    // A hostile index expression could call ANALYZE while we run one.
    if ctx.session.in_vacuum.get() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "%s cannot be executed from VACUUM or ANALYZE",
            if stmt.is_vacuumcmd {
                "VACUUM"
            } else {
                "ANALYZE"
            }
        ));
    }
    ctx.session.in_vacuum.set(true);
    let r = exec_vacuum_inner(cx, stmt, ctx, notices, own_ok);
    ctx.session.in_vacuum.set(false);
    r
}

/// `vacuum` with the work of `vacuum_rel`/`analyze_rel` that ends in
/// `pg_class`.
fn exec_vacuum_inner(
    cx: &Cx,
    stmt: &ast::VacuumStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
    own_ok: bool,
) -> Result<Option<CatalogSnapshot>> {
    let o = parse_options(cx, stmt)?;
    let cat = cx.cat;
    let stmttype = if o.vacuum { "VACUUM" } else { "ANALYZE" };
    let _ = stmttype;
    // (relid, column list, is a partition or child found by expansion,
    // the name it was given by)
    let mut rels: Vec<(Oid, &[String], bool, Option<&str>)> = Vec::new();
    if o.only_database_stats {
        // vacuum(): only vac_update_datfrozenxid
    } else if stmt.rels.is_empty() {
        // get_all_vacuum_rels
        for oid in cat.rels_in_heap_order(ctx.xact)? {
            let Some(r) = cat.rel(oid) else { continue };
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
            rels.push((r.oid, &[], false, None));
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
            // expand_vacuum_rel: RangeVarGetRelidExtended(AccessShareLock,
            // RVR_SKIP_LOCKED)
            if o.skip_locked
                && !crate::lockcmds::try_lock_rel(ctx, relid, storage::lmgr::ACCESS_SHARE)?
            {
                lock_not_available(ctx, o.vacuum, &rv.relname, notices);
                continue;
            }
            let allowed = match permitted(cat, ctx, relid, o.vacuum) {
                Some(w) => {
                    warning(w, notices);
                    false
                }
                None => true,
            };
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
            if allowed {
                rels.push((relid, &vr.va_cols, false, Some(&rv.relname)));
            }
            // expand_vacuum_rel: partitions and children, unless ONLY
            if rv.inh {
                let all = cat.find_all_inheritors(relid);
                rels.extend(all[1..].iter().map(|&c| (c, &vr.va_cols[..], true, None)));
            }
        }
    }
    // vacuum(): VACUUM, and ANALYZE of several relations outside a
    // transaction block, run each relation in a transaction of its own
    // (use_own_xacts), so its locks go as soon as it is done.
    let own_xacts = own_ok
        && ctx.session.xact_end.is_some()
        && (o.vacuum || ctx.session.block_state.get() == 0 && rels.len() > 1);
    let mut latest: Option<std::sync::Arc<CatalogSnapshot>> = None;
    let mut cur: Option<CatalogSnapshot> = None;
    let set_stats = |cat: &CatalogSnapshot,
                     cur: &mut Option<CatalogSnapshot>,
                     relid: Oid,
                     pages: i32,
                     tuples: f32,
                     visible: Option<(i32, i32)>,
                     frozen: Option<(u32, u32)>|
     -> Result<()> {
        let base = cur.as_ref().unwrap_or(cat);
        if let Some(n) =
            base.set_rel_stats(ctx.xact, relid, pages, tuples, visible, frozen, true)?
        {
            *cur = Some(n);
            ctx.xact.command_counter_increment()?;
        }
        Ok(())
    };
    // vacuum_open_relation: a relation dropped since it was listed is
    // skipped, with a warning if it was named
    let gone = |name: Option<&str>, notices: &mut Vec<PgError>| {
        if let Some(n) = name {
            let e = if o.vacuum {
                report!(
                    Warning,
                    sqlstate::UNDEFINED_TABLE,
                    "skipping vacuum of \"%s\" --- relation no longer exists",
                    n
                )
            } else {
                report!(
                    Warning,
                    sqlstate::UNDEFINED_TABLE,
                    "skipping analyze of \"%s\" --- relation no longer exists",
                    n
                )
            };
            warning(e, notices);
        }
    };
    for (relid, va_cols, child, name) in rels {
        if own_xacts {
            latest = Some(crate::indexcmds::commit_and_restart(ctx, cur.take())?);
        }
        let cat = latest.as_deref().unwrap_or(cx.cat);
        let Some(r) = cat.rel(relid) else {
            gone(name, notices);
            continue;
        };
        // vacuum_rel / analyze_rel check the privileges of what expansion found
        if child && let Some(w) = permitted(cat, ctx, relid, o.vacuum) {
            warning(w, notices);
            continue;
        }
        // vacuum_rel / analyze_rel
        let mode = if o.vacuum && o.full && r.relkind != b'p' {
            storage::lmgr::ACCESS_EXCLUSIVE
        } else {
            storage::lmgr::SHARE_UPDATE_EXCLUSIVE
        };
        if !o.skip_locked {
            crate::lockcmds::lock_rel(ctx, relid, mode)?;
        } else if !crate::lockcmds::try_lock_rel(ctx, relid, mode)? {
            // vacuum_open_relation: no message for what expansion found
            if !child && !stmt.rels.is_empty() {
                lock_not_available(ctx, o.vacuum, &r.relname, notices);
            }
            continue;
        }
        // try_relation_open after the lock: the catalogs as the lock
        // left them (a DROP or rewrite it waited out)
        if let Some(end) = ctx.session.xact_end.as_ref() {
            let now = end.committed()?;
            if own_xacts {
                *ctx.session.catalog.borrow_mut() = Some(now.clone());
                *ctx.session.catalog_base.borrow_mut() = Some(now.clone());
                latest = Some(now);
            } else if now.rel(relid).is_none()
                && (ctx.session.catalog_base.borrow().as_ref())
                    .is_some_and(|b| b.rel(relid).is_some())
            {
                gone(name, notices);
                continue;
            }
        }
        let cat = latest.as_deref().unwrap_or(cx.cat);
        let Some(r) = cat.rel(relid) else {
            gone(name, notices);
            continue;
        };
        // vacuum_open_relation: a table another session dropped (or
        // rewrote) since the statement's catalog snapshot is skipped. The
        // lock waited out its DROP, so its file is gone (or a tombstone) by now.
        // ponytail: the file stands in for the syscache recheck; a
        // rewritten table is skipped rather than vacuumed under its new
        // relfilenode.
        if stmt.rels.is_empty()
            && r.relkind != b'p'
            && r.relpersistence == b'p'
            && dropped(
                &ctx.xact.cluster().smgr,
                &cat.locator(ctx.xact.cluster(), relid)?,
            )
        {
            continue;
        }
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
                    // vacuum_rel: without PROCESS_MAIN only the TOAST table
                    // is rewritten (PROCESS_TOAST is required with FULL).
                    let target = if o.process_main {
                        relid
                    } else {
                        r.reltoastrelid
                    };
                    let base = cur.as_ref().unwrap_or(cat);
                    if target != 0
                        && let Some(n) =
                            crate::cluster::vacuum_full(ctx, base, target, o.verbose, notices)?
                    {
                        cur = Some(n);
                    }
                    continue;
                }
                // vacuum_rel: PROC_IN_VACUUM for lazy VACUUM in its own
                // transaction
                if own_xacts {
                    ctx.xact.set_in_vacuum(ctx.session.wraparound.get());
                }
                // The numbers VACUUM would write (a combined VACUUM ANALYZE
                // writes ANALYZE's, which are the same ones here).
                let mut todo = Vec::new();
                if o.process_main {
                    todo.push(relid);
                }
                if o.process_toast && r.reltoastrelid != 0 {
                    todo.push(r.reltoastrelid);
                }
                for rel in todo {
                    let base = cur.as_ref().unwrap_or(cat);
                    // dead_items_alloc: only one worker per index
                    if rel == relid
                        && o.nworkers > 0
                        && r.relpersistence == b't'
                        && o.index_cleanup != Some(Some(false))
                        && cat.indexes_of(relid).count() > 1
                    {
                        warning(
                            report!(
                                Warning,
                                sqlstate::WARNING,
                                "disabling parallel option of vacuum on \"%s\" --- cannot vacuum temporary tables in parallel",
                                &r.relname
                            ),
                            notices,
                        );
                    }
                    let start = crate::pgstat::now();
                    let (stats, live, dead) = lazy_vacuum_rel(ctx, base, rel, &o)?;
                    ctx.xact
                        .take_notices()
                        .into_iter()
                        .for_each(|w| warning(w, notices));
                    // pgstat_report_vacuum
                    if let Some(h) = &ctx.session.stats_hub {
                        h.report_vacuum(cat.db.oid, rel, live, dead, start, ctx.session.autovacuum);
                    }
                    for (id, pages, tuples, vis, frozen) in stats {
                        set_stats(cat, &mut cur, id, pages, tuples, Some(vis), frozen)?;
                    }
                }
                if o.process_main {
                    crate::brinutil::vacuum_cleanup(ctx, cur.as_ref().unwrap_or(cat), relid)?;
                }
            }
        }
        if o.analyze {
            if o.vacuum && o.full {
                continue;
            }
            // vacuum(): ANALYZE after VACUUM runs in a transaction of its
            // own, without PROC_IN_VACUUM
            if o.vacuum && own_xacts && r.relkind != b'p' {
                latest = Some(crate::indexcmds::commit_and_restart(ctx, cur.take())?);
            }
            let cat = latest.as_deref().unwrap_or(cx.cat);
            let Some(r) = cat.rel(relid) else {
                continue;
            };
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
            // analyze_rel: "We can ANALYZE any table except pg_statistic"
            if relid == 2619 {
                continue;
            }
            if !va_cols.is_empty() {
                validate_va_cols(cat, relid, &r.relname, va_cols)?;
            }
            // analyze_rel: the wrapper's ImportForeignStatistics first, as
            // the owner (it writes the statistics through SQL, on the
            // session's catalogs)
            // matches src/backend/commands/analyze.c analyze_rel
            if r.relkind == b'f' {
                let start = crate::pgstat::now();
                if let Some(c) = cur.take() {
                    ctx.session.set_catalog(std::sync::Arc::new(c));
                }
                let imported = {
                    let (octx, _restricted) = ctx.restricted_as(r.relowner);
                    let fcx = crate::copy::bare_cx(&octx);
                    let res = crate::fdw::routine_by_relid(cat, relid)?
                        .import_statistics(&fcx, relid, va_cols, o.verbose);
                    // (its messages and the restore functions' WARNINGs
                    // go out in order with ANALYZE's own)
                    (fcx.notices.take().into_iter())
                        .chain(ctx.session.notices.take())
                        .for_each(|w| warning(w, notices));
                    res?
                };
                cur = ctx
                    .session
                    .take_changed_catalog()
                    .map(|c| std::sync::Arc::try_unwrap(c).unwrap_or_else(|c| c.clone_snapshot()));
                if let Some(reltuples) = imported {
                    // pgstat_report_analyze(relation, reltuples, 0, ...)
                    if let Some(h) = &ctx.session.stats_hub {
                        let (live, dead) =
                            (ctx.session.stats.borrow()).analyze_counts(relid, reltuples as i64, 0);
                        h.report_analyze(
                            cat.db.oid,
                            relid,
                            live,
                            dead,
                            va_cols.is_empty(),
                            start,
                            ctx.session.autovacuum,
                        );
                    }
                    continue;
                }
            }
            if r.relkind == b'f'
                && crate::fdw::routine_by_relid(cat, relid)?
                    .analyze_table(&crate::copy::bare_cx(ctx), relid)?
                    .is_none()
            {
                // analyze_rel: the wrapper's AnalyzeForeignTable
                warning(
                    report!(
                        Warning,
                        sqlstate::WARNING,
                        "skipping \"%s\" --- cannot analyze this foreign table",
                        &r.relname
                    ),
                    notices,
                );
                continue;
            }
            // acquire_inherited_sample_rows: find_all_inheritors(...,
            // AccessShareLock) waits even under SKIP_LOCKED
            if r.relhassubclass {
                for c in cat.find_all_inheritors(relid).into_iter().skip(1) {
                    crate::lockcmds::lock_rel(ctx, c, storage::lmgr::ACCESS_SHARE)?;
                }
            }
            if r.relhassubclass && cat.inheritance_children(relid).is_empty() {
                let base = cur.as_ref().unwrap_or(cat);
                if let Some(n) = base.clear_has_subclass(ctx.xact, relid)? {
                    cur = Some(n);
                    ctx.xact.command_counter_increment()?;
                }
            }
            let had_children = r.relhassubclass && !cat.inheritance_children(relid).is_empty();
            if matches!(r.relkind, b'r' | b'm' | b'f') {
                // ponytail: relallvisible/relallfrozen as VACUUM (or a
                // former one) left them: there is no visibility map to count.
                let base = cur.as_ref().unwrap_or(cat);
                let start = crate::pgstat::now();
                let usage = Usage::start(ctx);
                if o.verbose {
                    analyzing(cat, r, false, notices);
                }
                let mut a =
                    crate::analyzestats::analyze_rel(ctx, base, relid, va_cols, false, o.verbose)?;
                ctx.xact
                    .take_notices()
                    .into_iter()
                    .for_each(|w| warning(w, notices));
                analyze_report(ctx, cat, r, &usage, o.verbose, notices);
                // pgstat_report_analyze
                if let Some(h) = &ctx.session.stats_hub {
                    let (live, dead) = (ctx.session.stats.borrow()).analyze_counts(
                        relid,
                        a.totalrows as i64,
                        a.deadrows as i64,
                    );
                    h.report_analyze(
                        cat.db.oid,
                        relid,
                        live,
                        dead,
                        va_cols.is_empty(),
                        start,
                        ctx.session.autovacuum,
                    );
                }
                let (pages, totalrows) = (a.pages, a.totalrows);
                let index_rows = std::mem::take(&mut a.index_rows);
                store_analyzed(ctx, cat, &mut cur, a, notices)?;
                set_stats(cat, &mut cur, relid, pages, totalrows as f32, None, None)?;
                // do_analyze_rel: "Same for indexes", unless VACUUM did them
                if !o.vacuum {
                    let c = ctx.xact.cluster();
                    for (ind, n) in index_rows {
                        let blocks = c.nblocks(cat.locator(c, ind)?)?;
                        set_stats(cat, &mut cur, ind, blocks as i32, n as f32, None, None)?;
                    }
                }
            }
            // do_analyze_rel's second pass over an inheritance tree
            if had_children {
                let base = cur.as_ref().unwrap_or(cat);
                let usage = Usage::start(ctx);
                if o.verbose {
                    analyzing(cat, r, true, notices);
                }
                let a =
                    crate::analyzestats::analyze_rel(ctx, base, relid, va_cols, true, o.verbose)?;
                ctx.xact
                    .take_notices()
                    .into_iter()
                    .for_each(|w| warning(w, notices));
                analyze_report(ctx, cat, r, &usage, o.verbose, notices);
                let total = a.totalrows;
                store_analyzed(ctx, cat, &mut cur, a, notices)?;
                if r.relkind == b'p' {
                    // vac_update_relstats(-1, totalrows, 0, 0): the live
                    // rows of the partitions
                    set_stats(cat, &mut cur, relid, -1, total as f32, Some((0, 0)), None)?;
                }
            } else if r.relkind == b'p' && r.relhassubclass {
                // no partitions left: do_analyze_rel still stores 0 rows
                if o.verbose {
                    let usage = Usage::start(ctx);
                    analyzing(cat, r, true, notices);
                    analyze_report(ctx, cat, r, &usage, true, notices);
                }
                set_stats(cat, &mut cur, relid, -1, 0.0, Some((0, 0)), None)?;
            }
            if r.relkind == b'p'
                && let Some(h) = &ctx.session.stats_hub
            {
                let start = crate::pgstat::now();
                h.report_analyze(
                    cat.db.oid,
                    relid,
                    0,
                    0,
                    va_cols.is_empty(),
                    start,
                    ctx.session.autovacuum,
                );
            }
        }
    }
    // The last relation's transaction ends here too: the statement's own
    // commit would apply its changes over catalogs newer than it read.
    if own_xacts {
        latest = Some(crate::indexcmds::commit_and_restart(ctx, cur.take())?);
    }
    if o.vacuum && !o.skip_database_stats {
        let w = cur
            .as_ref()
            .unwrap_or(latest.as_deref().unwrap_or(cat))
            .vac_update_datfrozenxid(ctx.xact)?;
        w.into_iter().for_each(|w| warning(w, notices));
    }
    Ok(cur)
}

/// Write what one ANALYZE pass found: the column statistics, the
/// WARNINGs and `statext_store`'s rows.
fn store_analyzed(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    cur: &mut Option<CatalogSnapshot>,
    a: crate::analyzestats::Analyzed,
    notices: &mut Vec<PgError>,
) -> Result<()> {
    if !a.stats.is_empty() {
        let base = cur.as_ref().unwrap_or(cat);
        *cur = Some(base.put_statistics(ctx.xact, a.stats)?);
    }
    for w in a.warnings {
        warning(w, notices);
    }
    for t in a.ext {
        *cur = Some(cur.as_ref().unwrap_or(cat).put_statext_data(ctx.xact, t)?);
    }
    Ok(())
}

/// `pg_am` OIDs of btree and brin (the others come from storage).
const BTREE_AM_OID: Oid = 403;
const BRIN_AM_OID: Oid = 3580;

/// One relation's `vac_update_relstats` values: relpages, reltuples,
/// (relallvisible, relallfrozen), (relfrozenxid, relminmxid).
type RelStats = (Oid, i32, f32, (i32, i32), Option<(u32, u32)>);

/// `vacuum_rel` → `heap_vacuum_rel` for one table (or TOAST table): both
/// heap passes with every index's bulk delete between them
/// (`lazy_vacuum_all_indexes`), the cleanup pass
/// (`lazy_cleanup_all_indexes`), truncation of empty tail pages, and the
/// `pg_class` values to write, its indexes' (`update_relstats_all_indexes`)
/// then the table's.
fn lazy_vacuum_rel(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    o: &Opts,
) -> Result<(Vec<RelStats>, i64, i64)> {
    use storage::{gin::GIN_AM_OID, gist::GIST_AM_OID, hash::HASH_AM_OID, spgist::SPGIST_AM_OID};
    let usage = Usage::start(ctx);
    let c = ctx.xact.cluster();
    let r = cat.rel(relid).unwrap();
    let loc = cat.locator(c, relid)?;
    let reloption = |name: &str| -> Option<String> {
        (r.reloptions.iter().flatten()).find_map(|x| {
            x.split_once('=')
                .filter(|(n, _)| *n == name)
                .map(|(_, v)| v.to_string())
        })
    };
    let mut index_cleanup = match o.index_cleanup {
        Some(v) => v,
        None => reloption("vacuum_index_cleanup")
            .filter(|v| !v.eq_ignore_ascii_case("auto"))
            .and_then(|v| crate::utility::guc_bool(&v)),
    };
    // matches commands/vacuum.c vacuum_rel: the reloption, else the GUC.
    let truncate = o.truncate.unwrap_or_else(|| {
        reloption("vacuum_truncate")
            .or_else(|| ctx.guc.guc().get("vacuum_truncate"))
            .and_then(|v| crate::utility::guc_bool(&v))
            .unwrap_or(true)
    });
    storage::injection_point!(
        ctx.xact,
        match index_cleanup {
            None => "vacuum-index-cleanup-auto",
            Some(false) => "vacuum-index-cleanup-disabled",
            Some(true) => "vacuum-index-cleanup-enabled",
        }
    )?;
    storage::injection_point!(
        ctx.xact,
        match truncate {
            false => "vacuum-truncate-disabled",
            true => "vacuum-truncate-enabled",
        }
    )?;
    let indexes: Vec<(Oid, Oid)> = (cat.indexes_of(relid))
        .filter_map(|i| {
            cat.rel(i.indexrelid)
                .map(|ir| (i.indexrelid, cat.am_kind(ir.relam)))
        })
        .collect();
    // An index whose entries we can't remove: dead line pointers stay dead
    // (never reused), as with INDEX_CLEANUP OFF.
    let known = [
        BTREE_AM_OID,
        HASH_AM_OID,
        GIST_AM_OID,
        GIN_AM_OID,
        SPGIST_AM_OID,
        BRIN_AM_OID,
        catalog::EXT_AM_KIND,
    ];
    if indexes.iter().any(|(_, am)| !known.contains(am)) {
        index_cleanup = Some(false);
    }
    // vacuum(): FREEZE is all ages 0, else the GUCs
    let age = |n: &str| ctx.guc.guc().int(n).max(0) as u32;
    let freeze_ages = if o.freeze {
        [0; 4]
    } else {
        [
            age("vacuum_freeze_min_age"),
            age("vacuum_freeze_table_age"),
            age("vacuum_multixact_freeze_min_age"),
            age("vacuum_multixact_freeze_table_age"),
        ]
    };
    let params = storage::vacuumlazy::Params {
        index_cleanup,
        disable_page_skipping: o.disable_page_skipping,
        freeze_ages,
        freeze_max_ages: [
            age("autovacuum_freeze_max_age"),
            age("autovacuum_multixact_freeze_max_age"),
        ],
        failsafe_ages: [
            age("vacuum_failsafe_age"),
            age("vacuum_multixact_failsafe_age"),
        ],
        relfrozenxid: r.relfrozenxid,
        relminmxid: r.relminmxid,
        nindexes: indexes.len(),
        old_rel_pages: r.relpages.max(0) as u32,
        old_rel_tuples: r.reltuples as f64,
    };
    let no_session = &crate::funccmds::ExtCx::new(None);
    let mwm = ctx.guc.guc().int("maintenance_work_mem").max(64) as usize;
    // (index pages, index tuples) of each bulk delete
    let mut istats: Vec<Option<(u32, f64)>> = vec![None; indexes.len()];
    // btree: all of btbulkdelete's stats, for btvacuumcleanup
    let mut btstats: Vec<Option<storage::nbtree::vacuum::Stats>> = vec![None; indexes.len()];
    // an extension's access method: ambulkdelete's stats, for amvacuumcleanup
    let mut extstats: Vec<Option<ext::indexam::VacuumStats>> = vec![None; indexes.len()];
    // GetAccessStrategy(BAS_VACUUM): BUFFER_USAGE_LIMIT, else the GUC
    let ring_kb = if o.ring_kb >= 0 {
        o.ring_kb
    } else {
        ctx.guc.guc().int("vacuum_buffer_usage_limit")
    };
    let _ring = ctx
        .xact
        .cluster()
        .io
        .vacuum_ring(ring_kb, ctx.guc.guc().int("shared_buffers") as usize);
    let out = {
        let mut bulk = |gone: &std::collections::HashSet<storage::Tid>| -> Result<()> {
            for (k, &(i, am)) in indexes.iter().enumerate() {
                // vacuum_delay_point between index scans, outside the pool
                ctx.xact.vacuum_delay_point(false)?;
                let iloc = cat.locator(c, i)?;
                istats[k] = match am {
                    BTREE_AM_OID => {
                        let bt = crate::partsupport::btree(cat, c, i)?;
                        let s =
                            storage::nbtree::vacuum::bulk_delete(ctx.xact, &bt, gone, btstats[k])?;
                        btstats[k] = Some(s);
                        Some((s.num_pages, s.num_index_tuples))
                    }
                    HASH_AM_OID => {
                        let h = crate::hashutil::hash_index(cat, c, i)?;
                        let s = storage::hash::vacuum::bulk_delete(ctx.xact, &h.ix, gone)?;
                        Some((c.nblocks(iloc)?, s.num_index_tuples))
                    }
                    SPGIST_AM_OID => {
                        let s = crate::spgistutil::spgist_index(cat, c, i)?;
                        let kept = storage::spgist::vacuum::bulk_delete(ctx.xact, &s, gone)?;
                        Some((c.nblocks(iloc)?, kept))
                    }
                    GIN_AM_OID => {
                        let g = crate::ginutil::gin_info(cat, c, i, no_session)?;
                        let s = storage::gin::vacuum::bulk_delete(c, &g.ix, gone, mwm)?;
                        Some((s.num_pages, s.num_index_tuples))
                    }
                    GIST_AM_OID => {
                        let g = crate::gistutil::gist_index(cat, c, i)?;
                        let s = storage::gist::vacuum::vacuum_scan(c, &g, Some(gone))?;
                        Some((s.num_pages, s.num_index_tuples))
                    }
                    catalog::EXT_AM_KIND => {
                        if let Some(a) = crate::extam::am_of(cat, i) {
                            let dead = &mut |t| gone.contains(&t);
                            let s =
                                crate::extam::bulk_delete(cat, ctx.xact, a, i, extstats[k], dead)?;
                            extstats[k] = Some(s);
                        }
                        None
                    }
                    _ => None,
                };
            }
            Ok(())
        };
        storage::vacuumlazy::vacuum_heap(ctx.xact, loc, &params, &mut bulk)?
    };
    let mut updates = Vec::new();
    if out.do_index_cleanup {
        let estimated = out.scanned_pages < out.rel_pages;
        let heap_tuples = out.new_rel_tuples;
        let clamp = |n: f64| {
            if !estimated && n > heap_tuples {
                heap_tuples
            } else {
                n
            }
        };
        for (k, &(i, am)) in indexes.iter().enumerate() {
            ctx.xact.vacuum_delay_point(false)?;
            let iloc = cat.locator(c, i)?;
            let s = match am {
                BTREE_AM_OID => {
                    let bt = crate::partsupport::btree(cat, c, i)?;
                    let s = storage::nbtree::vacuum::cleanup(
                        ctx.xact,
                        &bt,
                        btstats[k],
                        heap_tuples,
                        estimated,
                    )?;
                    if s.is_some() {
                        btstats[k] = s;
                    }
                    s.filter(|s| !s.estimated)
                        .map(|s| (s.num_pages, s.num_index_tuples))
                }
                HASH_AM_OID => istats[k],
                SPGIST_AM_OID => match istats[k] {
                    Some((p, n)) => Some((p, clamp(n))),
                    None => {
                        let s = crate::spgistutil::spgist_index(cat, c, i)?;
                        let none = std::collections::HashSet::new();
                        let kept = storage::spgist::vacuum::bulk_delete(ctx.xact, &s, &none)?;
                        Some((c.nblocks(iloc)?, clamp(kept)))
                    }
                },
                GIN_AM_OID => {
                    let g = crate::ginutil::gin_info(cat, c, i, no_session)?;
                    let s = storage::gin::vacuum::cleanup(c, &g.ix, heap_tuples, mwm)?;
                    // estimated_count is the heap's
                    (!estimated).then_some((s.num_pages, s.num_index_tuples))
                }
                GIST_AM_OID => {
                    let g = crate::gistutil::gist_index(cat, c, i)?;
                    let prior = istats[k].map(|(p, n)| storage::gist::vacuum::Stats {
                        num_pages: p,
                        num_index_tuples: n,
                        ..Default::default()
                    });
                    let s = storage::gist::vacuum::cleanup(c, &g, prior, heap_tuples, estimated)?;
                    Some((s.num_pages, s.num_index_tuples))
                }
                catalog::EXT_AM_KIND => match crate::extam::am_of(cat, i) {
                    Some(a) => crate::extam::vacuum_cleanup(cat, ctx.xact, a, i, extstats[k])?
                        .filter(|s| !s.estimated_count)
                        .map(|s| (s.num_pages, s.num_index_tuples)),
                    None => None,
                },
                _ => None,
            };
            if let Some((p, n)) = s {
                updates.push((i, p as i32, n as f32, (0, 0), None));
            }
        }
    }
    // lazy_truncate_heap: only if AccessExclusiveLock is free right now
    let mut pages = out.rel_pages;
    let orig_pages = pages;
    if out.failsafe {
        // lazy_check_wraparound_failsafe
        let nsp = cat
            .namespace(r.relnamespace)
            .map_or("", |n| n.nspname.as_str());
        let db = (cat.rows.database.iter())
            .find(|d| d.oid == cat.db.oid)
            .map_or("", |d| d.datname.as_str());
        ctx.xact.notice(
            report!(
                Warning,
                sqlstate::WARNING,
                "bypassing nonessential maintenance of table \"%s.%s.%s\" as a failsafe after %d index scans",
                db,
                nsp,
                &r.relname,
                out.index_scans as i32
            )
            .detail("The table's relfrozenxid or relminmxid is too far in the past.", args![])
            .hint("Consider increasing configuration parameter \"maintenance_work_mem\" or \"autovacuum_work_mem\".\nYou might also need to consider other ways for VACUUM to keep up with the allocation of transaction IDs.", args![]),
        );
    }
    if truncate && !out.failsafe && storage::vacuumlazy::should_truncate(&out) {
        let db = if r.relisshared { 0 } else { cat.db.oid };
        let got = ctx
            .xact
            .try_lock_relation(db, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        if got != storage::lmgr::Got::No {
            pages = storage::vacuumlazy::truncate(ctx.xact, loc, &out)?;
        }
    }
    let (vis, frozen) = storage::heapam::visibilitymap_count(c, loc)?;
    let vis = vis.min(pages);
    let frozen = frozen.min(vis);
    // (after the indexes', as heap_vacuum_rel's vac_update_relstats)
    updates.push((
        relid,
        pages as i32,
        out.new_live_tuples as f32,
        (vis as i32, frozen as i32),
        Some((out.new_frozen_xid, out.new_min_mxid)),
    ));
    if o.verbose {
        // heap_vacuum_rel's `if (verbose)` start message (shown after the
        // pass: aggressiveness is only known by then)
        let (db, nsp) = names_of(cat, r);
        let m = errors::Msg {
            id: if out.aggressive {
                "aggressively vacuuming \"%s.%s.%s\""
            } else {
                "vacuuming \"%s.%s.%s\""
            },
            args: args![db, nsp, r.relname.clone()],
        };
        ctx.xact.notice(report!(
            Info,
            sqlstate::SUCCESSFUL_COMPLETION,
            "%s",
            m.render()
        ));
        if pages < orig_pages {
            // lazy_truncate_heap's INFO, with vacuum_error_callback's context
            let (db, nsp) = names_of(cat, r);
            let _ = db;
            let mut e = report!(
                Info,
                sqlstate::SUCCESSFUL_COMPLETION,
                "table \"%s\": truncated %u to %u pages",
                r.relname.clone(),
                orig_pages,
                pages
            );
            e.context = Some(errors::Msg {
                id: "while truncating relation \"%s.%s\" to %u blocks",
                args: args![nsp, r.relname.clone(), pages],
            });
            ctx.xact.notice(e);
        }
    }
    // ponytail: the dead-item store's size is estimated (stock's is a
    // TidStore's allocation); one reset per index scan, or one for dead
    // items left in the heap.
    let resets = out.index_scans.max(u32::from(out.lpdead_items > 0));
    let used = if out.lpdead_items > 0 {
        21_000.0 + 1_800.0 * f64::from(out.lpdead_item_pages)
    } else {
        21_000.0
    };
    let mem = errors::Msg {
        id: if resets == 1 {
            "memory usage: dead item storage %.2f MB accumulated across %d reset (limit %.2f MB each)\n"
        } else {
            "memory usage: dead item storage %.2f MB accumulated across %d resets (limit %.2f MB each)\n"
        },
        args: args![used / (1024.0 * 1024.0), resets as i32, mwm as f64 / 1024.0],
    }
    .render();
    if let Some(text) = usage.due(ctx, false, o.verbose, &mem) {
        let names: Vec<(String, storage::nbtree::vacuum::Stats)> = (indexes.iter())
            .zip(&btstats)
            .filter_map(|(&(i, _), s)| Some((cat.rel(i)?.relname.clone(), (*s)?)))
            .collect();
        let report = vacuum_report(ctx, cat, r, &out, pages, &names, o.verbose) + &text;
        if o.verbose {
            ctx.xact
                .notice(report!(Info, sqlstate::SUCCESSFUL_COMPLETION, "%s", report));
        } else {
            ctx.xact
                .notice(report!(Log, sqlstate::SUCCESSFUL_COMPLETION, "%s", report));
        }
    }
    // new_live_tuples and recently_dead_tuples (+ missed_dead_tuples)
    let live = out.new_live_tuples as i64;
    let dead = (out.new_rel_tuples - out.new_live_tuples.max(0.0)) as i64;
    Ok((updates, live, dead))
}

/// `validate_va_cols_list`.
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
    if name.starts_with("pg_") && !ctx.guc.guc().bool("allow_system_table_mods") {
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
            let value = def_string(d)?;
            check_tablespace_option(&d.defname, &value)?;
            v.push(format!("{}={}", d.defname, value));
        }
        Ok(v)
    };
    cx.cat
        .create_tablespace(ctx.xact, name, owner, &location, options)?;
    ctx.xact.command_counter_increment()?;
    Ok(())
}

/// `tablespace_reloptions` validation (reloptions.c `parse_one_reloption`)
/// of one `name=value`: reals 0..DBL_MAX, the IO concurrencies 0..1000.
pub(crate) fn check_tablespace_option(name: &str, value: &str) -> Result<()> {
    let real = name.ends_with("_page_cost");
    let (lo, hi) = if real { (0.0, f64::MAX) } else { (0.0, 1000.0) };
    let v = if real {
        value.trim().parse::<f64>().ok()
    } else {
        // parse_int: a fraction rounds (rint)
        let t = value.trim();
        t.parse::<i64>().map(|i| i as f64).ok().or_else(|| {
            let f = t.parse::<f64>().ok()?;
            (f.abs() < 2147483648.0).then(|| f.round_ties_even())
        })
    };
    let Some(v) = v else {
        return Err(if real {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid value for floating point option \"%s\": %s", name, value
            )
        } else {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid value for integer option \"%s\": %s", name, value
            )
        });
    };
    if v < lo || v > hi {
        let e = error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "value %s out of bounds for option \"%s\"", value, name
        );
        return Err(if real {
            e.detail("Valid values are between \"%f\" and \"%f\".", args![lo, hi])
        } else {
            e.detail(
                "Valid values are between \"%d\" and \"%d\".",
                args![lo as i64, hi as i64],
            )
        });
    }
    Ok(())
}

/// `AlterTableMoveAll`: ALTER TABLE/INDEX/MATERIALIZED VIEW ALL IN TABLESPACE.
fn alter_table_move_all(
    cx: &Cx,
    stmt: &ast::AlterTableMoveAllStmt,
    ctx: &QueryCtx,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    use ast::ObjectType as O;
    let cat = cx.cat;
    let roles = (stmt.roles.iter())
        .map(|r| crate::tablecmds::role_oid(cat, ctx, r))
        .collect::<Result<Vec<_>>>()?;
    if !matches!(stmt.objtype, O::Table | O::Index | O::Matview) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "only tables, indexes, and materialized views exist in tablespaces"
        ));
    }
    let find = |n: &str| {
        cat.tablespace_by_name(ctx.xact, n)?.ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "tablespace \"%s\" does not exist", n
            )
        })
    };
    let orig = find(&stmt.orig_tablespacename)?;
    let new = find(&stmt.new_tablespacename)?;
    if orig.oid == storage::smgr::GLOBAL_TABLESPACE || new.oid == storage::smgr::GLOBAL_TABLESPACE {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot move relations in to or out of pg_global tablespace"
        ));
    }
    if new.oid != cat.db.tablespace && !cat.tablespace_create_ok(&new, ctx.role) {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied for tablespace %s", &new.spcname
        ));
    }
    let norm = |o: Oid| if o == cat.db.tablespace { 0 } else { o };
    let (orig_oid, new_oid) = (norm(orig.oid), norm(new.oid));
    if orig_oid == new_oid {
        return Ok(None);
    }
    let mut rels: Vec<&catalog::PgClass> = (cat.rows.class.iter())
        .filter(|r| r.reltablespace == orig_oid)
        .filter(|r| {
            // not the catalogs, shared or temporary relations, nor TOAST
            r.relnamespace != catalog::PG_CATALOG_NAMESPACE
                && !r.relisshared
                && r.relpersistence != b't'
                && r.relnamespace != 99
        })
        .filter(|r| match stmt.objtype {
            O::Table => matches!(r.relkind, b'r' | b'p'),
            O::Index => matches!(r.relkind, b'i' | b'I'),
            _ => r.relkind == b'm',
        })
        .filter(|r| roles.is_empty() || roles.contains(&r.relowner))
        .collect();
    rels.sort_by_key(|r| r.oid);
    for r in &rels {
        if !crate::aclchk::owns(ctx, r.relowner) {
            return Err(crate::aclchk::not_owner_error(
                crate::aclchk::relkind_objtype(r.relkind),
                &r.relname,
            ));
        }
    }
    if rels.is_empty() {
        notices.push(report!(
            Notice,
            sqlstate::NO_DATA_FOUND,
            "no matching relations in tablespace \"%s\" found",
            if orig_oid == 0 {
                "(database default)"
            } else {
                orig.spcname.as_str()
            }
        ));
        return Ok(None);
    }
    let mut cur: Option<CatalogSnapshot> = None;
    for r in rels {
        let at = ast::AlterTableStmt {
            relation: ast::RangeVar {
                catalogname: None,
                schemaname: cat.namespace(r.relnamespace).map(|n| n.nspname.clone()),
                relname: r.relname.clone(),
                inh: true,
                relpersistence: b'p',
                alias: None,
                location: -1,
            },
            cmds: vec![ast::AlterTableCmd {
                subtype: ast::AlterTableType::SetTableSpace,
                name: Some(stmt.new_tablespacename.clone()),
                ..Default::default()
            }],
            objtype: stmt.objtype,
            missing_ok: false,
        };
        let inner = cx.with_cat(cur.as_ref().unwrap_or(cat));
        if let Some(next) = crate::tablecmds::alter_table(&inner, &at, ctx, notices)? {
            cur = Some(next);
        }
        ctx.xact.command_counter_increment()?;
    }
    Ok(cur)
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
    // Prevent new shared dependencies while we drop the tablespace (no
    // retry: stock keeps the OID it looked up, even if renamed meanwhile).
    let got =
        (cx.cat).lock_object_here(ctx.xact, 1213, spc.oid, storage::lmgr::ACCESS_EXCLUSIVE)?;
    // the relations the holder made there
    let fresh = match got {
        storage::lmgr::Got::Waited => cx.cat.reread(ctx.xact, catalog::PG_CLASS_RELID)?,
        _ => None,
    };
    let cat = fresh.as_ref().unwrap_or(cx.cat);
    // checkSharedDependencies: relations without files in the tablespace
    let q = |s: &str| guc::quote_identifier(s, false);
    let mut lines: Vec<String> = Vec::new();
    let mut deps = cat.tablespace_dependents(ctx.xact, spc.oid)?;
    deps.sort_by_key(|d| (d.1, d.0));
    for (_, id) in deps {
        let Some(r) = cat.rel(id) else { continue };
        let kind = if matches!(r.relkind, b'i' | b'I') {
            "index"
        } else {
            "table"
        };
        let nsp = (!cat.relation_is_visible(ctx.search_path, id))
            .then(|| cat.namespace(r.relnamespace).map(|n| n.nspname.clone()))
            .flatten();
        lines.push(match nsp {
            Some(n) => format!("tablespace for {kind} {}.{}", q(&n), q(&r.relname)),
            None => format!("tablespace for {kind} {}", q(&r.relname)),
        });
    }
    if !lines.is_empty() {
        return Err(error!(
            sqlstate::DEPENDENT_OBJECTS_STILL_EXIST,
            "tablespace \"%s\" cannot be dropped because some objects depend on it", name
        )
        .detail("%s", args![lines.join("\n")]));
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

/// The buffer and WAL usage and the clock when an autovacuum VACUUM or
/// ANALYZE of one table began, for its log report.
struct Usage {
    at: std::time::Instant,
    buf: storage::bufmgr::BufferUsage,
    wal: storage::xlog::WalUsage,
}

impl Usage {
    fn start(ctx: &QueryCtx) -> Usage {
        Usage {
            at: std::time::Instant::now(),
            buf: ctx.xact.cluster().io.buffer_usage(),
            wal: ctx.xact.cluster().io.wal_usage(),
        }
    }

    /// In an autovacuum worker that ran at least
    /// `log_autovacuum_min_duration` (`log_autoanalyze_min_duration`; 0:
    /// always; -1: never): the report's
    /// closing lines (read/write rates, buffer and WAL usage).
    // matches src/backend/access/heap/vacuumlazy.c heap_vacuum_rel and
    // src/backend/commands/analyze.c do_analyze_rel
    // ponytail: "system usage" has no CPU times (no per-thread rusage).
    fn due(&self, ctx: &QueryCtx, analyze: bool, verbose: bool, extra: &str) -> Option<String> {
        let (v, a) = ctx.session.autovacuum_log_ms.get();
        let min = if analyze { a } else { v };
        let secs = self.at.elapsed().as_secs_f64();
        if !verbose
            && (!ctx.session.autovacuum || min < 0 || (min > 0 && secs * 1000.0 < f64::from(min)))
        {
            return None;
        }
        let b = ctx.xact.cluster().io.buffer_usage();
        let w = ctx.xact.cluster().io.wal_usage();
        let (hits, reads, dirtied) = (
            b.hits - self.buf.hits,
            b.reads - self.buf.reads,
            b.dirtied - self.buf.dirtied,
        );
        let mb = |n: u64| {
            if secs > 0.0 {
                (storage::BLCKSZ as u64 * n) as f64 / (1024.0 * 1024.0) / secs
            } else {
                0.0
            }
        };
        let m = |id: &'static str, args: Vec<errors::Arg>| errors::Msg { id, args }.render();
        Some(
            m(
                "avg read rate: %.3f MB/s, avg write rate: %.3f MB/s\n",
                args![mb(reads), mb(dirtied)],
            ) + &m(
                "buffer usage: %lld hits, %lld reads, %lld dirtied\n",
                args![hits, reads, dirtied],
            ) + &m(
                "WAL usage: %lld records, %lld full page images, %llu bytes, %llu full page image bytes, %lld buffers full\n",
                args![
                    w.records - self.wal.records,
                    w.fpi - self.wal.fpi,
                    w.bytes - self.wal.bytes,
                    w.fpi_bytes - self.wal.fpi_bytes,
                    0u64
                ],
            )
            + extra
            // pg_rusage_show: no per-thread CPU times here
            + &format!(
                "system usage: CPU: user: 0.00 s, system: 0.00 s, elapsed: {:.2} s",
                secs
            ),
        )
    }
}

/// do_analyze_rel's `analyzing "%s.%s"` INFO.
fn analyzing(cat: &CatalogSnapshot, r: &catalog::PgClass, inh: bool, notices: &mut Vec<PgError>) {
    let nsp = cat
        .namespace(r.relnamespace)
        .map_or("", |n| n.nspname.as_str());
    let id = if inh {
        "analyzing \"%s.%s\" inheritance tree"
    } else {
        "analyzing \"%s.%s\""
    };
    let m = errors::Msg {
        id,
        args: args![nsp.to_string(), r.relname.clone()],
    };
    notices.push(report!(
        Info,
        sqlstate::SUCCESSFUL_COMPLETION,
        "%s",
        m.render()
    ));
}

/// do_analyze_rel's closing report: INFO for VERBOSE, else a LOG from an
/// autovacuum worker when it ran long enough.
fn analyze_report(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    r: &catalog::PgClass,
    usage: &Usage,
    verbose: bool,
    notices: &mut Vec<PgError>,
) {
    let Some(text) = usage.due(ctx, true, verbose, "") else {
        return;
    };
    let (db, nsp) = names_of(cat, r);
    let head = errors::Msg {
        id: if ctx.session.autovacuum {
            "automatic analyze of table \"%s.%s.%s\"\n"
        } else {
            "finished analyzing table \"%s.%s.%s\"\n"
        },
        args: args![db, nsp, r.relname.clone()],
    };
    let report = head.render() + &text;
    notices.push(if verbose {
        report!(Info, sqlstate::SUCCESSFUL_COMPLETION, "%s", report)
    } else {
        report!(Log, sqlstate::SUCCESSFUL_COMPLETION, "%s", report)
    });
}

/// The database and schema names of `r`.
fn names_of(cat: &CatalogSnapshot, r: &catalog::PgClass) -> (String, String) {
    let nsp = cat
        .namespace(r.relnamespace)
        .map_or("", |n| n.nspname.as_str());
    let db = (cat.rows.database.iter())
        .find(|d| d.oid == cat.db.oid)
        .map_or("", |d| d.datname.as_str());
    (db.to_string(), nsp.to_string())
}

/// `heap_vacuum_rel`'s log report up to the index lines (`pages`: the
/// table's pages after truncation; `indexes`: the btree indexes' names
/// and stats).
// matches src/backend/access/heap/vacuumlazy.c heap_vacuum_rel
// ponytail: only btree indexes get their "index ..." line.
fn vacuum_report(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    r: &catalog::PgClass,
    out: &storage::vacuumlazy::Outcome,
    pages: u32,
    indexes: &[(String, storage::nbtree::vacuum::Stats)],
    verbose: bool,
) -> String {
    let m = |id: &'static str, args: Vec<errors::Arg>| errors::Msg { id, args }.render();
    let (db, nsp) = names_of(cat, r);
    let head = match (ctx.session.wraparound.get(), out.aggressive) {
        _ if verbose => "finished vacuuming \"%s.%s.%s\": index scans: %d\n",
        (true, true) => {
            "automatic aggressive vacuum to prevent wraparound of table \"%s.%s.%s\": index scans: %d\n"
        }
        (true, false) => {
            "automatic vacuum to prevent wraparound of table \"%s.%s.%s\": index scans: %d\n"
        }
        (false, true) => "automatic aggressive vacuum of table \"%s.%s.%s\": index scans: %d\n",
        (false, false) => "automatic vacuum of table \"%s.%s.%s\": index scans: %d\n",
    };
    let orig = out.rel_pages;
    let pct = |n: u32| {
        if orig == 0 {
            100.0
        } else {
            100.0 * f64::from(n) / f64::from(orig)
        }
    };
    let c = ctx.xact.cluster();
    let mut t = m(
        head,
        args![db, nsp, r.relname.clone(), out.index_scans as i32],
    );
    t += &m(
        "pages: %u removed, %u remain, %u scanned (%.2f%% of total), %u eagerly scanned\n",
        args![
            orig - pages.min(orig),
            pages,
            out.scanned_pages,
            pct(out.scanned_pages),
            0u32
        ],
    );
    t += &m(
        "tuples: %lld removed, %lld remain, %lld are dead but not yet removable\n",
        args![
            out.tuples_deleted as i64,
            out.new_rel_tuples as i64,
            out.recently_dead_tuples as i64
        ],
    );
    let next = c.next_full_xid() as u32;
    t += &m(
        "removable cutoff: %u, which was %d XIDs old when operation ended\n",
        args![out.oldest_xmin, next.wrapping_sub(out.oldest_xmin) as i32],
    );
    let ahead = |new: u32, old: u32| new.wrapping_sub(old) as i32;
    if out.new_frozen_xid != 0 && ahead(out.new_frozen_xid, r.relfrozenxid) > 0 {
        t += &m(
            "new relfrozenxid: %u, which is %d XIDs ahead of previous value\n",
            args![
                out.new_frozen_xid,
                ahead(out.new_frozen_xid, r.relfrozenxid)
            ],
        );
    }
    if out.new_min_mxid != 0 && ahead(out.new_min_mxid, r.relminmxid) > 0 {
        t += &m(
            "new relminmxid: %u, which is %d MXIDs ahead of previous value\n",
            args![out.new_min_mxid, ahead(out.new_min_mxid, r.relminmxid)],
        );
    }
    t += &m(
        "frozen: %u pages from table (%.2f%% of total) had %lld tuples frozen\n",
        args![
            out.frozen_pages,
            pct(out.frozen_pages),
            out.tuples_frozen as i64
        ],
    );
    t += &m(
        "visibility map: %u pages set all-visible, %u pages set all-frozen (%u were all-visible)\n",
        args![
            out.vm_new_visible,
            out.vm_new_visible_frozen + out.vm_new_frozen,
            out.vm_new_frozen
        ],
    );
    let lp = args![
        out.lpdead_item_pages,
        pct(out.lpdead_item_pages),
        out.lpdead_items as i64
    ];
    if out.do_index_vacuuming {
        t += &m(
            if indexes.is_empty() && cat.indexes_of(r.oid).next().is_none() || out.index_scans == 0
            {
                "index scan not needed: "
            } else {
                "index scan needed: "
            },
            vec![],
        );
        t += &m(
            "%u pages from table (%.2f%% of total) had %lld dead item identifiers removed\n",
            lp,
        );
    } else {
        t += &m(
            if out.failsafe {
                "index scan bypassed by failsafe: "
            } else {
                "index scan bypassed: "
            },
            vec![],
        );
        t += &m(
            "%u pages from table (%.2f%% of total) have %lld dead item identifiers\n",
            lp,
        );
    }
    for (name, s) in indexes {
        t += &m(
            "index \"%s\": pages: %u in total, %u newly deleted, %u currently deleted, %u reusable\n",
            args![
                name.clone(),
                s.num_pages,
                s.pages_newly_deleted,
                s.pages_deleted,
                s.pages_free
            ],
        );
    }
    t
}

/// A dropped relation's file: gone, or the tombstone left until the next
/// checkpoint.
fn dropped(smgr: &storage::smgr::Smgr, loc: &storage::RelFileLocator) -> bool {
    !smgr.exists(loc, storage::Fork::Main) || smgr.is_tombstone(loc)
}
