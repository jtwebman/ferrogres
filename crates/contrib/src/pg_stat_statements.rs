//! contrib/pg_stat_statements: planning and execution statistics of the
//! statements run, by query identifier, with normalized query texts.
//!
//! ponytail: query texts live in the shared table, not in an external
//! file (pgss_query_texts.stat); no dump at shutdown yet
//! (pg_stat_statements.save has no effect: the server has no shutdown
//! hook for libraries); buffer, WAL, JIT and parallel-worker counters
//! are zero; nested statements (track = all) are only those the server
//! reports below utility statements.

use ext::hooks::{
    ExecutorHook, GucContext, GucDef, GucEnumOption, GucKind, GucUnit, InstrumentOptions,
    JumbleState, QueryDesc, Statement, StatementHook, UtilityKind,
};
use ext::{Cx, Datum, Function, Library, Oid, Registry, Result, Rows, error, sqlstate};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const LIBRARY: Library = Library {
    name: "pg_stat_statements",
    register,
};

const fn def(
    name: &'static str,
    short_desc: &'static str,
    ctx: GucContext,
    kind: GucKind,
) -> GucDef {
    GucDef {
        name,
        short_desc,
        long_desc: None,
        context: ctx,
        unit: GucUnit::None,
        flags: 0,
        kind,
    }
}

const TRACK_NONE: i32 = 0;
const TRACK_TOP: i32 = 1;
const TRACK_ALL: i32 = 2;

// matches contrib/pg_stat_statements/pg_stat_statements.c _PG_init
static GUCS: [GucDef; 5] = [
    def(
        "pg_stat_statements.max",
        "Sets the maximum number of statements tracked by pg_stat_statements.",
        GucContext::Postmaster,
        GucKind::Int {
            boot: 5000,
            min: 100,
            max: i32::MAX / 2,
        },
    ),
    def(
        "pg_stat_statements.track",
        "Selects which statements are tracked by pg_stat_statements.",
        GucContext::Suset,
        GucKind::Enum {
            boot: TRACK_TOP,
            options: &[
                GucEnumOption {
                    name: "none",
                    val: TRACK_NONE,
                    hidden: false,
                },
                GucEnumOption {
                    name: "top",
                    val: TRACK_TOP,
                    hidden: false,
                },
                GucEnumOption {
                    name: "all",
                    val: TRACK_ALL,
                    hidden: false,
                },
            ],
        },
    ),
    def(
        "pg_stat_statements.track_utility",
        "Selects whether utility commands are tracked by pg_stat_statements.",
        GucContext::Suset,
        GucKind::Bool { boot: true },
    ),
    def(
        "pg_stat_statements.track_planning",
        "Selects whether planning duration is tracked by pg_stat_statements.",
        GucContext::Suset,
        GucKind::Bool { boot: false },
    ),
    def(
        "pg_stat_statements.save",
        "Save pg_stat_statements statistics across server shutdowns.",
        GucContext::Sighup,
        GucKind::Bool { boot: true },
    ),
];

fn register(r: &mut Registry) {
    for g in &GUCS {
        r.guc(g);
    }
    r.reserve_guc_prefix("pg_stat_statements");
    r.enable_query_id();
    r.statement_hook(&PGSS);
    r.executor_hook(&PGSS);
    r.add("pg_stat_statements_reset", Function::WithCx(reset));
    r.add("pg_stat_statements_reset_1_7", Function::WithCx(reset_1_7));
    r.add(
        "pg_stat_statements_reset_1_11",
        Function::WithCx(reset_1_11),
    );
    for (s, f) in [
        ("pg_stat_statements", v1_0 as ext::CxSetFn),
        ("pg_stat_statements_1_2", |cx, a| stats(cx, a, V1_2)),
        ("pg_stat_statements_1_3", |cx, a| stats(cx, a, V1_3)),
        ("pg_stat_statements_1_8", |cx, a| stats(cx, a, V1_8)),
        ("pg_stat_statements_1_9", |cx, a| stats(cx, a, V1_9)),
        ("pg_stat_statements_1_10", |cx, a| stats(cx, a, V1_10)),
        ("pg_stat_statements_1_11", |cx, a| stats(cx, a, V1_11)),
        ("pg_stat_statements_1_12", |cx, a| stats(cx, a, V1_12)),
        ("pg_stat_statements_1_13", |cx, a| stats(cx, a, V1_13)),
        ("pg_stat_statements_info", info),
    ] {
        r.add(s, Function::WithCxSet(f));
    }
}

