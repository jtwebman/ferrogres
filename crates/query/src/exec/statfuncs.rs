//! The cumulative-statistics functions (src/backend/utils/adt/pgstatfuncs.c)
//! over [`crate::pgstat`], and `pg_notify` & co.

use super::funcs::{FnCx, Native, Rows};
use crate::pgstat::{
    Backend, Consistency, DbEntry, Fixed, FuncEntry, IoView, Local, SHARED_KINDS, SLRU_NAMES,
    StatsHub, TabCounts, TabEntry,
};
use errors::{Result, error, sqlstate};
use storage::Oid;
use types::Datum;

/// `f` over the session's statistics; None without a server.
fn stats<T>(
    cx: &FnCx,
    f: impl FnOnce(&mut Local, &StatsHub, Consistency) -> T,
) -> Result<Option<T>> {
    let env = cx.env()?;
    let Some(hub) = &env.session.stats_hub else {
        return Ok(None);
    };
    let mode = Consistency::from_guc(env.guc.guc().get("stats_fetch_consistency"));
    Ok(Some(f(&mut env.session.stats.borrow_mut(), hub, mode)))
}

fn oid0(a: &[Option<Datum>]) -> Oid {
    a.first().and_then(|d| d.as_ref()).map_or(0, |d| d.as_oid())
}

fn tab(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<TabEntry>> {
    let rel = oid0(a);
    let shared = cx.io.cat.rel(rel).is_some_and(|r| r.relisshared);
    Ok(stats(cx, |l, h, m| {
        let db = if shared { 0 } else { l.db };
        l.fetch_tab(h, m, db, rel)
    })?
    .flatten())
}

/// `PG_STAT_GET_RELENTRY_INT64`: 0 without an entry.
fn rel_i64(cx: &FnCx, a: &[Option<Datum>], f: fn(&TabEntry) -> i64) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_i64(tab(cx, a)?.map_or(0, |e| f(&e)))))
}

/// `PG_STAT_GET_RELENTRY_FLOAT8`.
fn rel_f64(cx: &FnCx, a: &[Option<Datum>], f: fn(&TabEntry) -> i64) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_f64(
        tab(cx, a)?.map_or(0, |e| f(&e)) as f64
    )))
}

/// `PG_STAT_GET_RELENTRY_TIMESTAMPTZ`: NULL without one, or if never.
fn rel_ts(cx: &FnCx, a: &[Option<Datum>], f: fn(&TabEntry) -> i64) -> Result<Option<Datum>> {
    Ok(ts(tab(cx, a)?.map_or(0, |e| f(&e))))
}

fn ts(t: i64) -> Option<Datum> {
    (t != 0).then(|| Datum::from_i64(t))
}

/// `PG_STAT_GET_XACT_RELENTRY_INT64`: the session's pending counts.
fn xact_i64(cx: &FnCx, a: &[Option<Datum>], f: fn(&TabCounts) -> i64) -> Result<Option<Datum>> {
    let rel = oid0(a);
    // pgstat_drop_relation zeroes a dropped table's counts
    if cx.io.cat.rel(rel).is_none() {
        return Ok(Some(Datum::from_i64(0)));
    }
    let c = cx.env()?.session.stats.borrow().pending_tab(rel);
    Ok(Some(Datum::from_i64(c.map_or(0, |c| f(&c)))))
}

fn func(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<FuncEntry>> {
    let f = oid0(a);
    Ok(stats(cx, |l, h, m| l.fetch_func(h, m, f))?.flatten())
}

fn xact_func(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<FuncEntry>> {
    let f = oid0(a);
    Ok(cx.env()?.session.stats.borrow().pending_func(f))
}

/// `PG_STAT_GET_DBENTRY_INT64`.
fn db_i64(cx: &FnCx, a: &[Option<Datum>], f: fn(&DbEntry) -> i64) -> Result<Option<Datum>> {
    let db = oid0(a);
    let e = stats(cx, |l, h, m| l.fetch_db(h, m, db))?.flatten();
    Ok(Some(Datum::from_i64(e.map_or(0, |e| f(&e)))))
}

fn zero_i64(_: &FnCx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_i64(0)))
}

fn zero_f64(_: &FnCx, _: &[Option<Datum>]) -> Result<Option<Datum>> {
    Ok(Some(Datum::from_f64(0.0)))
}

fn void() -> Result<Option<Datum>> {
    Ok(Some(Datum::ByVal(0)))
}

fn text_arg(a: &[Option<Datum>], i: usize) -> Option<String> {
    let d = a.get(i)?.as_ref()?;
    Some(String::from_utf8_lossy(d.as_bytes()).into_owned())
}

/// `pg_stat_reset_single_table_counters` / `..._function_counters`.
fn reset_one(cx: &FnCx, a: &[Option<Datum>], func: bool) -> Result<Option<Datum>> {
    let env = cx.env()?;
    // a missing object has no entry (stock creates it with the object)
    let exists = if func {
        cx.io.cat.proc(oid0(a)).is_some()
    } else {
        cx.io.cat.rel(oid0(a)).is_some()
    };
    if let (true, Some(h)) = (exists, &env.session.stats_hub) {
        // IsSharedRelation: a shared catalog's stats are under database 0
        let shared = !func && cx.io.cat.rel(oid0(a)).is_some_and(|r| r.relisshared);
        let db = if shared {
            0
        } else {
            env.session.stats.borrow().db
        };
        h.reset_one(db, oid0(a), func);
    }
    void()
}

/// `pg_stat_get_subscription_stats`; a never-reset subscription has no
/// `stats_reset`.
fn sub_stats(cx: &FnCx, a: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let sub = oid0(a);
    let e = cx
        .env()?
        .session
        .stats_hub
        .as_ref()
        .and_then(|h| h.store().subs.get(&sub).copied())
        .unwrap_or_default();
    let mut r = vec![Some(Datum::from_oid(sub))];
    r.extend(e.counts.iter().map(|&n| i8d(n)));
    r.push(ts(e.reset));
    one(r)
}

/// `pg_stat_get_replication_slot(name)`: zeros for a slot without stats.
fn slot_stats(cx: &FnCx, a: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let name = text_arg(a, 0).unwrap_or_default();
    let (s, reset) = (cx.env()?.session.stats_hub.as_ref())
        .and_then(|h| h.store().slots.get(&name).copied())
        .unwrap_or_default();
    let mut r = vec![Some(Datum::from_bytes(name.into_bytes()))];
    for v in [
        s.spill_txns,
        s.spill_count,
        s.spill_bytes,
        s.stream_txns,
        s.stream_count,
        s.stream_bytes,
    ] {
        r.push(i8d(v));
    }
    for v in [
        s.mem_exceeded_count,
        s.total_txns,
        s.total_bytes,
        s.slotsync_skip_count,
    ] {
        r.push(i8d(v));
    }
    r.push(ts(s.slotsync_last_skip));
    r.push(ts(reset));
    one(r)
}

