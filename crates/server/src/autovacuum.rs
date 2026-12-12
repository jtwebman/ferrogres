//! Autovacuum (src/backend/postmaster/autovacuum.c): a launcher thread
//! starts up to `autovacuum_max_workers` worker threads, each running
//! VACUUM and ANALYZE in one database on the tables whose statistics
//! (`pg_stat_*_tables`) cross the thresholds, and anti-wraparound VACUUM
//! on tables whose `relfrozenxid`/`relminmxid` got too old, even with
//! `autovacuum` off.
//!
//! A worker is a session without a client: it runs each table's VACUUM or
//! ANALYZE as the statement a user would type, with SKIP_LOCKED (busy
//! tables wait for the next round) unless it is for wraparound. It is in
//! the session list, so shutdown and DROP DATABASE end it; VACUUM checks
//! for that at every heap page.
//!
//! ponytail: no work items (BRIN summarize), no orphaned temp table
//! cleanup, and the configuration is read once at start
//! (there is no reload).

use crate::session::{Registered, Session, encoding_name, panic_error};
use crate::{Flags, Handle, Shared};
use catalog::{CatalogSnapshot, PgClass};
use errors::{Msg, PgError, Severity, args};
use guc::{Action, Context, Guc, Source};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};
use storage::Oid;
use storage::xact::xid_precedes;

/// `FirstNormalTransactionId`.
const FIRST_NORMAL_XID: u32 = 3;

/// A running worker (`WorkerInfoData`).
pub struct Worker {
    pid: i32,
    /// Its slot: proc number `max_connections + slot`.
    slot: u32,
    db: Oid,
    /// The table it is on (`wi_tableoid`), 0 if none, and whether that
    /// one is shared (`wi_sharedrel`).
    table: Oid,
    shared_rel: bool,
    /// No per-table cost settings: it shares the cost limit
    /// (`wi_dobalance`).
    balance: bool,
}

/// `MIN_AUTOVAC_SLEEPTIME` (ms).
const MIN_SLEEP: Duration = Duration::from_millis(100);
/// `StatisticRelationId`: never analyzed by autovacuum.
const STATISTIC_RELATION_ID: Oid = 2619;
/// `BOOTSTRAP_SUPERUSERID`: whom the workers run as.
const BOOTSTRAP_SUPERUSERID: Oid = 10;

/// `AutoVacuumingActive`.
fn active(g: &Guc) -> bool {
    g.bool("autovacuum") && g.bool("track_counts")
}

/// `recent - max_age`, stepping over the special ids below `first`.
fn force_limit(recent: u32, max_age: u32, first: u32) -> u32 {
    let l = recent.wrapping_sub(max_age);
    if l < first { l.wrapping_sub(first) } else { l }
}

/// `MultiXactIdPrecedes`.
fn mxid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// The launcher (`AutoVacLauncherMain`): wakes `autovacuum_naptime`
/// divided by the number of databases apart and starts a worker in the
/// database that needs one most (`do_start_worker`).
pub fn launcher(shared: Arc<Shared>) {
    let g = &shared.guc();
    // with autovacuum off stock starts a launcher only for wraparound,
    // which exits after starting one worker; ours stays, unlisted
    let mut wait = storage::wait_event::WaitSlot::default();
    if active(g) {
        let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
        shared
            .stats
            .set_backend(pid, |b| b.aux = "autovacuum launcher");
        wait = shared.stats.wait_slot(pid);
    }
    // when each database last got a worker (`adl_next_worker` - naptime)
    let mut started: HashMap<Oid, Instant> = HashMap::new();
    let mut ndb = 1;
    'round: loop {
        // a reload changes both
        let seen = shared.reloads.load(Ordering::SeqCst);
        let g = &shared.guc();
        let naptime = Duration::from_secs(g.int("autovacuum_naptime").max(1) as u64);
        let max_workers = (g.int("autovacuum_max_workers"))
            .min(g.int("autovacuum_worker_slots"))
            .max(1) as usize;
        // launcher_determine_sleep: the databases spread over a naptime
        let until = Instant::now() + (naptime / ndb.max(1) as u32).max(MIN_SLEEP);
        while Instant::now() < until {
            if shared.shutting_down.load(Ordering::SeqCst) {
                return;
            }
            // (stock's launcher wakes on SIGHUP and works out its sleep again)
            if shared.reloads.load(Ordering::SeqCst) != seen {
                continue 'round;
            }
            let _w = wait.start(storage::wait_event::AUTOVACUUM_MAIN);
            thread::sleep(MIN_SLEEP.min(until.saturating_duration_since(Instant::now())));
        }
        // stock starts the launcher only after recovery (PM_RUN)
        if shared.autovac.lock().unwrap().len() >= max_workers || shared.cluster().in_recovery() {
            continue;
        }
        let pick;
        (pick, ndb) = pick_database(&shared, &started, naptime);
        if let Some((db, name, template)) = pick {
            started.insert(db, Instant::now());
            start_worker(&shared, db, name, template);
        }
    }
}

