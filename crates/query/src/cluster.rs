//! CLUSTER, REPACK and VACUUM FULL (src/backend/commands/repack.c
//! `ExecRepack`, `cluster_rel`, `rebuild_relation`, `copy_table_data`).
//!
//! The rows not dead to every snapshot are copied with their headers
//! ([`storage::rewriteheap`]), in index order for CLUSTER and REPACK USING
//! INDEX and in heap order otherwise, into a new relfilenode (and a new
//! TOAST table) by the same catalog machinery as ALTER TABLE's rewrite;
//! then the indexes are rebuilt. A system catalog keeps its TOAST table
//! (new files for it and its index); a mapped one (pg_class, the shared
//! catalogs...) gets its new file through `pg_filenode.map` at commit
//! (`CatalogSnapshot::rewrite_table`).
//!
//! REPACK (CONCURRENTLY) copies the rows visible at a logical decoding
//! snapshot's consistent point under a ShareUpdateExclusiveLock, builds the
//! indexes, applies the changes decoded since ([`crate::repack`]), then
//! takes AccessExclusiveLock for a last catch-up; the new files become
//! the table's at commit.
// ponytail: no VERBOSE report (its
// plan and CPU numbers can't match); everything of a multi-table command
// runs in the one transaction (stock commits per table).

use crate::QueryCtx;
use crate::aclchk::{aclcheck_error, relkind_objtype};
use crate::analyze::Cx;
use crate::exec::expr::Row;
use crate::utility::UtilityResult;
use catalog::{CatalogSnapshot, MaskHow};
use errors::{PgError, Result, error, report, sqlstate};
use parser::ast::{self, RepackCommand, RepackStmt, Stmt};
use storage::nbtree::scan::BtScan;
use storage::{Oid, heapam};

const BTREE_AM_OID: Oid = 403;

// matches src/include/commands/progress.h PROGRESS_REPACK_*
const P_COMMAND: usize = 0;
pub(crate) const P_PHASE: usize = 1;
const P_INDEX_RELID: usize = 2;
const P_TUPLES_SCANNED: usize = 3;
pub(crate) const P_TUPLES_INSERTED: usize = 4;
pub(crate) const P_TUPLES_UPDATED: usize = 5;
pub(crate) const P_TUPLES_DELETED: usize = 6;
const P_TOTAL_HEAP_BLKS: usize = 7;
const P_HEAP_BLKS_SCANNED: usize = 8;
const P_INDEX_REBUILD_COUNT: usize = 9;
const PHASE_SEQ_SCAN_HEAP: i64 = 1;
const PHASE_INDEX_SCAN_HEAP: i64 = 2;
const PHASE_SORT_TUPLES: i64 = 3;
const PHASE_WRITE_NEW_HEAP: i64 = 4;
pub(crate) const PHASE_CATCH_UP: i64 = 5;
const PHASE_SWAP_REL_FILES: i64 = 6;
const PHASE_REBUILD_INDEX: i64 = 7;
const PHASE_FINAL_CLEANUP: i64 = 8;
pub(crate) const FIRST_UNPINNED_OBJECT_ID: Oid = 12000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Cmd {
    Cluster,
    Repack,
    VacuumFull,
}

impl Cmd {
    /// `RepackCommandAsString`.
    fn name(self) -> &'static str {
        match self {
            Cmd::Cluster => "CLUSTER",
            Cmd::Repack => "REPACK",
            Cmd::VacuumFull => "VACUUM",
        }
    }
}

pub fn handles(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Repack(_))
}

fn cmd_of(s: &RepackStmt) -> Cmd {
    match s.command {
        RepackCommand::Cluster => Cmd::Cluster,
        _ => Cmd::Repack,
    }
}

fn option_true(s: &RepackStmt, name: &str) -> bool {
    s.params
        .iter()
        .any(|p| p.defname == name && crate::copy::def_bool(p).unwrap_or(false))
}

/// The `PreventInTransactionBlock` name of a statement that must run
/// outside a transaction block: REPACK (ANALYZE), and the commands that
/// handle several tables (no table named, or a partitioned one).
pub(crate) fn top_level_only(stmt: &Stmt, cat: &CatalogSnapshot) -> Option<&'static str> {
    let Stmt::Repack(s) = stmt else { return None };
    let cmd = cmd_of(s);
    if cmd == Cmd::Repack && option_true(s, "concurrently") {
        return Some("REPACK (CONCURRENTLY)");
    }
    if cmd == Cmd::Repack && option_true(s, "analyze") {
        return Some("REPACK (ANALYZE)");
    }
    match &s.relation {
        None => Some(cmd.name()),
        Some(r) => {
            let rv = &r.relation;
            let partitioned = cat.rows.class.iter().any(|c| {
                c.relkind == b'p'
                    && c.relname == rv.relname
                    && rv.schemaname.as_ref().is_none_or(|n| {
                        cat.namespace(c.relnamespace)
                            .is_some_and(|ns| ns.nspname == *n)
                    })
            });
            partitioned.then_some(cmd.name())
        }
    }
}

fn is_catalog(relid: Oid) -> bool {
    relid < FIRST_UNPINNED_OBJECT_ID
}