/// `pg_stat_get_subscription(subid)`: the logical replication workers
/// (all of them for NULL).
fn subscription_workers(cx: &FnCx, a: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let want = a.first().and_then(|d| d.as_ref()).map(|d| d.as_oid());
    let lsn = |l: u64| (l != 0).then(|| Datum::from_i64(l as i64));
    let rows: Vec<_> = (cx.env()?.xact.cluster().repworkers.list().into_iter())
        .filter(|w| want.is_none_or(|s| s == w.subid))
        .map(|w| {
            Ok(vec![
                Some(Datum::from_oid(w.subid)),
                (w.relid != 0).then(|| Datum::from_oid(w.relid)),
                Some(Datum::from_i32(w.pid)),
                (w.leader_pid != 0).then(|| Datum::from_i32(w.leader_pid)),
                lsn(w.received_lsn),
                ts(w.last_send_time),
                ts(w.last_receipt_time),
                lsn(w.latest_end_lsn),
                ts(w.latest_end_time),
                txt(if w.leader_pid != 0 {
                    "parallel apply"
                } else if w.seqsync {
                    "sequence synchronization"
                } else if w.relid == 0 {
                    "apply"
                } else {
                    "table synchronization"
                }),
            ])
        })
        .collect();
    Ok(Box::new(rows.into_iter()))
}

/// `pg_stat_reset_replication_slot(name)`: NULL resets every slot.
fn reset_slots(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let slots = env.xact.cluster().slots.list();
    let Some(h) = &env.session.stats_hub else {
        return void();
    };
    match text_arg(a, 0) {
        Some(name) => {
            let Some(s) = slots.iter().find(|s| s.name() == name) else {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "replication slot \"%s\" does not exist",
                    name.as_str()
                ));
            };
            if s.database() != 0 {
                h.reset_slot(&name, true);
            }
        }
        None => (slots.iter())
            .filter(|s| s.database() != 0)
            .for_each(|s| h.reset_slot(&s.name(), true)),
    }
    void()
}

/// `pg_stat_reset_subscription_stats`: NULL resets every subscription.
fn reset_subs(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    if let Some(h) = &cx.env()?.session.stats_hub {
        match a.first().and_then(|d| d.as_ref()) {
            Some(d) => h.reset_sub(d.as_oid()),
            None => cx
                .io
                .cat
                .rows
                .subscription
                .iter()
                .for_each(|s| h.reset_sub(s.oid)),
        }
    }
    void()
}

/// A backend's wait event; one waiting in an injection point reports it
/// (wait event type `InjectionPoint`, event = the point name).
fn wait_names(c: &storage::Cluster, pid: i32, b: &Backend) -> Option<(String, String)> {
    if let Some(p) = c.injection_points().waiting(pid) {
        return Some(("InjectionPoint".into(), p));
    }
    (b.wait.get().map(storage::wait_event::WaitEvent::names)).map(|(a, b)| (a.into(), b.into()))
}

/// `pg_stat_get_activity`: one row per session (`pid` NULL: all).
fn activity(cx: &FnCx, a: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let env = cx.env()?;
    let want = a.first().and_then(|d| d.as_ref()).map(|d| d.as_i32());
    let Some(hub) = &env.session.stats_hub else {
        return Ok(Box::new(std::iter::empty()));
    };
    let t = |s: &str| Some(Datum::from_bytes(s.as_bytes()));
    let mut rows = Vec::new();
    for (pid, b) in hub.backends() {
        if want.is_some_and(|w| w != pid) {
            continue;
        }
        let mut r: Vec<Option<Datum>> = vec![None; 31];
        let perm = has_pgstat_permissions(cx, b.user);
        if !b.aux.is_empty() && b.aux != "walsender" {
            // an auxiliary process: just its pid and type
            r[1] = Some(Datum::from_i32(pid));
            if !perm {
                r[5] = t("<insufficient privilege>");
                rows.push(Ok(r));
                continue;
            }
            r[17] = t(b.aux);
            if let Some((ty, ev)) = wait_names(env.xact.cluster(), pid, &b) {
                (r[6], r[7]) = (t(&ty), t(&ev));
            }
            // an autovacuum worker: its database and what it runs
            if b.db != 0 {
                r[0] = Some(Datum::from_oid(b.db));
                r[2] = Some(Datum::from_oid(b.user));
                {
                    r[4] = t(b.state);
                    r[5] = t(&b.query);
                    r[8] = ts(b.xact_start);
                    r[9] = ts(b.query_start);
                    r[10] = ts(b.backend_start);
                }
            }
            rows.push(Ok(r));
            continue;
        }
        // a physical walsender has no database
        r[0] = (b.db != 0).then(|| Datum::from_oid(b.db));
        r[1] = Some(Datum::from_i32(pid));
        r[2] = Some(Datum::from_oid(b.user));
        if perm {
            r[17] = t(if b.aux.is_empty() {
                "client backend"
            } else {
                b.aux
            });
            r[3] = t(&b.application_name);
            r[4] = t(b.state);
            r[5] = t(&b.query);
            // matches src/backend/utils/adt/pgstatfuncs.c pg_stat_get_activity
            if let Some((ty, ev)) = wait_names(env.xact.cluster(), pid, &b) {
                (r[6], r[7]) = (t(&ty), t(&ev));
            }
            r[8] = ts(b.xact_start);
            r[9] = ts(b.query_start);
            r[10] = ts(b.backend_start);
            r[11] = ts(b.state_change);
            match &b.client {
                Some((addr, port)) => {
                    r[12] = types::network::inet_in(addr).ok().map(Datum::from_bytes);
                    r[14] = Some(Datum::from_i32(*port));
                }
                None => r[14] = Some(Datum::from_i32(-1)),
            }
            r[18] = Some(Datum::from_bool(b.ssl.is_some()));
            if let Some(ssl) = &b.ssl {
                r[19] = t(ssl.version);
                r[20] = t(&ssl.cipher);
                r[21] = Some(Datum::from_i32(ssl.bits));
                r[22] = ssl.client_dn.as_deref().and_then(t);
                r[23] = (ssl.client_serial.as_deref())
                    .and_then(|v| types::numeric_in(v, -1).ok().map(Datum::from_bytes));
                r[24] = ssl.issuer_dn.as_deref().and_then(t);
            }
            r[25] = Some(Datum::from_bool(false));
            r[27] = Some(Datum::from_bool(false));
            r[28] = Some(Datum::from_bool(false));
            // Only our own is known (track_activities: else not reported).
            let qid = env.session.query_id.get();
            if pid == env.session.backend_pid
                && !b.query.is_empty()
                && qid != 0
                && env.guc.guc().bool("track_activities")
            {
                r[30] = Some(Datum::from_i64(qid));
            }
        } else {
            r[5] = t("<insufficient privilege>");
        }
        rows.push(Ok(r));
    }
    Ok(Box::new(rows.into_iter()))
}