/// `do_start_worker`'s choice: the database closest to xid wraparound
/// past `autovacuum_freeze_max_age`, else the one closest to multixact
/// wraparound, else (autovacuum on) among the databases with statistics
/// the one whose worker started longest ago, if not within a naptime.
/// Also the number of databases with statistics. The pick is (oid, name,
/// template or not connectable).
fn pick_database(
    shared: &Shared,
    started: &HashMap<Oid, Instant>,
    naptime: Duration,
) -> (Option<(Oid, String, bool)>, usize) {
    let Ok(cat) = shared.catalogs().shared() else {
        return (None, 1);
    };
    let (g, c) = (&shared.guc(), &shared.cluster());
    let xid_force = force_limit(
        c.next_full_xid() as u32,
        g.int("autovacuum_freeze_max_age") as u32,
        FIRST_NORMAL_XID,
    );
    let mxid_max_age =
        c.multixact_member_freeze_threshold(g.int("autovacuum_multixact_freeze_max_age") as u32);
    let multi_force = force_limit(c.next_multixact(), mxid_max_age, 1);
    let with_stats: Vec<Oid> = shared.stats.store().dbs.keys().copied().collect();
    let on = active(g);
    let (mut best, mut for_xid, mut for_multi, mut ndb) = (None, false, false, 0);
    for d in &cat.rows.database {
        if xid_precedes(d.datfrozenxid, xid_force) {
            if best
                .is_none_or(|b: &catalog::PgDatabase| xid_precedes(d.datfrozenxid, b.datfrozenxid))
            {
                best = Some(d);
            }
            for_xid = true;
            continue;
        } else if for_xid {
            continue;
        } else if mxid_precedes(d.datminmxid, multi_force) {
            if best.is_none_or(|b: &catalog::PgDatabase| mxid_precedes(d.datminmxid, b.datminmxid))
            {
                best = Some(d);
            }
            for_multi = true;
            continue;
        } else if for_multi || !on || !with_stats.contains(&d.oid) {
            continue;
        }
        ndb += 1;
        let last = started.get(&d.oid);
        if last.is_some_and(|t| t.elapsed() < naptime) {
            continue;
        }
        if best.is_none_or(|b| last < started.get(&b.oid)) {
            best = Some(d);
        }
    }
    let pick = best.map(|d| (d.oid, d.datname.clone(), d.datistemplate || !d.datallowconn));
    (pick, ndb)
}

/// Takes a slot and starts a worker thread on database `db`.
fn start_worker(shared: &Arc<Shared>, db: Oid, name: String, template: bool) {
    let pid = shared.next_pid.fetch_add(1, Ordering::SeqCst);
    {
        let mut w = shared.autovac.lock().unwrap();
        let slot = (0..).find(|s| w.iter().all(|w| w.slot != *s)).unwrap();
        w.push(Worker {
            pid,
            slot,
            db,
            table: 0,
            shared_rel: false,
            balance: true,
        });
    }
    let shared = shared.clone();
    /// Frees the worker's slot however its thread ends.
    struct Slot(Arc<Shared>, i32);
    impl Drop for Slot {
        fn drop(&mut self) {
            let mut w = self.0.autovac.lock().unwrap_or_else(|e| e.into_inner());
            w.retain(|w| w.pid != self.1);
        }
    }
    crate::spawn_session(move || {
        let _slot = Slot(shared.clone(), pid);
        worker(&shared, pid, db, &name, template);
    });
}