// --- settings ---

fn guc(cx: &dyn Cx, name: &str) -> String {
    cx.guc(name).ok().flatten().unwrap_or_default()
}

/// Loaded through shared_preload_libraries (`_PG_init` installs nothing
/// otherwise).
fn preloaded(cx: &dyn Cx) -> bool {
    guc(cx, "shared_preload_libraries")
        .split(',')
        .any(|l| l.trim().trim_matches('"') == "pg_stat_statements")
}

/// `pgss_enabled(level)`.
fn enabled(cx: &dyn Cx, level: u32) -> bool {
    match guc(cx, "pg_stat_statements.track").as_str() {
        "all" => true,
        "top" => level == 0,
        _ => false,
    }
}

fn on(cx: &dyn Cx, name: &str) -> bool {
    guc(cx, name) == "on"
}

// --- the shared table ---

const PLAN: usize = 0;
const EXEC: usize = 1;
const USAGE_INIT: f64 = 1.0;
const ASSUMED_MEDIAN_INIT: f64 = 10.0;
const USAGE_DECREASE_FACTOR: f64 = 0.99;
const STICKY_DECREASE_FACTOR: f64 = 0.50;
const USAGE_DEALLOC_PERCENT: usize = 5;

/// `pgssHashKey`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    userid: Oid,
    dbid: Oid,
    queryid: i64,
    toplevel: bool,
}

/// `Counters` (the ones we fill).
#[derive(Clone, Debug, Default)]
struct Counters {
    calls: [i64; 2],
    total_time: [f64; 2],
    min_time: [f64; 2],
    max_time: [f64; 2],
    mean_time: [f64; 2],
    sum_var_time: [f64; 2],
    rows: i64,
    usage: f64,
    generic_plan_calls: i64,
    custom_plan_calls: i64,
}

impl Counters {
    fn sticky(&self) -> bool {
        self.calls[PLAN] + self.calls[EXEC] == 0
    }
}

/// `pgssEntry`, with its query text.
#[derive(Clone, Debug)]
struct Entry {
    counters: Counters,
    query: String,
    stats_since: i64,
    minmax_stats_since: i64,
}

/// `pgssSharedState` and the hash table.
#[derive(Debug)]
struct Shared {
    entries: HashMap<Key, Entry>,
    cur_median_usage: f64,
    dealloc: i64,
    stats_reset: i64,
}

type Pgss = Mutex<Shared>;

fn shared(cx: &dyn Cx) -> Result<Arc<Pgss>> {
    let a = cx.shared_state("pg_stat_statements", &mut || {
        Arc::new(Mutex::new(Shared {
            entries: HashMap::new(),
            cur_median_usage: ASSUMED_MEDIAN_INIT,
            dealloc: 0,
            stats_reset: now(),
        }))
    })?;
    a.downcast::<Pgss>()
        .map_err(|_| error!(sqlstate::INTERNAL_ERROR, "pg_stat_statements state"))
}

/// `GetCurrentTimestamp`.
fn now() -> i64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    d.as_micros() as i64 - 946_684_800_000_000
}

fn not_preloaded() -> ext::Error {
    error!(
        sqlstate::OBJECT_NOT_IN_PREREQUISITE_STATE,
        "pg_stat_statements must be loaded via \"shared_preload_libraries\""
    )
}

/// The table, if the library was preloaded.
fn table(cx: &dyn Cx) -> Result<Arc<Pgss>> {
    if !preloaded(cx) {
        return Err(not_preloaded());
    }
    shared(cx)
}

// matches pg_stat_statements.c entry_dealloc
fn entry_dealloc(s: &mut Shared) {
    let mut keys: Vec<(Key, f64)> = Vec::with_capacity(s.entries.len());
    for (k, e) in s.entries.iter_mut() {
        e.counters.usage *= if e.counters.sticky() {
            STICKY_DECREASE_FACTOR
        } else {
            USAGE_DECREASE_FACTOR
        };
        keys.push((*k, e.counters.usage));
    }
    keys.sort_by(|a, b| a.1.total_cmp(&b.1));
    if !keys.is_empty() {
        s.cur_median_usage = keys[keys.len() / 2].1;
    }
    let n = (keys.len() * USAGE_DEALLOC_PERCENT / 100)
        .max(10)
        .min(keys.len());
    for (k, _) in &keys[..n] {
        s.entries.remove(k);
    }
    s.dealloc += 1;
}