/// `pg_stat_get_progress_info`: the sessions running a command of the
/// given type that reports progress.
fn progress_info(cx: &FnCx, a: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    use crate::pgstat::ProgressCommand as P;
    let env = cx.env()?;
    let name = text_arg(a, 0).unwrap_or_default();
    let cmd = match name.to_ascii_lowercase().as_str() {
        "vacuum" => P::Vacuum,
        "analyze" => P::Analyze,
        "repack" => P::Repack,
        "create index" => P::CreateIndex,
        "basebackup" => P::Basebackup,
        "copy" => P::Copy,
        _ => {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "invalid command name: \"%s\"", name
            ));
        }
    };
    let Some(hub) = &env.session.stats_hub else {
        return Ok(Box::new(std::iter::empty()));
    };
    let mut rows = Vec::new();
    for (pid, b) in hub.backends() {
        let Some((c, relid, params)) = b.progress else {
            continue;
        };
        if c != cmd {
            continue;
        }
        let mut r: Vec<Option<Datum>> = vec![None; 23];
        r[0] = Some(Datum::from_i32(pid));
        r[1] = Some(Datum::from_oid(b.db));
        if has_pgstat_permissions(cx, b.user) {
            r[2] = Some(Datum::from_oid(relid));
            for (i, p) in params.iter().enumerate() {
                r[3 + i] = Some(Datum::from_i64(*p));
            }
        }
        rows.push(Ok(r));
    }
    Ok(Box::new(rows.into_iter()))
}

/// The fixed-amount stats, and the cluster's I/O and WAL counts now.
fn fixed(cx: &FnCx) -> Result<Option<(Fixed, IoView)>> {
    let env = cx.env()?;
    let Some(hub) = &env.session.stats_hub else {
        return Ok(None);
    };
    let mode = Consistency::from_guc(env.guc.guc().get("stats_fetch_consistency"));
    let f = env.session.stats.borrow_mut().fetch_fixed(hub, mode);
    let cur = IoView::of(env.xact.cluster(), f.hits, f.reads);
    Ok(Some((f, cur)))
}

fn one(r: Vec<Option<Datum>>) -> Result<super::funcs::Rows> {
    Ok(Box::new(std::iter::once(Ok(r))))
}

fn empty() -> Result<super::funcs::Rows> {
    Ok(Box::new(std::iter::empty()))
}

fn num(n: i64) -> Option<Datum> {
    Some(Datum::from_bytes(types::int8_numeric(n)))
}

fn i8d(n: i64) -> Option<Datum> {
    Some(Datum::from_i64(n))
}

fn txt(s: &str) -> Option<Datum> {
    Some(Datum::from_bytes(s.as_bytes()))
}

/// `pg_stat_get_wal` / `pg_stat_get_backend_wal`'s row.
fn wal_row(v: &IoView, reset: i64) -> Vec<Option<Datum>> {
    vec![
        i8d(v.wal_records),
        i8d(v.wal_fpi),
        num(v.wal_bytes),
        num(v.wal_fpi_bytes),
        i8d(0),
        ts(reset),
    ]
}

/// Backend types, in `BackendType` order.
const BKTYPES: [&str; 14] = [
    "client backend",
    "autovacuum launcher",
    "autovacuum worker",
    "background worker",
    "walsender",
    "slotsync worker",
    "standalone backend",
    "background writer",
    "checkpointer",
    "io worker",
    "startup",
    "walreceiver",
    "walsummarizer",
    "walwriter",
];
const IO_OBJECTS: [&str; 3] = ["relation", "temp relation", "wal"];
const IO_CONTEXTS: [&str; 5] = ["bulkread", "bulkwrite", "init", "normal", "vacuum"];
/// `IOOp`s (evict, fsync, hit, reuse, writeback, extend, read, write) with
/// their count, time and bytes columns of `pg_stat_get_io`.
type IoCols = (usize, Option<usize>, Option<usize>);
const IO_OPS: [IoCols; 8] = [
    (15, None, None),
    (17, Some(18), None),
    (14, None, None),
    (16, None, None),
    (9, Some(10), None),
    (11, Some(13), Some(12)),
    (3, Some(5), Some(4)),
    (6, Some(8), Some(7)),
];

/// `pgstat_tracks_io_object`.
fn tracks_io_object(bk: &str, obj: usize, ctx: usize) -> bool {
    const TEMP: usize = 1;
    const WAL: usize = 2;
    if obj == WAL && ctx != 3 && ctx != 2 {
        return false;
    }
    if ctx != 3 && obj == TEMP {
        return false;
    }
    let no_temp = matches!(
        bk,
        "autovacuum launcher"
            | "background writer"
            | "checkpointer"
            | "autovacuum worker"
            | "standalone backend"
            | "startup"
            | "walsummarizer"
            | "walwriter"
            | "walreceiver"
    );
    if no_temp && ctx == 3 && obj == TEMP {
        return false;
    }
    if matches!(bk, "walsummarizer" | "walreceiver" | "walwriter") && obj != WAL {
        return false;
    }
    if matches!(bk, "checkpointer" | "background writer") && matches!(ctx, 0 | 1 | 4) {
        return false;
    }
    if bk == "autovacuum launcher" && ctx == 4 {
        return false;
    }
    !(matches!(bk, "autovacuum worker" | "autovacuum launcher") && ctx == 1)
}

/// `pgstat_tracks_io_op`.
fn tracks_io_op(bk: &str, obj: usize, ctx: usize, op: usize) -> bool {
    const EVICT: usize = 0;
    const FSYNC: usize = 1;
    const HIT: usize = 2;
    const REUSE: usize = 3;
    const WRITEBACK: usize = 4;
    const EXTEND: usize = 5;
    const READ: usize = 6;
    const WRITE: usize = 7;
    if !tracks_io_object(bk, obj, ctx) {
        return false;
    }
    let wal = obj == 2;
    if bk == "background writer" && matches!(op, READ | EVICT | HIT) {
        return false;
    }
    if bk == "checkpointer" && ((!wal && op == READ) || matches!(op, EVICT | HIT)) {
        return false;
    }
    if matches!(bk, "background writer" | "checkpointer") && op == EXTEND {
        return false;
    }
    if wal
        && op == READ
        && matches!(
            bk,
            "walreceiver"
                | "background writer"
                | "autovacuum launcher"
                | "autovacuum worker"
                | "walwriter"
        )
    {
        return false;
    }
    if obj == 1 && matches!(op, FSYNC | WRITEBACK) {
        return false;
    }
    if ctx == 0 && op == EXTEND {
        return false;
    }
    let strategy = matches!(ctx, 0 | 1 | 4);
    if !strategy && op == REUSE {
        return false;
    }
    if wal && ctx == 2 && !matches!(op, WRITE | FSYNC) {
        return false;
    }
    if wal && ctx == 3 && !matches!(op, WRITE | READ | FSYNC) {
        return false;
    }
    !(strategy && op == FSYNC)
}