/// What one table needs (`relation_needs_vacanalyze`'s answer) and the
/// score that orders the list.
#[derive(Default)]
struct Need {
    vacuum: bool,
    analyze: bool,
    wraparound: bool,
    score: f64,
    /// The components (`AutoVacuumScores`).
    xid: f64,
    mxid: f64,
    vac: f64,
    vac_ins: f64,
    anl: f64,
}

/// A reloption's value (`extract_autovac_opts`).
fn relopt<T: FromStr>(opts: Option<&[String]>, name: &str) -> Option<T> {
    opts?.iter().find_map(|o| {
        let (n, v) = o.split_once('=')?;
        if n == name { v.parse().ok() } else { None }
    })
}

/// The cluster-wide inputs of [`needs_vacanalyze`].
struct Horizon {
    recent_xid: u32,
    recent_multi: u32,
    /// `MultiXactMemberFreezeThreshold()`.
    mxid_max_age: u32,
    on: bool,
}

impl Horizon {
    fn now(shared: &Shared) -> Horizon {
        let c = &shared.cluster();
        let g = &shared.guc();
        Horizon {
            recent_xid: c.next_full_xid() as u32,
            recent_multi: c.next_multixact(),
            mxid_max_age: c.multixact_member_freeze_threshold(
                g.int("autovacuum_multixact_freeze_max_age") as u32,
            ),
            on: active(g),
        }
    }
}

