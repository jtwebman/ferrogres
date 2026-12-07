//! `qfuzz`: random-query differential fuzzer. Loads the [`qgen`] schema
//! into server A (stock, the reference) and B (ferrogres), then runs
//! seeded random queries on both and compares the results (as multisets
//! unless the query orders by every output column; errors by SQLSTATE),
//! with random planner settings on B. Also runs SQLancer's TLP and NoREC
//! oracles on B alone. Failing queries are delta-reduced and written,
//! original and minimized, to `OUT/<seed>-<n>.sql`.

use difftest::Session;
use difftest::client::{Config, Outcome};
use difftest::qgen::{Gen, Query, schema_sql};
use difftest::split;
use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::Duration;
use wire::BackendMessage as B;

const USAGE: &str = "usage: qfuzz --a TARGET --b TARGET [options]

  TARGET           /socket/dir[:port] or host[:port]; A = stock, B = ferrogres
  -U, --user NAME  user (default postgres)
  -d, --dbname DB  database (default postgres)
  --seed N         seed (default 1)
  --count N        queries (default 1000)
  --start N        first query number (default 0), to rerun part of a seed
  --load           (re)create schema qf with the fuzz tables first
  --out DIR        where repros go (default build/qfuzz)
  --no-gucs        don't vary planner settings on B
  --no-oracles     skip the TLP/NoREC checks
  -v               print every mismatch as found
";

/// Planner settings tried on B (one entry may set several); results must not change.
const GUCS: &[&str] = &[
    "enable_hashjoin = off",
    "enable_mergejoin = off",
    "enable_nestloop = off",
    "enable_hashagg = off",
    "enable_sort = off",
    "enable_indexscan = off; enable_bitmapscan = off",
    "enable_seqscan = off",
    "enable_material = off",
    "enable_memoize = off",
    "work_mem = '64kB'",
    "enable_partitionwise_join = on; enable_partitionwise_aggregate = on",
    "max_parallel_workers_per_gather = 4; parallel_setup_cost = 0; parallel_tuple_cost = 0; min_parallel_table_scan_size = 0; min_parallel_index_scan_size = 0",
];

#[derive(Clone, Debug, PartialEq)]
enum Res {
    Rows(Vec<String>, Vec<Vec<Option<String>>>),
    Err(String, String),
    Lost(String),
}

fn res(o: &Outcome) -> Res {
    if let Some(l) = &o.lost {
        return Res::Lost(l.clone());
    }
    let (mut cols, mut rows) = (vec![], vec![]);
    let s = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    for m in &o.msgs {
        match m {
            B::RowDescription(cs) => {
                cols = cs
                    .iter()
                    .map(|c| format!("{} {}({})", s(&c.name), c.type_oid, c.type_modifier))
                    .collect()
            }
            B::DataRow(vs) => rows.push(vs.iter().map(|v| v.as_deref().map(s)).collect()),
            B::ErrorResponse(f) => {
                let get = |k| {
                    f.iter()
                        .find(|x| x.0 == k)
                        .map_or(String::new(), |x| s(&x.1))
                };
                return Res::Err(get(b'C'), get(b'M'));
            }
            _ => {}
        }
    }
    Res::Rows(cols, rows)
}

fn show_row(r: &[Option<String>]) -> String {
    let v: Vec<&str> = r.iter().map(|x| x.as_deref().unwrap_or("NULL")).collect();
    v.join(" | ")
}

