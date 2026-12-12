//! Crash and soak harness (P2-20); run it through `scripts/crashtest.sh`.
//!
//! Crash mode, per iteration: initdb, start ferrogres (fsync on), run a
//! concurrent workload (ledger transfers, an append log whose acknowledged
//! ids the driver records, HOT churn, btree+GIN inserts/updates, DDL and
//! maintenance on the side), SIGKILL the server at a random moment, restart
//! it (crash recovery) and check the invariants; then stop it, start stock
//! Postgres on the same folder, run the same checks plus pg_amcheck, and
//! require the same answers.
//!
//! Every third seed runs with `synchronous_commit = off`: then the
//! acknowledged commits of the last [`ASYNC_WINDOW`] before the kill may be
//! lost, but only as each worker's latest ones (WAL is a sequence), and no
//! row may be visible whose transaction is not committed in `pg_xact` (a
//! hint bit written ahead of its commit record would do that).
//!
//! Soak mode: one long run without kills, checking the invariants every
//! minute (workers paused) and logging the server's RSS and open fds.

use difftest::client::{Client, Config};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use wire::BackendMessage as B;

const ACCOUNTS: u64 = 100;
const TOTAL: u64 = ACCOUNTS * 1000;
const HOT_ROWS: u64 = 200;
/// What a crash may lose of `synchronous_commit = off` commits: stock's
/// bound is 3 x `wal_writer_delay` (200 ms); the rest is slack for a busy
/// machine.
const ASYNC_WINDOW: Duration = Duration::from_millis(2000);

/// splitmix64: small, seedable, good enough for picking things.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

struct Opts {
    ferro: PathBuf,
    pg: PathBuf,
    dir: PathBuf,
    port: u16,
    iterations: u64,
    seed: u64,
    /// Soak minutes; `None` is crash mode.
    soak: Option<u64>,
    /// Reconnect-churn iterations (P1-375); `None` is crash mode.
    churn: Option<u64>,
    /// Longest workload before the kill.
    max_run_ms: u64,
    /// ferrogres' `shared_buffers` (e.g. `16MB`), if not the default.
    shared_buffers: Option<String>,
}

type Rows = Vec<Vec<Option<String>>>;

enum Res {
    Ok(Rows),
    /// `SQLSTATE: message`
    Err(String),
    Lost(String),
}

fn exec(c: &mut Client, sql: &str) -> Res {
    let o = c.run(sql, None, false, false);
    let mut rows = Vec::new();
    for m in &o.msgs {
        match m {
            B::ErrorResponse(f) => {
                let get = |code| {
                    f.iter()
                        .find(|(c, _)| *c == code)
                        .map_or_else(String::new, |(_, v)| {
                            String::from_utf8_lossy(v).into_owned()
                        })
                };
                return Res::Err(format!("{}: {}", get(b'C'), get(b'M')));
            }
            B::DataRow(r) => rows.push(
                r.iter()
                    .map(|v| {
                        v.as_deref()
                            .map(|v| String::from_utf8_lossy(v).into_owned())
                    })
                    .collect(),
            ),
            _ => {}
        }
    }
    match o.lost {
        Some(e) => Res::Lost(e),
        None if matches!(o.msgs.last(), Some(B::ReadyForQuery(_))) => Res::Ok(rows),
        None => Res::Lost("no ReadyForQuery".into()),
    }
}

/// Runs `sql`, which must succeed.
fn q(c: &mut Client, sql: &str) -> Result<Rows, String> {
    match exec(c, sql) {
        Res::Ok(r) => Ok(r),
        Res::Err(e) | Res::Lost(e) => Err(format!("{sql}: {e}")),
    }
}

/// The first row of `sql` as strings (NULL as "NULL").
fn q1(c: &mut Client, sql: &str) -> Result<Vec<String>, String> {
    let r = q(c, sql)?;
    let row = r
        .into_iter()
        .next()
        .ok_or_else(|| format!("{sql}: no rows"))?;
    Ok(row
        .into_iter()
        .map(|v| v.unwrap_or_else(|| "NULL".into()))
        .collect())
}

/// Ids of a table with client-assigned keys: acknowledged ones, and
/// batches whose commit was sent but never acknowledged.
#[derive(Default)]
struct Keyed {
    acked: HashSet<i64>,
    amb: Vec<Vec<i64>>,
    /// Each acknowledgement: worker, when, ids (in order per worker).
    acks: Vec<(usize, Instant, Vec<i64>)>,
}

#[derive(Default)]
struct Tally {
    log: Keyed,
    docs: Keyed,
    hot_acked: u64,
    hot_amb: u64,
    /// When each hot update was acknowledged.
    hot_times: Vec<Instant>,
    errors: Vec<String>,
    /// `synchronous_commit = off`: commits acknowledged from then on may
    /// be lost (the kill time minus [`ASYNC_WINDOW`]).
    lossy_since: Option<Instant>,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    killed: AtomicBool,
    /// Workers hold it for reading per transaction; the soak checker takes
    /// it for writing to see a quiet database.
    pause: RwLock<()>,
    tally: Mutex<Tally>,
    next_id: AtomicI64,
    ops: AtomicU64,
}