/// `relation_needs_vacanalyze`: thresholds from `opts` (the table's
/// reloptions, a TOAST table's or else its table's) or the GUCs, against
/// its statistics entry `tab`.
// matches src/backend/postmaster/autovacuum.c relation_needs_vacanalyze
fn needs_vacanalyze(
    g: &Guc,
    h: &Horizon,
    r: &PgClass,
    opts: Option<&[String]>,
    tab: Option<&query::pgstat::TabEntry>,
) -> Need {
    let real = |name: &str| {
        relopt::<f64>(opts, name)
            .filter(|v| *v >= 0.0)
            .unwrap_or_else(|| g.real(name))
    };
    let int = |name: &str, min: i32| {
        relopt::<i32>(opts, name)
            .filter(|v| *v >= min)
            .unwrap_or_else(|| g.int(name))
    };
    let vac_scale = real("autovacuum_vacuum_scale_factor");
    let vac_base = int("autovacuum_vacuum_threshold", 0);
    let vac_max = int("autovacuum_vacuum_max_threshold", -1);
    let ins_scale = real("autovacuum_vacuum_insert_scale_factor");
    let ins_base = int("autovacuum_vacuum_insert_threshold", -1);
    let anl_scale = real("autovacuum_analyze_scale_factor");
    let anl_base = int("autovacuum_analyze_threshold", 0);
    let guc_max_age = g.int("autovacuum_freeze_max_age");
    let freeze_max_age = (relopt::<i32>(opts, "autovacuum_freeze_max_age"))
        .filter(|v| *v >= 0)
        .map_or(guc_max_age, |v| v.min(guc_max_age)) as u32;
    let mxid_max_age = (relopt::<i32>(opts, "autovacuum_multixact_freeze_max_age"))
        .filter(|v| *v >= 0)
        .map_or(h.mxid_max_age, |v| (v as u32).min(h.mxid_max_age));
    let enabled = (relopt::<String>(opts, "autovacuum_enabled"))
        .and_then(|v| query::utility::guc_bool(&v))
        .unwrap_or(true)
        && h.on;
    let mut n = Need::default();
    // at risk of wraparound: forced
    let xid_force = force_limit(h.recent_xid, freeze_max_age, FIRST_NORMAL_XID);
    n.wraparound = r.relfrozenxid >= FIRST_NORMAL_XID && xid_precedes(r.relfrozenxid, xid_force);
    if !n.wraparound {
        let multi_force = force_limit(h.recent_multi, mxid_max_age, 1);
        n.wraparound = r.relminmxid != 0 && mxid_precedes(r.relminmxid, multi_force);
    }
    n.vacuum = n.wraparound;
    // the score: each age or count over its threshold, weighted
    let xid_age = match r.relfrozenxid >= FIRST_NORMAL_XID {
        true => h.recent_xid.wrapping_sub(r.relfrozenxid),
        false => 0,
    };
    let mxid_age = match r.relminmxid != 0 {
        true => h.recent_multi.wrapping_sub(r.relminmxid),
        false => 0,
    };
    let mut xid_score = f64::from(xid_age) / f64::from(freeze_max_age.max(1));
    let mut mxid_score = f64::from(mxid_age) / f64::from(mxid_max_age.max(1));
    let weight = |name: &str| g.real(name);
    let xid_failsafe = (g.int("vacuum_failsafe_age") as f64).max(guc_max_age as f64 * 1.05)
        / weight("autovacuum_freeze_score_weight").max(1.0);
    let mxid_failsafe = (g.int("vacuum_multixact_failsafe_age") as f64)
        .max(g.int("autovacuum_multixact_freeze_max_age") as f64 * 1.05)
        / weight("autovacuum_multixact_freeze_score_weight").max(1.0);
    if f64::from(xid_age) >= xid_failsafe && xid_score > 1.0 {
        xid_score = xid_score.powf((f64::from(xid_age) / 1e8).max(1.0));
    }
    if f64::from(mxid_age) >= mxid_failsafe && mxid_score > 1.0 {
        mxid_score = mxid_score.powf((f64::from(mxid_age) / 1e8).max(1.0));
    }
    n.xid = xid_score * weight("autovacuum_freeze_score_weight");
    n.mxid = mxid_score * weight("autovacuum_multixact_freeze_score_weight");
    n.score = n.xid.max(n.mxid);
    let Some(tab) = tab else { return n };
    let reltuples = f64::from(r.reltuples.max(0.0));
    let unfrozen = match r.relpages > 0 && r.relallfrozen > 0 {
        true => 1.0 - f64::from(r.relallfrozen.min(r.relpages)) / f64::from(r.relpages),
        false => 1.0,
    };
    let mut vacthresh = f64::from(vac_base) + vac_scale * reltuples;
    if vac_max >= 0 && vacthresh > f64::from(vac_max) {
        vacthresh = f64::from(vac_max);
    }
    let insthresh = f64::from(ins_base) + ins_scale * reltuples * unfrozen;
    let anlthresh = f64::from(anl_base) + anl_scale * reltuples;
    let (dead, ins, modified) = (
        tab.dead_tuples as f64,
        tab.ins_since_vacuum as f64,
        tab.mod_since_analyze as f64,
    );
    n.vac = dead / vacthresh.max(1.0) * weight("autovacuum_vacuum_score_weight");
    n.score = n.score.max(n.vac);
    n.vacuum |= enabled && dead > vacthresh;
    if ins_base >= 0 {
        n.vac_ins = ins / insthresh.max(1.0) * weight("autovacuum_vacuum_insert_score_weight");
        n.score = n.score.max(n.vac_ins);
        n.vacuum |= enabled && ins > insthresh;
    }
    if r.oid != STATISTIC_RELATION_ID && r.relkind != b't' {
        n.anl = modified / anlthresh.max(1.0) * weight("autovacuum_analyze_score_weight");
        n.score = n.score.max(n.anl);
        n.analyze = enabled && modified > anlthresh;
    }
    n
}

/// The statistics entry of `r` in database `db`.
fn tab_entry(shared: &Shared, db: Oid, r: &PgClass) -> Option<query::pgstat::TabEntry> {
    let key = (if r.relisshared { 0 } else { db }, r.oid);
    shared.stats.store().tabs.get(&key).copied()
}