/// `repack_is_permitted_for_relation`: the WARNING, if not.
fn permitted(
    cat: &CatalogSnapshot,
    ctx: &QueryCtx,
    cmd: Cmd,
    relid: Oid,
    notices: &mut Vec<PgError>,
) -> bool {
    if cat.rel(relid).is_none() {
        return false;
    }
    if cat.pg_class_aclmask(relid, ctx.role, catalog::ACL_MAINTAIN, MaskHow::Any) != 0 {
        return true;
    }
    notices.push(report!(
        Warning,
        sqlstate::WARNING,
        "permission denied to execute %s on \"%s\", skipping it",
        cmd.name(),
        cat.rel(relid).map_or("", |r| r.relname.as_str())
    ));
    false
}

/// `check_index_is_clusterable`.
fn check_index_is_clusterable(cat: &CatalogSnapshot, relid: Oid, index: Oid) -> Result<()> {
    let heap = cat.rel(relid).unwrap();
    let ixrel = cat.rel(index).unwrap();
    let ind = match cat.index(index) {
        Some(i) if i.indrelid == relid => i,
        _ => {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not an index for table \"%s\"",
                ixrel.relname.as_str(),
                heap.relname.as_str()
            ));
        }
    };
    // amclusterable: btree and gist
    if !matches!(
        cat.am_kind(ixrel.relam),
        BTREE_AM_OID | storage::gist::GIST_AM_OID
    ) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot cluster on index \"%s\" because access method does not support clustering",
            ixrel.relname.as_str()
        ));
    }
    if ind.indpred.is_some() {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot cluster on partial index \"%s\"",
            ixrel.relname.as_str()
        ));
    }
    if !ind.indisvalid {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot cluster on invalid index \"%s\"",
            ixrel.relname.as_str()
        ));
    }
    Ok(())
}

/// `determine_clustered_index`: 0 for none.
fn determine_clustered_index(
    cat: &CatalogSnapshot,
    relid: Oid,
    usingindex: bool,
    indexname: Option<&str>,
) -> Result<Oid> {
    let rel = cat.rel(relid).unwrap();
    match indexname {
        None if usingindex => {
            let mut ixs: Vec<_> = cat.indexes_of(relid).collect();
            ixs.sort_by_key(|i| i.indexrelid);
            match ixs.iter().find(|i| i.indisclustered) {
                Some(i) => Ok(i.indexrelid),
                None => Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "there is no previously clustered index for table \"%s\"",
                    rel.relname.as_str()
                )),
            }
        }
        Some(n) => match cat.rel_by_name(n, rel.relnamespace) {
            Some(r) => Ok(r.oid),
            None => Err(error!(
                sqlstate::UNDEFINED_OBJECT,
                "index \"%s\" for table \"%s\" does not exist",
                n,
                rel.relname.as_str()
            )),
        },
        None => Ok(0),
    }
}

/// `check_index_requirements`.
fn check_index_requirements(cat: &CatalogSnapshot, cmd: Cmd, relid: Oid) -> Result<()> {
    let mut bad: Vec<_> = cat
        .indexes_of(relid)
        .filter(|i| !i.indisvalid)
        .map(|i| i.indexrelid)
        .collect();
    if bad.is_empty() {
        return Ok(());
    }
    bad.sort_unstable();
    let names: Vec<String> = bad
        .iter()
        .map(|&i| format!("\"{}\"", cat.rel(i).map_or("", |r| r.relname.as_str())))
        .collect();
    let e = error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "cannot execute %s on relation \"%s\"",
        cmd.name(),
        cat.rel(relid).map_or("", |r| r.relname.as_str())
    );
    let names = names.join(", ");
    let e = if bad.len() == 1 {
        e.detail(
            "An invalid index cannot be processed correctly: %s.",
            errors::args![names],
        )
    } else {
        e.detail(
            "Some invalid indexes cannot be processed correctly: %s.",
            errors::args![names],
        )
    };
    Err(e.hint("Use DROP INDEX or REINDEX.", errors::args![]))
}

#[derive(Clone, Copy, Default)]
struct Recheck {
    on: bool,
    isclustered: bool,
}