/// Digits and quoted names out, so messages that differ only in aliases group.
fn norm(msg: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    for c in msg.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                if quoted {
                    out.push_str("\"…\"");
                }
            }
            _ if quoted => {}
            '0'..='9' => {
                if !out.ends_with('#') {
                    out.push('#')
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Crash,
    Wrong,
    MissingError,
    FerroError,
    CodeDiff,
    Typmod,
    Oracle,
}

struct Mismatch {
    kind: Kind,
    /// Groups mismatches with one likely cause.
    key: String,
    detail: String,
}

/// Rows in A but not B ("-") and in B but not A ("+"), up to 8 each.
fn row_diff(a: &[Vec<Option<String>>], b: &[Vec<Option<String>>]) -> String {
    let mut out = String::new();
    let count = |rows: &[Vec<Option<String>>]| {
        let mut m: BTreeMap<String, i64> = BTreeMap::new();
        rows.iter()
            .for_each(|r| *m.entry(show_row(r)).or_default() += 1);
        m
    };
    let (ca, cb) = (count(a), count(b));
    for (sign, x, y) in [("-", &ca, &cb), ("+", &cb, &ca)] {
        let mut n = 0;
        for (r, k) in x {
            let extra = k - y.get(r).copied().unwrap_or(0);
            if extra > 0 && n < 8 {
                n += 1;
                out += &format!(
                    "--   {sign} {r}{}\n",
                    if extra > 1 {
                        format!("  (x{extra})")
                    } else {
                        String::new()
                    }
                );
            }
        }
    }
    if out.is_empty() {
        out = "--   (same rows, different order)\n".into();
    }
    out
}

fn compare(a: &Res, b: &Res, ordered: bool) -> Option<Mismatch> {
    let m = |kind, key: String, detail: String| Some(Mismatch { kind, key, detail });
    match (a, b) {
        (_, Res::Lost(e)) => m(
            Kind::Crash,
            format!("crash {}", norm(e)),
            format!("-- ferrogres: connection lost: {e}\n"),
        ),
        (Res::Lost(_), _) => None,
        (Res::Err(c, _), _) | (_, Res::Err(c, _)) if c == "57014" => None,
        (Res::Rows(ca, ra), Res::Rows(cb, rb)) => {
            if ca != cb {
                let oids = |c: &[String]| -> Vec<String> {
                    c.iter()
                        .map(|x| x.split('(').next().unwrap_or("").into())
                        .collect()
                };
                let only_typmod = oids(ca) == oids(cb);
                return m(
                    if only_typmod {
                        Kind::Typmod
                    } else {
                        Kind::Wrong
                    },
                    if only_typmod {
                        "column typmod"
                    } else {
                        "wrong column types"
                    }
                    .into(),
                    format!("-- stock columns: {ca:?}\n-- ferrogres columns: {cb:?}\n"),
                );
            }
            let same = if ordered {
                ra == rb
            } else {
                let (mut x, mut y) = (ra.clone(), rb.clone());
                x.sort();
                y.sort();
                x == y
            };
            if same {
                return None;
            }
            m(
                Kind::Wrong,
                "wrong rows".into(),
                format!(
                    "-- stock {} rows, ferrogres {} rows\n{}",
                    ra.len(),
                    rb.len(),
                    row_diff(ra, rb)
                ),
            )
        }
        (Res::Rows(..), Res::Err(c, msg)) => m(
            Kind::FerroError,
            format!("ferrogres error {c} {}", norm(msg)),
            format!("-- stock: rows; ferrogres: ERROR {c} {msg}\n"),
        ),
        (Res::Err(c, msg), Res::Rows(..)) => m(
            Kind::MissingError,
            format!("missing error {c} {}", norm(msg)),
            format!("-- stock: ERROR {c} {msg}; ferrogres: rows\n"),
        ),
        (Res::Err(c1, m1), Res::Err(c2, m2)) if c1 != c2 => m(
            Kind::CodeDiff,
            format!("sqlstate {c1} vs {c2} {}", norm(m2)),
            format!("-- stock: ERROR {c1} {m1}\n-- ferrogres: ERROR {c2} {m2}\n"),
        ),
        (Res::Err(..), Res::Err(..)) => None,
    }
}

struct Fuzz {
    a: Session,
    b: Session,
    gucs: Vec<&'static str>,
    /// Queries both servers reject with the same SQLSTATE (generator bugs).
    invalid: BTreeMap<String, (usize, String)>,
    /// Record invalid queries (off while reducing).
    log_invalid: bool,
    /// Original queries that timed out on either server, and that gave
    /// rows on stock (non-empty ones).
    timeouts: usize,
    nonempty: usize,
}

impl Fuzz {
    fn run(s: &mut Session, sql: &str) -> Res {
        res(&s.run(sql, None, false, false))
    }

    /// Runs `sql` on B under the given settings. After an error, checks
    /// that B's next reply is in step (no leftovers of the failed
    /// statement); if not, reports the desync and reconnects.
    fn run_b(&mut self, sql: &str, gucs: &[&str]) -> Res {
        let r = self.run_b_raw(sql, gucs);
        if !matches!(&r, Res::Err(..)) {
            return r;
        }
        let o = self.b.run("SELECT 1 AS qfuzz_sync", None, false, false);
        let probe = res(&o);
        let ok = Res::Rows(
            vec!["qfuzz_sync 23(-1)".into()],
            vec![vec![Some("1".into())]],
        );
        // exactly RowDescription, DataRow, CommandComplete, ReadyForQuery
        if probe == ok && o.msgs.len() == 4 {
            return r;
        }
        if let Ok(s) = Session::connect(self.b.config.clone()) {
            self.b = s;
        }
        let Res::Err(c, m) = &r else { unreachable!() };
        Res::Lost(format!(
            "protocol desync: leftover messages after ERROR {c} {m} (next statement got {} messages: {probe:?})",
            o.msgs.len()
        ))
    }

    fn run_b_raw(&mut self, sql: &str, gucs: &[&str]) -> Res {
        if gucs.is_empty() {
            return Self::run(&mut self.b, sql);
        }
        let set: Vec<String> = gucs
            .iter()
            .map(|g| format!("SET {}", g.replace("; ", "; SET ")))
            .collect();
        if let Res::Err(c, m) = Self::run(&mut self.b, &set.join("; ")) {
            return Res::Err(c, format!("(setting {}) {m}", set.join("; ")));
        }
        let r = Self::run(&mut self.b, sql);
        Self::run(&mut self.b, "RESET ALL");
        r
    }

    /// Differential check of one query.
    fn diff(&mut self, q: &Query, gucs: &[&str]) -> Option<Mismatch> {
        let sql = q.sql();
        let ra = Self::run(&mut self.a, &sql);
        let rb = self.run_b(&sql, gucs);
        if let (Res::Err(c1, m1), Res::Err(c2, _)) = (&ra, &rb)
            && c1 == c2
            && c1 != "57014"
            && self.log_invalid
        {
            let e = self
                .invalid
                .entry(format!("{c1} {}", norm(m1)))
                .or_insert((0, sql));
            e.0 += 1;
        }
        if self.log_invalid {
            let timeout = |r: &Res| matches!(r, Res::Err(c, _) if c == "57014");
            self.timeouts += usize::from(timeout(&ra) || timeout(&rb));
            self.nonempty += usize::from(matches!(&ra, Res::Rows(_, r) if !r.is_empty()));
        }
        compare(&ra, &rb, q.order)
    }

    /// The (a, b) pair of a TLP or NoREC check gives different rows on
    /// `s`. Errors and timeouts don't count.
    fn oracle_fails(&mut self, on_b: bool, pair: &(String, String)) -> Option<String> {
        let mut run = |sql: &str| match on_b {
            true => self.run_b(sql, &[]),
            false => Self::run(&mut self.a, sql),
        };
        let (Res::Rows(_, mut x), Res::Rows(_, mut y)) = (run(&pair.0), run(&pair.1)) else {
            return None;
        };
        x.sort();
        y.sort();
        (x != y).then(|| {
            format!(
                "-- first {} rows, second {} rows\n{}",
                x.len(),
                y.len(),
                row_diff(&x, &y)
            )
        })
    }

    /// An oracle failure on B that stock doesn't share.
    fn oracle(&mut self, q: &Query, norec: bool) -> Option<Mismatch> {
        let pair = if norec { q.norec()? } else { q.tlp()? };
        let detail = self.oracle_fails(true, &pair)?;
        if let Some(d) = self.oracle_fails(false, &pair) {
            eprintln!(
                "qfuzz: oracle fails on stock too (fuzzer bug):\n{}\n{}\n{d}",
                pair.0, pair.1
            );
            return None;
        }
        let name = if norec { "NoREC" } else { "TLP" };
        Some(Mismatch {
            kind: Kind::Oracle,
            key: format!("oracle {name}"),
            detail: format!(
                "-- {name} on ferrogres:\n{detail}-- query 1: {}\n-- query 2: {}\n",
                pair.0, pair.1
            ),
        })
    }
}

/// Greedy delta reduction: take the first one-step simplification that
/// still fails, until none does or the budget runs out.
fn reduce<T: Clone>(
    mut cur: T,
    variants: impl Fn(&T) -> Vec<T>,
    mut fails: impl FnMut(&T) -> bool,
) -> T {
    let mut budget = 3000;
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    'outer: loop {
        for v in variants(&cur) {
            if budget == 0 || std::time::Instant::now() > deadline {
                break 'outer;
            }
            budget -= 1;
            if fails(&v) {
                cur = v;
                continue 'outer;
            }
        }
        break;
    }
    cur
}