/// `CleanQuerytext`: the statement at `loc` (`len` 0: to the end) of
/// `query` without surrounding whitespace, and its new location.
fn clean_querytext(query: &str, loc: i32, len: i32) -> (&str, i32) {
    let (mut loc, mut q) = if loc >= 0 && (loc as usize) <= query.len() {
        let rest = &query[loc as usize..];
        let l = if len <= 0 {
            rest.len()
        } else {
            (len as usize).min(rest.len())
        };
        (loc, &rest[..l])
    } else {
        (0, query)
    };
    // scanner_isspace
    let sp = |c: char| matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0c' | '\x0b');
    let t = q.trim_start_matches(sp);
    loc += (q.len() - t.len()) as i32;
    q = t.trim_end_matches(sp);
    (q, loc)
}

// matches pg_stat_statements.c generate_normalized_query
fn generate_normalized_query(j: &JumbleState, query: &str, query_loc: i32) -> String {
    let b = query.as_bytes();
    let mut out = Vec::with_capacity(b.len() + j.clocations.len() * 10);
    let (mut quer_loc, mut last_off, mut last_tok_len) = (0usize, 0usize, 0usize);
    let mut n = 0;
    for l in &j.clocations {
        if l.extern_param && !j.has_squashed_lists {
            continue;
        }
        if l.length < 0 {
            continue;
        }
        let off = (l.location - query_loc) as usize;
        let tok_len = l.length as usize;
        if off < last_off + last_tok_len || off + tok_len > b.len() {
            continue;
        }
        let len_to_wrt = off - last_off - last_tok_len;
        out.extend_from_slice(&b[quer_loc..quer_loc + len_to_wrt]);
        n += 1;
        out.extend_from_slice(
            format!(
                "${}{}",
                n + j.highest_extern_param_id,
                if l.squashed { " /*, ... */" } else { "" }
            )
            .as_bytes(),
        );
        quer_loc = off + tok_len;
        last_off = off;
        last_tok_len = tok_len;
    }
    out.extend_from_slice(&b[quer_loc.min(b.len())..]);
    String::from_utf8_lossy(&out).into_owned()
}

/// What `pgss_store` records.
enum Store<'a> {
    /// The normalized text only (a sticky entry).
    Text(&'a JumbleState),
    Plan(f64),
    Exec {
        ms: f64,
        rows: u64,
        cached: Option<bool>,
    },
}

// matches pg_stat_statements.c pgss_store
fn store(cx: &dyn Cx, s: &Statement, what: Store) -> Result<()> {
    if s.query_id == 0 {
        return Ok(());
    }
    let pgss = shared(cx)?;
    let (query, loc) = clean_querytext(s.query_string, s.stmt_location, s.stmt_len);
    let key = Key {
        userid: cx.current_user(),
        dbid: cx.database_oid(),
        queryid: s.query_id,
        toplevel: s.nesting_level == 0,
    };
    let max: usize = guc(cx, "pg_stat_statements.max").parse().unwrap_or(5000);
    let mut sh = pgss.lock().unwrap();
    if !sh.entries.contains_key(&key) {
        let text = match &what {
            Store::Text(j) => generate_normalized_query(j, query, loc),
            _ => query.to_string(),
        };
        // entry_alloc
        while sh.entries.len() >= max {
            entry_dealloc(&mut sh);
        }
        let usage = match what {
            Store::Text(_) => sh.cur_median_usage,
            _ => USAGE_INIT,
        };
        let t = now();
        sh.entries.insert(
            key,
            Entry {
                counters: Counters {
                    usage,
                    ..Default::default()
                },
                query: text,
                stats_since: t,
                minmax_stats_since: t,
            },
        );
    }
    let (kind, ms, rows, cached) = match what {
        Store::Text(_) => return Ok(()),
        Store::Plan(ms) => (PLAN, ms, 0, None),
        Store::Exec { ms, rows, cached } => (EXEC, ms, rows, cached),
    };
    let c = &mut sh.entries.get_mut(&key).unwrap().counters;
    if c.sticky() {
        c.usage = USAGE_INIT;
    }
    c.calls[kind] += 1;
    c.total_time[kind] += ms;
    if c.calls[kind] == 1 {
        c.min_time[kind] = ms;
        c.max_time[kind] = ms;
        c.mean_time[kind] = ms;
    } else {
        // Welford's method
        let old_mean = c.mean_time[kind];
        c.mean_time[kind] += (ms - old_mean) / c.calls[kind] as f64;
        c.sum_var_time[kind] += (ms - old_mean) * (ms - c.mean_time[kind]);
        if c.min_time[kind] == 0.0 && c.max_time[kind] == 0.0 {
            c.min_time[kind] = ms;
            c.max_time[kind] = ms;
        } else {
            c.min_time[kind] = c.min_time[kind].min(ms);
            c.max_time[kind] = c.max_time[kind].max(ms);
        }
    }
    c.rows += rows as i64;
    c.usage += 1.0;
    match cached {
        Some(true) => c.generic_plan_calls += 1,
        Some(false) => c.custom_plan_calls += 1,
        None => {}
    }
    Ok(())
}