/// `cluster_rel`: the catalogs after, `None` if nothing changed.
#[allow(clippy::too_many_arguments)]
fn cluster_rel(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    cmd: Cmd,
    relid: Oid,
    index: Oid,
    recheck: Recheck,
    (concurrent, verbose): (bool, bool),
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    // cluster_rel / vacuum_rel: the rewrite shuts out readers and writers
    // (a catalog's: every DDL's catalog writes); RepackLockLevel: only
    // other maintenance and DDL when concurrent
    let mode = if concurrent {
        storage::lmgr::SHARE_UPDATE_EXCLUSIVE
    } else {
        storage::lmgr::ACCESS_EXCLUSIVE
    };
    crate::lockcmds::lock_rel(ctx, relid, mode)?;
    let ident = if concurrent {
        let i = crate::repack::check_requirements(ctx, cat, relid)?;
        // the TOAST table's file must not change under the decoding
        let toast = cat.rel(relid).map_or(0, |r| r.reltoastrelid);
        if toast != 0 {
            crate::lockcmds::lock_rel(ctx, toast, mode)?;
        }
        Some(i)
    } else {
        None
    };
    if cmd == Cmd::Repack {
        check_index_requirements(cat, cmd, relid)?;
    }
    let rel = cat.rel(relid).unwrap();
    if recheck.on {
        if !permitted(cat, ctx, cmd, relid, notices) {
            return Ok(None);
        }
        if crate::tablecmds::others_temp(cat, ctx, relid) {
            return Ok(None);
        }
        if index != 0 {
            if cat.rel(index).is_none() {
                return Ok(None);
            }
            if recheck.isclustered && !cat.index(index).is_some_and(|i| i.indisclustered) {
                return Ok(None);
            }
        }
    }
    if index != 0 && rel.relisshared {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot execute %s on a shared catalog",
            if cmd == Cmd::Repack {
                "REPACK ... USING INDEX"
            } else {
                "CLUSTER"
            }
        )
        .detail(
            "Marking an index as clustered on a shared catalog would only take effect in the current database.",
            errors::args![],
        ));
    }
    if crate::tablecmds::others_temp(cat, ctx, relid) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot execute %s on temporary tables of other sessions",
            cmd.name()
        ));
    }
    crate::trigger::check_not_in_use(ctx, relid, cmd.name())?;
    if index != 0 {
        check_index_is_clusterable(cat, relid, index)?;
    }
    if cmd != Cmd::Cluster
        && index != 0
        && is_catalog(relid)
        && !(ctx.guc.guc().get("allow_system_table_mods"))
            .and_then(|v| crate::utility::guc_bool(&v))
            .unwrap_or(false)
        && !cat.index(index).is_some_and(|i| i.indisclustered)
    {
        return Err(error!(
            sqlstate::INSUFFICIENT_PRIVILEGE,
            "permission denied: \"%s\" is a system catalog",
            rel.relname.as_str()
        )
        .detail(
            "System catalogs can only be clustered by the index they're already clustered on, if any, unless \"%s\" is enabled.",
            errors::args!["allow_system_table_mods"],
        ));
    }
    if rel.relkind == b'm' && !rel.relispopulated {
        return Ok(None);
    }
    // cluster_rel: index expressions run as the owner in a
    // security-restricted operation
    // matches src/backend/commands/cluster.c cluster_rel
    let prog = crate::pgstat::Progress::start(
        &ctx.session.stats_hub,
        ctx.session.backend_pid,
        crate::pgstat::ProgressCommand::Repack,
        relid,
    );
    // RepackCommand
    prog.set(
        P_COMMAND,
        match cmd {
            Cmd::Cluster => 1,
            Cmd::Repack => 2,
            Cmd::VacuumFull => 3,
        },
    );
    prog.set(P_INDEX_RELID, index.into());
    let (ctx, _restricted) = ctx.restricted_as(rel.relowner);
    let notices = verbose.then_some(notices);
    rebuild_relation(&ctx, cat, relid, index, ident, &prog, notices).map(Some)
}

/// A tuple of the old heap: to copy, with its column values, or dead.
enum Scanned {
    Live(storage::HeapTuple, Row),
    Dead(storage::HeapTuple),
}

/// heapam_relation_copy_for_cluster's `HeapTupleSatisfiesVacuum` test of
/// `t`: whether it's dead, and whether it counts as recently dead.
// matches src/backend/access/heap/heapam_handler.c heapam_relation_copy_for_cluster
fn is_dead(
    x: &storage::Transaction,
    t: &mut storage::HeapTuple,
    oldest_xmin: storage::TransactionId,
    catalog: bool,
    relname: &str,
) -> Result<(bool, bool)> {
    use storage::heap::{self, VacStatus};
    let c = x.cluster();
    let st = storage::rewriteheap::satisfies_vacuum(x, t, oldest_xmin)?;
    Ok(match st {
        VacStatus::Dead => (true, false),
        VacStatus::Live => (false, false),
        VacStatus::RecentlyDead => (false, true),
        VacStatus::InsertInProgress => {
            if !catalog && !x.is_current(t.xmin) {
                x.notice(report!(
                    Warning,
                    sqlstate::WARNING,
                    "concurrent insert in progress within table \"%s\"",
                    relname
                ));
            }
            (false, false)
        }
        VacStatus::DeleteInProgress => {
            if !catalog && !x.is_current(heap::update_xid(t, c)?) {
                x.notice(report!(
                    Warning,
                    sqlstate::WARNING,
                    "concurrent delete in progress within table \"%s\"",
                    relname
                ));
            }
            (false, true)
        }
    })
}