/// The count of an I/O cell: the client backend's hits, reads, extends,
/// evictions (and the writes they took) and WAL writes; the checkpointer's
/// relation writes and fsyncs.
fn io_count(bk: &str, obj: usize, ctx: usize, op: usize, v: &IoView) -> i64 {
    // op: 0 evict, 2 hit, 3 reuse, 5 extend, 6 read, 7 write
    if bk == "client backend" && obj == 0 && matches!(ctx, 0 | 1 | 4) {
        let i = match op {
            2 => 0,
            6 => 1,
            5 => 2,
            3 => 3,
            0 => 4,
            7 => 5,
            _ => return 0,
        };
        return v.ctx[ctx][i];
    }
    match (bk, obj, ctx, op) {
        ("client backend", 0, 3, 2) => v.hits,
        ("client backend", 0, 3, 6) => v.reads,
        ("client backend", 0, 3, 5) => v.extends,
        ("client backend", 0, 3, 0) => v.evictions,
        ("client backend", 0, 3, 7) => v.evict_writes,
        ("client backend", 2, 3, 7) => v.wal_writes,
        ("client backend", 2, 3, 1) => v.wal_fsyncs,
        ("walsender", 2, 3, 6) => v.wal_sender_reads,
        ("walreceiver", 2, 3, 7) => v.wal_receiver_writes,
        ("checkpointer", 0, 3, 7) => v.writes,
        ("checkpointer", 0, 3, 1) => v.fsyncs,
        // localbuf.c's pgstat_count_io_op(IOOBJECT_TEMP_RELATION, ...)
        ("client backend", 1, 3, 0) => v.local[0],
        ("client backend", 1, 3, 2) => v.local[1],
        ("client backend", 1, 3, 5) => v.local[2],
        ("client backend", 1, 3, 6) => v.local[3],
        ("client backend", 1, 3, 7) => v.local[4],
        _ => 0,
    }
}

type RowList = Vec<Result<Vec<Option<Datum>>>>;

/// `pg_stat_io_build_tuples` for the backend types `bks`.
fn io_rows(bks: &[&str], v: &IoView, reset: i64) -> RowList {
    let mut rows = Vec::new();
    for bk in bks {
        for (obj, on) in IO_OBJECTS.iter().enumerate() {
            for (ctx, cn) in IO_CONTEXTS.iter().enumerate() {
                if !tracks_io_object(bk, obj, ctx) {
                    continue;
                }
                let mut r: Vec<Option<Datum>> = vec![None; 20];
                r[0] = txt(bk);
                r[1] = txt(on);
                r[2] = txt(cn);
                r[19] = ts(reset);
                for (op, &(c, t, b)) in IO_OPS.iter().enumerate() {
                    if !tracks_io_op(bk, obj, ctx, op) {
                        continue;
                    }
                    let n = io_count(bk, obj, ctx, op, v);
                    r[c] = i8d(n);
                    if let Some(t) = t {
                        r[t] = Some(Datum::from_f64(0.0));
                    }
                    if let Some(b) = b {
                        r[b] = num(if obj != 2 { n * 8192 } else { 0 });
                    }
                }
                rows.push(Ok(r));
            }
        }
    }
    rows
}

/// `pg_stat_get_io`.
fn stat_io(cx: &FnCx, _: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let Some((f, cur)) = fixed(cx)? else {
        return empty();
    };
    let v = cur.since(&f.io_base);
    Ok(Box::new(io_rows(&BKTYPES, &v, f.reset[3]).into_iter()))
}