#[derive(Clone, Copy)]
enum Kind {
    Ledger,
    Log,
    Hot,
    Docs,
    Ddl,
}

const WORKERS: [Kind; 11] = [
    Kind::Ledger,
    Kind::Ledger,
    Kind::Ledger,
    Kind::Log,
    Kind::Log,
    Kind::Log,
    Kind::Hot,
    Kind::Hot,
    Kind::Docs,
    Kind::Docs,
    Kind::Ddl,
];

fn ddl_sql(rng: &mut Rng) -> Vec<String> {
    let tables = ["accounts", "log", "hot", "docs", "side"];
    let t = tables[rng.below(5) as usize];
    let conc = if rng.below(2) == 0 {
        "CONCURRENTLY "
    } else {
        ""
    };
    match rng.below(13) {
        12 => vec![
            // P2-66: frozen rows, all-visible/all-frozen map bits
            "BEGIN; TRUNCATE side; COPY side FROM PROGRAM 'awk ''BEGIN{for(i=1;i<=1500;i++) \
             print (i%500+1) \"\\t\" i \"-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"}''' \
             WITH (FREEZE); COMMIT"
                .into(),
        ],
        0 => vec!["CHECKPOINT".into()],
        10 => vec![format!("REINDEX INDEX {conc}docs_k")],
        11 => vec![format!("REINDEX TABLE {conc}{t}")],
        1 => vec![format!("VACUUM {t}")],
        2 => vec![format!("ANALYZE {t}")],
        3 => vec![format!(
            "CREATE INDEX {conc}IF NOT EXISTS side_v ON side (v)"
        )],
        4 => vec![format!("DROP INDEX {conc}IF EXISTS side_v")],
        5 => vec![
            "BEGIN; TRUNCATE side; INSERT INTO side SELECT g, md5(g::text) \
             FROM generate_series(1, 500) g; COMMIT"
                .into(),
        ],
        6 => vec!["INSERT INTO side SELECT g, md5(g::text) FROM generate_series(1, 500) g".into()],
        7 => vec![
            format!("DROP INDEX {conc}IF EXISTS docs_k"),
            format!("CREATE INDEX {conc}docs_k ON docs (k)"),
        ],
        8 => vec!["VACUUM FULL side".into()],
        // P9-19: decoding the workers' changes while the table is copied
        9 if t != "side" => vec![format!("REPACK (CONCURRENTLY) {t}")],
        _ => vec![format!("VACUUM (ANALYZE) {t}")],
    }
}

fn worker(kind: Kind, me: usize, cfg: Config, seed: u64, sh: Arc<Shared>) {
    let mut c = match Client::connect(&cfg) {
        Ok(c) => c,
        Err(e) => {
            if !sh.killed.load(Relaxed) {
                sh.tally
                    .lock()
                    .unwrap()
                    .errors
                    .push(format!("connect: {e}"));
            }
            return;
        }
    };
    let mut rng = Rng(seed);
    while !sh.stop.load(Relaxed) {
        if let Kind::Ddl = kind {
            std::thread::sleep(Duration::from_millis(50 + rng.below(400)));
        }
        let _g = sh.pause.read().unwrap();
        if sh.stop.load(Relaxed) {
            break;
        }
        // (statements, ids this transaction inserts into a keyed table)
        let (stmts, keyed): (Vec<String>, Option<(bool, Vec<i64>)>) = match kind {
            Kind::Ledger => {
                let (a, b) = (rng.below(ACCOUNTS) + 1, rng.below(ACCOUNTS) + 1);
                if a == b {
                    continue;
                }
                let x = rng.below(50) as i64 + 1;
                // Lower id first: no deadlocks between transfers.
                let (lo, hi, d) = if a < b { (a, b, -x) } else { (b, a, x) };
                (
                    vec![format!(
                        "BEGIN; UPDATE accounts SET balance = balance + {d} WHERE id = {lo}; \
                         UPDATE accounts SET balance = balance + {} WHERE id = {hi}; COMMIT",
                        -d
                    )],
                    None,
                )
            }
            Kind::Log => {
                let k = rng.below(5) as i64 + 1;
                let first = sh.next_id.fetch_add(k, Relaxed);
                let ids: Vec<i64> = (first..first + k).collect();
                let ins = |id: i64| format!("INSERT INTO log VALUES ({id}, {me}, md5('{id}'))");
                let sql = if k == 1 && first % 2 == 0 {
                    // a speculative insertion (new id: always goes ahead)
                    format!("{} ON CONFLICT (id) DO NOTHING", ins(first))
                } else if k == 1 {
                    ins(first)
                } else {
                    let body: Vec<String> = ids.iter().map(|&i| ins(i)).collect();
                    format!("BEGIN; {}; COMMIT", body.join("; "))
                };
                (vec![sql], Some((true, ids)))
            }
            Kind::Hot => (
                vec![format!(
                    "UPDATE hot SET counter = counter + 1 WHERE id = {}",
                    rng.below(HOT_ROWS) + 1
                )],
                None,
            ),
            Kind::Docs if rng.below(4) == 0 => {
                let id = rng.below(sh.next_id.load(Relaxed) as u64);
                (
                    vec![format!(
                        "UPDATE docs SET k = k + 1, tags = tags || 't99'::text WHERE id = {id}"
                    )],
                    None,
                )
            }
            Kind::Docs => {
                let id = sh.next_id.fetch_add(1, Relaxed);
                // One in ten is big enough to go out of line (TOAST).
                let body = if rng.below(10) == 0 {
                    format!(
                        "(SELECT string_agg(md5(g::text || 'x{id}'), '') \
                         FROM generate_series(1, 300) g)"
                    )
                } else {
                    format!("repeat(md5('{id}'), {})", 1 + id % 100)
                };
                (
                    vec![format!(
                        "INSERT INTO docs VALUES ({id}, {}, ARRAY['t{}', 't{}'], {body})",
                        id % 1000,
                        id % 7,
                        id % 13
                    )],
                    Some((false, vec![id])),
                )
            }
            Kind::Ddl => (ddl_sql(&mut rng), None),
        };
        for sql in stmts {
            let r = exec(&mut c, &sql);
            sh.ops.fetch_add(1, Relaxed);
            let mut t = sh.tally.lock().unwrap();
            let t = &mut *t;
            let k = keyed
                .as_ref()
                .map(|(log, ids)| (if *log { &mut t.log } else { &mut t.docs }, ids.clone()));
            match r {
                Res::Ok(_) => {
                    if let Some((k, ids)) = k {
                        k.acked.extend(&ids);
                        k.acks.push((me, Instant::now(), ids));
                    }
                    if let Kind::Hot = kind {
                        t.hot_acked += 1;
                        t.hot_times.push(Instant::now());
                    }
                }
                Res::Lost(e) => {
                    if let Some((k, ids)) = k {
                        k.amb.push(ids);
                    }
                    if let Kind::Hot = kind {
                        t.hot_amb += 1;
                    }
                    if !sh.killed.load(Relaxed) {
                        t.errors.push(format!("connection lost: {sql}: {e}"));
                    }
                    return;
                }
                Res::Err(e) => {
                    t.errors.push(format!("{sql}: {e}"));
                    let _ = exec(&mut c, "ROLLBACK");
                    break;
                }
            }
        }
    }
}

/// Checks `ids` (the table's keys, from a heap scan) against what the
/// workers were told: acknowledged ids present (with `lossy_since`, but
/// for each worker's acknowledgements from then on, as a tail), nothing
/// else present except whole unacknowledged batches, no duplicates.
fn verify_keyed(
    table: &str,
    ids: &[i64],
    k: &Keyed,
    lossy_since: Option<Instant>,
    bad: &mut Vec<String>,
) -> usize {
    let present: HashSet<i64> = ids.iter().copied().collect();
    if present.len() != ids.len() {
        let dups: Vec<_> = ids.windows(2).filter(|w| w[0] == w[1]).take(10).collect();
        bad.push(format!("{table}: duplicate ids {dups:?}"));
    }
    let mut lost: Vec<_> = k.acked.difference(&present).copied().collect();
    if let Some(since) = lossy_since {
        // per worker: once one acknowledged batch is gone, so are the
        // later ones; and only recent ones go
        let mut gone_from: std::collections::HashMap<usize, Instant> = Default::default();
        for (w, at, b) in &k.acks {
            let missing = b.iter().filter(|i| !present.contains(i)).count();
            if missing != 0 && missing != b.len() {
                bad.push(format!("{table}: acknowledged batch {b:?} half lost"));
            } else if missing != 0 {
                gone_from.entry(*w).or_insert(*at);
                if *at < since {
                    bad.push(format!(
                        "{table}: acknowledged batch {b:?} lost, acknowledged {} ms before the loss window",
                        (since - *at).as_millis()
                    ));
                }
            } else if gone_from.get(w).is_some_and(|g| g < at) {
                bad.push(format!(
                    "{table}: batch {b:?} of worker {w} survived an earlier lost one"
                ));
            }
        }
        return lost.len();
    }
    if !lost.is_empty() {
        lost.sort();
        bad.push(format!(
            "{table}: {} acknowledged ids missing, e.g. {:?}",
            lost.len(),
            &lost[..lost.len().min(10)]
        ));
    }
    let amb: HashSet<i64> = k.amb.iter().flatten().copied().collect();
    let mut extra: Vec<_> = present
        .iter()
        .filter(|i| !k.acked.contains(i) && !amb.contains(i))
        .copied()
        .collect();
    if !extra.is_empty() {
        extra.sort();
        bad.push(format!(
            "{table}: {} ids present that were never acknowledged or in flight, e.g. {:?}",
            extra.len(),
            &extra[..extra.len().min(10)]
        ));
    }
    for b in &k.amb {
        let n = b.iter().filter(|i| present.contains(i)).count();
        if n != 0 && n != b.len() {
            bad.push(format!(
                "{table}: in-flight batch {b:?} half applied ({n} present)"
            ));
        }
    }
    0
}

/// Indexes checked for heap-vs-index agreement: (name, table, qual, gin).
const INDEXES: [(&str, &str, &str, bool); 9] = [
    ("accounts_pkey", "accounts", "id >= 0", false),
    ("log_pkey", "log", "id >= 0", false),
    ("hot_pkey", "hot", "id >= 0", false),
    ("docs_pkey", "docs", "id >= 0", false),
    ("docs_k", "docs", "k >= 0", false),
    ("docs_tags", "docs", "tags @> '{t3}'", true),
    ("docs_bh", "docs", "body = repeat(md5('5'), 6)", false),
    ("docs_bs", "docs", "body >= repeat(md5('5'), 6)", false),
    ("side_v", "side", "v >= ''", false),
];

const SEQ_ONLY: &str = "SET enable_seqscan = on; SET enable_indexscan = off; \
    SET enable_indexonlyscan = off; SET enable_bitmapscan = off";

/// The invariants; on success a summary that must be the same on both
/// servers.
fn check(c: &mut Client, t: &Tally) -> Result<String, String> {
    let mut out = String::new();
    let mut bad = Vec::new();
    q(c, SEQ_ONLY)?;
    let r = q1(c, "SELECT count(*), sum(balance) FROM accounts")?;
    if r != [ACCOUNTS.to_string(), TOTAL.to_string()] {
        bad.push(format!(
            "accounts: count, total = {r:?}, want {ACCOUNTS}, {TOTAL}"
        ));
    }
    for (table, k) in [("log", &t.log), ("docs", &t.docs)] {
        let ids: Vec<i64> = q(c, &format!("SELECT id FROM {table} ORDER BY id"))?
            .into_iter()
            .map(|r| r[0].as_deref().unwrap_or("0").parse().unwrap_or(0))
            .collect();
        let lost = verify_keyed(table, &ids, k, t.lossy_since, &mut bad);
        if lost != 0 {
            writeln!(out, "lost {table}: {lost} acknowledged ids").unwrap();
        }
        let h = ids
            .iter()
            .fold(0u64, |h, &i| h.wrapping_mul(31).wrapping_add(i as u64));
        writeln!(out, "{table}: n={} hash={h}", ids.len()).unwrap();
    }
    let r = q1(c, "SELECT count(*), sum(counter) FROM hot")?;
    let sum: u64 = r[1].parse().unwrap_or(u64::MAX);
    let may_lose = t.lossy_since.map_or(0, |since| {
        t.hot_times.iter().filter(|&&at| at >= since).count() as u64
    });
    let least = t.hot_acked - may_lose;
    if r[0] != HOT_ROWS.to_string() || sum < least || sum > t.hot_acked + t.hot_amb {
        bad.push(format!(
            "hot: count, sum(counter) = {r:?}, want {HOT_ROWS}, {least}..={}",
            t.hot_acked + t.hot_amb
        ));
    }
    // every visible row's inserter committed per pg_xact (not only by
    // its hint bits)
    for table in ["accounts", "log", "hot", "docs"] {
        let r = q1(
            c,
            &format!(
                "SELECT count(*) FROM {table} \
                 WHERE pg_xact_status(xmin::text::xid8) IS DISTINCT FROM 'committed'"
            ),
        )?;
        if r[0] != "0" {
            bad.push(format!(
                "{table}: {} visible rows whose inserter did not commit",
                r[0]
            ));
        }
    }
    writeln!(out, "hot: {r:?}").unwrap();
    let r = q1(c, "SELECT count(*), sum(k), sum(length(body)) FROM docs")?;
    writeln!(out, "docs: {r:?}").unwrap();
    let r = q1(c, "SELECT count(*), sum(id) FROM side")?;
    if r[0].parse::<u64>().map_or(true, |n| n % 500 != 0) {
        bad.push(format!("side: count {} not a multiple of 500", r[0]));
    }
    writeln!(out, "side: {r:?}").unwrap();
    let valid: Vec<String> = q(
        c,
        "SELECT c.relname FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND i.indisvalid ORDER BY 1",
    )?
    .into_iter()
    .filter_map(|r| r[0].clone())
    .collect();
    writeln!(out, "indexes: {valid:?}").unwrap();
    for (name, table, qual, gin) in INDEXES {
        if !valid.iter().any(|v| v == name) {
            continue;
        }
        let sql = format!("SELECT count(*), coalesce(sum(id), 0) FROM {table} WHERE {qual}");
        let seq = q1(c, &sql)?;
        q(
            c,
            &format!(
                "SET enable_seqscan = off; SET enable_indexscan = on; \
                 SET enable_indexonlyscan = on; SET enable_bitmapscan = {gin}"
            ),
        )?;
        let plan: String = q(c, &format!("EXPLAIN (COSTS OFF) {sql}"))?
            .into_iter()
            .filter_map(|r| r[0].clone())
            .collect::<Vec<_>>()
            .join("\n");
        let via = q1(c, &sql)?;
        q(c, SEQ_ONLY)?;
        if !plan.contains(name) {
            bad.push(format!("{name}: plan does not use the index:\n{plan}"));
        } else if seq != via {
            bad.push(format!("{name}: heap says {seq:?}, index says {via:?}"));
        }
        writeln!(out, "{name}: {seq:?}").unwrap();
    }
    let r = q1(c, "SELECT count(*) FROM pg_class")?;
    writeln!(out, "pg_class: {r:?}").unwrap();
    if bad.is_empty() {
        Ok(out)
    } else {
        Err(format!("{}\n--- summary\n{out}", bad.join("\n")))
    }
}

fn config(run: &Path, port: u16) -> Config {
    Config {
        host: run.display().to_string(),
        port,
        user: "postgres".into(),
        dbname: "postgres".into(),
        params: vec![],
        timeout: Some(Duration::from_secs(120)),
    }
}

/// Connects, retrying until the server accepts connections (or `child`
/// exits).
fn connect(run: &Path, port: u16, mut child: Option<&mut Child>) -> Result<Client, String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        match Client::connect(&config(run, port)) {
            Ok(c) => return Ok(c),
            Err(e) if Instant::now() > deadline => return Err(format!("could not connect: {e}")),
            Err(_) => {}
        }
        if let Some(ch) = child.as_deref_mut()
            && let Ok(Some(st)) = ch.try_wait()
        {
            return Err(format!("server exited during startup: {st}"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Our server; SIGKILLed if dropped while running.
struct Ferro(Option<Child>);

impl Drop for Ferro {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// `synchronous_commit = off` for this seed.
fn async_commit(seed: u64) -> bool {
    seed % 3 == 1
}

fn start_ferro(o: &Opts, run: &Path, seed: u64) -> Result<(Ferro, Client), String> {
    // A killed server leaves its socket file behind.
    let _ = std::fs::remove_file(run.join(format!(".s.PGSQL.{}", o.port)));
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(run.join("ferro.log"))
        .map_err(|e| e.to_string())?;
    let child = Command::new(&o.ferro)
        .arg("-D")
        .arg(run.join("data"))
        .args(["-p", &o.port.to_string(), "-k"])
        .arg(run)
        .args(["-c", "listen_addresses=", "-c", "fsync=on"])
        .args([
            "-c",
            if async_commit(seed) {
                "synchronous_commit=off"
            } else {
                "synchronous_commit=on"
            },
        ])
        .args(["-c", "ferrogres.allow_classical_crypto=on"])
        .args(
            (o.shared_buffers.iter())
                .flat_map(|v| ["-c".to_string(), format!("shared_buffers={v}")]),
        )
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .map_err(|e| format!("{}: {e}", o.ferro.display()))?;
    let mut f = Ferro(Some(child));
    let c = connect(run, o.port, f.0.as_mut())?;
    Ok((f, c))
}

/// Fast shutdown (SIGINT), waiting for a clean exit.
fn stop_ferro(mut f: Ferro) -> Result<(), String> {
    let c = f.0.as_mut().unwrap();
    Command::new("kill")
        .args(["-INT", &c.id().to_string()])
        .status()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(st) = c.try_wait().map_err(|e| e.to_string())? {
            f.0 = None;
            return if st.success() {
                Ok(())
            } else {
                Err(format!("ferrogres shutdown exit status {st}"))
            };
        }
        if Instant::now() > deadline {
            return Err("ferrogres did not stop within 120 s of SIGINT".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Stock postgres under pg_ctl; stopped (immediate) if dropped while up.
struct Stock<'a> {
    o: &'a Opts,
    run: &'a Path,
    up: bool,
}

impl Stock<'_> {
    fn pg_ctl(&self, args: &[&str]) -> Result<(), String> {
        let out = Command::new(self.o.pg.join("pg_ctl"))
            .arg("-D")
            .arg(self.run.join("data"))
            .args(args)
            .output()
            .map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "pg_ctl {args:?}: {}{}",
                String::from_utf8_lossy(&out.stderr),
                std::fs::read_to_string(self.run.join("stock.log")).unwrap_or_default()
            ))
        }
    }
}

impl Drop for Stock<'_> {
    fn drop(&mut self) {
        if self.up {
            let _ = self.pg_ctl(&["-m", "immediate", "-w", "stop"]);
        }
    }
}

/// Stock on the folder: the same checks, pg_amcheck and gin_index_check.
fn stock_check(o: &Opts, run: &Path, t: &Tally) -> Result<String, String> {
    let mut s = Stock { o, run, up: false };
    let opts = format!("-p {} -k {} -c listen_addresses=", o.port, run.display());
    let log = run.join("stock.log");
    s.pg_ctl(&[
        "-w",
        "-t",
        "300",
        "-o",
        &opts,
        "-l",
        log.to_str().unwrap(),
        "start",
    ])
    .map_err(|e| format!("stock postgres refused the recovered folder: {e}"))?;
    s.up = true;
    let mut c = connect(run, o.port, None)?;
    let sum = check(&mut c, t).map_err(|e| format!("stock: {e}"))?;
    let out = Command::new(o.pg.join("pg_amcheck"))
        .args(["-h", run.to_str().unwrap(), "-p", &o.port.to_string()])
        .args(["-U", "postgres", "-d", "postgres", "--install-missing"])
        .args(["--heapallindexed", "--parent-check", "--rootdescend"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() || !out.stdout.is_empty() {
        return Err(format!(
            "pg_amcheck: {}\n{}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    q(&mut c, "SELECT gin_index_check('docs_tags')").map_err(|e| format!("stock: {e}"))?;
    // map bits and frozen tuples agree (COPY FREEZE's pages included)
    q(&mut c, "CREATE EXTENSION pg_visibility").map_err(|e| format!("stock: {e}"))?;
    for t in ["accounts", "log", "hot", "docs", "side"] {
        let r = q1(
            &mut c,
            &format!(
                "SELECT (SELECT count(*) FROM pg_check_frozen('{t}')) + \
                 (SELECT count(*) FROM pg_check_visible('{t}'))"
            ),
        )
        .map_err(|e| format!("stock: {e}"))?;
        if r[0] != "0" {
            return Err(format!(
                "stock: {t}: {} map bits disagree with tuples",
                r[0]
            ));
        }
    }
    drop(c);
    s.pg_ctl(&["-m", "fast", "-w", "stop"])?;
    s.up = false;
    Ok(sum)
}

const SETUP: &str = "
CREATE TABLE accounts (id int PRIMARY KEY, balance bigint NOT NULL) WITH (fillfactor = 70);
INSERT INTO accounts SELECT g, 1000 FROM generate_series(1, 100) g;
CREATE TABLE log (id bigint PRIMARY KEY, client int, payload text);
CREATE TABLE hot (id int PRIMARY KEY, counter bigint NOT NULL, pad text) WITH (fillfactor = 50);
INSERT INTO hot SELECT g, 0, repeat('x', 100) FROM generate_series(1, 200) g;
CREATE TABLE docs (id bigint PRIMARY KEY, k int NOT NULL, tags text[], body text);
CREATE INDEX docs_k ON docs (k);
CREATE INDEX docs_tags ON docs USING gin (tags);
CREATE INDEX docs_bh ON docs USING hash (body);
CREATE INDEX docs_bs ON docs USING spgist (body);
CREATE TABLE side (id int, v text);
INSERT INTO side SELECT g, md5(g::text) FROM generate_series(1, 500) g;
CHECKPOINT;
";

fn rss_fds(pid: u32, data: &Path) -> String {
    let sh = |cmd: &str| {
        Command::new("sh")
            .args(["-c", cmd])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    // macOS: RSS keeps freed malloc pages; the physical footprint (vmmap)
    // is what a leak grows. pg_wal size: segments are never removed yet.
    format!(
        "rss_kb={} footprint={} fds={} pg_wal={}",
        sh(&format!("ps -o rss= -p {pid}")),
        sh(&format!(
            "vmmap --summary {pid} 2>/dev/null | awk '/^Physical footprint:/ {{print $3}}'"
        )),
        sh(&format!("lsof -p {pid} 2>/dev/null | tail -n +2 | wc -l")),
        sh(&format!("du -sh {}/pg_wal | cut -f1", data.display()))
    )
}

/// The WAL the last recovery in `log` replayed, from its "redo starts
/// at" and "redo done at" lines.
fn redo_span(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lsn = |key: &str| {
        let line = text.lines().rev().find(|l| l.contains(key))?;
        let (hi, lo) = line
            .split(key)
            .nth(1)?
            .split_whitespace()
            .next()?
            .split_once('/')?;
        Some(u64::from_str_radix(hi, 16).ok()? << 32 | u64::from_str_radix(lo, 16).ok()?)
    };
    match (lsn("redo starts at "), lsn("redo done at ")) {
        (Some(a), Some(b)) => format!("{} kB", b.saturating_sub(a) / 1024),
        _ => "none".into(),
    }
}

fn dump_tally(run: &Path, t: &Tally) {
    let mut s = String::new();
    for (name, k) in [("log", &t.log), ("docs", &t.docs)] {
        let mut a: Vec<_> = k.acked.iter().collect();
        a.sort();
        writeln!(s, "{name} acked: {a:?}").unwrap();
        writeln!(s, "{name} in flight: {:?}", k.amb).unwrap();
    }
    writeln!(s, "hot acked {} in flight {}", t.hot_acked, t.hot_amb).unwrap();
    let _ = std::fs::write(run.join("tally.txt"), s);
}

/// One iteration (crash mode) or the whole soak run.
fn cycle(o: &Opts, seed: u64, run: &Path) -> Result<String, String> {
    std::fs::create_dir_all(run).map_err(|e| e.to_string())?;
    let out = Command::new(o.pg.join("initdb"))
        .arg("-D")
        .arg(run.join("data"))
        .args(["-U", "postgres", "-A", "trust", "-N", "--no-instructions"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("initdb: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let (mut ferro, mut c) = start_ferro(o, run, seed)?;
    for stmt in SETUP.split(";\n").filter(|s| !s.trim().is_empty()) {
        q(&mut c, stmt)?;
    }
    drop(c);
    let sh = Arc::new(Shared::default());
    let mut rng = Rng(seed);
    let handles: Vec<_> = WORKERS
        .iter()
        .enumerate()
        .map(|(i, &kind)| {
            let (cfg, sh, s) = (config(run, o.port), sh.clone(), rng.next());
            std::thread::spawn(move || worker(kind, i, cfg, s, sh))
        })
        .collect();
    let started = Instant::now();
    let mut notes = String::new();
    if let Some(minutes) = o.soak {
        let pid = ferro.0.as_ref().unwrap().id();
        let end = started + Duration::from_secs(minutes * 60);
        while Instant::now() < end {
            std::thread::sleep(Duration::from_secs(60).min(end - Instant::now()));
            let _g = sh.pause.write().unwrap();
            let t = sh.tally.lock().unwrap();
            if !t.errors.is_empty() {
                sh.stop.store(true, Relaxed);
                return Err(format!("workload errors:\n{}", t.errors.join("\n")));
            }
            let mut c = connect(run, o.port, None)?;
            check(&mut c, &t)?;
            let line = format!(
                "{:>5}s ops={} {}",
                started.elapsed().as_secs(),
                sh.ops.load(Relaxed),
                rss_fds(pid, &run.join("data"))
            );
            println!("  soak {line}");
            writeln!(notes, "{line}").unwrap();
            let _ = std::fs::write(run.join("soak.txt"), &notes);
        }
    } else {
        let ms = 500 + rng.below(o.max_run_ms);
        std::thread::sleep(Duration::from_millis(ms));
        sh.killed.store(true, Relaxed);
        if async_commit(seed) {
            sh.tally.lock().unwrap().lossy_since = Instant::now().checked_sub(ASYNC_WINDOW);
        }
        let mut child = ferro.0.take().unwrap();
        let k = child.kill();
        child.wait().map_err(|e| e.to_string())?;
        k.map_err(|e| e.to_string())?;
    }
    let ran = started.elapsed();
    sh.stop.store(true, Relaxed);
    for h in handles {
        h.join().map_err(|_| "worker panicked")?;
    }
    let t = sh.tally.lock().unwrap();
    dump_tally(run, &t);
    if !t.errors.is_empty() {
        return Err(format!("workload errors:\n{}", t.errors.join("\n")));
    }
    // Every fourth crash, stock replays our WAL instead (then we open the
    // folder it shut down).
    let stock_recovers = ferro.0.is_none() && seed % 4 == 3;
    let first = if stock_recovers {
        Some(stock_check(o, run, &t).map_err(|e| format!("stock recovering our crash: {e}"))?)
    } else {
        None
    };
    let restart = Instant::now();
    let (ferro, mut c) = if ferro.0.is_some() {
        let c = connect(run, o.port, None)?;
        (ferro, c)
    } else {
        start_ferro(o, run, seed).map_err(|e| format!("restart after kill: {e}"))?
    };
    let recovered = restart.elapsed();
    // What our recovery replayed and the memory it left (RSS keeps the
    // peak on macOS).
    let mem = if stock_recovers {
        String::new()
    } else {
        let pid = ferro.0.as_ref().unwrap().id();
        format!(
            " (redo {}, {})",
            redo_span(&run.join("ferro.log")),
            rss_fds(pid, &run.join("data"))
        )
    };
    let ours = check(&mut c, &t).map_err(|e| format!("ferrogres: {e}"))?;
    drop(c);
    stop_ferro(ferro)?;
    let theirs = match first {
        Some(s) => s,
        None => stock_check(o, run, &t)?,
    };
    if ours != theirs {
        return Err(format!(
            "ferrogres and stock disagree\n--- ferrogres\n{ours}--- stock\n{theirs}"
        ));
    }
    let amb: usize = t.log.amb.iter().chain(&t.docs.amb).map(Vec::len).sum();
    let lost: Vec<&str> = ours.lines().filter(|l| l.starts_with("lost ")).collect();
    let notes = format!(
        "{notes}{}",
        lost.iter().map(|l| format!("{l}, ")).collect::<String>()
    );
    Ok(format!(
        "{notes}{}ran {:.1}s, {} ops, {} log + {} docs ids acked, {amb} in flight, {} {:.2}s{mem}",
        if async_commit(seed) {
            "async commit, "
        } else {
            ""
        },
        ran.as_secs_f64(),
        sh.ops.load(Relaxed),
        t.log.acked.len(),
        t.docs.acked.len(),
        if stock_recovers {
            "stock recovered, ferrogres start"
        } else {
            "restart"
        },
        recovered.as_secs_f64()
    ))
}

/// Churn mode (P1-375): reconnect `n` times, each with a distinct
/// `search_path`, a temp table, an anonymous record and (every 50th) a
/// dropped table. Fails if the server's footprint grew 5 MB or more between
/// iteration 1000 and the last.
fn churn(o: &Opts, seed: u64, run: &Path, n: u64) -> Result<String, String> {
    std::fs::create_dir_all(run).map_err(|e| e.to_string())?;
    let out = Command::new(o.pg.join("initdb"))
        .arg("-D")
        .arg(run.join("data"))
        .args(["-U", "postgres", "-A", "trust", "-N", "--no-instructions"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("initdb: {}", String::from_utf8_lossy(&out.stderr)));
    }
    let (ferro, mut c) = start_ferro(o, run, seed)?;
    let pid = ferro.0.as_ref().unwrap().id();
    q(
        &mut c,
        "create function chf() returns record language sql set search_path = pg_catalog, pg_temp \
         as 'select row(1, ''a'')'",
    )?;
    drop(c);
    // macOS RSS keeps freed malloc pages (noisy); gate on the physical
    // footprint (vmmap, e.g. "88.2M") in kB.
    let rss = || -> u64 {
        let l = rss_fds(pid, &run.join("data"));
        let f = l
            .split("footprint=")
            .nth(1)
            .and_then(|s| s.split(' ').next());
        let f = f.unwrap_or("0");
        let (n, u) = f.split_at(f.len().saturating_sub(1));
        let n: f64 = n.parse().unwrap_or(0.0);
        (n * match u {
            "G" => 1048576.0,
            "M" => 1024.0,
            _ => 1.0,
        }) as u64
    };
    let (mut at1000, mut atend, mut notes) = (0, 0, String::new());
    for i in 1..=n {
        let mut c = connect(run, o.port, None)?;
        q(&mut c, &format!("set search_path = churn_{i}, public"))?;
        q(&mut c, "create temp table churn_t(a int)")?;
        q(&mut c, "insert into churn_t values (1)")?;
        q(&mut c, "drop table churn_t")?;
        q(&mut c, "select chf(), (1, 'x')::record")?;
        if i % 50 == 0 {
            q(&mut c, "create table churn_r(a int)")?;
            q(&mut c, "drop table churn_r")?;
        }
        drop(c);
        if i == 1 || i == 1000 || i == n {
            let line = format!("iteration {i}: {}", rss_fds(pid, &run.join("data")));
            println!("  churn {line}");
            writeln!(notes, "{line}").unwrap();
            if i == 1000 {
                at1000 = rss();
            }
            if i == n {
                atend = rss();
            }
        }
    }
    stop_ferro(ferro)?;
    if at1000 > 0 && atend > at1000 + 5 * 1024 {
        return Err(format!(
            "footprint grew {} kB between iteration 1000 and {n}\n{notes}",
            atend - at1000
        ));
    }
    Ok(notes)
}

const USAGE: &str = "usage: crashtest [-n N] [--seed S] [--max-run-ms MS] [--soak] [--minutes M] [--churn N] \
    [--shared-buffers SIZE] [--ferrogres BIN] [--pg-bin DIR] [--dir DIR] [--port P]";

fn main() {
    let mut o = Opts {
        ferro: "target/release/ferrogres".into(),
        pg: "build/pg-install/bin".into(),
        dir: "build/crashtest".into(),
        port: 5432,
        iterations: 50,
        seed: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| d.as_secs()),
        soak: None,
        churn: None,
        max_run_ms: 8000,
        shared_buffers: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || {
            args.next().unwrap_or_else(|| {
                eprintln!("{USAGE}");
                std::process::exit(2)
            })
        };
        let num = |s: String| -> u64 {
            s.parse().unwrap_or_else(|_| {
                eprintln!("{USAGE}");
                std::process::exit(2)
            })
        };
        match a.as_str() {
            "--ferrogres" => o.ferro = val().into(),
            "--pg-bin" => o.pg = val().into(),
            "--dir" => o.dir = val().into(),
            "--port" => o.port = num(val()) as u16,
            "-n" | "--iterations" => o.iterations = num(val()),
            "--seed" => o.seed = num(val()),
            "--max-run-ms" => o.max_run_ms = num(val()),
            "--soak" => o.soak = o.soak.or(Some(30)),
            "--churn" => o.churn = Some(num(val())),
            "--minutes" => o.soak = Some(num(val())),
            "--shared-buffers" => o.shared_buffers = Some(val()),
            _ => {
                eprintln!("{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let n = if o.soak.is_some() || o.churn.is_some() {
        1
    } else {
        o.iterations
    };
    println!("crashtest: base seed {}, {n} iteration(s)", o.seed);
    for i in 0..n {
        let seed = o.seed + i;
        let run = o.dir.join(format!("run-{seed}"));
        let _ = std::fs::remove_dir_all(&run);
        let t = Instant::now();
        let r = match o.churn {
            Some(n) => churn(&o, seed, &run, n),
            None => cycle(&o, seed, &run),
        };
        match r {
            Ok(s) => {
                println!("[{}/{n}] seed {seed} ok: {s}", i + 1);
                let _ = std::fs::remove_dir_all(&run);
            }
            Err(e) => {
                let fail = o.dir.join(format!("fail-{seed}"));
                let _ = std::fs::remove_dir_all(&fail);
                let _ = std::fs::rename(&run, &fail);
                let msg = format!(
                    "seed {seed} FAILED after {:.1}s (repro: scripts/crashtest.sh --seed {seed} -n 1{})\n{e}\n",
                    t.elapsed().as_secs_f64(),
                    if o.soak.is_some() { " --soak" } else { "" }
                );
                let _ = std::fs::write(fail.join("failure.txt"), &msg);
                eprintln!("[{}/{n}] {msg}kept in {}", i + 1, fail.display());
                std::process::exit(1);
            }
        }
    }
    println!("crashtest: {n} iteration(s) passed");
}