/// The table's tuples not dead to `oldest_xmin` in the order of `index`
/// (0: heap order), the dead ones where the scan met them (a scan with
/// `SnapshotAny`; with a sort, the dead ones come first: the rewrite sees
/// them during the scan).
#[allow(clippy::too_many_arguments)]
fn read_rows(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    index: Oid,
    use_sort: bool,
    oldest_xmin: storage::TransactionId,
    hist: Option<&storage::logical::HistoricSnapshot>,
    prog: &crate::pgstat::Progress,
) -> Result<(Vec<Scanned>, f64)> {
    let x = ctx.xact;
    let c = x.cluster();
    let loc = cat.locator(c, relid)?;
    let desc = cat.tuple_desc(relid);
    let cols = cat.columns(relid);
    let relname = cat.rel(relid).map_or("", |r| r.relname.as_str());
    // IsSystemRelation
    let catalog = relid < storage::xact::FIRST_NORMAL_OBJECT_ID;
    let recently_dead = std::cell::Cell::new(0.0);
    let scanned = |mut t: storage::HeapTuple| -> Result<Scanned> {
        // REPACK (CONCURRENTLY): the rows of its snapshot (the others come
        // through decoding)
        let dead = match hist {
            Some(h) => !storage::heap::satisfies_historic(&t, loc, h, c)?,
            None => {
                let (dead, recent) = is_dead(x, &mut t, oldest_xmin, catalog, relname)?;
                if recent {
                    recently_dead.set(recently_dead.get() + 1.0);
                }
                dead
            }
        };
        if dead {
            return Ok(Scanned::Dead(t));
        }
        let vals = t.deform(c, cat, &desc)?;
        let r = (vals.into_iter().enumerate())
            .map(|(i, v)| match v {
                None if i >= t.natts() => cols[i].missing_value(),
                v => v,
            })
            .collect();
        Ok(Scanned::Live(t, r))
    };
    // `use_sort`: plan_cluster_use_sort's choice. A catalog's rows are
    // sorted on the index's key columns too (the same order; also right
    // for folders whose catalog indexes predate P2-4c).
    // Only a btree is ever sorted (copy_table_data); gist is walked.
    let gist = index != 0 && cat.am_kind(cat.rel_am(index)) == storage::gist::GIST_AM_OID;
    let use_sort = index != 0 && !gist && (catalog || use_sort);
    // An expression index: a heap scan sorted on the key values, which the
    // sort computes once per row (copytup_cluster); a plain index is walked.
    let infos = if index == 0 || catalog {
        Vec::new()
    } else {
        crate::indexcmds::open_indexes(cat, c, relid)?
    };
    let expr = (infos.iter()).find(|i| i.oid == index && !i.exprs.is_empty() && !gist);
    let mut out = Vec::new();
    let mut live = 0;
    if index != 0 && !use_sort && expr.is_none() {
        prog.set(P_PHASE, PHASE_INDEX_SCAN_HEAP);
        // an index scan with SnapshotAny: every member of each HOT chain
        let bt;
        let tids: Box<dyn Iterator<Item = Result<storage::Tid>>> = if gist {
            let ix = crate::gistutil::gist_index(cat, c, index)?;
            let mode = storage::gist::scan::Mode::Tuples { want_itup: false };
            let hits = storage::gist::scan::search(c, &ix, &[], &[], mode, None)?;
            Box::new(hits.into_iter().map(|h| Ok(h.tid)))
        } else {
            bt = crate::partsupport::btree(cat, c, index)?;
            Box::new(BtScan::new(c, &bt, Vec::new(), false).map(|r| r.map(|(t, _)| t)))
        };
        for tid in tids {
            crate::indexcmds::ctx_check_cancel(ctx)?;
            let tid = tid?;
            let mut chain = Vec::new();
            heapam::hot_search(c, loc, tid, |t| {
                chain.push(t.clone());
                Ok(false)
            })?;
            for t in chain {
                let s = scanned(t)?;
                live += matches!(s, Scanned::Live(..)) as i64;
                out.push(s);
            }
            if live % 1000 == 0 {
                prog.set(P_TUPLES_SCANNED, live);
            }
        }
        prog.set(P_TUPLES_SCANNED, live);
        return Ok((out, recently_dead.get()));
    }
    prog.set(P_PHASE, PHASE_SEQ_SCAN_HEAP);
    let nblocks = c.nblocks(loc)?;
    prog.set(P_TOTAL_HEAP_BLKS, nblocks.into());
    let mut blk = None;
    for t in storage::HeapScan::shared(c.clone(), loc)? {
        crate::indexcmds::ctx_check_cancel(ctx)?;
        let s = scanned(t?)?;
        if let Scanned::Live(t, _) | Scanned::Dead(t) = &s
            && blk != Some(t.tid.0)
        {
            blk = Some(t.tid.0);
            prog.set(P_HEAP_BLKS_SCANNED, (t.tid.0 + 1).into());
            prog.set(P_TUPLES_SCANNED, live);
        }
        live += matches!(s, Scanned::Live(..)) as i64;
        out.push(s);
    }
    prog.set(P_HEAP_BLKS_SCANNED, nblocks.into());
    prog.set(P_TUPLES_SCANNED, live);
    if index == 0 {
        return Ok((out, recently_dead.get()));
    }
    prog.set(P_PHASE, PHASE_SORT_TUPLES);
    let (mut dead, live): (Vec<_>, Vec<_>) =
        (out.into_iter()).partition(|s| matches!(s, Scanned::Dead(_)));
    let live: Vec<(storage::HeapTuple, Row)> = (live.into_iter())
        .map(|s| match s {
            Scanned::Live(t, r) => (t, r),
            Scanned::Dead(_) => unreachable!(),
        })
        .collect();
    if let Some(ii) = expr {
        let ecx = crate::copy::bare_cx(ctx);
        let mut keyed = Vec::with_capacity(live.len());
        for (t, r) in live {
            let k = ii.values(&ecx, &r)?.unwrap_or_default();
            keyed.push((k, t, r));
        }
        let mut err = None;
        types::tsearch::pg_qsort(&mut keyed, &mut |a, b| {
            for (i, k) in ii.bt.keys.iter().enumerate() {
                match storage::nbtree::sort_cmp(k, a.0[i].as_ref(), b.0[i].as_ref()) {
                    Ok(0) => {}
                    Ok(r) => return r,
                    Err(e) => {
                        err.get_or_insert(e);
                    }
                }
            }
            0
        });
        if let Some(e) = err {
            return Err(e);
        }
        dead.extend(keyed.into_iter().map(|(_, t, r)| Scanned::Live(t, r)));
        prog.set(P_PHASE, PHASE_WRITE_NEW_HEAP);
        return Ok((dead, recently_dead.get()));
    }
    let bt = crate::partsupport::btree(cat, c, index)?;
    let ind = cat.index(index).unwrap();
    // tuplesort_begin_cluster: the index's keys, sorted as stock's
    // tuplesort does (radix sort, abbreviated keys): equal keys come out
    // in its order
    let keys = bt
        .keys
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let coll = ind.indcollation.get(i).copied().unwrap_or(0);
            let proc = cat
                .opclass(ind.indclass[i])
                .and_then(|o| cat.amproc(o.opcfamily, o.opcintype, o.opcintype, 1))
                .map_or(0, |p| p.amproc);
            let sk = crate::nodes::SortKey {
                col: ind.indkey[i] as usize - 1,
                cmp_proc: if cat.collated_builtin(proc, coll).is_some() {
                    0
                } else {
                    proc
                },
                opfamily: None,
                reverse: k.desc,
                nulls_first: k.nulls_first,
                collation: Some(coll),
            };
            (sk, k.cmp.clone())
        })
        .collect::<Vec<_>>();
    // the tuples ride along as a trailing column holding their position
    let (tups, rows): (Vec<_>, Vec<_>) = live.into_iter().unzip();
    let mut tups: Vec<Option<storage::HeapTuple>> = tups.into_iter().map(Some).collect();
    let rows = (rows.into_iter().enumerate())
        .map(|(n, mut r): (usize, Row)| {
            r.push(Some(types::Datum::from_i64(n as i64)));
            r
        })
        .collect();
    for mut r in crate::exec::sort::sort_rows(rows, &keys, None)? {
        let n = r.pop().flatten().map_or(0, |d| d.as_i64()) as usize;
        dead.push(Scanned::Live(tups[n].take().unwrap(), r));
    }
    prog.set(P_PHASE, PHASE_WRITE_NEW_HEAP);
    Ok((dead, recently_dead.get()))
}