/// The session's I/O and WAL counts since its backend stats began (or
/// were reset), when `pid` is the session's.
fn backend_view(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<(IoView, i64)>> {
    let env = cx.env()?;
    let Some(pid) = a.first().and_then(|d| d.as_ref()).map(|d| d.as_i32()) else {
        return Ok(None);
    };
    if pid != env.session.backend_pid || env.session.stats_hub.is_none() {
        return Ok(None);
    }
    let Some((_, cur)) = fixed(cx)? else {
        return Ok(None);
    };
    let mut l = env.session.stats.borrow_mut();
    let mine = IoView {
        hits: l.io_hits,
        reads: l.io_reads,
        ..cur
    };
    let base = *l.backend_base.get_or_insert(IoView {
        hits: 0,
        reads: 0,
        ..mine
    });
    Ok(Some((mine.since(&base), l.backend_reset)))
}

fn backend_io(cx: &FnCx, a: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let Some((v, reset)) = backend_view(cx, a)? else {
        return empty();
    };
    Ok(Box::new(
        io_rows(&["client backend"], &v, reset).into_iter(),
    ))
}

fn backend_wal(cx: &FnCx, a: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let Some((v, reset)) = backend_view(cx, a)? else {
        return empty();
    };
    one(wal_row(&v, reset))
}

fn stat_wal(cx: &FnCx, _: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let Some((f, cur)) = fixed(cx)? else {
        return empty();
    };
    one(wal_row(&cur.since(&f.wal_base), f.reset[6]))
}

fn stat_slru(cx: &FnCx, _: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let Some((f, _)) = fixed(cx)? else {
        return empty();
    };
    let rows: Vec<_> = (SLRU_NAMES.iter().zip(f.slru_reset).zip(f.slru_zeroed))
        .map(|((n, t), z)| {
            let mut r = vec![txt(n), i8d(z)];
            r.extend((0..6).map(|_| i8d(0)));
            r.push(ts(t));
            Ok(r)
        })
        .collect();
    Ok(Box::new(rows.into_iter()))
}

fn stat_archiver(cx: &FnCx, _: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let Some((f, _)) = fixed(cx)? else {
        return empty();
    };
    let a = &f.archiver;
    let wal = |s: &str| (!s.is_empty()).then(|| txt(s)).flatten();
    one(vec![
        i8d(a.archived_count),
        wal(&a.last_archived_wal),
        ts(a.last_archived_time),
        i8d(a.failed_count),
        wal(&a.last_failed_wal),
        ts(a.last_failed_time),
        ts(f.reset[0]),
    ])
}

fn stat_prefetch(cx: &FnCx, _: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let Some((f, _)) = fixed(cx)? else {
        return empty();
    };
    let mut r = vec![ts(f.reset[5])];
    r.extend((0..6).map(|_| i8d(0)));
    r.extend((0..3).map(|_| Some(Datum::from_i32(0))));
    one(r)
}

/// `pg_stat_get_lock`: a row per lock type (`LockTagTypeNames`).
fn stat_lock(cx: &FnCx, _: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    const NAMES: [&str; 12] = [
        "relation",
        "extend",
        "frozenid",
        "page",
        "tuple",
        "transactionid",
        "virtualxid",
        "spectoken",
        "object",
        "userlock",
        "advisory",
        "applytransaction",
    ];
    let Some((f, cur)) = fixed(cx)? else {
        return empty();
    };
    let exceeded = cur.since(&f.lock_base).fastpath_exceeded;
    let rows: Vec<_> = (NAMES.iter())
        .map(|n| {
            Ok(vec![
                txt(n),
                i8d(0),
                Some(Datum::from_f64(0.0)),
                i8d(if *n == "relation" { exceeded } else { 0 }),
                ts(f.reset[4]),
            ])
        })
        .collect();
    Ok(Box::new(rows.into_iter()))
}

/// A scalar from the fixed-amount stats.
fn fixed_scalar(cx: &FnCx, f: fn(&Fixed) -> Datum) -> Result<Option<Datum>> {
    Ok(fixed(cx)?.map(|(x, _)| f(&x)))
}

/// The session backend ID `a[0]` names.
fn backend_by_id(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<(i32, Backend)>> {
    let env = cx.env()?;
    let Some(id) = a.first().and_then(|d| d.as_ref()).map(|d| d.as_i32()) else {
        return Ok(None);
    };
    Ok(env
        .session
        .stats_hub
        .as_ref()
        .and_then(|h| (h.backends().into_iter()).find(|(_, b)| b.proc_number as i64 == id as i64)))
}

/// `pg_stat_get_backend_*`: the session's value, if the caller may see it
/// (`HAS_PGSTAT_PERMISSIONS`).
fn backend_field(
    cx: &FnCx,
    a: &[Option<Datum>],
    f: fn(&Backend, bool) -> Option<Datum>,
) -> Result<Option<Datum>> {
    Ok(backend_by_id(cx, a)?.and_then(|(_, b)| f(&b, has_pgstat_permissions(cx, b.user))))
}

/// `pg_stat_get_backend_wait_event_type` / `_wait_event` (`name`).
// matches src/backend/utils/adt/pgstatfuncs.c pg_stat_get_backend_wait_event_type
fn backend_wait(cx: &FnCx, a: &[Option<Datum>], name: bool) -> Result<Option<Datum>> {
    Ok(match backend_by_id(cx, a)? {
        None => txt("<backend information not available>"),
        Some((_, b)) if !has_pgstat_permissions(cx, b.user) => txt("<insufficient privilege>"),
        Some((pid, b)) => wait_names(cx.env()?.xact.cluster(), pid, &b)
            .and_then(|(ty, ev)| txt(if name { &ev } else { &ty })),
    })
}

/// The calling session's own status entry (`MyProcPort` data).
fn own_backend(cx: &FnCx) -> Result<Option<Backend>> {
    let env = cx.env()?;
    let pid = env.session.backend_pid;
    Ok(env
        .session
        .stats_hub
        .as_ref()
        .and_then(|h| h.backends().into_iter().find(|(p, _)| *p == pid))
        .map(|(_, b)| b))
}

fn inet_of(a: &(String, i32)) -> Option<Datum> {
    types::network::inet_in(&a.0).ok().map(Datum::from_bytes)
}

/// `pg_stat_get_backend_client_addr` / `_port` (pgstatfuncs.c).
fn backend_client(cx: &FnCx, a: &[Option<Datum>], port: bool) -> Result<Option<Datum>> {
    let Some((_, b)) = backend_by_id(cx, a)? else {
        return Ok(None);
    };
    if !has_pgstat_permissions(cx, b.user) {
        return Ok(None);
    }
    Ok(match (&b.client, port) {
        (Some(c), false) => inet_of(c),
        (Some(c), true) => Some(Datum::from_i32(c.1)),
        (None, true) => Some(Datum::from_i32(-1)),
        (None, false) => None,
    })
}

/// `inet_client_addr` .. `inet_server_port` (network.c): NULL on a Unix socket.
fn inet_endpoint(cx: &FnCx, server: bool, port: bool) -> Result<Option<Datum>> {
    let Some(b) = own_backend(cx)? else {
        return Ok(None);
    };
    let Some(e) = (if server { &b.server } else { &b.client }) else {
        return Ok(None);
    };
    Ok(if port {
        Some(Datum::from_i32(e.1))
    } else {
        inet_of(e)
    })
}

/// `pg_stat_get_backend_subxact`: (subxact_count, subxact_overflow), NULL
/// for no such backend.
// ponytail: other sessions' subtransaction counts aren't published; 0, false.
fn backend_subxact(cx: &FnCx, a: &[Option<Datum>]) -> Result<Rows> {
    let row = match backend_by_id(cx, a)? {
        Some(_) => vec![Some(Datum::from_i32(0)), Some(Datum::from_bool(false))],
        None => vec![None, None],
    };
    Ok(Box::new(std::iter::once(Ok(row))))
}

/// `HAS_PGSTAT_PERMISSIONS` (pgstatfuncs.c): `pg_read_all_stats`, or the
/// privileges of the session's role (an auxiliary process has none).
fn has_pgstat_permissions(cx: &FnCx, user: storage::Oid) -> bool {
    const ROLE_PG_READ_ALL_STATS: storage::Oid = 3375;
    let Ok(env) = cx.env() else { return false };
    let cat = cx.io.cat;
    cat.has_privs_of_role(env.role, ROLE_PG_READ_ALL_STATS)
        || (user != 0 && cat.has_privs_of_role(env.role, user))
}

/// `pg_stat_reset_shared`.
fn reset_shared(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let kind = text_arg(a, 0);
    if let Some(t) = kind.as_deref()
        && t != "slru"
        && !SHARED_KINDS.contains(&t)
    {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "unrecognized reset target: \"%s\"", t
        )
        .hint(
            "Target must be \"archiver\", \"bgwriter\", \"checkpointer\", \"io\", \"lock\", \"recovery_prefetch\", \"slru\", or \"wal\".",
            errors::args![],
        ));
    }
    let env = cx.env()?;
    if let (Some(h), Some((_, cur))) = (&env.session.stats_hub, fixed(cx)?) {
        h.reset_shared(kind.as_deref(), cur);
    }
    void()
}

/// `pg_stat_reset_slru`: an unknown name is the "other" SLRU.
fn reset_slru(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    if let Some(h) = &cx.env()?.session.stats_hub {
        h.reset_slru(
            text_arg(a, 0)
                .map(|n| (SLRU_NAMES.iter().position(|x| *x == n)).unwrap_or(SLRU_NAMES.len() - 1)),
        );
    }
    void()
}