/// The reloptions that decide for `r`: its own, or a TOAST table without
/// any takes its table's.
fn opts_of<'a>(cat: &'a CatalogSnapshot, r: &'a PgClass) -> Option<&'a [String]> {
    if r.reloptions.is_none() && r.relkind == b't' {
        let parent = cat.rows.class.iter().find(|p| p.reltoastrelid == r.oid)?;
        return parent.reloptions.as_deref();
    }
    r.reloptions.as_deref()
}

/// `pg_stat_get_autovacuum_scores`: every table, matview and TOAST table of
/// `db` (not temporary) with its scores.
// matches src/backend/postmaster/autovacuum.c pg_stat_get_autovacuum_scores
pub fn all_scores(shared: &Shared, db: Oid, cat: &CatalogSnapshot) -> Vec<query::AvScores> {
    let h = Horizon::now(shared);
    let g = shared.guc();
    cat.rows
        .class
        .iter()
        .filter(|r| b"rmt".contains(&r.relkind) && r.relpersistence != b't')
        .map(|r| {
            let n = needs_vacanalyze(
                &g,
                &h,
                r,
                opts_of(cat, r),
                tab_entry(shared, db, r).as_ref(),
            );
            query::AvScores {
                relid: r.oid,
                score: n.score,
                xid: n.xid,
                mxid: n.mxid,
                vac: n.vac,
                vac_ins: n.vac_ins,
                anl: n.anl,
                do_vacuum: n.vacuum,
                do_analyze: n.analyze,
                wraparound: n.wraparound,
            }
        })
        .collect()
}

/// `do_autovacuum`'s list: the tables and matviews, then the TOAST tables
/// (vacuum only), that need work, by score.
fn tables_to_process(shared: &Shared, db: Oid, cat: &CatalogSnapshot) -> Vec<Oid> {
    let h = Horizon::now(shared);
    let mut out: Vec<(Oid, f64)> = Vec::new();
    for kinds in [&b"rm"[..], b"t"] {
        for r in &cat.rows.class {
            // other sessions' temp tables can't be touched
            if !kinds.contains(&r.relkind) || r.relpersistence == b't' {
                continue;
            }
            let tab = tab_entry(shared, db, r);
            let n = needs_vacanalyze(&shared.guc(), &h, r, opts_of(cat, r), tab.as_ref());
            if n.vacuum || (n.analyze && r.relkind != b't') {
                out.push((r.oid, n.score));
            }
        }
    }
    let g = &shared.guc();
    let weighted = [
        "autovacuum_freeze_score_weight",
        "autovacuum_multixact_freeze_score_weight",
        "autovacuum_vacuum_score_weight",
        "autovacuum_vacuum_insert_score_weight",
        "autovacuum_analyze_score_weight",
    ]
    .iter()
    .any(|w| g.real(w) != 0.0);
    if weighted {
        // TableToProcessComparator: highest score first
        out.sort_by(|a, b| b.1.total_cmp(&a.1));
    }
    out.into_iter().map(|(o, _)| o).collect()
}