/// copy_table_data: sort a btree's table (`plan_cluster_use_sort`) or
/// walk the index.
fn use_sort(ctx: &QueryCtx, cat: &CatalogSnapshot, relid: Oid, index: Oid) -> Result<bool> {
    if index == 0 || cat.rel_am(index) != BTREE_AM_OID {
        return Ok(false);
    }
    let g = ctx.guc.guc();
    let mut env = crate::plan::indxpath::Env::from_guc(ctx.xact.cluster(), &g);
    env.spc_costs = ctx.catalog.tablespace_page_costs(ctx.xact)?;
    let mwm = g.int("maintenance_work_mem") as f64;
    crate::plan::indxpath::cluster_use_sort(cat, &env, relid, index, mwm)
}

/// `rebuild_relation`: mark the index, copy the rows into a new file,
/// rebuild the indexes. `ident`: REPACK (CONCURRENTLY) by this replica
/// identity index (`rebuild_relation_finish_concurrent`). `verbose`:
/// where VERBOSE's INFO messages go.
fn rebuild_relation(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    index: Oid,
    ident: Option<Oid>,
    prog: &crate::pgstat::Progress,
    mut verbose: Option<&mut Vec<PgError>>,
) -> Result<CatalogSnapshot> {
    let x = ctx.xact;
    // the decoding starts before this transaction has an xid
    let mut conc = match ident {
        Some(i) => Some(crate::repack::Concurrent::start(ctx, cat, relid, i)?),
        None => None,
    };
    let orig = cat;
    let marked;
    let cat = if index != 0 {
        marked = cat.set_index_clustered(x, relid, index)?;
        x.command_counter_increment()?;
        &marked
    } else {
        cat
    };
    let k = cutoffs(ctx, cat, relid)?;
    let hist = conc.as_ref().map(|c| &c.1);
    // copy_table_data's "Log what we're doing"
    let started = std::time::Instant::now();
    let rel = cat.rel(relid).unwrap();
    let nsp = (cat.namespace(rel.relnamespace)).map_or(String::new(), |n| n.nspname.clone());
    let relname = rel.relname.clone();
    let sort = use_sort(ctx, cat, relid, index)?;
    if let Some(n) = verbose.as_deref_mut() {
        let ok = sqlstate::SUCCESSFUL_COMPLETION;
        n.push(match cat.rel(index) {
            Some(_) if sort => report!(
                Info,
                ok,
                "repacking \"%s.%s\" using sequential scan and sort",
                &nsp,
                &relname
            ),
            Some(ix) => report!(
                Info,
                ok,
                "repacking \"%s.%s\" using index scan on \"%s\"",
                &nsp,
                &relname,
                &ix.relname
            ),
            None => report!(
                Info,
                ok,
                "repacking \"%s.%s\" in physical order",
                &nsp,
                &relname
            ),
        });
    }
    let old_pages = x.cluster().nblocks(cat.locator(x.cluster(), relid)?)?;
    let (mut rows, recently_dead) =
        read_rows(ctx, cat, relid, index, sort, k.oldest_xmin, hist, prog)?;
    // reform_and_rewrite_tuple: dropped columns' values go
    let cols = cat.columns(relid);
    for s in &mut rows {
        if let Scanned::Live(_, r) = s {
            for (v, a) in r.iter_mut().zip(cols) {
                if a.attisdropped {
                    *v = None;
                }
            }
        }
    }
    let removable = rows
        .iter()
        .filter(|s| matches!(s, Scanned::Dead(_)))
        .count() as f64;
    let (st, mut cur) = match conc {
        // heap_insert_for_repack: the rows get this transaction's xid
        Some(_) => cat.rewrite_table(x, relid)?,
        None => cat.rewrite_table_frozen(x, relid, (k.freeze_limit, k.multixact_cutoff))?,
    };
    x.command_counter_increment()?;
    if conc.is_some() {
        // relrewrite, as for an ALTER TABLE rewrite
        cur = cur.set_relrewrite(x, relid, relid)?;
        x.command_counter_increment()?;
    }
    // reindex_relation's REINDEX_REL_SUPPRESS_INDEX_USE: the indexes point
    // into the old file, so catalog writes skip them until rebuilt
    cur.rows.pending_reindex = cur.indexes_of(relid).map(|i| i.indexrelid).collect();
    let desc = cur.tuple_desc(relid);
    if let Some(rel) = cur.rel(relid) {
        crate::exec::modify::note_fillfactor(x, st.new, rel);
        cur.open_toast(x, st.new, relid)?;
    }
    if conc.is_some() {
        // HEAP_INSERT_NO_LOGICAL and TABLE_{UPDATE,DELETE}_NO_LOGICAL:
        // the transient table's writes (copy and catch-up) aren't decoded
        x.set_no_logical(st.new);
        if let Some(t) = cur.rel(relid).map(|r| r.reltoastrelid).filter(|&t| t != 0) {
            x.set_no_logical(cur.locator(x.cluster(), t)?);
        }
    }
    let mut num_tuples = 0;
    if conc.is_some() {
        let mut bi = heapam::BulkInsert::new(true);
        for s in rows {
            if let Scanned::Live(_, r) = s {
                num_tuples += 1;
                heapam::insert_bulk(x, st.new, &desc, &r, &mut bi)?;
                if num_tuples % 1000 == 0 {
                    prog.set(P_TUPLES_INSERTED, num_tuples);
                }
            }
        }
    } else {
        let mut rw = storage::rewriteheap::Rewrite::begin(x, st.new, &desc, k)?;
        for s in &rows {
            match s {
                Scanned::Live(t, r) => {
                    num_tuples += 1;
                    rw.tuple(t, r)?;
                    if num_tuples % 1000 == 0 {
                        prog.set(P_TUPLES_INSERTED, num_tuples);
                    }
                }
                Scanned::Dead(t) => {
                    rw.dead_tuple(t);
                }
            }
        }
        rw.end()?;
    }
    prog.set(P_TUPLES_INSERTED, num_tuples);
    // copy_table_data's "Log what we did"
    if let Some(n) = verbose {
        let ok = sqlstate::SUCCESSFUL_COMPLETION;
        let secs = started.elapsed().as_millis() / 10;
        let usage = errors::Msg {
            id: "CPU: user: %d.%02d s, system: %d.%02d s, elapsed: %d.%02d s",
            args: errors::args![0, 0, 0, 0, (secs / 100) as i32, (secs % 100) as i32],
        };
        n.push(
            report!(
                Info,
                ok,
                "\"%s.%s\": found %.0f removable, %.0f nonremovable row versions in %u pages",
                &nsp,
                &relname,
                removable,
                num_tuples as f64,
                old_pages
            )
            .detail(
                "%.0f dead row versions cannot be removed yet.\n%s.",
                errors::args![recently_dead, usage],
            ),
        );
    }
    x.command_counter_increment()?;
    crate::tablecmds::note_created(ctx, relid)?;
    // copy_table_data's statistics
    let pages = x.cluster().nblocks(st.new)? as i32;
    if let Some(n) = cur.set_rel_stats(
        x,
        relid,
        pages,
        num_tuples as f32,
        Some((0, 0)),
        None,
        false,
    )? {
        cur = n;
        x.command_counter_increment()?;
    }
    // finish_heap_swap's reindex_relation (build_new_indexes when
    // concurrent: the swap comes after the catch-up)
    if conc.is_none() {
        prog.set(P_PHASE, PHASE_SWAP_REL_FILES);
    }
    prog.set(P_PHASE, PHASE_REBUILD_INDEX);
    let mut ixs: Vec<Oid> = cur.indexes_of(relid).map(|i| i.indexrelid).collect();
    ixs.sort_unstable();
    if conc.is_none() && !ixs.is_empty() {
        // reindex_index opens the table with ShareLock (shows in pg_locks
        // of a prepared CLUSTER: test_decoding twophase)
        crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::SHARE)?;
    }
    for ix in ixs {
        let mut next = cur.reindex_new_file(x, ix, None)?;
        x.command_counter_increment()?;
        // ResetReindexProcessing: the build's own pg_class updates go in
        next.rows.pending_reindex.retain(|&i| i != ix);
        // reindex_index with the constraint checks skipped: an invalid unique
        // index (a failed CREATE INDEX CONCURRENTLY) is rebuilt without them
        // and stays invalid.
        cur = match crate::indexcmds::build_index(ctx, &next, ix, true, false) {
            Err(e)
                if e.code == sqlstate::UNIQUE_VIOLATION
                    && next.index(ix).is_some_and(|i| !i.indisvalid) =>
            {
                next
            }
            r => r?,
        };
        prog.add(P_INDEX_REBUILD_COUNT, 1);
    }
    if let Some((dec, _)) = conc.as_mut() {
        // rebuild_relation_finish_concurrent: catch up once, then again
        // with the table shut, for good
        storage::injection_point!(ctx.xact, "repack-concurrently-before-lock")?;
        dec.catch_up(ctx, orig, &cur, prog)?;
        crate::lockcmds::lock_rel(ctx, relid, storage::lmgr::ACCESS_EXCLUSIVE)?;
        let toast = orig.rel(relid).map_or(0, |r| r.reltoastrelid);
        if toast != 0 {
            crate::lockcmds::lock_rel(ctx, toast, storage::lmgr::ACCESS_EXCLUSIVE)?;
        }
        dec.catch_up(ctx, orig, &cur, prog)?;
        // TransferPredicateLocksToHeapRelation of the table and its
        // indexes now that nobody reads them: SIREAD locks taken during
        // the copy are on the old files (rewrite_table moved the earlier
        // ones)
        let c = x.cluster();
        let new = cur.locator(c, relid)?;
        let old_ixs = orig.indexes_of(relid).map(|i| i.indexrelid);
        for r in std::iter::once(relid).chain(old_ixs) {
            storage::predicate::transfer_to_heap(c, &orig.locator(c, r)?, &new);
        }
        prog.set(P_PHASE, PHASE_SWAP_REL_FILES);
        cur = cur.set_relrewrite(x, relid, 0)?;
        x.command_counter_increment()?;
    }
    prog.set(P_PHASE, PHASE_FINAL_CLEANUP);
    Ok(cur)
}