/// `pg_stat_reset_backend_stats`: only our own backend is reachable.
fn reset_backend(cx: &FnCx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let env = cx.env()?;
    let pid = a.first().and_then(|d| d.as_ref()).map(|d| d.as_i32());
    if pid == Some(env.session.backend_pid)
        && let Some((_, cur)) = fixed(cx)?
    {
        let mut l = env.session.stats.borrow_mut();
        l.backend_base = Some(IoView {
            hits: 0,
            reads: 0,
            ..cur
        });
        l.io_hits = 0;
        l.io_reads = 0;
        l.backend_reset = crate::pgstat::now();
    }
    void()
}

pub fn native(prosrc: &str) -> Option<Native> {
    use Native::{Scalar, Set};
    macro_rules! rel {
        ($f:ident) => {
            Scalar(|cx, a| rel_i64(cx, a, |e| e.$f))
        };
    }
    macro_rules! relts {
        ($f:ident) => {
            Scalar(|cx, a| rel_ts(cx, a, |e| e.$f))
        };
    }
    macro_rules! xact {
        ($f:ident) => {
            Scalar(|cx, a| xact_i64(cx, a, |c| c.$f))
        };
    }
    macro_rules! db {
        ($f:ident) => {
            Scalar(|cx, a| db_i64(cx, a, |e| e.$f))
        };
    }
    Some(match prosrc {
        "pg_stat_get_numscans" => rel!(numscans),
        "pg_stat_get_tuples_returned" => rel!(tuples_returned),
        "pg_stat_get_tuples_fetched" => rel!(tuples_fetched),
        "pg_stat_get_tuples_inserted" => rel!(tuples_inserted),
        "pg_stat_get_tuples_updated" => rel!(tuples_updated),
        "pg_stat_get_tuples_deleted" => rel!(tuples_deleted),
        "pg_stat_get_tuples_hot_updated" => rel!(tuples_hot_updated),
        "pg_stat_get_tuples_newpage_updated" => rel!(tuples_newpage_updated),
        "pg_stat_get_live_tuples" => rel!(live_tuples),
        "pg_stat_get_dead_tuples" => rel!(dead_tuples),
        "pg_stat_get_mod_since_analyze" => rel!(mod_since_analyze),
        "pg_stat_get_ins_since_vacuum" => rel!(ins_since_vacuum),
        "pg_stat_get_blocks_fetched" => rel!(blocks_fetched),
        "pg_stat_get_blocks_hit" => rel!(blocks_hit),
        "pg_stat_get_vacuum_count" => rel!(vacuum_count),
        "pg_stat_get_autovacuum_count" => rel!(autovacuum_count),
        "pg_stat_get_analyze_count" => rel!(analyze_count),
        "pg_stat_get_autoanalyze_count" => rel!(autoanalyze_count),
        "pg_stat_get_total_vacuum_time" => Scalar(|cx, a| rel_f64(cx, a, |e| e.total_vacuum_time)),
        "pg_stat_get_total_autovacuum_time" => {
            Scalar(|cx, a| rel_f64(cx, a, |e| e.total_autovacuum_time))
        }
        "pg_stat_get_total_analyze_time" => {
            Scalar(|cx, a| rel_f64(cx, a, |e| e.total_analyze_time))
        }
        "pg_stat_get_total_autoanalyze_time" => {
            Scalar(|cx, a| rel_f64(cx, a, |e| e.total_autoanalyze_time))
        }
        "pg_stat_get_lastscan" => relts!(lastscan),
        "pg_stat_get_last_vacuum_time" => relts!(last_vacuum_time),
        "pg_stat_get_last_autovacuum_time" => relts!(last_autovacuum_time),
        "pg_stat_get_last_analyze_time" => relts!(last_analyze_time),
        "pg_stat_get_last_autoanalyze_time" => relts!(last_autoanalyze_time),
        "pg_stat_get_stat_reset_time" => relts!(stat_reset_time),
        "pg_stat_get_xact_numscans" => xact!(numscans),
        "pg_stat_get_xact_tuples_returned" => xact!(tuples_returned),
        "pg_stat_get_xact_tuples_fetched" => xact!(tuples_fetched),
        "pg_stat_get_xact_tuples_inserted" => xact!(tuples_inserted),
        "pg_stat_get_xact_tuples_updated" => xact!(tuples_updated),
        "pg_stat_get_xact_tuples_deleted" => xact!(tuples_deleted),
        "pg_stat_get_xact_tuples_hot_updated" => xact!(tuples_hot_updated),
        "pg_stat_get_xact_tuples_newpage_updated" => xact!(tuples_newpage_updated),
        "pg_stat_get_xact_blocks_fetched" => xact!(blocks_fetched),
        "pg_stat_get_xact_blocks_hit" => xact!(blocks_hit),
        // pg_stat_get_function_*: NULL without an entry (times in ms)
        "pg_stat_get_function_calls" => {
            Scalar(|cx, a| Ok(func(cx, a)?.map(|e| Datum::from_i64(e.calls))))
        }
        "pg_stat_get_function_total_time" => {
            Scalar(|cx, a| Ok(func(cx, a)?.map(|e| Datum::from_f64(e.total_time as f64 / 1000.0))))
        }
        "pg_stat_get_function_self_time" => {
            Scalar(|cx, a| Ok(func(cx, a)?.map(|e| Datum::from_f64(e.self_time as f64 / 1000.0))))
        }
        "pg_stat_get_function_stat_reset_time" => {
            Scalar(|cx, a| Ok(func(cx, a)?.and_then(|e| ts(e.stat_reset_time))))
        }
        "pg_stat_get_xact_function_calls" => {
            Scalar(|cx, a| Ok(xact_func(cx, a)?.map(|e| Datum::from_i64(e.calls))))
        }
        "pg_stat_get_xact_function_total_time" => Scalar(|cx, a| {
            Ok(xact_func(cx, a)?.map(|e| Datum::from_f64(e.total_time as f64 / 1000.0)))
        }),
        "pg_stat_get_xact_function_self_time" => Scalar(|cx, a| {
            Ok(xact_func(cx, a)?.map(|e| Datum::from_f64(e.self_time as f64 / 1000.0)))
        }),
        "pg_stat_get_db_xact_commit" => db!(xact_commit),
        "pg_stat_get_db_xact_rollback" => db!(xact_rollback),
        "pg_stat_get_db_blocks_fetched" => db!(blocks_fetched),
        "pg_stat_get_db_blocks_hit" => db!(blocks_hit),
        "pg_stat_get_db_tuples_returned" => db!(tuples_returned),
        "pg_stat_get_db_tuples_fetched" => db!(tuples_fetched),
        "pg_stat_get_db_tuples_inserted" => db!(tuples_inserted),
        "pg_stat_get_db_tuples_updated" => db!(tuples_updated),
        "pg_stat_get_db_tuples_deleted" => db!(tuples_deleted),
        "pg_stat_get_db_sessions" => db!(sessions),
        "pg_stat_get_db_temp_files" => db!(temp_files),
        "pg_stat_get_db_temp_bytes" => db!(temp_bytes),
        // by RecoveryConflictReason
        "pg_stat_get_db_conflict_tablespace" => Scalar(|cx, a| db_i64(cx, a, |e| e.conflicts[1])),
        "pg_stat_get_db_conflict_lock" => Scalar(|cx, a| db_i64(cx, a, |e| e.conflicts[2])),
        "pg_stat_get_db_conflict_snapshot" => Scalar(|cx, a| db_i64(cx, a, |e| e.conflicts[3])),
        "pg_stat_get_db_conflict_logicalslot" => Scalar(|cx, a| db_i64(cx, a, |e| e.conflicts[4])),
        "pg_stat_get_db_conflict_bufferpin" => Scalar(|cx, a| db_i64(cx, a, |e| e.conflicts[5])),
        "pg_stat_get_db_conflict_startup_deadlock" => {
            Scalar(|cx, a| db_i64(cx, a, |e| e.conflicts[6]))
        }
        "pg_stat_get_db_conflict_all" => {
            Scalar(|cx, a| db_i64(cx, a, |e| e.conflicts.iter().sum()))
        }
        "pg_stat_get_db_checksum_failures" => Scalar(|cx, a| {
            if !cx.env()?.xact.cluster().checksums() {
                return Ok(None);
            }
            db_i64(cx, a, |e| e.checksum_failures)
        }),
        "pg_stat_get_db_deadlocks"
        | "pg_stat_get_db_sessions_abandoned"
        | "pg_stat_get_db_sessions_fatal"
        | "pg_stat_get_db_sessions_killed" => Scalar(zero_i64),
        "pg_stat_get_db_parallel_workers_to_launch" => db!(parallel_workers_to_launch),
        "pg_stat_get_db_parallel_workers_launched" => db!(parallel_workers_launched),
        "pg_stat_get_db_blk_read_time"
        | "pg_stat_get_db_blk_write_time"
        | "pg_stat_get_db_session_time"
        | "pg_stat_get_db_active_time"
        | "pg_stat_get_db_idle_in_transaction_time" => Scalar(zero_f64),
        "pg_stat_get_db_checksum_last_failure" => Scalar(|cx, a| {
            if !cx.env()?.xact.cluster().checksums() {
                return Ok(None);
            }
            let db = oid0(a);
            let e = stats(cx, |l, h, m| l.fetch_db(h, m, db))?.flatten();
            Ok(e.and_then(|e| ts(e.checksum_last_failure)))
        }),
        "pg_stat_get_db_stat_reset_time" => Scalar(|cx, a| {
            let db = oid0(a);
            let e = stats(cx, |l, h, m| l.fetch_db(h, m, db))?.flatten();
            Ok(e.and_then(|e| ts(e.stat_reset_time)))
        }),
        "pg_stat_get_db_numbackends" => Scalar(|cx, a| {
            let db = oid0(a);
            let env = cx.env()?;
            let n = (env.session.stats_hub.as_ref())
                .map_or(0, |h| h.backends().iter().filter(|b| b.1.db == db).count());
            Ok(Some(Datum::from_i32(n as i32)))
        }),
        "pg_stat_get_snapshot_timestamp" => Scalar(|cx, _| {
            Ok(stats(cx, |l, _, m| l.snapshot_timestamp(m))?
                .flatten()
                .map(Datum::from_i64))
        }),
        "pg_stat_clear_snapshot" => Scalar(|cx, _| {
            cx.env()?.session.stats.borrow_mut().clear_snapshot();
            void()
        }),
        "pg_stat_force_next_flush" => Scalar(|cx, _| {
            cx.env()?.session.stats.borrow_mut().force_next_flush();
            void()
        }),
        "pg_stat_reset" => Scalar(|cx, _| {
            let env = cx.env()?;
            if let Some(h) = &env.session.stats_hub {
                h.reset_db(env.session.stats.borrow().db);
            }
            void()
        }),
        "pg_stat_reset_single_table_counters" => Scalar(|cx, a| reset_one(cx, a, false)),
        "pg_stat_reset_single_function_counters" => Scalar(|cx, a| reset_one(cx, a, true)),
        "pg_stat_have_stats" => Scalar(|cx, a| {
            let kind = text_arg(a, 0).unwrap_or_default();
            let db = a.get(1).and_then(|d| d.as_ref()).map_or(0, |d| d.as_oid());
            let obj = a.get(2).and_then(|d| d.as_ref()).map_or(0, |d| d.as_i64()) as Oid;
            let have = match kind.to_ascii_lowercase().as_str() {
                "archiver" | "bgwriter" | "checkpointer" | "io" | "lock" | "slru" | "wal" => true,
                k @ ("database" | "relation" | "function") => stats(cx, |l, h, _| {
                    let s = h.store();
                    let mine = db == l.db && l.has_pending(obj, k == "function");
                    match k {
                        "database" => obj == 0 && s.dbs.contains_key(&db),
                        "relation" => mine || s.tabs.contains_key(&(db, obj)),
                        _ => mine || s.funcs.contains_key(&(db, obj)),
                    }
                })?
                .unwrap_or(false),
                "subscription" => {
                    stats(cx, |_, h, _| h.store().subs.contains_key(&obj))?.unwrap_or(false)
                }
                "replslot" | "backend" => false,
                _ => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid statistics kind: \"%s\"", kind
                    ));
                }
            };
            Ok(Some(Datum::from_bool(have)))
        }),
        "pg_stat_get_subscription_stats" => Set(sub_stats),
        "pg_stat_reset_subscription_stats" => Scalar(reset_subs),
        "pg_stat_get_activity" => Set(activity),
        "pg_stat_get_io" => Set(stat_io),
        "pg_stat_get_backend_io" => Set(backend_io),
        "pg_stat_get_wal" => Set(stat_wal),
        "pg_stat_get_backend_wal" => Set(backend_wal),
        "pg_stat_get_slru" => Set(stat_slru),
        "pg_stat_get_archiver" => Set(stat_archiver),
        "pg_stat_get_recovery_prefetch" => Set(stat_prefetch),
        "pg_stat_get_lock" => Set(stat_lock),
        "pg_stat_get_replication_slot" => Set(slot_stats),
        "pg_stat_reset_replication_slot" => Scalar(reset_slots),
        "pg_stat_get_subscription" => Set(subscription_workers),
        "pg_stat_get_bgwriter_buf_written_clean"
        | "pg_stat_get_bgwriter_maxwritten_clean"
        | "pg_stat_get_buf_alloc"
        | "pg_stat_get_checkpointer_restartpoints_timed"
        | "pg_stat_get_checkpointer_restartpoints_requested"
        | "pg_stat_get_checkpointer_restartpoints_performed"
        | "pg_stat_get_checkpointer_slru_written" => Scalar(zero_i64),
        "pg_stat_get_checkpointer_buffers_written" => {
            Scalar(|cx, _| fixed_scalar(cx, |f| Datum::from_i64(f.ckpt_buffers_written)))
        }
        "pg_stat_get_checkpointer_write_time" | "pg_stat_get_checkpointer_sync_time" => {
            Scalar(zero_f64)
        }
        "pg_stat_get_checkpointer_num_timed" => {
            Scalar(|cx, _| fixed_scalar(cx, |f| Datum::from_i64(f.ckpt_timed)))
        }
        "pg_stat_get_checkpointer_num_requested" => {
            Scalar(|cx, _| fixed_scalar(cx, |f| Datum::from_i64(f.ckpt_requested)))
        }
        "pg_stat_get_checkpointer_num_performed" => {
            Scalar(|cx, _| fixed_scalar(cx, |f| Datum::from_i64(f.ckpt_performed)))
        }
        "pg_stat_get_bgwriter_stat_reset_time" => {
            Scalar(|cx, _| Ok(fixed(cx)?.and_then(|(f, _)| ts(f.reset[1]))))
        }
        "pg_stat_get_checkpointer_stat_reset_time" => {
            Scalar(|cx, _| Ok(fixed(cx)?.and_then(|(f, _)| ts(f.reset[2]))))
        }
        // matches src/backend/postmaster/autovacuum.c pg_stat_get_autovacuum_scores
        "pg_stat_get_autovacuum_scores" => Set(|cx, _| {
            let env = cx.env()?;
            let db = env.session.stats.borrow().db;
            let rows = env
                .session
                .av_scores
                .as_ref()
                .map_or_else(Vec::new, |f| f(db, cx.io.cat));
            Ok(Box::new(rows.into_iter().map(|s| {
                let f = |v| Some(Datum::from_f64(v));
                let b = |v| Some(Datum::from_bool(v));
                Ok(vec![
                    Some(Datum::from_oid(s.relid)),
                    f(s.score),
                    f(s.xid),
                    f(s.mxid),
                    f(s.vac),
                    f(s.vac_ins),
                    f(s.anl),
                    b(s.do_vacuum),
                    b(s.do_analyze),
                    b(s.wraparound),
                ])
            })))
        }),
        "pg_stat_get_backend_idset" => Set(|cx, _| {
            let env = cx.env()?;
            let mut ids: Vec<u32> = (env.session.stats_hub.as_ref()).map_or_else(Vec::new, |h| {
                h.backends()
                    .iter()
                    .filter(|b| b.1.aux.is_empty())
                    .map(|b| b.1.proc_number)
                    .collect()
            });
            ids.sort();
            Ok(Box::new(
                ids.into_iter()
                    .map(|i| Ok(vec![Some(Datum::from_i32(i as i32))])),
            ))
        }),
        "pg_stat_get_backend_pid" => {
            Scalar(|cx, a| Ok(backend_by_id(cx, a)?.map(|(pid, _)| Datum::from_i32(pid))))
        }
        "pg_stat_get_backend_dbid" => {
            Scalar(|cx, a| backend_field(cx, a, |b, _| Some(Datum::from_oid(b.db))))
        }
        "pg_stat_get_backend_userid" => {
            Scalar(|cx, a| backend_field(cx, a, |b, _| Some(Datum::from_oid(b.user))))
        }
        "pg_stat_get_backend_activity" => Scalar(|cx, a| {
            backend_field(cx, a, |b, ok| {
                txt(if ok {
                    &b.query
                } else {
                    "<insufficient privilege>"
                })
            })
        }),
        "pg_stat_get_backend_start" => {
            Scalar(|cx, a| backend_field(cx, a, |b, ok| ok.then(|| ts(b.backend_start)).flatten()))
        }
        "pg_stat_get_backend_xact_start" => {
            Scalar(|cx, a| backend_field(cx, a, |b, ok| ok.then(|| ts(b.xact_start)).flatten()))
        }
        "pg_stat_get_backend_activity_start" => {
            Scalar(|cx, a| backend_field(cx, a, |b, ok| ok.then(|| ts(b.query_start)).flatten()))
        }
        "pg_stat_get_backend_client_addr" => Scalar(|cx, a| backend_client(cx, a, false)),
        "pg_stat_get_backend_client_port" => Scalar(|cx, a| backend_client(cx, a, true)),
        "pg_stat_get_backend_subxact" => Set(backend_subxact),
        "inet_client_addr" => Scalar(|cx, _| inet_endpoint(cx, false, false)),
        "inet_client_port" => Scalar(|cx, _| inet_endpoint(cx, false, true)),
        "inet_server_addr" => Scalar(|cx, _| inet_endpoint(cx, true, false)),
        "inet_server_port" => Scalar(|cx, _| inet_endpoint(cx, true, true)),
        "pg_stat_get_backend_wait_event_type" => Scalar(|cx, a| backend_wait(cx, a, false)),
        "pg_stat_get_backend_wait_event" => Scalar(|cx, a| backend_wait(cx, a, true)),
        "pg_stat_reset_shared" => Scalar(reset_shared),
        "pg_stat_reset_slru" => Scalar(reset_slru),
        "pg_stat_reset_backend_stats" => Scalar(reset_backend),
        "pg_stat_get_progress_info" => Set(progress_info),
        // pg_notify (async.c): the same checks as NOTIFY
        "pg_notify" => Scalar(|cx, a| {
            let env = cx.io.env.ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "function needs a session but has none"
                )
            })?;
            let t = |i: usize| {
                a.get(i)
                    .and_then(|d| d.as_ref())
                    .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
                    .unwrap_or_default()
            };
            let (c, p) = (t(0), t(1));
            if c.is_empty() {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "channel name cannot be empty"
                ));
            }
            if c.len() >= 64 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "channel name too long"
                ));
            }
            if p.len() >= 7999 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "payload string too long"
                ));
            }
            crate::notify::queue(env.session, &c, &p);
            Ok(Some(Datum::ByVal(0)))
        }),
        "pg_listening_channels" => Set(|cx, _| {
            let env = cx.io.env.ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "function needs a session but has none"
                )
            })?;
            let rows: Vec<_> = env
                .session
                .notify
                .borrow()
                .listen
                .iter()
                .map(|c| Ok(vec![Some(Datum::from_bytes(c.as_bytes()))]))
                .collect();
            Ok(Box::new(rows.into_iter()))
        }),
        "pg_notification_queue_usage" => Scalar(|cx, _| {
            let usage = (cx.io.env)
                .and_then(|e| e.session.hub.as_ref())
                .map_or(0.0, |h| h.usage());
            Ok(Some(Datum::from_f64(usage)))
        }),
        _ => return None,
    })
}