// --- hooks ---

struct PgStatStatements;
static PGSS: PgStatStatements = PgStatStatements;

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

impl StatementHook for PgStatStatements {
    // matches pg_stat_statements.c pgss_post_parse_analyze
    fn post_parse_analyze(
        &self,
        cx: &dyn Cx,
        s: &Statement,
        jumble: Option<&JumbleState>,
    ) -> Result<()> {
        if !preloaded(cx) || !enabled(cx, s.nesting_level) {
            return Ok(());
        }
        // EXECUTE: its statements count for the PREPARE
        if s.utility == Some(UtilityKind::Execute) && on(cx, "pg_stat_statements.track_utility") {
            return Ok(());
        }
        match jumble {
            Some(j) if !j.clocations.is_empty() => store(cx, s, Store::Text(j)),
            _ => Ok(()),
        }
    }

    // matches pg_stat_statements.c pgss_planner
    fn planned(&self, cx: &dyn Cx, s: &Statement, elapsed: Duration) -> Result<()> {
        if preloaded(cx)
            && enabled(cx, s.nesting_level)
            && on(cx, "pg_stat_statements.track_planning")
        {
            store(cx, s, Store::Plan(ms(elapsed)))?;
        }
        Ok(())
    }

    // matches pg_stat_statements.c pgss_ProcessUtility (the settings as
    // the statement starts)
    fn utility_start(&self, cx: &dyn Cx, s: &Statement) -> Result<bool> {
        Ok(preloaded(cx)
            && on(cx, "pg_stat_statements.track_utility")
            && enabled(cx, s.nesting_level)
            && !matches!(s.utility, Some(UtilityKind::Execute | UtilityKind::Prepare)))
    }

    fn utility(&self, cx: &dyn Cx, s: &Statement, elapsed: Duration, rows: u64) -> Result<()> {
        store(
            cx,
            s,
            Store::Exec {
                ms: ms(elapsed),
                rows,
                cached: None,
            },
        )
    }
}

impl ExecutorHook for PgStatStatements {
    // matches pg_stat_statements.c pgss_ExecutorStart
    fn start(&self, cx: &dyn Cx, q: &dyn QueryDesc) -> Result<Option<InstrumentOptions>> {
        if preloaded(cx) && enabled(cx, q.nesting_level()) && q.query_id() != 0 {
            return Ok(Some(InstrumentOptions::default()));
        }
        Ok(None)
    }

    // matches pg_stat_statements.c pgss_ExecutorEnd
    fn end(&self, cx: &dyn Cx, q: &dyn QueryDesc) -> Result<()> {
        let (stmt_location, stmt_len) = q.stmt_location();
        let s = Statement {
            query_string: q.source_text(),
            stmt_location,
            stmt_len,
            query_id: q.query_id(),
            nesting_level: q.nesting_level(),
            utility: None,
        };
        store(
            cx,
            &s,
            Store::Exec {
                ms: ms(q.total_time()),
                rows: q.rows_processed(),
                cached: q.cached_plan(),
            },
        )
    }
}