/// Feature words of a minimized query (its upper-case keywords), to tell
/// wrong-result groups apart.
fn shape(sql: &str) -> String {
    let mut w: Vec<&str> = sql
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| w.len() > 1 && w.chars().all(|c| c.is_ascii_uppercase()))
        .filter(|w| !["SELECT", "AS", "FROM", "ON", "WHERE"].contains(w))
        .collect();
    w.sort();
    w.dedup();
    w.join(" ")
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("qfuzz: {e}");
            ExitCode::from(2)
        }
    }
}

fn run() -> Result<bool, String> {
    let (mut a, mut b) = (None, None);
    let (mut user, mut dbname) = ("postgres".to_string(), "postgres".to_string());
    let (mut seed, mut count, mut load, mut verbose) = (1u64, 1000usize, false, false);
    let mut start = 0usize;
    let (mut use_gucs, mut oracles) = (true, true);
    let mut out = std::path::PathBuf::from("build/qfuzz");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut val = || args.next().ok_or(format!("{arg} needs a value\n{USAGE}"));
        match arg.as_str() {
            "--a" | "-a" => a = Some(val()?),
            "--b" | "-b" => b = Some(val()?),
            "-U" | "--user" => user = val()?,
            "-d" | "--dbname" => dbname = val()?,
            "--seed" => seed = val()?.parse().map_err(|e| format!("--seed: {e}"))?,
            "--count" => count = val()?.parse().map_err(|e| format!("--count: {e}"))?,
            "--start" => start = val()?.parse().map_err(|e| format!("--start: {e}"))?,
            "--out" => out = val()?.into(),
            "--load" => load = true,
            "--no-gucs" => use_gucs = false,
            "--no-oracles" => oracles = false,
            "-v" => verbose = true,
            _ => return Err(format!("unknown argument {arg}\n{USAGE}")),
        }
    }
    let (Some(a), Some(b)) = (a, b) else {
        return Err(format!("--a and --b are required\n{USAGE}"));
    };
    let cfg = |t: &str| {
        let (host, port) = Config::target(t);
        Config {
            host,
            port,
            user: user.clone(),
            dbname: dbname.clone(),
            params: vec![
                ("application_name".into(), "qfuzz".into()),
                ("search_path".into(), "qf".into()),
                ("statement_timeout".into(), "3s".into()),
            ],
            timeout: Some(Duration::from_secs(60)),
        }
    };
    let mut f = Fuzz {
        a: Session::connect(cfg(&a)).map_err(|e| format!("A: {e}"))?,
        b: Session::connect(cfg(&b)).map_err(|e| format!("B: {e}"))?,
        gucs: vec![],
        invalid: BTreeMap::new(),
        log_invalid: true,
        timeouts: 0,
        nonempty: 0,
    };
    if load {
        let script = split::split(&schema_sql());
        for (name, s) in [("A", &mut f.a), ("B", &mut f.b)] {
            for st in &script.statements {
                if let Res::Err(c, m) = Fuzz::run(s, &st.sql) {
                    return Err(format!("{name}: loading the schema: {c} {m}\n{}", st.sql));
                }
            }
        }
    }
    if use_gucs {
        for g in GUCS {
            match f.run_b("SELECT 1", &[g]) {
                Res::Rows(..) => f.gucs.push(g),
                r => eprintln!("qfuzz: B rejects {g}: {r:?}"),
            }
        }
    }
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;

    let mut groups: BTreeMap<(Kind, String), (usize, String)> = BTreeMap::new();
    let (mut mismatches, mut reduced_wrong, mut oracle_checks) = (0, 0, 0);
    for i in start..start + count {
        if i > 0 && i % 250 == 0 {
            eprintln!("qfuzz: seed {seed}: {i} queries, {mismatches} mismatches");
        }
        let qseed = seed.wrapping_mul(1_000_003).wrapping_add(i as u64);
        let mut g = Gen::new(qseed);
        f.log_invalid = true;
        let q = g.query();
        let mut gucs: Vec<&str> = vec![];
        if !f.gucs.is_empty() && g.rng.chance(50) {
            for _ in 0..1 + g.rng.below(2) {
                gucs.push(g.rng.pick(&f.gucs));
            }
            gucs.dedup();
        }
        let mut found = f.diff(&q, &gucs).map(|m| (m, q.clone(), None));
        if found.is_none() && oracles {
            oracle_checks += 1;
            let oq = g.oracle_query();
            let norec = g.rng.chance(50);
            found = f.oracle(&oq, norec).map(|m| (m, oq, Some(norec)));
        }
        let Some((m, q, norec)) = found else { continue };
        f.log_invalid = false;
        mismatches += 1;
        let pre = (m.kind, m.key.clone());
        let seen = groups.get(&pre).map_or(0, |g| g.0);
        // Reduce every wrong answer (up to 40 a run), each other group's first two.
        let reduce_it = match m.kind {
            Kind::Wrong | Kind::MissingError | Kind::Oracle | Kind::Typmod => reduced_wrong < 40,
            _ => seen < 2,
        };
        if !reduce_it {
            let e = groups.entry(pre).or_insert((0, String::new()));
            e.0 += 1;
            continue;
        }
        let (min_q, min_gucs) = match norec {
            Some(norec) => (
                reduce(q.clone(), Query::variants, |c| {
                    f.oracle(c, norec).is_some_and(|x| x.key == m.key)
                }),
                vec![],
            ),
            None => reduce(
                (q.clone(), gucs.clone()),
                |(q, gs)| {
                    let mut v: Vec<_> = (0..gs.len())
                        .map(|j| {
                            let mut gs = gs.clone();
                            gs.remove(j);
                            (q.clone(), gs)
                        })
                        .collect();
                    v.extend(q.variants().into_iter().map(|q| (q, gs.clone())));
                    v
                },
                |(c, gs)| {
                    f.diff(c, gs)
                        .is_some_and(|x| x.kind == m.kind && x.key == m.key)
                },
            ),
        };
        if matches!(
            m.kind,
            Kind::Wrong | Kind::MissingError | Kind::Oracle | Kind::Typmod
        ) {
            reduced_wrong += 1;
        }
        let final_m = match norec {
            Some(n) => f.oracle(&min_q, n),
            None => f.diff(&min_q, &min_gucs),
        }
        .unwrap_or(m);
        let key = match final_m.kind {
            Kind::Wrong | Kind::Oracle | Kind::Typmod => {
                format!("{} [{}]", final_m.key, shape(&min_q.sql()))
            }
            _ => final_m.key.clone(),
        };
        let path = out.join(format!("{seed}-{i}.sql"));
        let set: String = min_gucs
            .iter()
            .map(|g| format!("SET {};\n", g.replace("; ", "; SET ")))
            .collect();
        let text = format!(
            "-- qfuzz seed {seed} query {i}: {key}\n-- ferrogres settings: {:?}\n-- original:\n{};\n-- minimized ({:?}):\n{}{set}{};\n",
            gucs,
            q.sql(),
            final_m.kind,
            final_m.detail,
            min_q.sql()
        );
        std::fs::write(&path, &text).map_err(|e| format!("{}: {e}", path.display()))?;
        if verbose {
            println!("#{i} {key} -> {}", path.display());
        }
        let e = groups
            .entry((final_m.kind, key))
            .or_insert((0, String::new()));
        e.0 += 1;
        if e.1.is_empty() {
            e.1 = path.display().to_string();
        }
    }
    for ((kind, key), (n, file)) in &groups {
        println!("{n:5} {kind:?} {key}  {file}");
    }
    let invalid: usize = f.invalid.values().map(|v| v.0).sum();
    if invalid > 0 {
        println!("{invalid} queries rejected by both servers (generator bugs):");
        for (k, (n, sql)) in &f.invalid {
            println!("  {n:4} {k}\n       {sql}");
        }
    }
    println!(
        "qfuzz: {count} queries, {mismatches} mismatches ({} distinct); {oracle_checks} oracle checks; {} with rows, {} timed out",
        groups.len(),
        f.nonempty,
        f.timeouts
    );
    Ok(mismatches == 0)
}
