//! The cumulative-statistics functions (src/backend/utils/adt/pgstatfuncs.c)
//! over [`crate::pgstat`], and `pg_notify` & co.

use super::funcs::{FnCx, Native};
use crate::pgstat::{Consistency, DbEntry, FuncEntry, Local, StatsHub, TabCounts, TabEntry};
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
    if let Some(h) = &env.session.stats_hub {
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

/// `pg_stat_get_activity`: one row per session (`pid` NULL: all).
fn activity(cx: &FnCx, a: &[Option<Datum>]) -> Result<super::funcs::Rows> {
    let env = cx.env()?;
    let want = a.first().and_then(|d| d.as_ref()).map(|d| d.as_i32());
    let Some(hub) = &env.session.stats_hub else {
        return Ok(Box::new(std::iter::empty()));
    };
    let me = env.role;
    let t = |s: &str| Some(Datum::from_bytes(s.as_bytes()));
    let mut rows = Vec::new();
    for (pid, b) in hub.backends() {
        if want.is_some_and(|w| w != pid) {
            continue;
        }
        let mut r: Vec<Option<Datum>> = vec![None; 31];
        r[0] = Some(Datum::from_oid(b.db));
        r[1] = Some(Datum::from_i32(pid));
        r[2] = Some(Datum::from_oid(b.user));
        r[17] = t("client backend");
        // HAS_PGSTAT_PERMISSIONS: superuser or the same role
        if env.superuser || b.user == me {
            r[3] = t(&b.application_name);
            r[4] = t(b.state);
            r[5] = t(&b.query);
            if b.state != "active" {
                r[6] = t("Client");
                r[7] = t("ClientRead");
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
            r[18] = Some(Datum::from_bool(false));
            r[25] = Some(Datum::from_bool(false));
            r[27] = Some(Datum::from_bool(false));
            r[28] = Some(Datum::from_bool(false));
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
        "cluster" => P::Cluster,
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
        // HAS_PGSTAT_PERMISSIONS
        if env.superuser || b.user == env.role {
            r[2] = Some(Datum::from_oid(relid));
            for (i, p) in params.iter().enumerate() {
                r[3 + i] = Some(Datum::from_i64(*p));
            }
        }
        rows.push(Ok(r));
    }
    Ok(Box::new(rows.into_iter()))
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
        "pg_stat_get_db_conflict_tablespace"
        | "pg_stat_get_db_conflict_lock"
        | "pg_stat_get_db_conflict_snapshot"
        | "pg_stat_get_db_conflict_logicalslot"
        | "pg_stat_get_db_conflict_bufferpin"
        | "pg_stat_get_db_conflict_startup_deadlock"
        | "pg_stat_get_db_conflict_all"
        | "pg_stat_get_db_deadlocks"
        | "pg_stat_get_db_checksum_failures"
        | "pg_stat_get_db_temp_files"
        | "pg_stat_get_db_temp_bytes"
        | "pg_stat_get_db_sessions_abandoned"
        | "pg_stat_get_db_sessions_fatal"
        | "pg_stat_get_db_sessions_killed"
        | "pg_stat_get_db_parallel_workers_to_launch"
        | "pg_stat_get_db_parallel_workers_launched" => Scalar(zero_i64),
        "pg_stat_get_db_blk_read_time"
        | "pg_stat_get_db_blk_write_time"
        | "pg_stat_get_db_session_time"
        | "pg_stat_get_db_active_time"
        | "pg_stat_get_db_idle_in_transaction_time" => Scalar(zero_f64),
        "pg_stat_get_db_checksum_last_failure" => Scalar(|_, _| Ok(None)),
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
        "pg_stat_reset_shared" => Scalar(|_, a| {
            match text_arg(a, 0).as_deref() {
                None
                | Some(
                    "archiver" | "bgwriter" | "checkpointer" | "io" | "lock" | "recovery_prefetch"
                    | "slru" | "wal",
                ) => {}
                Some(t) => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "unrecognized reset target: \"%s\"", t
                    )
                    .hint(
                        "Target must be \"archiver\", \"bgwriter\", \"checkpointer\", \"io\", \"lock\", \"recovery_prefetch\", \"slru\", or \"wal\".",
                        errors::args![],
                    ));
                }
            }
            void()
        }),
        "pg_stat_reset_slru" | "pg_stat_reset_backend_stats" => Scalar(|_, _| void()),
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
                "replslot" | "subscription" | "backend" => false,
                _ => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid statistics kind: \"%s\"", kind
                    ));
                }
            };
            Ok(Some(Datum::from_bool(have)))
        }),
        "pg_stat_get_activity" => Set(activity),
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
                .listen
                .borrow()
                .iter()
                .map(|c| Ok(vec![Some(Datum::from_bytes(c.as_bytes()))]))
                .collect();
            Ok(Box::new(rows.into_iter()))
        }),
        // the queue is never more than a few entries long
        "pg_notification_queue_usage" => Scalar(|_, _| Ok(Some(Datum::from_f64(0.0)))),
        _ => return None,
    })
}