/// A worker (`AutoVacWorkerMain` + `do_autovacuum`): a session in `db`
/// that processes [`tables_to_process`], each in its own statement, then
/// updates `datfrozenxid`.
fn worker(shared: &Arc<Shared>, pid: i32, db: Oid, dbname: &str, template: bool) {
    let flags = Arc::new(Flags::default());
    shared.sessions.lock().unwrap().insert(
        pid,
        Handle {
            key: Vec::new(),
            flags: flags.clone(),
            wake: Box::new(|| {}),
            kill: Box::new(|| {}),
            db,
            user: String::new(),
            superuser: true,
            autovacuum: true,
        },
    );
    let _registered = Registered(shared, pid);
    // registered first: a shutdown sets the flag before it ends everyone
    if shared.shutting_down.load(Ordering::SeqCst) || shared.crashed.load(Ordering::SeqCst) {
        return;
    }
    let report = |mut e: PgError| {
        if e.severity == Severity::Panic {
            crate::crash(shared, "autovacuum worker", pid);
        }
        e.severity = Severity::Log;
        shared.logger.log_as("autovacuum worker", &e);
    };
    let catalog = match shared.catalogs().get(db, dbname) {
        Ok(c) => c,
        Err(e) => return report(e),
    };
    let Some(role) = catalog.authid(BOOTSTRAP_SUPERUSERID) else {
        return;
    };
    let user = role.rolname.clone();
    let g = &shared.guc();
    let slot = (shared.autovac.lock().unwrap().iter())
        .find(|w| w.pid == pid)
        .map_or(0, |w| w.slot);
    let now = query::pgstat::now();
    shared.stats.set_backend(pid, |b| {
        b.aux = "autovacuum worker";
        b.db = db;
        b.user = BOOTSTRAP_SUPERUSERID;
        b.backend_start = now;
        b.proc_number = (g.int("max_connections") as u32) + slot;
        b.state = "active";
    });
    // AutoVacWorkerMain's overrides; template databases freeze everything
    let zero = |name: &str| (name.to_string(), "0".to_string());
    let mut options = vec![
        zero("statement_timeout"),
        zero("transaction_timeout"),
        zero("lock_timeout"),
        zero("idle_in_transaction_session_timeout"),
        ("search_path".into(), "".into()),
        (
            "default_transaction_isolation".into(),
            "read committed".into(),
        ),
    ];
    if g.int("autovacuum_work_mem") != -1 {
        let v = g.int("autovacuum_work_mem").to_string();
        options.push(("maintenance_work_mem".into(), v));
    }
    let freeze = [
        "vacuum_freeze_min_age",
        "vacuum_freeze_table_age",
        "vacuum_multixact_freeze_min_age",
        "vacuum_multixact_freeze_table_age",
    ];
    let defaults = freeze.map(|f| if template { 0 } else { g.int(f) });
    let mut guc = (**g).clone();
    let encoding = (catalog.database(db)).map_or(6, |d| d.encoding);
    if let Err(e) = guc.start_backend(&user, true, &options, encoding_name(encoding)) {
        return report(e);
    }
    let proc = (g.int("max_connections") as u32) + slot;
    let mut sess = Session::new(
        shared,
        (pid, proc),
        (catalog.clone(), dbname),
        (&user, true),
        guc,
        flags.clone(),
    );
    sess.query.autovacuum = true;
    shared
        .stats
        .set_backend(pid, |b| b.wait = sess.wait.clone());
    sess.log.with(|c| {
        c.backend = "autovacuum worker";
        c.pid = pid;
    });
    let tables = tables_to_process(shared, db, &catalog);
    let (mut did_vacuum, mut concurrent) = (false, false);
    let mut out = Vec::new();
    let mut io = NoClient;
    for relid in tables {
        if flags.terminate.load(Ordering::SeqCst) {
            break;
        }
        let Ok(cat) = shared.catalogs().get(db, dbname) else {
            break;
        };
        let Some(r) = cat.rel(relid) else { continue };
        // claim it unless another worker is on it
        {
            let mut ws = shared.autovac.lock().unwrap();
            if (ws.iter()).any(|w| w.pid != pid && (w.shared_rel || w.db == db) && w.table == relid)
            {
                concurrent = true;
                continue;
            }
            if let Some(me) = ws.iter_mut().find(|w| w.pid == pid) {
                me.table = relid;
                me.shared_rel = r.relisshared;
            }
        }
        if let Some(job) = recheck(shared, db, &cat, r, &defaults) {
            did_vacuum = true;
            run_table(
                shared, &mut sess, pid, dbname, &cat, r, &job, &mut out, &mut io,
            );
        }
        if let Some(me) = shared
            .autovac
            .lock()
            .unwrap()
            .iter_mut()
            .find(|w| w.pid == pid)
        {
            me.table = 0;
            me.shared_rel = false;
            me.balance = true;
        }
    }
    // vac_update_datfrozenxid
    if (did_vacuum || !concurrent)
        && !flags.terminate.load(Ordering::SeqCst)
        && let Err(e) = run(&mut sess, &mut out, &mut io, "VACUUM (ONLY_DATABASE_STATS)")
    {
        report(e);
    }
    sess.end_session();
    sess.query.stats.borrow_mut().report(&shared.stats, true);
}