/// copy_table_data's `vacuum_get_cutoffs` with all freeze ages 0 (the
/// whole table is rewritten anyway), `FreezeLimit` and `MultiXactCutoff`
/// not before the table's relfrozenxid / relminmxid.
// matches src/backend/commands/repack.c copy_table_data
fn cutoffs(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
) -> Result<storage::vacuumlazy::Cutoffs> {
    use storage::multixact::precedes as mxid_precedes;
    use storage::xact::xid_precedes;
    let x = ctx.xact;
    let c = x.cluster();
    let r = cat.rel(relid).unwrap();
    let age = |n: &str| ctx.guc.guc().int(n).max(0) as u32;
    let params = storage::vacuumlazy::Params {
        freeze_ages: [0; 4],
        freeze_max_ages: [
            age("autovacuum_freeze_max_age"),
            age("autovacuum_multixact_freeze_max_age"),
        ],
        relfrozenxid: r.relfrozenxid,
        relminmxid: r.relminmxid,
        ..Default::default()
    };
    // GetOldestNonRemovableTransactionId(OldHeap): our own snapshot counts
    // (VACUUM FULL isn't PROC_IN_VACUUM)
    let oldest = c.oldest_nonremovable(Some(cat.locator(c, relid)?), None);
    let (mut k, _, warnings) = storage::vacuumlazy::get_cutoffs(c, &params, oldest);
    warnings.into_iter().for_each(|w| x.notice(w));
    if r.relfrozenxid >= 3 && xid_precedes(k.freeze_limit, r.relfrozenxid) {
        k.freeze_limit = r.relfrozenxid;
    }
    if r.relminmxid != 0 && mxid_precedes(k.multixact_cutoff, r.relminmxid) {
        k.multixact_cutoff = r.relminmxid;
    }
    Ok(k)
}