// --- SQL functions ---

fn oid_arg(a: &[Option<Datum>], i: usize) -> Oid {
    a.get(i).and_then(|d| d.as_ref()).map_or(0, |d| d.as_oid())
}

// matches pg_stat_statements.c entry_reset
fn entry_reset(
    cx: &dyn Cx,
    userid: Oid,
    dbid: Oid,
    queryid: i64,
    minmax_only: bool,
) -> Result<i64> {
    let pgss = table(cx)?;
    let mut sh = pgss.lock().unwrap();
    let num_entries = sh.entries.len();
    let stats_reset = now();
    let matches = |k: &Key| {
        (userid == 0 || k.userid == userid)
            && (dbid == 0 || k.dbid == dbid)
            && (queryid == 0 || k.queryid == queryid)
    };
    let keys: Vec<Key> = sh.entries.keys().filter(|k| matches(k)).copied().collect();
    let mut removed = 0;
    for k in keys {
        if minmax_only {
            let e = sh.entries.get_mut(&k).unwrap();
            e.counters.min_time = [0.0; 2];
            e.counters.max_time = [0.0; 2];
            e.minmax_stats_since = stats_reset;
        } else {
            sh.entries.remove(&k);
            removed += 1;
        }
    }
    if removed == num_entries {
        sh.dealloc = 0;
        sh.stats_reset = stats_reset;
    }
    Ok(stats_reset)
}

fn reset(cx: &dyn Cx, _a: &[Option<Datum>]) -> Result<Option<Datum>> {
    entry_reset(cx, 0, 0, 0, false)?;
    Ok(Some(Datum::from_word(0)))
}

fn reset_1_7(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let qid = a.get(2).and_then(|d| d.as_ref()).map_or(0, |d| d.as_i64());
    entry_reset(cx, oid_arg(a, 0), oid_arg(a, 1), qid, false)?;
    Ok(Some(Datum::from_word(0)))
}

fn reset_1_11(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let qid = a.get(2).and_then(|d| d.as_ref()).map_or(0, |d| d.as_i64());
    let minmax = a
        .get(3)
        .and_then(|d| d.as_ref())
        .is_some_and(|d| d.as_bool());
    let t = entry_reset(cx, oid_arg(a, 0), oid_arg(a, 1), qid, minmax)?;
    Ok(Some(Datum::from_i64(t)))
}

// pgssVersion
const V1_0: u32 = 0;
const V1_1: u32 = 1;
const V1_2: u32 = 2;
const V1_3: u32 = 3;
const V1_8: u32 = 8;
const V1_9: u32 = 9;
const V1_10: u32 = 10;
const V1_11: u32 = 11;
const V1_12: u32 = 12;
const V1_13: u32 = 13;

fn v1_0(cx: &dyn Cx, _a: &[Option<Datum>]) -> Result<Rows> {
    internal(cx, V1_0, true)
}

fn stats(cx: &dyn Cx, a: &[Option<Datum>], v: u32) -> Result<Rows> {
    let showtext = a
        .first()
        .and_then(|d| d.as_ref())
        .is_none_or(|d| d.as_bool());
    internal(cx, v, showtext)
}