/// `table_recheck_autovac`: what `r` needs by the newest statistics, with
/// its freeze ages and cost settings (`autovac_table`).
struct Job {
    need: Need,
    /// vacuum_freeze_min_age .. vacuum_multixact_freeze_table_age.
    freeze: [i32; 4],
    /// autovacuum_vacuum_cost_delay / _limit reloptions (-1 / 0: unset).
    cost_delay: f64,
    cost_limit: i32,
    /// log_autovacuum_min_duration, log_autoanalyze_min_duration.
    log_ms: (i32, i32),
}

fn recheck(
    shared: &Shared,
    db: Oid,
    cat: &CatalogSnapshot,
    r: &PgClass,
    defaults: &[i32; 4],
) -> Option<Job> {
    let opts = opts_of(cat, r);
    let tab = tab_entry(shared, db, r);
    let need = needs_vacanalyze(&shared.guc(), &Horizon::now(shared), r, opts, tab.as_ref());
    if !need.vacuum && !(need.analyze && r.relkind != b't') {
        return None;
    }
    let names = [
        "autovacuum_freeze_min_age",
        "autovacuum_freeze_table_age",
        "autovacuum_multixact_freeze_min_age",
        "autovacuum_multixact_freeze_table_age",
    ];
    let mut freeze = *defaults;
    for (f, n) in freeze.iter_mut().zip(names) {
        if let Some(v) = relopt::<i32>(opts, n).filter(|v| *v >= 0) {
            *f = v;
        }
    }
    Some(Job {
        need,
        freeze,
        cost_delay: relopt(opts, "autovacuum_vacuum_cost_delay").unwrap_or(-1.0),
        cost_limit: relopt(opts, "autovacuum_vacuum_cost_limit").unwrap_or(0),
        // -1 in the reloption: the GUC's
        log_ms: (
            relopt(opts, "log_autovacuum_min_duration")
                .filter(|v| *v >= 0)
                .unwrap_or(shared.guc().int("log_autovacuum_min_duration")),
            relopt(opts, "log_autoanalyze_min_duration")
                .filter(|v| *v >= 0)
                .unwrap_or(shared.guc().int("log_autoanalyze_min_duration")),
        ),
    })
}