/// VACUUM FULL of one table (`vacuum_rel` → `cluster_rel`).
pub(crate) fn vacuum_full(
    ctx: &QueryCtx,
    cat: &CatalogSnapshot,
    relid: Oid,
    verbose: bool,
    notices: &mut Vec<PgError>,
) -> Result<Option<CatalogSnapshot>> {
    cluster_rel(
        ctx,
        cat,
        Cmd::VacuumFull,
        relid,
        0,
        Recheck::default(),
        (false, verbose),
        notices,
    )
}

/// `ExecRepack`.
pub fn run(sql: &str, stmt: &Stmt, ctx: &QueryCtx) -> Result<UtilityResult> {
    let Stmt::Repack(s) = stmt else {
        unreachable!()
    };
    let cmd = cmd_of(s);
    if ctx.read_only {
        return Err(error!(
            sqlstate::READ_ONLY_SQL_TRANSACTION,
            "cannot execute %s in a read-only transaction",
            cmd.name()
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
    let (mut analyze, mut concurrently, mut verbose) = (false, false, false);
    for p in &s.params {
        match p.defname.as_str() {
            "verbose" => {
                verbose = crate::copy::def_bool(p)?;
            }
            "analyze" | "analyse" => {
                if cmd != Cmd::Repack {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "ANALYZE option not supported for %s",
                        cmd.name()
                    ));
                }
                analyze = crate::copy::def_bool(p)?;
            }
            "concurrently" => {
                if cmd != Cmd::Repack {
                    return Err(error!(
                        sqlstate::FEATURE_NOT_SUPPORTED,
                        "CONCURRENTLY option not supported for %s",
                        cmd.name()
                    ));
                }
                concurrently = crate::copy::def_bool(p)?;
            }
            n => {
                return Err(cx.pos(
                    error!(
                        sqlstate::SYNTAX_ERROR,
                        "unrecognized %s option \"%s\"",
                        cmd.name(),
                        n
                    ),
                    p.location,
                ));
            }
        }
    }
    let mut notices = Vec::new();
    let mut cur: Option<CatalogSnapshot> = None;
    let mut partitioned: Option<Oid> = None;
    if let Some(vr) = &s.relation {
        let cat = ctx.catalog;
        if !analyze && !vr.va_cols.is_empty() {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "ANALYZE option must be specified when a column list is provided"
            ));
        }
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
        let rel = cat.rel(relid).unwrap();
        // RangeVarCallbackMaintainsTable
        if !matches!(rel.relkind, b'r' | b't' | b'm' | b'p') {
            return Err(error!(
                sqlstate::WRONG_OBJECT_TYPE,
                "\"%s\" is not a table or materialized view",
                rv.relname.as_str()
            ));
        }
        if cat.pg_class_aclmask(relid, ctx.role, catalog::ACL_MAINTAIN, MaskHow::Any) == 0 {
            return Err(aclcheck_error(relkind_objtype(rel.relkind), &rv.relname));
        }
        if crate::tablecmds::others_temp(cat, ctx, relid) {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "cannot execute %s on temporary tables of other sessions",
                cmd.name()
            ));
        }
        if rel.relkind == b'p' {
            // RepackLockLevel: the parent is locked up front, like any table.
            let mode = if concurrently {
                storage::lmgr::SHARE_UPDATE_EXCLUSIVE
            } else {
                storage::lmgr::ACCESS_EXCLUSIVE
            };
            crate::lockcmds::lock_rel(ctx, relid, mode)?;
            partitioned = Some(relid);
        } else {
            let index =
                determine_clustered_index(cat, relid, s.usingindex, s.indexname.as_deref())?;
            if index != 0 {
                check_index_is_clusterable(cat, relid, index)?;
            }
            cur = cluster_rel(
                ctx,
                cat,
                cmd,
                relid,
                index,
                Recheck::default(),
                (concurrently, verbose),
                &mut notices,
            )?;
            if analyze {
                let base = cur.as_ref().unwrap_or(cat);
                let vs = ast::VacuumStmt {
                    options: Vec::new(),
                    rels: vec![vr.clone()],
                    is_vacuumcmd: false,
                };
                let cx2 = Cx {
                    cat: base,
                    sp: ctx.search_path,
                    dt: ctx.dt,
                    sql,
                    params: None,
                    warnings: Default::default(),
                    opened: Default::default(),
                };
                if let Some(n) = crate::vacuum::exec_vacuum(&cx2, &vs, ctx, &mut notices, false)? {
                    cur = Some(n);
                }
            }
            return Ok(UtilityResult {
                tag: cmd.name().into(),
                catalog: cur,
                notices,
                rows: None,
            });
        }
    }
    if analyze {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "cannot execute %s on multiple tables", "REPACK (ANALYZE)"
        ));
    }
    if concurrently {
        return Err(match partitioned {
            Some(_) => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "%s is not supported for partitioned tables", "REPACK (CONCURRENTLY)"
            )
            .hint(
                "Consider running the command on individual partitions.",
                errors::args![],
            ),
            None => error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "%s requires an explicit table name", "REPACK (CONCURRENTLY)"
            ),
        });
    }
    // The tables to process, each with its index (0: none).
    let cat = ctx.catalog;
    let mut rtcs: Vec<(Oid, Oid)> = Vec::new();
    let mut recheck = Recheck {
        on: true,
        isclustered: false,
    };
    if let Some(rel) = partitioned {
        // get_tables_to_repack_partitioned
        let relname = cat.rel(rel).unwrap().relname.clone();
        let (target, rel_is_index) = if s.usingindex {
            if s.indexname.is_none() {
                return Err(if cmd == Cmd::Cluster {
                    error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "there is no previously clustered index for table \"%s\"",
                        relname.as_str()
                    )
                } else {
                    error!(
                        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
                        "cannot execute %s on partitioned table \"%s\" USING INDEX with no index name",
                        cmd.name(),
                        relname.as_str()
                    )
                });
            }
            let ix = determine_clustered_index(cat, rel, true, s.indexname.as_deref())?;
            check_index_is_clusterable(cat, rel, ix)?;
            (ix, true)
        } else {
            (rel, false)
        };
        for child in cat.find_all_inheritors(target) {
            let (table, index) = if rel_is_index {
                if cat.rel(child).is_none_or(|r| r.relkind != b'i') {
                    continue;
                }
                match cat.index(child) {
                    Some(i) => (i.indrelid, child),
                    None => continue,
                }
            } else {
                if cat.rel(child).is_none_or(|r| r.relkind != b'r') {
                    continue;
                }
                (child, 0)
            };
            if permitted(cat, ctx, cmd, table, &mut notices) {
                rtcs.push((table, index));
            }
        }
    } else {
        recheck.isclustered = true;
        if s.usingindex {
            for i in cat.rows.index.iter().filter(|i| i.indisclustered) {
                let Some(r) = cat.rel(i.indrelid) else {
                    continue;
                };
                if others_temp_ns(cat, ctx, i.indrelid) {
                    continue;
                }
                let _ = r;
                if permitted(cat, ctx, cmd, i.indrelid, &mut notices) {
                    rtcs.push((i.indrelid, i.indexrelid));
                }
            }
        } else {
            for r in cat.rows.class.iter() {
                if !matches!(r.relkind, b'r' | b'm') || others_temp_ns(cat, ctx, r.oid) {
                    continue;
                }
                if permitted(cat, ctx, cmd, r.oid, &mut notices) {
                    rtcs.push((r.oid, 0));
                }
            }
        }
    }
    for (table, index) in rtcs {
        let base = cur.as_ref().unwrap_or(cat);
        let Some(r) = base.rel(table) else { continue };
        if !matches!(r.relkind, b'r' | b'm') {
            continue;
        }
        if let Some(n) = cluster_rel(
            ctx,
            base,
            cmd,
            table,
            index,
            recheck,
            (false, verbose),
            &mut notices,
        )? {
            cur = Some(n);
        }
    }
    Ok(UtilityResult {
        tag: cmd.name().into(),
        catalog: cur,
        notices,
        rows: None,
    })
}

fn others_temp_ns(cat: &CatalogSnapshot, ctx: &QueryCtx, relid: Oid) -> bool {
    crate::tablecmds::others_temp(cat, ctx, relid)
}