// matches pg_stat_statements.c pg_stat_statements_internal
fn internal(cx: &dyn Cx, mut v: u32, showtext: bool) -> Result<Rows> {
    let userid = cx.current_user();
    let allowed = cx.superuser() || cx.has_privs_of_role("pg_read_all_stats")?;
    let pgss = table(cx)?;
    let natts = cx.result_columns()?.len();
    let want = match natts {
        14 => V1_0,
        18 => {
            v = V1_1;
            V1_0
        }
        19 => V1_2,
        23 => V1_3,
        32 => V1_8,
        33 => V1_9,
        43 => V1_10,
        49 => V1_11,
        52 => V1_12,
        54 => V1_13,
        _ => u32::MAX,
    };
    if want != v && !(natts == 18 && want == V1_0) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "incorrect number of output arguments"
        ));
    }
    let sh = pgss.lock().unwrap();
    let mut rows = Vec::new();
    let i64d = |n: i64| Some(Datum::from_i64(n));
    let f64d = |n: f64| Some(Datum::from_f64(n));
    for (k, e) in &sh.entries {
        let c = &e.counters;
        if c.sticky() {
            continue;
        }
        let mut r: Vec<Option<Datum>> = Vec::with_capacity(natts);
        r.push(Some(Datum::from_oid(k.userid)));
        r.push(Some(Datum::from_oid(k.dbid)));
        if v >= V1_9 {
            r.push(Some(Datum::from_bool(k.toplevel)));
        }
        if allowed || k.userid == userid {
            if v >= V1_2 {
                r.push(i64d(k.queryid));
            }
            r.push(showtext.then(|| Datum::from_bytes(e.query.as_bytes().to_vec())));
        } else {
            if v >= V1_2 {
                r.push(None);
            }
            r.push(showtext.then(|| Datum::from_bytes(b"<insufficient privilege>".to_vec())));
        }
        for kind in [PLAN, EXEC] {
            if kind == EXEC || v >= V1_8 {
                r.push(i64d(c.calls[kind]));
                r.push(f64d(c.total_time[kind]));
            }
            if (kind == EXEC && v >= V1_3) || v >= V1_8 {
                r.push(f64d(c.min_time[kind]));
                r.push(f64d(c.max_time[kind]));
                r.push(f64d(c.mean_time[kind]));
                let stddev = if c.calls[kind] > 1 {
                    (c.sum_var_time[kind] / c.calls[kind] as f64).sqrt()
                } else {
                    0.0
                };
                r.push(f64d(stddev));
            }
        }
        r.push(i64d(c.rows));
        // shared_blks_hit, _read, [_dirtied], _written, local ditto, temp
        let blks = if v >= V1_1 { 10 } else { 8 };
        r.extend((0..blks).map(|_| i64d(0)));
        if v >= V1_1 {
            r.extend([f64d(0.0), f64d(0.0)]);
        }
        if v >= V1_11 {
            r.extend([f64d(0.0), f64d(0.0)]);
        }
        if v >= V1_10 {
            r.extend([f64d(0.0), f64d(0.0)]);
        }
        if v >= V1_8 {
            r.extend([i64d(0), i64d(0)]);
            r.push(Some(cx.type_input(1700, "0", -1)?));
        }
        if v >= V1_12 {
            r.push(i64d(0));
        }
        if v >= V1_10 {
            for _ in 0..4 {
                r.extend([i64d(0), f64d(0.0)]);
            }
        }
        if v >= V1_11 {
            r.extend([i64d(0), f64d(0.0)]);
        }
        if v >= V1_12 {
            r.extend([i64d(0), i64d(0)]);
        }
        if v >= V1_13 {
            r.extend([i64d(c.generic_plan_calls), i64d(c.custom_plan_calls)]);
        }
        if v >= V1_11 {
            r.extend([i64d(e.stats_since), i64d(e.minmax_stats_since)]);
        }
        rows.push(Ok(r));
    }
    Ok(Box::new(rows.into_iter()))
}

// matches pg_stat_statements.c pg_stat_statements_info
fn info(cx: &dyn Cx, _a: &[Option<Datum>]) -> Result<Rows> {
    let pgss = table(cx)?;
    let sh = pgss.lock().unwrap();
    let r = vec![
        Some(Datum::from_i64(sh.dealloc)),
        Some(Datum::from_i64(sh.stats_reset)),
    ];
    Ok(Box::new(std::iter::once(Ok(r))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ext::hooks::LocationLen;

    fn loc(location: i32, length: i32, squashed: bool) -> LocationLen {
        LocationLen {
            location,
            length,
            squashed,
            extern_param: false,
        }
    }

    #[test]
    fn normalizes() {
        let q = "SELECT 1; SELECT 'a', -2 WHERE x IN (1, 2, 3)";
        let (s, l) = clean_querytext(q, 9, 0);
        assert_eq!((s, l), ("SELECT 'a', -2 WHERE x IN (1, 2, 3)", 10));
        let j = JumbleState {
            clocations: vec![loc(17, 3, false), loc(22, 2, false), loc(37, 7, true)],
            highest_extern_param_id: 0,
            has_squashed_lists: true,
        };
        assert_eq!(
            generate_normalized_query(&j, s, l),
            "SELECT $1, $2 WHERE x IN ($3 /*, ... */)"
        );
    }
}