/// `autovacuum_do_vac_analyze` for one claimed table: the cost settings
/// (`VacuumUpdateCosts`), `pg_stat_activity`'s line, then the statement;
/// an error is logged and the worker goes on with the next table.
#[allow(clippy::too_many_arguments)]
fn run_table(
    shared: &Shared,
    sess: &mut Session,
    pid: i32,
    dbname: &str,
    cat: &CatalogSnapshot,
    r: &PgClass,
    job: &Job,
    out: &mut Vec<u8>,
    io: &mut NoClient,
) {
    let g = &shared.guc();
    let balance = job.cost_delay < 0.0 && job.cost_limit <= 0;
    let nbalance = {
        let mut ws = shared.autovac.lock().unwrap();
        if let Some(me) = ws.iter_mut().find(|w| w.pid == pid) {
            me.balance = balance;
        }
        ws.iter().filter(|w| w.balance).count().max(1) as i32
    };
    // VacuumUpdateCosts / AutoVacuumUpdateCostLimit
    let delay = if job.cost_delay >= 0.0 {
        job.cost_delay
    } else if g.real("autovacuum_vacuum_cost_delay") >= 0.0 {
        g.real("autovacuum_vacuum_cost_delay")
    } else {
        g.real("vacuum_cost_delay")
    };
    let limit = if job.cost_limit > 0 {
        job.cost_limit
    } else {
        let l = match g.int("autovacuum_vacuum_cost_limit") {
            l if l > 0 => l,
            _ => g.int("vacuum_cost_limit"),
        };
        if balance { (l / nbalance).max(1) } else { l }
    };
    let names = [
        "vacuum_freeze_min_age",
        "vacuum_freeze_table_age",
        "vacuum_multixact_freeze_min_age",
        "vacuum_multixact_freeze_table_age",
    ];
    let mut set = names
        .iter()
        .zip(job.freeze.map(|f| f.to_string()))
        .collect::<Vec<_>>();
    let (d, l) = (delay.to_string(), limit.to_string());
    set.push((&"vacuum_cost_delay", d));
    set.push((&"vacuum_cost_limit", l));
    for (n, v) in set {
        let _ = (sess.guc).set(n, Some(&v), Context::Suset, Source::Session, Action::Set);
    }
    let nsp = cat.namespace(r.relnamespace).map_or("", |n| &n.nspname);
    let name = format!(
        "{}.{}",
        guc::quote_identifier(nsp, false),
        guc::quote_identifier(&r.relname, false)
    );
    let need = &job.need;
    let analyze = need.analyze && r.relkind != b't';
    // autovac_report_activity
    let activity = format!(
        "autovacuum: {}{} {nsp}.{}{}",
        if need.vacuum { "VACUUM" } else { "ANALYZE" },
        if need.vacuum && analyze {
            " ANALYZE"
        } else {
            ""
        },
        r.relname,
        if need.wraparound {
            " (to prevent wraparound)"
        } else {
            ""
        },
    );
    let now = query::pgstat::now();
    shared.stats.set_backend(pid, |b| {
        b.query = activity;
        b.query_start = now;
        b.xact_start = now;
        b.state_change = now;
    });
    // VACOPT_SKIP_LOCKED unless for wraparound; no PROCESS_TOAST (the
    // TOAST table has its own turn)
    let skip_locked = if need.wraparound { "" } else { ", SKIP_LOCKED" };
    let sql = if need.vacuum {
        format!(
            "VACUUM (SKIP_DATABASE_STATS, PROCESS_TOAST FALSE{}{skip_locked}) {name}",
            if analyze { ", ANALYZE" } else { "" }
        )
    } else {
        format!("ANALYZE (SKIP_LOCKED) {name}")
    };
    sess.query.wraparound.set(need.vacuum && need.wraparound);
    sess.query.autovacuum_log_ms.set(job.log_ms);
    if let Err(mut e) = run(sess, out, io, &sql) {
        if sess.flags.terminate.load(Ordering::SeqCst) {
            return;
        }
        // ProcessInterrupts: a lock waiter cancelled us
        if e.code == errors::sqlstate::QUERY_CANCELED {
            e.message = Msg::new("canceling autovacuum task");
            e.context = None;
        }
        if e.context.is_none() {
            let id = match need.vacuum {
                true => "automatic vacuum of table \"%s.%s.%s\"",
                false => "automatic analyze of table \"%s.%s.%s\"",
            };
            e.context = Some(Msg {
                id,
                args: args![dbname.to_string(), nsp.to_string(), r.relname.clone()],
            });
        }
        e.severity = Severity::Error;
        sess.log.log(&e);
    }
}

/// Runs one statement as a simple query (its output goes nowhere, its
/// notices to the server log). An error aborts the transaction and is
/// returned.
fn run(sess: &mut Session, out: &mut Vec<u8>, io: &mut NoClient, sql: &str) -> Result<(), PgError> {
    sess.flags.cancel.store(false, Ordering::SeqCst);
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sess.simple_query(out, io, sql.as_bytes())
    }))
    .unwrap_or_else(|p| Err(panic_error(&*p)));
    if let Err(e) = &r {
        sess.error(out, e.clone());
    }
    out.clear();
    r
}

/// The client a worker doesn't have.
struct NoClient;

impl crate::tcop::ClientIo for NoClient {
    fn flush_out(&mut self, out: &mut Vec<u8>) -> std::io::Result<()> {
        out.clear();
        Ok(())
    }
    fn read_msg(&mut self) -> Result<wire::FrontendMessage, wire::Error> {
        Err(wire::Error::Eof)
    }
}
