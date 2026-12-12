//! Compare ferrogres with stock Postgres 19: both run on fresh stock-initdb
//! folders (unused ports, private socket dirs) and get the same psql
//! sessions; the output must match byte for byte.
//!
//! What can't match yet is left out of `sql/session.sql`: statements that
//! need an executor we don't have (CREATE MATERIALIZED VIEW, ...) give "query execution
//! is not implemented yet" here; [`executor_statements`] checks that they
//! still go through the transaction machinery. Writes: [`writes`] (one
//! session, `sql/writes.sql`), [`two_sessions`] (visibility across
//! sessions), [`stock_reads_our_folder`] (shutdown, then stock opens it). In SHOW ALL, paths and ports
//! are masked, and `num_os_semaphores` and `shared_memory_size` (sized from
//! shared memory we don't have). `sql/catalog.sql` (queries over the
//! catalogs) goes through `difftest` in both protocols: [`catalog_queries`].
//!
//! Skipped (with a message) when the stock binaries aren't built
//! (`scripts/build-upstream.sh`). `PG_BIN` overrides their location.

use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use wire::{BackendMessage as B, FrontendMessage as F, Startup, TransactionStatus};

fn bindir() -> Option<PathBuf> {
    if let Ok(b) = std::env::var("PG_BIN") {
        return Some(b.into());
    }
    // build/ lives in the main checkout, shared by all worktrees.
    let out = Command::new("git")
        .args([
            "-C",
            env!("CARGO_MANIFEST_DIR"),
            "rev-parse",
            "--git-common-dir",
        ])
        .output()
        .ok()?;
    let common = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    let common = Path::new(env!("CARGO_MANIFEST_DIR")).join(common);
    let b = common.parent()?.join("build/pg-install/bin");
    b.join("postgres").exists().then_some(b)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct Server {
    bin: PathBuf,
    /// Socket dir; the data folder is `dir/data`. Same length for both
    /// servers, so SHOW ALL's columns line up the same.
    dir: PathBuf,
    port: u16,
    /// Ours; stock runs under pg_ctl.
    child: Option<Child>,
}

impl Drop for Server {
    fn drop(&mut self) {
        match &mut self.child {
            Some(c) => {
                let _ = c.kill();
                let _ = c.wait();
            }
            None => {
                let _ = Command::new(self.bin.join("pg_ctl"))
                    .arg("-D")
                    .arg(self.dir.join("data"))
                    .args(["-m", "immediate", "-w", "stop"])
                    .output();
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A killed test run (timeout, Ctrl-C) skips `Drop`, leaving its pg_ctl-started
/// stock servers and `/tmp/fgst-<pid>-*` dirs behind: stop and remove those
/// whose test process is gone.
fn sweep_orphans(bin: &Path) {
    let Ok(entries) = std::fs::read_dir("/tmp") else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.strip_prefix("fgst-").and_then(|r| r.split('-').next()) else {
            continue;
        };
        let alive = Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if alive {
            continue;
        }
        let data = e.path().join("data");
        if data.join("postmaster.pid").exists() {
            let _ = Command::new(bin.join("pg_ctl"))
                .arg("-D")
                .arg(&data)
                .args(["-m", "immediate", "-w", "stop"])
                .output();
        }
        let _ = std::fs::remove_dir_all(e.path());
    }
}

impl Server {
    /// `tag`: from [`next_tag`], shared only by a stock/ours pair.
    fn start(bin: &Path, stock: bool, tag: usize) -> Server {
        static SWEEP: std::sync::Once = std::sync::Once::new();
        SWEEP.call_once(|| sweep_orphans(bin));
        // Short: Unix socket paths are limited to ~104 bytes.
        let dir = PathBuf::from(format!(
            "/tmp/fgst-{}-{tag}{}",
            std::process::id(),
            if stock { 's' } else { 'f' }
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data = dir.join("data");
        let st = Command::new(bin.join("initdb"))
            .arg("-D")
            .arg(&data)
            .args([
                "-U",
                "postgres",
                "-A",
                "trust",
                "--no-instructions",
                "-E",
                "UTF8",
                "--locale=C",
            ])
            .output()
            .unwrap();
        assert!(
            st.status.success(),
            "initdb: {}",
            String::from_utf8_lossy(&st.stderr)
        );
        let port = free_port();
        let mut s = Server {
            bin: bin.into(),
            dir,
            port,
            child: None,
        };
        // macOS std creates pipes, then sets CLOEXEC: a ferrogres spawned in
        // between (both() starts the pair at once) inherits pg_ctl's stdout
        // pipe, and pg_ctl's .output() never sees EOF (P1-252).
        static SPAWN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        if stock {
            let opts = format!("-p {port} -k {} -c listen_addresses=", s.dir.display());
            let st = Command::new(bin.join("pg_ctl"))
                .arg("-D")
                .arg(&data)
                .args(["-w", "-o", &opts, "-l"])
                .arg(s.dir.join("log"))
                .arg("start")
                .output()
                .unwrap();
            assert!(
                st.status.success(),
                "pg_ctl: {}",
                String::from_utf8_lossy(&st.stderr)
            );
        } else {
            s.child = Some(
                Command::new(env!("CARGO_BIN_EXE_ferrogres"))
                    .arg("-D")
                    .arg(&data)
                    .args([
                        "-p",
                        &port.to_string(),
                        "-c",
                        "listen_addresses=",
                        "-c",
                        "ferrogres.allow_classical_crypto=on",
                        "-k",
                    ])
                    .arg(&s.dir)
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap(),
            );
            drop(guard);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !s.socket().exists() {
                assert!(Instant::now() < deadline, "ferrogres did not start");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        s
    }

    fn socket(&self) -> PathBuf {
        self.dir.join(format!(".s.PGSQL.{}", self.port))
    }

    /// psql's stdout+stderr, with this server's paths and port masked.
    fn psql(&self, args: &[&str]) -> String {
        let out = Command::new(self.bin.join("psql"))
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sql"))
            .args(["-X", "-h"])
            .arg(&self.dir)
            .args([
                "-p",
                &self.port.to_string(),
                "-U",
                "postgres",
                "-d",
                "postgres",
            ])
            .args(args)
            .env_remove("PGDATESTYLE")
            .env_remove("PGTZ")
            .env_remove("PGOPTIONS")
            .env_remove("PGCLIENTENCODING")
            .env_remove("PGAPPNAME")
            .output()
            .unwrap();
        let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
        s += &String::from_utf8_lossy(&out.stderr);
        let dir = self.dir.display().to_string();
        let masked = format!("{}X", &dir[..dir.len() - 1]);
        mask_port(&s.replace(&dir, &masked), self.port)
            .lines()
            .map(|l| {
                let name = l.split('|').next().unwrap_or("").trim();
                let masked = ["num_os_semaphores", "shared_memory_size"];
                if l.contains('|') && masked.contains(&name) {
                    format!("{name} (masked)\n")
                } else {
                    format!("{l}\n")
                }
            })
            .collect()
    }

    fn connect(&self) -> (UnixStream, BufReader<UnixStream>) {
        self.connect_to("postgres")
    }

    fn connect_to(&self, db: &str) -> (UnixStream, BufReader<UnixStream>) {
        let mut s = UnixStream::connect(self.socket()).unwrap();
        // A missed message fails the test instead of hanging it.
        s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
        let r = BufReader::new(s.try_clone().unwrap());
        Startup::Message {
            version: wire::PROTOCOL_3_0,
            params: vec![
                (b"user".to_vec(), b"postgres".to_vec()),
                (b"database".to_vec(), db.as_bytes().to_vec()),
            ],
        }
        .write(&mut s)
        .unwrap();
        (s, r)
    }
}

/// Messages up to and including ReadyForQuery.
fn until_ready(r: &mut BufReader<UnixStream>) -> Vec<B> {
    let mut v = Vec::new();
    loop {
        let m = wire::read_backend(r).unwrap();
        let done = matches!(m, B::ReadyForQuery(_));
        v.push(m);
        if done {
            return v;
        }
    }
}

fn field(m: &B, code: u8) -> Option<String> {
    match m {
        B::ErrorResponse(f) | B::NoticeResponse(f) => f
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, v)| String::from_utf8_lossy(v).into_owned()),
        _ => None,
    }
}

/// A message without what differs between servers: error and notice
/// fields other than severity, code, message, detail, hint and position
/// (stock adds file/line/routine).
fn comparable(m: B) -> B {
    match m {
        B::ErrorResponse(f) => B::ErrorResponse(
            f.into_iter()
                .filter(|(c, _)| b"SVCMDHP".contains(c))
                .collect(),
        ),
        B::NoticeResponse(f) => B::NoticeResponse(
            f.into_iter()
                .filter(|(c, _)| b"SVCMDHP".contains(c))
                .collect(),
        ),
        m => m,
    }
}

/// Masks the server's port as `PORT_` where it stands alone, not inside
/// a longer token such as an md5 (that made `hash_index_files` flaky).
fn mask_port(s: &str, port: u16) -> String {
    let p = port.to_string();
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0;
    for (i, _) in s.match_indices(&p) {
        let j = i + p.len();
        let alone = (i == 0 || !b[i - 1].is_ascii_alphanumeric())
            && (j == b.len() || !b[j].is_ascii_alphanumeric());
        if alone && i >= last {
            out.push_str(&s[last..i]);
            out.push_str("PORT_");
            last = j;
        }
    }
    out.push_str(&s[last..]);
    out
}

#[test]
fn mask_port_skips_hashes() {
    assert_eq!(
        mask_port("port 51277, bc0451277240", 51277),
        "port PORT_, bc0451277240"
    );
}

fn first_diff(a: &str, b: &str) -> String {
    let (la, lb): (Vec<_>, Vec<_>) = (a.lines().collect(), b.lines().collect());
    let i = la
        .iter()
        .zip(&lb)
        .position(|(x, y)| x != y)
        .unwrap_or(la.len().min(lb.len()));
    format!(
        "first difference at line {}:\nstock: {:?}\nours:  {:?}",
        i + 1,
        la.get(i),
        lb.get(i)
    )
}

#[test]
fn matches_stock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);

    // The psql session script.
    let (a, b) = (
        stock.psql(&["-a", "-f", "session.sql"]),
        ours.psql(&["-a", "-f", "session.sql"]),
    );
    assert!(
        a.contains("(PORT_ rows)") || a.contains(" rows)"),
        "stock output looks wrong:\n{a}"
    );
    assert!(a == b, "session.sql: {}", first_diff(&a, &b));

    // Multi-statement strings from psql -c.
    for q in [
        "SET work_mem = '2MB'; SHOW work_mem",
        "SET LOCAL work_mem = '2MB'; SHOW work_mem; COMMIT; SHOW work_mem",
        "SHOW work_mem; SHOW nope; SHOW work_mem",
        "BEGIN; SET work_mem = '64kB'; SAVEPOINT s; SHOW work_mem",
        "selec 1; show work_mem",
        "",
        ";",
        // P1-8's "done when".
        "select 1+1",
        "select relname from pg_class where relkind = 'r' order by 1",
        "show server_version",
        "select 1; select nosuch; select 2",
        "begin; select relname from pg_class limit 1; commit",
    ] {
        let (a, b) = (stock.psql(&["-c", q]), ours.psql(&["-c", q]));
        assert!(a == b, "-c {q:?}: {}", first_diff(&a, &b));
    }

    // ParameterStatus after SET, RESET, rollback and in multi-statement strings.
    let run = |srv: &Server| {
        let (mut s, mut r) = srv.connect();
        let mut out = vec![];
        let first = until_ready(&mut r);
        out.extend(
            first
                .into_iter()
                .filter(|m| matches!(m, B::ParameterStatus { .. })),
        );
        for q in [
            "SET DateStyle = 'German'",
            "SET application_name = 'x'",
            "SET application_name = 'x'",
            "SET intervalstyle = sql_standard; SET search_path = a, b",
            "BEGIN",
            "SET LOCAL DateStyle = 'SQL'",
            "SHOW nope",
            "ROLLBACK",
            "BEGIN; SET TimeZone = 'UTC'; SAVEPOINT a; SET client_encoding = 'LATIN1'; ROLLBACK TO a; COMMIT",
            "RESET ALL",
            "SET default_transaction_read_only = on",
            "SET SESSION AUTHORIZATION DEFAULT",
        ] {
            F::Query(q.into()).write(&mut s).unwrap();
            out.extend(until_ready(&mut r).into_iter().map(comparable));
        }
        out
    };
    assert_eq!(run(&stock), run(&ours));

    // Extended protocol, message by message.
    let ext = |srv: &Server| {
        let (mut s, mut r) = srv.connect();
        until_ready(&mut r);
        let msgs: Vec<F> = vec![
            F::Parse {
                name: b"a".to_vec(),
                query: b"SHOW DateStyle".to_vec(),
                param_types: vec![],
            },
            F::Parse {
                name: vec![],
                query: b"SET DateStyle = 'Postgres'".to_vec(),
                param_types: vec![],
            },
            F::Describe(wire::Target::Statement, b"a".to_vec()),
            F::Describe(wire::Target::Statement, vec![]),
            F::Bind {
                portal: vec![],
                statement: vec![],
                param_formats: vec![],
                params: vec![],
                result_formats: vec![],
            },
            F::Describe(wire::Target::Portal, vec![]),
            F::Execute {
                portal: vec![],
                max_rows: 0,
            },
            F::Bind {
                portal: b"p".to_vec(),
                statement: b"a".to_vec(),
                param_formats: vec![],
                params: vec![],
                result_formats: vec![1],
            },
            F::Describe(wire::Target::Portal, b"p".to_vec()),
            F::Execute {
                portal: b"p".to_vec(),
                max_rows: 0,
            },
            F::Execute {
                portal: b"p".to_vec(),
                max_rows: 0,
            },
            F::Sync,
            F::Parse {
                name: vec![],
                query: b"SHOW ALL".to_vec(),
                param_types: vec![],
            },
            F::Bind {
                portal: b"q".to_vec(),
                statement: vec![],
                param_formats: vec![],
                params: vec![],
                result_formats: vec![],
            },
            F::Execute {
                portal: b"q".to_vec(),
                max_rows: 2,
            },
            F::Execute {
                portal: b"q".to_vec(),
                max_rows: 1,
            },
            F::Close(wire::Target::Portal, b"q".to_vec()),
            F::Execute {
                portal: b"q".to_vec(),
                max_rows: 1,
            },
            F::Sync,
            // A SELECT portal run in pieces, then again when done.
            F::Parse {
                name: b"s".to_vec(),
                query: b"select oid, amname from pg_am order by 1".to_vec(),
                param_types: vec![],
            },
            F::Describe(wire::Target::Statement, b"s".to_vec()),
            F::Bind {
                portal: b"ps".to_vec(),
                statement: b"s".to_vec(),
                param_formats: vec![],
                params: vec![],
                result_formats: vec![0, 1],
            },
            F::Describe(wire::Target::Portal, b"ps".to_vec()),
            F::Execute {
                portal: b"ps".to_vec(),
                max_rows: 2,
            },
            F::Execute {
                portal: b"ps".to_vec(),
                max_rows: 0,
            },
            F::Execute {
                portal: b"ps".to_vec(),
                max_rows: 0,
            },
            F::Sync,
            // Analysis errors come at Parse; runtime ones at Execute.
            F::Parse {
                name: vec![],
                query: b"select nosuch from pg_am".to_vec(),
                param_types: vec![],
            },
            F::Sync,
            F::Parse {
                name: vec![],
                query: b"select relname from pg_class where 1 / (relnatts - relnatts) = 1".to_vec(),
                param_types: vec![],
            },
            F::Bind {
                portal: vec![],
                statement: vec![],
                param_formats: vec![],
                params: vec![],
                result_formats: vec![],
            },
            F::Describe(wire::Target::Portal, vec![]),
            F::Execute {
                portal: vec![],
                max_rows: 0,
            },
            F::Sync,
            F::Parse {
                name: vec![],
                query: b"SAVEPOINT x".to_vec(),
                param_types: vec![],
            },
            F::Bind {
                portal: vec![],
                statement: vec![],
                param_formats: vec![],
                params: vec![],
                result_formats: vec![],
            },
            F::Execute {
                portal: vec![],
                max_rows: 0,
            },
            F::Sync,
            F::Parse {
                name: vec![],
                query: b"SHOW work_mem; SHOW work_mem".to_vec(),
                param_types: vec![],
            },
            F::Sync,
            F::Parse {
                name: vec![],
                query: b"".to_vec(),
                param_types: vec![],
            },
            F::Bind {
                portal: vec![],
                statement: vec![],
                param_formats: vec![],
                params: vec![],
                result_formats: vec![],
            },
            F::Describe(wire::Target::Portal, vec![]),
            F::Execute {
                portal: vec![],
                max_rows: 0,
            },
            F::Bind {
                portal: vec![],
                statement: b"nope".to_vec(),
                param_formats: vec![],
                params: vec![],
                result_formats: vec![],
            },
            F::Sync,
        ];
        let mut out = vec![];
        for m in msgs {
            let sync = matches!(m, F::Sync);
            m.write(&mut s).unwrap();
            if sync {
                out.extend(until_ready(&mut r).into_iter().map(comparable));
            }
        }
        out
    };
    let (a, b) = (ext(&stock), ext(&ours));
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        assert_eq!(x, y, "extended protocol message {i}");
    }
    assert_eq!(a.len(), b.len());
}

/// Statements that need the executor fail, but inside a transaction block
/// they abort it like any error.
#[test]
fn executor_statements() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let srv = Server::start(&bin, false, next_tag());
    let (mut s, mut r) = srv.connect();
    until_ready(&mut r);
    let mut q = |sql: &str| {
        F::Query(sql.into()).write(&mut s).unwrap();
        let m = until_ready(&mut r);
        let status = match m.last() {
            Some(B::ReadyForQuery(st)) => *st,
            _ => unreachable!(),
        };
        let code = m.iter().find_map(|m| field(m, b'C'));
        (code, status)
    };
    use TransactionStatus::*;
    assert_eq!(q("BEGIN"), (None, InBlock));
    assert_eq!(
        q("CREATE TRANSFORM FOR int LANGUAGE sql (FROM SQL WITH FUNCTION f(internal))"),
        (Some("42883".into()), Failed)
    );
    assert_eq!(q("SHOW work_mem"), (Some("25P02".into()), Failed));
    assert_eq!(q("ROLLBACK"), (None, Idle));
    assert_eq!(
        q(
            "SET work_mem = '1MB'; CREATE TRANSFORM FOR int LANGUAGE sql (FROM SQL WITH FUNCTION f(internal))"
        ),
        (Some("42883".into()), Idle)
    );
    // The failed implicit block took the SET with it.
    F::Query("SHOW work_mem".into()).write(&mut s).unwrap();
    let m = until_ready(&mut r);
    assert!(
        m.contains(&B::DataRow(vec![Some(b"4MB".to_vec())])),
        "{m:?}"
    );
}

fn config(s: &Server) -> difftest::client::Config {
    difftest::client::Config {
        host: s.dir.display().to_string(),
        port: s.port,
        user: "postgres".into(),
        dbname: "postgres".into(),
        params: vec![],
        timeout: Some(Duration::from_secs(30)),
    }
}

/// Temp-dir number, unique per server pair in this test process (tests run
/// in parallel; hand-picked letters collided).
fn next_tag() -> usize {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Stock and ours, started side by side.
fn both(bin: &Path) -> (Server, Server) {
    let tag = next_tag();
    std::thread::scope(|s| {
        let st = s.spawn(|| Server::start(bin, true, tag));
        let ou = s.spawn(|| Server::start(bin, false, tag));
        (st.join().unwrap(), ou.join().unwrap())
    })
}

/// `sql/catalog.sql` through `difftest`, simple and extended protocol:
/// zero differences.
#[test]
fn catalog_queries() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let script = difftest::split::split(include_str!("sql/catalog.sql"));
    for extended in [false, true] {
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "catalog.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/writes.sql` through `difftest`, simple and extended protocol, each
/// on fresh folders: zero differences.
#[test]
fn writes() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/writes.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "writes.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/views.sql` (P1-31: system views, CREATE/DROP/ALTER VIEW, writes
/// through simple views) through `difftest`, simple and extended
/// protocol, each on fresh folders: zero differences.
#[test]
fn views() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/views.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "views.sql", &opts, &mut out).unwrap();
        assert!(sum.statements >= 80, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/create_view_sweep.sql` (P1-242: whole-row casts, LATERAL, CAST and
/// join USING coercion in view deparse, `restrict_nonsystem_relation_kind`)
/// through `difftest`, simple and extended protocol: zero differences.
#[test]
fn create_view_sweep() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/create_view_sweep.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "create_view_sweep.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 15, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/view_whole_row.sql` (P1-261: whole-row references in views and
/// rules stay whole-row Vars, so columns added later show up; their
/// deparse and EXPLAIN) through `difftest`: zero differences.
#[test]
fn view_whole_row() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/view_whole_row.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "view_whole_row.sql",
        &Default::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 35, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/wholerow_null.sql` (P1-370: a whole-row reference to a relation an
/// outer join NULL-extends is NULL, in SELECT, UPDATE/DELETE ... FROM/USING
/// RETURNING, MERGE, subquery/CTE/view/LATERAL sides, every join method)
/// through `difftest`: zero differences.
#[test]
fn wholerow_null() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/wholerow_null.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "wholerow_null.sql",
        &Default::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 50, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/secbarrier.sql` (P1-104: security_barrier views: their quals run
/// before user quals that aren't leakproof in SELECT, UPDATE and DELETE,
/// nested barrier views, leakproof quals pushed down and used as index
/// conditions; leaky functions RAISE NOTICE only rows the view shows)
/// through `difftest`, simple and extended protocol: zero differences.
#[test]
fn secbarrier() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/secbarrier.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "secbarrier.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 120, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/rowsecurity.sql` (P1-108: row-level security, most of upstream
/// rowsecurity.sql: policies as security quals and WITH CHECK options for
/// SELECT/INSERT/UPDATE/DELETE/ON CONFLICT/MERGE, permissive and
/// restrictive, roles, owner/BYPASSRLS/FORCE, `row_security`, inheritance
/// and partitions, views, recursion, plan invalidation, DDL and
/// dependencies; leaky functions RAISE NOTICE only visible rows) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn rowsecurity() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/rowsecurity.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "rowsecurity.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 1200, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/dml_plans.sql` (P1-240: EXPLAIN of DML row marks, RETURNING
/// aliases, whole-row references of subqueries, WITH queries and
/// inheritance trees, RLS InitPlans left by join removal, MERGE's hash
/// full join order) through `difftest`, simple and extended protocol:
/// zero differences.
#[test]
fn dml_plans() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/dml_plans.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "dml_plans.sql", &opts, &mut out).unwrap();
        assert!(sum.statements >= 80, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/rowsecurity_psql.sql` (P1-108: psql's `\d` "Policies:" section and
/// `\dp`) through psql on fresh stock and ferrogres folders: identical
/// output.
#[test]
fn rowsecurity_psql() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "rowsecurity_psql.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "rowsecurity_psql.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("Policies:"), "stock:\n{a}");
    assert!(a == b, "rowsecurity_psql.sql: {}", first_diff(&a, &b));
}

/// The regression suite's `regress` library, built next to the stock
/// install (`build/pg/src/test/regress/regress.dylib`).
fn regress_lib(bin: &Path) -> String {
    let main = bin.join("../../..");
    main.join("build/pg/src/test/regress/regress")
        .to_string_lossy()
        .into_owned()
}

/// `sql/foreign_data.sql` (P1-110: upstream's foreign_data.sql without the
/// psql commands: foreign-data wrappers, servers, user mappings and foreign
/// tables) through `difftest`, simple and extended protocol, each on fresh
/// folders: zero differences.
#[test]
fn foreign_data() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let text = include_str!("sql/foreign_data.sql").replace("@REGRESSLIB@", &regress_lib(&bin));
    let script = difftest::split::split(&text);
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "foreign_data.sql", &opts, &mut out)
            .unwrap();
        assert!(sum.statements > 500, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/file_fdw_scan.sql` (P1-323: Foreign Scans through contrib/file_fdw:
/// costs from the file size and after ANALYZE, EXPLAIN's wrapper lines, a
/// foreign table in joins, as a partition and an inheritance child, the
/// program option, the validator's and the result-relation errors, a
/// wrapper without a handler) through `difftest`, simple and extended
/// protocol, each on fresh folders: zero differences.
#[test]
fn file_fdw_scan() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../upstream/contrib/file_fdw/data");
    let data = data.canonicalize().unwrap();
    let text = include_str!("sql/file_fdw_scan.sql").replace("@DATA@", &data.to_string_lossy());
    let script = difftest::split::split(&text);
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "file_fdw_scan.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 90, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/postgres_fdw_inh.sql` (P1-340i: postgres_fdw.sql's inheritance
/// section: FOR UPDATE/SHARE and UPDATE/DELETE through parents with foreign
/// children, their whole-row row-mark columns and per-child row identity)
/// through `difftest`: zero differences.
#[test]
fn postgres_fdw_inh() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/postgres_fdw_inh.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "postgres_fdw_inh.sql",
        &opts,
        &mut out,
    )
    .unwrap();
    assert!(sum.statements >= 50, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/postgres_fdw_async.sql` (P1-340e: postgres_fdw over loopback
/// servers with `async_capable`: Async Foreign Scans under a plain Append,
/// the sync subplan's rows first under LIMIT, EXPLAIN ANALYZE of pending
/// requests, the option and enable_async_append turning it off, COPY of a
/// partitioned table with foreign partitions, a foreign table's
/// inheritance children; P1-367: RETURNING old/new of foreign tables,
/// direct modify of joins; P1-340h: import_stats) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn postgres_fdw_async() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/postgres_fdw_async.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "postgres_fdw_async.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 35, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/foreign_data_psql.sql` (P1-110: the same script with psql's `\dew`,
/// `\des`, `\deu`, `\det` and `\d` of foreign tables) through psql on fresh
/// stock and ferrogres folders: identical output.
#[test]
fn foreign_data_psql() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let lib = format!("regresslib={}", regress_lib(&bin));
    let (stock, ours) = both(&bin);
    let args = ["-a", "-v", lib.as_str(), "-f", "foreign_data_psql.sql"];
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&args));
        let b = s.spawn(|| ours.psql(&args));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("List of foreign-data wrappers"), "stock:\n{a}");
    assert!(a == b, "foreign_data_psql.sql: {}", first_diff(&a, &b));
}

/// `sql/onconflict_views.sql` (P1-106: INSERT .. ON CONFLICT through
/// auto-updatable views checks the existing row against the view's quals;
/// Describe of EXECUTE) through `difftest`, simple and extended protocol.
#[test]
fn onconflict_views() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/onconflict_views.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "onconflict_views.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/merge_views.sql` (P1-116: MERGE into auto-updatable views, views
/// with INSTEAD OF triggers, check options, security barriers, RLS, rules)
/// through `difftest`, simple and extended protocol.
#[test]
fn merge_views() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/merge_views.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "merge_views.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-272: `sql/modifytable_explain.sql` (ModifyTable target names after
/// view and rule rewriting, per-target lines, every member excluded,
/// MERGE reading the target row by ctid, DO ALSO rule DEFAULTs).
#[test]
fn modifytable_explain() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/modifytable_explain.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "modifytable_explain.sql",
        &opts,
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 50, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// P1-273: `sql/dml_pullup.sql` (FROM subqueries and EXISTS/IN sublinks
/// flattened under UPDATE, DELETE and MERGE: results, RETURNING, triggers,
/// INSTEAD OF views, rules, inheritance, partitions, RLS).
#[test]
fn dml_pullup() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/dml_pullup.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum =
        difftest::compare(&mut a, &mut b, &script, "dml_pullup.sql", &opts, &mut out).unwrap();
    assert!(sum.statements > 100, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/view_acl.sql` (P1-118: permission checks through nested, barrier
/// and security_invoker views and rules as their owners, column privileges
/// on base columns, SQL/PL functions, SECURITY DEFINER, Bind-time view
/// checks) through `difftest`, simple and extended protocol.
#[test]
fn view_acl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/view_acl.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "view_acl.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 500, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/acl_audit.sql` (P1-75a: privilege checks as several roles:
/// sequences, large objects, server files, superuser-only settings, SET
/// ROLE via set_config, EXECUTE on functions in stored expressions, schema
/// and language USAGE, temp schemas, CREATEROLE/ADMIN, MAINTAIN, grant
/// options) through `difftest`, simple and extended protocol.
#[test]
fn acl_audit() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/acl_audit.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "acl_audit.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 900, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-75a login checks: CONNECT on the database, role and database
/// CONNECTION LIMIT, and `role`/`session_authorization` from startup
/// options or ALTER ROLE SET only as the login role may (the same FATAL
/// or the same current/session user on both servers).
#[test]
fn acl_login() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let compare = |a: &mut difftest::Session, b: &mut difftest::Session, sql: &str| {
        let mut out = Vec::new();
        let script = difftest::split::split(sql);
        let sum =
            difftest::compare(a, b, &script, "acl_login", &Default::default(), &mut out).unwrap();
        assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    };
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    compare(
        &mut a,
        &mut b,
        "CREATE ROLE ag_l LOGIN; CREATE ROLE ag_g; CREATE ROLE ag_m LOGIN IN ROLE ag_g;
         CREATE ROLE ag_nologin; CREATE ROLE ag_lim LOGIN CONNECTION LIMIT 0;
         CREATE ROLE ag_lim1 LOGIN CONNECTION LIMIT 1; CREATE ROLE ag_r LOGIN;
         ALTER ROLE ag_r SET role = 'postgres'; CREATE ROLE ag_s LOGIN IN ROLE ag_g;
         ALTER ROLE ag_s SET role = 'ag_g'; CREATE DATABASE agdb;
         CREATE DATABASE agdb0 CONNECTION LIMIT 0;
         REVOKE CONNECT ON DATABASE agdb FROM PUBLIC; GRANT CONNECT ON DATABASE agdb TO ag_g;",
    );
    let cfg = |s: &Server, user: &str, db: &str, params: &[(&str, &str)]| {
        let mut c = config(s);
        c.user = user.into();
        c.dbname = db.into();
        c.params = (params.iter())
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        c
    };
    type Params<'a> = &'a [(&'a str, &'a str)];
    let cases: &[(&str, &str, Params)] = &[
        ("ag_l", "agdb", &[]),
        ("ag_m", "agdb", &[]),
        ("ag_nologin", "postgres", &[]),
        ("ag_lim", "postgres", &[]),
        ("ag_m", "agdb0", &[]),
        ("postgres", "agdb0", &[]),
        ("ag_l", "postgres", &[("options", "-c role=postgres")]),
        ("ag_l", "postgres", &[("role", "postgres")]),
        ("ag_l", "postgres", &[("session_authorization", "postgres")]),
        ("ag_m", "postgres", &[("role", "ag_g")]),
        ("ag_r", "postgres", &[]),
        ("ag_s", "postgres", &[]),
    ];
    let who = "SELECT current_user, session_user;";
    for &(user, db, params) in cases {
        let r = (
            difftest::Session::connect(cfg(&stock, user, db, params)),
            difftest::Session::connect(cfg(&ours, user, db, params)),
        );
        match r {
            (Err(x), Err(y)) => assert_eq!(x, y, "{user}@{db} {params:?}"),
            (Ok(mut x), Ok(mut y)) => compare(&mut x, &mut y, who),
            (x, y) => panic!(
                "{user}@{db} {params:?}: stock {:?}, ours {:?}",
                x.err(),
                y.err()
            ),
        }
    }
    // a second session over the role's limit
    let hold = (
        difftest::Session::connect(cfg(&stock, "ag_lim1", "postgres", &[])).unwrap(),
        difftest::Session::connect(cfg(&ours, "ag_lim1", "postgres", &[])).unwrap(),
    );
    let x = difftest::Session::connect(cfg(&stock, "ag_lim1", "postgres", &[])).err();
    let y = difftest::Session::connect(cfg(&ours, "ag_lim1", "postgres", &[])).err();
    assert!(x.is_some());
    assert_eq!(x, y);
    drop(hold);
}

/// `sql/rules.sql` (P1-74: CREATE/DROP/ALTER RULE with stock's pg_rewrite
/// and pg_depend rows, rule firing, pg_rules, and upstream's rules.sql
/// core cases) and `sql/check_option.sql` (WITH CHECK OPTION) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn rules() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    for (name, sql, min) in [
        ("rules.sql", include_str!("sql/rules.sql"), 450),
        ("rule_notify.sql", include_str!("sql/rule_notify.sql"), 20),
        (
            "check_option.sql",
            include_str!("sql/check_option.sql"),
            100,
        ),
    ] {
        let script = difftest::split::split(sql);
        for extended in [false, true] {
            let (stock, ours) = both(&bin);
            let mut a = difftest::Session::connect(config(&stock)).unwrap();
            let mut b = difftest::Session::connect(config(&ours)).unwrap();
            let opts = difftest::Options {
                extended,
                ..Default::default()
            };
            let mut out = Vec::new();
            let sum = difftest::compare(&mut a, &mut b, &script, name, &opts, &mut out).unwrap();
            assert!(sum.statements > min, "{name}: {sum:?}");
            assert_eq!(
                sum.differ,
                0,
                "{name} extended={extended}:\n{}",
                String::from_utf8_lossy(&out)
            );
        }
    }
}

/// `sql/matview.sql` (P1-100: upstream's matview.sql core cases, CREATE /
/// REFRESH [CONCURRENTLY] / DROP / ALTER MATERIALIZED VIEW, catalog rows)
/// through `difftest`, simple and extended protocol: zero differences.
#[test]
fn matview() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/matview.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "matview.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/matview_psql.sql` (P1-100: psql's `\\d+` and `\\dm` on
/// materialized views and the matview.sql cases around them) through psql
/// on fresh stock and ferrogres folders: identical output.
#[test]
fn matview_psql() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "matview_psql.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "matview_psql.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("Materialized view"), "stock:\n{a}");
    assert!(a == b, "matview_psql.sql: {}", first_diff(&a, &b));
}

/// `sql/toast.sql` (P2-6: big values compressed and stored out of line,
/// updated and deleted; a view with a rule over a page) through `difftest`,
/// simple protocol, on fresh folders: zero differences.
#[test]
fn toast_writes() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/toast.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "toast.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 25, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// P1-98: `sql/smallbugs.sql` (TOAST reads in the creating transaction,
/// bit-string constants, pg_column_*, ProjectSet over Result, cursor and
/// portal names) through `difftest`: zero differences.
#[test]
fn smallbugs() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/smallbugs.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "smallbugs.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 15, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/inherit.sql` (table inheritance, P1-61) through `difftest`, simple
/// and extended protocol, each on fresh folders: zero differences.
#[test]
fn inherit() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/inherit.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "inherit.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 140, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-199: `sql/create_table_like_159.sql` (LIKE merging inherited checks, NO
/// INHERIT not-null, foreign table LIKE, RETURNING system columns of routed
/// rows, ON CONFLICT DO UPDATE xmax) through `difftest`: zero differences.
#[test]
fn create_table_like_159() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/create_table_like_159.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "create_table_like_159.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements >= 25, "{sum:?}");
}

/// `sql/copy.sql` (COPY, P1-40) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn copy() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/copy.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "copy.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 35, "{sum:?}");
    }
}

/// `sql/small_sweep_a.sql` (P1-221: small regress-file fixes) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn small_sweep_a() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let text = include_str!("sql/small_sweep_a.sql").replace("@REGRESSLIB@", &regress_lib(&bin));
    let script = difftest::split::split(&text);
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "small_sweep_a.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/small_sweep_b.sql` (P1-222: small regress-file fixes) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn small_sweep_b() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let text = include_str!("sql/small_sweep_b.sql").replace("@REGRESSLIB@", &regress_lib(&bin));
    let script = difftest::split::split(&text);
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "small_sweep_b.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/small_sweep_c.sql` (P1-228: planner_est, expressions, rules, misc_functions) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn small_sweep_c() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let text = include_str!("sql/small_sweep_c.sql").replace("@REGRESSLIB@", &regress_lib(&bin));
    let script = difftest::split::split(&text);
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "small_sweep_c.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/small_sweep_d.sql` (P1-229: sqljson, psql, tuplesort) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn small_sweep_d() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let text = include_str!("sql/small_sweep_d.sql").replace("@REGRESSLIB@", &regress_lib(&bin));
    let script = difftest::split::split(&text);
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "small_sweep_d.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/small_sweep_e.sql` (P1-230: misc_functions, planner_est, rules, attribute_version) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn small_sweep_e() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let text = include_str!("sql/small_sweep_e.sql").replace("@REGRESSLIB@", &regress_lib(&bin));
    let script = difftest::split::split(&text);
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "small_sweep_e.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/bulk_extend.sql` (P2-17: CTAS, matviews, ALTER TABLE rewrites and
/// COPY FROM extend the relation like hio.c RelationAddBlocks does with a
/// BulkInsertState: file sizes, last ctids, FSM) through `difftest`, simple
/// and extended protocol: zero differences.
#[test]
fn bulk_extend() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/bulk_extend.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "bulk_extend.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 35, "{sum:?}");
    }
}

/// P2-1a: with `shared_buffers = 1MB`, `sql/buffer_eviction.sql` works a
/// table and indexes several times the pool (dirty pages evicted between
/// checkpoints, WAL flushed first); `sql/buffer_eviction_check.sql` shows
/// what stock shows, after the workload, after a crash and recovery (ours
/// SIGKILLed, stock stopped immediate), and with stock on our folder.
#[test]
fn buffer_eviction() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c.push_str("shared_buffers = 1MB\n");
        std::fs::write(&conf, c).unwrap();
        stop(&bin, s);
        restart(&bin, s, is_stock);
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while !stock.psql(&["-c", "select 1"]).contains("(1 row)") {
        assert!(Instant::now() < deadline, "stock did not restart");
        std::thread::sleep(Duration::from_millis(100));
    }
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "buffer_eviction.sql"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let io = ours.psql(&[
        "-tA",
        "-c",
        "select current_setting('shared_buffers'), evictions > 0, writes > 0, extends > 0 \
         from pg_stat_io where backend_type = 'client backend' \
         and object = 'relation' and context = 'normal'",
    ]);
    assert_eq!(io.trim(), "1MB|t|t|t");
    let check = |s: &Server| s.psql(&["-f", "buffer_eviction_check.sql"]);
    let want = check(&stock);
    assert!(
        want.contains("(5 rows)") && !want.contains("ERROR"),
        "{want}"
    );
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    // crash both, recover
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(stock.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    restart(&bin, &mut stock, true);
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ours.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let got = check(&ours);
    assert!(want == got, "after recovery: {}", first_diff(&want, &got));
    // P2-39: what ours replayed (every heap page changed after the
    // checkpoint, each with its full-page image) is several times the
    // 1MB pool it replayed through.
    let log = std::fs::read_to_string(ours.dir.join("ferro.log")).unwrap();
    let lsn = |key: &str| {
        let at = log.split(key).nth(1).unwrap_or_else(|| panic!("{log}"));
        let (hi, lo) = at
            .split_whitespace()
            .next()
            .unwrap()
            .split_once('/')
            .unwrap();
        u64::from_str_radix(hi, 16).unwrap() << 32 | u64::from_str_radix(lo, 16).unwrap()
    };
    let replayed = lsn("redo done at ") - lsn("redo starts at ");
    assert!(replayed > 4 << 20, "replayed {replayed} bytes\n{log}");
    assert!(want == check(&stock), "stock after recovery");
    // stock on our folder (checksums verified as it reads)
    stop(&bin, &mut stock);
    stock_on_our_folder(&bin, &mut ours);
    let got = check(&ours);
    assert!(want == got, "stock on ours: {}", first_diff(&want, &got));
}

/// `sql/vacuum.sql` (VACUUM, ANALYZE, tablespaces, P1-60) through
/// `difftest`, simple protocol: zero differences.
#[test]
fn vacuum() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/vacuum.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "vacuum.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 100, "{sum:?}");
}

/// P2-70: VACUUM (VERBOSE) and ANALYZE VERBOSE INFO reports match stock's
/// (plain, FREEZE, INDEX_CLEANUP off/on, ANALYZE, VACUUM ANALYZE) once the
/// timing, rate, usage and XID-age numbers are masked: page, tuple and
/// index counts stay.
#[test]
fn vacuum_verbose() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for s in [&mut stock, &mut ours] {
        let mut out = String::new();
        for sql in [
            "create table vv (a int primary key, b text) with (autovacuum_enabled = off)",
            "create index vv_b on vv (b)",
            "insert into vv select i, 'x' || i from generate_series(1, 2000) i",
            "delete from vv where a % 3 = 0",
            "vacuum (verbose) vv",
            "delete from vv where a % 5 = 0",
            "vacuum (verbose, freeze) vv",
            "delete from vv where a % 7 = 0",
            "vacuum (verbose, index_cleanup off) vv",
            "vacuum (verbose, index_cleanup on) vv",
            "analyze verbose vv",
            "vacuum (verbose, analyze) vv",
        ] {
            for l in s.psql(&["-c", sql]).lines() {
                let drop = [
                    "avg read rate",
                    "buffer usage",
                    "WAL usage",
                    "system usage",
                    "memory usage",
                ];
                if drop.iter().any(|p| l.starts_with(p)) {
                    continue;
                }
                let mut l = l.to_string();
                if l.starts_with("removable cutoff")
                    || l.starts_with("new relfrozenxid")
                    || l.starts_with("new relminmxid")
                {
                    l.truncate(l.find(':').unwrap());
                }
                if let Some(i) = l.find("pg_toast_") {
                    let end = l[i + 9..]
                        .find(|c: char| !c.is_ascii_digit())
                        .map_or(l.len(), |e| i + 9 + e);
                    l.replace_range(i + 9..end, "N");
                }
                out += &l;
                out += "\n";
            }
        }
        outs.push(out);
    }
    assert!(outs[0].contains("index scans: 1"), "{}", outs[0]);
    assert!(outs[0].contains("finished analyzing table"), "{}", outs[0]);
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// P2-14: `sql/prune_on_access.sql` (scans prune pages and set them
/// all-visible, HOT updates; row placement, sizes, HOT counts) through
/// `difftest`: zero differences.
#[test]
fn prune_on_access() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/prune_on_access.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "prune_on_access.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 60, "{sum:?}");
}

/// P2-4g: `sql/storage_near_pass_167.sql` (oversized btree pivots after
/// VACUUM FULL, the vacuum_truncate GUC, PROCESS_MAIN FALSE with FULL,
/// TOAST value IDs kept by a rewrite, FOR UPDATE of inheritance parents
/// with WHERE CURRENT OF) through `difftest`: zero differences.
#[test]
fn storage_near_pass_167() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/storage_near_pass_167.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "storage_near_pass_167.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 50, "{sum:?}");
}

/// VACUUM FULL / TRUNCATE in one session while another reads and writes
/// the same catalogs and table (P2-13): the reader never opens a dropped
/// relfilenode ("could not open file") and sees every row it wrote.
#[test]
fn vacuum_full_concurrent() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    let run = |s: &mut difftest::Session, sql: &str| {
        let o = s.run(sql, None, false, false);
        difftest::diff::render(&o, false, &Default::default()).join("\n")
    };
    let mut a = difftest::Session::connect(config(&ours)).unwrap();
    run(
        &mut a,
        "create table vfc (x int); create table vfc_t (x int)",
    );
    let done = std::sync::atomic::AtomicBool::new(false);
    let errs = std::thread::scope(|s| {
        let reader = s.spawn(|| {
            let mut b = difftest::Session::connect(config(&ours)).unwrap();
            let mut errs = Vec::new();
            let mut n = 0;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                n += 1;
                for sql in [
                    "insert into vfc values (1)",
                    "insert into vfc_t values (1)",
                    "create access method vfc_am type table handler heap_tableam_handler",
                    "select amname from pg_am where amname = 'vfc_am'",
                    "drop access method vfc_am",
                    "select count(*) > 5 from pg_am",
                    "select relname from pg_class where relname = 'vfc'",
                    "begin; select count(*) from vfc; select count(*) from pg_am; commit",
                    // a transaction with its own catalogs (did DDL) keeps
                    // reading relations others rewrite meanwhile
                    "begin",
                    "create table vfc_d (x int)",
                    "select count(*) > 5 from pg_am",
                    "select count(*) >= 0 from vfc",
                    "insert into vfc_t values (2)",
                    "rollback",
                ] {
                    let o = run(&mut b, sql);
                    if o.contains("ERROR") {
                        errs.push(format!("{sql}: {o}"));
                    }
                }
                let o = run(&mut b, "select count(*) from vfc");
                if !o.contains(&format!("{n}")) {
                    errs.push(format!("after {n} inserts: {o}"));
                }
            }
            errs
        });
        let mut errs = Vec::new();
        for _ in 0..40 {
            for sql in [
                "vacuum full pg_am",
                "vacuum full pg_class",
                "vacuum full vfc",
                "truncate vfc_t",
                "cluster pg_am using pg_am_oid_index",
            ] {
                let o = run(&mut a, sql);
                if o.contains("ERROR") {
                    errs.push(format!("{sql}: {o}"));
                }
            }
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        errs.extend(reader.join().unwrap());
        errs
    });
    assert!(errs.is_empty(), "{}", errs.join("\n"));
}

/// P1-375b: sessions whose catalogs are older than a TRUNCATE of `t` and
/// many file drops after it (a transaction that did DDL, REPEATABLE READ,
/// a prepared statement, a PL/pgSQL function's cached plan) read `t`
/// as stock does: the dropped-files set keeps what live catalogs need.
#[test]
fn stale_catalog_many_drops() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let mut outs = Vec::new();
    for s in [&stock, &ours] {
        let run = |s: &mut difftest::Session, sql: &str| {
            let o = s.run(sql, None, false, false);
            difftest::diff::render(&o, false, &Default::default()).join("\n")
        };
        let mut b = difftest::Session::connect(config(s)).unwrap();
        run(
            &mut b,
            "create table t (x int); insert into t values (1), (2);
             create table o (x int);
             create function f() returns bigint language plpgsql
               as $$ begin return (select sum(x) from t); end $$",
        );
        let mut a = Vec::new();
        for setup in [
            "begin; create table own (x int)",
            "begin isolation level repeatable read; select 1",
            "prepare p as select sum(x) from t; execute p",
            "select f()",
        ] {
            let mut s = difftest::Session::connect(config(s)).unwrap();
            let o = run(&mut s, setup);
            a.push((s, o));
        }
        let mut out = String::new();
        run(&mut b, "truncate t; insert into t values (7)");
        for _ in 0..100 {
            let o = run(&mut b, "truncate o");
            if o.contains("ERROR") {
                out += &o;
            }
        }
        for ((s, setup), read) in a.iter_mut().zip([
            "select sum(x) from t; commit",
            "select sum(x) from t; commit",
            "execute p",
            "select f()",
        ]) {
            out += &format!("{setup}\n{}\n", run(s, read));
        }
        outs.push(out);
    }
    assert_eq!(outs[0], outs[1]);
}

/// P2-73: VACUUM FULL and CLUSTER keep each row's xmin, the versions a
/// REPEATABLE READ snapshot taken before still sees (its view and its
/// "could not serialize" over a row updated since, through the rebuilt
/// update chain, a TOAST value two versions share), the new ctids and
/// frozen bits (pageinspect), and later VACUUMs find no xid before
/// relfrozenxid. Same replies as stock, and the same again after ours is
/// SIGKILLed and recovers (the new files are logged as page images).
#[test]
fn rewrite_keeps_headers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let same_xmin = "select count(*) filter (where t.xmin::text = s.x), count(*) \
                     from rw t join rw_saved s using (id)";
    let pages = "select lp, t_ctid, t_infomask & 768 = 768 as frozen, \
                 t_infomask & 2048 <> 0 as xmax_invalid \
                 from heap_page_items(get_raw_page('rw', 0)) order by lp";
    let view = "select id, left(v, 8), length(v), ctid from rw order by id";
    let steps: &[(usize, Lk)] = &[
        (0, Run("create extension pageinspect")),
        (
            0,
            Run("create table rw (id int primary key, v text) with (autovacuum_enabled = off)"),
        ),
        (
            0,
            Run("insert into rw select g, 'v' || g from generate_series(1, 8) g"),
        ),
        (0, Run("update rw set v = 'u2' where id = 2")),
        (0, Run("delete from rw where id = 8")),
        (
            0,
            Run("insert into rw select 10, string_agg(md5(g::text), '') \
                 from generate_series(1, 300) g"),
        ),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select 1")),
        (0, Run("update rw set v = 'u3' where id = 3")),
        (0, Run("update rw set v = 'u3b' where id = 3")),
        (0, Run("delete from rw where id = 4")),
        (0, Run("insert into rw values (9, 'v9')")),
        (0, Run("update rw set id = 11 where id = 10")),
        (
            0,
            Run("create table rw_saved as select id, xmin::text as x from rw"),
        ),
        (0, Run("vacuum full rw")),
        (0, Run(same_xmin)),
        (0, Run(view)),
        (0, Run(pages)),
        (1, Run(view)),
        (1, Run("update rw set v = 's1' where id = 3")),
        (1, Run("rollback")),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select 1")),
        (0, Run("update rw set v = 'u5' where id = 5")),
        (0, Run("cluster rw using rw_pkey")),
        (0, Run(same_xmin)),
        (0, Run(view)),
        (0, Run(pages)),
        (1, Run(view)),
        (1, Run("update rw set v = 's5' where id = 5")),
        (1, Run("rollback")),
        (0, Run("vacuum full rw")),
        (0, Run(same_xmin)),
        (0, Run(pages)),
        (0, Run("vacuum freeze rw")),
        (0, Run("vacuum full pg_class")),
        (0, Run("select count(*) from rw")),
    ];
    let (stock, mut ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter()
            .filter(|l| l.contains("could not serialize"))
            .count()
            == 2,
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    restart(&bin, &mut ours, false);
    let check = [same_xmin, view, pages].map(|q| format!("{q};\n")).concat();
    let (want, got) = (
        psql_sql(&stock, "rw.sql", &check),
        psql_sql(&ours, "rw.sql", &check),
    );
    assert!(!got.contains("ERROR") && got.contains("(0,1)"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P9-19: REPACK (CONCURRENTLY): the copy (heap and index order, every
/// row with the REPACK's xmin, indexes intact, a new relfilenode, no slot
/// left); changes another session makes while REPACK waits for its
/// AccessExclusiveLock (insert, update, key change, delete, TOAST values
/// new / unchanged / replaced, a rolled back subtransaction) end up in the
/// new table, and an insert queued behind the lock goes to it; the error
/// cases. Same replies as stock. Then ours is SIGKILLed while REPACK waits
/// for its lock: after recovery the table is as before, with no slot.
#[test]
fn repack_concurrently() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let checks: &[&'static str] = &[
        "select (select relfilenode from rp_saved) <> relfilenode from pg_class where relname = 'rp'",
        "select bt_index_check('rp_pkey', true), bt_index_check('rp_w', true)",
        "select count(*) from pg_replication_slots",
        "select relpages > 0, reltuples from pg_class where relname = 'rp'",
    ];
    let mut steps: Vec<(usize, Lk)> = vec![
        (0, Run("create extension amcheck")),
        (
            0,
            Run(
                "create table rp (id int primary key, v text, w int) with (autovacuum_enabled = off)",
            ),
        ),
        (0, Run("create index rp_w on rp (w)")),
        (
            0,
            Run("insert into rp select g, 'v' || g, g % 7 from generate_series(1, 300) g"),
        ),
        (
            0,
            Run(
                "update rp set v = (select string_agg(md5(g::text), '') from generate_series(1, 300) g) \
                 where id in (10, 20)",
            ),
        ),
        (0, Run("delete from rp where id % 5 = 0 and id > 100")),
        (0, Run("update rp set w = w + 100 where id % 11 = 0")),
        (
            0,
            Run("create table rp_saved as select relfilenode from pg_class where relname = 'rp'"),
        ),
        (0, Run("repack (concurrently) rp")),
        (
            0,
            Run("select count(distinct xmin::text), count(*) from rp"),
        ),
        (
            0,
            Run("select string_agg(id::text, ',' order by ctid) from rp"),
        ),
    ];
    steps.extend(checks.iter().map(|&q| (0, Run(q))));
    steps.extend([
        (0, Run("repack (concurrently) rp using index rp_w")),
        (
            0,
            Run("select string_agg(w::text, ',' order by ctid) from rp"),
        ),
        (
            0,
            Run("select indisclustered from pg_index where indexrelid = 'rp_w'::regclass"),
        ),
        (0, Run("truncate rp_saved")),
        (
            0,
            Run("insert into rp_saved select relfilenode from pg_class where relname = 'rp'"),
        ),
        // changes while REPACK waits for its AccessExclusiveLock
        (1, Run("begin")),
        (1, Run("select count(*) from rp")),
        (0, Blocks("repack (concurrently) rp")),
        (1, Run("insert into rp values (1001, 'new', 1)")),
        (1, Run("update rp set v = 'upd' where id = 2")),
        (1, Run("update rp set id = 2003 where id = 3")),
        (1, Run("delete from rp where id = 6")),
        (1, Run("update rp set w = 55 where id = 10")),
        (
            1,
            Run(
                "insert into rp select 1002, string_agg(md5(g::text), ''), 2 \
                 from generate_series(1, 300) g",
            ),
        ),
        (1, Run("update rp set v = 'small' where id = 20")),
        (1, Run("savepoint s")),
        (1, Run("insert into rp values (1003, 'rolled back', 3)")),
        (1, Run("rollback to s")),
        (2, Blocks("insert into rp values (3003, 'late', 3)")),
        (0, Pending),
        (1, Run("commit")),
        (0, Await),
        (2, Await),
        (
            0,
            Run("select id, left(v, 10), length(v), w from rp order by id"),
        ),
        (0, Run("set enable_seqscan = off")),
        (
            0,
            Run("select id, w, length(v) from rp where w in (2, 55) order by id"),
        ),
        (
            0,
            Run("select id, v from rp where id in (2003, 3, 6, 3003)"),
        ),
        (0, Run("reset enable_seqscan")),
    ]);
    steps.extend(checks.iter().map(|&q| (0, Run(q))));
    steps.extend([
        // the plain command keeps the xmins
        (0, Run("repack (analyze) rp using index rp_pkey")),
        (
            0,
            Run("select string_agg(id::text, ',' order by ctid), count(distinct xmin::text) from rp"),
        ),
        (
            0,
            Run("select bt_index_check('rp_pkey', true), bt_index_check('rp_w', true)"),
        ),
        // error cases
        (0, Run("begin")),
        (0, Run("repack (concurrently) rp")),
        (0, Run("rollback")),
        (0, Run("repack (concurrently)")),
        (0, Run("repack (concurrently) pg_class")),
        (
            0,
            Run("create table rp_part (a int) partition by range (a)"),
        ),
        (0, Run("repack (concurrently) rp_part")),
        (0, Run("create table rp_nokey (a int)")),
        (0, Run("repack (concurrently) rp_nokey")),
        (0, Run("alter table rp_nokey replica identity full")),
        (0, Run("repack (concurrently) rp_nokey")),
        (0, Run("create temp table rp_temp (a int primary key)")),
        (0, Run("repack (concurrently) rp_temp")),
        (0, Run("create materialized view rp_mv as select 1 as a")),
        (0, Run("repack (concurrently) rp_mv")),
        (0, Run("cluster (concurrently) rp")),
        (
            0,
            Run("select pg_create_logical_replication_slot('s_repack', 'pgrepack')"),
        ),
        (0, Run("select count(*) from pg_replication_slots")),
    ]);
    let (stock, mut ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 3, &steps), lock_steps(&ours, 3, &steps));
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
    assert!(
        a.iter().any(|l| l.starts_with("row: \"2003\""))
            && a.iter().any(|l| l.starts_with("row: \"3003\""))
            && !a.iter().any(|l| l.starts_with("row: \"1003\"")),
        "{}",
        a.join("\n")
    );
    // SIGKILL while REPACK waits for its lock (copy and indexes done)
    let before = "select count(*), sum(id), sum(length(v)), sum(w) from rp;\n\
                  select relfilenode from pg_class where relname = 'rp';\n";
    let want = psql_sql(&ours, "rp.sql", before);
    let mut holder = difftest::Session::connect(config(&ours)).unwrap();
    holder.run("begin", None, false, false);
    holder.run("select count(*) from rp", None, false, false);
    let cfg = config(&ours);
    let repack = std::thread::spawn(move || {
        let mut s = difftest::Session::connect(cfg).unwrap();
        s.run("repack (concurrently) rp", None, false, false);
    });
    std::thread::sleep(Duration::from_millis(1000));
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    drop(holder);
    repack.join().unwrap();
    restart(&bin, &mut ours, false);
    let got = psql_sql(&ours, "rp.sql", before);
    assert!(want == got, "{}", first_diff(&want, &got));
    let after = psql_sql(
        &ours,
        "rp2.sql",
        "select count(*) from pg_replication_slots;\n\
         select bt_index_check('rp_pkey', true), bt_index_check('rp_w', true);\n\
         repack (concurrently) rp;\n\
         select count(*) from pg_replication_slots;\n",
    );
    assert!(!after.contains("ERROR"), "{after}");
    assert_eq!(after.matches(" 0\n").count(), 2, "{after}");
}

/// P9-30: REPACK (CONCURRENTLY) waiting for a transaction to end (for
/// its decoding snapshot) while that transaction waits for REPACK's
/// ShareUpdateExclusiveLock: the deadlock detector ends REPACK with
/// stock's error (stock's decoding worker is in REPACK's lock group), the
/// other goes ahead, no slot is left. Same replies as stock (pids masked).
#[test]
fn repack_concurrently_deadlock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table rpd (id int primary key, v text)")),
        (
            0,
            Run("insert into rpd select g, 'v' from generate_series(1, 50) g"),
        ),
        // REPACK (default deadlock_timeout, like stock's worker) checks first
        (1, Run("set deadlock_timeout = '10s'")),
        (1, Run("begin")),
        (1, Run("insert into rpd values (1000, 'a')")),
        (0, Blocks("repack (concurrently) rpd")),
        (1, Blocks("lock table rpd in share mode")),
        (0, Await),
        (1, Await),
        (1, Run("commit")),
        (0, Run("select count(*) from pg_replication_slots")),
        (0, Run("repack (concurrently) rpd")),
        (0, Run("select count(*) from rpd")),
    ];
    let mask = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .map(|l| match l.strip_prefix("  detail: ") {
                Some(d) => format!("  detail: {}", d.replace(|c: char| c.is_ascii_digit(), "")),
                None => l,
            })
            .collect()
    };
    let (stock, ours) = both(&bin);
    let (a, b) = (
        mask(lock_steps(&stock, 2, steps)),
        mask(lock_steps(&ours, 2, steps)),
    );
    assert!(
        a.iter().any(|l| l.contains("deadlock detected")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P9-30: REPACK (CONCURRENTLY) of a table that gets ~50MB of changes
/// in one transaction while REPACK waits for its lock: the decoded
/// changes spill to the temporary slot's folder past
/// logical_decoding_work_mem, so our server grows by far less than that;
/// the table has every change, and no slot or spill file is left.
#[test]
fn repack_concurrently_spills() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    stop(&bin, &mut ours);
    let conf = ours.dir.join("data/postgresql.conf");
    let mut c = std::fs::read_to_string(&conf).unwrap();
    c += "shared_buffers = 16MB\nlogical_decoding_work_mem = 1MB\n";
    std::fs::write(&conf, c).unwrap();
    restart(&bin, &mut ours, false);
    let pid = ours.child.as_ref().unwrap().id();
    let rss = || {
        let o = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
    };
    let run = |s: &mut difftest::Session, sql: &str| {
        let o = s.run(sql, None, false, false);
        difftest::diff::render(&o, false, &Default::default()).join("\n")
    };
    let mut s0 = difftest::Session::connect(config(&ours)).unwrap();
    let mut s1 = difftest::Session::connect(config(&ours)).unwrap();
    run(
        &mut s0,
        "create table rps (id int primary key, v text) with (autovacuum_enabled = off)",
    );
    run(
        &mut s0,
        "insert into rps select g, 'v' || g from generate_series(1, 1000) g",
    );
    run(&mut s1, "begin");
    run(&mut s1, "select count(*) from rps");
    let cfg = difftest::client::Config {
        timeout: Some(Duration::from_secs(300)),
        ..config(&ours)
    };
    let repack = std::thread::spawn(move || {
        let mut s = difftest::Session::connect(cfg).unwrap();
        let o = s.run("repack (concurrently) rps", None, false, false);
        difftest::diff::render(&o, false, &Default::default()).join("\n")
    });
    // REPACK has its slot and is waiting for s1's transaction (its changes
    // get decoded and spilled); on a loaded machine a fixed sleep let s1's inserts come
    // first, and the table was bulk-copied instead
    let deadline = Instant::now() + Duration::from_secs(60);
    while !run(&mut s0, "select count(*) > 0 from pg_replication_slots").contains("\"t\"") {
        assert!(Instant::now() < deadline, "REPACK never got its slot");
        std::thread::sleep(Duration::from_millis(50));
    }
    // its snapshot record follows the slot
    std::thread::sleep(Duration::from_millis(300));
    run(
        &mut s1,
        "insert into rps select g, repeat(md5(g::text), 32) from generate_series(1001, 50000) g",
    );
    run(&mut s1, "update rps set v = 'u' || id where id % 3 = 0");
    run(&mut s1, "delete from rps where id % 5 = 0");
    let check =
        "select count(*), sum(id), sum(length(v)), md5(string_agg(v, ',' order by id)) from rps";
    let want = run(&mut s1, check);
    let base = rss();
    let stop_ = std::sync::atomic::AtomicBool::new(false);
    let (peak, got) = std::thread::scope(|sc| {
        let h = sc.spawn(|| {
            let mut peak = 0;
            while !stop_.load(std::sync::atomic::Ordering::Relaxed) {
                peak = peak.max(rss());
                std::thread::sleep(Duration::from_millis(50));
            }
            peak
        });
        run(&mut s1, "commit");
        let got = repack.join().unwrap();
        stop_.store(true, std::sync::atomic::Ordering::Relaxed);
        (h.join().unwrap(), got)
    });
    assert!(!got.contains("error"), "{got}");
    assert_eq!(run(&mut s0, check), want.replace("in transaction", "idle"));
    let after = run(
        &mut s0,
        "select count(*) from pg_replication_slots union all \
         select count(*) from pg_ls_dir('pg_replslot') d where d like 'pg_repack%'",
    );
    assert_eq!(after.matches("row: \"0\"").count(), 2, "{after}");
    let grew = peak.saturating_sub(base);
    assert!(grew < 24 * 1024, "server grew by {grew} kB during REPACK");
}

/// P9-30: REPACK / CLUSTER / VACUUM FULL (VERBOSE) INFO lines (scan
/// kind, removable / nonremovable counts); pg_stat_progress_repack and
/// pg_stat_progress_cluster while REPACK (CONCURRENTLY) waits for its
/// final lock (phase catch-up, counts, index rebuilds), gone after;
/// pg_stat_get_progress_info('cluster') refused like stock. Same replies
/// as stock.
#[test]
fn repack_progress() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let progress = "select relid::regclass, command, phase, repack_index_relid::regclass, \
                    heap_tuples_scanned, heap_tuples_inserted, heap_tuples_updated, \
                    heap_tuples_deleted, heap_blks_total, heap_blks_scanned, \
                    index_rebuild_count, datname from pg_stat_progress_repack";
    let steps: &[(usize, Lk)] = &[
        (
            0,
            Run("create table rpp (id int primary key, v text) with (autovacuum_enabled = off)"),
        ),
        (0, Run("create index rpp_v on rpp (v)")),
        (
            0,
            Run("insert into rpp select g, 'v' || g from generate_series(1, 500) g"),
        ),
        (0, Run("delete from rpp where id % 4 = 0")),
        (0, Run("repack (verbose) rpp")),
        // (plain: whether stock scans the index or sorts is its cost model's call)
        (0, Run("repack rpp using index rpp_pkey")),
        (0, Run("set enable_indexscan = off")),
        (0, Run("cluster (verbose) rpp")),
        (0, Run("reset enable_indexscan")),
        (0, Run("vacuum (full, verbose) rpp")),
        (0, Run("select pg_stat_get_progress_info('cluster')")),
        (0, Run(progress)),
        (1, Run("begin")),
        (1, Run("select count(*) from rpp")),
        (0, Blocks("repack (verbose, concurrently) rpp")),
        (2, RunUntil(progress, "catch-up")),
        (
            2,
            Run(
                "select relid::regclass, command, phase, cluster_index_relid::regclass, \
                 heap_tuples_scanned, heap_tuples_written, heap_blks_total, \
                 heap_blks_scanned, index_rebuild_count from pg_stat_progress_cluster",
            ),
        ),
        (1, Run("insert into rpp values (1000, 'n')")),
        (1, Run("update rpp set v = 'u' where id = 1")),
        (1, Run("delete from rpp where id = 2")),
        (1, Run("commit")),
        (0, Await),
        (2, Run(progress)),
        (0, Run("select count(*), sum(id) from rpp")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 3, steps), lock_steps(&ours, 3, steps));
    assert!(a.iter().any(|l| l.contains("catch-up")), "{}", a.join("\n"));
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P9-30: REPACK (CONCURRENTLY)'s slots come from
/// max_repack_replication_slots, not max_replication_slots (0 here):
/// REPACK works, a second one at once finds them all in use, and with
/// none REPACK is refused; lock_timeout ends its wait for a transaction.
/// Errors carry stock's "REPACK decoding worker" context. Same replies as
/// stock (digits of details and contexts masked).
#[test]
fn repack_concurrently_slots() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let (mut stock, mut ours) = both(&bin);
    let set = |s: &mut Server, is_stock: bool, extra: &str| {
        stop(&bin, s);
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += extra;
        std::fs::write(&conf, c).unwrap();
        restart(&bin, s, is_stock);
    };
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        set(
            s,
            is_stock,
            "max_replication_slots = 0\nmax_repack_replication_slots = 1\n",
        );
    }
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table rs1 (id int primary key)")),
        (0, Run("create table rs2 (id int primary key)")),
        (0, Run("repack (concurrently) rs1")),
        (
            0,
            Run("select pg_create_logical_replication_slot('x', 'test_decoding')"),
        ),
        // lock_timeout while waiting for a transaction
        (1, Run("begin")),
        (1, Run("insert into rs1 values (1)")),
        (0, Run("set lock_timeout = '200ms'")),
        (0, Run("repack (concurrently) rs1")),
        (0, Run("reset lock_timeout")),
        (1, Run("commit")),
        // the one repack slot is taken
        (1, Run("begin")),
        (1, Run("select count(*) from rs1")),
        (0, Blocks("repack (concurrently) rs1")),
        (2, Run("repack (concurrently) rs2")),
        (
            2,
            Run(
                // (stock's is named after its worker's pid)
                "select slot_type, plugin, temporary, slot_name like 'pg_repack_%' \
                 from pg_replication_slots",
            ),
        ),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select count(*) from pg_replication_slots")),
    ];
    let mask = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .map(|l| {
                if l.starts_with("  detail: ") || l.starts_with("  context: ") {
                    l.replace(|c: char| c.is_ascii_digit(), "")
                } else {
                    l
                }
            })
            .collect()
    };
    let (a, b) = (
        mask(lock_steps(&stock, 3, steps)),
        mask(lock_steps(&ours, 3, steps)),
    );
    assert!(
        a.iter()
            .any(|l| l.contains("all replication slots are in use")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
    let none = "repack (concurrently) rs1;\nselect count(*) from pg_replication_slots;\n";
    let mut out = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        set(s, is_stock, "max_repack_replication_slots = 0\n");
        out.push(psql_sql(s, "none.sql", none));
    }
    assert!(
        out[0].contains("max_repack_replication_slots"),
        "{}",
        out[0]
    );
    assert!(out[0] == out[1], "{}", first_diff(&out[0], &out[1]));
}

/// `sql/reloptions_toast.sql` (P1-173: `toast.` reloptions, VACUUM leftovers)
/// through `difftest`: zero differences.
#[test]
fn reloptions_toast() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/reloptions_toast.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "reloptions_toast.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 35, "{sum:?}");
}

/// `sql/aggregates.sql` through `difftest`, simple and extended protocol,
/// each on fresh folders: zero differences.
#[test]
fn aggregates() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/aggregates.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "aggregates.sql", &opts, &mut out).unwrap();
        assert!(sum.statements >= 80, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/numeric_cols.sql` (numeric columns, P1-27) through `difftest`,
/// simple and extended protocol (out-of-range literals fail at Parse here, at Execute in
/// stock, until constant folding moves to the planner): zero differences.
#[test]
fn numeric_cols() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/numeric_cols.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "numeric_cols.sql", &opts, &mut out)
            .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 60, "{sum:?}");
    }
}

/// `sql/datetime.sql` (P1-38: date/time types under DateStyle,
/// IntervalStyle and TimeZone settings) through `difftest`, simple and
/// extended protocol, each on fresh folders: zero differences.
#[test]
fn datetime() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/datetime.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "datetime.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// Date/time values through the binary result format (`to_binary`),
/// compared to stock as hex.
#[test]
fn datetime_binary() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/datetime_binary.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let opts = difftest::Options {
        binary: true,
        ..Default::default()
    };
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "datetime_binary.sql",
        &opts,
        &mut out,
    )
    .unwrap();
    assert!(sum.statements >= 4, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/functions.sql` (set-returning, variadic and session functions)
/// through `difftest`, simple and extended protocol, each on fresh
/// folders: zero differences.
#[test]
fn functions() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/functions.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "functions.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 60, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/builtins_145.sql` (P1-182: pg_config, hba/ident views, wait events,
/// settings flags, tablespace location, cross-type timestamp comparisons
/// under ANY, record_send); both protocols.
#[test]
fn builtins_145() {
    difftest_file("builtins_145.sql", include_str!("sql/builtins_145.sql"), 15);
}

/// `sql/builtin_fns.sql` (P1-148: parse_ident, gamma/erf, random ranges,
/// normalize, encoding conversions, file reads) through `difftest`, simple
/// and extended protocol, each on fresh folders: zero differences.
#[test]
fn builtin_fns() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/builtin_fns.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "builtin_fns.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 35, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/arrays.sql` (P1-20) through `difftest`, simple and extended
/// protocol, each on fresh folders: zero differences.
#[test]
fn arrays() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/arrays.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "arrays.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/typecmds.sql` (P1-46, P1-62: range and multirange types, CREATE
/// TYPE for enum, range, composite and shell types, ALTER TYPE ... VALUE,
/// DROP TYPE) through `difftest`, simple and extended protocol, each on
/// fresh folders: zero differences.
#[test]
fn typecmds() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/typecmds.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "typecmds.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/utility_more.sql` (P1-124: ALTER TYPE, DROP CAST, DROP/ALTER
/// AGGREGATE, ALTER INDEX RENAME, CREATE/ALTER/DROP LANGUAGE, CREATE/DROP
/// ACCESS METHOD, SECURITY LABEL) through `difftest`, simple and extended
/// protocol, each on fresh folders: zero differences.
#[test]
fn utility_more() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/utility_more.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "utility_more.sql", &opts, &mut out)
            .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 150, "{sum:?}");
    }
}

/// `sql/domain.sql` (P1-91: CREATE/ALTER/DROP DOMAIN and domain constraint
/// enforcement, COPY into domains) through `difftest`, simple and extended protocol: zero differences.
#[test]
fn domain() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/domain.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "domain.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 200, "{sum:?}");
    }
}

/// `sql/uuid.sql` (P1-87: uuidv4/uuidv7 with the session's monotonic clock,
/// `uuid_extract_*`; random values are only compared through counts,
/// versions and ordering) through `difftest`, simple protocol (EXPLAIN's
/// extended-protocol description differs): zero differences.
#[test]
fn uuid() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/uuid.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "uuid.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 50, "{sum:?}");
}

/// `sql/schemas.sql` (P1-78: CREATE/ALTER/DROP SCHEMA, COMMENT ON) through
/// `difftest`, simple and extended protocol, each on fresh folders: zero
/// differences.
#[test]
fn schemas() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/schemas.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "schemas.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/schema_search_path.sql` (P1-351): CREATE SCHEMA elements see the new
/// schema first in search_path, restored afterwards and after an error.
#[test]
fn schema_search_path() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/schema_search_path.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "schema_search_path.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 10, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/cascade.sql` (P1-117: DROP ... CASCADE notices) through
/// `difftest`, simple and extended protocol, each on fresh folders: zero
/// differences.
#[test]
fn cascade() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/cascade.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "cascade.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 3, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/correctness_126.sql` (P1-155: correctness bugs) through
/// `difftest`, simple and extended protocol, each on fresh folders: zero
/// differences.
#[test]
fn correctness_126() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/correctness_126.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "correctness_126.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 3, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/stats_ddl.sql` (P1-115: CREATE/ALTER/DROP STATISTICS) through
/// `difftest`, simple and extended protocol, each on fresh folders: zero
/// differences.
#[test]
fn stats_ddl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/stats_ddl.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "stats_ddl.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/ext_stats_build.sql` (P1-170: ANALYZE's pg_statistic_ext_data rows through
/// pg_stats_ext, pg_stats_ext_exprs and pg_mcv_list_items) through `difftest`:
/// zero differences.
#[test]
fn ext_stats_build() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/ext_stats_build.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "ext_stats_build.sql",
        &Default::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 15, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/extstats_estimates.sql` (P1-236: extended statistics in row
/// estimates: dependencies, MCV lists, ndistinct, expressions).
#[test]
fn extstats_estimates() {
    difftest_file(
        "extstats_estimates.sql",
        include_str!("sql/extstats_estimates.sql"),
        40,
    );
}

/// `sql/extstats_inherit.sql` (P1-271: appendrel parents' inherited
/// statistics, virtual generated columns in statistics expressions, array
/// element statistics, outer-join clause order, partitionwise memoize).
#[test]
fn extstats_inherit() {
    difftest_file(
        "extstats_inherit.sql",
        include_str!("sql/extstats_inherit.sql"),
        60,
    );
}

/// `sql/stats_import.sql` (P1-115: upstream's stats_import.sql, the
/// statements that don't need a real ANALYZE) through `difftest`, simple
/// and extended protocol, each on fresh folders: zero differences.
#[test]
fn stats_import() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/stats_import.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "stats_import.sql", &opts, &mut out)
            .unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/stats_psql.sql` (P1-115: psql's `\d` "Statistics objects:" section
/// and `\dX`) through psql on fresh stock and ferrogres folders: identical
/// output.
#[test]
fn stats_psql() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "stats_psql.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "stats_psql.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("Statistics objects:"), "stock:\n{a}");
    assert!(a == b, "stats_psql.sql: {}", first_diff(&a, &b));
}

/// `sql/subqueries.sql` (P1-18: DISTINCT, set operations, sublinks,
/// LATERAL, WITH) through `difftest`, simple and extended protocol, each
/// on fresh folders: zero differences.
#[test]
fn subqueries() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/subqueries.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "subqueries.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/functions_ddl.sql` (P1-50: CREATE/ALTER/DROP FUNCTION, CALL, SQL
/// function execution) through `difftest`, simple and extended protocol,
/// each on fresh folders: zero differences.
#[test]
fn functions_ddl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/functions_ddl.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "functions_ddl.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-206: `sql/srf_inline.sql` (set-returning SQL functions in FROM
/// inlined as subqueries, and the cases stock keeps as calls; DISTINCT
/// with keys fixed by the WHERE clause) through `difftest`: zero
/// differences.
#[test]
fn srf_inline() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/srf_inline.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "srf_inline.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements >= 80, "{sum:?}");
}

/// P1-209: `sql/sqlbody_int2vector.sql` (BEGIN ATOMIC INSERT ... SELECT and column
/// lists, RETURN in bodies, body dependencies, int2vector[] from ARRAY(subquery))
/// through `difftest`: zero differences.
#[test]
fn sqlbody_int2vector() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/sqlbody_int2vector.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "sqlbody_int2vector.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 20, "{sum:?}");
}

/// `sql/roles.sql` (P1-51: roles, membership, GRANT/REVOKE, SET ROLE,
/// permission checks, `has_*_privilege`) through `difftest`, simple and
/// extended protocol, each on fresh folders: zero differences.
#[test]
fn roles() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/roles.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "roles.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 75, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/password_storage.sql` (P1-204: SCRAM/MD5 password storage, rename,
/// empty-password rules) through `difftest`: zero differences.
#[test]
fn password_storage() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/password_storage.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let opts = difftest::Options::default();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "password_storage.sql",
        &opts,
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 20, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// Our server on `s`'s folder without the harness flag (every other test
/// passes `ferrogres.allow_classical_crypto=on`); `flag` adds it back.
fn strict_cmd(s: &Server, flag: bool) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrogres"));
    c.arg("-D")
        .arg(s.dir.join("data"))
        .args(["-p", &s.port.to_string(), "-c", "listen_addresses=", "-k"])
        .arg(&s.dir);
    if flag {
        c.args(["-c", "ferrogres.allow_classical_crypto=on"]);
    }
    c
}

/// Starts [`strict_cmd`] and waits for its socket; the server's stderr file.
fn start_strict(s: &mut Server, flag: bool) -> PathBuf {
    let log = s.dir.join("strict.log");
    let _ = std::fs::remove_file(&log);
    let _ = std::fs::remove_file(s.socket());
    let f = std::fs::File::create(&log).unwrap();
    s.child = Some(strict_cmd(s, flag).stderr(f).spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(30);
    while !s.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    log
}

/// A strict (flag off) start must fail; its stderr.
fn refused_start(s: &Server) -> String {
    let out = strict_cmd(s, false).output().unwrap();
    assert!(!out.status.success());
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// P9-21: `password_encryption = md5` in postgresql.conf stops a default
/// server (FATAL naming file and line and the flag); with
/// `ferrogres.allow_classical_crypto` it starts and logs a WARNING.
#[test]
fn classical_crypto_config_refused() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    stop(&bin, &mut s);
    let conf = s.dir.join("data/postgresql.conf");
    let text = std::fs::read_to_string(&conf).unwrap();
    let line = text.lines().count() + 1;
    std::fs::write(&conf, text + "password_encryption = md5\n").unwrap();
    let err = refused_start(&s);
    assert!(
        err.contains("FATAL:  classical (not post-quantum safe)"),
        "{err}"
    );
    assert!(
        err.contains(&format!("postgresql.conf\" line {line}")),
        "{err}"
    );
    assert!(
        err.contains("HINT:") && err.contains("ferrogres.allow_classical_crypto"),
        "{err}"
    );
    let log = start_strict(&mut s, true);
    let err = std::fs::read_to_string(log).unwrap();
    assert!(
        err.contains("WARNING:  classical cryptography is configured: password_encryption = md5"),
        "{err}"
    );
    assert!(
        s.psql(&["-At", "-c", "show password_encryption"])
            .contains("md5")
    );
}

/// P9-2 (plan.md "Post-quantum only", Q11): an md5 pg_hba.conf line, or a
/// cleartext `password` line outside hostssl, stops a default server
/// (FATAL with file and line, HINT naming the flag) and is refused at
/// reload (old rules kept); with ferrogres.allow_classical_crypto both
/// work.
#[test]
fn classical_crypto_hba_lines() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let out = s.psql(&["-c", "create role scram_role login password 'pass'"]);
    assert!(out.contains("CREATE ROLE"), "{out}");
    stop(&bin, &mut s);
    let hba = s.dir.join("data/pg_hba.conf");
    let trust = "local all postgres trust\n";
    std::fs::write(
        &hba,
        format!("{trust}local all scram_role md5\nlocal all all password\n"),
    )
    .unwrap();
    let err = refused_start(&s);
    assert!(
        err.contains("FATAL:  classical (not post-quantum safe)"),
        "{err}"
    );
    assert!(
        err.contains("md5 authentication in \"") && err.contains("pg_hba.conf\" line 2"),
        "{err}"
    );
    assert!(
        err.contains("password authentication without TLS") && err.contains("line 3"),
        "{err}"
    );
    assert!(err.contains("ferrogres.allow_classical_crypto"), "{err}");
    // with the flag: an md5 line does SCRAM for a SCRAM secret
    let log = start_strict(&mut s, true);
    let login = |s: &Server| {
        let o = Command::new(bin.join("psql"))
            .args(["-X", "-At", "-h"])
            .arg(&s.dir)
            .args([
                "-p",
                &s.port.to_string(),
                "-U",
                "scram_role",
                "-d",
                "postgres",
            ])
            .args(["-c", "select current_user"])
            .env("PGPASSWORD", "pass")
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
    };
    assert_eq!(login(&s), "scram_role\n");
    let t = std::fs::read_to_string(&log).unwrap();
    assert!(
        t.contains("WARNING:  classical cryptography is configured: md5"),
        "{t}"
    );
    stop(&bin, &mut s);
    // without the flag, a reload that adds an md5 line is refused
    std::fs::write(&hba, format!("{trust}local all scram_role scram-sha-256\n")).unwrap();
    let log = start_strict(&mut s, false);
    assert_eq!(login(&s), "scram_role\n");
    std::fs::write(
        &hba,
        format!("{trust}local all scram_role md5\nlocal all all reject\n"),
    )
    .unwrap();
    s.psql(&["-c", "select pg_reload_conf()"]);
    let t = wait_log(&log, "was not reloaded", 10);
    assert!(
        t.contains("classical (not post-quantum safe)")
            && t.contains("pg_hba.conf was not reloaded"),
        "{t}"
    );
    assert_eq!(login(&s), "scram_role\n");
    stop(&bin, &mut s);
}

/// P9-21: a data dir with an md5-password role refuses to start without
/// the flag and starts with it; at runtime, without the flag, md5 can't be
/// chosen or stored (SET, set_config, ALTER SYSTEM, CREATE/ALTER ROLE).
#[test]
fn classical_crypto_runtime() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let out = s.psql(&[
        "-c",
        "create role md5r password 'md5cd3578025fe2c3d7ed1b9a9b26238b70'",
    ]);
    assert!(out.contains("CREATE ROLE"), "{out}");
    stop(&bin, &mut s);
    let err = refused_start(&s);
    assert!(
        err.contains("role \"md5r\" has an md5 password hash"),
        "{err}"
    );
    assert!(err.contains("ferrogres.allow_classical_crypto"), "{err}");
    let log = start_strict(&mut s, true);
    let err = std::fs::read_to_string(log).unwrap();
    assert!(
        err.contains("WARNING:  classical cryptography is configured: role \"md5r\""),
        "{err}"
    );
    let out = s.psql(&["-c", "drop role md5r"]);
    assert!(out.contains("DROP ROLE"), "{out}");
    stop(&bin, &mut s);
    // clean folder, no flag: starts, and md5 is refused at runtime
    start_strict(&mut s, false);
    for sql in [
        "set password_encryption = 'md5'",
        "select set_config('password_encryption', 'md5', false)",
        "alter system set password_encryption = 'md5'",
        "create role r2 password 'md5cd3578025fe2c3d7ed1b9a9b26238b70'",
        "create role r3 password 'x'; alter role r3 password 'md5cd3578025fe2c3d7ed1b9a9b26238b70'",
    ] {
        let out = s.psql(&["-c", sql]);
        assert!(out.contains("ERROR:"), "{sql}: {out}");
        assert!(
            out.contains("ferrogres.allow_classical_crypto"),
            "{sql}: {out}"
        );
    }
    let out = s.psql(&[
        "-c",
        "set password_encryption = 'scram-sha-256'",
        "-c",
        "create role ok password 'x'",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
}

/// `sql/plpgsql.sql` (P1-55: DO, PL/pgSQL functions and procedures)
/// through `difftest`, simple and extended protocol: zero differences.
#[test]
fn plpgsql() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/plpgsql.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "plpgsql.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 60, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/plpgsql_ddl_lookup.sql` (P1-368: DDL then lookup by name in one
/// function, simple and extended protocol): zero differences.
#[test]
fn plpgsql_ddl_lookup() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/plpgsql_ddl_lookup.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "plpgsql_ddl_lookup.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 15, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/plpgsql_privs_179.sql` (P1-216: security-restricted maintenance
/// operations, MAINTAIN checks, error detail column visibility, plpgsql
/// polymorphic ranges and transition tables) through `difftest`, simple and
/// extended protocol: zero differences.
#[test]
fn plpgsql_privs_179() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/plpgsql_privs_179.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "plpgsql_privs_179.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/plpgsql_portals_typeacl.sql` (P1-217: plpgsql cursors as session
/// portals, WHERE CURRENT OF a refcursor variable, type USAGE checks)
/// through `difftest`, simple and extended protocol: zero differences.
#[test]
fn plpgsql_portals_typeacl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/plpgsql_portals_typeacl.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "plpgsql_portals_typeacl.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 50, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/plpgsql_xact.sql` (P1-66: COMMIT/ROLLBACK in procedures and DO, SET
/// through SPI, composite values) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn plpgsql_xact() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/plpgsql_xact.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "plpgsql_xact.sql", &opts, &mut out)
            .unwrap();
        assert!(sum.statements > 60, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P8-7: `sql/testpl.sql` (the server-side cases of src/pl/plpython and
/// src/pl/plperl: calls with IN/OUT/INOUT/VARIADIC, SETOF, composites,
/// triggers modifying and skipping rows, event triggers, kept plans,
/// cursors, subtransactions) with the functions in testpl, the test
/// language on the extension API (`sql/testpl_setup.sql`), against stock
/// running the same functions in PL/pgSQL (`sql/testpl_setup_stock.sql`),
/// simple and extended protocol: zero differences, CONTEXT lines and
/// error positions aside (each language has its own), except CONTEXT of
/// `/* ctx */` statements with each function's own line as `<fn name>`
/// ([`testpl_context`]).
#[test]
fn testpl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/testpl.sql"));
    let setups = [
        include_str!("sql/testpl_setup_stock.sql"),
        include_str!("sql/testpl_setup.sql"),
    ];
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut sessions = [
            difftest::Session::connect(config(&stock)).unwrap(),
            difftest::Session::connect(config(&ours)).unwrap(),
        ];
        for (s, setup) in sessions.iter_mut().zip(setups) {
            for st in difftest::split::split(setup).statements {
                let o = s.run(&st.sql, None, false, false);
                let err = o.msgs.iter().find(|m| matches!(m, B::ErrorResponse(_)));
                assert!(err.is_none() && o.lost.is_none(), "{}: {err:?}", st.sql);
            }
        }
        let [a, b] = &mut sessions;
        let mut out = String::new();
        for st in &script.statements {
            let ordered = difftest::diff::ordered(&st.sql);
            let ctx = st.sql.contains("/* ctx */");
            let reply = |s: &mut difftest::Session| -> Vec<String> {
                let o = s.run(&st.sql, None, extended, false);
                (difftest::diff::render(&o, ordered, &Default::default()).into_iter())
                    .filter(|l| {
                        !["  context:", "  position:", "  internal "]
                            .iter()
                            .any(|p| l.starts_with(p))
                            || ctx && l.starts_with("  context:")
                    })
                    .map(|l| testpl_context(&l))
                    .collect()
            };
            let (ra, rb) = (reply(a), reply(b));
            if ra != rb {
                out += &format!(
                    "=== testpl.sql:{}\n{}\n{}",
                    st.line,
                    st.sql,
                    difftest::diff::diff(&ra, &rb)
                );
            }
        }
        assert!(script.statements.len() > 90, "{}", script.statements.len());
        assert!(out.is_empty(), "extended={extended}:\n{out}");
    }
}

/// A rendered CONTEXT field with each function's own line (`PL/pgSQL
/// function f() line 1 at PERFORM`, `testpl function "f"`) as `<fn f>`.
fn testpl_context(l: &str) -> String {
    let Some(ctx) = l.strip_prefix("  context: ") else {
        return l.to_string();
    };
    let ctx = ctx.strip_prefix('"').and_then(|c| c.strip_suffix('"'));
    let lines: Vec<String> = (ctx.unwrap_or_default().split("\\n"))
        .map(|line| {
            let name = (line.strip_prefix("PL/pgSQL function "))
                .and_then(|r| r.split('(').next())
                .or_else(|| {
                    (line.strip_prefix("testpl function \\\"")).and_then(|r| r.split("\\\"").next())
                });
            name.map_or_else(|| line.to_string(), |n| format!("<fn {n}>"))
        })
        .collect();
    format!("  context: {}", lines.join(" / "))
}

/// P8-11i: a testpl function's kept plan locks its relations before it
/// runs, so DDL another session commits while the call waits for the
/// lock replans it (plancache.c `RevalidateCachedQuery`), as stock's
/// PL/pgSQL `FOR` query does: both show the new column.
#[test]
fn testpl_replan() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let setups = [
        include_str!("sql/testpl_setup_stock.sql"),
        include_str!("sql/testpl_setup.sql"),
    ];
    let run = |s: &mut difftest::Session, sql: &str| -> Vec<String> {
        let o = s.run(sql, None, false, false);
        (difftest::diff::render(&o, false, &Default::default()).into_iter())
            .filter(|l| !l.starts_with("  context:"))
            .collect()
    };
    let mut out = Vec::new();
    for (server, setup) in [(&stock, setups[0]), (&ours, setups[1])] {
        let mut a = difftest::Session::connect(config(server)).unwrap();
        let mut b = difftest::Session::connect(config(server)).unwrap();
        for st in difftest::split::split(setup).statements {
            run(&mut a, &st.sql);
        }
        let mut lines = run(&mut a, "SELECT replan_show()");
        run(&mut b, "BEGIN");
        lines.extend(run(
            &mut b,
            "ALTER TABLE replan_t ADD COLUMN b int DEFAULT 7",
        ));
        lines.extend(std::thread::scope(|sc| {
            let waiter = sc.spawn(|| run(&mut a, "SELECT replan_show()"));
            std::thread::sleep(Duration::from_millis(500));
            run(&mut b, "COMMIT");
            waiter.join().unwrap()
        }));
        out.push(lines);
    }
    assert!(out[0].iter().any(|l| l.contains("a=1 b=7")), "{:?}", out[0]);
    assert_eq!(out[0], out[1]);
}

/// P8-7: `sql/testpl_only.sql` (testpl cases stock has no counterpart for:
/// CONTEXT lines of nested calls, error fields, DO, the validator and
/// `check_function_bodies`, TRANSFORM FOR TYPE, per-session state, result
/// metadata, subtransaction misuse) through psql against
/// `sql/testpl_only.out` (`FERRO_BLESS=1` rewrites it).
#[test]
fn testpl_only() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    let setup = ours.psql(&["-q", "-f", "testpl_setup.sql"]);
    assert!(setup.is_empty(), "{setup}");
    // stderr into stdout: errors where they happen
    let out = Command::new("sh")
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sql"))
        .args(["-c", "exec \"$0\" \"$@\" 2>&1"])
        .arg(bin.join("psql"))
        .args(["-X", "-h"])
        .arg(&ours.dir)
        .args([
            "-p",
            &ours.port.to_string(),
            "-U",
            "postgres",
            "-d",
            "postgres",
        ])
        .args(["-f", "testpl_only.sql"])
        .env_remove("PGOPTIONS")
        .output()
        .unwrap();
    let got = String::from_utf8_lossy(&out.stdout).into_owned();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sql/testpl_only.out");
    if std::env::var_os("FERRO_BLESS").is_some() {
        std::fs::write(&path, &got).unwrap();
    }
    let want = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(got == want, "{}", first_diff(&want, &got));
}

/// The pg_proc and pg_depend rows our CREATE FUNCTION writes, read back by
/// stock from our folder, equal stock's own (prosqlbody included).
#[test]
fn function_rows() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    std::thread::scope(|s| {
        s.spawn(|| stock.psql(&["-f", "functions_ddl.sql"]));
        s.spawn(|| ours.psql(&["-f", "functions_ddl.sql"]));
    });
    let mut child = ours.child.take().unwrap();
    let st = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    assert!(child.wait().unwrap().success());
    let opts = format!(
        "-p {} -k {} -c listen_addresses=",
        ours.port,
        ours.dir.display()
    );
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(ours.dir.join("data"))
        .args(["-w", "-o", &opts, "-l"])
        .arg(ours.dir.join("log"))
        .arg("start")
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "pg_ctl: {}",
        String::from_utf8_lossy(&st.stderr)
    );
    let q = [
        "-c",
        "set enable_indexscan = off",
        "-c",
        "select oid, proname, pronamespace, proowner, prolang, procost, prorows, provariadic, \
         prosupport, prokind, prosecdef, proleakproof, proisstrict, proretset, provolatile, \
         proparallel, pronargs, pronargdefaults, prorettype, proargtypes, proallargtypes, \
         proargmodes, proargnames, proargdefaults, protrftypes, prosrc, probin, prosqlbody, \
         proconfig, proacl from pg_proc where oid >= 16384 order by oid",
        "-c",
        "select classid, objid, objsubid, refclassid, refobjid, refobjsubid, deptype \
         from pg_depend where classid = 1255 and objid >= 16384 \
         order by objid, refclassid, refobjid, refobjsubid",
    ];
    let (a, b) = (stock.psql(&q), ours.psql(&q));
    // Stock on our folder warns that it reads TOAST through its index.
    let b: String = b
        .lines()
        .filter(|l| !l.starts_with("WARNING:"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(a.contains("sb2") && a.contains("QUERY"), "{a}");
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// `sql/window.sql` (P1-36: window functions, frames, IGNORE NULLS)
/// through `difftest`, simple and extended protocol, each on fresh
/// folders: zero differences.
#[test]
fn window() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/window.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "window.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// Two sessions on each server: uncommitted changes are invisible to the
/// other session until commit, REPEATABLE READ keeps its snapshot, and a
/// concurrent update is a serialization failure. Same replies as stock.
#[test]
fn two_sessions() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    // (session, statement). Nothing here makes stock wait for a lock.
    let steps: &[(usize, &str)] = &[
        (0, "create table ts (a int, b text)"),
        (1, "select * from ts"),
        (0, "begin"),
        (0, "insert into ts values (1, 'one')"),
        (0, "select * from ts"),
        (1, "select * from ts"),
        (0, "commit"),
        (1, "select * from ts"),
        (1, "begin isolation level repeatable read"),
        (1, "select * from ts"),
        (0, "insert into ts values (2, 'two')"),
        (1, "select * from ts"),
        (0, "update ts set b = 'uno' where a = 1"),
        (1, "update ts set b = 'eins' where a = 1"),
        (1, "rollback"),
        (1, "select * from ts order by a"),
        (1, "begin"),
        (1, "select * from ts order by a"),
        (0, "delete from ts where a = 2"),
        (1, "delete from ts where a = 2"),
        (1, "update ts set b = 'one again' where a = 1 returning *"),
        (0, "select * from ts"),
        (1, "commit"),
        (0, "select * from ts"),
        (0, "begin"),
        (0, "create table ts2 (x int)"),
        (0, "insert into ts2 values (1)"),
        (1, "select * from ts2"),
        (0, "commit"),
        (1, "select * from ts2"),
        (1, "begin"),
        (1, "create table ts3 (x int)"),
        (0, "create table ts4 (y int)"),
        (1, "commit"),
        (0, "select * from ts3"),
        (1, "select * from ts4"),
        (0, "begin"),
        (0, "drop table ts2"),
        (0, "rollback"),
        (1, "select * from ts2"),
        // a role created by the other session is visible to SET ROLE
        (0, "create role ts_role"),
        (1, "set role ts_role"),
        (1, "select current_user"),
        (1, "reset role"),
        (0, "drop role ts_role"),
        // a multixact made by two row lockers shows in pg_get_multixact_stats
        (0, "create table mxq (id int primary key, v int)"),
        (0, "insert into mxq values (1, 42)"),
        (0, "begin"),
        (0, "select 1 from mxq where id = 1 for key share"),
        (1, "begin"),
        (1, "select 1 from mxq where id = 1 for key share"),
        (
            1,
            "select num_mxids >= 1, num_members >= 2 from pg_get_multixact_stats()",
        ),
        (1, "commit"),
        (0, "commit"),
    ];
    let run = |srv: &Server| {
        let mut s = [
            difftest::Session::connect(config(srv)).unwrap(),
            difftest::Session::connect(config(srv)).unwrap(),
        ];
        let mut out = Vec::new();
        for (i, sql) in steps {
            let o = s[*i].run(sql, None, false, false);
            let ordered = difftest::diff::ordered(sql);
            out.push(format!("{i}: {sql}"));
            out.extend(difftest::diff::render(&o, ordered, &Default::default()));
        }
        out
    };
    let (a, b) = (run(&stock), run(&ours));
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P1-377: `pg_export_snapshot` + `SET TRANSACTION SNAPSHOT`: the importer
/// sees exactly the exporter's snapshot (rows a third session commits
/// meanwhile, the exporter's own rows and subcommitted subtransactions stay
/// invisible), stock's errors (isolation, identifier, missing file,
/// serializable source, read-only source, DEFERRABLE, different database,
/// subtransaction, PREPARE, source gone), files removed at transaction end.
#[test]
fn exported_snapshots() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    // (session, statement): `$k` is the k-th exported snapshot; `!save $k` /
    // `!restore $k` copy its file away and back (a source that went away
    // without removing it); session 3 is in database es_other.
    let steps: &[(usize, &str)] = &[
        (0, "create table es (a int)"),
        (0, "insert into es values (1)"),
        (0, "create database es_other"),
        (0, "begin isolation level repeatable read"),
        (0, "select pg_export_snapshot()"),
        (2, "insert into es values (2)"),
        (1, "begin isolation level repeatable read"),
        (1, "set transaction snapshot '$0'"),
        (1, "select * from es order by a"),
        (2, "select * from es order by a"),
        (1, "commit"),
        (1, "begin isolation level repeatable read"),
        (1, "select 1"),
        (1, "set transaction snapshot '$0'"),
        (1, "rollback"),
        (1, "begin isolation level repeatable read"),
        (1, "savepoint a"),
        (1, "set transaction snapshot '$0'"),
        (1, "rollback"),
        (1, "begin"),
        (1, "set transaction snapshot '$0'"),
        (1, "rollback"),
        (1, "set transaction snapshot '$0'"),
        (1, "begin isolation level repeatable read"),
        (1, "set transaction snapshot 'abc'"),
        (1, "rollback"),
        (1, "begin isolation level repeatable read"),
        (1, "set transaction snapshot 'ABC-1'"),
        (1, "rollback"),
        (1, "begin isolation level serializable"),
        (1, "set transaction snapshot '$0'"),
        (1, "rollback"),
        (3, "begin isolation level repeatable read"),
        (3, "set transaction snapshot '$0'"),
        (3, "rollback"),
        (0, "savepoint s"),
        (0, "select pg_export_snapshot()"),
        (0, "rollback to s"),
        (0, "commit"),
        // the exporter's own rows, incl. a subcommitted subtransaction's
        (0, "begin isolation level repeatable read"),
        (0, "insert into es values (3)"),
        (0, "savepoint s"),
        (0, "insert into es values (4)"),
        (0, "release s"),
        (0, "select pg_export_snapshot()"),
        (0, "select pg_export_snapshot()"),
        (1, "begin isolation level repeatable read read only"),
        (1, "set transaction snapshot '$2'"),
        (2, "begin isolation level repeatable read"),
        (2, "set transaction snapshot '$1'"),
        (0, "commit"),
        (1, "select * from es order by a"),
        (2, "select * from es order by a"),
        (1, "commit"),
        (2, "commit"),
        (1, "select * from es order by a"),
        // gone with the exporter's transaction
        (1, "begin isolation level repeatable read"),
        (1, "set transaction snapshot '$1'"),
        (1, "rollback"),
        // a READ COMMITTED exporter keeps its snapshot's horizon
        (0, "begin"),
        (0, "select pg_export_snapshot()"),
        (2, "delete from es where a = 4"),
        (2, "vacuum es"),
        (0, "select count(*) from es"),
        (1, "begin isolation level repeatable read"),
        (1, "set transaction snapshot '$3'"),
        (1, "select * from es order by a"),
        (1, "commit"),
        (0, "!save $3"),
        (0, "commit"),
        (0, "!restore $3"),
        (1, "begin isolation level repeatable read"),
        (1, "set transaction snapshot '$3'"),
        (1, "rollback"),
        // serializable sources
        (0, "begin isolation level serializable read only"),
        (0, "select pg_export_snapshot()"),
        (1, "begin isolation level serializable"),
        (1, "set transaction snapshot '$4'"),
        (1, "rollback"),
        (1, "begin isolation level serializable read only deferrable"),
        (1, "set transaction snapshot '$4'"),
        (1, "rollback"),
        (1, "begin isolation level serializable read only"),
        (1, "set transaction snapshot '$4'"),
        (1, "select * from es order by a"),
        (1, "commit"),
        (0, "commit"),
        (0, "begin"),
        (0, "select pg_export_snapshot()"),
        (0, "prepare transaction 'es'"),
        (0, "select count(*) from pg_ls_dir('pg_snapshots')"),
    ];
    let run = |srv: &Server| {
        let mut s: Vec<Option<difftest::Session>> = (0..4).map(|_| None).collect();
        let mut snaps: Vec<String> = Vec::new();
        let mut pid0 = String::new();
        let dir = srv.dir.join("data/pg_snapshots");
        let mut out = Vec::new();
        for (i, sql) in steps {
            let mut q = sql.to_string();
            for (k, n) in snaps.iter().enumerate().rev() {
                q = q.replace(&format!("${k}"), n);
            }
            out.push(format!("{i}: {sql}"));
            if let Some(f) = q.strip_prefix("!save ") {
                std::fs::copy(dir.join(f), srv.dir.join("saved"))
                    .unwrap_or_else(|e| panic!("{e}: {}", out.join("\n")));
                continue;
            }
            if let Some(f) = q.strip_prefix("!restore ") {
                std::fs::copy(srv.dir.join("saved"), dir.join(f)).unwrap();
                continue;
            }
            let sess = s[*i].get_or_insert_with(|| {
                let mut c = config(srv);
                if *i == 3 {
                    c.dbname = "es_other".into();
                }
                difftest::Session::connect(c).unwrap()
            });
            if pid0.is_empty() && *i == 0 {
                let o = sess.run("select pg_backend_pid()", None, false, false);
                pid0 = difftest::diff::render(&o, true, &Default::default())
                    .iter()
                    .find_map(|l| {
                        l.strip_prefix("row: ")
                            .map(|p| p.trim_matches('"').to_string())
                    })
                    .unwrap();
            }
            let o = sess.run(&q, None, false, false);
            let mut lines = difftest::diff::render(&o, true, &Default::default());
            if q == "select pg_export_snapshot()"
                && let Some(n) = lines.iter().find_map(|l| l.strip_prefix("row: "))
            {
                snaps.push(n.trim_matches('"').to_string());
            }
            for l in &mut lines {
                for (k, n) in snaps.iter().enumerate() {
                    *l = l.replace(n, &format!("${k}"));
                }
                // whole numbers only: a pid like 4270 is inside SQLSTATE 42704
                *l = l
                    .split_inclusive(|c: char| !c.is_ascii_digit())
                    .map(|w| match w.strip_suffix(|c: char| !c.is_ascii_digit()) {
                        Some(d) if d == pid0 => format!("<pid>{}", &w[d.len()..]),
                        _ if w == pid0 => "<pid>".to_string(),
                        _ => w.to_string(),
                    })
                    .collect();
            }
            out.extend(lines);
        }
        out
    };
    let (a, b) = (run(&stock), run(&ours));
    let a = a.join("\n");
    assert!(a.contains("could not import the requested snapshot"), "{a}");
    assert!(a == b.join("\n"), "{}", first_diff(&a, &b.join("\n")));
}

/// P1-377: stock `pg_dump -j4 -Fd` (workers import the leader's exported
/// snapshot) of a database with many tables, restored with `pg_restore -j4`,
/// dumps (plain) exactly like the original; and that plain dump is stock's.
#[test]
fn pg_dump_parallel() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let mut sql = String::from(
        "create database dj;\n\\c dj\n\
         create schema s;\n\
         create sequence s.seq start 100;\n\
         create type mood as enum ('sad', 'ok', 'happy');\n\
         create table parent (id int primary key, name text not null unique);\n\
         create table part (k int, v text) partition by range (k);\n\
         create table part1 partition of part for values from (0) to (500);\n\
         create table part2 partition of part for values from (500) to (1000);\n\
         insert into part select g, g::text from generate_series(0, 999) g;\n\
         insert into parent select g, 'p' || g from generate_series(1, 50) g;\n",
    );
    for i in 0..40 {
        sql += &format!(
            "create table s.t{i} (id serial primary key, p int references parent, \
             v text default 'x', m mood, d numeric(10,2) check (d >= 0));\n\
             create index on s.t{i} (v);\n\
             insert into s.t{i} (p, v, m, d) select g % 50 + 1, md5(g::text), \
             (array['sad','ok','happy'])[g % 3 + 1]::mood, g / 7.0 \
             from generate_series(1, {}) g;\n\
             comment on table s.t{i} is 'table {i}';\n",
            50 * (i + 1)
        );
    }
    sql += "create view s.v as select p, count(*) from s.t3 group by p;\n\
            create materialized view s.mv as select * from s.v;\n\
            create function s.f(int) returns int language sql immutable as 'select $1 + 1';\n\
            create role dj_reader;\n\
            grant usage on schema s to dj_reader;\n\
            grant select on s.t1, s.v to dj_reader;\n\
            select setval('s.seq', 123);\n";
    let dump = |s: &Server, args: &[&str]| {
        let o = Command::new(bin.join("pg_dump"))
            .arg("-h")
            .arg(&s.dir)
            .args(["-p", &s.port.to_string(), "-U", "postgres"])
            .args(args)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr).into_owned();
        assert!(o.status.success() && err.is_empty(), "{err}");
        // \restrict's key is random
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.starts_with("\\restrict") && !l.starts_with("\\unrestrict"))
            .map(|l| format!("{l}\n"))
            .collect::<String>()
    };
    let run = |s: &Server| {
        let out = psql_sql(s, "dj.sql", &sql);
        assert!(!out.contains("ERROR"), "{out}");
        let plain = dump(s, &["-d", "dj"]);
        let dir = s.dir.join("dj.dir");
        dump(s, &["-d", "dj", "-j4", "-Fd", "-f", dir.to_str().unwrap()]);
        s.psql(&["-c", "create database dj2"]);
        let o = Command::new(bin.join("pg_restore"))
            .arg("-h")
            .arg(&s.dir)
            .args(["-p", &s.port.to_string(), "-U", "postgres"])
            .args(["-j4", "-d", "dj2"])
            .arg(&dir)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success() && err.is_empty(), "{err}");
        let restored = dump(s, &["-d", "dj2"]);
        assert!(plain == restored, "{}", first_diff(&plain, &restored));
        plain
    };
    let (a, b) = (run(&stock), run(&ours));
    assert!(a.contains("COPY s.t39"), "{a}");
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// CREATE/DROP/ALTER DATABASE and ALTER ROLE SET: `sql/databases.sql`
/// (rows, settings applied at connection start, errors) gives the same
/// psql output.
#[test]
fn databases() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "databases.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "databases.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("regression_p16e"),
        "stock output looks wrong:\n{a}"
    );
    assert!(a == b, "databases.sql: {}", first_diff(&a, &b));
}

/// CREATE DATABASE doesn't stall other sessions (P1-140): its fsyncs once
/// ran under the buffer pool lock, so every page read anywhere waited ~1.5 s
/// (5 s+ under the regress schedule's load).
#[test]
fn createdb_no_stall() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    let done = std::sync::atomic::AtomicBool::new(false);
    let (create, worst) = std::thread::scope(|s| {
        let probe = s.spawn(|| {
            let mut p = difftest::Session::connect(config(&ours)).unwrap();
            let mut worst = Duration::ZERO;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let t = Instant::now();
                p.run("select count(*) from pg_class", None, false, false);
                worst = worst.max(t.elapsed());
            }
            worst
        });
        let mut c = difftest::Session::connect(config(&ours)).unwrap();
        let t = Instant::now();
        for i in 0..3 {
            c.run(
                &format!("create database nostall{i} template template0"),
                None,
                false,
                false,
            );
        }
        let create = t.elapsed() / 3;
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        (create, probe.join().unwrap())
    });
    eprintln!("createdb {create:?}, worst probe {worst:?}");
    // the stall this guards (fsync under the buffer-pool lock) lasted seconds;
    // 500 ms flaked under parallel test load
    assert!(
        worst < Duration::from_secs(2),
        "a trivial query took {worst:?} while CREATE DATABASE ran ({create:?} each)"
    );
}

/// Shared-catalog DDL (roles, ALTER DATABASE) doesn't stall other
/// sessions (P1-144): each commit once dropped every database's catalog
/// snapshot, and the next query anywhere reloaded it under the global
/// Catalogs mutex. Sessions in another database still see each change as
/// soon as its commit returns.
#[test]
fn shared_ddl_no_stall() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    let mut c = difftest::Session::connect(config(&ours)).unwrap();
    c.run("create database nostall_db", None, false, false);
    let mut other = config(&ours);
    other.dbname = "nostall_db".into();
    let mut v = difftest::Session::connect(other).unwrap();
    let has_row = |o: difftest::client::Outcome| o.msgs.iter().any(|m| matches!(m, B::DataRow(_)));
    let done = std::sync::atomic::AtomicBool::new(false);
    let mut p = difftest::Session::connect(config(&ours)).unwrap();
    p.run("select 1", None, false, false);
    // the same probe without any DDL: what this machine's load alone costs
    let mut base_worst = Duration::ZERO;
    for _ in 0..200 {
        let t = Instant::now();
        p.run("select count(*) from pg_class", None, false, false);
        base_worst = base_worst.max(t.elapsed());
    }
    let times = std::thread::scope(|s| {
        let probe = s.spawn(|| {
            let p = &mut p;
            let mut times = Vec::new();
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                let t = Instant::now();
                p.run("select count(*) from pg_class", None, false, false);
                times.push(t.elapsed());
            }
            times
        });
        for i in 0..20 {
            c.run(&format!("create role nostall_r{i}"), None, false, false);
            let q = format!("select 1 from pg_roles where rolname = 'nostall_r{i}'");
            assert!(has_row(v.run(&q, None, false, false)), "role {i} not seen");
            c.run(
                &format!("alter database nostall_db connection limit {i}"),
                None,
                false,
                false,
            );
            let q = format!("select 1 from pg_database where datconnlimit = {i}");
            assert!(has_row(v.run(&q, None, false, false)), "limit {i} not seen");
            c.run(
                &format!("alter role nostall_r{i} createdb"),
                None,
                false,
                false,
            );
            let q =
                format!("select 1 from pg_roles where rolname = 'nostall_r{i}' and rolcreatedb");
            assert!(
                has_row(v.run(&q, None, false, false)),
                "createdb {i} not seen"
            );
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        probe.join().unwrap()
    });
    let worst = times.iter().max().copied().unwrap_or_default();
    // "slow": 50 ms, or 3x the worst probe seen without DDL (a loaded
    // machine). Before the fix ~60 probes stalled ~300 ms each, so on a
    // loaded machine (baseline already slow) 30 slow ones are still allowed.
    let limit = (base_worst * 3).max(Duration::from_millis(50));
    let allowed = if base_worst >= Duration::from_millis(25) {
        30
    } else {
        6
    };
    let slow = times.iter().filter(|t| **t >= limit).count();
    eprintln!(
        "{} probes, worst {worst:?} (baseline {base_worst:?}), {slow} took {limit:?} or more",
        times.len()
    );
    // Before, nearly every one of the 60 commits stalled a probe ~300 ms;
    // a few slow ones are allowed for a loaded machine (a commit's fsync
    // still runs under the lock).
    assert!(
        slow <= allowed,
        "{slow} trivial queries took {limit:?} or more (worst {worst:?}) while roles and databases changed"
    );
}

/// Shared catalog writes other sessions must see at once: COMMIT inside a
/// procedure, GRANT ON TABLESPACE, and superuser DML on pg_authid.
#[test]
fn shared_ddl_gaps() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    let mut c = difftest::Session::connect(config(&ours)).unwrap();
    c.run("create database gaps_db", None, false, false);
    let mut other = config(&ours);
    other.dbname = "gaps_db".into();
    let mut v = difftest::Session::connect(other).unwrap();
    // B's own snapshot answers these (pg_roles reads the heap, so it can't tell).
    let yes = |o: difftest::client::Outcome| {
        o.msgs
            .iter()
            .any(|m| matches!(m, B::DataRow(r) if r[0].as_deref() == Some(b"t")))
    };
    c.run("create role gaps_p", None, false, false);
    c.run("create role gaps_r", None, false, false);
    let member = "select pg_has_role('gaps_p', 'pg_read_all_data', 'member')";
    assert!(!yes(v.run(member, None, false, false)));
    // 1: COMMIT in a procedure
    c.run(
        "create procedure gaps_proc() language plpgsql as $$ begin grant pg_read_all_data to gaps_p; commit; end $$",
        None,
        false,
        false,
    );
    c.run("call gaps_proc()", None, false, false);
    assert!(yes(v.run(member, None, false, false)), "procedure COMMIT");
    // 2: GRANT ON TABLESPACE
    let failed =
        |o: difftest::client::Outcome| o.msgs.iter().any(|m| matches!(m, B::ErrorResponse(_)));
    c.run("set allow_in_place_tablespaces = true", None, false, false);
    c.run("create tablespace gaps_ts location ''", None, false, false);
    v.run(
        "grant create on schema public to gaps_r",
        None,
        false,
        false,
    );
    v.run("set role gaps_r", None, false, false);
    let q = "create table gaps_t (a int) tablespace gaps_ts";
    assert!(failed(v.run(q, None, false, false)));
    c.run(
        "grant create on tablespace gaps_ts to gaps_r",
        None,
        false,
        false,
    );
    let o = v.run(q, None, false, false);
    assert!(!failed(o), "tablespace grant");
    v.run("reset role", None, false, false);
    // 3: DML on a shared catalog
    let su = "select has_table_privilege('gaps_r', 'pg_authid', 'select')";
    assert!(!yes(v.run(su, None, false, false)));
    c.run(
        "update pg_authid set rolsuper = true where rolname = 'gaps_r'",
        None,
        false,
        false,
    );
    assert!(yes(v.run(su, None, false, false)), "pg_authid update");
}

/// Other sessions in the database: CREATE DATABASE from it and DROP
/// DATABASE wait 5 s, then fail with stock's DETAIL; FORCE ends them.
#[test]
fn databases_in_use() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let run = |srv: &Server| {
        let mut out = srv.psql(&["-c", "create database p16busy"]);
        let (_s, mut r) = srv.connect_to("p16busy");
        until_ready(&mut r);
        out += &srv.psql(&["-c", "create database p16copy template p16busy"]);
        out += &srv.psql(&["-c", "drop database p16busy"]);
        out += &srv.psql(&["-c", "drop database p16busy with (force)"]);
        let m = comparable(wire::read_backend(&mut r).unwrap());
        out += &format!("{m:?}\n");
        // A running statement ends with the same FATAL, not a cancel ERROR.
        out += &srv.psql(&["-c", "create database p16busy"]);
        let (mut s, mut r) = srv.connect_to("p16busy");
        until_ready(&mut r);
        F::Query("select pg_sleep(60)".into())
            .write(&mut s)
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        out += &srv.psql(&["-c", "drop database p16busy with (force)"]);
        let m = comparable(wire::read_backend(&mut r).unwrap());
        out += &format!("{m:?}\n");
        out += &srv.psql(&["-c", "select datname from pg_database order by 1"]);
        out += &srv.psql(&["-c", "create database p16closed allow_connections false"]);
        out += &srv.psql(&["-d", "p16closed", "-c", "select 1"]);
        out += &srv.psql(&["-d", "p16nosuch", "-c", "select 1"]);
        out
    };
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| run(&stock));
        let b = s.spawn(|| run(&ours));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("There is 1 other session using the database."),
        "{a}"
    );
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// P9-7a: stock initdb driving our binary (`--boot`, `--single`) makes the
/// same catalogs as with stock's: per-catalog row counts and the key
/// columns of pg_class, pg_attribute and pg_proc (OIDs included) in
/// template1, read by stock's single-user backend; amcheck is clean on
/// every catalog of ours.
#[test]
fn initdb_with_ours() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let dir = PathBuf::from(format!("/tmp/fgst-{}-{}i", std::process::id(), next_tag()));
    let _ = std::fs::remove_dir_all(&dir);
    // an install whose `postgres` is ours (initdb runs the one next to it)
    let inst = dir.join("inst");
    std::fs::create_dir_all(inst.join("bin")).unwrap();
    let stock_root = bin.parent().unwrap();
    for d in ["share", "lib"] {
        std::os::unix::fs::symlink(stock_root.join(d), inst.join(d)).unwrap();
    }
    std::fs::copy(bin.join("initdb"), inst.join("bin/initdb")).unwrap();
    let wrapper = format!(
        "#!/bin/sh\nexec \"{}\" \"$@\"\n",
        env!("CARGO_BIN_EXE_ferrogres")
    );
    std::fs::write(inst.join("bin/postgres"), wrapper).unwrap();
    let st = Command::new("chmod")
        .arg("+x")
        .arg(inst.join("bin/postgres"))
        .status()
        .unwrap();
    assert!(st.success());
    let initdb = |initdb: &Path, data: &Path| {
        let st = Command::new(initdb)
            .arg("-D")
            .arg(data)
            .args(["-U", "postgres", "-A", "trust", "-N", "--no-instructions"])
            .args(["-E", "UTF8", "--locale=C"])
            .output()
            .unwrap();
        assert!(
            st.status.success(),
            "initdb: {}{}",
            String::from_utf8_lossy(&st.stdout),
            String::from_utf8_lossy(&st.stderr)
        );
    };
    let (ours, stock) = (dir.join("ours"), dir.join("stock"));
    initdb(&inst.join("bin/initdb"), &ours);
    initdb(&bin.join("initdb"), &stock);
    catalogs_equal(&bin, &stock, &ours);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stock's single-user backend reads both data folders: the same catalogs
/// (per-catalog row counts, key columns of pg_class, pg_attribute and
/// pg_proc in template1) and a clean amcheck on every catalog of `ours`.
fn catalogs_equal(bin: &Path, stock: &Path, ours: &Path) {
    // stock's single-user backend: the values printed, in order
    let single = |data: &Path, db: &str, sql: &str| -> String {
        let mut c = Command::new(bin.join("postgres"))
            .args(["--single", "-D"])
            .arg(data)
            .arg(db)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        c.stdin.take().unwrap().write_all(sql.as_bytes()).unwrap();
        let out = c.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("ERROR"), "{err}");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let (_, v) = l.split_once(" = \"")?;
                Some(v.rsplit_once("\"\t(typeid")?.0.to_string() + "\n")
            })
            .collect()
    };
    let key = |cols: &str, from: &str| format!("SELECT ({cols})::text FROM {from} ORDER BY 1\n");
    let sql = [
        // a count per catalog, then the key columns
        "SELECT string_agg(c.relname || '=' || (xpath('/row/n/text()', query_to_xml('SELECT count(*) AS n FROM pg_catalog.' || c.relname, false, true, '')))[1]::text, ' ' ORDER BY c.relname) FROM pg_class c WHERE c.relnamespace = 11 AND c.relkind = 'r'\n".to_string(),
        key(
            "oid, relname, relnamespace, relkind, relnatts, relfilenode, reltoastrelid, relhasindex, relpersistence, reltablespace",
            "pg_class",
        ),
        key(
            "attrelid, attname, atttypid, attnum, attlen, attnotnull, attndims, attcollation",
            "pg_attribute",
        ),
        key("oid, proname, pronamespace, prorettype, proargtypes, prokind", "pg_proc"),
    ]
    .concat();
    let (a, b) = (
        single(stock, "template1", &sql),
        single(ours, "template1", &sql),
    );
    assert!(a.lines().count() > 7000, "{a}");
    assert!(a == b, "{}", first_diff(&a, &b));
    let amcheck = "CREATE EXTENSION amcheck\n\
        SELECT count(*) FROM pg_class c, verify_heapam(c.oid) WHERE c.relkind IN ('r', 't', 'm')\n\
        SELECT count(bt_index_parent_check(c.oid, true, true)) FROM pg_class c WHERE c.relam = 403 AND c.relkind = 'i'\n";
    for db in ["template1", "postgres"] {
        let out = single(ours, db, amcheck);
        assert!(out.starts_with("0\n"), "{db}: {out}");
    }
}

/// P9-7b: our own `initdb` binary (next to `ferrogres`) prints stock's text,
/// writes stock's config files byte for byte (both runs pass -A trust: with
/// no -A ours defaults host auth to scram-sha-256), makes the same catalogs,
/// and stock's backend opens the folder.
#[test]
fn own_initdb() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let initdb = own_initdb_binary();
    let dir = PathBuf::from(format!("/tmp/fgst-{}-{}o", std::process::id(), next_tag()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let run = |exe: &Path, data: &Path| {
        let o = Command::new(exe)
            .arg("-D")
            .arg(data)
            .args(["-U", "postgres", "-A", "trust", "-N", "--no-instructions"])
            .args(["-E", "UTF8", "--locale=C"])
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "initdb: {}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).replace(data.to_str().unwrap(), "DATA")
    };
    let (ours, stock) = (dir.join("ours"), dir.join("stock"));
    let (a, b) = (run(&bin.join("initdb"), &stock), run(&initdb, &ours));
    assert!(a == b, "{}", first_diff(&a, &b));
    for f in [
        "postgresql.conf",
        "pg_hba.conf",
        "pg_ident.conf",
        "pg_hosts.conf",
        "postgresql.auto.conf",
        "PG_VERSION",
        "base/1/PG_VERSION",
    ] {
        let (x, y) = (
            std::fs::read_to_string(stock.join(f)).unwrap(),
            std::fs::read_to_string(ours.join(f)).unwrap(),
        );
        assert!(x == y, "{f}: {}", first_diff(&x, &y));
    }
    catalogs_equal(&bin, &stock, &ours);
    // the default: trust for local, scram-sha-256 for host lines, no md5
    let d = dir.join("default");
    let o = Command::new(&initdb)
        .arg("-D")
        .arg(&d)
        .arg("-N")
        .output()
        .unwrap();
    assert!(o.status.success());
    let hba = std::fs::read_to_string(d.join("pg_hba.conf")).unwrap();
    assert!(
        hba.contains("127.0.0.1/32            scram-sha-256"),
        "{hba}"
    );
    assert!(
        !hba.lines()
            .any(|l| !l.starts_with('#') && l.contains("md5"))
    );
    let o = Command::new(&initdb)
        .arg("-D")
        .arg(dir.join("md5"))
        .args(["-A", "md5", "--pwfile=/dev/null"])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("md5 authentication is not supported"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Our `initdb`, built on demand into the profile directory of the
/// `ferrogres` this test runs against (initdb finds the server next to itself).
fn own_initdb_binary() -> PathBuf {
    let server = Path::new(env!("CARGO_BIN_EXE_ferrogres"));
    let dir = server.parent().unwrap();
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or("cargo".into()));
    cmd.args(["build", "-q", "-p", "initdb"]);
    if dir.file_name().is_some_and(|p| p == "release") {
        cmd.arg("--release");
    }
    assert!(cmd.status().unwrap().success(), "cargo build -p initdb");
    dir.join("initdb")
}

/// Writes through ferrogres, a fast shutdown (SIGINT), then stock opens the
/// same folder and reads the committed rows.
#[test]
fn stock_reads_our_folder() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    let out = ours.psql(&[
        "-c",
        "create table t (a int not null, b text, c float8)",
        "-c",
        "insert into t values (1, 'one', 1.5), (2, 'two', null), (3, 'three', 3)",
        "-c",
        "begin; insert into t values (99, 'rolled back'); rollback",
        "-c",
        "update t set b = 'zwei' where a = 2; delete from t where a = 3",
        "-c",
        "create table gone (x int); drop table gone",
        "-c",
        "create table arr (i int[], t text[], n numeric[])",
        "-c",
        "insert into arr values ('{1,NULL,3}', '{a,\"b c\"}', '{1.5,-2}'), ('[0:1][1:2]={{1,2},{3,4}}', '{}', null)",
        "-c",
        "update arr set i[4] = 4, t[2] = 'x' where n is not null",
        "-c",
        "create database p16db",
        "-c",
        "alter database p16db set work_mem = '3MB'",
        "-c",
        "create database p16gone",
        "-c",
        "drop database p16gone",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    let out = ours.psql(&[
        "-d",
        "p16db",
        "-c",
        "create table indb (x int)",
        "-c",
        "insert into indb values (7)",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    let mut child = ours.child.take().unwrap();
    let st = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    assert!(child.wait().unwrap().success());
    // Ours is gone; stock (`Drop` stops it) runs on the same folder.
    let opts = format!(
        "-p {} -k {} -c listen_addresses=",
        ours.port,
        ours.dir.display()
    );
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(ours.dir.join("data"))
        .args(["-w", "-o", &opts, "-l"])
        .arg(ours.dir.join("log"))
        .arg("start")
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "pg_ctl: {}{}",
        String::from_utf8_lossy(&st.stderr),
        std::fs::read_to_string(ours.dir.join("log")).unwrap_or_default()
    );
    let out = ours.psql(&[
        "-c",
        "select * from t order by a",
        "-c",
        "select relname from pg_class where relname in ('t', 'gone')",
        "-c",
        "select * from arr order by 1",
    ]);
    assert_eq!(
        out,
        " a |  b   |  c  \n---+------+-----\n 1 | one  | 1.5\n 2 | zwei |    \n(2 rows)\n\n relname \n---------\n t\n(1 row)\n\n\
         \x20           i             |   t   |    n     \n\
         --------------------------+-------+----------\n\
         \x20[0:1][1:2]={{1,2},{3,4}} | {}    | \n\
         \x20{1,NULL,3,4}             | {a,x} | {1.5,-2}\n\
         (2 rows)\n\n"
    );
    let out = ours.psql(&[
        "-d",
        "p16db",
        "-c",
        "select * from indb",
        "-c",
        "show work_mem",
        "-c",
        "select datname from pg_database order by 1",
    ]);
    assert_eq!(
        out,
        " x \n---\n 7\n(1 row)\n\n work_mem \n----------\n 3MB\n(1 row)\n\n  datname  \n-----------\n p16db\n postgres\n template0\n template1\n(4 rows)\n\n"
    );
}

/// P2-4c: `sql/catalog_indexes.sql` (broad DDL) on both servers, then
/// stock opens our folder with its system indexes on: amcheck's
/// `bt_index_check(heapallindexed)` passes on every catalog index, and
/// `\d`-style lookups, our data and stock's own DDL there (unique checks
/// against our rows) give what they give on stock's folder.
#[test]
fn catalog_indexes() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-q", "-f", "catalog_indexes.sql"]));
        let b = s.spawn(|| ours.psql(&["-q", "-f", "catalog_indexes.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(!a.contains("ERROR"), "stock:\n{a}");
    assert!(a == b, "catalog_indexes.sql: {}", first_diff(&a, &b));
    let check = ["-q", "-f", "catalog_indexes_check.sql"];
    let want = stock.psql(&check);
    assert!(want.contains(" checked \n---------\n t\n"), "{want}");
    // ferrogres' amcheck on its own catalog indexes (the check file's first query)
    let got = ours.psql(&[
        "-q",
        "-c",
        "create extension amcheck",
        "-c",
        "select count(*) > 100 as checked from pg_class c where c.relkind = 'i' \
         and c.relam = 403 and c.relnamespace in ('pg_catalog'::regnamespace, \
         'pg_toast'::regnamespace) and bt_index_check(oid, true)::text = ''",
        "-c",
        "drop extension amcheck",
    ]);
    assert!(got == " checked \n---------\n t\n(1 row)\n\n", "{got}");
    stock_on_our_folder(&bin, &mut ours);
    let got = ours.psql(&check);
    assert!(
        want == got,
        "catalog_indexes_check.sql: {}",
        first_diff(&want, &got)
    );
}

/// Stop ferrogres (SIGINT: a clean shutdown) and start stock on its
/// folder.
fn stock_on_our_folder(bin: &Path, ours: &mut Server) {
    let mut child = ours.child.take().unwrap();
    let st = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    assert!(child.wait().unwrap().success());
    start_stock_on(bin, ours);
}

/// Start stock (`Drop` stops it) on our folder, ours being gone.
fn start_stock_on(bin: &Path, ours: &Server) {
    let opts = format!(
        "-p {} -k {} -c listen_addresses=",
        ours.port,
        ours.dir.display()
    );
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(ours.dir.join("data"))
        .args(["-w", "-o", &opts, "-l"])
        .arg(ours.dir.join("log"))
        .arg("start")
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "pg_ctl: {}{}",
        String::from_utf8_lossy(&st.stderr),
        std::fs::read_to_string(ours.dir.join("log")).unwrap_or_default()
    );
}

/// `sql/ddl.sql` (P1-53: TEMP/UNLOGGED, ON COMMIT, CREATE TABLE AS,
/// SELECT INTO, ALTER TABLE, RENAME, SET SCHEMA, TRUNCATE) through
/// `difftest`, simple and extended protocol, each on fresh folders: zero
/// differences.
#[test]
fn ddl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/ddl.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "ddl.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-53: `sql/ddl_catalog.sql` on fresh stock and ferrogres folders gives
/// identical catalog rows, OIDs and relfilenodes included: the temp
/// tables' rows dumped in the session (`ddl_dump.sql`), then every row
/// from 16384 up and the ALTERed tables' data as stock reads both folders
/// (ours after our shutdown). Also the same relation files on disk (temp
/// files gone, unlogged init forks there).
#[test]
fn ddl_catalog_rows() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-f", "ddl_catalog.sql"]));
        let b = s.spawn(|| ours.psql(&["-f", "ddl_catalog.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(!a.contains("ERROR") && a.contains("class|"), "stock:\n{a}");
    assert!(a == b, "ddl_catalog.sql: {}", first_diff(&a, &b));
    let want = stock.psql(&["-f", "ddl_dump.sql"]);
    stock_on_our_folder(&bin, &mut ours);
    // Stock warns about the pg_statistic TOAST index it uses anyway.
    let got: String = (ours.psql(&["-f", "ddl_dump.sql"]).lines())
        .filter(|l| !l.contains("despite IgnoreSystemIndexes"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(want.contains("t5|1|2|0"), "stock dump:\n{want}");
    assert!(want == got, "ddl_dump.sql: {}", first_diff(&want, &got));
    let files = |s: &Server| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(s.dir.join("data/base/5"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| {
                n.starts_with('t')
                    || (n.split('_').next().unwrap().parse::<u32>()).is_ok_and(|o| o >= 16384)
            })
            .collect();
        v.sort();
        v
    };
    // Stock unlinks dropped files at its next checkpoint: stop it first.
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(stock.dir.join("data"))
        .args(["-m", "fast", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    let (fa, fb) = (files(&stock), files(&ours));
    assert!(fa.iter().any(|f| f.ends_with("_init")), "{fa:?}");
    assert_eq!(fa, fb);
}

/// `sql/opcmds.sql` (P1-63: CREATE/ALTER/DROP OPERATOR, OPERATOR CLASS and
/// OPERATOR FAMILY) through `difftest`, simple and extended protocol, each
/// on fresh folders: zero differences.
#[test]
fn opcmds() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/opcmds.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "opcmds.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/indexes.sql` (P2-4a: CREATE/DROP INDEX, REINDEX, index upkeep on
/// writes, unique violations) through `difftest`, simple and extended protocol: zero
/// differences.
#[test]
fn indexes() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/indexes.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "indexes.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 75, "{sum:?}");
    }
}

/// `sql/ddl_sweep.sql` (P1-239: user-type typmods, type DEFAULT, CONCURRENTLY
/// and REINDEX in transaction blocks, expression index names, dependent
/// index drops) through `difftest`, simple and extended protocol: zero
/// differences.
#[test]
fn ddl_sweep() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/ddl_sweep.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "ddl_sweep.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-246: REINDEX / CREATE INDEX CONCURRENTLY build from an MVCC snapshot, so
/// a deleted row another session's snapshot still holds is never evaluated
/// (`1/b` with b = 0); the non-concurrent build indexes it, as stock does.
#[test]
fn concurrent_build_snapshot() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let mut outs = Vec::new();
    for cfg in [config(&stock), config(&ours)] {
        let mut holder = difftest::Session::connect(cfg.clone()).unwrap();
        let mut s = difftest::Session::connect(cfg).unwrap();
        let mut out = String::new();
        for sql in [
            "create table cbs (a int, b int)",
            "insert into cbs values (1, 1)",
            "insert into cbs values (1, 0)",
            "create index concurrently cbs_expr_idx on cbs ((a/b))",
        ] {
            s.run(sql, None, false, false);
        }
        // the holder's snapshot keeps the deleted row recently dead
        holder.run("begin isolation level repeatable read", None, false, false);
        holder.run("select 1", None, false, false);
        // stock's concurrent builds wait for older snapshots: end the holder's
        // transaction once they've had time to start waiting
        let o = s.run("delete from cbs where b = 0", None, false, false);
        out += &format!(
            "{:?}\n",
            difftest::diff::render(&o, true, &Default::default())
        );
        // non-concurrent builds index the recently dead row, expression and all
        let o = s.run("reindex index cbs_expr_idx", None, false, false);
        out += &format!(
            "{:?}\n",
            difftest::diff::render(&o, true, &Default::default())
        );
        std::thread::scope(|sc| {
            sc.spawn(|| {
                std::thread::sleep(Duration::from_secs(2));
                holder.run("commit", None, false, false);
            });
            for sql in [
                "reindex index concurrently cbs_expr_idx",
                "create index concurrently cbs_expr2_idx on cbs ((a/b))",
                "select count(*) from cbs",
            ] {
                let o = s.run(sql, None, false, false);
                out += &format!(
                    "{sql}: {:?}\n",
                    difftest::diff::render(&o, true, &Default::default())
                );
            }
        });
        outs.push(out);
    }
    assert_eq!(outs[0], outs[1]);
}

/// P2-28: CREATE INDEX CONCURRENTLY waits for the writers there are but
/// blocks no writer: a transaction that writes while the index is built
/// (its build stalls on an advisory lock in the expression) is waited for
/// before validation, and its rows, written before and after the index is
/// ready, are in the index afterwards (index scans count every row).
/// Same replies as stock.
#[test]
fn cic_concurrent_writers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table ci (id int, v text)")),
        (
            0,
            Run("insert into ci select g, 'x' from generate_series(1, 10) g"),
        ),
        (
            0,
            Run(
                "create function lck(int) returns int immutable language plpgsql as $$ \
                 begin perform pg_advisory_lock_shared(7); perform pg_advisory_unlock_shared(7); \
                 return $1; end $$",
            ),
        ),
        (3, Run("select pg_advisory_lock(7)")),
        (1, Run("begin")),
        (1, Run("insert into ci values (1000, 'a')")),
        (
            2,
            Blocks("create index concurrently ci_lck on ci (lck(id))"),
        ),
        (0, Run("insert into ci values (11, 'b')")),
        (0, Run("update ci set v = 'c' where id = 1")),
        (1, Run("commit")),
        (2, Pending),
        (0, Run("begin")),
        (0, Run("insert into ci values (2000, 'd')")),
        (3, Run("select pg_advisory_unlock(7)")),
        (2, Pending),
        (0, Run("insert into ci values (3000, 'e')")),
        (0, Run("update ci set v = 'f' where id = 2")),
        (0, Run("commit")),
        (2, Await),
        (
            0,
            Run(
                "select indisready, indisvalid from pg_index where indexrelid = 'ci_lck'::regclass",
            ),
        ),
        (0, Run("set enable_seqscan = off")),
        (0, Run("set enable_bitmapscan = off")),
        (
            0,
            Run("explain (costs off) select sum(id) from ci where lck(id) >= 0"),
        ),
        (
            0,
            Run("select count(*), sum(id) from ci where lck(id) >= 0"),
        ),
        (0, Run("select count(*) from ci where lck(id) = 2000")),
        (0, Run("select count(*) from ci where lck(id) = 3000")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 4, steps), lock_steps(&ours, 4, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-28: REINDEX TABLE CONCURRENTLY and DROP INDEX CONCURRENTLY wait for
/// the writers there are but block none: rows written while the copies
/// are built (the expression index's build stalls on an advisory lock)
/// and validated are in the rebuilt indexes, which took the old ones'
/// names and constraint; DROP INDEX CONCURRENTLY shows the index invalid
/// but ready while it waits. Same replies as stock.
#[test]
fn ric_dic_concurrent_writers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let state = "select c.relname, i.indisvalid, i.indisready from pg_index i \
                 join pg_class c on c.oid = i.indexrelid where i.indrelid = 'ri'::regclass \
                 order by 1";
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table ri (id int primary key, v text)")),
        (
            0,
            Run("insert into ri select g, 'x' from generate_series(1, 10) g"),
        ),
        (
            0,
            Run(
                "create function lck(int) returns int immutable language plpgsql as $$ \
                 begin if current_setting('ri.stall', true) = 'on' then \
                 perform pg_advisory_lock_shared(7); perform pg_advisory_unlock_shared(7); \
                 end if; return $1; end $$",
            ),
        ),
        (0, Run("create index ri_lck on ri (lck(id))")),
        // only the reindexing session's build stalls
        (2, Run("set ri.stall = on")),
        (3, Run("select pg_advisory_lock(7)")),
        (1, Run("begin")),
        (1, Run("insert into ri values (1000, 'a')")),
        (2, Blocks("reindex table concurrently ri")),
        (0, Run("insert into ri values (11, 'b')")),
        (0, Run("update ri set v = 'c' where id = 1")),
        (1, Run("commit")),
        (2, Pending),
        (0, Run(state)),
        (0, Run("begin")),
        (0, Run("insert into ri values (2000, 'd')")),
        (3, Run("select pg_advisory_unlock(7)")),
        (2, Pending),
        (0, Run("insert into ri values (3000, 'e')")),
        (0, Run("update ri set v = 'f' where id = 2")),
        (0, Run("commit")),
        (2, Await),
        (0, Run(state)),
        (
            0,
            Run(
                "select conname, conindid::regclass from pg_constraint where conrelid = 'ri'::regclass",
            ),
        ),
        (0, Run("set enable_seqscan = off")),
        (0, Run("set enable_bitmapscan = off")),
        (
            0,
            Run("explain (costs off) select sum(id) from ri where lck(id) >= 0"),
        ),
        (
            0,
            Run("select count(*), sum(id) from ri where lck(id) >= 0"),
        ),
        (0, Run("select count(*), sum(id) from ri where id >= 0")),
        (0, Run("select v from ri where id = 3000")),
        (1, Run("begin")),
        (1, Run("insert into ri values (4000, 'g')")),
        (2, Blocks("drop index concurrently ri_lck")),
        (0, Run("insert into ri values (5000, 'h')")),
        (0, Run(state)),
        (1, Run("commit")),
        (2, Await),
        (0, Run(state)),
        (0, Run("select count(*), sum(id) from ri where id >= 0")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 4, steps), lock_steps(&ours, 4, steps));
    assert!(
        a.iter().filter(|l| l.contains("blocks: true")).count() == 2,
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-28: CREATE INDEX CONCURRENTLY, REINDEX INDEX CONCURRENTLY and DROP
/// INDEX CONCURRENTLY on hash, GiST, SP-GiST, GIN and BRIN indexes block
/// no writer: rows written while the index is built (its build stalls on
/// an advisory lock in the expression) and once it is ready are found
/// through it afterwards (index and bitmap scans only; BRIN finds a
/// value only if its range summary covers it). Same replies as stock.
#[test]
fn cic_ric_other_ams_concurrent_writers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    fn s(x: String) -> &'static str {
        Box::leak(x.into_boxed_str())
    }
    // (am, index expression, a condition on it matching value n)
    let ams: &[(&str, &str, &str)] = &[
        ("hash", "lck(id)", "lck(id) = n"),
        (
            "gist",
            "point(lck(id), 0)",
            "point(lck(id), 0) <@ box(point(n, -1), point(n, 1))",
        ),
        (
            "spgist",
            "point(lck(id), 0)",
            "point(lck(id), 0) <@ box(point(n, -1), point(n, 1))",
        ),
        ("gin", "(array[lck(id)])", "array[lck(id)] @> array[n]"),
        ("brin", "lck(id)", "lck(id) = n"),
    ];
    let mut steps: Vec<(usize, Lk)> = vec![
        (
            0,
            Run(
                "create function lck(int) returns int immutable language plpgsql as $$ \
                 begin if current_setting('ri.stall', true) = 'on' then \
                 perform pg_advisory_lock_shared(7); perform pg_advisory_unlock_shared(7); \
                 end if; return $1; end $$",
            ),
        ),
        // only the DDL session's builds stall
        (2, Run("set ri.stall = on")),
        (0, Run("set enable_seqscan = off")),
    ];
    for &(am, expr, cond) in ams {
        let t = format!("t_{am}");
        let ix = format!("{t}_ix");
        let state = s(format!(
            "select c.relname, i.indisvalid, i.indisready, i.indislive from pg_index i \
             join pg_class c on c.oid = i.indexrelid where i.indrelid = '{t}'::regclass order by 1"
        ));
        steps.push((0, Run(s(format!("create table {t} (id int, v text)")))));
        steps.push((
            0,
            Run(s(format!(
                "insert into {t} select g, 'x' from generate_series(1, 10) g"
            ))),
        ));
        let ddl = [
            format!("create index concurrently {ix} on {t} using {am} ({expr})"),
            format!("reindex index concurrently {ix}"),
        ];
        for (k, ddl) in ddl.into_iter().enumerate() {
            let b = 1000 * (4 * k as i32 + 1);
            let check = s(format!(
                "select n, (select count(*) from {t} where {cond}) from \
                 unnest(array[1, 2, 11, {}, {}, {}, {}]) n",
                b,
                b + 100,
                b + 1000,
                b + 2000
            ));
            steps.extend([
                (3, Run("select pg_advisory_lock(7)")),
                (1, Run("begin")),
                (1, Run(s(format!("insert into {t} values ({b}, 'a')")))),
                (2, Blocks(s(ddl))),
                (
                    0,
                    Run(s(format!("insert into {t} values ({}, 'b')", b + 100))),
                ),
                (0, Run(s(format!("update {t} set v = 'c' where id = 1")))),
                (1, Run("commit")),
                (2, Pending),
                (0, Run(state)),
                (0, Run("begin")),
                (
                    0,
                    Run(s(format!("insert into {t} values ({}, 'd')", b + 1000))),
                ),
                (3, Run("select pg_advisory_unlock(7)")),
                (2, Pending),
                (
                    0,
                    Run(s(format!("insert into {t} values ({}, 'e')", b + 2000))),
                ),
                (0, Run(s(format!("update {t} set v = 'f' where id = 2")))),
                (0, Run("commit")),
                (2, Await),
                (0, Run(state)),
                (0, Run(s(format!("explain (costs off) {check}")))),
                (0, Run(check)),
            ]);
        }
        steps.extend([
            (1, Run("begin")),
            (1, Run(s(format!("insert into {t} values (9000, 'g')")))),
            (2, Blocks(s(format!("drop index concurrently {ix}")))),
            (0, Run(s(format!("insert into {t} values (9100, 'h')")))),
            (0, Run(state)),
            (1, Run("commit")),
            (2, Await),
            (0, Run(state)),
        ]);
    }
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 4, &steps), lock_steps(&ours, 4, &steps));
    assert!(
        a.iter().filter(|l| l.contains("blocks: true")).count() == 3 * ams.len(),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-49: a REINDEX CONCURRENTLY whose index expression drops another
/// index never waits for its own session's locks: dropping an index the
/// REINDEX works on fails as in use (the relations are pinned while the
/// copies are built), dropping one it doesn't touch goes ahead. Same
/// replies as stock (create_index regress).
#[test]
fn ric_self_lock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let state = "select c.relname, i.indisvalid from pg_index i \
                 join pg_class c on c.oid = i.indexrelid where i.indrelid = 'rs'::regclass \
                 order by 1";
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table rs (i int)")),
        (0, Run("insert into rs values (1)")),
        (
            0,
            Run("create function rs_f() returns void language plpgsql as \
                 'begin drop index if exists public.rs_ind2; end'"),
        ),
        (
            0,
            Run(
                "create function rs_im(int) returns int language plpgsql immutable as \
                 'begin perform public.rs_f(); return $1; end'",
            ),
        ),
        (0, Run("create index rs_ind1 on rs (rs_im(i))")),
        (0, Run("create index rs_ind2 on rs (i)")),
        (0, Run("reindex table concurrently rs")),
        (0, Run(state)),
        (0, Run("reindex index concurrently rs_ind2")),
        (0, Run("reindex index concurrently rs_ind1")),
        (0, Run("reindex index concurrently rs_ind2")),
        (0, Run(state)),
        (0, Run("drop table rs")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 1, steps), lock_steps(&ours, 1, steps));
    assert!(
        a.iter().any(|l| l.contains("being used by active queries")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-45: REINDEX TABLE CONCURRENTLY rebuilds a TOAST index in phases
/// too, blocking no writer: an out-of-line value written once the new
/// TOAST index is ready (and not committed when it is validated) goes
/// into it as well, so it reads back through the new index. Same replies
/// as stock.
#[test]
fn ric_toast_concurrent_writers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    macro_rules! big {
        ($id:literal) => {
            concat!(
                "insert into rt select ",
                $id,
                ", string_agg(g::text || random()::text, '') from generate_series(1, 500) g"
            )
        };
    }
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table rt (id int primary key, data text)")),
        (0, Run(big!(1))),
        (1, Run("begin")),
        (1, Run(big!(2))),
        // waits for session 1 before building the copies
        (2, Blocks("reindex table concurrently rt")),
        (3, Run("begin")),
        (3, Run(big!(3))),
        (1, Run("commit")),
        // built and ready; waits for session 3 before validating
        (2, Pending),
        (4, Run("begin")),
        (4, Run(big!(4))),
        (0, Run(big!(5))),
        (3, Run("commit")),
        // validated and swapped; waits for session 4 before the old die
        (2, Pending),
        (4, Run("commit")),
        (2, Await),
        (0, Run("select id, length(data) > 5000 from rt order by id")),
        (
            0,
            Run(
                "select count(*), bool_and(i.indisvalid and i.indisready) from pg_index i \
                 join pg_class c on i.indrelid = c.reltoastrelid where c.relname = 'rt'",
            ),
        ),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 5, steps), lock_steps(&ours, 5, steps));
    assert!(
        a.iter().filter(|l| l.contains("blocks: true")).count() == 1,
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// `sql/ddl_sweep_g.sql` (P1-241: system-class checks, array type rename,
/// partition DROP COLUMN ONLY, concurrent detach, view updatability) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn ddl_sweep_g() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/ddl_sweep_g.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "ddl_sweep_g.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/constraints.sql` (P1-30: CHECK, PRIMARY KEY and UNIQUE constraints,
/// their catalog rows, ALTER TABLE ADD/DROP/VALIDATE CONSTRAINT, inheritance,
/// INSERT ... ON CONFLICT) through `difftest`, simple protocol: zero
/// differences.
#[test]
fn constraints() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/constraints.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "constraints.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 200, "{sum:?}");
}

/// `sql/sequences.sql` (P1-29: sequences, serial, identity columns)
/// through `difftest`, simple and extended protocol, each on fresh
/// folders: zero differences.
#[test]
fn sequences() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/sequences.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let mut out = Vec::new();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let sum =
            difftest::compare(&mut a, &mut b, &script, "sequences.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 200, "{sum:?}");
    }
}

/// `sql/identity_partitioned.sql` (P1-167: identity columns on partitioned tables, unlogged
/// identity sequences)
/// through `difftest`, simple and extended protocol, each on fresh
/// folders: zero differences.
#[test]
fn identity_partitioned() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/identity_partitioned.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let mut out = Vec::new();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "identity_partitioned.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 90, "{sum:?}");
    }
}

/// Sequences made by ours are read (and advanced) by stock on the same
/// folder, and the other way round.
#[test]
fn sequences_across_servers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    let out = ours.psql(&[
        "-c",
        "create sequence q1 start 10 cache 5; create sequence q2 as smallint increment -2",
        "-c",
        "select nextval('q1'), nextval('q1'), nextval('q2')",
        "-c",
        "create table st (id serial, g int generated always as identity, v text)",
        "-c",
        "insert into st (v) values ('a'), ('b')",
        "-c",
        "alter sequence q2 restart with -100",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    stock_on_our_folder(&bin, &mut ours);
    let out = ours.psql(&[
        "-c",
        "select * from q1",
        "-c",
        "select nextval('q2')",
        "-c",
        "select last_value, is_called from q2",
        "-c",
        "insert into st (v) values ('c')",
        "-c",
        "select * from st order by id",
        "-c",
        "select seqrelid::regclass, seqtypid::regtype, seqstart, seqincrement, seqcache from pg_sequence order by 1",
    ]);
    // stock sees ours: q1 was drawn twice (10, 11) with a cache of 5, q2
    // restarted
    assert!(!out.contains("ERROR"), "{out}");
    assert!(out.contains("-100"), "{out}");
    assert!(out.contains(" 3 | 3 | c"), "{out}");
    drop(ours);

    // And ours reads a folder stock wrote.
    let stock = Server::start(&bin, true, next_tag());
    let out = stock.psql(&[
        "-c",
        "create sequence r1 start 5; create table sr (id serial, g int generated by default as identity)",
        "-c",
        "select nextval('r1'), nextval('r1')",
        "-c",
        "insert into sr default values; insert into sr default values",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    let dir = stock.dir.clone();
    let port = stock.port;
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(dir.join("data"))
        .args(["-m", "fast", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    let mut ours = Server {
        bin: bin.clone(),
        dir,
        port,
        child: None,
    };
    ours.child = Some(
        Command::new(env!("CARGO_BIN_EXE_ferrogres"))
            .arg("-D")
            .arg(ours.dir.join("data"))
            .args([
                "-p",
                &port.to_string(),
                "-c",
                "listen_addresses=",
                "-c",
                "ferrogres.allow_classical_crypto=on",
                "-k",
            ])
            .arg(&ours.dir)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ours.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = ours.psql(&[
        "-c",
        "select nextval('r1')",
        "-c",
        "select last_value, log_cnt, is_called from r1",
        "-c",
        "insert into sr default values",
        "-c",
        "select * from sr order by id",
        "-c",
        "select pg_get_serial_sequence('sr', 'id'), pg_get_serial_sequence('sr', 'g')",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    assert!(out.contains(" 7 "), "{out}");
    assert!(out.contains("public.sr_id_seq"), "{out}");
    // (`ours` and `stock` share a folder: dropping `ours` kills it and removes it.)
}

/// `sql/indexscan.sql` (P2-4b: index, index-only and bitmap scans chosen
/// by cost; plans with and without costs, and results) through
/// `difftest`, simple protocol: zero differences.
#[test]
fn indexscan() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/indexscan.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "indexscan.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 120, "{sum:?}");
}

/// `sql/catalog_indexscan.sql` (P1-205: index scans on system catalogs:
/// plans, LIKE/regex prefixes on name columns, and results equal to a seq
/// scan's through HOT chains, DDL, rollback, shared catalogs, catalog DML,
/// REINDEX and VACUUM FULL) through `difftest`: zero differences.
#[test]
fn catalog_indexscan() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/catalog_indexscan.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "catalog_indexscan.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 100, "{sum:?}");
}

/// `sql/catalog_dml.sql` (P2-52: a session's own UPDATE / INSERT / DELETE
/// on pg_class, pg_statistic, pg_attribute, pg_proc, pg_type, pg_inherits
/// shows to its next command and goes away on ROLLBACK [TO SAVEPOINT])
/// through `difftest`, then a second session sees the committed changes:
/// zero differences.
#[test]
fn catalog_dml() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    for (name, sql) in [
        ("catalog_dml.sql", include_str!("sql/catalog_dml.sql")),
        (
            "second session",
            "explain select * from cd; explain select * from cd where b = 3; \
             select * from cd2; select cdf(); select '(1)'::cdt;",
        ),
    ] {
        let script = difftest::split::split(sql);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let sum = difftest::compare(&mut a, &mut b, &script, name, &opts, &mut out).unwrap();
        assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    }
}

/// `sql/inplace_stats.sql` (P2-53: ANALYZE / VACUUM / CREATE INDEX's
/// in-place pg_class updates show at once and survive ROLLBACK [TO
/// SAVEPOINT]), then a second session's view while an ANALYZE's
/// transaction is open and after its rollback, through `difftest`: zero
/// differences.
#[test]
fn inplace_stats() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let connect = || {
        let a = difftest::Session::connect(config(&stock)).unwrap();
        let b = difftest::Session::connect(config(&ours)).unwrap();
        (a, b)
    };
    let mut first = connect();
    let mut second = connect();
    let peek = "explain select * from ip; explain select * from ip where a < 6000; \
                select reltuples from pg_class where oid = 'ip'::regclass;";
    for (one, name, sql) in [
        (
            true,
            "inplace_stats.sql",
            include_str!("sql/inplace_stats.sql"),
        ),
        (false, "second session, open", peek),
        (true, "rollback", &format!("rollback; {peek}")),
        (false, "second session, after", peek),
    ] {
        let (a, b) = if one { &mut first } else { &mut second };
        let script = difftest::split::split(sql);
        let sum = difftest::compare(a, b, &script, name, &opts, &mut out).unwrap();
        assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    }
}

/// `sql/rowcompare_index.sql` (P1-197: row comparisons as btree index
/// conditions: truncated / commuted rows, NULLs, DESC and NULLS FIRST
/// columns, cross-type operators, index, index-only and bitmap scans,
/// joins) through `difftest`: zero differences.
#[test]
fn rowcompare_index() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/rowcompare_index.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "rowcompare_index.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 100, "{sum:?}");
}

/// `sql/gist.sql` (P4-2: GiST indexes for point, box, polygon, circle
/// and range opclasses; builds, index/bitmap/KNN scans, plans with and
/// without costs) through `difftest`: zero differences.
#[test]
fn gist() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/gist.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "gist.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 100, "{sum:?}");
}

/// P1-366: `sql/gist_tsvector.sql` (~1500-row tsvector GiST indexes, built
/// and inserted into, default and `siglen = 20`) has stock's tree: every
/// page's md5 (but the LSN) matches.
#[test]
fn gist_tsvector_pages() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/gist_tsvector.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "gist_tsvector.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/access_methods.sql` (P1-174: index AMs made on built-in handlers,
/// table AMs: CREATE ... USING, default_table_access_method, SET ACCESS
/// METHOD, dependencies) through `difftest`: zero differences.
#[test]
fn access_methods() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/access_methods.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "access_methods.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements >= 80, "{sum:?}");
}

/// `sql/hash_index.sql` (P4-3: hash indexes: builds, splits, overflow
/// pages, index/bitmap scans, VACUUM, REINDEX, TRUNCATE, plans with and
/// without costs, errors) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn hash_index() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/hash_index.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "hash_index.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/spgist.sql` (P4-4: SP-GiST point, text, box and polygon
/// opclasses: builds, inserts, index/bitmap/ordered scans, VACUUM,
/// REINDEX, TRUNCATE, plans with and without costs, errors) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn spgist() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/spgist.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "spgist.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/spgist_inet_range.sql` (P4-4b: SP-GiST inet_ops and range_ops, every
/// strategy compared with seq scans, plans, index-only scans, VACUUM,
/// REINDEX) through `difftest`, simple and extended protocol: zero
/// differences.
#[test]
fn spgist_inet_range() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/spgist_inet_range.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "spgist_inet_range.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 50, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-135: `sql/like_index.sql` (index conditions from LIKE, regex,
/// `starts_with` and `^@`: btree range quals, `=` for exact patterns,
/// SP-GiST `^@`) through `difftest`: zero differences.
#[test]
fn like_index_conditions() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/like_index.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "like_index.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements >= 40, "{sum:?}");
}

/// P1-135: VACUUM's heap and index files are stock's. `sql/vacuum_oracle.sql`
/// (deletes, VACUUM, inserts that reuse the freed space, on a table with
/// btree, hash and GIN indexes, and one without indexes) on stock and on
/// ferrogres; stock opens our folder and sees the same `pg_class` stats,
/// file sizes, free space map (`pg_freespacemap`), row placement, index
/// scans and `bt_index_check(heapallindexed)` as in its own.
#[test]
fn vacuum_files() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "vacuum_oracle.sql"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let check = |s: &Server| -> String {
        // (stock warns, with context, about catalog indexes it uses)
        s.psql(&["-c", "create extension if not exists pageinspect"]);
        (s.psql(&["-f", "vacuum_oracle_check.sql"]).lines())
            .filter(|l| !l.contains("despite IgnoreSystemIndexes"))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    stock_on_our_folder(&bin, &mut ours);
    let (want, got) = (check(&stock), check(&ours));
    // btree pages deleted (d2_id) and recycled (d_id's FSM)
    let deleted = want
        .lines()
        .any(|l| l.split('|').nth(1).map(str::trim) == Some("d"));
    assert!(
        want.contains("1733 | 2765633")
            && deleted
            && want.contains(" d_id |")
            && want.contains(" bp_k  |     2 |")
            && !want.contains("ERROR"),
        "{want}"
    );
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-141: XID wraparound safety, side by side with stock. `pg_resetwal
/// -x` moves the next xid (as upstream's xid_wraparound test module's
/// `consume_xids` would, only faster) to 3 short of the stop limit: three
/// inserts warn, the fourth fails with the stop limit's ERROR; VACUUM
/// FREEZE of every database (no xid needed) advances `datfrozenxid`,
/// truncates `pg_xact` and lifts the limit. Twice more and the counter
/// wraps past 2^32 (epoch 1): the frozen rows are still there. Then stock
/// opens our folder and `verify_heapam` finds nothing wrong (no xid before
/// `relfrozenxid`, none whose `pg_xact` is gone).
#[test]
fn xid_wraparound() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let setup = [
        "-c",
        "create table wt (id int4, t text) with (autovacuum_enabled = off)",
        "-c",
        "insert into wt select g, md5(g::text) from generate_series(1, 3000) g",
        "-c",
        "create index wt_id on wt (id)",
        "-c",
        "delete from wt where id % 10 = 0",
        "-c",
        "update wt set t = 'u' where id % 7 = 0",
        "-c",
        "alter database template0 allow_connections true",
    ];
    let rows = "select count(*), sum(id), count(*) filter (where t = 'u') from wt";
    let freeze_all = |s: &Server| -> String {
        let mut out = String::new();
        for db in ["postgres", "template1", "template0"] {
            out += &s.psql(&["-d", db, "-c", "vacuum freeze"]);
        }
        out
    };
    let mut outs = [String::new(), String::new()];
    for (k, (s, is_stock)) in [(&mut stock, true), (&mut ours, false)]
        .into_iter()
        .enumerate()
    {
        let out = s.psql(&setup);
        assert!(!out.contains("ERROR"), "{out}");
        let data = s.dir.join("data");
        // Moves the next xid to `xid` of `epoch` (and gives pg_xact the
        // segment it lands in).
        let reset = |s: &mut Server, epoch: u32, xid: u32| {
            stop(&bin, s);
            let seg = data.join(format!("pg_xact/{:04X}", xid / (32768 * 32)));
            if !seg.exists() {
                std::fs::write(&seg, vec![0u8; 8192 * 32]).unwrap();
            }
            let st = Command::new(bin.join("pg_resetwal"))
                .arg("-D")
                .arg(&data)
                .args(["-e", &epoch.to_string(), "-x", &xid.to_string()])
                .output()
                .unwrap();
            assert!(
                st.status.success(),
                "{}",
                String::from_utf8_lossy(&st.stderr)
            );
            restart(&bin, s, is_stock);
        };
        let oldest = |s: &Server| -> u32 {
            s.psql(&["-c", "checkpoint"]);
            controldata(&bin, &data, "Latest checkpoint's oldestXID:")
                .parse()
                .unwrap()
        };
        let o = &mut outs[k];
        // round 1: up to the stop limit (varsup.c SetTransactionIdLimit)
        let wrap = oldest(s).wrapping_add(u32::MAX >> 1);
        let stop_limit = wrap - 3_000_000;
        reset(s, 0, stop_limit - 3);
        *o += &s.psql(&[
            "-c",
            "insert into wt values (-1, 'a')",
            "-c",
            "insert into wt values (-2, 'b')",
            "-c",
            "insert into wt values (-3, 'c')",
            "-c",
            "insert into wt values (-4, 'd')",
            "-c",
            rows,
        ]);
        *o += &freeze_all(s);
        *o += &s.psql(&[
            "-c",
            "insert into wt values (-4, 'd')",
            "-c",
            rows,
            "-c",
            "select datname, age(datfrozenxid) < 100 from pg_database order by 1",
        ]);
        let mut xact: Vec<String> = (std::fs::read_dir(data.join("pg_xact")).unwrap())
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        xact.sort();
        *o += &format!("pg_xact: {xact:?}\n");
        // round 2: nearly 2^31 on
        let next = oldest(s).wrapping_add(u32::MAX >> 1) - 3_000_100;
        reset(s, 0, next);
        *o += &freeze_all(s);
        // round 3: past 2^32
        let next = oldest(s).wrapping_add(50_000_000);
        assert!(next < 1_000_000_000, "{next}");
        reset(s, 1, next);
        *o += &s.psql(&[
            "-c",
            "insert into wt values (-5, 'e')",
            "-c",
            rows,
            "-c",
            "select txid_current() >> 32 as epoch",
            "-c",
            "set enable_seqscan = off",
            "-c",
            "select count(*), sum(id) from wt where id between 100 and 2000",
        ]);
    }
    assert!(
        outs[0].contains("must be vacuumed within 3000003 transactions")
            && outs[0].contains("not accepting commands")
            && outs[0].contains(" epoch \n-------\n     1"),
        "{}",
        outs[0]
    );
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
    // stock on our folder: the same rows, and nothing amiss with xids
    stock_on_our_folder(&bin, &mut ours);
    let check = [
        "-c",
        "create extension if not exists amcheck",
        "-c",
        rows,
        "-c",
        "select count(*) from verify_heapam('wt')",
        "-c",
        "select bt_index_check('wt_id', true)",
        "-c",
        "vacuum freeze wt",
    ];
    let (want, got) = (stock.psql(&check), ours.psql(&check));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// Appends `conf` to `s`'s postgresql.conf and restarts it with its server
/// log kept; the log file.
fn reconfigure_logged(bin: &Path, s: &mut Server, stock: bool, conf: &str) -> PathBuf {
    stop(bin, s);
    let path = s.dir.join("data/postgresql.conf");
    let c = std::fs::read_to_string(&path).unwrap() + conf;
    std::fs::write(&path, c).unwrap();
    if stock {
        restart(bin, s, true);
        return s.dir.join("log");
    }
    s.child = Some(spawn_ours(s));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !s.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    s.dir.join("ferro.log")
}

/// Reads `log` until it contains `want`, for at most `secs` seconds.
fn wait_log(log: &Path, want: &str, secs: u64) -> String {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let t = std::fs::read_to_string(log).unwrap_or_default();
        if t.contains(want) || Instant::now() > deadline {
            return t;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Runs `sql` on `s` until its output contains `want`, for at most
/// `secs` seconds; the last output.
fn poll(s: &Server, sql: &str, want: &str, secs: u64) -> String {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let out = s.psql(&["-At", "-c", sql]);
        if out.contains(want) || Instant::now() > deadline {
            return out;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The session lines of a server log (those the prefix's `%q` lets through:
/// they start with `<`), durations masked.
fn session_log_lines(text: &str) -> String {
    let mut out = String::new();
    for l in text.lines().filter(|l| l.starts_with('<')) {
        match l.find("duration: ") {
            Some(i) => {
                let rest = &l[i + 10..];
                let end = rest.find(" ms").unwrap_or(0);
                out += &format!("{}duration: # ms{}\n", &l[..i], &rest[end + 3..]);
            }
            None => match l.find("session time: ") {
                // log_disconnections: the elapsed time varies
                Some(i) => {
                    let rest = &l[i + 14..];
                    let end = rest.find(' ').unwrap_or(0);
                    out += &format!("{}session time: #{}\n", &l[..i], &rest[end..]);
                }
                None => out += &format!("{l}\n"),
            },
        }
    }
    out
}

/// P9-8: log_line_prefix (%u %d %a %h %e %b %l, %q), the STATEMENT and
/// HINT lines, log_error_verbosity, log_min_error_statement, log_statement
/// (mod) and log_min_duration_statement, on stock and ours: the same lines.
#[test]
fn log_line_prefix_and_statements() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut logs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(
            &bin,
            s,
            is_stock,
            "log_line_prefix = '%q<%u|%d|%a|%h|%e|%b|%l> '\nlog_statement = 'mod'\n\
             log_disconnections = on\n",
        );
        s.psql(&[
            "-c",
            "create table lg (a int)",
            "-c",
            "insert into lg values (1)",
            "-c",
            "select * from lg",
            "-c",
            "select 1/0",
            "-c",
            "create table lg (a int)",
            "-c",
            "select * from nosuch",
            "-c",
            "select pg_current_logfile('x')",
            "-c",
            "set log_error_verbosity = terse",
            "-c",
            "select pg_current_logfile('x')",
            "-c",
            "set log_min_error_statement = panic",
            "-c",
            "select 1/0",
            "-c",
            "reset log_min_error_statement",
            "-c",
            "set log_min_duration_statement = 0",
            "-c",
            "select 2",
            "-c",
            "set log_statement = 'all'",
            "-c",
            "select 3",
        ]);
        stop(&bin, s);
        logs.push(session_log_lines(
            &std::fs::read_to_string(&log).unwrap_or_default(),
        ));
    }
    assert!(logs[0].contains("<postgres|postgres|psql|[local]|00000|client backend|1> LOG:  statement: create table lg (a int)\n"), "{}", logs[0]);
    assert!(
        logs[0].contains("HINT:  The supported log formats"),
        "{}",
        logs[0]
    );
    assert!(
        logs[0].contains("duration: # ms  statement: select 2\n"),
        "{}",
        logs[0]
    );
    assert!(
        logs[0].contains("LOG:  statement: select 3\n"),
        "{}",
        logs[0]
    );
    assert!(
        logs[0].contains(
            "LOG:  disconnection: session time: # user=postgres database=postgres host=[local]\n"
        ),
        "{}",
        logs[0]
    );
    assert!(logs[0] == logs[1], "{}", first_diff(&logs[0], &logs[1]));
}

/// P9-8: the time, pid, session and client escapes of log_line_prefix
/// (%m %t %p %n %s %c %r %x %v %Q %P %%), on stock and ours: the same
/// shape once the timestamps, pid and session ids are masked.
#[test]
fn log_line_prefix_escapes() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut logs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(
            &bin,
            s,
            is_stock,
            "log_line_prefix = '%q%m|%t|%p|%n|%s|%c|%r|%x|%v|%Q|%P|%%|%e|'\n",
        );
        s.psql(&["-c", "select 1/0"]);
        stop(&bin, s);
        let text = std::fs::read_to_string(&log).unwrap_or_default();
        let line = text
            .lines()
            .find(|l| l.contains("ERROR:  division by zero"))
            .unwrap_or_else(|| panic!("no error line: {text}"))
            .to_string();
        let f: Vec<&str> = line.splitn(14, '|').collect();
        assert_eq!(f.len(), 14, "{line}");
        let (m, t, p, n, st, c) = (f[0], f[1], f[2], f[3], f[4], f[5]);
        assert!(
            m.len() >= 25
                && m.as_bytes()[19] == b'.'
                && t.len() == m.len() - 4
                && t.as_bytes()[19] == b' ',
            "{line}"
        );
        assert!(p.parse::<u32>().is_ok(), "{line}");
        assert!(
            n.split_once('.')
                .is_some_and(|(a, b)| a.parse::<u64>().is_ok() && b.len() == 3),
            "{line}"
        );
        assert!(st.len() == t.len(), "{line}");
        assert!(
            c.split_once('.')
                .is_some_and(|(a, b)| u64::from_str_radix(a, 16).is_ok()
                    && u32::from_str_radix(b, 16).is_ok()),
            "{line}"
        );
        // r, x, (v masked), Q, P, %, e
        logs.push(format!(
            "{}|{}|{}|{}|{}|{}|{}",
            f[6], f[7], f[9], f[10], f[11], f[12], f[13]
        ));
    }
    assert_eq!(logs[0], "[local]|0|0||%|22012|ERROR:  division by zero");
    assert_eq!(logs[0], logs[1]);
}

/// One CSV record's fields (RFC 4180, as csvlog writes them).
fn csv_fields(l: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    let mut it = l.chars().peekable();
    while let Some(c) = it.next() {
        match (c, quoted) {
            ('"', true) if it.peek() == Some(&'"') => {
                cur.push('"');
                it.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => out.push(std::mem::take(&mut cur)),
            (c, _) => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// A jsonlog line with the values that differ between runs masked.
fn json_masked(l: &str) -> String {
    let mut s = l.to_string();
    for key in ["timestamp", "pid", "session_id", "session_start", "vxid"] {
        let pat = format!("\"{key}\":");
        if let Some(i) = s.find(&pat) {
            let v = i + pat.len();
            let b = s.as_bytes();
            let end = if b[v] == b'"' {
                let mut j = v + 1;
                while b[j] != b'"' {
                    j += if b[j] == b'\\' { 2 } else { 1 };
                }
                j + 1
            } else {
                v + s[v..].find([',', '}']).unwrap()
            };
            s.replace_range(v..end, "#");
        }
    }
    s
}

/// Polls pg_current_logfile(`kind`) until it differs from `old`.
fn poll_file(s: &Server, kind: &str, old: &str) -> bool {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let out = s.psql(&["-At", "-c", &format!("select pg_current_logfile('{kind}')")]);
        if out.trim() != old && out.contains("lc-") {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// P9-8: the logging collector with log_destination = stderr, csvlog and
/// jsonlog, on stock and ours: the same records in the three files (times,
/// pids and session ids masked), pg_current_logfile and current_logfiles,
/// and pg_rotate_logfile() starts new files.
#[test]
fn logging_collector_files() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        reconfigure_logged(
            &bin,
            s,
            is_stock,
            "logging_collector = on\nlog_destination = 'stderr,csvlog,jsonlog'\n\
             log_filename = 'lc-%H%M%S.log'\nlog_line_prefix = '%q<%u|%e> '\n",
        );
        let data = s.dir.join("data");
        let file = |kind: &str| -> String {
            let sql = format!("select pg_current_logfile('{kind}')");
            let out = poll(s, &sql, "lc-", 20);
            out.lines()
                .find(|l| l.contains("lc-"))
                .unwrap_or("")
                .to_string()
        };
        let mut out = String::new();
        s.psql(&["-c", "select 1/0", "-c", "select pg_current_logfile('x')"]);
        let (e, c, j) = (file("stderr"), file("csvlog"), file("jsonlog"));
        let digits = |p: &str| {
            p.chars()
                .filter(|c| !c.is_ascii_digit())
                .collect::<String>()
        };
        out += &format!("{} {} {}\n", digits(&e), digits(&c), digits(&j));
        let cur = std::fs::read_to_string(data.join("current_logfiles")).unwrap();
        out += &format!("{}\n", digits(&cur));
        let text = wait_log(&data.join(&e), "supported log formats", 20);
        out += &session_log_lines(&text);
        let csv = wait_log(&data.join(&c), "supported log formats", 20);
        for l in csv
            .lines()
            .filter(|l| l.contains("division by zero") || l.contains("is not supported"))
        {
            let mut f = csv_fields(l);
            for i in [0, 3, 5, 8, 9] {
                f[i] = "#".into();
            }
            out += &format!("csv {f:?}\n");
        }
        let json = wait_log(&data.join(&j), "supported log formats", 20);
        for l in json
            .lines()
            .filter(|l| l.contains("division by zero") || l.contains("is not supported"))
        {
            out += &format!("json {}\n", json_masked(l));
        }
        // rotation: a new file name once the clock has moved on
        std::thread::sleep(Duration::from_millis(1200));
        let r = s.psql(&["-At", "-c", "select pg_rotate_logfile()"]);
        out += &format!("rotate {}", r.trim());
        let moved = poll_file(s, "stderr", &e);
        out += &format!(" moved {moved}\n");
        outs.push(out);
    }
    assert!(
        outs[0].contains("<postgres|22012> ERROR:  division by zero\n"),
        "{}",
        outs[0]
    );
    assert!(outs[0].ends_with("rotate t moved true\n"), "{}", outs[0]);
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// A checkpoint report with its numbers masked: runs of digits become `#`,
/// and the LSNs at the end are cut.
fn mask_checkpoint_line(l: &str) -> String {
    let l = l.split("; lsn=").next().unwrap();
    let mut out = String::new();
    for c in l.chars() {
        if c.is_ascii_digit() {
            if !out.ends_with('#') {
                out.push('#');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// P9-8: log_checkpoints, on stock and ours: the "checkpoint starting: time"
/// and "checkpoint complete" lines of a timed checkpoint, numbers masked.
#[test]
fn log_checkpoints_lines() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut logs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(
            &bin,
            s,
            is_stock,
            "log_checkpoints = on\ncheckpoint_timeout = 30\n",
        );
        s.psql(&[
            "-c",
            "create table cpl as select generate_series(1, 1000) a",
        ]);
        logs.push(log);
    }
    let mut got = Vec::new();
    for log in &logs {
        let text = wait_log(log, "checkpoint complete: wrote", 90);
        let lines: Vec<String> = text
            .lines()
            .filter(|l| {
                l.contains("checkpoint starting: time") || l.contains("checkpoint complete: wrote")
            })
            .map(|l| mask_checkpoint_line(l.split_once("LOG:  ").map_or(l, |x| x.1)))
            .collect();
        got.push(lines.into_iter().take(2).collect::<Vec<_>>());
    }
    assert_eq!(got[0].len(), 2, "{:?}", got[0]);
    assert_eq!(got[0][0], "checkpoint starting: time");
    assert_eq!(got[0], got[1]);
}

/// P9-8: without the collector pg_current_logfile() is NULL and
/// pg_rotate_logfile() warns, on stock and ours.
#[test]
fn log_rotate_without_collector() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let q = [
        "-c",
        "select pg_current_logfile() is null",
        "-c",
        "select pg_rotate_logfile()",
    ];
    let want = stock.psql(&q);
    assert!(
        want.contains("WARNING:  rotation not possible because log collection not active"),
        "{want}"
    );
    assert_eq!(want, ours.psql(&q));
}

/// P2-64: autovacuum (autovacuum_naptime = 1s), on stock and ours: after
/// a DELETE the table is vacuumed (no dead tuples left, last_autovacuum
/// set) and analyzed (reltuples = the live rows), and pg_stat_activity
/// shows the launcher. The table's log_autovacuum_min_duration and
/// log_autoanalyze_min_duration = 0 log both reports (P2-65).
#[test]
fn autovacuum_cleans() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(&bin, s, is_stock, "autovacuum_naptime = 1\n");
        let out = s.psql(&[
            "-c",
            "create table av (a int, b text) with \
             (log_autovacuum_min_duration = 0, log_autoanalyze_min_duration = 0)",
            "-c",
            "insert into av select g, md5(g::text) from generate_series(1, 2000) g",
            "-c",
            "delete from av where a <= 1000",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        let check = "select last_autovacuum is not null, last_autoanalyze is not null, \
                     n_dead_tup, n_live_tup, autovacuum_count > 0, reltuples \
                     from pg_stat_user_tables join pg_class using (relname) where relname = 'av'";
        let mut out = poll(s, check, "t|t|0|1000|t|1000", 60);
        out += &s.psql(&[
            "-At",
            "-c",
            "select backend_type from pg_stat_activity where backend_type = 'autovacuum launcher'",
        ]);
        let vac = "LOG:  automatic vacuum of table \"postgres.public.av\": index scans: 0\n";
        let ana = "LOG:  automatic analyze of table \"postgres.public.av\"\n";
        wait_log(&log, vac, 20);
        let text = wait_log(&log, ana, 20);
        for want in [vac, ana, "\n\tbuffer usage: "] {
            out += &format!("{}: {}\n", want.trim(), text.contains(want));
        }
        outs.push(out);
    }
    assert_eq!(
        outs[0],
        "t|t|0|1000|t|1000\nautovacuum launcher\n\
         LOG:  automatic vacuum of table \"postgres.public.av\": index scans: 0: true\n\
         LOG:  automatic analyze of table \"postgres.public.av\": true\n\
         buffer usage:: true\n"
    );
    assert_eq!(outs[0], outs[1]);
}

/// P9-29: cumulative statistics survive a clean restart (tables, database
/// with its reset time, functions, WAL, I/O, a logical slot's), autovacuum
/// then vacuums the table whose dead tuples were counted before it, and an
/// immediate stop (crash recovery) leaves them empty, as on stock.
#[test]
fn stat_autovacuum_shutdown_restart() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        reconfigure_logged(
            &bin,
            s,
            is_stock,
            "autovacuum = off\nautovacuum_naptime = 1\ntrack_functions = all\n\
             wal_level = logical\nmax_replication_slots = 4\n",
        );
        let out = s.psql(&[
            "-c",
            "create table t (a int, b text)",
            "-c",
            "create function f() returns int language plpgsql as 'begin return 1; end'",
            "-c",
            "insert into t select g, md5(g::text) from generate_series(1, 1000) g",
            "-c",
            "delete from t where a <= 600",
            "-c",
            "select f(), f(), f()",
            "-c",
            "select pg_stat_reset_slru('commit_timestamp')",
            "-c",
            "select pg_create_logical_replication_slot('s', 'test_decoding')",
            "-c",
            "insert into t values (0, 'x')",
            "-c",
            "select count(*) from pg_logical_slot_get_changes('s', null, null)",
            "-c",
            "select pg_stat_reset_replication_slot('s')",
            "-c",
            "insert into t values (-1, 'y')",
            "-c",
            "select count(*) from pg_logical_slot_get_changes('s', null, null)",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        let q = "select (select (n_tup_ins, n_tup_del, n_dead_tup, last_autovacuum is null)::text \
                    from pg_stat_user_tables where relname = 't'), \
                 (select calls from pg_stat_user_functions where funcname = 'f'), \
                 (select total_txns > 0 and stats_reset is not null \
                    from pg_stat_replication_slots where slot_name = 's'), \
                 (select xact_commit > 5 and tup_inserted >= 1000 from pg_stat_database \
                    where datname = 'postgres'), \
                 (select wal_records > 1000 from pg_stat_wal), \
                 (select sum(writes) > 0 from pg_stat_io), \
                 (select stats_reset is not null from pg_stat_slru where name = 'commit_timestamp')";
        // the reference values a restart must keep (queries add to xact counts only)
        let resets = "select (select stats_reset from pg_stat_replication_slots), \
                      (select stats_reset from pg_stat_slru where name = 'commit_timestamp')";
        let mut out = s.psql(&["-At", "-c", q]);
        let r0 = s.psql(&["-At", "-c", resets]);
        // clean restart, autovacuum on
        reconfigure_logged(&bin, s, is_stock, "autovacuum = on\n");
        out += &s.psql(&[
            "-At",
            "-c",
            q.replace(
                "(n_tup_ins, n_tup_del, n_dead_tup, last_autovacuum is null)",
                "(n_tup_ins, n_tup_del)",
            )
            .as_str(),
        ]);
        assert_eq!(r0, s.psql(&["-At", "-c", resets]), "reset times kept");
        out += &poll(
            s,
            "select n_dead_tup, last_autovacuum is not null from pg_stat_user_tables \
             where relname = 't'",
            "0|t",
            60,
        );
        // an immediate stop: crash recovery discards everything
        match s.child.take() {
            Some(mut c) => {
                c.kill().unwrap();
                c.wait().unwrap();
            }
            None => {
                let st = Command::new(bin.join("pg_ctl"))
                    .arg("-D")
                    .arg(s.dir.join("data"))
                    .args(["-m", "immediate", "-w", "stop"])
                    .output()
                    .unwrap();
                assert!(st.status.success());
            }
        }
        restart(&bin, s, is_stock);
        out += &s.psql(&[
            "-At",
            "-c",
            "select (select count(*) from pg_stat_user_tables where relname = 't'), \
             (select count(*) from pg_stat_user_functions), \
             (select count(*) from pg_stat_replication_slots), \
             (select tup_inserted from pg_stat_database where datname = 'postgres')",
        ]);
        outs.push(out);
    }
    assert_eq!(
        outs[0],
        "(1002,600,600,t)|3|t|t|t|t|t\n(1002,600)|3|t|t|t|t|t\n0|t\n1|0|1|0\n"
    );
    assert_eq!(outs[0], outs[1]);
}

/// P2-64: with autovacuum off (and the table's autovacuum_enabled off),
/// an anti-wraparound autovacuum still runs once `pg_resetwal -x` puts
/// the table's relfrozenxid more than autovacuum_freeze_max_age back:
/// relfrozenxid and every datfrozenxid advance, on stock and ours.
#[test]
fn autovacuum_wraparound() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let out = s.psql(&[
            "-c",
            "create table aw (a int) with (autovacuum_enabled = off)",
            "-c",
            "insert into aw select generate_series(1, 100)",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        let data = s.dir.join("data");
        let xid: u32 = 250_000_000;
        let seg = data.join(format!("pg_xact/{:04X}", xid / (32768 * 32)));
        std::fs::write(&seg, vec![0u8; 8192 * 32]).unwrap();
        let st = Command::new(bin.join("pg_resetwal"))
            .arg("-D")
            .arg(&data)
            .args(["-x", &xid.to_string()])
            .output()
            .unwrap();
        assert!(
            st.status.success(),
            "{}",
            String::from_utf8_lossy(&st.stderr)
        );
        let path = data.join("postgresql.conf");
        let conf =
            std::fs::read_to_string(&path).unwrap() + "autovacuum = off\nautovacuum_naptime = 1\n";
        std::fs::write(&path, conf).unwrap();
        restart(&bin, s, is_stock);
        let check = "select age(relfrozenxid) < 1000, \
                     (select bool_and(age(datfrozenxid) < 1000) from pg_database) \
                     from pg_class where relname = 'aw'";
        let mut out = poll(s, check, "t|t", 120);
        out += &s.psql(&["-At", "-c", "select count(*) from aw"]);
        outs.push(out);
    }
    assert_eq!(outs[0], "t|t\n100\n");
    assert_eq!(outs[0], outs[1]);
}

/// P2-65: a slow autovacuum worker (cost delay 100 ms, limit 1) on a big
/// table, on stock and ours. Meanwhile its VACUUM's snapshot holds back
/// no one (`PROC_IN_VACUUM`): a VACUUM of another table removes rows
/// deleted after the worker began (the table truncates to 0 pages). Then
/// ALTER TABLE on the big table waits deadlock_timeout and cancels the
/// worker, which logs "canceling autovacuum task" with its context.
#[test]
fn autovacuum_cancel() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let conf = "autovacuum_naptime = 1\nautovacuum_vacuum_cost_delay = 100\n\
                    autovacuum_vacuum_cost_limit = 1\n";
        let log = reconfigure_logged(&bin, s, is_stock, conf);
        let out = s.psql(&[
            "-c",
            "create table small (a int) with (autovacuum_enabled = off)",
            "-c",
            "create table big (a int, b text)",
            "-c",
            "insert into big select g, repeat('x', 100) from generate_series(1, 50000) g",
            "-c",
            "delete from big where a % 2 = 0",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        let busy = poll(
            s,
            "select query from pg_stat_activity where backend_type = 'autovacuum worker'",
            "autovacuum: VACUUM ANALYZE public.big",
            60,
        );
        assert!(busy.contains("public.big"), "{busy}");
        let mut out = s.psql(&[
            "-At",
            "-c",
            "insert into small select generate_series(1, 100)",
            "-c",
            "delete from small",
            "-c",
            "vacuum small",
            "-c",
            "select relpages from pg_class where relname = 'small'",
            "-c",
            "alter table big add column c int",
        ]);
        let text = wait_log(&log, "canceling autovacuum task", 20);
        for want in [
            "ERROR:  canceling autovacuum task",
            "automatic vacuum of table \"postgres.public.big\"",
        ] {
            out += &format!("{want}: {}\n", text.contains(want));
        }
        outs.push(out);
    }
    assert_eq!(
        outs[0],
        "INSERT 0 100\nDELETE 100\nVACUUM\n0\nALTER TABLE\n\
         ERROR:  canceling autovacuum task: true\n\
         automatic vacuum of table \"postgres.public.big\": true\n"
    );
    assert_eq!(outs[0], outs[1]);
}

/// P4-3: hash index files are stock's. `sql/hash_oracle.sql` (builds,
/// splits, overflow pages, VACUUM) on stock and on ferrogres; stock opens
/// our folder and sees the same index pages (`pageinspect`: all bytes but
/// LSN and checksum) and scan results as in its own. Then ferrogres opens
/// stock's folder and both write more (`sql/hash_oracle_more.sql`) into the
/// other's indexes: the same scan results, and stock then sees the same
/// pages in both folders but for heap TIDs (stock's VACUUM left free heap
/// space that its inserts reuse).
#[test]
fn hash_index_files() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "hash_oracle.sql"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let check = |s: &Server| -> String {
        // (stock warns, with context, about catalog indexes it uses)
        s.psql(&["-c", "create extension if not exists pageinspect"]);
        (s.psql(&["-q", "-f", "hash_oracle_check.sql"]).lines())
            .filter(|l| !l.contains("despite IgnoreSystemIndexes"))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    stock_on_our_folder(&bin, &mut ours);
    let (want, got) = (check(&stock), check(&ours));
    assert!(
        want.contains("overflow") && !want.contains("ERROR"),
        "{want}"
    );
    assert!(want == got, "{}", first_diff(&want, &got));
    let raw = |s: &Server| s.psql(&["-f", "hash_oracle_raw.sql"]);
    let (want, got) = (raw(&stock), raw(&ours));
    assert!(want == got, "{}", first_diff(&want, &got));
    // ferrogres on stock's folder, stock on ours
    stop(&bin, &mut stock);
    restart(&bin, &mut stock, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !stock.psql(&["-c", "select 1"]).contains("(1 row)") {
        assert!(
            Instant::now() < deadline,
            "ferrogres did not finish starting"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "hash_oracle_more.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let rows = [
        "-c",
        "set enable_seqscan = off",
        "-c",
        "set enable_bitmapscan = off",
        "-c",
        "select count(*), sum(id) from hx where k = 7",
        "-c",
        "select id from hx where k = 3000 or k = 29999",
        "-c",
        "select count(*) from hy where t = md5('44444')",
    ];
    let (want, got) = (ours.psql(&rows), stock.psql(&rows));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
    stop(&bin, &mut stock);
    start_stock_on(&bin, &stock);
    let (want, got) = (check(&ours), check(&stock));
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// The pages of index `name` in `s`'s folder (after a checkpoint), with
/// what may differ between two servers blanked: `pd_lsn`, `pd_checksum`,
/// the free space between `pd_lower` and `pd_upper` (old bytes), and the
/// xid of SP-GiST redirect and placeholder tuples (the servers' xids
/// differ).
fn spgist_pages(s: &Server, name: &str) -> Vec<Vec<u8>> {
    let q = format!(
        "select (select oid from pg_database where datname = 'postgres') || '/' || relfilenode \
         from pg_class where relname = '{name}'"
    );
    let out = s.psql(&["-q", "-c", "checkpoint", "-A", "-t", "-c", &q]);
    let path = s.dir.join("data/base").join(out.trim());
    let file = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let u16_at = |p: &[u8], i: usize| u16::from_le_bytes([p[i], p[i + 1]]) as usize;
    file.chunks(8192)
        .map(|p| {
            let mut p = p.to_vec();
            p[..10].fill(0);
            let (lower, upper) = (u16_at(&p, 12), u16_at(&p, 14));
            if lower >= 24 && lower <= upper && upper <= 8192 {
                for lp in (24..lower).step_by(4) {
                    let w = u32::from_le_bytes(p[lp..lp + 4].try_into().unwrap());
                    let (off, len) = ((w & 0x7FFF) as usize, (w >> 17) as usize);
                    if len == 16 && off + 16 <= 8192 && matches!(p[off] & 3, 1 | 3) {
                        p[off + 12..off + 16].fill(0);
                    }
                }
                p[lower..upper].fill(0);
            }
            p
        })
        .collect()
}

/// P4-4: SP-GiST index files are stock's. `sql/spgist_oracle.sql` (builds
/// and inserts of all four opclass kinds, NULLs, long values, VACUUM of an
/// aborted insert) on stock and on ferrogres gives the same index pages
/// (all bytes but LSN, checksum, free space and dead tuples' xids). Stock
/// opens our folder and scans as in its own (`sql/spgist_oracle_check.sql`);
/// then ferrogres opens stock's folder, both add rows to the other's
/// indexes (`sql/spgist_oracle_more.sql`), and each scans the same.
#[test]
fn spgist_index_files() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "spgist_oracle.sql"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    for name in ["sq_quad", "sq_kd", "sq_t", "sq_b"] {
        let (want, got) = (spgist_pages(&stock, name), spgist_pages(&ours, name));
        assert!(want.len() > 30, "{name}: {} pages", want.len());
        assert_eq!(want.len(), got.len(), "{name}: page count");
        for (blk, (w, g)) in want.iter().zip(&got).enumerate() {
            let at = w.iter().zip(g).position(|(a, b)| a != b);
            assert!(at.is_none(), "{name} block {blk} differs at byte {at:?}");
        }
    }
    let check = |s: &Server| s.psql(&["-f", "spgist_oracle_check.sql"]);
    let want = check(&stock);
    assert!(!want.contains("ERROR"), "{want}");
    stock_on_our_folder(&bin, &mut ours);
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    // ferrogres on stock's folder, stock on ours
    stop(&bin, &mut stock);
    restart(&bin, &mut stock, false);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "spgist_oracle_more.sql"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let (want, got) = (check(&ours), check(&stock));
    assert!(!want.contains("ERROR"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
    stop(&bin, &mut stock);
    start_stock_on(&bin, &stock);
    let got = check(&stock);
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-127: `sql/alter_rewrite.sql` (ALTER TABLE rewrites of indexed
/// tables, ALTER COLUMN TYPE re-making indexes and constraints, partitioned
/// tables, refusals) through `difftest` on both protocols: zero differences.
#[test]
fn alter_rewrite() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/alter_rewrite.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "alter_rewrite.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 150, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-127: the indexes ALTER TABLE rebuilt (`sql/alter_rewrite_oracle.sql`)
/// are WAL-logged and stock's: ferrogres is SIGKILLed, stock recovers its
/// folder, and `sql/alter_rewrite_check.sql` (amcheck of the btree and GIN
/// indexes with heapallindexed, index scans) shows what it shows on stock.
#[test]
fn alter_rewrite_files() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "alter_rewrite_oracle.sql"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let check = |s: &Server| -> String {
        (s.psql(&["-f", "alter_rewrite_check.sql"]).lines())
            .filter(|l| !l.contains("despite IgnoreSystemIndexes"))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    // ferrogres' amcheck on its own indexes first
    let want = check(&stock);
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    // (second runs: the extension exists)
    let want = check(&stock);
    let got = check(&ours);
    assert!(
        !got.contains("ERROR") && got.contains("bt_index_check"),
        "{got}"
    );
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// `sql/opclass_types.sql` (P1-128: btree and hash opclasses of record,
/// range, enum and array types: indexes, ORDER BY, comparisons,
/// partitioning) through `difftest`, both protocols.
#[test]
fn opclass_types() {
    difftest_file(
        "opclass_types.sql",
        include_str!("sql/opclass_types.sql"),
        100,
    );
}

/// P1-382: btree opclasses with a PL/pgSQL support function 1: ORDER BY
/// USING, index build and scan, merge join, DISTINCT/GROUP BY.
#[test]
fn opclass_plsql_cmp() {
    difftest_file(
        "opclass_plsql_cmp.sql",
        include_str!("sql/opclass_plsql_cmp.sql"),
        30,
    );
}

/// P1-128: btree indexes on range, multirange, enum and array columns are
/// stock's. `sql/opclass_oracle.sql` on stock and on ferrogres; stock opens
/// our folder: amcheck (`bt_index_check`, `bt_index_parent_check` with
/// `heapallindexed`) passes and its index scans return what ours did; then
/// ferrogres opens stock's folder and scans stock's indexes the same way.
#[test]
fn opclass_index_files() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "opclass_oracle.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let check = |s: &Server| s.psql(&["-q", "-f", "opclass_oracle_check.sql"]);
    let want = check(&stock);
    assert!(
        want.contains("(5 rows)") && !want.contains("ERROR"),
        "{want}"
    );
    let before = check(&ours);
    assert!(want == before, "{}", first_diff(&want, &before));
    // stock on our folder
    // ferrogres' amcheck on its own indexes, then stock's
    let amcheck = ours.psql(&["-q", "-f", "opclass_oracle_amcheck.sql"]);
    assert!(
        amcheck.contains("bt_index_parent_check") && !amcheck.contains("ERROR"),
        "{amcheck}"
    );
    stock_on_our_folder(&bin, &mut ours);
    let amcheck = ours.psql(&["-q", "-f", "opclass_oracle_amcheck.sql"]);
    assert!(
        amcheck.contains("bt_index_parent_check") && !amcheck.contains("ERROR"),
        "{amcheck}"
    );
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    // ferrogres on stock's folder
    stop(&bin, &mut stock);
    restart(&bin, &mut stock, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !stock.psql(&["-c", "select 1"]).contains("(1 row)") {
        assert!(
            Instant::now() < deadline,
            "ferrogres did not finish starting"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let got = check(&stock);
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-130: composite datums in stock's on-disk format. `sql/composite_oracle.sql`
/// (named row type, domain over it, arrays of it, nested, long TOASTed text
/// inside, NULL fields, btree indexes on composite columns) on both servers;
/// stock opens our folder (amcheck clean, same values and comparisons), then
/// ferrogres opens stock's.
#[test]
fn composite_files() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "composite_oracle.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let check = |s: &Server| -> String {
        // (stock warns about the TOAST index it uses on our folder)
        (s.psql(&["-q", "-f", "composite_oracle_check.sql"]).lines())
            .filter(|l| !l.contains("despite IgnoreSystemIndexes"))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    let want = check(&stock);
    assert!(
        want.contains("(30 rows)") && !want.contains("ERROR"),
        "{want}"
    );
    let before = check(&ours);
    assert!(want == before, "{}", first_diff(&want, &before));
    // ferrogres' amcheck on its own indexes, then stock's
    let amcheck = ours.psql(&["-q", "-f", "composite_oracle_amcheck.sql"]);
    assert!(
        amcheck.contains("bt_index_parent_check") && !amcheck.contains("ERROR"),
        "{amcheck}"
    );
    stock_on_our_folder(&bin, &mut ours);
    let amcheck = ours.psql(&["-q", "-f", "composite_oracle_amcheck.sql"]);
    assert!(
        amcheck.contains("bt_index_parent_check") && !amcheck.contains("ERROR"),
        "{amcheck}"
    );
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    stop(&bin, &mut stock);
    restart(&bin, &mut stock, false);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !stock.psql(&["-c", "select 1"]).contains("(1 row)") {
        assert!(
            Instant::now() < deadline,
            "ferrogres did not finish starting"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let got = check(&stock);
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-336: amcheck finds what stock's finds. `sql/amcheck_unique.sql`
/// (contrib/amcheck/t/004_verify_nbtree_unique.pl: opclasses whose support
/// function is swapped for one breaking the order or hiding a duplicate)
/// gives the same reports; then the relations of `sql/amcheck_corrupt.sql`
/// pass every check on both servers (ferrogres' own btrees verified by its
/// amcheck), get one page damaged each while the servers are stopped, and
/// `sql/amcheck_corrupt_check.sql` reports the same on both. Likewise the
/// table of `sql/amcheck_heap.sql`, whose tuples and TOAST chunks are
/// damaged as src/bin/pg_amcheck/t/004_verify_heapam.pl does, and
/// `sql/amcheck_heap_check.sql` (numbers masked: xids and OIDs differ).
#[test]
fn amcheck_corruption() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let unique = |s: &Server| s.psql(&["-q", "-f", "amcheck_unique.sql"]);
    let want = unique(&stock);
    assert!(
        want.contains("index uniqueness is violated for index \"bttest_unique_idx3\""),
        "{want}"
    );
    let got = unique(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "amcheck_corrupt.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
        let out = s.psql(&["-q", "-f", "amcheck_heap.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
        let out = s.psql(&["-q", "-f", "amcheck_gin.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let gin_check = |s: &Server| s.psql(&["-q", "-f", "amcheck_gin_check.sql"]);
    let want = gin_check(&stock);
    assert!(want.matches("(1 row)").count() == 11, "{want}");
    let got = gin_check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    let heap_check = |s: &Server| -> String {
        let out = s.psql(&["-q", "-f", "amcheck_heap_check.sql"]);
        let mut masked = String::new();
        for c in out.chars() {
            if !c.is_ascii_digit() {
                masked.push(c);
            } else if !masked.ends_with('N') {
                masked.push('N');
            }
        }
        masked
    };
    let want = heap_check(&stock);
    assert!(want.matches("(N rows)").count() == 6, "{want}");
    let got = heap_check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    // (page LSNs in the details differ)
    let check = |s: &Server| -> String {
        let out = s.psql(&["-q", "-f", "amcheck_corrupt_check.sql"]);
        let mut v: Vec<&str> = out.split("lsn=").collect();
        for part in v.iter_mut().skip(1) {
            *part = &part[part.find(['.', ' ']).unwrap_or(0)..];
        }
        v.join("lsn=X")
    };
    let want = check(&stock);
    assert!(!want.contains("ERROR"), "{want}");
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    let paths = |s: &Server| -> Vec<(String, PathBuf)> {
        let q = "select relname, pg_relation_filepath(oid) from pg_class \
                 where relname like 'ac\\_%' and relkind in ('r', 'i') or relname = 'ah_t' \
                 or relname like 'ag\\_%' and relkind = 'i' \
                 union all select 'ah_toast', pg_relation_filepath(reltoastrelid) \
                 from pg_class where relname = 'ah_t'";
        (s.psql(&["-Atc", q]).lines())
            .filter_map(|l| l.split_once('|'))
            .map(|(n, p)| (n.to_string(), s.dir.join("data").join(p)))
            .collect()
    };
    let frozen = |s: &Server| -> u32 {
        let q = "select relfrozenxid from pg_class where relname = 'ah_t'";
        s.psql(&["-Atc", q]).trim().parse().unwrap()
    };
    let (sp, op) = (paths(&stock), paths(&ours));
    let (sf, of) = (frozen(&stock), frozen(&ours));
    stop(&bin, &mut stock);
    stop(&bin, &mut ours);
    for (rel, path) in &sp {
        amcheck_damage(rel, path, sf);
    }
    for (rel, path) in &op {
        amcheck_damage(rel, path, of);
    }
    restart(&bin, &mut stock, true);
    restart(&bin, &mut ours, false);
    let want = check(&stock);
    for m in [
        "item order invariant violated for index \"ac_order\"",
        "contains unexpected zero page at block 2",
        "lacks matching index tuple within index \"ac_dead\"",
        "posting list contains misplaced TID in index \"ac_post\"",
    ] {
        assert!(want.contains(m), "{m}\n{want}");
    }
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    let want = heap_check(&stock);
    for m in [
        "precedes relation freeze threshold",
        "redirected line pointer points to another redirected line pointer",
        "tuple points to new version at offset N, but offset N also points there",
        "index scan returned chunk N when expecting chunk N",
        "not found in toast table",
    ] {
        assert!(want.contains(m), "{m}\n{want}");
    }
    let got = heap_check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    let want = gin_check(&stock);
    for m in [
        "index \"ag_leaf\" has wrong tuple order on entry tree page, block 1, offset 2",
        "index \"ag_inner\" has wrong tuple order on entry tree page, block 1, offset 2",
        "index \"ag_cols\" has wrong tuple order on entry tree page, block 1, offset 2",
        "index \"ag_pkey\" has inconsistent records on page 3 offset 3",
        "index \"ag_ckey\" has inconsistent records on page 3 offset 3",
        "index \"ag_post\": tid exceeds parent's high key in postingTree leaf on block 4",
        "index \"ag_zero\" contains unexpected zero page at block 2",
        "index \"ag_size\" has inconsistent tuple sizes, block 1, offset 1",
        "index \"ag_tid\": posting list contains invalid heap pointer on block 1",
        "index \"ag_pdl\" has unexpected pd_lower",
        "index \"ag_del\" has deleted internal page 1",
    ] {
        assert!(want.contains(m), "{m}\n{want}");
    }
    let got = gin_check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// The tuples of `sql/amcheck_heap.sql`'s table on heap page `p`, each
/// damaged its own way (src/bin/pg_amcheck/t/004_verify_heapam.pl, with
/// HOT chains made by hand: ferrogres doesn't update HOT).
fn amcheck_damage_heap(p: &mut [u8], relfrozenxid: u32) {
    const XMIN_COMMITTED: u16 = 0x0100;
    const XMIN_INVALID: u16 = 0x0200;
    const XMAX_COMMITTED: u16 = 0x0400;
    const XMAX_INVALID: u16 = 0x0800;
    const XMAX_IS_MULTI: u16 = 0x1000;
    const UPDATED: u16 = 0x2000;
    const HASNULL: u16 = 0x0001;
    const HOT_UPDATED: u16 = 0x4000;
    const ONLY_TUPLE: u16 = 0x8000;
    let lp_at = |n: usize| 24 + (n - 1) * 4;
    let lp_word =
        |p: &[u8], n: usize| u32::from_le_bytes(p[lp_at(n)..lp_at(n) + 4].try_into().unwrap());
    let set_lp = |p: &mut [u8], n: usize, w: u32| {
        p[lp_at(n)..lp_at(n) + 4].copy_from_slice(&w.to_le_bytes())
    };
    let redirect = |to: u32| to | (2 << 15);
    let tup = |p: &[u8], n: usize| (lp_word(p, n) & 0x7FFF) as usize;
    let get16 = |p: &[u8], o: usize| u16::from_le_bytes([p[o], p[o + 1]]);
    let set16 = |p: &mut [u8], o: usize, v: u16| p[o..o + 2].copy_from_slice(&v.to_le_bytes());
    let set32 = |p: &mut [u8], o: usize, v: u32| p[o..o + 4].copy_from_slice(&v.to_le_bytes());
    let mask = |p: &mut [u8], t: usize, set: u16, clear: u16| {
        let m = get16(p, t + 20);
        set16(p, t + 20, (m | set) & !clear);
    };
    let mask2 = |p: &mut [u8], t: usize, set: u16, clear: u16| {
        let m = get16(p, t + 18);
        set16(p, t + 18, (m | set) & !clear);
    };
    // an update to `to` on this page by the frozen xid (= next's xmin)
    let updated_to = |p: &mut [u8], t: usize, to: u16| {
        set32(p, t + 4, 2);
        mask(p, t, 0, XMAX_INVALID);
        set16(p, t + 12, 0);
        set16(p, t + 14, 0);
        set16(p, t + 16, to);
    };
    for n in 1..=40 {
        let t = tup(p, n);
        match n {
            1 | 2 | 3 | 16 => {
                let xmin = match n {
                    1 => relfrozenxid - 1,
                    2 => 3,
                    3 => 4026531839,
                    _ => 123456,
                };
                set32(p, t, xmin);
                mask(p, t, 0, XMIN_COMMITTED | XMIN_INVALID);
            }
            4 => {
                set32(p, t + 4, 4026531839);
                mask(p, t, 0, XMAX_INVALID);
            }
            5 => p[t + 22] += 128,
            6 => p[t + 22] += 3,
            7 => p[t + 22] -= 8,
            8 => p[t + 22] -= 3,
            9 => mask2(p, t, 0x7FF, 0),
            10 => {
                mask(p, t, HASNULL, 0);
                mask2(p, t, 0x7FF, 0);
                p[t + 23] = 0xAA;
            }
            11 => {
                mask(p, t, HASNULL, 0);
                mask2(p, t, 0x40, 0);
                p[t + 23] = 0xAA;
                p[t + 22] = 32;
            }
            12 => {
                p[t + 32] = 0xFC;
                p[t + 33..t + 36].fill(0xFF);
            }
            13 => set32(p, t + 50, 0xFFFF_FFFF),
            14 | 15 => {
                mask(p, t, XMAX_COMMITTED | XMAX_IS_MULTI, 0);
                set32(p, t + 4, if n == 14 { 4 } else { 4_000_000_000 });
            }
            17 => set_lp(p, 17, redirect(18)),
            19 => set_lp(p, 19, redirect(17)),
            20 => set_lp(p, 20, redirect(0)),
            21 => set_lp(p, 21, redirect(200)),
            22 => {
                set_lp(p, 22, 0);
                set_lp(p, 23, redirect(22));
            }
            24 => {
                set_lp(p, 24, 3 << 15);
                set_lp(p, 25, redirect(24));
            }
            26 => {
                updated_to(p, t, 27);
                mask2(p, t, HOT_UPDATED, 0);
            }
            28 => {
                updated_to(p, t, 29);
                let t2 = tup(p, 29);
                mask2(p, t2, ONLY_TUPLE, 0);
                mask(p, t2, UPDATED, 0);
            }
            30 => {
                mask2(p, t, ONLY_TUPLE, 0);
                mask(p, t, UPDATED, 0);
            }
            31 => mask2(p, t, ONLY_TUPLE, 0),
            32 | 33 => updated_to(p, t, 34),
            35 => set_lp(p, 35, lp_word(p, 35) + 4),
            36 => set_lp(p, 36, (lp_word(p, 36) & 0x1FFFF) | (10 << 17)),
            37 => set_lp(p, 37, (lp_word(p, 37) & !0x7FFF) | 8176),
            _ => {}
        }
    }
}

/// Damage one page of relation file `path` the way the relation `rel` of
/// `sql/amcheck_corrupt.sql` is meant to be.
fn amcheck_damage(rel: &str, path: &Path, relfrozenxid: u32) {
    const BLCKSZ: usize = 8192;
    let mut f = std::fs::read(path).unwrap();
    let u16_at = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    let u32_at = |b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    // line pointer n of the page at `pg`: (lp word offset, lp_off, lp_len)
    let lp = |b: &[u8], pg: usize, n: usize| {
        let at = pg + 24 + (n - 1) * 4;
        let w = u32_at(b, at);
        (at, (w & 0x7FFF) as usize, (w >> 17) as usize)
    };
    let swap_lp = |b: &mut [u8], pg: usize, x: usize, y: usize| {
        let (a, _, _) = lp(b, pg, x);
        let (c, _, _) = lp(b, pg, y);
        for i in 0..4 {
            b.swap(a + i, c + i);
        }
    };
    let pg1 = BLCKSZ;
    let special = |pg: usize| pg + BLCKSZ - 16;
    let maxoff = |b: &[u8], pg: usize| (u16_at(b, pg + 12) as usize - 24) / 4;
    match rel {
        "ac_order" => swap_lp(&mut f, pg1, 3, 4),
        "ac_hikey" => {
            let m = maxoff(&f, pg1);
            swap_lp(&mut f, pg1, 1, m)
        }
        "ac_lplen" => {
            let (at, _, _) = lp(&f, pg1, 5);
            let w = u32_at(&f, at) + (8 << 17);
            f[at..at + 4].copy_from_slice(&w.to_le_bytes());
        }
        "ac_zero" => f[2 * BLCKSZ..3 * BLCKSZ].fill(0),
        "ac_sib" => {
            let at = special(2 * BLCKSZ);
            f[at..at + 4].copy_from_slice(&5u32.to_le_bytes());
        }
        "ac_dead" => {
            let (at, _, _) = lp(&f, pg1, 10);
            let w = u32_at(&f, at) | (3 << 15);
            f[at..at + 4].copy_from_slice(&w.to_le_bytes());
        }
        "ac_down" => {
            // the root's 3rd and 4th downlinks trade places
            let root = u32_at(&f, 24 + 8) as usize * BLCKSZ;
            let (_, a, _) = lp(&f, root, 3);
            let (_, c, _) = lp(&f, root, 4);
            for i in 0..4 {
                f.swap(root + a + i, root + c + i);
            }
        }
        "ac_level" => {
            let at = special(pg1) + 8;
            f[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
        }
        "ac_text" => {
            let (_, off, _) = lp(&f, pg1, 5);
            f[pg1 + off + 9] = b'z';
        }
        "ac_post" => {
            let (_, off, _) = lp(&f, pg1, 2);
            let t = pg1 + off;
            let post = (u16_at(&f, t) as usize) << 16 | u16_at(&f, t + 2) as usize;
            for i in 0..6 {
                f.swap(t + post + i, t + post + 6 + i);
            }
        }
        "ah_t" => amcheck_damage_heap(&mut f[..BLCKSZ], relfrozenxid),
        "ah_toast" => {
            // the TOAST values of rows 38 and 39: chunk 2 of the first
            // gone (line pointer unused), chunk 3 of the second 100 bytes
            let mut chunks = Vec::new();
            for (blk, p) in f.chunks(BLCKSZ).enumerate() {
                for n in 1..=maxoff(p, 0) {
                    let (at, off, len) = lp(p, 0, n);
                    if len >= 32 {
                        chunks.push((u32_at(p, off + 24), u32_at(p, off + 28), blk * BLCKSZ + at));
                    }
                }
            }
            let mut ids: Vec<u32> = chunks.iter().map(|c| c.0).collect();
            ids.sort();
            ids.dedup();
            for &(id, seq, at) in &chunks {
                if id == ids[37] && seq == 2 {
                    f[at..at + 4].fill(0);
                } else if id == ids[38] && seq == 3 {
                    let w = u32_at(&f, at);
                    let off = (at / BLCKSZ) * BLCKSZ + (w & 0x7FFF) as usize + 32;
                    f[off..off + 4].copy_from_slice(&(104u32 << 2).to_le_bytes());
                }
            }
        }
        // GIN: 006_verify_gin.pl's string_replace_block
        "ag_leaf" => gin_subst(&mut f, 1, b"aaaaa", b"ccccc"),
        "ag_inner" => gin_subst(&mut f, 1, b"rrrrrrrrrr", b"zzzzzzzzzz"),
        "ag_cols" => {
            // root items (1, aaa), (2, bbb) become (2, aaa), (1, bbb)
            gin_subst(&mut f, 1, b"\x01\x00?aaa", b"\x02\x00?aaa");
            gin_subst(&mut f, 1, b"\x02\x00?bbb", b"\x01\x00?bbb");
        }
        "ag_pkey" => gin_subst(&mut f, 1, b"nnnnnnnnnn", b"aaaaaaaaaa"),
        "ag_ckey" => gin_subst(&mut f, 3, b"nnnnnnnnnn", b"pppppppppp"),
        // the posting tree root's downlink to leaf 4 gets high key (1,1)
        "ag_post" => gin_subst(
            &mut f,
            2,
            b"\0\0\x04\0\0\0????",
            b"\0\0\x04\0\0\0\x01\0\x01\0",
        ),
        "ag_zero" => f[2 * BLCKSZ..3 * BLCKSZ].fill(0),
        "ag_size" => {
            let (at, _, _) = lp(&f, pg1, 1);
            let w = u32_at(&f, at) - (8 << 17);
            f[at..at + 4].copy_from_slice(&w.to_le_bytes());
        }
        "ag_tid" => {
            // the offset of the first TID of item 1's posting list becomes 0
            let (_, off, _) = lp(&f, pg1, 1);
            let t = pg1 + off;
            let post = (u16_at(&f, t) as usize & 0x7FFF) << 16 | u16_at(&f, t + 2) as usize;
            f[t + post + 4..t + post + 6].fill(0);
        }
        "ag_pdl" => {
            let at = 2 * BLCKSZ + 12;
            let lower = u16_at(&f, at) + 10;
            f[at..at + 2].copy_from_slice(&lower.to_le_bytes());
        }
        "ag_del" => f[pg1 + BLCKSZ - 2] |= 4,
        _ => return,
    }
    // (stock's initdb turns data checksums on)
    for (blk, p) in f.chunks_mut(BLCKSZ).enumerate() {
        if p.iter().any(|&b| b != 0) {
            storage::page::set_checksum(p, blk as u32);
        }
    }
    std::fs::write(path, f).unwrap();
}

/// Replace every `find` in block `blk` with `repl` (same length; `?` in
/// `find` matches any byte, in `repl` keeps it).
fn gin_subst(f: &mut [u8], blk: usize, find: &[u8], repl: &[u8]) {
    let p = &mut f[blk * 8192..(blk + 1) * 8192];
    let mut i = 0;
    while i + find.len() <= p.len() {
        if find.iter().zip(&p[i..]).all(|(&c, &b)| c == b'?' || c == b) {
            for (j, &c) in repl.iter().enumerate() {
                if c != b'?' {
                    p[i + j] = c;
                }
            }
            i += find.len();
        } else {
            i += 1;
        }
    }
}

/// `sql/exclude.sql` (P4-2: EXCLUDE USING gist and WITHOUT OVERLAPS
/// constraints: catalog rows, deparsing, checks, errors) through
/// `difftest`: zero differences.
#[test]
fn exclude() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/exclude.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "exclude.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements >= 70, "{sum:?}");
}

/// `sql/temporal_fk.sql` (P1-160: foreign keys with PERIOD, their RI
/// checks and errors; WITHOUT OVERLAPS on partitioned tables) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn temporal_fk() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/temporal_fk.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "temporal_fk.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 90, "{sum:?}");
    }
}

/// `sql/gin.sql` (P4-1: GIN indexes for array_ops, jsonb_ops,
/// jsonb_path_ops, tsvector_ops and gin_trgm_ops; plans with and without
/// costs, and results) through `difftest`: zero differences.
#[test]
fn gin() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/gin.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "gin.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 100, "{sum:?}");
}

/// `sql/gin_pending.sql` (P2-15: the GIN fast-update pending list: scans
/// before and after `gin_clean_pending_list`, VACUUM, `fastupdate = off`,
/// `gin_pending_list_limit`, index sizes) through `difftest`: zero
/// differences.
#[test]
fn gin_pending() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/gin_pending.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "gin_pending.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 50, "{sum:?}");
}

/// P2-67: `sql/gin_fsm.sql` (a fastupdate GIN index: inserts, cleanups,
/// VACUUM; autovacuum off) leaves the same index size, page types, amcheck
/// result and index-vs-seqscan counts on
/// ferrogres as on stock: deleted pending-list pages are reused.
#[test]
fn gin_pending_reuse() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let sql = include_str!("sql/gin_fsm.sql");
    let want = psql_sql(&stock, "gin_fsm.sql", sql);
    let got = psql_sql(&ours, "gin_fsm.sql", sql);
    assert!(!want.contains("ERROR"), "{want}");
    assert!(
        want == got,
        "{}\nWANT\n{want}\nGOT\n{got}",
        first_diff(&want, &got)
    );
}

/// P2-68: `sql/gin_delete.sql` (an int[] GIN index: deletes, reloads and
/// update rounds with VACUUM between) leaves the same index size, page
/// flags and links, and amcheck result on ferrogres as on stock: emptied
/// posting tree pages are deleted, and reused only once recyclable.
#[test]
fn gin_posting_delete() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let sql = include_str!("sql/gin_delete.sql");
    let want = psql_sql(&stock, "gin_delete.sql", sql);
    let got = psql_sql(&ours, "gin_delete.sql", sql);
    assert!(!want.contains("ERROR"), "{want}");
    assert!(
        want == got,
        "{}\nWANT\n{want}\nGOT\n{got}",
        first_diff(&want, &got)
    );
}

/// `sql/hashjoin.sql` (P1-26 slice 1: joins chosen by cost among nested
/// loops and hash joins; plans with and without costs, and results)
/// through `difftest`, simple protocol: zero differences.
#[test]
fn hashjoin() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/hashjoin.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "hashjoin.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 85, "{sum:?}");
}

/// `sql/mergejoin.sql` (P1-84 slice 1: merge joins chosen by cost
/// among nested loops, hash joins and merge joins, explicit Sorts or
/// presorted index scans, Materialize; plans, EXPLAIN ANALYZE counters
/// and results) through `difftest`, simple protocol: zero differences.
#[test]
fn mergejoin() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/mergejoin.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "mergejoin.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 100, "{sum:?}");
}

/// `sql/outer_join_order.sql` (P1-211: outer joins reordered by the
/// outer-join identities, same rows in every NULL-extension shape)
/// through `difftest`: zero differences.
#[test]
fn outer_join_order() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/outer_join_order.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "outer_join_order.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 35, "{sum:?}");
}

/// `sql/ec_multirel.sql` (P1-214: an equivalence class member reading
/// several relations is equated at the join where they meet, in every
/// join order, method and parameterization) through `difftest`: zero
/// differences.
#[test]
fn ec_multirel() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/ec_multirel.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "ec_multirel.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 35, "{sum:?}");
}

/// `sql/join_clause_sides.sql` (P1-210: hash and merge clauses read both
/// sides; one-sided outer join ON clauses are join filters that still
/// null-extend) through `difftest`: zero differences.
#[test]
fn join_clause_sides() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/join_clause_sides.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "join_clause_sides.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 20, "{sum:?}");
}

/// `sql/hashagg.sql` (P1-37 slice 1: grouping chosen by cost between
/// sorted and hashed; plans, and results without ORDER BY in stock's hash
/// table order) through `difftest`, simple protocol: zero differences.
#[test]
fn hashagg() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/hashagg.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "hashagg.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 35, "{sum:?}");
}

/// `sql/groupingsets.sql` (P1-37 slice 2: grouping sets with stock's plans
/// and row order, ordered-set and hypothetical-set aggregates, views)
/// through `difftest`, simple protocol (COPY FROM STDIN): zero differences.
#[test]
fn groupingsets() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/groupingsets.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "groupingsets.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 150, "{sum:?}");
}

/// `sql/gsets_plans.sql` (P1-269: grouping sets over presorted inputs,
/// GROUPING() arguments' SubPlans, group input column order, SRF keys,
/// window arguments over aggregates); plans and results, both protocols.
#[test]
fn gsets_plans() {
    difftest_file("gsets_plans.sql", include_str!("sql/gsets_plans.sql"), 15);
}

/// `sql/gsets_result_phv.sql` (P1-314: a FROM-less subquery under grouping
/// sets as a RESULT entry with PlaceHolderVar outputs, their InitPlans;
/// semi join RHS unique per worker under a Gather Merge).
#[test]
fn gsets_result_phv() {
    difftest_file(
        "gsets_result_phv.sql",
        include_str!("sql/gsets_result_phv.sql"),
        20,
    );
}

/// P1-68: `sql/explainanalyze.sql` (EXPLAIN ANALYZE across node types and
/// formats, memory sizes masked) through `difftest`, simple protocol: zero
/// differences.
#[test]
fn explainanalyze() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/explainanalyze.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "explainanalyze.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 50, "{sum:?}");
}

/// P1-178: `sql/explain_ctas_partopclass.sql` (EXPLAIN [ANALYZE] of SELECT
/// INTO, CTAS and CREATE MATERIALIZED VIEW; hash partition keys with
/// user-defined operator classes) through `difftest`: zero differences.
#[test]
fn explain_ctas_partopclass() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/explain_ctas_partopclass.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "explain_ctas_partopclass.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 15, "{sum:?}");
}

/// P1-73: `sql/ruleutils.sql` (`pg_get_expr`, `pg_get_indexdef`,
/// `pg_get_constraintdef`, COLLATE, and psql's `\d` on tables, indexes and
/// sequences) through psql on fresh stock and ferrogres folders: identical
/// output.
#[test]
fn ruleutils() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-f", "ruleutils.sql"]));
        let b = s.spawn(|| ours.psql(&["-f", "ruleutils.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("Check constraints:") && a.contains("Sequence \"public.sq\""),
        "stock:\n{a}"
    );
    assert!(a == b, "ruleutils.sql: {}", first_diff(&a, &b));
}

/// P1-90: `sql/partition.sql` (declarative partitioning: PARTITION BY /
/// PARTITION OF, bound errors, pg_partitioned_table/relpartbound/pg_inherits/
/// pg_depend rows, tuple routing for INSERT/COPY/UPDATE/ON CONFLICT, scans
/// and EXPLAIN without pruning, ATTACH/DETACH, partitioned indexes, psql
/// `\d`, upstream's partition_info.sql) through psql on fresh stock and
/// ferrogres folders: identical output.
#[test]
fn partition() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-f", "partition.sql"]));
        let b = s.spawn(|| ours.psql(&["-f", "partition.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("Partition constraint:") && a.contains("Partitioned index"),
        "stock:\n{a}"
    );
    assert!(a == b, "partition.sql: {}", first_diff(&a, &b));
}

/// P1-90 slice 2: `sql/partition_prune.sql` (plan-time partition pruning
/// for list/range/hash keys, multi-level, defaults, booleans; initial
/// run-time pruning with stable functions; constraint exclusion of
/// inheritance children; upstream partition_prune.sql cases without
/// PREPARE or EXPLAIN ANALYZE) through psql on fresh stock and ferrogres
/// folders: identical output.
#[test]
fn partition_prune() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "partition_prune.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "partition_prune.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("Subplans Removed: 2") && a.contains("Replaces: Scan on rlp"),
        "stock:\n{a}"
    );
    assert!(a == b, "partition_prune.sql: {}", first_diff(&a, &b));
}

/// P1-283: `sql/partition_prune_runtime.sql` (ModifyTable targets removed
/// by initial pruning, stable cross-type comparisons, Parallel Append
/// pruning, MERGE's FROM-less source subquery) through psql: identical
/// output.
#[test]
fn partition_prune_runtime() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "partition_prune_runtime.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "partition_prune_runtime.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("Subplans Removed: 4"), "stock:\n{a}");
    assert!(
        a == b,
        "partition_prune_runtime.sql: {}",
        first_diff(&a, &b)
    );
}

/// P1-357: `sql/gating_append.sql` (a pseudoconstant qual of a lone
/// partitioned table, inheritance parent or UNION ALL subquery gates each
/// member: plain, projected, pruned, sorted, parallel, generic-plan and
/// postgres_fdw foreign members) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn gating_append() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/gating_append.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "gating_append.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 60, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-219: `sql/append_index_paths.sql` (Append members' own access paths:
/// parameterized Appends of index scans under nested loops, reparameterized
/// seq scans, run-time pruning with nested loop params and initplans,
/// EXPLAIN ANALYZE EXECUTE of a generic plan, ordered Appends with sorted
/// members on expression keys) through psql: identical output.
#[test]
fn append_index_paths() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "append_index_paths.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "append_index_paths.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("Index Cond: (a = apo.k)") && a.contains("(never executed)"),
        "stock:\n{a}"
    );
    assert!(a == b, "append_index_paths.sql: {}", first_diff(&a, &b));
}

/// P1-247: `sql/partitionwise_join.sql` (enable_partitionwise_join: Appends
/// of per-partition inner, left, semi and anti joins, pruned partitions,
/// three tables; EC-redundant ORDER BY keys; P1-293: sub-partitioned
/// partitions, partitionwise aggregation over child joins; P1-353: Result
/// injected under a Sort computing keys over an input that can't project)
/// through psql: identical output.
#[test]
fn partitionwise_join() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "partitionwise_join.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "partitionwise_join.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("Seq Scan on prt2_p3 t2_3"), "stock:\n{a}");
    assert!(a == b, "partitionwise_join.sql: {}", first_diff(&a, &b));
}

/// P1-73 slice 2: `sql/viewdef.sql` (`pg_get_viewdef` in all forms,
/// `pg_get_ruledef`, `pg_views` over user views and every system view, and
/// psql's `\d+` on views) through psql on fresh stock and ferrogres folders:
/// identical output.
#[test]
fn viewdef() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-f", "viewdef.sql"]));
        let b = s.spawn(|| ours.psql(&["-f", "viewdef.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("pg_stat_activity") && a.contains("CREATE RULE \"_RETURN\""),
        "stock:\n{a}"
    );
    assert!(a == b, "viewdef.sql: {}", first_diff(&a, &b));
}

/// P1-73 slice 3: `sql/viewdef_3.sql` (JOIN USING / NATURAL / join aliases,
/// merged FULL JOIN columns, alias collisions, functional dependency on a
/// primary key, temporary views, assorted deparse forms) through psql:
/// identical output.
#[test]
fn viewdef_3() {
    psql_file("viewdef_3.sql", "pg_get_viewdef");
}

/// P1-157: `sql/regress_cfuncs.sql`, Rust stand-ins for regress.so's C
/// functions (interpt_pp, pglz, encoding conversion, widget/int44, ...)
/// through psql against the stock server's own regress library.
#[test]
fn regress_cfuncs() {
    psql_file("regress_cfuncs.sql", "roundtrip_ok");
}

/// `sql/constfold.sql` (P1-25: constant folding and planner-time errors)
/// through `difftest`, simple and extended protocol: zero differences.
#[test]
fn constfold() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/constfold.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "constfold.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 25, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/rows.sql` (P1-42 slice 1: row constructors, composite values and
/// columns, field selection, row comparisons) through `difftest`, simple
/// protocol: zero differences.
#[test]
fn rows() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/rows.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "rows.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements >= 80, "{sum:?}");
}

/// `sql/regex.sql` (P1-41: regexp.c functions, `~` operators, SIMILAR TO,
/// regexp SRFs through the session regex cache) through `difftest`:
/// zero differences.
#[test]
fn regex_exec() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/regex.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "regex.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 150, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/tsearch.sql` (P1-57 slice 1: tstypes.sql, tsearch.sql and tsdicts.sql
/// statements that need no CREATE TEXT SEARCH or GIN/GiST) through
/// `difftest`: zero differences.
#[test]
fn tsearch_exec() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let data = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../upstream/src/test/regress/data/tsearch.data");
    let Ok(data) = data.canonicalize() else {
        eprintln!("skipping: upstream/ checkout not found");
        return;
    };
    let sql = include_str!("sql/tsearch.sql").replace("@TSDATA@", data.to_str().unwrap());
    let script = difftest::split::split(&sql);
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "tsearch.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 150, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/json_exec.sql` (P1-54 slice 1: json.sql, jsonb.sql and
/// jsonb_jsonpath.sql minus the statements that need GIN, pg_stats and the
/// like; json/jsonb SRFs, builders, aggregates, populate_record, jsonb
/// subscripting) through `difftest`, simple and extended protocol: zero
/// differences.
#[test]
fn json_exec() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/json_exec.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "json_exec.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 2000, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/xml_exec.sql` (P1-355a: the xml type, XMLELEMENT and friends,
/// XMLSERIALIZE INDENT, libxml's error DETAILs; P1-355b: XPath, xpath(),
/// XMLEXISTS, XMLTABLE with its EXPLAIN and deparse) through `difftest`, simple
/// and extended protocol: zero differences. Needs `--features xml` (stock
/// is built with libxml).
#[cfg(feature = "xml")]
#[test]
fn xml_exec() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/xml_exec.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "xml_exec.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 200, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/xmlmap_exec.sql` (P1-355c: xmlmap.sql plus the query_to_xml family's
/// name escaping, nulls, targetns, forests and errors) through `difftest`,
/// simple and extended protocol: zero differences. Needs `--features xml`.
#[cfg(feature = "xml")]
#[test]
fn xmlmap_exec() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/xmlmap_exec.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "xmlmap_exec.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 50, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/ext_cast_agg.sql` (P1-92): ALTER EXTENSION SET SCHEMA, membership,
/// pg_init_privs, extension_control_path, DROP CAST / DROP AGGREGATE,
/// CREATE AGGREGATE variants and operator class validation against stock.
#[test]
fn ext_cast_agg() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/ext_cast_agg.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum =
        difftest::compare(&mut a, &mut b, &script, "ext_cast_agg.sql", &opts, &mut out).unwrap();
    let out = String::from_utf8_lossy(&out);
    assert_eq!(sum.differ, 0, "{out}");
    assert!(sum.statements > 60, "{sum:?}");
}

/// `sql/xml2.sql` (P1-355e): contrib xml2 on the extension API's XML entry
/// points: xpath_nodeset/list/string/number/bool (node dumps, casts, not
/// well-formed documents, XPath errors), xpath_table and an expression
/// index, and xslt_process (P1-355d: XSLT output, parameters, namespaces,
/// errors) through `difftest`: zero differences. Needs `--features xml`.
#[cfg(feature = "xml")]
#[test]
fn extension_xml2() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/xml2.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(&mut a, &mut b, &script, "xml2.sql", &opts, &mut out).unwrap();
    let out = String::from_utf8_lossy(&out);
    assert_eq!(sum.differ, 0, "{out}");
    assert!(sum.statements > 70, "{sum:?}");
}

/// `sql/triggers.sql` (P1-65 slice 1: trigger DDL, firing in INSERT,
/// UPDATE, DELETE, COPY and TRUNCATE, INSTEAD OF on views, PL/pgSQL
/// trigger functions) through `difftest`, simple and extended protocol: zero differences.
#[test]
fn triggers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/triggers.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "triggers.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 150, "{sum:?}");
    }
}

/// P1-65 slice 2 scripts (transition tables, row triggers on partitioned
/// tables, event triggers) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn triggers2() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let scripts = [
        (
            "trigger_transition.sql",
            include_str!("sql/trigger_transition.sql"),
        ),
        (
            "trigger_partitioned.sql",
            include_str!("sql/trigger_partitioned.sql"),
        ),
    ];
    for (name, text) in scripts {
        let script = difftest::split::split(text);
        for extended in [false, true] {
            let (stock, ours) = both(&bin);
            let mut a = difftest::Session::connect(config(&stock)).unwrap();
            let mut b = difftest::Session::connect(config(&ours)).unwrap();
            let opts = difftest::Options {
                extended,
                ..Default::default()
            };
            let mut out = Vec::new();
            let sum = difftest::compare(&mut a, &mut b, &script, name, &opts, &mut out).unwrap();
            assert_eq!(
                sum.differ,
                0,
                "{name} extended={extended}:\n{}",
                String::from_utf8_lossy(&out)
            );
            assert!(sum.statements > 20, "{name}: {sum:?}");
        }
    }
}

/// `sql/event_trigger.sql` (P1-65 slice 3: upstream event_trigger.sql, event
/// triggers on DDL, dropped objects and table rewrites) through `difftest`,
/// simple and extended protocol: zero differences.
#[test]
fn event_triggers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/event_trigger.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "event_trigger.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 150, "{sum:?}");
    }
}

/// `sql/tsdicts.sql` (P1-57 slice 2: upstream tsdicts.sql plus text search
/// DDL extras) through `difftest`: zero differences.
#[test]
fn tsdicts_exec() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/tsdicts.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "tsdicts.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 100, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// Seconds of CPU the process has used (`ps -o time`: `[[h:]m:]s.hh`).
fn cpu_time(pid: u32) -> f64 {
    let o = Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&o.stdout)
        .trim()
        .split(':')
        .fold(0.0, |a, p| a * 60.0 + p.parse::<f64>().unwrap_or(0.0))
}

/// A client that goes away mid-result stops the statement (the next send
/// fails), and rows reach the client before the statement ends.
#[test]
fn stops_on_disconnect() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let srv = Server::start(&bin, false, next_tag());
    let pid = srv.child.as_ref().unwrap().id();
    let (mut s, mut r) = srv.connect();
    until_ready(&mut r);
    // (a target-list SRF: ProjectSet streams; a FROM function scan is
    // materialized first, ExecMakeTableFunctionResult)
    F::Query("SELECT generate_series(1, 1000000000) AS i".into())
        .write(&mut s)
        .unwrap();
    // Streaming: rows arrive while the statement is still running.
    let mut rows = 0;
    while rows < 100_000 {
        if matches!(wire::read_backend(&mut r).unwrap(), B::DataRow(_)) {
            rows += 1;
        }
    }
    // Flat memory: nothing like 100M rows of buffered result.
    let rss = |pid: u32| {
        let o = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
    };
    assert!(rss(pid) < 400_000, "rss {} kB", rss(pid));
    drop((s, r));
    std::thread::sleep(Duration::from_millis(1000));
    let a = cpu_time(pid);
    std::thread::sleep(Duration::from_millis(500));
    let b = cpu_time(pid);
    assert!(b - a < 0.05, "server still busy: {a} -> {b}");
}

/// P9-14: tcp_keepalives_idle/interval/count and tcp_user_timeout, set on the
/// accepted socket at connection start and by SET, are shown as the socket has
/// them (pqcomm.c pq_getkeepalives*): the system default for 0, 0 on a Unix
/// socket, 0 for an option the OS lacks. Same output as stock over TCP and Unix.
#[test]
fn tcp_keepalives_show() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    stop(&bin, &mut stock);
    stop(&bin, &mut ours);
    restart_listening(&bin, &mut stock, true, "127.0.0.1");
    restart_listening(&bin, &mut ours, false, "127.0.0.1");
    let show = "select name, setting from pg_settings where name like 'tcp_%' order by 1";
    let script = [
        "-c",
        "show tcp_keepalives_idle",
        "-c",
        "show tcp_keepalives_interval",
        "-c",
        "show tcp_keepalives_count",
        "-c",
        "show tcp_user_timeout",
        "-c",
        "set tcp_keepalives_idle = 61; set tcp_keepalives_interval = 7",
        "-c",
        "set tcp_keepalives_count = 4; set tcp_user_timeout = 5000",
        "-c",
        show,
        "-c",
        "set tcp_keepalives_idle = 0; set tcp_keepalives_count = 0",
        "-c",
        show,
        "-c",
        "show tcp_keepalives_idle",
    ];
    let run = |s: &Server, tcp: bool| {
        let host = if tcp {
            "127.0.0.1".to_string()
        } else {
            s.dir.display().to_string()
        };
        let o = Command::new(bin.join("psql"))
            .args(["-X", "-A", "-h", &host, "-p", &s.port.to_string()])
            .args(["-U", "postgres", "-d", "postgres"])
            .args(script)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
    };
    for tcp in [true, false] {
        let (a, b) = (run(&stock, tcp), run(&ours, tcp));
        assert_eq!(a, b, "tcp={tcp}");
        if tcp {
            assert!(a.contains("tcp_keepalives_idle|61"), "{a}");
            assert!(a.contains("tcp_keepalives_interval|7"), "{a}");
            assert!(a.contains("tcp_keepalives_count|4"), "{a}");
        } else {
            assert!(!a.contains("|61") && !a.contains("|7\n"), "{a}");
        }
    }
    stop(&bin, &mut stock);
    stop(&bin, &mut ours);
}

/// P9-14: `client_connection_check_interval` (same SET/SHOW as stock): a client
/// that vanished during a long query ends the query (FATAL "connection to
/// client lost") and its locks are released, long before the query would end.
#[test]
fn client_connection_check_interval() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let args = [
        "-c",
        "set client_connection_check_interval = 1000",
        "-c",
        "show client_connection_check_interval",
        "-c",
        "set client_connection_check_interval = 0",
    ];
    assert_eq!(stock.psql(&args), ours.psql(&args));
    drop(stock);
    let out = ours.psql(&["-c", "create table t (id int)"]);
    assert!(!out.contains("ERROR"), "{out}");
    let sleep = "select pg_sleep(120)";
    let opts = "-c client_connection_check_interval=200";
    let mut client = Command::new(bin.join("psql"))
        .args(["-X", "-q", "-h"])
        .arg(&ours.dir)
        .args([
            "-p",
            &ours.port.to_string(),
            "-U",
            "postgres",
            "-d",
            "postgres",
        ])
        .args(["-c", "begin", "-c", "lock table t", "-c", sleep])
        .env("PGOPTIONS", opts)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let held = || {
        let o = ours.psql(&[
            "-Atc",
            "select count(*) from pg_locks where relation = 't'::regclass and mode = 'AccessExclusiveLock'",
        ]);
        o.trim() == "1"
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !held() {
        assert!(Instant::now() < deadline, "the lock was never taken");
        std::thread::sleep(Duration::from_millis(50));
    }
    // the client vanishes
    client.kill().unwrap();
    client.wait().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while held() {
        assert!(
            Instant::now() < deadline,
            "the vanished client's lock is still held"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `sql/altertable.sql` (P1-102: ALTER CONSTRAINT, REPLICA IDENTITY,
/// SET STATISTICS/STORAGE/COMPRESSION, SET/DROP EXPRESSION, OF type,
/// SET TABLESPACE/LOGGED, CLUSTER ON, reloptions) through `difftest`,
/// simple and extended protocol: zero differences.
#[test]
fn altertable() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/altertable.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "altertable.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 100, "{sum:?}");
    }
}

/// P1-71: SET TABLESPACE (ALL IN, partitioned, toast), ALTER TABLESPACE,
/// temp_tablespaces, pg_shdepend, VACUUM FULL, DROP TABLESPACE.
#[test]
fn tablespace_vacuum() {
    difftest_file(
        "tablespace_vacuum.sql",
        include_str!("sql/tablespace_vacuum.sql"),
        90,
    );
}

/// P1-71: tablespace pg_shdepend rows, DROP OWNED / REASSIGN OWNED, ALTER
/// TABLESPACE options and plans, SET TABLESPACE privileges and transactions,
/// VACUUM FULL odds and ends.
#[test]
fn tablespace_deps() {
    difftest_file(
        "tablespace_deps.sql",
        include_str!("sql/tablespace_deps.sql"),
        100,
    );
}

/// P1-71: a crash in the middle of ALTER TABLE ... SET TABLESPACE, and one
/// right after it commits. Stock and ferrogres run the same script; each
/// is killed with the transaction open (ours SIGKILLed, stock stopped
/// immediate) and restarted: ours on its own folder, so it recovers by
/// itself. The table, its TOAST data and index come back intact with the
/// same files on disk as on stock (no file left that stock would have
/// removed, none gone that it keeps). Then the same after the commit, with
/// stock recovering ours.
#[test]
fn set_tablespace_crash() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "set_tablespace_setup.sql"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let check = |s: &Server| s.psql(&["-f", "set_tablespace_check.sql"]);
    let want = check(&stock);
    assert!(
        want.contains("200 |") && want.contains("stc_a") && !want.contains("ERROR"),
        "{want}"
    );
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    // the move, in flight: a held-open transaction
    let hold = |s: &Server, sql: &str| -> Child {
        let mut c = Command::new(s.bin.join("psql"))
            .args(["-X", "-q", "-h"])
            .arg(&s.dir)
            .args([
                "-p",
                &s.port.to_string(),
                "-U",
                "postgres",
                "-d",
                "postgres",
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        use std::io::Write;
        let stdin = c.stdin.as_mut().unwrap();
        stdin.write_all(sql.as_bytes()).unwrap();
        stdin.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let q = "select count(*) from pg_stat_activity \
                 where query like '%pg_sleep(600)%' and pid <> pg_backend_pid()";
        while !s.psql(&["-tA", "-c", q]).starts_with('1') {
            assert!(Instant::now() < deadline, "the move did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
        c
    };
    let crash = |ours: &mut Server, stock: &Server, holders: Vec<Child>| {
        let mut child = ours.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let st = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(stock.dir.join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .output()
            .unwrap();
        assert!(st.status.success());
        for mut h in holders {
            let _ = h.kill();
            let _ = h.wait();
        }
    };
    let held = "begin; alter table stc_t set tablespace stc_b; select pg_sleep(600);\n";
    let h = vec![hold(&stock, held), hold(&ours, held)];
    crash(&mut ours, &stock, h);
    restart(&bin, &mut stock, true);
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ours.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let want = check(&stock);
    assert!(
        want.contains("200 |") && want.contains("stc_a") && !want.contains("ERROR"),
        "{want}"
    );
    let got = check(&ours);
    assert!(
        want == got,
        "after in-flight crash: {}",
        first_diff(&want, &got)
    );
    // committed, then crashed before any checkpoint
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-c", "alter table stc_t set tablespace stc_b"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let want = check(&stock);
    assert!(want.contains("stc_b") && !want.contains("ERROR"), "{want}");
    let got = check(&ours);
    assert!(want == got, "after commit: {}", first_diff(&want, &got));
    crash(&mut ours, &stock, Vec::new());
    restart(&bin, &mut stock, true);
    start_stock_on(&bin, &ours);
    let want = check(&stock);
    let got = check(&ours);
    assert!(
        want.contains("stc_b") && want.contains("200 |") && !want.contains("ERROR"),
        "{want}"
    );
    assert!(
        want == got,
        "stock recovering ours after commit: {}",
        first_diff(&want, &got)
    );
}

/// P1-71: DROP TABLESPACE refuses while another database has a table in it
/// (and works after it is dropped); VACUUM FULL there; pg_tablespace_size
/// counts it. psql output equals stock's.
#[test]
fn tablespace_other_db() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let run = |s: &Server| -> String {
        let mut out = s.psql(&[
            "-c",
            "set allow_in_place_tablespaces = true",
            "-c",
            "create tablespace tod_a location ''",
            "-c",
            "create database tod_db",
        ]);
        let db = |sql: &str| s.psql(&["-d", "tod_db", "-c", sql]);
        out += &db("create table tod_t (a int, b text) tablespace tod_a");
        out += &db("insert into tod_t select g, repeat('x', 500) from generate_series(1, 200) g");
        out += &s.psql(&["-c", "checkpoint"]);
        out += &s.psql(&["-c", "drop tablespace tod_a"]);
        out += &s.psql(&["-c", "select pg_tablespace_size('tod_a') > 100000"]);
        out += &db("vacuum full tod_t");
        out += &db("alter table tod_t set tablespace pg_default");
        out += &s.psql(&["-c", "checkpoint"]);
        out += &s.psql(&["-c", "select pg_tablespace_size('tod_a') < 100000"]);
        out += &db("alter table tod_t set tablespace tod_a");
        out += &db("drop table tod_t");
        out += &s.psql(&["-c", "drop tablespace tod_a"]);
        out += &s.psql(&[
            "-c",
            "select count(*) from pg_tablespace where spcname = 'tod_a'",
        ]);
        out
    };
    let want = run(&stock);
    assert!(want.contains("is not empty"), "{want}");
    let got = run(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// `sql/fkeys.sql` (P2-4c: FOREIGN KEY constraints, their catalog rows
/// and RI triggers, ON DELETE/UPDATE actions, deferred checks and SET
/// CONSTRAINTS) through `difftest`, simple and extended protocol: zero differences.
#[test]
fn fkeys() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/fkeys.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "fkeys.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 150, "{sum:?}");
    }
}

/// `sql/fk_audit.sql` (P1-89a): foreign key integrity edge cases: MATCH
/// FULL/SIMPLE partial keys, self references, deferred events with
/// savepoints, exception blocks and procedure COMMIT/ROLLBACK, TRUNCATE,
/// replica role, [NOT] ENFORCED, NOT VALID, ALTER COLUMN TYPE, DROP INDEX
/// a foreign key uses, partitioned tables on either side (attach, detach,
/// rows moving between partitions), RLS and owners in RI actions, rewrites
/// with pending events. Zero differences from stock.
#[test]
fn fk_audit() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/fk_audit.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(&mut a, &mut b, &script, "fk_audit.sql", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 600, "{sum:?}");
}

/// `sql/extension.sql` (P1-85: CREATE/ALTER/DROP EXTENSION, membership,
/// errors) and `sql/citext.sql` (contrib/citext's own regression script)
/// through `difftest`, simple protocol: zero differences.
#[test]
fn extension_citext() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    for (name, min) in [("extension.sql", 40), ("citext.sql", 300)] {
        let text = match name {
            "extension.sql" => include_str!("sql/extension.sql"),
            _ => include_str!("sql/citext.sql"),
        };
        let script = difftest::split::split(text);
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            name,
            &difftest::Options::default(),
            &mut out,
        )
        .unwrap();
        assert_eq!(sum.differ, 0, "{name}:\n{}", String::from_utf8_lossy(&out));
        assert!(sum.statements > min, "{name}: {sum:?}");
    }
}

/// P1-325: `sql/case_mapping.sql` (lower/upper/initcap, ILIKE, `~*`, expression
/// indexes, citext over non-ASCII strings) in databases with a libc UTF-8
/// ctype, the C ctype and the builtin C.UTF-8 / PG_UNICODE_FAST locales:
/// zero differences from stock.
#[test]
fn case_mapping_locales() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let dbs = [
        (
            "case_lib",
            "LOCALE_PROVIDER libc LC_COLLATE 'en_US.UTF-8' LC_CTYPE 'en_US.UTF-8'",
        ),
        ("case_c", "LOCALE_PROVIDER libc LC_COLLATE 'C' LC_CTYPE 'C'"),
        (
            "case_cu",
            "LOCALE_PROVIDER libc LC_COLLATE 'C.UTF-8' LC_CTYPE 'C.UTF-8'",
        ),
        (
            "case_bu",
            "LOCALE_PROVIDER builtin BUILTIN_LOCALE 'C.UTF-8'",
        ),
        (
            "case_bf",
            "LOCALE_PROVIDER builtin BUILTIN_LOCALE 'PG_UNICODE_FAST'",
        ),
    ];
    let create: String = dbs
        .iter()
        .map(|(n, o)| format!("CREATE DATABASE {n} TEMPLATE template0 ENCODING 'UTF8' {o};\n"))
        .collect();
    let create = difftest::split::split(&create);
    let script = difftest::split::split(include_str!("sql/case_mapping.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(&mut a, &mut b, &create, "create", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    for (name, _) in dbs {
        let (mut sc, mut oc) = (config(&stock), config(&ours));
        sc.dbname = name.into();
        oc.dbname = name.into();
        let mut a = difftest::Session::connect(sc).unwrap();
        let mut b = difftest::Session::connect(oc).unwrap();
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, name, &opts, &mut out).unwrap();
        assert_eq!(sum.differ, 0, "{name}:\n{}", String::from_utf8_lossy(&out));
        assert!(sum.statements > 40, "{name}: {sum:?}");
    }
}

/// P1-337: `sql/case_mapping_sb.sql` in LATIN1 / LATIN2 / LATIN9 databases with a
/// single-byte libc ctype (strlower_libc_sb etc.): zero differences from stock.
#[test]
fn case_mapping_single_byte() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let dbs = [
        ("case_l1", "LATIN1", "en_US.ISO8859-1"),
        ("case_l2", "LATIN2", "cs_CZ.ISO8859-2"),
        ("case_l9", "LATIN9", "en_US.ISO8859-15"),
    ];
    let create: String = dbs
        .iter()
        .map(|(n, e, l)| {
            format!(
                "CREATE DATABASE {n} TEMPLATE template0 ENCODING '{e}' LC_COLLATE '{l}' LC_CTYPE '{l}';\n"
            )
        })
        .collect();
    let create = difftest::split::split(&create);
    let script = difftest::split::split(include_str!("sql/case_mapping_sb.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(&mut a, &mut b, &create, "create", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    for (name, _, _) in dbs {
        let (mut sc, mut oc) = (config(&stock), config(&ours));
        sc.dbname = name.into();
        oc.dbname = name.into();
        let mut a = difftest::Session::connect(sc).unwrap();
        let mut b = difftest::Session::connect(oc).unwrap();
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, name, &opts, &mut out).unwrap();
        assert_eq!(sum.differ, 0, "{name}:\n{}", String::from_utf8_lossy(&out));
        assert!(sum.statements > 30, "{name}: {sum:?}");
    }
}

/// P1-326: `sql/collate_order.sql` (ORDER BY, comparison operators, min/max,
/// btree scans, CLUSTER, citext over mixed-case and accented strings) in
/// databases with a libc en_US.UTF-8 / de_DE.UTF-8 (strcoll) and C / C.UTF-8
/// (bytewise) collation: zero differences from stock.
#[test]
fn libc_collation_order() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let dbs = [
        ("ord_lib", "en_US.UTF-8"),
        ("ord_de", "de_DE.UTF-8"),
        ("ord_c", "C"),
        ("ord_cu", "C.UTF-8"),
    ];
    let create: String = dbs
        .iter()
        .map(|(n, l)| {
            format!(
                "CREATE DATABASE {n} TEMPLATE template0 ENCODING 'UTF8' LOCALE_PROVIDER libc \
                 LC_COLLATE '{l}' LC_CTYPE '{l}';\n"
            )
        })
        .collect();
    let create = difftest::split::split(&create);
    let script = difftest::split::split(include_str!("sql/collate_order.sql"));
    let (stock, ours) = both(&bin);
    let opts = difftest::Options::default();
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(&mut a, &mut b, &create, "create", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    for (name, _) in dbs {
        let (mut sc, mut oc) = (config(&stock), config(&ours));
        sc.dbname = name.into();
        oc.dbname = name.into();
        let mut a = difftest::Session::connect(sc).unwrap();
        let mut b = difftest::Session::connect(oc).unwrap();
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, name, &opts, &mut out).unwrap();
        assert_eq!(sum.differ, 0, "{name}:\n{}", String::from_utf8_lossy(&out));
        assert!(sum.statements > 50, "{name}: {sum:?}");
    }
}

/// `sql/test_planner.sql` (P8-15): planner integration on the extension
/// API with the test_planner library (crates/contrib/src/test_planner.rs)
/// against stock with regress.so's test_support_func and eqsel
/// (`sql/test_planner_setup*.sql`): a restriction estimator reading the
/// column's statistics, support function selectivity/cost/rows; zero
/// differences. Then on ours only: an estimator in a function named
/// `eqsel` (another schema) and a join estimator are the extension's,
/// SupportRequestSimplify and SupportRequestIndexCondition.
#[test]
fn extension_test_planner() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/test_planner.sql"));
    let stock_setup = include_str!("sql/test_planner_setup_stock.sql")
        .replace("@REGRESSLIB@", &regress_lib(&bin));
    let setups = [
        stock_setup.as_str(),
        include_str!("sql/test_planner_setup.sql"),
    ];
    let (stock, ours) = both(&bin);
    let mut sessions = [
        difftest::Session::connect(config(&stock)).unwrap(),
        difftest::Session::connect(config(&ours)).unwrap(),
    ];
    for (s, setup) in sessions.iter_mut().zip(setups) {
        for st in difftest::split::split(setup).statements {
            let o = s.run(&st.sql, None, false, false);
            let err = o.msgs.iter().find(|m| matches!(m, B::ErrorResponse(_)));
            assert!(err.is_none() && o.lost.is_none(), "{}: {err:?}", st.sql);
        }
    }
    let [a, b] = &mut sessions;
    let opts = difftest::Options::default();
    let mut out = Vec::new();
    let sum = difftest::compare(a, b, &script, "test_planner.sql", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 15, "{sum:?}");
    let mut run = |sql: &str| -> String {
        let o = b.run(sql, None, false, false);
        difftest::diff::render(&o, false, &Default::default()).join("\n")
    };
    for sql in [
        "CREATE FUNCTION est.fixedsel(internal, oid, internal, integer) RETURNS float8 \
         AS '$libdir/test_planner', 'test_fixedsel' LANGUAGE C STRICT",
        "CREATE FUNCTION est.fixedjoinsel(internal, oid, internal, int2, internal) \
         RETURNS float8 AS '$libdir/test_planner', 'test_fixedjoinsel' LANGUAGE C STRICT",
        "CREATE OPERATOR ==== (PROCEDURE = int4eq, LEFTARG = int4, RIGHTARG = int4, \
         RESTRICT = est.fixedsel, JOIN = est.fixedjoinsel)",
        "CREATE FUNCTION my_plus(int, int) RETURNS int LANGUAGE internal IMMUTABLE STRICT \
         AS $$int4pl$$ SUPPORT test_support_func",
        "CREATE INDEX tp_a ON tp (a)",
        // a type whose ANALYZE is test_typanalyze, and an estimator
        // reading the slot it stores
        "CREATE TYPE myint",
        "CREATE FUNCTION myint_in(cstring) RETURNS myint AS 'int4in' \
         LANGUAGE internal IMMUTABLE STRICT",
        "CREATE FUNCTION myint_out(myint) RETURNS cstring AS 'int4out' \
         LANGUAGE internal IMMUTABLE STRICT",
        "CREATE FUNCTION myint_analyze(internal) RETURNS bool \
         AS '$libdir/test_planner', 'test_typanalyze' LANGUAGE C STRICT",
        "CREATE TYPE myint (INPUT = myint_in, OUTPUT = myint_out, INTERNALLENGTH = 4, \
         PASSEDBYVALUE, ALIGNMENT = int4, ANALYZE = myint_analyze)",
        "CREATE FUNCTION myint_eq(myint, int4) RETURNS bool AS 'int4eq' \
         LANGUAGE internal IMMUTABLE STRICT",
        "CREATE FUNCTION est.evensel(internal, oid, internal, integer) RETURNS float8 \
         AS '$libdir/test_planner', 'test_evensel' LANGUAGE C STRICT",
        "CREATE OPERATOR ### (PROCEDURE = myint_eq, LEFTARG = myint, RIGHTARG = int4, \
         RESTRICT = est.evensel)",
        "CREATE TABLE ta (v myint)",
        "INSERT INTO ta SELECT (CASE WHEN g % 4 = 0 THEN 2 ELSE 1 END)::text::myint \
         FROM generate_series(1, 10000) g",
        "ANALYZE ta",
    ] {
        let r = run(sql);
        assert!(!r.contains("error"), "{sql}: {r}");
    }
    // 0.0123 of 10000 rows; 0.000321 of 10000 x 10000
    let r = run("EXPLAIN SELECT * FROM tp WHERE b ==== 3");
    assert!(r.contains("rows=123 "), "{r}");
    let r = run("EXPLAIN SELECT * FROM tp x JOIN tp y ON x.a ==== y.b");
    assert!(r.contains("rows=32100 "), "{r}");
    // SupportRequestSimplify: my_plus(a, 0) is a
    let r = run("EXPLAIN (VERBOSE, COSTS OFF) SELECT my_plus(a, 0), my_plus(a, 1) FROM tp");
    assert!(r.contains("Output: a, my_plus(a, 1)"), "{r}");
    // SupportRequestIndexCondition: my_int_eq(a, 42) is a = 42
    run("SET enable_seqscan = off");
    let r = run("EXPLAIN (COSTS OFF) SELECT * FROM tp WHERE my_int_eq(a, 42)");
    assert!(r.contains("Index Cond: (a = 42)"), "{r}");
    run("RESET enable_seqscan");
    // typanalyze: its slot is stored and read back by the estimator
    let r = run(
        "SELECT stakind1, stanumbers1, stanullfrac FROM pg_statistic \
         WHERE starelid = 'ta'::regclass",
    );
    assert!(r.contains("150") && r.contains("{0.25}"), "{r}");
    let r = run("EXPLAIN SELECT * FROM ta WHERE v ### 2");
    assert!(r.contains("rows=2500 "), "{r}");
}

/// `sql/tsm_system.sql` (P8-12): tsm_system_rows / tsm_system_time on the
/// extension API (block walk, counts, errors) and passwordcheck's
/// `check_password_hook`, through `difftest`: zero differences.
#[test]
fn extension_tsm_system() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/tsm_system.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let opts = difftest::Options::default();
    let mut out = Vec::new();
    let sum =
        difftest::compare(&mut a, &mut b, &script, "tsm_system.sql", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 30, "{sum:?}");
}

/// `sql/pg_trgm.sql` (P1-86): contrib/pg_trgm's regression scripts without
/// the GiST/GIN parts, through `difftest`: zero differences.
#[test]
fn extension_pg_trgm() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/pg_trgm.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "pg_trgm.sql", &opts, &mut out).unwrap();
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        assert!(sum.statements > 100, "{sum:?}");
    }
}

/// `sql/pg_plan_advice.sql` (P1-344): gather and partitionwise advice
/// enforced (Disabled nodes, conflicting and inapplicable feedback),
/// scan advice per range table entry and plan name, set operation arms,
/// semi join clause order, pg_overexplain range tables,
/// through `difftest`: zero differences.
#[test]
fn extension_pg_plan_advice() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/pg_plan_advice.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "pg_plan_advice.sql",
        &opts,
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 30, "{sum:?}");
}

/// P8-3a: auto_explain (on the extension API's executor hooks) logs each
/// statement's plan as stock does: text and JSON, ANALYZE without timing,
/// pg_overexplain's DEBUG through log_extension_options, sampling off
/// (durations masked).
#[test]
fn extension_auto_explain() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let notices = |s: &Server| {
        let mut c = difftest::Session::connect(config(s)).unwrap();
        let mut out = Vec::new();
        for sql in [
            "LOAD 'auto_explain'",
            "SET auto_explain.log_min_duration = 0",
            "SET auto_explain.log_level = notice",
            "SELECT 1 AS x",
            "SET auto_explain.log_format = json",
            "SELECT 1 AS x",
            "LOAD 'pg_overexplain'",
            "SET auto_explain.log_format = text",
            "SET auto_explain.log_extension_options = 'debug'",
            "SELECT 1 AS x",
            "SET auto_explain.log_extension_options = ''",
            "SET auto_explain.log_analyze = on",
            "SET auto_explain.log_timing = off",
            "SELECT count(*) FROM generate_series(1, 3)",
            "SET auto_explain.sample_rate = 0",
            "SELECT 2 AS y",
        ] {
            let o = c.run(sql, None, false, false);
            assert!(o.lost.is_none(), "{sql}: {o:?}");
            for m in o.msgs.iter().filter(|m| matches!(m, B::NoticeResponse(_))) {
                let t = field(m, b'M').unwrap_or_default();
                // duration: <ms> ms  plan: ...
                let t = match t.split_once(" ms  plan:") {
                    Some((_, rest)) => format!("duration: X ms  plan:{rest}"),
                    None => t,
                };
                out.push(format!("{sql}: {t}"));
            }
        }
        out
    };
    let (a, b) = (notices(&stock), notices(&ours));
    assert_eq!(a, b);
    assert_eq!(a.len(), 4, "{a:#?}");
}

/// `sql/pgcrypto.sql` (P1-318a): contrib/pgcrypto's digest, hmac, encrypt,
/// crypt, gen_salt and PGP round trips through `difftest`: zero differences.
#[test]
fn extension_pgcrypto() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/pgcrypto.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(&mut a, &mut b, &script, "pgcrypto.sql", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 30, "{sum:?}");
}

/// P1-93: `sql/prepare.sql` (SQL PREPARE / EXECUTE / DEALLOCATE,
/// `pg_prepared_statements`, plan_cache_mode, EXPLAIN EXECUTE, replanning
/// after DDL, CREATE TABLE AS EXECUTE) through psql on fresh stock and
/// ferrogres folders: identical output.
#[test]
fn prepare() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "prepare.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "prepare.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("cached plan must not change result type")
            && a.contains("wrong number of parameters for prepared statement"),
        "stock:\n{a}"
    );
    assert!(a == b, "prepare.sql: {}", first_diff(&a, &b));
    // P2-46 (plancache.sql): a plan depends on the relation a regclass
    // constant names, so recreating the sequence replans it.
    let args = [
        "-c",
        "create temp sequence seq",
        "-c",
        "prepare p2 as select nextval('seq')",
        "-c",
        "execute p2",
        "-c",
        "drop sequence seq",
        "-c",
        "create temp sequence seq",
        "-c",
        "execute p2",
    ];
    let (a, b) = (stock.psql(&args), ours.psql(&args));
    assert!(!a.contains("ERROR"), "stock:\n{a}");
    assert!(a == b, "regclass dependency: {}", first_diff(&a, &b));
}

/// P1-95: `sql/like_collate.sql` (CREATE TABLE ... LIKE with every INCLUDING
/// option, column COLLATE in CREATE/ALTER TABLE, CREATE/ALTER/DROP COLLATION,
/// pg_collation rows, collation errors, psql `\d`) through psql on fresh stock
/// and ferrogres folders: identical output. Only C/POSIX-like ordering is
/// compared (other libc/ICU locales compare as C for now).
#[test]
fn like_collate() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "like_collate.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "like_collate.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    if let Ok(d) = std::env::var("FERRO_DUMP_DIR") {
        let _ = std::fs::write(format!("{d}/like_collate.stock"), &a);
        let _ = std::fs::write(format!("{d}/like_collate.ours"), &b);
    }
    assert!(
        a.contains("collate_test1") && a.contains("test_like_id_3"),
        "stock:\n{a}"
    );
    assert!(a == b, "like_collate.sql: {}", first_diff(&a, &b));
}

/// P1-213: `sql/encoding_case.sql` (builtin-provider case mapping, conversions with
/// combined characters and GB18030 mapping functions, COMMENT ON CONVERSION,
/// multibyte text functions) through psql on fresh stock and ferrogres folders:
/// identical output.
#[test]
fn encoding_case() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "encoding_case.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "encoding_case.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    if let Ok(d) = std::env::var("FERRO_DUMP_DIR") {
        let _ = std::fs::write(format!("{d}/encoding_case.stock"), &a);
        let _ = std::fs::write(format!("{d}/encoding_case.ours"), &b);
    }
    assert!(
        a.contains("COMMENT ON CONVERSION") && a.contains("ǅxx"),
        "stock:\n{a}"
    );
    assert!(a == b, "encoding_case.sql: {}", first_diff(&a, &b));
}

/// P1-346a: client_encoding conversion at the wire boundary in a UTF8 database,
/// raw protocol messages for LATIN1, WIN1252, EUC_JP and SJIS clients (startup
/// parameter, SET/RESET): rows, column names, notices, errors (untranslatable
/// output, invalid input bytes), NOTIFY, COPY TO/FROM (text, CSV, ENCODING) and
/// extended protocol names and Bind text params. Same messages as stock.
#[test]
fn client_encoding_wire() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    // (client encoding, non-ASCII sample, bytes invalid in it, names: column,
    // statement, portal, missing statement)
    let cases: [(&str, &str, &[u8], [&str; 4]); 4] = [
        (
            "LATIN1",
            "café Ünïcødé",
            b"",
            ["çolümn", "stmté", "pörtal", "nö"],
        ),
        (
            "WIN1252",
            "€uro – „quotes“ é",
            b"\x81",
            ["€col", "š", "ž", "Ÿ"],
        ),
        (
            "EUC_JP",
            "日本語テキスト ｶﾅ",
            b"\xc6'",
            ["列名", "文", "門", "無い"],
        ),
        (
            "SJIS",
            "表示 日本語 ｶﾅ",
            b"\x81 ",
            ["列名表", "文", "門", "無い"],
        ),
    ];
    let fields = |m: B| match m {
        B::ErrorResponse(f) => B::ErrorResponse(
            f.into_iter()
                .filter(|(c, _)| b"SVCMDHPW".contains(c))
                .collect(),
        ),
        B::NoticeResponse(f) => B::NoticeResponse(
            f.into_iter()
                .filter(|(c, _)| b"SVCMDHPW".contains(c))
                .collect(),
        ),
        B::NotificationResponse {
            channel, payload, ..
        } => B::NotificationResponse {
            pid: 0,
            channel,
            payload,
        },
        m => m,
    };
    let cat = |parts: &[&[u8]]| parts.concat();
    for (enc, sample, bad, [col, stmt, portal, missing]) in cases {
        let e = |s: &str| types::mb::from_utf8(enc, s.as_bytes()).unwrap();
        let t = e(sample);
        let lit = cat(&[b"'", &t, b"'"]);
        let run = |srv: &Server| {
            let mut st = UnixStream::connect(srv.socket()).unwrap();
            st.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
            let mut r = BufReader::new(st.try_clone().unwrap());
            Startup::Message {
                version: wire::PROTOCOL_3_0,
                params: vec![
                    (b"user".to_vec(), b"postgres".to_vec()),
                    (b"database".to_vec(), b"postgres".to_vec()),
                    (b"client_encoding".to_vec(), enc.as_bytes().to_vec()),
                ],
            }
            .write(&mut st)
            .unwrap();
            let mut out: Vec<B> = until_ready(&mut r)
                .into_iter()
                .filter(
                    |m| matches!(m, B::ParameterStatus { name, .. } if name == b"client_encoding"),
                )
                .collect();
            // a query, then what it gets; COPY FROM STDIN is sent `copy_in`
            let mut q = |sql: Vec<u8>, copy_in: &[u8]| {
                F::Query(sql).write(&mut st).unwrap();
                loop {
                    let m = wire::read_backend(&mut r).unwrap();
                    if matches!(m, B::CopyInResponse(_)) {
                        F::CopyData(copy_in.to_vec()).write(&mut st).unwrap();
                        F::CopyDone.write(&mut st).unwrap();
                    }
                    let done = matches!(m, B::ReadyForQuery(_));
                    out.push(fields(m));
                    if done {
                        break;
                    }
                }
            };
            let col = e(col);
            q(
                cat(&[
                    b"SELECT ",
                    &lit,
                    b" AS \"",
                    &col,
                    b"\", length(",
                    &lit,
                    b"), octet_length(",
                    &lit,
                    b")",
                ]),
                b"",
            );
            q(
                b"SELECT 'a' AS x UNION ALL SELECT U&'\\0E01' UNION ALL SELECT 'b'".to_vec(),
                b"",
            );
            q(b"SELECT 1 AS U&\"\\0E01\"".to_vec(), b"");
            q(
                cat(&[b"DO $$ BEGIN RAISE NOTICE '%', ", &lit, b"; END $$"]),
                b"",
            );
            q(
                b"BEGIN; DO $$ BEGIN RAISE NOTICE 'one'; RAISE NOTICE '%', U&'\\0E01'; END $$; SELECT 1"
                    .to_vec(),
                b"",
            );
            q(b"ROLLBACK".to_vec(), b"");
            q(cat(&[b"SELECT ", &lit, b"::int"]), b"");
            q(b"SELECT U&'\\0E01'::int".to_vec(), b"");
            q(cat(&[b"SELECT '", &t, bad, b"x'"]), b"");
            q(b"SET client_encoding = 'UTF8'".to_vec(), b"");
            q(cat(&[b"SELECT '", sample.as_bytes(), b"' AS v"]), b"");
            q(b"RESET client_encoding".to_vec(), b"");
            q(cat(&[b"SELECT ", &lit, b" AS v"]), b"");
            q(b"SET client_encoding = 'SQL_ASCII'".to_vec(), b"");
            q(
                cat(&[b"SELECT '", sample.as_bytes(), b"' AS v, U&'\\0E01'"]),
                b"",
            );
            q(b"SELECT '\xff'".to_vec(), b"");
            q(
                cat(&[b"SET client_encoding = '", enc.as_bytes(), b"'"]),
                b"",
            );
            q(b"SET client_encoding = 'MULE_INTERNAL'".to_vec(), b"");
            q(cat(&[b"LISTEN c; NOTIFY c, ", &lit]), b"");
            q(
                cat(&[b"COPY (SELECT ", &lit, b" AS a, 2 AS b) TO STDOUT"]),
                b"",
            );
            q(
                cat(&[
                    b"COPY (SELECT ",
                    &lit,
                    b" AS a, 2 AS b) TO STDOUT (FORMAT csv, HEADER)",
                ]),
                b"",
            );
            q(
                cat(&[
                    b"COPY (SELECT ",
                    &lit,
                    b" AS a) TO STDOUT (ENCODING 'UTF8')",
                ]),
                b"",
            );
            q(b"COPY (SELECT U&'\\0E01' AS a) TO STDOUT".to_vec(), b"");
            q(b"CREATE TEMP TABLE ce (x text)".to_vec(), b"");
            q(b"COPY ce FROM STDIN".to_vec(), &cat(&[&t, b"\n"]));
            q(
                b"COPY ce FROM STDIN (FORMAT csv)".to_vec(),
                &cat(&[b"\"", &t, b"\"\n"]),
            );
            q(b"COPY ce FROM STDIN".to_vec(), &cat(&[&t, bad, b"\n"]));
            q(
                b"SELECT x, length(x), octet_length(x) FROM ce".to_vec(),
                b"",
            );
            // extended protocol: names, query text and text params
            let msgs = vec![
                F::Parse {
                    name: e(stmt),
                    query: cat(&[b"SELECT $1::text || ", &lit, b" AS \"", &col, b"\""]),
                    param_types: vec![],
                },
                F::Bind {
                    portal: e(portal),
                    statement: e(stmt),
                    param_formats: vec![],
                    params: vec![Some(t.clone())],
                    result_formats: vec![],
                },
                F::Describe(wire::Target::Portal, e(portal)),
                F::Execute {
                    portal: e(portal),
                    max_rows: 0,
                },
                F::Sync,
                // binary text values are converted too (textsend's pq_sendtext)
                F::Bind {
                    portal: vec![],
                    statement: e(stmt),
                    param_formats: vec![],
                    params: vec![Some(t.clone())],
                    result_formats: vec![1],
                },
                F::Execute {
                    portal: vec![],
                    max_rows: 0,
                },
                F::Sync,
                F::Bind {
                    portal: e(portal),
                    statement: e(stmt),
                    param_formats: vec![],
                    params: vec![Some(cat(&[&t, bad]))],
                    result_formats: vec![],
                },
                F::Sync,
                F::Describe(wire::Target::Statement, e(missing)),
                F::Sync,
                F::Parse {
                    name: vec![],
                    query: b"SELECT U&'\\0E01' AS a, 'x' AS b".to_vec(),
                    param_types: vec![],
                },
                F::Bind {
                    portal: vec![],
                    statement: vec![],
                    param_formats: vec![],
                    params: vec![],
                    result_formats: vec![1, 0],
                },
                F::Execute {
                    portal: vec![],
                    max_rows: 0,
                },
                F::Sync,
            ];
            for m in msgs {
                let sync = matches!(m, F::Sync);
                m.write(&mut st).unwrap();
                if sync {
                    out.extend(until_ready(&mut r).into_iter().map(fields));
                }
            }
            out
        };
        let (a, b) = (run(&stock), run(&ours));
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert_eq!(x, y, "{enc}: message {i}");
        }
        assert_eq!(a.len(), b.len(), "{enc}: message count");
    }
}

/// P1-346b: LATIN1, WIN1252 and SQL_ASCII databases store text in their
/// encoding: `sql/single_byte_enc.sql` (pageinspect heap and btree bytes,
/// octet_length/chr/ascii/convert_*, untranslatable input, C-collation byte
/// order, LIKE/ILIKE/regex, COPY, catalogs) with zero differences, and raw
/// protocol messages for UTF8 and LATIN1 clients (startup refusal of a
/// client encoding without a conversion included) identical to stock.
#[test]
fn single_byte_server_encoding() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let dbs = [
        ("sb_l1", "LATIN1"),
        ("sb_w1252", "WIN1252"),
        ("sb_ascii", "SQL_ASCII"),
    ];
    let create: String = dbs
        .iter()
        .map(|(n, e)| {
            format!("CREATE DATABASE {n} TEMPLATE template0 ENCODING '{e}' LOCALE 'C';\n")
        })
        .collect();
    let (stock, ours) = both(&bin);
    let opts = difftest::Options::default();
    let session = |s: &Server, db: &str| {
        let mut c = config(s);
        c.dbname = db.into();
        difftest::Session::connect(c).unwrap()
    };
    let mut out = Vec::new();
    let (mut a, mut b) = (session(&stock, "postgres"), session(&ours, "postgres"));
    let create = difftest::split::split(&create);
    let sum = difftest::compare(&mut a, &mut b, &create, "create", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    // SQL_ASCII: bytes as given, character functions count bytes (substr,
    // LIKE and regexes still count characters: see storage::dbenc)
    let ascii = "CREATE EXTENSION pageinspect;\n\
        CREATE TABLE t (a text, d name);\n\
        INSERT INTO t VALUES ('café €', 'naïve');\n\
        CREATE INDEX ti ON t (a);\n\
        SELECT a, d, octet_length(a), md5(a), convert_to(a, 'UTF8') FROM t;\n\
        SELECT t_data FROM heap_page_items(get_raw_page('t', 0));\n\
        SELECT data FROM bt_page_items('ti', 1);\n\
        SELECT length(a), char_length(a), length(a::char(10)), position('é' in a), strpos(a, '€'), ascii(a), ascii(d) FROM t;\n\
        SELECT length('é'), length(repeat('é', 3)), length('é' || 'é'), octet_length('é'), upper('é'), lower('É'), 'é'::varchar(2);\n\
        SELECT E'a\\x00b';\n\
        CREATE FUNCTION hx(text) RETURNS text LANGUAGE sql AS 'SELECT encode(convert_to($1, ''SQL_ASCII''), ''hex'')';\n\
        SELECT hx(substr('café €', 4, 2)), hx(substr('café €', 5)), hx(substring('café €' from 2 for 3)), hx(left('café', 4)), hx(right('café', 2)), hx(left('café', -1)), hx(right('café', -1));\n\
        SELECT hx(reverse('café')), hx(lpad('é', 5, 'ü')), hx(rpad('é', 5, 'ü')), hx(lpad('café', 3)), hx(overlay('café' placing 'e' from 4)), hx(overlay('café' placing 'é' from 3 for 1));\n\
        SELECT split_part('é,ü', ',', 2), hx(translate('café', 'é', 'e')), hx(translate('café', 'c', 'é')), hx(repeat('é', 2)), hx(chr(233)), hx(chr(65)), chr(255) IS NULL, ascii(chr(233));\n\
        SELECT 'é' LIKE '_', 'é' LIKE '__', 'é' LIKE '%_', 'é' ILIKE '__', 'café' LIKE 'caf__', 'é' ~ '^.$', 'é' ~ '^..$', 'é' ~ '^[é]$', 'é' ~ '^\\w+$', 'É' ~* 'é';\n\
        SELECT hx(substring('café €' from '.{2}$')), hx((regexp_match('café', 'f.'))[1]), hx(regexp_replace('café', '.', 'x')), hx(substring('café' similar 'caf#\"_#\"' escape '#'));\n\
        SELECT hx(initcap('éa bé')), hx(upper('café')), hx(lower('CAFÉ')), 'é'::char(1) = 'é'::char(2), length('é'::char(3)), octet_length('é'::char(3)), hx('é'::char(1));\n\
        SELECT hx('éé'::varchar(3)), hx('éé'::varchar(2)), hx('é'::char(1)), hx('éé'::char(3)), hx('éé'::char(2)), hx('é'::varchar(1));\n\
        CREATE TABLE v (a varchar(3), c char(3), n name);\n\
        INSERT INTO v VALUES ('éé', 'é', 'é');\n\
        INSERT INTO v VALUES ('éé€', 'é', 'é');\n\
        SELECT hx(a), hx(c), length(a), length(c), octet_length(c) FROM v;\n\
        SELECT hx(repeat('é', 40)::name), hx(repeat('é', 40)::varchar(70)), length(repeat('é', 40)::name);\n\
        SELECT format('%5s|%-5s|', 'é', 'é'), length(format('%5s', 'é')), to_char(1, 'FM\"é\"9'), length(to_char(1, 'FMé999')), hx(trim(both 'é' from 'éaé')), hx(btrim('éaé', 'é')), hx(ltrim('éa', 'é')), position('b' in 'éb'), hx(substr('é', 1, 1));\n\
        SELECT hx(substr('éa', 2)), length(substr('éa', 2)), hx(regexp_replace('éa', '^.', 'x')), regexp_split_to_array('é,ü', ','), hx(concat_ws('é', 'a', 'b')), hx(quote_literal('é'));\n\
        SET client_encoding = 'SQL_ASCII';\n\
        SELECT hx(substr('café', 4, 1)), length('é'), 'é' LIKE '_', 'é' ~ '^.$', hx(lpad('é', 3, 'x'));\n\
        SET client_encoding = 'LATIN1';\nSET client_encoding = 'UTF8';\n";
    for (name, script) in [
        ("sb_l1", include_str!("sql/single_byte_enc.sql")),
        ("sb_w1252", include_str!("sql/single_byte_enc.sql")),
        ("sb_ascii", ascii),
    ] {
        let script = difftest::split::split(script);
        let (mut a, mut b) = (session(&stock, name), session(&ours, name));
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, name, &opts, &mut out).unwrap();
        assert_eq!(sum.differ, 0, "{name}:\n{}", String::from_utf8_lossy(&out));
        assert!(sum.statements > 8, "{name}: {sum:?}");
    }
    // text search character classes by ctype in a UTF8 database (p_iswhat)
    let create = difftest::split::split(
        "CREATE DATABASE sb_cutf8 TEMPLATE template0 ENCODING 'UTF8' LOCALE_PROVIDER builtin LOCALE 'C.UTF-8';\n",
    );
    let (mut a, mut b) = (session(&stock, "postgres"), session(&ours, "postgres"));
    let mut out = Vec::new();
    let sum = difftest::compare(&mut a, &mut b, &create, "create", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    let ts = difftest::split::split(
        "SELECT to_tsvector('simple', 'éa 1٣ ñandú 語'), to_tsvector('simple', 'é');\n\
         SELECT * FROM ts_parse('default', 'café éa naïve 語 a1é');\n",
    );
    {
        let name = "sb_cutf8";
        let (mut a, mut b) = (session(&stock, name), session(&ours, name));
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &ts, name, &opts, &mut out).unwrap();
        assert_eq!(sum.differ, 0, "{name}:\n{}", String::from_utf8_lossy(&out));
    }
    // raw messages for UTF8 and LATIN1 clients (SQL_ASCII: UTF8 bytes only,
    // without functions of characters)
    let runs = dbs[..2]
        .iter()
        .flat_map(|d| [(d.0, "UTF8"), (d.0, "LATIN1")])
        .chain([("sb_ascii", "UTF8")]);
    for (db, client) in runs {
        let chars = db != "sb_ascii";
        let e = |s: &str| types::mb::from_utf8(client, s.as_bytes()).unwrap();
        let run = |srv: &Server| {
            let mut st = UnixStream::connect(srv.socket()).unwrap();
            st.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
            let mut r = BufReader::new(st.try_clone().unwrap());
            Startup::Message {
                version: wire::PROTOCOL_3_0,
                params: vec![
                    (b"user".to_vec(), b"postgres".to_vec()),
                    (b"database".to_vec(), db.as_bytes().to_vec()),
                    (b"client_encoding".to_vec(), client.as_bytes().to_vec()),
                ],
            }
            .write(&mut st)
            .unwrap();
            let mut out = Vec::new();
            loop {
                let m = wire::read_backend(&mut r).unwrap();
                match m {
                    B::ReadyForQuery(_) => break,
                    B::ErrorResponse(_) => return vec![comparable(m)],
                    B::ParameterStatus { ref name, .. } if name.ends_with(b"_encoding") => {
                        out.push(m)
                    }
                    _ => {}
                }
            }
            let mut q = |sql: Vec<u8>, copy_in: &[u8]| {
                F::Query(sql).write(&mut st).unwrap();
                loop {
                    let m = wire::read_backend(&mut r).unwrap();
                    if matches!(m, B::CopyInResponse(_)) {
                        F::CopyData(copy_in.to_vec()).write(&mut st).unwrap();
                        F::CopyDone.write(&mut st).unwrap();
                    }
                    let done = matches!(m, B::ReadyForQuery(_));
                    out.push(comparable(m));
                    if done {
                        break;
                    }
                }
            };
            q(e("SELECT 'café ü' AS \"çol\", octet_length('café')"), b"");
            if chars {
                q(
                    e("SELECT length('café'), ascii('é'), chr(233), 'é' LIKE '_'"),
                    b"",
                );
            }
            q(b"SELECT U&'\\00E9\\00FC', U&'\\20AC'".to_vec(), b"");
            q("SELECT 'Ā'".as_bytes().to_vec(), b"");
            q(
                e("CREATE TEMP TABLE w (a text); INSERT INTO w VALUES ('déjà')"),
                b"",
            );
            q(b"COPY w FROM STDIN".to_vec(), &e("ñu\n"));
            q(b"COPY w FROM STDIN".to_vec(), "ā\n".as_bytes());
            q(b"COPY w TO STDOUT".to_vec(), b"");
            q(
                e("SELECT a, octet_length(a) FROM w WHERE a <> 'ü' ORDER BY a"),
                b"",
            );
            q(e("DO $$ BEGIN RAISE NOTICE 'é %', 'ü'; END $$"), b"");
            q(e("SELECT 'é'::int"), b"");
            q(b"SET client_encoding = 'WIN1252'".to_vec(), b"");
            q(b"SET client_encoding = 'UTF8'".to_vec(), b"");
            if chars {
                q(b"SELECT chr(233), 'x' || chr(252)".to_vec(), b"");
            }
            out
        };
        let (a, b) = (run(&stock), run(&ours));
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert_eq!(x, y, "{db} {client}: message {i}");
        }
        assert_eq!(a.len(), b.len(), "{db} {client}: message count");
    }
}

/// P1-346c: EUC_JP database, UTF8, SJIS and EUC_JP clients
/// (`sql/multibyte_enc.sql` through difftest, then raw messages).
#[test]
fn multibyte_server_encoding() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let opts = difftest::Options::default();
    let session = |s: &Server, db: &str| {
        let mut c = config(s);
        c.dbname = db.into();
        difftest::Session::connect(c).unwrap()
    };
    let mut out = Vec::new();
    let (mut a, mut b) = (session(&stock, "postgres"), session(&ours, "postgres"));
    let create = difftest::split::split(
        "CREATE DATABASE mb_eucjp TEMPLATE template0 ENCODING 'EUC_JP' LC_COLLATE 'C' LC_CTYPE 'C';",
    );
    let sum = difftest::compare(&mut a, &mut b, &create, "create", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    let script = difftest::split::split(include_str!("sql/multibyte_enc.sql"));
    let (mut a, mut b) = (session(&stock, "mb_eucjp"), session(&ours, "mb_eucjp"));
    let mut out = Vec::new();
    let sum = difftest::compare(&mut a, &mut b, &script, "mb", &opts, &mut out).unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements > 40, "{sum:?}");
    for client in ["UTF8", "SJIS", "EUC_JP"] {
        let e = |s: &str| {
            types::mb::from_utf8(client, s.as_bytes()).unwrap_or_else(|_| s.as_bytes().to_vec())
        };
        let run = |srv: &Server| {
            let mut st = UnixStream::connect(srv.socket()).unwrap();
            st.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
            let mut r = BufReader::new(st.try_clone().unwrap());
            Startup::Message {
                version: wire::PROTOCOL_3_0,
                params: vec![
                    (b"user".to_vec(), b"postgres".to_vec()),
                    (b"database".to_vec(), b"mb_eucjp".to_vec()),
                    (b"client_encoding".to_vec(), client.as_bytes().to_vec()),
                ],
            }
            .write(&mut st)
            .unwrap();
            let mut out = Vec::new();
            loop {
                let m = wire::read_backend(&mut r).unwrap();
                match m {
                    B::ReadyForQuery(_) => break,
                    B::ErrorResponse(_) => return vec![comparable(m)],
                    B::ParameterStatus { ref name, .. } if name.ends_with(b"_encoding") => {
                        out.push(m)
                    }
                    _ => {}
                }
            }
            let mut q = |sql: Vec<u8>, copy_in: &[u8]| {
                F::Query(sql).write(&mut st).unwrap();
                loop {
                    let m = wire::read_backend(&mut r).unwrap();
                    if matches!(m, B::CopyInResponse(_)) {
                        F::CopyData(copy_in.to_vec()).write(&mut st).unwrap();
                        F::CopyDone.write(&mut st).unwrap();
                    }
                    let done = matches!(m, B::ReadyForQuery(_));
                    out.push(comparable(m));
                    if done {
                        break;
                    }
                }
            };
            q(
                e("SELECT 'あ漢ｱ' AS \"列\", octet_length('あ漢ｱ'), length('あ漢ｱ')"),
                b"",
            );
            q(
                e("SELECT ascii('あ'), chr(42146), 'ｱ' LIKE '_', 'あ' = 'あ'"),
                b"",
            );
            q(b"SELECT U&'\\3042', U&'\\20AC'".to_vec(), b"");
            q(
                e("SELECT '\u{ff5e}', '\u{ff3c}', '\u{2225}', '\u{a5}', '\u{203e}', '\u{2015}'"),
                b"",
            );
            q("SELECT '€'".as_bytes().to_vec(), b"");
            q(e("SELECT '€'"), b"");
            q(e("SELECT 'a\u{ff5e}b'::bytea"), b"");
            q(
                e("CREATE TEMP TABLE w (a text); INSERT INTO w VALUES ('かな')"),
                b"",
            );
            q(b"COPY w FROM STDIN".to_vec(), &e("漢字\n"));
            q(b"COPY w FROM STDIN".to_vec(), "€\n".as_bytes());
            q(b"COPY w FROM STDIN".to_vec(), b"\x82\n");
            q(b"COPY w TO STDOUT".to_vec(), b"");
            q(
                e("SELECT a, octet_length(a) FROM w WHERE a <> 'あ' ORDER BY a"),
                b"",
            );
            q(e("DO $$ BEGIN RAISE NOTICE 'あ %', '漢'; END $$"), b"");
            q(e("SELECT '①\u{7e8a}\u{2252}', 'あ'::int"), b"");
            q(b"SELECT 'x\xfa\x5cy\xed\x40'".to_vec(), b"");
            q(b"SET client_encoding = 'EUC_KR'".to_vec(), b"");
            q(b"SET client_encoding = 'UTF8'".to_vec(), b"");
            q(b"SELECT chr(42146), 'x' || chr(36529)".to_vec(), b"");
            out
        };
        let (a, b) = (run(&stock), run(&ours));
        for (i, (x, y)) in a.iter().zip(&b).enumerate() {
            assert_eq!(x, y, "{client}: message {i}");
        }
        assert_eq!(a.len(), b.len(), "{client}: message count");
    }
}

/// P1-215: `sql/regex_locale.sql` (regex character classes and case-insensitive
/// matching per builtin-provider collation): identical to stock.
#[test]
fn regex_locale() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "regex_locale.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "regex_locale.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("posix"), "stock:\n{a}");
    assert!(a == b, "regex_locale.sql: {}", first_diff(&a, &b));
}

/// P1-12: `lc_messages` translates errors with upstream's `.po` files and
/// `client_lc_messages` (ferrogres-only) overrides it for the client. Stock is
/// built without NLS, so it stays English with the same SETs; the default
/// (English) output, with the extra message-ID field, is identical to stock.
#[test]
fn lc_messages_translation() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let plain = [
        "-c",
        "select 1/0",
        "-c",
        "select * from nosuchtable",
        "-c",
        "do $$ begin raise notice 'n %', 1; end $$",
    ];
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&plain));
        let b = s.spawn(|| ours.psql(&plain));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("division by zero"), "stock:\n{a}");
    assert!(a == b, "default messages: {}", first_diff(&a, &b));

    let a = stock.psql(&["-f", "lc_messages.sql"]);
    assert!(!a.contains("FEHLER"), "stock has no NLS:\n{a}");
    let b = ours.psql(&["-f", "lc_messages.sql"]);
    let lines: Vec<&str> = b
        .lines()
        .filter(|l| ["ERROR", "FEHLER", "ERREUR"].iter().any(|w| l.contains(w)))
        .collect();
    assert_eq!(
        lines,
        [
            "psql:lc_messages.sql:1: ERROR:  division by zero",
            "psql:lc_messages.sql:3: FEHLER:  Division durch Null",
            "psql:lc_messages.sql:4: FEHLER:  ungültige Eingabesyntax für Typ integer: »x«",
            "psql:lc_messages.sql:5: FEHLER:  Relation »nosuchtable« existiert nicht",
            "psql:lc_messages.sql:7: ERREUR:  division par zéro",
            "psql:lc_messages.sql:9: FEHLER:  Division durch Null",
            "psql:lc_messages.sql:11: ERROR:  division by zero",
        ],
        "{b}"
    );
}

/// P1-218: `sql/collate_conflict.sql` (implicit collation conflicts, ILIKE per
/// collation): identical to stock.
#[test]
fn collate_conflict() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "collate_conflict.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "collate_conflict.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("implicit collations"), "stock:\n{a}");
    assert!(a == b, "collate_conflict.sql: {}", first_diff(&a, &b));
}

/// P1-244: `sql/icu_root_order.sql` (ICU root collation order over thousands
/// of varied strings: sorts, comparisons, min/max, DISTINCT/GROUP BY, btree
/// index; collation versions): identical to stock.
#[test]
fn icu_root_order() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "icu_root_order.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "icu_root_order.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("153.144.49"), "stock:\n{a}");
    assert!(a == b, "icu_root_order.sql: {}", first_diff(&a, &b));
}

/// P1-245: `sql/icu_tailoring.sql` (CLDR locale tailorings, -u- keywords,
/// rules, nondeterministic equality/grouping/LIKE/substring searches, ICU
/// case mapping, errors): identical to stock.
#[test]
fn icu_tailoring() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "icu_tailoring.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "icu_tailoring.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("STRASSE"), "stock:\n{a}");
    assert!(a == b, "icu_tailoring.sql: {}", first_diff(&a, &b));
}

/// P1-249: `sql/icu_planner.sql` (semijoin unique-ification, HAVING to
/// WHERE, qual pushdown, merge join sorts and class-made clauses under the
/// operators' collations): identical to stock.
#[test]
fn icu_planner() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "icu_planner.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "icu_planner.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("Merge Join"), "stock:\n{a}");
    assert!(a == b, "icu_planner.sql: {}", first_diff(&a, &b));
}

/// P1-250: `sql/icu_arrayhash.sql` (hash_array / hash_array_extended and
/// hash-partition routing of text arrays under nondeterministic ICU
/// collations): identical to stock.
#[test]
fn icu_arrayhash() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "icu_arrayhash.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "icu_arrayhash.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("test23a_"), "stock:\n{a}");
    assert!(a == b, "icu_arrayhash.sql: {}", first_diff(&a, &b));
}

/// P1-96: `sql/merge.sql` (upstream merge.sql without what needs features
/// outside MERGE, plus EXPLAIN ANALYZE counters, PREPARE, partitions)
/// through psql on fresh stock and ferrogres folders: identical output.
#[test]
fn merge() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "merge.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "merge.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("MERGE command cannot affect row a second time")
            && a.contains("Tuples: inserted="),
        "stock:\n{a}"
    );
    assert!(a == b, "merge.sql: {}", first_diff(&a, &b));
}

/// `sql/sqljson.sql` (P1-54 slice 2: SQL/JSON constructors, IS JSON, JSON(),
/// JSON_SCALAR(), JSON_SERIALIZE(), and the query functions) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn sqljson() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/sqljson.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "sqljson.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/sqljson_queryfuncs.sql` (P1-54 slice 2: JSON_EXISTS/JSON_QUERY/JSON_VALUE) through
/// `difftest`, simple and extended protocol: zero differences.
#[test]
fn sqljson_queryfuncs() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/sqljson_queryfuncs.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "sqljson_queryfuncs.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/sqljson_jsontable.sql` (P1-54: JSON_TABLE) through `difftest`, simple and
/// extended protocol: zero differences.
#[test]
fn sqljson_jsontable() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/sqljson_jsontable.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "sqljson_jsontable.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-196: `sql/physical_tlist.sql` (EXPLAIN VERBOSE of scans returning
/// all their columns where stock uses a physical tlist, and where not).
#[test]
fn physical_tlist() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/physical_tlist.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "physical_tlist.sql",
        &opts,
        &mut out,
    )
    .unwrap();
    assert!(sum.statements > 15, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// P1-97: EXPLAIN's result description (text/json/xml) in both protocols,
/// window-key deparse and `FROM (VALUES ...)` as a Values Scan.
#[test]
fn explainfix() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/explainfix.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "explainfix.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 10, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P2-7: `sql/subxact.sql` (savepoints of upstream transactions.sql,
/// exception blocks of plpgsql_trap.sql and plpgsql.sql) through psql on
/// fresh stock and ferrogres folders: identical output.
#[test]
fn subxact() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "subxact.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "subxact.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    if let Ok(d) = std::env::var("FERRO_DUMP_DIR") {
        let _ = std::fs::write(format!("{d}/subxact.stock"), &a);
        let _ = std::fs::write(format!("{d}/subxact.ours"), &b);
    }
    assert!(
        a.contains("caught foreign_key_violation") && a.contains("savepoint \"a\" does not exist"),
        "stock:\n{a}"
    );
    assert!(a == b, "subxact.sql: {}", first_diff(&a, &b));
}

/// P1-207: `sql/temp_oncommit.sql` (ON COMMIT DELETE ROWS / DROP on
/// partitioned and inherited temp tables through commit, rollback and
/// savepoints; the ON COMMIT foreign key check; pg_temp skipped by
/// function-style calls; PREPARE after temp objects) through psql on fresh
/// stock and ferrogres folders: identical output.
#[test]
fn temp_oncommit() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "temp_oncommit.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "temp_oncommit.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    if let Ok(d) = std::env::var("FERRO_DUMP_DIR") {
        let _ = std::fs::write(format!("{d}/temp_oncommit.stock"), &a);
        let _ = std::fs::write(format!("{d}/temp_oncommit.ours"), &b);
    }
    assert!(
        a.contains("unsupported ON COMMIT and foreign key combination")
            && a.contains("cannot PREPARE a transaction"),
        "stock:\n{a}"
    );
    assert!(a == b, "temp_oncommit.sql: {}", first_diff(&a, &b));
}

/// P2-16: `sql/local_buffers.sql` (temp tables bigger than a small
/// temp_buffers: eviction, cursors holding pins across fetches, "no empty
/// local buffer available" in a transaction, a savepoint and an exception
/// block, rolled-back DROP/TRUNCATE keeping dirty pages, temp_buffers
/// frozen after first use) through psql on fresh stock and ferrogres
/// folders: identical output.
#[test]
fn local_buffers() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "local_buffers.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "local_buffers.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    if let Ok(d) = std::env::var("FERRO_DUMP_DIR") {
        let _ = std::fs::write(format!("{d}/local_buffers.stock"), &a);
        let _ = std::fs::write(format!("{d}/local_buffers.ours"), &b);
    }
    assert!(
        a.matches("no empty local buffer available").count() == 3
            && a.contains("cannot be changed after any temporary tables"),
        "stock:\n{a}"
    );
    assert!(a == b, "local_buffers.sql: {}", first_diff(&a, &b));
}

/// P2-7: after a mix of RELEASE and ROLLBACK TO (and exception blocks) in
/// ferrogres and a clean shutdown, stock opens the folder, reads our
/// `pg_xact` and sees exactly the rows that stand.
#[test]
fn stock_reads_subxacts() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    let out = ours.psql(&[
        "-c",
        "create table t (a int)",
        "-c",
        "begin; insert into t values (1); savepoint a; insert into t values (2); release a; \
         savepoint b; insert into t values (3); savepoint c; insert into t values (4); release c; \
         rollback to b; insert into t values (5); savepoint d; delete from t where a = 1; \
         rollback to d; update t set a = 6 where a = 5; commit",
        "-c",
        "begin; insert into t values (7); savepoint a; insert into t values (8); rollback",
        "-c",
        "do $$ begin for i in 10..109 loop begin insert into t values (i); \
         if i % 2 = 1 then perform 1/0; end if; exception when others then null; end; end loop; end $$",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    stock_on_our_folder(&bin, &mut ours);
    let out = ours.psql(&[
        "-At",
        "-c",
        "select string_agg(a::text, ',' order by a) from t",
    ]);
    let evens: Vec<String> = (10..110).step_by(2).map(|i| i.to_string()).collect();
    assert_eq!(out, format!("1,2,6,{}\n", evens.join(",")));
}

/// P1-49: presorted input for ordered/DISTINCT aggregates
/// (`adjust_group_pathkeys_for_groupagg`), sort tie order of uuid/macaddr/inet.
#[test]
fn presortagg() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/presortagg.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "presortagg.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 10, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-88: `sql/portals.sql` (DECLARE/FETCH/MOVE/CLOSE in every direction,
/// SCROLL rules, WITH HOLD, pg_cursors, BINARY, cursors and
/// (sub)transaction aborts) through psql on fresh stock and ferrogres
/// folders: identical output.
#[test]
fn portals() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "portals.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "portals.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(
        a.contains("cursor can only scan forward") && a.contains("portal \"ctt\" cannot be run"),
        "stock:\n{a}"
    );
    assert!(a == b, "portals.sql: {}", first_diff(&a, &b));
}

fn parse_bind(sql: &str) -> Vec<F> {
    vec![
        F::Parse {
            name: vec![],
            query: sql.into(),
            param_types: vec![],
        },
        F::Bind {
            portal: b"p".to_vec(),
            statement: vec![],
            param_formats: vec![],
            params: vec![],
            result_formats: vec![],
        },
    ]
}

fn execute(max_rows: i32) -> F {
    F::Execute {
        portal: b"p".to_vec(),
        max_rows,
    }
}

/// P1-88: Execute with a row limit resumes the portal's executor
/// (PortalSuspended, then the next rows): messages like stock's.
#[test]
fn limited_execute() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let run = |srv: &Server| {
        let (mut s, mut r) = srv.connect();
        until_ready(&mut r);
        let mut msgs = parse_bind("SELECT i, 'x' || i FROM generate_series(1, 5) i");
        msgs.extend([execute(2), execute(2), execute(1), execute(1), execute(0)]);
        msgs.push(F::Sync);
        // the portal is gone with the transaction
        msgs.push(execute(1));
        msgs.push(F::Sync);
        msgs.extend(parse_bind("SELECT i FROM generate_series(1, 3) i"));
        msgs.extend([execute(2), execute(0), F::Sync]);
        // FETCH through the extended protocol: Describe gives the
        // cursor's columns.
        msgs.push(F::Query(
            "BEGIN; DECLARE c CURSOR FOR SELECT i, i * 2 AS d FROM generate_series(1, 4) i".into(),
        ));
        msgs.extend(parse_bind("FETCH 3 FROM c"));
        msgs.insert(msgs.len() - 1, F::Describe(wire::Target::Statement, vec![]));
        msgs.extend([execute(0), execute(0), F::Sync]);
        msgs.extend(parse_bind("MOVE 1 IN c"));
        msgs.insert(msgs.len() - 1, F::Describe(wire::Target::Statement, vec![]));
        msgs.extend([execute(0), F::Sync, F::Query("COMMIT".into())]);
        for m in msgs {
            m.write(&mut s).unwrap();
        }
        let mut out = until_ready(&mut r);
        for _ in 0..6 {
            out.extend(until_ready(&mut r));
        }
        out.into_iter().map(comparable).collect::<Vec<_>>()
    };
    let a = run(&stock);
    assert!(a.contains(&B::PortalSuspended), "{a:?}");
    assert_eq!(a, run(&ours));
}

/// P1-19: binary-format Bind parameters (int2/4/8, float8, numeric, text,
/// bytea, bool, date, timestamptz, uuid, int4[], a domain, NULL, mixed text
/// and binary formats) and the error cases: messages like stock's.
#[test]
fn bind_binary_params() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let run = |srv: &Server| {
        let (mut s, mut r) = srv.connect();
        until_ready(&mut r);
        F::Query("CREATE DOMAIN posint AS int4 CHECK (VALUE > 0)".into())
            .write(&mut s)
            .unwrap();
        until_ready(&mut r);
        let arr: Vec<u8> = [1i32, 0, 23, 3, 1]
            .iter()
            .flat_map(|v| v.to_be_bytes())
            .chain(
                [4i32, 10, 4, 20, -1, 4, 30]
                    .iter()
                    .flat_map(|v| v.to_be_bytes()),
            )
            .collect();
        // (parameter types, formats, values)
        type Case<'a> = (&'a [u32], Vec<i16>, Vec<Option<Vec<u8>>>);
        let v = |b: &[u8]| Some(b.to_vec());
        let cases: Vec<Case> = vec![
            (&[21], vec![1], vec![v(&(-7i16).to_be_bytes())]),
            (&[23], vec![1], vec![v(&123456i32.to_be_bytes())]),
            (&[20], vec![1], vec![v(&(-(1i64 << 40)).to_be_bytes())]),
            (&[701], vec![1], vec![v(&1.5f64.to_be_bytes())]),
            (
                &[1700],
                vec![1],
                vec![v(&[0, 2, 0, 0, 0, 0, 0, 2, 0, 123, 0x11, 0x94])],
            ),
            (&[25], vec![1], vec![v("héllo".as_bytes())]),
            (&[17], vec![1], vec![v(&[0, 1, 0xff, 0x5c])]),
            (&[16], vec![1], vec![v(&[1])]),
            (&[1082], vec![1], vec![v(&366i32.to_be_bytes())]),
            (&[1184], vec![1], vec![v(&86400000000i64.to_be_bytes())]),
            (&[2950], vec![1], vec![v(&(0..16).collect::<Vec<u8>>())]),
            (&[1007], vec![1], vec![v(&arr)]),
            (&[0], vec![1], vec![v(b"text")]),
            // domains: recv of the base type, then the constraint
            (&[0], vec![1], vec![v(&5i32.to_be_bytes())]),
            (&[0], vec![1], vec![v(&(-5i32).to_be_bytes())]),
            (&[23], vec![1], vec![None]),
            (
                &[23, 25, 701],
                vec![1, 0, 1],
                vec![v(&5i32.to_be_bytes()), v(b"txt"), v(&2.5f64.to_be_bytes())],
            ),
            (&[23, 25, 23], vec![0, 1], vec![v(b"1"), v(b"a"), v(b"2")]),
            (&[23, 25, 23], vec![1, 0], vec![None, None, None]),
            (&[23, 25], vec![1], vec![v(&1i32.to_be_bytes()), v(b"x")]),
            (&[23], vec![2], vec![v(b"1")]),
            // bad lengths and contents
            (&[23], vec![1], vec![v(&[0, 0, 1])]),
            (&[23], vec![1], vec![v(&[0, 0, 0, 0, 1])]),
            (&[16], vec![1], vec![v(&[1, 1])]),
            (&[1007], vec![1], vec![v(&[0, 0])]),
            (&[2950], vec![1], vec![v(&[1, 2, 3])]),
            (&[25], vec![1], vec![v(&[0xff, 0xfe])]),
            (&[23, 23], vec![0, 1], vec![v(b"1"), v(&[1])]),
        ];
        let mut out = Vec::new();
        for (types, fmts, vals) in cases {
            let n = vals.len().max(types.len());
            let dom = vals.len() == 1
                && types == [0]
                && fmts == [1]
                && vals[0].as_ref().is_some_and(|b| b.len() == 4);
            let q = (1..=n)
                .map(|i| format!("${i}{}", if dom { "::posint" } else { "" }))
                .collect::<Vec<_>>()
                .join(", ");
            let msgs = [
                F::Parse {
                    name: vec![],
                    query: format!("SELECT {q}").into_bytes(),
                    param_types: types.to_vec(),
                },
                F::Bind {
                    portal: vec![],
                    statement: vec![],
                    param_formats: fmts,
                    params: vals,
                    result_formats: vec![],
                },
                F::Execute {
                    portal: vec![],
                    max_rows: 0,
                },
                F::Sync,
            ];
            for m in msgs {
                m.write(&mut s).unwrap();
            }
            out.extend(until_ready(&mut r).into_iter().map(comparable));
        }
        out
    };
    let a = run(&stock);
    assert!(
        a.iter().filter(|m| matches!(m, B::DataRow(_))).count() > 12,
        "{a:?}"
    );
    assert_eq!(a, run(&ours));
}

/// P1-390: range and multirange types through binary results, binary Bind
/// parameters and COPY (FORMAT binary) out and in: bytes like stock's.
#[test]
fn binary_copy_range_multirange() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    // (expression, its type)
    const VALS: &[(&str, &str)] = &[
        ("int4range(1, 10)", "int4range"),
        ("'empty'::int4range", "int4range"),
        ("int4range(NULL, 5)", "int4range"),
        ("int4range(5, NULL, '(]')", "int4range"),
        ("int8range(-(2^40)::int8, 7, '[]')", "int8range"),
        ("numrange(1.5, 2.25, '(]')", "numrange"),
        ("numrange(NULL, NULL)", "numrange"),
        ("tsrange('2001-02-03 04:05:06', 'infinity')", "tsrange"),
        (
            "tstzrange('2001-02-03 04:05:06+00', '2002-01-01 00:00:00+00', '()')",
            "tstzrange",
        ),
        ("daterange('2001-02-03', '2001-03-04')", "daterange"),
        (
            "int4multirange(int4range(1, 3), int4range(5, 9))",
            "int4multirange",
        ),
        ("'{}'::int4multirange", "int4multirange"),
        (
            "nummultirange(numrange(1, 2), numrange(4, NULL))",
            "nummultirange",
        ),
        (
            "tsmultirange(tsrange('2001-01-01', '2001-02-01'))",
            "tsmultirange",
        ),
        ("tstzmultirange()", "tstzmultirange"),
        (
            "datemultirange(daterange('2001-01-01', '2001-02-01'), daterange('2002-01-01', NULL))",
            "datemultirange",
        ),
        ("int8multirange(int8range(NULL, 3))", "int8multirange"),
        (
            "ARRAY[int4range(1, 2), 'empty', int4range(NULL, 9)]",
            "int4range[]",
        ),
        ("'1 2'::int2vector", "int2vector"),
        ("'ok'::mood", "mood"),
        ("ARRAY['ok', 'sad']::mood[]", "mood[]"),
        ("textr('a', 'zz', '[)')", "textr"),
        ("textr(NULL, 'b')", "textr"),
        ("textmr(textr('a', 'c'), textr('x', NULL))", "textmr"),
    ];
    let run = |srv: &Server| {
        let (mut s, mut r) = srv.connect();
        until_ready(&mut r);
        let mut out = Vec::new();
        F::Query(
            "CREATE TYPE mood AS ENUM ('sad', 'ok'); CREATE TYPE cmp AS (a int, b text); \
             CREATE TYPE textr AS RANGE (subtype = text, collation = \"C\", multirange_type_name = textmr); \
             CREATE TABLE rt (a int4range, b int8range, c numrange, d tsrange, e tstzrange, \
                f daterange, m int4multirange, n datemultirange, t textr, u textmr); \
             CREATE TABLE rt2 (LIKE rt); \
             INSERT INTO rt VALUES (int4range(1,10), int8range(NULL,5), 'empty', \
                tsrange('2001-01-01', NULL), \
                tstzrange('2001-01-01 00:00+00', '2001-02-01 00:00+00', '[]'), \
                daterange('2001-01-01', '2001-02-01', '(]'), \
                int4multirange(int4range(1,3), int4range(5,9)), datemultirange(), \
                textr('a','c'), textmr(textr('a','c'), textr('x',NULL))), \
                (NULL, NULL, numrange(NULL, 1.5), NULL, NULL, NULL, '{}', NULL, NULL, NULL)"
                .into(),
        )
        .write(&mut s)
        .unwrap();
        out.extend(until_ready(&mut r));
        let extended = |s: &mut UnixStream,
                        sql: &str,
                        pf: Vec<i16>,
                        params: Vec<Option<Vec<u8>>>,
                        rf: Vec<i16>| {
            for m in [
                F::Parse {
                    name: vec![],
                    query: sql.as_bytes().to_vec(),
                    param_types: vec![],
                },
                F::Bind {
                    portal: vec![],
                    statement: vec![],
                    param_formats: pf,
                    params,
                    result_formats: rf,
                },
                F::Execute {
                    portal: vec![],
                    max_rows: 0,
                },
                F::Sync,
            ] {
                m.write(s).unwrap();
            }
        };
        // binary results, then each value fed back as a binary parameter
        for (v, ty) in VALS {
            extended(&mut s, &format!("SELECT {v}"), vec![], vec![], vec![1]);
            let m = until_ready(&mut r);
            let bytes = m.iter().find_map(|m| match m {
                B::DataRow(c) => c[0].clone(),
                _ => None,
            });
            out.extend(m.into_iter().map(comparable));
            let bytes = bytes.unwrap_or_else(|| panic!("no binary value for {v}: {out:?}"));
            for rf in [0, 1] {
                let q = format!("SELECT $1::{ty}");
                extended(&mut s, &q, vec![1], vec![Some(bytes.clone())], vec![rf]);
                out.extend(until_ready(&mut r).into_iter().map(comparable));
            }
        }
        // *send called by name
        F::Query(
            "SELECT range_send(int4range(1, 5)), range_send('empty'::tsrange), \
                multirange_send('{[1,2),[5,7)}'::int4multirange), range_send(textr('a', 'b'))"
                .into(),
        )
        .write(&mut s)
        .unwrap();
        out.extend(until_ready(&mut r).into_iter().map(comparable));
        // composites send (no recv here)
        extended(
            &mut s,
            "SELECT ROW(1, 'x')::cmp, ARRAY[ROW(2, NULL)::cmp]",
            vec![],
            vec![],
            vec![1],
        );
        out.extend(until_ready(&mut r).into_iter().map(comparable));
        // a malformed value
        extended(
            &mut s,
            "SELECT $1::int4range",
            vec![1],
            vec![Some(vec![0, 1, 2])],
            vec![0],
        );
        out.extend(until_ready(&mut r).into_iter().map(comparable));
        extended(
            &mut s,
            "SELECT * FROM rt ORDER BY a NULLS LAST",
            vec![],
            vec![],
            vec![1],
        );
        out.extend(until_ready(&mut r).into_iter().map(comparable));
        // COPY binary out, in again, and compare the tables as text
        F::Query("COPY rt TO STDOUT (FORMAT binary)".into())
            .write(&mut s)
            .unwrap();
        let m = until_ready(&mut r);
        let data: Vec<u8> = m
            .iter()
            .filter_map(|m| match m {
                B::CopyData(d) => Some(d.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        out.extend(m.into_iter().map(comparable));
        F::Query("COPY rt2 FROM STDIN (FORMAT binary)".into())
            .write(&mut s)
            .unwrap();
        F::CopyData(data).write(&mut s).unwrap();
        F::CopyDone.write(&mut s).unwrap();
        out.extend(until_ready(&mut r).into_iter().map(comparable));
        F::Query("SELECT * FROM rt2 ORDER BY a NULLS LAST".into())
            .write(&mut s)
            .unwrap();
        out.extend(until_ready(&mut r).into_iter().map(comparable));
        out
    };
    let a = run(&stock);
    let dbg = format!("{a:?}");
    // only the malformed parameter fails
    assert_eq!(dbg.matches("ErrorResponse").count(), 1, "{dbg}");
    assert_eq!(a, run(&ours));
}

/// P1-98: protocol portals and SQL cursors share one name space (Bind and
/// DECLARE collide, CLOSE ALL and CLOSE name reach protocol portals), and
/// binary results of reg* types are sent through the extended protocol,
/// limited Executes and BINARY cursors: messages like stock's.
#[test]
fn portal_names() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let bind = |sql: &str, portal: &str, formats: Vec<i16>| {
        [
            F::Parse {
                name: vec![],
                query: sql.into(),
                param_types: vec![],
            },
            F::Bind {
                portal: portal.as_bytes().to_vec(),
                statement: vec![],
                param_formats: vec![],
                params: vec![],
                result_formats: formats,
            },
        ]
    };
    let ex = |portal: &str, n| F::Execute {
        portal: portal.as_bytes().to_vec(),
        max_rows: n,
    };
    let q = |s: &str| F::Query(s.into());
    let run = |srv: &Server| {
        let (mut s, mut r) = srv.connect();
        until_ready(&mut r);
        let mut msgs = vec![q("BEGIN; DECLARE c CURSOR FOR SELECT 1; SAVEPOINT s")];
        msgs.extend(bind("SELECT 2", "c", vec![]));
        msgs.push(F::Sync);
        msgs.push(q("ROLLBACK TO s"));
        msgs.extend(bind("SELECT 3", "p", vec![]));
        msgs.push(F::Sync);
        msgs.push(q("SAVEPOINT s2; DECLARE p CURSOR FOR SELECT 4"));
        msgs.push(q("ROLLBACK TO s2"));
        msgs.push(q("CLOSE ALL"));
        msgs.extend([ex("p", 0), F::Sync]);
        msgs.push(q("ROLLBACK TO s2"));
        msgs.push(q("COMMIT"));
        // CLOSE of a protocol portal by name
        msgs.push(q("BEGIN"));
        msgs.extend(bind("SELECT 5", "p", vec![]));
        msgs.push(F::Sync);
        msgs.push(q("CLOSE p"));
        msgs.push(q("CLOSE p"));
        msgs.push(q("ROLLBACK"));
        msgs.extend(bind(
            "SELECT 'pg_class'::regclass, 'int4'::regtype FROM generate_series(1, 3)",
            "p",
            vec![1],
        ));
        msgs.extend([ex("p", 1), ex("p", 0), F::Sync]);
        msgs.push(q(
            "BEGIN; DECLARE b BINARY CURSOR FOR SELECT 'pg_class'::regclass, 'int4'::regtype, 'pg_catalog'::regnamespace; FETCH b; COMMIT",
        ));
        for m in msgs {
            m.write(&mut s).unwrap();
        }
        let mut out = Vec::new();
        for _ in 0..17 {
            out.extend(until_ready(&mut r));
        }
        out.into_iter().map(comparable).collect::<Vec<_>>()
    };
    let a = run(&stock);
    let dbg = format!("{a:?}");
    // Bind and DECLARE collisions, Execute and CLOSE of a closed portal
    assert_eq!(dbg.matches("ErrorResponse").count(), 4, "{dbg}");
    assert_eq!(a, run(&ours));
}

/// P2-7: protocol portals and savepoints (portalmem.c AtSubAbort_Portals,
/// AtSubCleanup_Portals): one bound in a rolled-back savepoint is gone
/// (after ROLLBACK TO; until then the transaction is aborted), one in a
/// released one stays, one from outside run part-way inside keeps its
/// place, one that failed inside can't be run: messages like stock's.
#[test]
fn subxact_protocol_portals() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let bind = |sql: &str, portal: &str| {
        [
            F::Parse {
                name: vec![],
                query: sql.into(),
                param_types: vec![],
            },
            F::Bind {
                portal: portal.as_bytes().to_vec(),
                statement: vec![],
                param_formats: vec![],
                params: vec![],
                result_formats: vec![],
            },
        ]
    };
    let ex = |portal: &str, n| F::Execute {
        portal: portal.as_bytes().to_vec(),
        max_rows: n,
    };
    let q = |s: &str| F::Query(s.into());
    let run = |srv: &Server| {
        let (mut s, mut r) = srv.connect();
        until_ready(&mut r);
        let mut msgs = vec![q("BEGIN")];
        msgs.extend(bind("SELECT generate_series(1, 4)", "outer"));
        msgs.extend(bind(
            "SELECT 10 / (3 - g) FROM generate_series(1, 5) g",
            "bad",
        ));
        msgs.extend([ex("outer", 1), F::Sync, q("SAVEPOINT a")]);
        msgs.extend(bind("SELECT generate_series(1, 3)", "inner"));
        msgs.extend([ex("inner", 1), ex("outer", 1), F::Sync]);
        msgs.push(q("ROLLBACK TO a"));
        msgs.extend([ex("outer", 0), F::Sync]);
        msgs.extend([ex("inner", 0), F::Sync]);
        msgs.push(q("ROLLBACK TO a"));
        msgs.extend([ex("bad", 5), F::Sync]);
        msgs.push(q("ROLLBACK TO a"));
        msgs.extend([ex("bad", 1), F::Sync]);
        msgs.push(q("ROLLBACK TO a"));
        msgs.push(q("SAVEPOINT b"));
        msgs.extend(bind("SELECT 7", "kept"));
        msgs.extend([F::Sync, q("RELEASE b"), q("SAVEPOINT c")]);
        msgs.extend(bind("SELECT 8", "gone"));
        msgs.extend([F::Sync, q("SELECT 1 / 0")]);
        msgs.extend([ex("gone", 0), F::Sync, q("ROLLBACK TO c")]);
        msgs.extend([ex("gone", 0), F::Sync]);
        msgs.extend([ex("kept", 0), F::Sync]);
        msgs.push(q("ROLLBACK TO a"));
        msgs.push(q("RELEASE a"));
        msgs.push(q("COMMIT"));
        let n = msgs
            .iter()
            .filter(|m| matches!(m, F::Sync | F::Query(_)))
            .count();
        for m in msgs {
            m.write(&mut s).unwrap();
        }
        let mut out = Vec::new();
        for _ in 0..n {
            out.extend(until_ready(&mut r));
        }
        out.into_iter().map(comparable).collect::<Vec<_>>()
    };
    let a = run(&stock);
    let errs: Vec<_> = a.iter().filter_map(|m| field(m, b'M')).collect();
    assert!(
        errs.iter().any(|e| e == "portal \"inner\" does not exist")
            && errs.iter().any(|e| e == "portal \"bad\" cannot be run")
            && errs.iter().any(|e| e == "portal \"gone\" does not exist"),
        "{errs:?}"
    );
    let b = run(&ours);
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        assert_eq!(x, y, "message {i}");
    }
    assert_eq!(a.len(), b.len());
}

/// P1-88: a limited Execute over 1e8 rows returns its rows at once and
/// the next Executes resume where it stopped: memory stays flat (nothing
/// like the whole result is buffered).
#[test]
fn limited_execute_flat() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let srv = Server::start(&bin, false, next_tag());
    let pid = srv.child.as_ref().unwrap().id();
    let (mut s, mut r) = srv.connect();
    until_ready(&mut r);
    let start = Instant::now();
    for m in parse_bind("SELECT i FROM generate_series(1, 100000000) i") {
        m.write(&mut s).unwrap();
    }
    let mut next = 1i64;
    for _ in 0..50 {
        execute(10_000).write(&mut s).unwrap();
        F::Flush.write(&mut s).unwrap();
        loop {
            match wire::read_backend(&mut r).unwrap() {
                B::DataRow(v) => {
                    let got: i64 = String::from_utf8_lossy(v[0].as_ref().unwrap())
                        .parse()
                        .unwrap();
                    assert_eq!(got, next);
                    next += 1;
                }
                B::PortalSuspended => break,
                B::ParseComplete | B::BindComplete => {}
                m => panic!("unexpected {m:?}"),
            }
        }
    }
    assert!(
        start.elapsed() < Duration::from_secs(60),
        "{:?}",
        start.elapsed()
    );
    let o = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let rss: u64 = String::from_utf8_lossy(&o.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    assert!(rss < 400_000, "rss {rss} kB");
    F::Sync.write(&mut s).unwrap();
    until_ready(&mut r);
    F::Query("SELECT 1".into()).write(&mut s).unwrap();
    assert!(
        until_ready(&mut r)
            .iter()
            .any(|m| matches!(m, B::DataRow(_)))
    );
}

/// P1-103: `sql/generated.sql` (STORED and VIRTUAL generated columns: CREATE and
/// ALTER TABLE, INSERT/UPDATE/COPY/MERGE, inheritance and partitions, LIKE,
/// triggers, psql `\d`) through psql on fresh stock and ferrogres folders:
/// identical output.
#[test]
fn generated() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&["-a", "-f", "generated.sql"]));
        let b = s.spawn(|| ours.psql(&["-a", "-f", "generated.sql"]));
        (a.join().unwrap(), b.join().unwrap())
    });
    if let Ok(d) = std::env::var("FERRO_DUMP_DIR") {
        let _ = std::fs::write(format!("{d}/generated.stock"), &a);
        let _ = std::fs::write(format!("{d}/generated.ours"), &b);
    }
    assert!(a.contains("gtest1"), "stock:\n{a}");
    assert!(a == b, "generated.sql: {}", first_diff(&a, &b));
}

/// P1-103: `sql/generated_plain.sql` (core generated-column cases, no psql
/// commands) through `difftest`, simple and extended protocol, each on fresh
/// folders: zero differences.
#[test]
fn generated_protocols() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/generated_plain.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "generated_plain.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 35, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-105: `sql/nulled_virtual.sql` (VIRTUAL columns read from the
/// null-extended side of outer joins, incl. EXPLAIN VERBOSE; CHECK and NOT
/// NULL added through partitioned and inheritance parents checked against
/// every child's rows) through `difftest`, simple and extended protocol:
/// zero differences.
#[test]
fn nulled_virtual() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/nulled_virtual.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "nulled_virtual.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/returning.sql` (upstream's returning.sql: RETURNING, and its OLD and
/// NEW rows through plain tables, views, rules, triggers and partitions)
/// through `difftest`, simple and extended protocol: zero differences.
#[test]
fn returning() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/returning.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "returning.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// Copy marks and the columns scans return (P2-61): the old row of a view
/// with an INSTEAD OF trigger, flattened over a join, reads its tables'
/// columns (returning.sql); FOR UPDATE plan shapes of the eval-plan-qual
/// isolation specs (FROM-less subqueries pulled up, unlocked tables'
/// ctids, subquery scans returning their whole row). Zero differences.
#[test]
fn copy_mark_scan_columns() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(
        "create table foo (f1 int, f2 text, f3 int, f4 bigint);
insert into foo values (3, 'zoo2', 58, 99);
create table joinme (f2j text, other int);
insert into joinme values ('zoo2', 54321);
create view joinview as select foo.*, other from foo join joinme on (f2 = f2j);
create function joinview_upd_trig_fn() returns trigger language plpgsql as
$$ begin
  update foo set f1 = new.f1, f3 = new.f3, f4 = new.f4 * 10
    from joinme where f2 = f2j and f2 = old.f2
    returning with (new as n) new.f1, n.f4 into new.f1, new.f4;
  return new;
end $$;
create trigger joinview_upd_trig instead of update on joinview
  for each row execute function joinview_upd_trig_fn();
explain (verbose, costs off)
update joinview set f3 = f3 + 1, f4 = 7 where f3 = 58
  returning old.*, new.*, *, new.f3 - old.f3 as delta_f3;
update joinview set f3 = f3 + 1, f4 = 7 where f3 = 58
  returning old.*, new.*, *, new.f3 - old.f3 as delta_f3;
create table table_a (id integer, value text);
insert into table_a values (1, 'tableAValue');
create table jointest as select generate_series(1, 10) as id, 0 as data;
explain (verbose, costs off)
select * from (select 1 as x) ss1 join (select 7 as y) ss2 on true
  left join table_a a on a.id = x, jointest jt
  where jt.id = y for update of jt, ss1, ss2;
select * from (select 1 as x) ss1 join (select 7 as y) ss2 on true
  left join table_a a on a.id = x, jointest jt
  where jt.id = y for update of jt, ss1, ss2;
create table rj_lock (id int primary key, n int);
insert into rj_lock values (1, 0);
create table rj_data (id int, t text);
insert into rj_data values (1, 'x');
create view rj_view as select id from rj_data order by t;
explain (verbose, costs off)
select l.id, l.n from rj_lock l join rj_view v on v.id = l.id for update of l;
select l.id, l.n from rj_lock l join rj_view v on v.id = l.id for update of l;
",
    );
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let opts = difftest::Options::default();
    let sum = difftest::compare(&mut a, &mut b, &script, "copy_marks", &opts, &mut out).unwrap();
    assert!(sum.statements > 20, "{sum:?}");
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
}

/// `sql/returning_from.sql` (upstream's returning.sql, with RETURNING of
/// the FROM/USING tables' columns, rules over joins and UPDATE/DELETE
/// through an inheritance parent) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn returning_from() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/returning_from.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "returning_from.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/with_dml.sql` (upstream's with.sql from its recursive-query
/// restrictions on: INSERT/UPDATE/DELETE/MERGE in WITH, with RETURNING
/// feeding the outer query, snapshots, rules, errors) through `difftest`,
/// simple and extended protocol: zero differences.
#[test]
fn with_dml() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/with_dml.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "with_dml.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/with_lock.sql` (P1-281: a CTE with FOR UPDATE/SHARE is never
/// inlined, nor are volatile, MATERIALIZED or multiply-referenced ones; plain
/// and NOT MATERIALIZED ones are) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn with_lock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/with_lock.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "with_lock.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 10, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/for_update_nested.sql` (P1-286: FOR UPDATE/SHARE inside FROM
/// subqueries and views is checked like stock: UNION, DISTINCT, GROUP BY,
/// aggregates, window functions, SRFs; plain cases still run) through `difftest`, simple and extended
/// protocol: zero differences.
#[test]
fn for_update_nested() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/for_update_nested.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "for_update_nested.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 10, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/multiassign.sql` (P1-111: `UPDATE SET (a, b) = (SELECT ...)` / `ROW(...)`
/// in UPDATE, ON CONFLICT and MERGE with EXPLAIN and rule deparse, recursive
/// CTE SEARCH/CYCLE with errors and viewdef, system columns in RETURNING,
/// a self-referencing FK on the session's first temp table, unused subquery
/// outputs) through `difftest`, simple and extended protocol: zero
/// differences.
#[test]
fn multiassign() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/multiassign.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "multiassign.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// Runs `file` through `difftest` (simple and extended protocol, fresh
/// folders): zero differences.
fn difftest_file(file: &str, text: &str, min_statements: usize) {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let text = text.replace("@REGRESSLIB@", &regress_lib(&bin));
    let script = difftest::split::split(&text);
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, file, &opts, &mut out).unwrap();
        assert!(sum.statements > min_statements, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// Runs `file` through psql on fresh stock and ferrogres folders: identical
/// output (`needle` must appear in stock's).
fn psql_file(file: &str, needle: &str) {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let lib = format!("regresslib={}", regress_lib(&bin));
    let (stock, ours) = both(&bin);
    let args = ["-a", "-v", lib.as_str(), "-f", file];
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stock.psql(&args));
        let b = s.spawn(|| ours.psql(&args));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains(needle), "stock:\n{a}");
    if a != b {
        // keep both outputs for diffing
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../build/scratch");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(format!("{file}.stock")), &a);
        let _ = std::fs::write(dir.join(format!("{file}.ours")), &b);
    }
    assert!(a == b, "{file}: {}", first_diff(&a, &b));
}

/// `sql/panic_repros.sql` (P1-126: statements that panicked or lost a
/// Var in the executor) through `difftest`, both protocols.
#[test]
fn panic_repros() {
    difftest_file(
        "panic_repros.sql",
        include_str!("sql/panic_repros.sql"),
        150,
    );
}

/// P8-16: `sql/lib_first_use.sql`, a library (plpgsql) loads on first use
/// of its functions; placeholders convert; list-valued GUCs.
#[test]
fn lib_first_use() {
    psql_file("lib_first_use.sql", "plpgsql.extra_warnings");
}

/// `sql/small_gaps.sql` (P1-133: CONVERSION DDL, DISCARD, LOAD, LISTEN,
/// SET TRANSACTION SNAPSHOT errors, relation size functions, utility
/// statements in SQL function bodies) through `difftest`, both protocols.
#[test]
fn small_gaps() {
    difftest_file("small_gaps.sql", include_str!("sql/small_gaps.sql"), 90);
}

/// `sql/largeobjects.sql` (P1-134: lo_* functions, pg_largeobject rows,
/// GRANT / ALTER OWNER / COMMENT ON LARGE OBJECT) through `difftest`, both
/// protocols.
#[test]
fn largeobjects() {
    difftest_file(
        "largeobjects.sql",
        include_str!("sql/largeobjects.sql"),
        100,
    );
}

/// `sql/alter_database.sql` (P1-134: ALTER DATABASE options / RENAME /
/// OWNER TO, ALTER TABLESPACE) through `difftest`, both protocols.
#[test]
fn alter_database() {
    difftest_file(
        "alter_database.sql",
        include_str!("sql/alter_database.sql"),
        70,
    );
}

/// `sql/stack_depth.sql` (P1-131: deep recursion in SQL and PL/pgSQL
/// functions, triggers and nested expressions errors with
/// `check_stack_depth`'s error and the server keeps serving; composite
/// types can't contain themselves) through `difftest`, both protocols.
#[test]
fn stack_depth() {
    difftest_file("stack_depth.sql", include_str!("sql/stack_depth.sql"), 30);
}

/// `sql/publication.sql` (P1-112: upstream's publication.sql without the
/// psql commands) through `difftest`, both protocols.
#[test]
fn publication() {
    difftest_file("publication.sql", include_str!("sql/publication.sql"), 300);
}

/// `sql/publication_psql.sql` (the same with `\dRp`, `\d`, ...) through psql.
#[test]
fn publication_psql() {
    psql_file("publication_psql.sql", "List of publications");
}

/// `sql/subscription.sql` (P1-112) through `difftest`, both protocols.
#[test]
fn subscription() {
    difftest_file(
        "subscription.sql",
        include_str!("sql/subscription.sql"),
        100,
    );
}

/// `sql/subscription_psql.sql` through psql (`\dRs`).
#[test]
fn subscription_psql() {
    psql_file("subscription_psql.sql", "List of subscriptions");
}

/// `sql/pubsub_catalog.sql` (P1-112: catalog rows, dependencies, ownership,
/// replica identity checks and cascades of publications and subscriptions).
#[test]
fn pubsub_catalog() {
    difftest_file(
        "pubsub_catalog.sql",
        include_str!("sql/pubsub_catalog.sql"),
        100,
    );
}

/// `sql/pubsub_psql.sql`: `\dRp`, `\dRs` and the publication footers of `\d`.
#[test]
fn pubsub_psql() {
    psql_file("pubsub_psql.sql", "List of publications");
}

/// `sql/default_privs.sql` (P1-113: ALTER DEFAULT PRIVILEGES, defaults at CREATE
/// time, DROP OWNED, dependencies).
#[test]
fn default_privs() {
    difftest_file(
        "default_privs.sql",
        include_str!("sql/default_privs.sql"),
        90,
    );
}

/// `sql/default_privs_psql.sql`: `\ddp`.
#[test]
fn default_privs_psql() {
    psql_file("default_privs_psql.sql", "Default access privileges");
}

/// `sql/lock.sql` (P1-113: LOCK TABLE modes, permissions, views and
/// inheritance children; single-session `pg_locks`).
#[test]
fn lock() {
    difftest_file("lock.sql", include_str!("sql/lock.sql"), 100);
}

/// `sql/sublink_join.sql` (P1-67: IN / EXISTS / NOT EXISTS pulled up into
/// semi and anti joins, unique-ified inner sides).
#[test]
fn sublink_join() {
    difftest_file("sublink_join.sql", include_str!("sql/sublink_join.sql"), 50);
}

/// `sql/qfuzz_planner.sql` (P1-329: qfuzz's planner wrong results, over
/// its `qf` schema: hashed EXISTS-as-ANY, IN pullup, gating quals under
/// FULL JOIN, constant grouping-set keys).
#[test]
fn qfuzz_planner() {
    let text = "SET search_path = qf;\n".to_string()
        + &difftest::qgen::schema_sql()
        + include_str!("sql/qfuzz_planner.sql");
    difftest_file("qfuzz_planner.sql", &text, 10);
}

/// `sql/join_planning.sql` (P1-123: equivalence classes, outer joins
/// reduced to inner and anti joins, Material over uncorrelated SubPlans).
#[test]
fn join_planning() {
    difftest_file(
        "join_planning.sql",
        include_str!("sql/join_planning.sql"),
        80,
    );
}

/// `sql/cluster.sql` (P1-113: CLUSTER and REPACK of tables, partitions and
/// toast tables, indisclustered, permissions, expression indexes, errors).
#[test]
fn cluster() {
    difftest_file("cluster.sql", include_str!("sql/cluster.sql"), 150);
}

/// `sql/subscription_reindex_ts.sql` (P1-212: REINDEX (TABLESPACE) / SYSTEM /
/// DATABASE, partitioned tablespaces, ALL IN TABLESPACE, subscription stats).
#[test]
fn subscription_reindex_ts() {
    difftest_file(
        "subscription_reindex_ts.sql",
        include_str!("sql/subscription_reindex_ts.sql"),
        70,
    );
}

/// `sql/tid_reg.sql` (P1-114: tid, TID Scan and TID Range Scan, the reg*
/// types and `to_reg*`, `pg_get_function_*`), both protocols.
#[test]
fn tid_reg() {
    difftest_file("tid_reg.sql", include_str!("sql/tid_reg.sql"), 200);
}

/// `sql/tidscan_join.sql` (P1-202: parameterized TID scans inside nested
/// loops, inner and left joins, EXPLAIN with costs).
#[test]
fn tidscan_join() {
    difftest_file("tidscan_join.sql", include_str!("sql/tidscan_join.sql"), 15);
}

/// `sql/functions_psql.sql` (P1-114): `\df`, `\sf` and `pg_get_functiondef`.
#[test]
fn functions_psql() {
    psql_file("functions_psql.sql", "CREATE OR REPLACE FUNCTION");
}

/// A `pg_controldata` field of `data`.
fn controldata(bin: &Path, data: &Path, field: &str) -> String {
    let out = Command::new(bin.join("pg_controldata"))
        .arg(data)
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&out.stdout).into_owned();
    let line = out
        .lines()
        .find(|l| l.starts_with(field))
        .unwrap_or_else(|| panic!("no {field} in {out}"));
    line.rsplit(' ').next().unwrap().to_string()
}

/// `pg_waldump` of `data`'s WAL from `start`: stdout, after checking the
/// only complaint is the end of WAL (zeros after the last record).
fn waldump(bin: &Path, data: &Path, start: &str) -> String {
    let out = Command::new(bin.join("pg_waldump"))
        .arg("-p")
        .arg(data.join("pg_wal"))
        .args(["-s", start])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.lines().count() == 1 && err.contains("expected at least 24, got 0"),
        "pg_waldump: {err}"
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Stop a server cleanly (ours: SIGINT; stock: pg_ctl stop -m fast).
fn stop(bin: &Path, s: &mut Server) {
    match s.child.take() {
        Some(mut c) => {
            let st = Command::new("kill")
                .args(["-INT", &c.id().to_string()])
                .status()
                .unwrap();
            assert!(st.success());
            assert!(c.wait().unwrap().success());
        }
        None => {
            let st = Command::new(bin.join("pg_ctl"))
                .arg("-D")
                .arg(s.dir.join("data"))
                .args(["-m", "fast", "-w", "stop"])
                .output()
                .unwrap();
            assert!(st.status.success());
        }
    }
}

/// Start a stopped server again on its folder.
fn restart(bin: &Path, s: &mut Server, stock: bool) {
    restart_listening(bin, s, stock, "")
}

/// [`restart`] listening on TCP `listen` (listen_addresses; "" = Unix socket only).
fn restart_listening(bin: &Path, s: &mut Server, stock: bool, listen: &str) {
    if stock {
        let opts = format!(
            "-p {} -k {} -c listen_addresses={listen}",
            s.port,
            s.dir.display()
        );
        let st = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(s.dir.join("data"))
            .args(["-w", "-o", &opts, "-l"])
            .arg(s.dir.join("log"))
            .arg("start")
            .output()
            .unwrap();
        assert!(st.status.success());
        return;
    }
    // A killed server leaves its socket file behind.
    let _ = std::fs::remove_file(s.socket());
    s.child = Some(
        Command::new(env!("CARGO_BIN_EXE_ferrogres"))
            .arg("-D")
            .arg(s.dir.join("data"))
            .args([
                "-p",
                &s.port.to_string(),
                "-c",
                &format!("listen_addresses={listen}"),
                "-c",
                "ferrogres.allow_classical_crypto=on",
                "-k",
            ])
            .arg(&s.dir)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    // Recovery can take a while on a loaded machine.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !s.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs `sql`; its messages if the server acknowledged it (ReadyForQuery,
/// no error). A shutdown's FATAL or a lost connection is no ack; any
/// other error is a harness bug.
fn acked(c: &mut difftest::client::Client, sql: &str) -> Option<Vec<B>> {
    let o = c.run(sql, None, false, false);
    if let Some(e) = o.msgs.iter().find_map(|m| field(m, b'C')) {
        assert!(e.starts_with("57"), "{sql}: {:?}", o.msgs);
        return None;
    }
    (o.lost.is_none() && matches!(o.msgs.last(), Some(B::ReadyForQuery(_)))).then_some(o.msgs)
}

/// The first column of the first row.
fn first_value(msgs: &[B]) -> String {
    msgs.iter()
        .find_map(|m| match m {
            B::DataRow(r) => Some(
                r[0].as_deref()
                    .map_or("NULL".into(), |v| String::from_utf8_lossy(v).into_owned()),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

/// Our server on `s`'s folder, its log appended to `dir/ferro.log`.
fn spawn_ours(s: &Server) -> Child {
    spawn_ours_cmd(s).spawn().unwrap()
}

/// [`spawn_ours`]' command, not started.
fn spawn_ours_cmd(s: &Server) -> Command {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(s.dir.join("ferro.log"))
        .unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferrogres"));
    c.arg("-D")
        .arg(s.dir.join("data"))
        .args([
            "-p",
            &s.port.to_string(),
            "-c",
            "listen_addresses=",
            "-c",
            "ferrogres.allow_classical_crypto=on",
            "-k",
        ])
        .arg(&s.dir)
        .stderr(log);
    c
}

/// P2-12: every acknowledged commit survives a fast shutdown (SIGINT) or
/// a crash (SIGKILL) followed by an immediate restart on the same folder.
/// Each cycle a DDL thread (CREATE TYPE/TABLE/INDEX/FUNCTION, DML, DROP,
/// committed and rolled-back blocks, CHECKPOINT) and a writer thread (one-row
/// INSERTs) run until the server is signalled after a random delay; a
/// statement counts once its ReadyForQuery arrives without an error.
/// Restart modes rotate: SIGINT and wait for the exit; a second server
/// started on the live folder (must refuse), then SIGINT and start at once
/// (retried while the old one lives); SIGKILL; SIGINT then SIGKILL
/// mid-shutdown. After each restart, the effects of the cycle's
/// acknowledged statements are checked; every 10th cycle and the last,
/// those of all cycles so far. `DURABILITY_SEED` replays
/// a failing run's delays.
fn durability(cycles: usize) {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let cfg = config(&s);
    let mut seed = std::env::var("DURABILITY_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(std::process::id() as u64 | 1);
    let start_seed = seed;
    let mut rand = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % n
    };
    let mut c = difftest::client::Client::connect(&cfg).unwrap();
    acked(&mut c, "create table wlog (c int, i int)").unwrap();
    drop(c);
    // (check query, expected value) for every acknowledged statement.
    let mut checks: Vec<(String, String)> = Vec::new();
    for n in 0..cycles {
        let writer = {
            let cfg = cfg.clone();
            std::thread::spawn(move || {
                let Ok(mut c) = difftest::client::Client::connect(&cfg) else {
                    return 0;
                };
                let mut i = 0;
                while acked(&mut c, &format!("insert into wlog values ({n}, {i})")).is_some() {
                    i += 1;
                }
                i
            })
        };
        let ddl = {
            let cfg = cfg.clone();
            std::thread::spawn(move || {
                let steps: Vec<(String, Option<(String, String)>)> = [
                    (
                        format!("create type ty_{n} as (a int, b text)"),
                        Some((format!("select count(*) from pg_type where typname = 'ty_{n}'"), "1".into())),
                    ),
                    (
                        format!("create table tb_{n} (id int primary key, v text, t ty_{n})"),
                        Some((format!("select count(*) from pg_class where relname = 'tb_{n}'"), "1".into())),
                    ),
                    (
                        format!("insert into tb_{n} select g, 'x' || g, row(g, 'y')::ty_{n} from generate_series(1, 200) g"),
                        Some((format!("select count(*) from tb_{n} where id <= 100 and (t).b = 'y'"), "100".into())),
                    ),
                    (
                        format!("create index ix_{n} on tb_{n} (v)"),
                        Some((
                            format!("select (select count(*) from pg_class where relname = 'ix_{n}') || '/' || (select count(*) from tb_{n} where v = 'x99')"),
                            "1/1".into(),
                        )),
                    ),
                    (
                        format!("create function fn_{n}() returns int language sql as 'select {n}'"),
                        Some((format!("select fn_{n}()"), n.to_string())),
                    ),
                    (
                        format!("update tb_{n} set v = v || 'u' where id <= 50"),
                        Some((format!("select count(*) from tb_{n} where v like '%u'"), "50".into())),
                    ),
                    (
                        format!("delete from tb_{n} where id > 150"),
                        Some((format!("select count(*) from tb_{n} where id between 151 and 200"), "0".into())),
                    ),
                    // Crash recovery then starts at this redo point, with
                    // the writer's commits racing it.
                    ("checkpoint".into(), None),
                    (format!("create type en_{n} as enum ('a', 'b')"), None),
                    (
                        format!("drop type en_{n}"),
                        Some((format!("select count(*) from pg_type where typname = 'en_{n}'"), "0".into())),
                    ),
                    (
                        format!("alter table tb_{n} add column w int default 7"),
                        Some((format!("select sum(w) from tb_{n} where id <= 10"), "70".into())),
                    ),
                    (
                        format!("begin; insert into tb_{n} values (1000, 'z'); commit"),
                        Some((format!("select count(*) from tb_{n} where id = 1000"), "1".into())),
                    ),
                    (
                        format!("begin; insert into tb_{n} values (2000, 'r'); rollback"),
                        Some((format!("select count(*) from tb_{n} where id = 2000"), "0".into())),
                    ),
                    // Many files for the shutdown checkpoint to write and fsync.
                    (
                        format!("do $$ begin for i in 1..100 loop execute format('create table m_{n}_%s (a int)', i); execute format('insert into m_{n}_%s values (%s)', i, i); end loop; end $$"),
                        Some((format!("select count(*) from pg_class where relname like 'm\\_{n}\\_%'"), "100".into())),
                    ),
                ]
                .into();
                let mut done = Vec::new();
                let Ok(mut c) = difftest::client::Client::connect(&cfg) else {
                    return done;
                };
                for (sql, check) in steps {
                    if acked(&mut c, &sql).is_none() {
                        break;
                    }
                    done.extend(check);
                }
                done
            })
        };
        let mode = n % 4;
        // Mode 1 restarts during the shutdown checkpoint: give it work.
        let ddl = if mode == 1 {
            let done = ddl.join().unwrap();
            // A second server on the live folder refuses to start (and
            // must not touch the folder: the checks would see it).
            let st = spawn_ours(&s).wait().unwrap();
            assert!(!st.success(), "a second server started");
            std::thread::spawn(move || done)
        } else {
            std::thread::sleep(Duration::from_millis(rand(300)));
            ddl
        };
        let mut old = s.child.take().unwrap();
        let pid = old.id().to_string();
        match mode {
            1 => {
                let _ = Command::new("kill").args(["-INT", &pid]).status();
            }
            2 => {
                old.kill().unwrap();
            }
            _ => {
                let _ = Command::new("kill").args(["-INT", &pid]).status();
                if mode == 3 {
                    std::thread::sleep(Duration::from_millis(rand(100)));
                    old.kill().unwrap();
                }
                old.wait().unwrap();
            }
        }
        let wrote = writer.join().unwrap();
        let first_new = checks.len();
        checks.extend(ddl.join().unwrap());
        checks.push((
            format!("select count(distinct i) from wlog where c = {n} and i < {wrote}"),
            wrote.to_string(),
        ));
        // Restart at once; a refusal (the old server still alive) is retried.
        let mut old = Some(old);
        let mut new = spawn_ours(&s);
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut c = loop {
            assert!(
                Instant::now() < deadline,
                "cycle {n} (mode {mode}, seed {start_seed}): no restart, old alive: {}, pid file: {:?}\nlog:\n{}",
                old.is_some(),
                std::fs::read_to_string(s.dir.join("data/postmaster.pid")),
                std::fs::read_to_string(s.dir.join("ferro.log")).unwrap_or_default()
            );
            if old
                .as_mut()
                .is_some_and(|o| o.try_wait().unwrap().is_some())
            {
                old = None;
            }
            if new.try_wait().unwrap().is_some() {
                std::thread::sleep(Duration::from_millis(20));
                new = spawn_ours(&s);
                continue;
            }
            let pidfile =
                std::fs::read_to_string(s.dir.join("data/postmaster.pid")).unwrap_or_default();
            if pidfile.lines().next() == Some(&new.id().to_string())
                && let Ok(c) = difftest::client::Client::connect(&cfg)
            {
                break c;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        if let Some(mut o) = old {
            o.wait().unwrap();
        }
        s.child = Some(new);
        acked(&mut c, "set enable_seqscan = off").unwrap();
        // This cycle's checks; every 10 cycles and at the end, all of them.
        let from = if n % 10 == 9 || n + 1 == cycles {
            0
        } else {
            first_new
        };
        for (q, want) in &checks[from..] {
            let got = acked(&mut c, q).map(|m| first_value(&m));
            assert!(
                got.as_deref() == Some(want.as_str()),
                "cycle {n} (mode {mode}, seed {start_seed}): {q}: got {got:?}, want {want}\nlog:\n{}",
                std::fs::read_to_string(s.dir.join("ferro.log")).unwrap_or_default()
            );
        }
    }
    // What the restarts went through, for whoever runs the long variant.
    let log = std::fs::read_to_string(s.dir.join("ferro.log")).unwrap_or_default();
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    for l in log.lines() {
        let key: String = l.chars().filter(|c| !c.is_ascii_digit()).collect();
        *seen.entry(key).or_default() += 1;
    }
    eprintln!("durability: {cycles} cycles, seed {start_seed}, server log:");
    for (l, k) in seen {
        eprintln!("{k:6} {l}");
    }
}

#[test]
fn durability_restarts() {
    durability(8);
}

/// [`durability`] for `DURABILITY_CYCLES` cycles (default 100).
#[test]
#[ignore]
fn durability_restarts_long() {
    let n = std::env::var("DURABILITY_CYCLES")
        .ok()
        .and_then(|v| v.parse().ok());
    durability(n.unwrap_or(100));
}

/// P2-2: `sql/wal.sql` (DDL, heap writes, savepoints, btree/GIN/GiST
/// indexes, TOAST, TRUNCATE, unlogged and temp tables, databases) on stock
/// and on ferrogres, which is then killed with SIGKILL: no shutdown
/// checkpoint, only our WAL. `pg_waldump` decodes all of it; stock's crash
/// recovery replays it, after which `sql/wal_check.sql` (committed rows,
/// amcheck of the btree and GIN indexes, index scans) shows what it shows
/// on stock.
#[test]
fn stock_recovers_our_wal() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    let want = stock.psql(&["-f", "wal.sql"]);
    let got = ours.psql(&["-f", "wal.sql"]);
    assert!(want == got, "{}", first_diff(&want, &got));
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let data = ours.dir.join("data");
    let redo = controldata(&bin, &data, "Latest checkpoint's REDO location");
    let dump = waldump(&bin, &data, &redo);
    for rec in [
        "desc: INSERT ",
        "desc: UPDATE ",
        "desc: DELETE ",
        "desc: INSERT_LEAF ",
        "desc: SPLIT_",
        "desc: NEWROOT ",
        "desc: COMMIT ",
        "desc: ABORT ",
        "desc: CREATE ",
        "desc: TRUNCATE ",
        "desc: FPI ",
        "desc: LOG rel ",
        "desc: CREATE_ID ",
        "desc: DELETE_PAGE",
    ] {
        assert!(dump.contains(rec), "no {rec} record in our WAL");
    }
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    let check = |s: &Server| -> String {
        (s.psql(&["-f", "wal_check.sql"]).lines())
            .filter(|l| !l.contains("despite IgnoreSystemIndexes"))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    let (want, got) = (check(&stock), check(&ours));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P9-15: `synchronous_commit = off` and the clog LSN rule for hint bits.
/// A row inserted before a checkpoint, then committed asynchronously,
/// read (which would set its committed hint bit: no checksums, so no WAL
/// for it) and its page evicted (WAL is flushed past the page's LSN
/// already): after a kill -9 within `wal_writer_delay` (10 s) the commit
/// is lost and no replayed record touches the page, so the row must not
/// be visible by a hint bit written ahead of its commit record. Stock
/// agrees on the folder.
#[test]
fn async_commit_crash_hint_bits() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    stop(&bin, &mut ours);
    let data = ours.dir.join("data");
    let st = Command::new(bin.join("pg_checksums"))
        .arg("-D")
        .arg(&data)
        .arg("--disable")
        .output()
        .unwrap();
    assert!(st.status.success(), "{st:?}");
    let conf = data.join("postgresql.conf");
    let mut c = std::fs::read_to_string(&conf).unwrap();
    c += "synchronous_commit = off\nwal_writer_delay = 10s\nshared_buffers = 128kB\n";
    std::fs::write(&conf, c).unwrap();
    restart(&bin, &mut ours, false);
    let out = ours.psql(&[
        "-c",
        "set synchronous_commit = on",
        "-c",
        "create table t (a int, pad text)",
        "-c",
        "insert into t values (0, 'kept')",
        "-c",
        "create table big (id int primary key, pad text)",
        "-c",
        "insert into big select g, repeat('x', 500) from generate_series(1, 6000) g",
        "-c",
        "vacuum big",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    let run = |c: &mut difftest::client::Client, sql: &str| {
        let o = c.run(sql, None, false, false);
        assert!(
            o.lost.is_none() && !o.msgs.iter().any(|m| matches!(m, B::ErrorResponse(_))),
            "{sql}: {:?}",
            o.msgs
        );
    };
    let mut a = difftest::client::Client::connect(&config(&ours)).unwrap();
    let mut b = difftest::client::Client::connect(&config(&ours)).unwrap();
    run(&mut a, "begin");
    run(&mut a, "insert into t values (1, 'async')");
    run(&mut b, "checkpoint");
    run(&mut a, "commit");
    run(&mut b, "select * from t");
    run(&mut b, "set enable_seqscan = off");
    run(&mut b, "set enable_bitmapscan = off");
    run(&mut b, "select count(pad) from big where id > 0");
    drop((a, b));
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let check = [
        "-At",
        "-c",
        "select a, pad, pg_xact_status(xmin::text::xid8) from t order by a",
    ];
    restart(&bin, &mut ours, false);
    let got = ours.psql(&check);
    // (the WAL writer's round may have come first: then it's committed)
    assert!(
        [
            "0|kept|committed\n",
            "0|kept|committed\n1|async|committed\n"
        ]
        .contains(&&*got),
        "{got}"
    );
    stop(&bin, &mut ours);
    start_stock_on(&bin, &ours);
    assert_eq!(got, ours.psql(&check));
}

/// P9-15: `wal_compression` = pglz, lz4 and zstd full-page images (heap and
/// btree pages changed after a checkpoint, one session per method) in
/// stock's format: after a crash of each, stock recovers our folder and
/// ferrogres recovers stock's, with the same rows and clean indexes.
#[test]
fn compressed_wal_cross_recovery() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let methods = ["pglz", "lz4", "zstd"];
    let sql = |f: &dyn Fn(&str) -> Vec<String>| -> Vec<String> {
        methods.iter().flat_map(|m| f(m)).collect()
    };
    let setup = sql(&|m| {
        vec![
            format!("create table z_{m} (g int primary key, v text)"),
            format!("insert into z_{m} select g, md5(g::text) from generate_series(1, 3000) g"),
        ]
    });
    for s in [&stock, &ours] {
        let mut args = vec!["-c", "create extension amcheck"];
        for q in &setup {
            args.extend(["-c", q]);
        }
        args.extend(["-c", "checkpoint"]);
        let out = s.psql(&args);
        assert!(!out.contains("ERROR"), "{out}");
        for m in methods {
            let set = format!("set wal_compression = {m}");
            let upd = format!("update z_{m} set v = v || 'x' where g % 5 = 0");
            let ins = format!(
                "insert into z_{m} select g, md5(g::text) from generate_series(3001, 3500) g"
            );
            let out = s.psql(&["-c", &set, "-c", &upd, "-c", &ins]);
            assert!(!out.contains("ERROR"), "{out}");
        }
    }
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(stock.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    let data = ours.dir.join("data");
    let redo = controldata(&bin, &data, "Latest checkpoint's REDO location");
    let dump = Command::new(bin.join("pg_waldump"))
        .args(["-b", "-s", &redo, "-p"])
        .arg(data.join("pg_wal"))
        .output()
        .unwrap();
    let dump = String::from_utf8_lossy(&dump.stdout);
    for m in methods {
        assert!(
            dump.contains(&format!("method: {m}")),
            "no {m} image in our WAL"
        );
    }
    // each recovers the other's crash
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    restart(&bin, &mut stock, false);
    let check = sql(&|m| {
        vec![
            format!("select count(*), sum(g), sum(length(v)) from z_{m}"),
            format!("select bt_index_check('z_{m}_pkey', true)"),
        ]
    });
    let mut args = vec!["-At"];
    for q in &check {
        args.extend(["-c", q]);
    }
    let (a, b) = (ours.psql(&args), stock.psql(&args));
    assert!(!a.contains("ERROR") && a.contains("3500|6126750|"), "{a}");
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// P9-15: `wal_sync_method` defaults as on stock for this platform, and
/// commits under each method (set by ALTER SYSTEM and a reload) survive a
/// kill -9.
#[test]
fn wal_sync_method_commits() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    let q = [
        "-At",
        "-c",
        "show wal_sync_method",
        "-c",
        "select enumvals from pg_settings where name = 'wal_sync_method'",
    ];
    let want = stock.psql(&q);
    assert_eq!(want, ours.psql(&q));
    let methods: Vec<String> = (want.lines().nth(1).unwrap())
        .trim_matches(|c| c == '{' || c == '}')
        .split(',')
        .map(str::to_string)
        .collect();
    assert!(methods.len() >= 3, "{want}");
    let out = ours.psql(&["-c", "create table w (m text)"]);
    assert!(!out.contains("ERROR"), "{out}");
    for m in &methods {
        let set = format!("alter system set wal_sync_method = {m}");
        let ins = format!("insert into w values ('{m}')");
        let out = ours.psql(&["-c", &set, "-c", "select pg_reload_conf()", "-c", &ins]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    restart(&bin, &mut ours, false);
    let got = ours.psql(&["-At", "-c", "select string_agg(m, ',' order by m) from w"]);
    let mut sorted = methods.clone();
    sorted.sort();
    assert_eq!(got.trim(), sorted.join(","));
}

/// P2-27: with `max_wal_size = min_wal_size = 32MB` (two segments), a
/// checkpoint after a few segments of WAL leaves stock's `pg_wal`: the
/// redo point's segment and one older segment recycled as the next.
#[test]
fn wal_segments_recycled() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        stop(&bin, s);
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "max_wal_size = 32MB\nmin_wal_size = 32MB\n";
        std::fs::write(&conf, c).unwrap();
        restart(&bin, s, is_stock);
    }
    let q = "CREATE TABLE w AS SELECT g, repeat('x', 1000) AS pad \
             FROM generate_series(1, 40000) g; CHECKPOINT; \
             SELECT count(*) AS files, \
             count(*) FILTER (WHERE name > pg_walfile_name(pg_current_wal_lsn())) AS ahead, \
             min(size) = max(size) AS same_size FROM pg_ls_waldir()";
    let want = stock.psql(&["-c", q]);
    let got = ours.psql(&["-c", q]);
    assert!(want.contains(" 2 |"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-376: SQL-callable server functions that were missing (`pg_get_keywords`,
/// `inet_*`, `has_tablespace_privilege`, `has_parameter_privilege`, `to_ascii`,
/// `length(bytea, name)`, typmodin/out and send functions called by name,
/// `oidvectortypes`, `pg_ls_logdir`, `pg_tablespace_databases` warnings, the
/// file functions' privilege checks for non-superusers, ...) match stock.
#[test]
fn admin_builtins() {
    psql_file("admin_builtins.sql", "pg_get_keywords");
}

/// P9-23: pg_switch_wal() returns the end of the switch record (in the segment
/// it switched from), the next insert is in the next segment, a second
/// call at a segment start does nothing; pg_postmaster_start_time(),
/// pg_conf_load_time() and system_user (NULL under trust) answer.
#[test]
fn wal_switch_and_server_times() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    let qs = [
        "-At",
        "-c",
        "create table sw (a int)",
        "-c",
        "insert into sw values (1)",
        "-c",
        "select pg_walfile_name(pg_switch_wal()) = pg_walfile_name(pg_current_wal_lsn() - 1)",
        "-c",
        "select pg_current_wal_lsn() - (pg_walfile_name_offset(pg_current_wal_lsn())).file_offset = pg_current_wal_lsn()",
        "-c",
        "select pg_switch_wal() = pg_current_wal_lsn()",
        "-c",
        "insert into sw values (2)",
        "-c",
        "select count(*) from sw",
        "-c",
        "select pg_postmaster_start_time() <= pg_conf_load_time(), pg_conf_load_time() <= now(), system_user is null",
    ];
    let want = stock.psql(&qs);
    let got = ours.psql(&qs);
    assert!(!got.contains("ERROR"), "{got}\n--stock--\n{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
    // the switch record replays: SIGKILL, restart, and the rows (before and
    // after the switch) are there
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ours.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(ours.psql(&["-At", "-c", "select count(*) from sw"]), "2\n");
}

/// P9-24: with `archive_mode = on`, a switched-out segment gets its
/// `.ready`; a failing `archive_command` is counted in `pg_stat_archiver`
/// and logged, and checkpoints keep the segment; after a reload with a
/// working command it is copied, marked `.done` and counted. Also
/// `pg_stat_checkpointer.buffers_written` counts the checkpoints' writes.
#[test]
fn wal_archive_command() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        stop(&bin, s);
        std::fs::create_dir(s.dir.join("arch")).unwrap();
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "archive_mode = on\narchive_command = 'exit 3'\n";
        std::fs::write(&conf, c).unwrap();
        if is_stock {
            restart(&bin, s, true);
        } else {
            // spawn_ours: its log goes to ferro.log
            let _ = std::fs::remove_file(s.socket());
            s.child = Some(spawn_ours(s));
            let deadline = Instant::now() + Duration::from_secs(60);
            while !s.socket().exists() {
                assert!(Instant::now() < deadline, "ferrogres did not start");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    let poll = |s: &Server, q: &str, want: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        while s.psql(&["-At", "-c", q]) != want {
            assert!(Instant::now() < deadline, "timed out waiting for {q}");
            std::thread::sleep(Duration::from_millis(200));
        }
    };
    let run = |s: &Server| -> String {
        let seg = s.psql(&["-At", "-c", "select pg_walfile_name(pg_current_wal_lsn())"]);
        let seg = seg.trim();
        let data = s.dir.join("data/pg_wal");
        let status = |sfx: &str| data.join(format!("archive_status/{seg}{sfx}")).exists();
        s.psql(&[
            "-c",
            "create table ar as select generate_series(1, 10) x",
            "-c",
            "select pg_switch_wal()",
            "-c",
            "checkpoint",
            "-c",
            "insert into ar values (11)",
            "-c",
            "select pg_switch_wal()",
            "-c",
            "checkpoint",
        ]);
        poll(s, "select failed_count > 0 from pg_stat_archiver", "t\n");
        let mut out = s.psql(&[
            "-At",
            "-c",
            "select buffers_written > 0 from pg_stat_checkpointer",
            "-c",
            "select pg_stat_reset_shared('checkpointer')",
            "-c",
            "select buffers_written from pg_stat_checkpointer",
        ]);
        out += &s.psql(&[
            "-At",
            "-c",
            &format!(
                "select archived_count, last_failed_wal = '{seg}', last_failed_time is not null, \
                 last_archived_wal is null from pg_stat_archiver"
            ),
        ]);
        out += &format!(
            "ready {} done {} kept {}\n",
            status(".ready"),
            status(".done"),
            data.join(seg).exists()
        );
        let arch = s.dir.join("arch");
        let cmd = format!(
            "ALTER SYSTEM SET archive_command = 'cp %p \"{}/%f\"'",
            arch.display()
        );
        s.psql(&["-c", &cmd, "-c", "select pg_reload_conf()"]);
        // both switched segments: the archiver copies the second right after
        // the first, and under load the reset below could land in between
        poll(s, "select archived_count >= 2 from pg_stat_archiver", "t\n");
        out += &s.psql(&[
            "-At",
            "-c",
            &format!(
                "select archived_count > 0, last_archived_wal >= '{seg}', last_archived_time is not null \
                 from pg_stat_archiver"
            ),
            "-c",
            "select pg_stat_reset_shared('archiver')",
            "-c",
            "select archived_count, failed_count, last_archived_wal from pg_stat_archiver",
        ]);
        let copied = std::fs::metadata(arch.join(seg)).map(|m| m.len()).ok();
        out += &format!(
            "ready {} done {} copied {copied:?}\n",
            status(".ready"),
            status(".done")
        );
        out
    };
    let want = run(&stock);
    let got = run(&ours);
    assert!(want.starts_with("t\n\n0\n"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
    let log = std::fs::read_to_string(ours.dir.join("ferro.log")).unwrap();
    assert!(
        log.contains("LOG:  archive command failed with exit code 3\n")
            && log.contains("DETAIL:  The failed archive command was: exit 3"),
        "{log}"
    );
}

/// P9-6a: logical decoding at wal_level = logical: a test_decoding slot's
/// changes for a mixed workload (inserts, updates with and without a key
/// change, deletes, REPLICA IDENTITY FULL, TRUNCATE, subtransactions, DDL
/// in between, a rolled back transaction) and pg_logical_emit_message
/// (transactional and not) read the same as stock's.
#[test]
fn logical_decoding_test_decoding() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut stock = Server::start(&bin, true, next_tag());
    let mut ours = Server::start(&bin, false, next_tag());
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        stop(&bin, s);
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "wal_level = logical\nmax_replication_slots = 4\n";
        std::fs::write(&conf, c).unwrap();
        restart(&bin, s, is_stock);
    }
    let sql = "\
        select 'init' from pg_create_logical_replication_slot('s', 'test_decoding');\n\
        create table t (id int primary key, v text, n numeric);\n\
        insert into t values (1, 'a''b', 1.5), (2, null, 2);\n\
        update t set v = 'x' where id = 1;\n\
        update t set id = 3 where id = 2;\n\
        delete from t where id = 1;\n\
        create table f (a int, b bool, c bit(3));\n\
        alter table f replica identity full;\n\
        insert into f values (1, true, B'101');\n\
        update f set a = 2;\n\
        delete from f;\n\
        create table nokey (a int);\n\
        insert into nokey values (1);\n\
        update nokey set a = 2;\n\
        delete from nokey;\n\
        begin;\n\
        insert into t values (10, 'top', 0);\n\
        savepoint a;\n\
        insert into t values (11, 'sub', 0);\n\
        rollback to a;\n\
        savepoint b;\n\
        insert into t values (12, 'sub2', 0);\n\
        release b;\n\
        alter table t add column extra int default 7;\n\
        insert into t values (13, 'ddl', 0, 8);\n\
        commit;\n\
        begin; insert into t values (20, 'gone', 0); rollback;\n\
        truncate t, f;\n\
        truncate nokey restart identity cascade;\n\
        select 'msg' from pg_logical_emit_message(false, 'p', 'not tx');\n\
        begin; select 'msg' from pg_logical_emit_message(true, 'p', 'tx'); insert into nokey values (5); commit;\n\
        select data from pg_logical_slot_peek_changes('s', null, null, 'include-xids', '0');\n\
        select count(*) from pg_logical_slot_get_changes('s', null, 2, 'include-xids', '0');\n\
        select data from pg_logical_slot_get_changes('s', null, null, 'include-xids', '0', 'skip-empty-xacts', '1');\n\
        select data from pg_logical_slot_get_changes('s', null, null);\n\
        select pg_logical_emit_message(true, 'p', 'x') > '0/0';\n\
        select slot_name, plugin, slot_type, active, catalog_xmin is not null, confirmed_flush_lsn is not null from pg_replication_slots;\n\
        select pg_drop_replication_slot('s');\n";
    let run = |s: &Server| {
        let f = s.dir.join("logical.sql");
        std::fs::write(&f, sql).unwrap();
        s.psql(&["-At", "-f", f.to_str().unwrap()])
    };
    let want = run(&stock);
    let got = run(&ours);
    assert!(
        want.contains("table public.t: UPDATE: old-key: id[integer]:2 new-tuple:"),
        "{want}"
    );
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P9-6b: transactions far past logical_decoding_work_mem (64kB) spill to
/// pg_replslot/<slot>/xid-*.spill and decode the same as stock's: a big
/// top-level transaction with subtransactions (one rolled back), TOAST
/// values, updates and deletes, interleaved with another session's
/// transaction; pg_stat_replication_slots counts the spills, the files
/// are gone afterwards, and pg_stat_reset_replication_slot clears them.
#[test]
fn logical_decoding_spill() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut stock = Server::start(&bin, true, next_tag());
    let mut ours = Server::start(&bin, false, next_tag());
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        stop(&bin, s);
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "wal_level = logical\nmax_replication_slots = 4\nlogical_decoding_work_mem = 64kB\n";
        std::fs::write(&conf, c).unwrap();
        restart(&bin, s, is_stock);
    }
    let sql = "\
        select 'init' from pg_create_logical_replication_slot('s', 'test_decoding');\n\
        create table big (id int primary key, v text, t text);\n\
        create table other (a int);\n\
        begin;\n\
        insert into big select g, 'row ' || g, null from generate_series(1, 20000) g;\n\
        savepoint a;\n\
        insert into big select g, 'gone ' || g, null from generate_series(20001, 25000) g;\n\
        rollback to a;\n\
        savepoint b;\n\
        insert into big select g, 'sub ' || g, null from generate_series(30001, 40000) g;\n\
        release b;\n\
        insert into big values (0, 'toast', (select string_agg(md5(i::text), '') from generate_series(1, 400) i));\n\
        update big set v = v || '!' where id % 7 = 0;\n\
        delete from big where id % 11 = 0;\n\
        commit;\n\
        insert into other values (1);\n\
        select count(*), md5(string_agg(data, E'\\n')) from pg_logical_slot_peek_changes('s', null, null, 'include-xids', '0');\n\
        select pg_stat_force_next_flush();\n\
        select slot_name, spill_txns > 0, spill_count > 0, spill_bytes > 0, total_txns > 0, total_bytes > 0, stats_reset is null from pg_stat_replication_slots;\n\
        select data from pg_logical_slot_get_changes('s', null, null, 'include-xids', '0') where data !~ '^table public.big';\n\
        select pg_stat_reset_replication_slot('s');\n\
        select spill_txns, spill_count, total_txns, stats_reset is not null from pg_stat_replication_slots;\n\
        select count(*) from pg_ls_replslotdir('s') where name like 'xid%';\n\
        select pg_drop_replication_slot('s');\n";
    let run = |s: &Server| {
        let f = s.dir.join("spill.sql");
        std::fs::write(&f, sql).unwrap();
        s.psql(&["-At", "-f", f.to_str().unwrap()])
    };
    let want = run(&stock);
    let got = run(&ours);
    assert!(want.contains("\ns|t|t|t|t|t|t\n"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-377: CREATE_REPLICATION_SLOT ... LOGICAL (SNAPSHOT 'export') on a
/// replication=database connection returns a snapshot name that another
/// session imports (it sees the table as of the slot's consistent point,
/// not a row committed after it) and stock pg_dump --snapshot uses; the
/// walsender's next command ends the export.
#[test]
fn logical_slot_export_snapshot() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut stock = Server::start(&bin, true, next_tag());
    let mut ours = Server::start(&bin, false, next_tag());
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        stop(&bin, s);
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "wal_level = logical\nmax_replication_slots = 4\n";
        std::fs::write(&conf, c).unwrap();
        restart(&bin, s, is_stock);
    }
    let run = |srv: &Server| {
        let render = |o: &difftest::client::Outcome| {
            difftest::diff::render(o, true, &Default::default()).join("\n") + "\n"
        };
        let mut sql = difftest::Session::connect(config(srv)).unwrap();
        let mut out = render(&sql.run(
            "create table lse (a int); insert into lse values (1)",
            None,
            false,
            false,
        ));
        let mut c = config(srv);
        c.params.push(("replication".into(), "database".into()));
        let mut repl = difftest::Session::connect(c).unwrap();
        let o = repl.run(
            "CREATE_REPLICATION_SLOT lse TEMPORARY LOGICAL test_decoding (SNAPSHOT 'export')",
            None,
            false,
            false,
        );
        let name = o
            .msgs
            .iter()
            .find_map(|m| match m {
                B::DataRow(v) => v[2].clone(),
                _ => None,
            })
            .map(|n| String::from_utf8(n).unwrap());
        let Some(name) = name else {
            return format!("no snapshot name: {}", render(&o));
        };
        out += &render(&sql.run("insert into lse values (2)", None, false, false));
        let import = format!(
            "begin isolation level repeatable read; set transaction snapshot '{name}'; \
             select * from lse order by a; commit"
        );
        out += &render(&sql.run(&import, None, false, false)).replace(&name, "<snap>");
        let dump = Command::new(bin.join("pg_dump"))
            .arg("-h")
            .arg(&srv.dir)
            .args([
                "-p",
                &srv.port.to_string(),
                "-U",
                "postgres",
                "-d",
                "postgres",
            ])
            .args(["-a", "-t", "lse", "--snapshot", &name])
            .output()
            .unwrap();
        out += &String::from_utf8_lossy(&dump.stdout)
            .lines()
            .filter(|l| !l.starts_with("--") && !l.starts_with('\\'))
            .map(|l| format!("{l}\n"))
            .collect::<String>();
        out += &String::from_utf8_lossy(&dump.stderr);
        // the next command ends the export
        out += &render(&repl.run("IDENTIFY_SYSTEM", None, false, false))
            .lines()
            .filter(|l| !l.starts_with("row:"))
            .map(|l| format!("{l}\n"))
            .collect::<String>();
        out += &render(&sql.run(&import, None, false, false)).replace(&name, "<snap>");
        out += &render(&sql.run(
            "select count(*) from pg_ls_dir('pg_snapshots')",
            None,
            false,
            false,
        ));
        out
    };
    let (a, b) = (run(&stock), run(&ours));
    assert!(a.contains("COPY public.lse"), "{a}");
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// P9-6b: stock pg_recvlogical against our replication=database
/// walsender: CREATE_REPLICATION_SLOT ... LOGICAL, START_REPLICATION with
/// plugin options to --endpos, feedback moving confirmed_flush (a second
/// run starts after it), DROP_REPLICATION_SLOT. The output files match
/// stock's, including a transaction of ~100MB of changes, decoded while
/// our server's memory grows by far less than that (spilled to disk).
#[test]
fn logical_decoding_pg_recvlogical() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut stock = Server::start(&bin, true, next_tag());
    let mut ours = Server::start(&bin, false, next_tag());
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        stop(&bin, s);
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "wal_level = logical\nmax_replication_slots = 4\nlogical_decoding_work_mem = 1MB\n";
        std::fs::write(&conf, c).unwrap();
        restart(&bin, s, is_stock);
    }
    let recv = |s: &Server, args: &[&str]| {
        let out = Command::new(bin.join("pg_recvlogical"))
            .args(["-h"])
            .arg(&s.dir)
            .args([
                "-p",
                &s.port.to_string(),
                "-U",
                "postgres",
                "-d",
                "postgres",
            ])
            .args(["--slot", "s"])
            .args(args)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let lsn = |s: &Server| s.psql(&["-At", "-c", "select pg_current_wal_lsn()"]);
    // our server's resident memory in kB
    let rss = |pid: u32| {
        let o = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse::<u64>()
            .unwrap_or(0)
    };
    let run = |s: &Server, pid: Option<u32>| {
        let mut out = recv(s, &["--create-slot", "-P", "test_decoding"]);
        out += &s.psql(&[
            "-c",
            "create table t (id int primary key, v text)",
            "-c",
            "insert into t values (1, 'one'), (2, 'two')",
            "-c",
            "update t set v = 'uno' where id = 1",
            "-c",
            "begin; delete from t where id = 2; select pg_logical_emit_message(true, 'p', 'm') > '0/0'; commit",
        ]);
        let f1 = s.dir.join("out1");
        let end = lsn(s);
        let mut got = recv(
            s,
            &[
                "--start",
                "--endpos",
                end.trim(),
                "-o",
                "include-xids=0",
                "-f",
                f1.to_str().unwrap(),
            ],
        );
        got += &std::fs::read_to_string(&f1).unwrap_or_default();
        // the slot moved on: nothing again
        let again = s.dir.join("out2");
        got += &recv(
            s,
            &[
                "--start",
                "--endpos",
                end.trim(),
                "-f",
                again.to_str().unwrap(),
            ],
        );
        got += &std::fs::read_to_string(&again).unwrap_or_default();
        out += &got;
        // a big transaction: ~100MB of changes
        out += &s.psql(&[
            "-c",
            "insert into t select g, repeat(md5(g::text), 16) from generate_series(10, 200000) g",
        ]);
        let end = lsn(s);
        let big = s.dir.join("big");
        let base = pid.map_or(0, rss);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let peak = std::thread::scope(|sc| {
            let h = sc.spawn(|| {
                let mut peak = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    peak = peak.max(pid.map_or(0, rss));
                    std::thread::sleep(Duration::from_millis(50));
                }
                peak
            });
            let r = recv(
                s,
                &[
                    "--start",
                    "--endpos",
                    end.trim(),
                    "-o",
                    "include-xids=0",
                    "-f",
                    big.to_str().unwrap(),
                ],
            );
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            out += &r;
            h.join().unwrap()
        });
        let text = std::fs::read_to_string(&big).unwrap_or_default();
        out += &format!(
            "big: {} lines, {} bytes, fnv {:x}\n",
            text.lines().count(),
            text.len(),
            fnv(text.as_bytes())
        );
        out += &s.psql(&[
            "-At",
            "-c",
            "select slot_name, active, confirmed_flush_lsn is not null from pg_replication_slots",
        ]);
        out += &recv(s, &["--drop-slot"]);
        out += &s.psql(&["-At", "-c", "select count(*) from pg_replication_slots"]);
        (out, peak.saturating_sub(base))
    };
    let (want, _) = run(&stock, None);
    let (got, grew) = run(&ours, ours.child.as_ref().map(|c| c.id()));
    assert!(want.contains("big: 199993 lines"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
    assert!(grew < 64 * 1024, "server grew by {grew} kB while decoding");
}

/// Logical replication from `publ` to `sub` (both started with
/// wal_level = logical): initial sync of two tables (one with a row filter
/// and a column list), then INSERT/UPDATE/DELETE (one UPDATE leaving the
/// filter, one entering it) and TRUNCATE; the subscriber's rows at each step.
fn logical_rep_scenario(publ: &Server, sub: &Server) -> String {
    let wait_applied = || {
        let at = publ.psql(&["-At", "-c", "select pg_current_wal_lsn()"]);
        poll_until(
            publ,
            &format!(
                "select bool_and(confirmed_flush_lsn >= '{}') from pg_replication_slots where slot_name = 's'",
                at.trim()
            ),
            "t\n",
        );
    };
    let rows = || {
        sub.psql(&[
            "-c",
            "select * from t order by id",
            "-c",
            "select * from r order by id",
        ])
    };
    let mut out = publ.psql(&[
        "-c",
        "create table t (id int primary key, v text)",
        "-c",
        "create table r (id int primary key, a int, b text, c text)",
        "-c",
        "insert into t values (1, 'one'), (2, 'two')",
        "-c",
        "insert into r values (1, 1, 'b1', 'c1'), (2, 2, 'b2', 'c2'), (4, 4, 'b4', 'c4')",
        "-c",
        "create publication p for table t, r (id, a, b) where (id % 2 = 0)",
    ]);
    out += &sub.psql(&[
        "-c",
        "create table t (id int primary key, v text)",
        "-c",
        "create table r (id int primary key, a int, b text, c text default 'sub')",
        "-c",
        &format!(
            "create subscription s connection 'host={} port={} user=postgres dbname=postgres' publication p",
            publ.dir.display(),
            publ.port
        ),
    ]);
    poll_until(
        sub,
        "select count(*) from pg_subscription_rel where srsubstate <> 'r'",
        "0\n",
    );
    out += &rows();
    out += &publ.psql(&[
        "-c",
        "insert into t values (3, 'three')",
        "-c",
        "update t set v = 'uno' where id = 1",
        "-c",
        "delete from t where id = 2",
        "-c",
        "insert into r values (5, 5, 'no', 'x'), (6, 6, 'yes', 'x')",
        "-c",
        "update r set b = 'b4!' where id = 4",
        "-c",
        "update r set id = 3 where id = 2",
        "-c",
        "update r set id = 8 where id = 1",
        "-c",
        "begin; insert into t values (4, 'four'); delete from r where id = 6; commit",
    ]);
    wait_applied();
    out += &rows();
    out += &publ.psql(&["-c", "truncate t", "-c", "insert into t values (9, 'nine')"]);
    wait_applied();
    out += &rows();
    out += &sub.psql(&["-c", "drop subscription s"]);
    out += &publ.psql(&["-At", "-c", "select count(*) from pg_replication_slots"]);
    out
}

/// Two servers with wal_level = logical: `pub_stock`/`sub_stock` pick stock
/// or ours for the publisher and the subscriber.
fn logical_pair(bin: &Path, pub_stock: bool, sub_stock: bool) -> (Server, Server) {
    let mut p = Server::start(bin, pub_stock, next_tag());
    let mut s = Server::start(bin, sub_stock, next_tag());
    for (sv, stock) in [(&mut p, pub_stock), (&mut s, sub_stock)] {
        stop(bin, sv);
        let conf = sv.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "wal_level = logical\nmax_replication_slots = 10\nmax_wal_senders = 10\n";
        std::fs::write(&conf, c).unwrap();
        restart(bin, sv, stock);
    }
    (p, s)
}

/// P9-6c: a stock subscriber of our publisher (pgoutput, tablesync's
/// CREATE_REPLICATION_SLOT ... SNAPSHOT 'use' + COPY, apply) ends up with
/// the same rows as a stock subscriber of a stock publisher.
#[test]
fn logical_replication_stock_subscriber() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (sp, ss) = logical_pair(&bin, true, true);
    let want = logical_rep_scenario(&sp, &ss);
    drop((sp, ss));
    let (op, ss) = logical_pair(&bin, false, true);
    let got = logical_rep_scenario(&op, &ss);
    assert!(want.contains(" 9 | nine"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P9-6c: our subscriber (launcher, apply worker, table sync) of a stock
/// publisher and of ours ends up with what a stock subscriber has.
#[test]
fn logical_replication_our_subscriber() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (sp, ss) = logical_pair(&bin, true, true);
    let want = logical_rep_scenario(&sp, &ss);
    drop((sp, ss));
    assert!(want.contains(" 9 | nine"), "{want}");
    let (sp, os) = logical_pair(&bin, true, false);
    let got = logical_rep_scenario(&sp, &os);
    assert!(want == got, "stock publisher: {}", first_diff(&want, &got));
    drop((sp, os));
    let (op, os) = logical_pair(&bin, false, false);
    let got = logical_rep_scenario(&op, &os);
    assert!(want == got, "our publisher: {}", first_diff(&want, &got));
}

/// FNV-1a, to compare big outputs.
fn fnv(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, &c| {
        (h ^ c as u64).wrapping_mul(0x100_0000_01b3)
    })
}

/// P9-4a: a stock standby streams from our primary. Our cleanly stopped
/// folder, copied, becomes the standby (standby.signal, primary_conninfo,
/// primary_slot_name); rows written on ours show up there;
/// pg_stat_replication and pg_replication_slots report the sender and the
/// slot; after our restart the slot is still there and streaming resumes.
/// Replication commands answer over a replication=true connection.
#[test]
fn stream_to_stock_standby() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    let repl = |s: &Server, cmd: &str| {
        let out = Command::new(bin.join("psql"))
            .args(["-X", "-At", "-c", cmd])
            .arg(format!(
                "host={} port={} user=postgres replication=true",
                s.dir.display(),
                s.port
            ))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let got = ours.psql(&[
        "-At",
        "-c",
        "select slot_name, lsn is not null from pg_create_physical_replication_slot('s1', true)",
        "-c",
        "create table r (a int)",
        "-c",
        "insert into r values (1)",
        "-c",
        "select pg_create_physical_replication_slot('bad name')",
    ]);
    assert_eq!(
        got,
        "s1|t\nCREATE TABLE\nINSERT 0 1\nERROR:  replication slot name \"bad name\" contains invalid character\nHINT:  Replication slot names may only contain lower case letters, numbers, and the underscore character.\n"
    );
    let sysid = controldata(&bin, &ours.dir.join("data"), "Database system identifier");
    let id = repl(&ours, "IDENTIFY_SYSTEM");
    assert!(id.starts_with(&format!("{sysid}|1|0/")), "{id}");
    assert!(id.ends_with("|\n"), "{id}");
    assert_eq!(repl(&ours, "SHOW wal_segment_size"), "16MB\n");
    assert_eq!(repl(&ours, "READ_REPLICATION_SLOT nosuch"), "||\n");
    assert_eq!(
        repl(&ours, "select 1"),
        "ERROR:  cannot execute SQL commands in WAL sender for physical replication\n"
    );
    assert_eq!(
        repl(
            &ours,
            "CREATE_REPLICATION_SLOT t1 TEMPORARY PHYSICAL RESERVE_WAL"
        ),
        "t1|0/00000000||\n"
    );
    stop(&bin, &mut ours);

    // the standby: a copy of our stopped folder
    let dir = PathBuf::from(format!("/tmp/fgst-{}-{}b", std::process::id(), next_tag()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let st = Command::new("cp")
        .arg("-R")
        .arg(ours.dir.join("data"))
        .arg(dir.join("data"))
        .status()
        .unwrap();
    assert!(st.success());
    let _ = std::fs::remove_dir_all(dir.join("data/pg_replslot/s1"));
    std::fs::write(dir.join("data/standby.signal"), "").unwrap();
    let conf = dir.join("data/postgresql.conf");
    let mut c = std::fs::read_to_string(&conf).unwrap();
    c += &format!(
        "primary_conninfo = 'host={} port={} user=postgres application_name=standby1'\nprimary_slot_name = 's1'\nhot_standby_feedback = on\n",
        ours.dir.display(),
        ours.port
    );
    std::fs::write(&conf, c).unwrap();
    let mut standby = Server {
        bin: bin.clone(),
        dir,
        port: free_port(),
        child: None,
    };
    let start_ours = |s: &mut Server| {
        let _ = std::fs::remove_file(s.socket());
        s.child = Some(spawn_ours(s));
        let deadline = Instant::now() + Duration::from_secs(60);
        while !s.socket().exists() {
            assert!(Instant::now() < deadline, "ferrogres did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    start_ours(&mut ours);
    restart(&bin, &mut standby, true);
    let log_of = |s: &Server| std::fs::read_to_string(s.dir.join("log")).unwrap_or_default();
    let poll = |s: &Server, q: &str, want: &str| {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let got = s.psql(&["-At", "-c", q]);
            if got == want {
                return;
            }
            assert!(Instant::now() < deadline, "{q}: {got}\n{}", log_of(s));
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    ours.psql(&["-c", "insert into r select generate_series(2, 1000)"]);
    poll(&standby, "select count(*), sum(a) from r", "1000|500500\n");
    poll(
        &ours,
        "select application_name, state, sync_state, sync_priority, \
         sent_lsn = flush_lsn and flush_lsn = replay_lsn, reply_time is not null \
         from pg_stat_replication",
        "standby1|streaming|async|0|t|t\n",
    );
    poll(
        &ours,
        "select slot_name, slot_type, active, \
         restart_lsn = (select flush_lsn from pg_stat_replication), wal_status \
         from pg_replication_slots",
        "s1|physical|t|t|reserved\n",
    );
    // hot standby feedback lands in the slot (and holds back VACUUM)
    poll(
        &ours,
        "select xmin::text::int8 <= txid_current() from pg_replication_slots",
        "t\n",
    );
    assert_eq!(
        standby.psql(&[
            "-At",
            "-c",
            "select pg_is_in_recovery(), status from pg_stat_wal_receiver"
        ]),
        "t|streaming\n"
    );

    // our restart: the slot persists, the standby reconnects
    stop(&bin, &mut ours);
    start_ours(&mut ours);
    assert_eq!(
        ours.psql(&[
            "-At",
            "-c",
            "select slot_name, restart_lsn is not null from pg_replication_slots"
        ]),
        "s1|t\n"
    );
    ours.psql(&["-c", "insert into r values (1001)"]);
    poll(&standby, "select count(*) from r", "1001\n");
    poll(
        &ours,
        "select count(*) from pg_stat_replication where state = 'streaming'",
        "1\n",
    );
    poll(&ours, "select active from pg_replication_slots", "t\n");
    // the slot can't go while in use
    let got = ours.psql(&["-At", "-c", "select pg_drop_replication_slot('s1')"]);
    assert!(
        got.starts_with("ERROR:  replication slot \"s1\" is active for PID"),
        "{got}"
    );
}

/// P9-4b: a copy of a cleanly stopped primary's folder, with
/// standby.signal and primary_conninfo (and `slot`), started as our
/// standby; returns once the hot standby takes connections.
fn ferro_standby(bin: &Path, primary: &Server, extra: &str) -> Server {
    let dir = PathBuf::from(format!("/tmp/fgst-{}-{}b", std::process::id(), next_tag()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let st = Command::new("cp")
        .arg("-R")
        .arg(primary.dir.join("data"))
        .arg(dir.join("data"))
        .status()
        .unwrap();
    assert!(st.success());
    let _ = std::fs::remove_dir_all(dir.join("data/pg_replslot"));
    std::fs::create_dir_all(dir.join("data/pg_replslot")).unwrap();
    std::fs::write(dir.join("data/standby.signal"), "").unwrap();
    let conf = dir.join("data/postgresql.conf");
    let mut c = std::fs::read_to_string(&conf).unwrap();
    c += &format!(
        "primary_conninfo = 'host={} port={} user=postgres application_name=standby1'\nwal_receiver_status_interval = 1\n{extra}",
        primary.dir.display(),
        primary.port
    );
    std::fs::write(&conf, c).unwrap();
    let mut s = Server {
        bin: bin.to_path_buf(),
        dir,
        port: free_port(),
        child: None,
    };
    s.child = Some(spawn_ours(&s));
    let deadline = Instant::now() + Duration::from_secs(60);
    while s.psql(&["-At", "-c", "select 1"]) != "1\n" {
        let log = std::fs::read_to_string(s.dir.join("ferro.log")).unwrap_or_default();
        assert!(Instant::now() < deadline, "standby did not start: {log}");
        std::thread::sleep(Duration::from_millis(50));
    }
    s
}

/// Run `q` on `s` until it prints `want` (60 s at most).
fn poll_until(s: &Server, q: &str, want: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let got = s.psql(&["-At", "-c", q]);
        if got == want {
            return;
        }
        let log = std::fs::read_to_string(s.dir.join("ferro.log")).unwrap_or_default();
        assert!(Instant::now() < deadline, "{q}: {got}\n{log}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// P9-4b: our standby of our primary: rows written on the primary show
/// up on the hot standby, which refuses writes like stock;
/// pg_stat_wal_receiver and pg_stat_replication report the stream, DDL
/// replays (new tables, catalogs reloaded); pg_promote() then ends
/// recovery on timeline 2 and the old standby takes writes.
#[test]
fn ferro_standby_streams_and_promotes() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    ours.psql(&[
        "-c",
        "select pg_create_physical_replication_slot('s1')",
        "-c",
        "create table r (a int primary key, b text)",
        "-c",
        "insert into r values (1, 'one')",
    ]);
    stop(&bin, &mut ours);
    let start_ours = |s: &mut Server| {
        let _ = std::fs::remove_file(s.socket());
        s.child = Some(spawn_ours(s));
        let deadline = Instant::now() + Duration::from_secs(60);
        while !s.socket().exists() {
            assert!(Instant::now() < deadline, "ferrogres did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let mut standby = ferro_standby(
        &bin,
        &ours,
        "primary_slot_name = 's1'\nhot_standby_feedback = on\n",
    );
    start_ours(&mut ours);
    ours.psql(&[
        "-c",
        "insert into r select g, g::text from generate_series(2, 1000) g",
        "-c",
        "create table t2 (x text)",
        "-c",
        "insert into t2 values ('replicated')",
    ]);
    poll_until(&standby, "select count(*), sum(a) from r", "1000|500500\n");
    poll_until(&standby, "select x from t2", "replicated\n");
    let got = standby.psql(&[
        "-At",
        "-c",
        "select pg_is_in_recovery(), pg_last_wal_receive_lsn() >= pg_last_wal_replay_lsn(), \
         pg_last_xact_replay_timestamp() is not null",
        "-c",
        "insert into r values (0)",
        "-c",
        "create table nope (a int)",
        "-c",
        "set transaction_read_only = off",
        "-c",
        "select status, sender_port > 0, slot_name, flushed_lsn is not null from pg_stat_wal_receiver",
        "-c",
        "select pg_get_wal_replay_pause_state()",
    ]);
    assert_eq!(
        got,
        "t|t|t\n\
         streaming|t|s1|t\n\
         not paused\n\
         ERROR:  cannot execute INSERT in a read-only transaction\n\
         ERROR:  cannot execute CREATE TABLE in a read-only transaction\n\
         ERROR:  cannot set transaction read-write mode during recovery\n"
    );
    poll_until(
        &ours,
        "select application_name, state, sent_lsn = replay_lsn from pg_stat_replication",
        "standby1|streaming|t\n",
    );
    poll_until(
        &ours,
        "select active, xmin is not null from pg_replication_slots",
        "t|t\n",
    );
    assert_eq!(
        ours.psql(&["-At", "-c", "select pg_promote()"]),
        "ERROR:  recovery is not in progress\nHINT:  Recovery control functions can only be executed during recovery.\n"
    );
    // promotion: timeline 2, writes work, the history file names the switch
    let got = standby.psql(&[
        "-At",
        "-c",
        "select pg_promote()",
        "-c",
        "select pg_is_in_recovery()",
        "-c",
        "insert into r values (1001, 'after')",
        "-c",
        "select count(*), max(a) from r",
        "-c",
        "select timeline_id from pg_control_checkpoint()",
    ]);
    assert_eq!(got, "t\nf\nINSERT 0 1\n1001|1001\n2\n");
    let hist = std::fs::read_to_string(standby.dir.join("data/pg_wal/00000002.history")).unwrap();
    assert!(
        hist.starts_with("1\t0/") && hist.ends_with("\tno recovery target specified\n"),
        "{hist}"
    );
    assert!(!standby.dir.join("data/standby.signal").exists());
    // the promoted server restarts as a primary on timeline 2
    stop(&bin, &mut standby);
    start_ours(&mut standby);
    assert_eq!(
        standby.psql(&[
            "-At",
            "-c",
            "select count(*), pg_is_in_recovery() from r",
            "-c",
            "select timeline_id from pg_control_checkpoint()",
        ]),
        "1001|f\n2\n"
    );
    let log = std::fs::read_to_string(standby.dir.join("ferro.log")).unwrap();
    for l in [
        "LOG:  entering standby mode",
        "LOG:  database system is ready to accept read-only connections",
        "LOG:  started streaming WAL from primary at 0/",
        "LOG:  selected new timeline ID: 2",
    ] {
        assert!(log.contains(l), "{l}\n{log}");
    }
}

/// The highest `pd_lsn` of any relation page in `data` (base/, global/,
/// pg_tblspc/: files named by a relfilenode).
fn max_page_lsn(data: &Path) -> u64 {
    let mut max = 0;
    let mut dirs = vec![
        data.join("base"),
        data.join("global"),
        data.join("pg_tblspc"),
    ];
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.starts_with(|c: char| c.is_ascii_digit()) {
                continue;
            }
            let b = std::fs::read(&p).unwrap_or_default();
            for page in b.as_chunks::<8192>().0 {
                let hi = u32::from_le_bytes(page[0..4].try_into().unwrap()) as u64;
                let lo = u32::from_le_bytes(page[4..8].try_into().unwrap()) as u64;
                max = max.max(hi << 32 | lo);
            }
        }
    }
    max
}

fn lsn_text(l: u64) -> String {
    format!("{:X}/{:08X}", l >> 32, l as u32)
}

/// P9-27: a standby whose replay evicts pages (a 16-frame pool under a
/// write-heavy primary), killed (-9) mid-stream: no page on its disk is
/// newer than pg_control's minRecoveryPoint (xlog.c
/// UpdateMinRecoveryPoint from FlushBuffer), so after a restart it takes
/// no connection before replaying past every page it wrote; it then
/// catches up with the primary, and promotion resets minRecoveryPoint.
#[test]
fn standby_min_recovery_point() {
    let Some(bin) = bindir() else {
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    ours.psql(&[
        "-c",
        "create table m (a int primary key, b text)",
        "-c",
        "select pg_create_physical_replication_slot('s1')",
    ]);
    stop(&bin, &mut ours);
    let mut standby = ferro_standby(
        &bin,
        &ours,
        "shared_buffers = 128kB\nprimary_slot_name = 's1'\n",
    );
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    let deadline = Instant::now() + Duration::from_secs(60);
    while ours.psql(&["-At", "-c", "select 1"]) != "1\n" {
        assert!(Instant::now() < deadline, "primary did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let data = standby.dir.join("data");
    let nanos = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos() as u64
    };
    let rounds = std::env::var("FERRO_MINRECOVERY_ROUNDS").map_or(3, |v| v.parse().unwrap());
    let mut n = 0;
    for round in 0..rounds {
        // the primary writes while the standby replays; the kill lands
        // somewhere in it
        let (dir, port, b) = (ours.dir.clone(), ours.port, ours.bin.clone());
        let from = n + 1;
        n += 15000;
        let writer = std::thread::spawn(move || {
            let s = Server {
                bin: b,
                dir,
                port,
                child: None,
            };
            let q = format!(
                "insert into m select g, repeat('x', 50) from generate_series({from}, {}) g; \
                 update m set b = 'y' where a % 7 = {}",
                from + 14999,
                round % 7
            );
            let out = s.psql(&["-c", &q]);
            // (not ours to stop or remove)
            std::mem::forget(s);
            out
        });
        std::thread::sleep(Duration::from_millis(300 + nanos() % 1500));
        let mut child = standby.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        let out = writer.join().unwrap();
        assert!(out.contains("\nUPDATE "), "{out}");
        let page = max_page_lsn(&data);
        let control = std::fs::read(data.join("global/pg_control")).unwrap();
        let min = u64::from_le_bytes(control[144..152].try_into().unwrap());
        assert!(
            page <= min,
            "round {round}: a page at {} on disk, minRecoveryPoint {}",
            lsn_text(page),
            lsn_text(min)
        );
        // restart: the first connection taken already sees every page's
        // WAL replayed
        let _ = std::fs::remove_file(standby.socket());
        standby.child = Some(spawn_ours(&standby));
        let q = format!(
            "select pg_last_wal_replay_lsn() >= '{}'::pg_lsn",
            lsn_text(page)
        );
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let got = standby.psql(&["-At", "-c", &q]);
            if !got.starts_with("psql: error") {
                assert_eq!(got, "t\n", "round {round}");
                break;
            }
            assert!(Instant::now() < deadline, "standby did not start: {got}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let q = "select count(*), sum(a), count(*) filter (where b = 'y') from m";
    let want = ours.psql(&["-At", "-c", q]);
    poll_until(&standby, q, &want);
    let got = standby.psql(&[
        "-At",
        "-c",
        "select min_recovery_end_lsn > '0/0' from pg_control_recovery()",
        "-c",
        "select pg_promote()",
        "-c",
        "select min_recovery_end_lsn, min_recovery_end_timeline from pg_control_recovery()",
    ]);
    assert_eq!(got, "t\nt\n0/00000000|0\n");
}

/// P9-27: unlogged tables have no data on a standby: SELECT and COPY TO
/// fail like stock's (plancat.c get_relation_info, copyto.c BeginCopyTo,
/// recovery/001), permanent partitioned tables still copy.
#[test]
fn standby_unlogged_relations() {
    let Some(bin) = bindir() else {
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    ours.psql(&[
        "-c",
        "create unlogged table ultab (a int)",
        "-c",
        "create table ulpart (a int) partition by range (a)",
        "-c",
        "create unlogged table ulpart_1 partition of ulpart for values from (0) to (10)",
        "-c",
        "create table lpart (a int) partition by range (a)",
        "-c",
        "create table lpart_1 partition of lpart for values from (0) to (10)",
        "-c",
        "insert into lpart values (1)",
        "-c",
        "create view ulview as select * from ultab",
    ]);
    stop(&bin, &mut ours);
    let standby = ferro_standby(&bin, &ours, "");
    let got = standby.psql(&[
        "-At",
        "-c",
        "copy ultab to stdout",
        "-c",
        "copy ulpart to stdout",
        "-c",
        "copy lpart to stdout",
        "-c",
        "select * from ultab",
        "-c",
        "select count(*) from ulview",
        "-c",
        "select * from lpart",
        "-c",
        "select pg_is_in_recovery()",
    ]);
    assert_eq!(
        got,
        "1\n1\nt\n\
         ERROR:  cannot access temporary or unlogged relations during recovery\n\
         ERROR:  cannot access temporary or unlogged relations during recovery\n\
         DETAIL:  Partition \"ulpart_1\" is an unlogged table in partitioned table \"ulpart\".\n\
         ERROR:  cannot access temporary or unlogged relations during recovery\n\
         ERROR:  cannot access temporary or unlogged relations during recovery\n"
    );
}

/// P9-27: synchronous replication (syncrep.c): with
/// synchronous_standby_names naming a standby that isn't there, a commit
/// waits (its row invisible to others) until the standby connects; a
/// cancel ends the wait with stock's WARNING, the commit standing;
/// pg_stat_replication's sync_priority / sync_state follow FIRST / ANY /
/// plain lists and '*' across reloads; the check hook's errors match
/// stock's.
#[test]
fn sync_rep_commit_waits() {
    let Some(bin) = bindir() else {
        return;
    };
    let tag = next_tag();
    let stock = Server::start(&bin, true, tag);
    let mut ours = Server::start(&bin, false, tag);
    let bad = [
        "ALTER SYSTEM SET synchronous_standby_names = '0 (s1)'",
        "ALTER SYSTEM SET synchronous_standby_names = 'FIRST (s1)'",
        "ALTER SYSTEM SET synchronous_standby_names = '2 (s1'",
        "ALTER SYSTEM SET synchronous_standby_names = 's1; s2'",
        "ALTER SYSTEM SET synchronous_standby_names = 'ANY 2 (s1, \"s 2\", *)'",
        "ALTER SYSTEM RESET synchronous_standby_names",
    ];
    for q in bad {
        assert_eq!(ours.psql(&["-c", q]), stock.psql(&["-c", q]), "{q}");
    }
    drop(stock);
    ours.psql(&["-c", "create table s (a int)"]);
    stop(&bin, &mut ours);
    let mut standby = ferro_standby(&bin, &ours, "");
    stop(&bin, &mut standby);
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    let deadline = Instant::now() + Duration::from_secs(60);
    while ours.psql(&["-At", "-c", "select 1"]) != "1\n" {
        assert!(Instant::now() < deadline, "primary did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let set = |v: &str| {
        let q = format!("alter system set synchronous_standby_names = '{v}'");
        assert_eq!(
            ours.psql(&["-At", "-c", &q, "-c", "select pg_reload_conf()"]),
            "ALTER SYSTEM\nt\n"
        );
    };
    set("standby1");
    // a commit in the background: it waits for the standby
    let insert = |n: i32| {
        let (dir, port, b) = (ours.dir.clone(), ours.port, ours.bin.clone());
        std::thread::spawn(move || {
            let s = Server {
                bin: b,
                dir,
                port,
                child: None,
            };
            let out = s.psql(&["-c", &format!("insert into s values ({n})")]);
            // (not ours to stop or remove)
            std::mem::forget(s);
            out
        })
    };
    let w = insert(1);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!w.is_finished());
    assert_eq!(ours.psql(&["-At", "-c", "select count(*) from s"]), "0\n");
    // the standby connects: the commit goes through
    let _ = std::fs::remove_file(standby.socket());
    standby.child = Some(spawn_ours(&standby));
    assert_eq!(w.join().unwrap(), "INSERT 0 1\n");
    assert_eq!(ours.psql(&["-At", "-c", "select count(*) from s"]), "1\n");
    let q = "select application_name, sync_priority, sync_state from pg_stat_replication";
    poll_until(&ours, q, "standby1|1|sync\n");
    for (v, want) in [
        ("ANY 1 (other, standby1)", "standby1|1|quorum\n"),
        ("FIRST 2 (other, STANDBY1)", "standby1|2|sync\n"),
        ("other, *", "standby1|2|sync\n"),
        ("other", "standby1|0|async\n"),
        ("*", "standby1|1|sync\n"),
    ] {
        set(v);
        poll_until(&ours, q, want);
    }
    // remote_write / remote_apply commits go through with the standby there
    let got = ours.psql(&[
        "-At",
        "-c",
        "set synchronous_commit = remote_write",
        "-c",
        "insert into s values (2)",
        "-c",
        "set synchronous_commit = remote_apply",
        "-c",
        "insert into s values (3)",
    ]);
    assert_eq!(got, "SET\nINSERT 0 1\nSET\nINSERT 0 1\n");
    poll_until(&standby, "select count(*) from s", "3\n");
    // no standby: a cancel ends the wait, the commit stands
    stop(&bin, &mut standby);
    let w = insert(4);
    let pid_q = "select pid from pg_stat_activity where query = 'insert into s values (4)'";
    poll_until(&ours, &format!("select count(*) from ({pid_q}) p"), "1\n");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        ours.psql(&[
            "-At",
            "-c",
            &format!("select pg_cancel_backend(pid) from ({pid_q}) p")
        ]),
        "t\n"
    );
    assert_eq!(
        w.join().unwrap(),
        "INSERT 0 1\n\
         WARNING:  canceling wait for synchronous replication due to user request\n\
         DETAIL:  The transaction has already committed locally, but might not have been replicated to the standby.\n"
    );
    assert_eq!(ours.psql(&["-At", "-c", "select count(*) from s"]), "4\n");
    // synchronous_commit = local doesn't wait; emptying the setting
    // releases the waiters
    assert_eq!(
        ours.psql(&[
            "-At",
            "-c",
            "set synchronous_commit = local",
            "-c",
            "insert into s values (5)"
        ]),
        "SET\nINSERT 0 1\n"
    );
    let w = insert(6);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!w.is_finished());
    set("");
    assert_eq!(w.join().unwrap(), "INSERT 0 1\n");
}

/// `s.psql(args)` on another thread (the server isn't its to stop).
fn psql_bg(s: &Server, args: &[&str]) -> std::thread::JoinHandle<String> {
    let s = Server {
        bin: s.bin.clone(),
        dir: s.dir.clone(),
        port: s.port,
        child: None,
    };
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    std::thread::spawn(move || {
        let a: Vec<&str> = args.iter().map(|a| a.as_str()).collect();
        let out = s.psql(&a);
        std::mem::forget(s);
        out
    })
}

/// P9-33: with the synchronous standby away, a DDL commit waits before
/// anyone else sees it, like stock: session B still runs queries and its
/// own DDL (which waits for the standby too, not for A), and sees neither
/// table; a cancel ends A's wait with stock's WARNING and then its table
/// shows; emptying synchronous_standby_names releases B.
#[test]
fn sync_rep_ddl_waits_before_visible() {
    let Some(bin) = bindir() else {
        return;
    };
    let tag = next_tag();
    let run = |s: &Server| {
        let set = |v: &str| {
            let q = format!("alter system set synchronous_standby_names = '{v}'");
            s.psql(&["-At", "-c", &q, "-c", "select pg_reload_conf()"])
        };
        let tables = "select string_agg(relname, ',' order by relname) from pg_class \
                      where relname in ('a1', 'b1')";
        let waiting = |q: &str| {
            poll_until(
                s,
                &format!("select count(*) from pg_stat_activity where query = '{q}'"),
                "1\n",
            );
            std::thread::sleep(Duration::from_millis(500));
        };
        let mut out = set("standby1");
        let a = psql_bg(s, &["-c", "create table a1 (x int)"]);
        waiting("create table a1 (x int)");
        out += &s.psql(&[
            "-c",
            tables,
            "-c",
            "select * from a1",
            "-c",
            "select 1 as b",
        ]);
        let b = psql_bg(s, &["-c", "create table b1 (x int)"]);
        waiting("create table b1 (x int)");
        assert!(!a.is_finished() && !b.is_finished());
        out += &s.psql(&["-c", tables]);
        out += &s.psql(&[
            "-At",
            "-c",
            "select pg_cancel_backend(pid) from pg_stat_activity \
             where query = 'create table a1 (x int)'",
        ]);
        out += &a.join().unwrap();
        out += &s.psql(&["-c", tables, "-c", "select count(*) from a1"]);
        assert!(!b.is_finished());
        out += &set("");
        out += &b.join().unwrap();
        out += &s.psql(&["-c", tables]);
        out
    };
    let stock = Server::start(&bin, true, tag);
    let want = run(&stock);
    drop(stock);
    let ours = Server::start(&bin, false, tag);
    let got = run(&ours);
    assert!(want.contains("canceling wait"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P9-33 (P9-6c's deadlock): a logical subscriber as the synchronous
/// standby; DDL and DML on the publisher wait for it and go through (the
/// walsender decodes a DDL commit that waits for it before others see it).
#[test]
fn sync_rep_logical_subscriber_ddl() {
    let Some(bin) = bindir() else {
        return;
    };
    let run = |publ: &Server, sub: &Server| {
        let mut out = publ.psql(&[
            "-c",
            "create table t (id int primary key, v text)",
            "-c",
            "create publication p for table t",
        ]);
        out += &sub.psql(&[
            "-c",
            "create table t (id int primary key, v text, w int)",
            "-c",
            &format!(
                "create subscription s connection 'host={} port={} user=postgres dbname=postgres' publication p",
                publ.dir.display(),
                publ.port
            ),
        ]);
        poll_until(
            sub,
            "select count(*) from pg_subscription_rel where srsubstate <> 'r'",
            "0\n",
        );
        out += &publ.psql(&[
            "-At",
            "-c",
            "alter system set synchronous_standby_names = 's'",
            "-c",
            "select pg_reload_conf()",
        ]);
        let q = "select sync_state from pg_stat_replication where application_name = 's'";
        poll_until(publ, q, "sync\n");
        let w = psql_bg(
            publ,
            &[
                "-c",
                "create table u (x int)",
                "-c",
                "alter table t add column w int",
                "-c",
                "insert into t values (1, 'one', 1)",
                "-c",
                "begin; create table u2 (x int); insert into t values (2, 'two', 2); commit",
                "-c",
                "drop table u, u2",
            ],
        );
        let deadline = Instant::now() + Duration::from_secs(60);
        while !w.is_finished() {
            let log = std::fs::read_to_string(publ.dir.join("ferro.log")).unwrap_or_default();
            assert!(Instant::now() < deadline, "publisher stuck\n{log}");
            std::thread::sleep(Duration::from_millis(100));
        }
        out += &w.join().unwrap();
        poll_until(sub, "select count(*) from t", "2\n");
        out += &sub.psql(&[
            "-c",
            "select * from t order by id",
            "-c",
            "drop subscription s",
        ]);
        out
    };
    let (sp, ss) = logical_pair(&bin, true, true);
    let want = run(&sp, &ss);
    drop((sp, ss));
    let (op, os) = logical_pair(&bin, false, false);
    let got = run(&op, &os);
    assert!(want.contains(" 2 | two | 2"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P9-4c: cascading replication (recovery/004's scenario): primary ->
/// standby 1 -> standby 2 streams rows, standby 1's pg_stat_replication
/// follows standby 2; then the primary stops, standby 1 is promoted and
/// standby 2 follows it to timeline 2 with the same walreceiver; standby
/// 1 archives its old timeline's last segment as `.partial`.
#[test]
fn ferro_standby_cascades_and_follows_timeline() {
    let Some(bin) = bindir() else {
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    ours.psql(&["-c", "create table c (a int)"]);
    stop(&bin, &mut ours);
    let s1 = ferro_standby(&bin, &ours, "archive_mode = on\narchive_command = 'true'\n");
    let s2 = ferro_standby(
        &bin,
        &ours,
        &format!(
            "primary_conninfo = 'host={} port={} user=postgres application_name=standby2'\n",
            s1.dir.display(),
            s1.port
        ),
    );
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    poll_until(&ours, "select 1", "1\n");
    ours.psql(&["-c", "insert into c select generate_series(1, 1000)"]);
    poll_until(&s2, "select count(*) from c", "1000\n");
    poll_until(
        &s1,
        "select application_name, state, sent_lsn = pg_last_wal_replay_lsn() from pg_stat_replication",
        "standby2|streaming|t\n",
    );
    let identify = s1.psql(&[
        "-At",
        "-d",
        "dbname=replication replication=true",
        "-c",
        "IDENTIFY_SYSTEM",
    ]);
    assert!(identify.contains("|1|0/"), "{identify}");
    let pid = s2.psql(&["-At", "-c", "select pid from pg_stat_wal_receiver"]);
    // the primary goes, standby 1 is promoted: standby 2 follows
    stop(&bin, &mut ours);
    assert_eq!(s1.psql(&["-At", "-c", "select pg_promote()"]), "t\n");
    s1.psql(&["-c", "insert into c select generate_series(1001, 2000)"]);
    poll_until(&s2, "select count(*) from c", "2000\n");
    poll_until(
        &s2,
        "select received_tli, status from pg_stat_wal_receiver",
        "2|streaming\n",
    );
    assert_eq!(
        s2.psql(&["-At", "-c", "select pid from pg_stat_wal_receiver"]),
        pid
    );
    assert!(s2.dir.join("data/pg_wal/00000002.history").exists());
    // standby 1 renamed its old timeline's last segment .partial and
    // archived it so
    let partial: Vec<_> = std::fs::read_dir(s1.dir.join("data/pg_wal"))
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("00000001") && n.ends_with(".partial"))
        .collect();
    assert_eq!(partial.len(), 1, "{partial:?}");
    poll_until(
        &s1,
        "select last_archived_wal like '%.partial' or exists (select from pg_ls_archive_statusdir() where name like '%.partial.done') from pg_stat_archiver",
        "t\n",
    );
    let log = std::fs::read_to_string(s2.dir.join("ferro.log")).unwrap();
    for l in [
        "LOG:  replication terminated by primary server",
        "DETAIL:  End of WAL reached on timeline 1 at 0/",
        "LOG:  fetching timeline history file for timeline 2 from primary server",
        "LOG:  new target timeline is 2",
        "LOG:  restarted WAL streaming at 0/",
    ] {
        assert!(log.contains(l), "{l}\n{log}");
    }
}

/// P9-26: WAIT FOR LSN on a primary is stock's (errors, options), and on
/// our standby it waits for replay, times out, honours statement_timeout
/// and ends with an error at promotion.
#[test]
fn wait_for_lsn() {
    difftest_file("wait_for_lsn.sql", include_str!("sql/wait_for_lsn.sql"), 20);
    let Some(bin) = bindir() else {
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    ours.psql(&["-c", "create table w (a int)"]);
    stop(&bin, &mut ours);
    let mut standby = ferro_standby(&bin, &ours, "");
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ours.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    poll_until(
        &standby,
        "select status from pg_stat_wal_receiver",
        "streaming\n",
    );
    let insert = |s: &Server| {
        s.psql(&[
            "-At",
            "-c",
            "insert into w values (1)",
            "-c",
            "select pg_current_wal_lsn()",
        ])
        .lines()
        .last()
        .unwrap()
        .to_string()
    };
    let l = insert(&ours);
    for mode in ["standby_replay", "standby_write", "standby_flush"] {
        let q = format!("WAIT FOR LSN '{l}' WITH (mode '{mode}', timeout '30s')");
        assert_eq!(standby.psql(&["-At", "-c", &q]), "success\n", "{mode}");
    }
    assert_eq!(
        standby.psql(&["-At", "-c", "select count(*) from w"]),
        "1\n"
    );
    // a paused replay can't reach a newer position: timeout, both ways
    standby.psql(&["-c", "select pg_wal_replay_pause()"]);
    let l2 = insert(&ours);
    let got = standby.psql(&[
        "-At",
        "-c",
        &format!("WAIT FOR LSN '{l2}' WITH (timeout 300, no_throw)"),
        "-c",
        &format!("WAIT FOR LSN '{l2}' WITH (timeout 300)"),
        "-c",
        "set statement_timeout = 300",
        "-c",
        "WAIT FOR LSN 'FFFFFFFF/0'",
    ]);
    let want = format!(
        "ERROR:  timed out while waiting for target LSN {} to be replayed; current standby_replay LSN 0/",
        fmt_lsn(&l2)
    );
    assert!(got.starts_with("timeout\n"), "{got}");
    assert!(got.contains(&want), "{got}");
    assert!(
        got.ends_with("ERROR:  canceling statement due to statement timeout\n"),
        "{got}"
    );
    // resumed, a waiting session wakes when replay gets there
    let waited = std::thread::scope(|sc| {
        let h = sc.spawn(|| {
            standby.psql(&[
                "-At",
                "-c",
                &format!("WAIT FOR LSN '{l2}' WITH (timeout '30s')"),
            ])
        });
        std::thread::sleep(Duration::from_millis(500));
        standby.psql(&["-c", "select pg_wal_replay_resume()"]);
        h.join().unwrap()
    });
    assert_eq!(waited, "success\n");
    // promotion ends the wait with an error, then it is "not in recovery"
    let got = std::thread::scope(|sc| {
        let h = sc.spawn(|| standby.psql(&["-At", "-c", "WAIT FOR LSN 'FFFFFFFF/0'"]));
        std::thread::sleep(Duration::from_millis(500));
        standby.psql(&["-c", "select pg_promote()"]);
        h.join().unwrap()
    });
    assert!(
        got.starts_with("ERROR:  recovery is not in progress\nDETAIL:  Recovery ended before target LSN FFFFFFFF/00000000 was replayed; last standby_replay LSN 0/"),
        "{got}"
    );
    assert_eq!(
        standby.psql(&[
            "-At",
            "-c",
            "WAIT FOR LSN 'FFFFFFFF/0' WITH (no_throw)",
            "-c",
            "WAIT FOR LSN '0/1'",
        ]),
        "not in recovery\nsuccess\n"
    );
    stop(&bin, &mut standby);
    stop(&bin, &mut ours);
}

/// `X/Y` as WAIT FOR LSN prints it: `%X/%08X`.
fn fmt_lsn(l: &str) -> String {
    let (a, b) = l.split_once('/').unwrap();
    format!("{a}/{b:0>8}")
}

/// P9-5a: stock pg_basebackup of our primary (BASE_BACKUP): plain with
/// streamed WAL and -R, and tar with fetched WAL and SHA256 manifest
/// checksums, both pass pg_verifybackup; the plain one starts (as ours)
/// from its backup_label as a standby that streams and serves new rows.
#[test]
fn base_backup_standby() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    ours.psql(&[
        "-c",
        "create table r (a int)",
        "-c",
        "insert into r select generate_series(1, 100)",
    ]);
    let dir = PathBuf::from(format!("/tmp/fgst-{}-{}b", std::process::id(), next_tag()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let run = |prog: &str, args: &[&str]| {
        let out = Command::new(bin.join(prog)).args(args).output().unwrap();
        let s = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{prog}: {s}");
        s
    };
    let (host, port) = (ours.dir.display().to_string(), ours.port.to_string());
    let data = dir.join("data").display().to_string();
    let conn = ["-h", &host, "-p", &port, "-U", "postgres"];
    run(
        "pg_basebackup",
        &[
            &conn[..],
            &["-D", &data, "-X", "stream", "-R", "-c", "fast", "-P"],
        ]
        .concat(),
    );
    assert_eq!(
        run("pg_verifybackup", &[&data]),
        "backup successfully verified\n"
    );
    let tar = dir.join("tar").display().to_string();
    run(
        "pg_basebackup",
        &[
            &conn[..],
            &[
                "-D",
                &tar,
                "-Ft",
                "-X",
                "fetch",
                "--manifest-checksums=SHA256",
            ],
        ]
        .concat(),
    );
    assert_eq!(
        run("pg_verifybackup", &["-n", &tar]),
        "backup successfully verified\n"
    );
    let auto = std::fs::read_to_string(dir.join("data/postgresql.auto.conf")).unwrap();
    assert!(auto.contains("primary_conninfo = '"), "{auto}");
    assert!(dir.join("data/standby.signal").exists());
    let mut standby = Server {
        bin: bin.clone(),
        dir,
        port: free_port(),
        child: None,
    };
    standby.child = Some(spawn_ours(&standby));
    let deadline = Instant::now() + Duration::from_secs(60);
    while standby.psql(&["-At", "-c", "select 1"]) != "1\n" {
        let log = std::fs::read_to_string(standby.dir.join("ferro.log")).unwrap_or_default();
        assert!(Instant::now() < deadline, "standby did not start: {log}");
        std::thread::sleep(Duration::from_millis(50));
    }
    ours.psql(&["-c", "insert into r select generate_series(101, 200)"]);
    poll_until(&standby, "select count(*), sum(a) from r", "200|20100\n");
    assert_eq!(
        standby.psql(&[
            "-At",
            "-c",
            "select pg_is_in_recovery(), status from pg_stat_wal_receiver"
        ]),
        "t|streaming\n"
    );
    let log = std::fs::read_to_string(standby.dir.join("ferro.log")).unwrap();
    for l in [
        "LOG:  starting backup recovery with redo LSN 0/",
        "LOG:  entering standby mode",
        "LOG:  completed backup recovery with redo LSN 0/",
        "LOG:  consistent recovery state reached at 0/",
    ] {
        assert!(log.contains(l), "{l}\n{log}");
    }
    assert!(standby.dir.join("data/backup_label.old").exists());
    assert!(!standby.dir.join("data/backup_label").exists());
}

/// P9-4c: stock pg_basebackup of our standby (BACKUP FROM: standby, the
/// end from its pg_control, WAL streamed by a cascading walsender) starts
/// as our standby cascading from it, consistent at the backup's end; a
/// -X none backup of it starts too, its WAL coming from the stream; and a
/// stock standby cascades from ours.
#[test]
fn base_backup_from_standby() {
    let Some(bin) = bindir() else {
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    ours.psql(&["-c", "create table r (a int)"]);
    stop(&bin, &mut ours);
    let s1 = ferro_standby(&bin, &ours, "");
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    poll_until(&ours, "select 1", "1\n");
    ours.psql(&["-c", "insert into r select generate_series(1, 100)"]);
    poll_until(&s1, "select count(*) from r", "100\n");
    let run = |prog: &str, args: &[&str]| {
        let out = Command::new(bin.join(prog)).args(args).output().unwrap();
        let s = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{prog}: {s}");
        s
    };
    let (host, port) = (s1.dir.display().to_string(), s1.port.to_string());
    let conn = ["-h", &host, "-p", &port, "-U", "postgres"];
    let mut nodes = Vec::new();
    // the last one is a stock standby
    for (wal, stock) in [("stream", false), ("none", false), ("stream", true)] {
        let dir = PathBuf::from(format!("/tmp/fgst-{}-{}b", std::process::id(), next_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let data = dir.join("data").display().to_string();
        run(
            "pg_basebackup",
            &[&conn[..], &["-D", &data, "-X", wal, "-R", "-c", "fast"]].concat(),
        );
        let label = std::fs::read_to_string(dir.join("data/backup_label")).unwrap();
        assert!(label.contains("BACKUP FROM: standby\n"), "{label}");
        if wal == "stream" {
            assert_eq!(
                run("pg_verifybackup", &[&data]),
                "backup successfully verified\n"
            );
        }
        let mut n = Server {
            bin: bin.clone(),
            dir,
            port: free_port(),
            child: None,
        };
        if stock {
            restart(&bin, &mut n, true);
        } else {
            n.child = Some(spawn_ours(&n));
        }
        poll_until(&n, "select count(*) from r", "100\n");
        nodes.push(n);
    }
    ours.psql(&["-c", "insert into r select generate_series(101, 200)"]);
    for n in &nodes {
        poll_until(n, "select count(*), sum(a) from r", "200|20100\n");
        if n.child.is_none() {
            continue;
        }
        let log = std::fs::read_to_string(n.dir.join("ferro.log")).unwrap();
        for l in [
            "LOG:  starting backup recovery with redo LSN 0/",
            "LOG:  completed backup recovery with redo LSN 0/",
            "LOG:  consistent recovery state reached at 0/",
        ] {
            assert!(log.contains(l), "{l}\n{log}");
        }
        // consistent at the backup's end, not later
        let after = |p: &str| {
            log.split(p)
                .nth(1)
                .and_then(|r| r.split_whitespace().next())
        };
        assert_eq!(
            after("and end LSN "),
            after("consistent recovery state reached at "),
            "{log}"
        );
    }
}

/// P9-5a: the low-level API: pg_backup_start/pg_backup_stop in one
/// session around a copy of the running folder; the copy with the
/// returned backup_label and the WAL up to the backup's end starts and
/// has every row; one without the WAL past pg_backup_stop stops with
/// stock's FATAL; a session that leaves mid-backup gets stock's WARNING.
#[test]
fn low_level_backup() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    // again, logging to ferro.log
    stop(&bin, &mut ours);
    ours.child = Some(spawn_ours(&ours));
    poll_until(&ours, "select 1", "1\n");
    let tag = next_tag();
    let copy = |n: u8| PathBuf::from(format!("/tmp/fgst-{}-{tag}{}", std::process::id(), n));
    let (c1, c2) = (copy(1), copy(2));
    for c in [&c1, &c2] {
        let _ = std::fs::remove_dir_all(c);
        std::fs::create_dir_all(c).unwrap();
    }
    let src = ours.dir.join("data").display().to_string();
    let label = c1.join("label").display().to_string();
    let got = ours.psql(&[
        "-At",
        "-c",
        "create table r (a int)",
        "-c",
        "insert into r select generate_series(1, 100)",
        "-c",
        "select pg_backup_stop()",
        "-c",
        "select pg_backup_start('low', true) > '0/0'",
        "-c",
        "select pg_backup_start('again')",
        "-c",
        "insert into r select generate_series(101, 200)",
        "-c",
        &format!("\\! cp -R {src} {}/data", c1.display()),
        "-c",
        &format!("\\! cp -R {src} {}/data", c2.display()),
        "-c",
        "insert into r select generate_series(201, 300)",
        "-c",
        &format!("\\o {label}"),
        "-c",
        "select labelfile from pg_backup_stop()",
        "-c",
        "\\o",
        "-c",
        "select pg_backup_stop(false)",
    ]);
    assert_eq!(
        got,
        "CREATE TABLE\n\
         INSERT 0 100\n\
         t\n\
         INSERT 0 100\n\
         INSERT 0 100\n\
         ERROR:  backup is not in progress\n\
         HINT:  Did you call pg_backup_start()?\n\
         ERROR:  a backup is already in progress in this session\n\
         NOTICE:  WAL archiving is not enabled; you must ensure that all required WAL segments are copied through other means to complete the backup\n\
         ERROR:  backup is not in progress\n\
         HINT:  Did you call pg_backup_start()?\n"
    );
    let text = std::fs::read_to_string(&label).unwrap();
    assert!(text.starts_with("START WAL LOCATION: 0/"), "{text}");
    assert!(
        text.contains("\nBACKUP METHOD: streamed\nBACKUP FROM: primary\nSTART TIME: ")
            && text.contains("\nLABEL: low\nSTART TIMELINE: 1\n"),
        "{text}"
    );
    for c in [&c1, &c2] {
        std::fs::write(
            c.join("data/backup_label"),
            text.trim_end().to_string() + "\n",
        )
        .unwrap();
        let _ = std::fs::remove_file(c.join("data/postmaster.pid"));
    }
    // c1 gets the WAL written since its copy (the backup's end included)
    for e in std::fs::read_dir(ours.dir.join("data/pg_wal")).unwrap() {
        let e = e.unwrap();
        if e.file_name().to_string_lossy().starts_with('0') {
            std::fs::copy(e.path(), c1.join("data/pg_wal").join(e.file_name())).unwrap();
        }
    }
    let mut s1 = Server {
        bin: bin.clone(),
        dir: c1,
        port: free_port(),
        child: None,
    };
    s1.child = Some(spawn_ours(&s1));
    poll_until(&s1, "select count(*), sum(a) from r", "300|45150\n");
    let log = std::fs::read_to_string(s1.dir.join("ferro.log")).unwrap();
    assert!(
        log.contains("LOG:  completed backup recovery with redo LSN 0/"),
        "{log}"
    );
    // c2 lacks the end of the backup
    let s2 = Server {
        bin: bin.clone(),
        dir: c2,
        port: free_port(),
        child: None,
    };
    let st = spawn_ours(&s2).wait().unwrap();
    assert!(!st.success());
    let log = std::fs::read_to_string(s2.dir.join("ferro.log")).unwrap();
    assert!(
        log.contains("FATAL:  WAL ends before end of online backup\n")
            && log.contains(
                "HINT:  All WAL generated while online backup was taken must be available at recovery.\n"
            ),
        "{log}"
    );
    // a session leaving mid-backup
    assert_eq!(
        ours.psql(&["-At", "-c", "select pg_backup_start('left') > '0/0'"]),
        "t\n"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let log = std::fs::read_to_string(ours.dir.join("ferro.log")).unwrap();
        if log.contains(
            "WARNING:  aborting backup due to backend exiting before pg_backup_stop was called",
        ) {
            break;
        }
        assert!(Instant::now() < deadline, "{log}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// P9-5b: point-in-time recovery from a cold copy of our primary and its
/// WAL archive (restore_command), to a restore point, an xid (inclusive
/// and not), a time and an LSN (inclusive and not), with the promote,
/// pause (resume promotes) and shutdown actions; rows, the new timeline's
/// history file and stock's log lines; a target never reached is FATAL.
#[test]
fn pitr_recovery_targets() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    stop(&bin, &mut ours);
    let arch = ours.dir.join("arch");
    std::fs::create_dir(&arch).unwrap();
    let conf = ours.dir.join("data/postgresql.conf");
    let mut c = std::fs::read_to_string(&conf).unwrap();
    c += &format!(
        "archive_mode = on\narchive_command = 'cp %p \"{}/%f\"'\n",
        arch.display()
    );
    std::fs::write(&conf, c).unwrap();
    ours.child = Some(spawn_ours(&ours));
    poll_until(&ours, "select 1", "1\n");
    ours.psql(&[
        "-c",
        "create table r (a int)",
        "-c",
        "insert into r select generate_series(1, 100)",
    ]);
    // the base backup: a copy of the cleanly stopped folder
    stop(&bin, &mut ours);
    let base = ours.dir.join("base");
    let st = Command::new("cp")
        .arg("-R")
        .arg(ours.dir.join("data"))
        .arg(&base)
        .status()
        .unwrap();
    assert!(st.success());
    ours.child = Some(spawn_ours(&ours));
    poll_until(&ours, "select 1", "1\n");
    let q = |sql: &[&str]| {
        let mut a = vec!["-At"];
        for s in sql {
            a.extend(["-c", s]);
        }
        ours.psql(&a)
    };
    let xid = q(&[
        "begin",
        "insert into r select generate_series(101, 200)",
        "select pg_current_xact_id()",
        "commit",
    ]);
    let xid = xid.lines().nth(2).unwrap().to_string();
    let time = q(&[
        "insert into r select generate_series(201, 300)",
        "select now()",
    ]);
    let time = time.lines().nth(1).unwrap().to_string();
    let rp = q(&[
        "insert into r select generate_series(301, 400)",
        "select pg_create_restore_point('rp1') > '0/0'",
        "insert into r select generate_series(401, 450)",
        "select pg_create_restore_point('rp1') > '0/0'",
    ]);
    assert_eq!(rp, "INSERT 0 100\nt\nINSERT 0 50\nt\n");
    let lsn = q(&[
        "insert into r select generate_series(451, 500)",
        "begin",
        "insert into r select generate_series(501, 600)",
        "select pg_current_wal_lsn()",
        "commit",
    ]);
    let lsn = lsn.lines().nth(3).unwrap().to_string();
    let seg = q(&[
        "insert into r select generate_series(601, 700)",
        "select pg_walfile_name(pg_switch_wal())",
    ]);
    let seg = seg.lines().nth(1).unwrap().to_string();
    poll_until(
        &ours,
        &format!("select last_archived_wal >= '{seg}' from pg_stat_archiver"),
        "t\n",
    );
    let log = std::fs::read_to_string(ours.dir.join("ferro.log")).unwrap();
    assert!(
        log.contains("LOG:  restore point \"rp1\" created at 0/"),
        "{log}"
    );
    stop(&bin, &mut ours);

    // a recovery of the base backup with `settings`; standby.signal or
    // recovery.signal
    let pitr = |settings: &str, standby: bool| {
        let dir = PathBuf::from(format!("/tmp/fgst-{}-{}p", std::process::id(), next_tag()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let st = Command::new("cp")
            .arg("-R")
            .arg(&base)
            .arg(dir.join("data"))
            .status()
            .unwrap();
        assert!(st.success());
        let signal = if standby {
            "standby.signal"
        } else {
            "recovery.signal"
        };
        std::fs::write(dir.join("data").join(signal), "").unwrap();
        let conf = dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += &format!(
            "archive_mode = off\nrestore_command = 'cp \"{}/%f\" %p'\n{settings}\n",
            arch.display()
        );
        std::fs::write(&conf, c).unwrap();
        let mut s = Server {
            bin: bin.clone(),
            dir,
            port: free_port(),
            child: None,
        };
        s.child = Some(spawn_ours(&s));
        s
    };
    let log_of = |s: &Server| std::fs::read_to_string(s.dir.join("ferro.log")).unwrap_or_default();
    let history = |s: &Server| {
        std::fs::read_to_string(s.dir.join("data/pg_wal/00000002.history")).unwrap_or_default()
    };
    let promoted = |s: &Server, rows: &str| {
        poll_until(s, "select pg_is_in_recovery()", "f\n");
        assert_eq!(s.psql(&["-At", "-c", "select count(*) from r"]), rows);
    };
    // a restore point (the first of the name), promote
    let mut s = pitr(
        "recovery_target_name = 'rp1'\nrecovery_target_action = 'promote'",
        false,
    );
    promoted(&s, "400\n");
    let h = history(&s);
    assert!(
        h.starts_with("1\t0/") && h.ends_with("\tat restore point \"rp1\"\n"),
        "{h}"
    );
    let log = log_of(&s);
    for l in [
        "LOG:  starting point-in-time recovery to \"rp1\"\n",
        "LOG:  recovery stopping at restore point \"rp1\", time 20",
        "LOG:  selected new timeline ID: 2\n",
        "LOG:  archive recovery complete\n",
    ] {
        assert!(log.contains(l), "{l}\n{log}");
    }
    stop(&bin, &mut s);
    // an xid, not inclusive, pause: a hot standby paused at the end; resume promotes
    let mut s = pitr(
        &format!("recovery_target_xid = '{xid}'\nrecovery_target_inclusive = off"),
        true,
    );
    poll_until(&s, "select pg_get_wal_replay_pause_state()", "paused\n");
    assert_eq!(
        s.psql(&[
            "-At",
            "-c",
            "select count(*) from r",
            "-c",
            "select pg_create_restore_point('x')",
        ]),
        "100\nERROR:  recovery is in progress\nHINT:  WAL control functions cannot be executed during recovery.\n"
    );
    let log = log_of(&s);
    for l in [
        "LOG:  entering standby mode\n".to_string(),
        format!("LOG:  recovery stopping before commit of transaction {xid}, time 20"),
        "LOG:  pausing at the end of recovery\n".into(),
        "HINT:  Execute pg_wal_replay_resume() to promote.\n".into(),
    ] {
        assert!(log.contains(&l), "{l}\n{log}");
    }
    s.psql(&["-c", "select pg_wal_replay_resume()"]);
    promoted(&s, "100\n");
    let h = history(&s);
    assert!(h.ends_with(&format!("\tbefore transaction {xid}\n")), "{h}");
    stop(&bin, &mut s);
    // the same xid, inclusive (the default), promote
    let mut s = pitr(
        &format!("recovery_target_xid = '{xid}'\nrecovery_target_action = 'promote'"),
        false,
    );
    promoted(&s, "200\n");
    assert!(history(&s).ends_with(&format!("\tafter transaction {xid}\n")));
    stop(&bin, &mut s);
    // a time: the commits up to it
    let mut s = pitr(
        &format!("recovery_target_time = '{time}'\nrecovery_target_action = 'promote'"),
        false,
    );
    promoted(&s, "300\n");
    let h = history(&s);
    assert!(h.contains("\tbefore 20") && h.ends_with("\n\n"), "{h}");
    assert!(log_of(&s).contains("LOG:  starting point-in-time recovery to 20"));
    stop(&bin, &mut s);
    // an LSN: inclusive replays the commit that starts there, not inclusive stops before it
    for (inclusive, rows, when) in [("on", "600\n", "after"), ("off", "500\n", "before")] {
        let mut s = pitr(
            &format!(
                "recovery_target_lsn = '{lsn}'\nrecovery_target_inclusive = {inclusive}\nrecovery_target_action = 'promote'"
            ),
            false,
        );
        promoted(&s, rows);
        let h = history(&s);
        assert!(h.ends_with(&format!("\t{when} LSN {lsn}\n\n")), "{h}");
        let log = log_of(&s);
        let l = format!("LOG:  recovery stopping {when} WAL location (LSN) \"{lsn}\"\n");
        assert!(log.contains(&l), "{l}\n{log}");
        stop(&bin, &mut s);
    }
    // shutdown at the target
    let mut s = pitr(
        "recovery_target = 'immediate'\nrecovery_target_action = 'shutdown'",
        false,
    );
    let st = s.child.take().unwrap().wait().unwrap();
    assert!(st.success());
    let log = log_of(&s);
    for l in [
        "LOG:  starting point-in-time recovery to earliest consistent point\n",
        "LOG:  recovery stopping after reaching consistency\n",
        "LOG:  shutdown at recovery target\n",
    ] {
        assert!(log.contains(l), "{l}\n{log}");
    }
    // a target never reached
    let mut s = pitr("recovery_target_name = 'nope'", false);
    let st = s.child.take().unwrap().wait().unwrap();
    assert!(!st.success());
    let log = log_of(&s);
    assert!(
        log.contains("FATAL:  recovery ended before configured recovery target was reached\n"),
        "{log}"
    );
}

/// P9-5b: recovery target settings and pg_create_restore_point errors,
/// compared with stock: the GUC checks, a second target (FATAL at
/// start), a restore point name too long.
#[test]
fn pitr_errors_match_stock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let run = |s: &Server| {
        let mut out = s.psql(&[
            "-At",
            "-c",
            "alter system set recovery_target_timeline to 'bogus'",
            "-c",
            "alter system set recovery_target_timeline to '0'",
            "-c",
            "alter system set recovery_target_timeline to '4294967296'",
            "-c",
            "alter system set recovery_target_timeline to '0x10'",
            "-c",
            "alter system set recovery_target_xid to 'bogus'",
            "-c",
            "alter system set recovery_target_xid to '-1'",
            "-c",
            "alter system set recovery_target_xid to '0'",
            "-c",
            "alter system set recovery_target_xid to '4294967296'",
            "-c",
            "alter system set recovery_target to 'later'",
            "-c",
            "alter system set recovery_target_lsn to '1/2/3'",
            "-c",
            "alter system set recovery_target_time to 'now'",
            "-c",
            "alter system set recovery_target_time to '2024-01-01 12:00:00+00'",
            "-c",
            &format!(
                "alter system set recovery_target_name to '{}'",
                "n".repeat(64)
            ),
            "-c",
            "alter system reset all",
            "-c",
            &format!("select pg_create_restore_point('{}')", "n".repeat(64)),
            "-c",
            &format!(
                "select pg_create_restore_point('{}') > '0/0'",
                "n".repeat(63)
            ),
        ]);
        // a second target: FATAL at start
        let data = s.dir.join("data");
        let prog = if s.child.is_some() {
            PathBuf::from(env!("CARGO_BIN_EXE_ferrogres"))
        } else {
            bin.join("postgres")
        };
        let o = Command::new(prog)
            .arg("-D")
            .arg(&data)
            .args([
                "-p",
                &free_port().to_string(),
                "-c",
                "recovery_target_name=a",
                "-c",
                "recovery_target_xid=5",
            ])
            .output()
            .unwrap();
        assert!(!o.status.success());
        out += &String::from_utf8_lossy(&o.stderr)
            .lines()
            .map(|l| l[l.find("FATAL:").or(l.find("DETAIL:")).unwrap_or(0)..].to_string() + "\n")
            .collect::<String>();
        out
    };
    assert_eq!(run(&ours), run(&stock));
    // no restore points at wal_level minimal
    let mut got = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        stop(&bin, s);
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "wal_level = minimal\nmax_wal_senders = 0\n";
        std::fs::write(&conf, c).unwrap();
        restart(&bin, s, is_stock);
        got.push(s.psql(&["-At", "-c", "select pg_create_restore_point('a')"]));
        // XLogReportParameters recorded it
        got.push(controldata(&bin, &s.dir.join("data"), "wal_level setting"));
    }
    assert_eq!(got[3], "minimal");
    assert_eq!(got[2..], got[..2]);
}

/// P9-5b: recovery_target_timeline 'latest' (recovery/028's setup): the
/// restore point's WAL is archived only in timeline 2's copy of the
/// segment; a PITR to it reads that segment (not following timeline 2)
/// and branches off timeline 3 with stock's history file (stock writes the
/// same file from the same archive); a later archive recovery follows
/// timeline 1 -> 3 and sees the row written there.
#[test]
fn pitr_timeline_latest() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    stop(&bin, &mut ours);
    let arch = ours.dir.join("arch");
    std::fs::create_dir(&arch).unwrap();
    let archiving = format!(
        "archive_mode = on\narchive_command = 'cp %p \"{}/%f\"'\n",
        arch.display()
    );
    let base = ours.dir.join("base");
    let cp = |from: &Path, to: &Path| {
        let st = Command::new("cp")
            .arg("-R")
            .arg(from)
            .arg(to)
            .status()
            .unwrap();
        assert!(st.success());
    };
    // the base backup doesn't archive (stock's recovery of it mustn't)
    cp(&ours.dir.join("data"), &base);
    let conf = ours.dir.join("data/postgresql.conf");
    let c = std::fs::read_to_string(&conf).unwrap() + &archiving;
    std::fs::write(&conf, c).unwrap();
    ours.child = Some(spawn_ours(&ours));
    poll_until(&ours, "select 1", "1\n");
    let got = ours.psql(&[
        "-At",
        "-c",
        "create table foo (i int)",
        "-c",
        "insert into foo values (1)",
        "-c",
        "select pg_create_restore_point('rp') > '0/0'",
        "-c",
        "insert into foo values (2)",
        "-c",
        "select pg_walfile_name(pg_current_wal_lsn()), pg_current_wal_lsn()",
    ]);
    let last = got.lines().last().unwrap().to_string();
    let (seg, lsn) = last.split_once('|').unwrap();
    // the primary dies before archiving the segment; "timeline 2" has a
    // copy of it, branching off after the restore point
    ours.child.as_mut().unwrap().kill().unwrap();
    std::fs::copy(
        ours.dir.join("data/pg_wal").join(seg),
        arch.join(format!("00000002{}", &seg[8..])),
    )
    .unwrap();
    std::fs::write(
        arch.join("00000002.history"),
        format!("1\t{lsn}\tno recovery target specified\n"),
    )
    .unwrap();
    assert!(!arch.join(seg).exists());
    let recover = |tag: &str, settings: &str, stock: bool| {
        let dir = PathBuf::from(format!(
            "/tmp/fgst-{}-{}{tag}",
            std::process::id(),
            next_tag()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        cp(&base, &dir.join("data"));
        std::fs::write(dir.join("data/recovery.signal"), "").unwrap();
        let conf = dir.join("data/postgresql.conf");
        let c = std::fs::read_to_string(&conf).unwrap()
            + &format!(
                "restore_command = 'cp \"{}/%f\" %p'\n{settings}\n",
                arch.display()
            );
        std::fs::write(&conf, c).unwrap();
        let mut s = Server {
            bin: bin.clone(),
            dir,
            port: free_port(),
            child: None,
        };
        if stock {
            let opts = format!("-p {} -k {} -c listen_addresses=", s.port, s.dir.display());
            let st = Command::new(bin.join("pg_ctl"))
                .arg("-D")
                .arg(s.dir.join("data"))
                .args(["-w", "-o", &opts, "-l"])
                .arg(s.dir.join("log"))
                .arg("start")
                .output()
                .unwrap();
            assert!(st.status.success());
        } else {
            s.child = Some(spawn_ours(&s));
        }
        poll_until(&s, "select pg_is_in_recovery()", "f\n");
        s
    };
    let target = "recovery_target_name = 'rp'\nrecovery_target_action = 'promote'";
    // stock, for the history file it writes (its archive_mode stays off)
    let mut st = recover("s", target, true);
    let want = std::fs::read_to_string(st.dir.join("data/pg_wal/00000003.history")).unwrap();
    stop(&bin, &mut st);
    let mut s = recover("p", &format!("{target}\n{archiving}"), false);
    let h = std::fs::read_to_string(s.dir.join("data/pg_wal/00000003.history")).unwrap();
    assert_eq!(h, want);
    assert!(h.starts_with(&format!("1\t{lsn}\tno recovery target specified\n\n2\t")));
    assert_eq!(
        s.psql(&[
            "-At",
            "-c",
            "select max(i) from foo",
            "-c",
            "insert into foo values (3)"
        ]),
        "1\nINSERT 0 1\n"
    );
    let log = std::fs::read_to_string(s.dir.join("ferro.log")).unwrap();
    assert!(log.contains("LOG:  selected new timeline ID: 3\n"), "{log}");
    // the shutdown switches out the last segment and archives it
    poll_until(
        &s,
        "select last_archived_wal is not null from pg_stat_archiver",
        "t\n",
    );
    stop(&bin, &mut s);
    assert!(arch.join("00000003.history").exists());
    let mut s = recover("q", "recovery_target_action = 'promote'", false);
    assert_eq!(s.psql(&["-At", "-c", "select max(i) from foo"]), "3\n");
    let log = std::fs::read_to_string(s.dir.join("ferro.log")).unwrap();
    assert!(log.contains("LOG:  selected new timeline ID: 4\n"), "{log}");
    stop(&bin, &mut s);
}

/// P9-4b: our standby of a stock primary (the WAL format is shared):
/// stock's rows, DDL and commits replay here and read through hot standby.
#[test]
fn ferro_standby_of_stock_primary() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut stock = Server::start(&bin, true, next_tag());
    stock.psql(&["-c", "create table r (a int primary key, b text)"]);
    stop(&bin, &mut stock);
    let standby = ferro_standby(&bin, &stock, "max_standby_streaming_delay = 100\n");
    restart(&bin, &mut stock, true);
    stock.psql(&[
        "-c",
        "insert into r select g, g::text from generate_series(1, 2000) g",
        "-c",
        "delete from r where a > 1500",
        "-c",
        "create table t2 as select 'from stock'::text as x",
        "-c",
        "create index on r (b)",
    ]);
    poll_until(&standby, "select x from t2", "from stock\n");
    poll_until(&standby, "select count(*), sum(a) from r", "1500|1125750\n");
    assert_eq!(
        standby.psql(&[
            "-At",
            "-c",
            "set enable_seqscan = off",
            "-c",
            "select a from r where b = '777'",
            "-c",
            "update r set b = 'x'",
        ]),
        "SET\n777\nERROR:  cannot execute UPDATE in a read-only transaction\n"
    );
    poll_until(
        &stock,
        "select application_name, state from pg_stat_replication",
        "standby1|streaming\n",
    );
    // a query whose snapshot may see rows VACUUM removes on the primary is
    // canceled once max_standby_streaming_delay passes
    let q = Command::new(bin.join("psql"))
        .args(["-X", "-At", "-h"])
        .arg(&standby.dir)
        .args([
            "-p",
            &standby.port.to_string(),
            "-U",
            "postgres",
            "-d",
            "postgres",
        ])
        .args(["-c", "select count(*), pg_sleep(30) from r"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    poll_until(
        &standby,
        "select count(*) from pg_stat_activity where query like '%pg_sleep(30)%' and state = 'active' and pid <> pg_backend_pid()",
        "1\n",
    );
    stock.psql(&["-c", "delete from r where a <= 100", "-c", "vacuum r"]);
    let out = q.wait_with_output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "ERROR:  canceling statement due to conflict with recovery\nDETAIL:  User query might have needed to see row versions that must be removed.\n"
    );
    poll_until(&standby, "select count(*) from r", "1400\n");
}

/// P9-24: `track_commit_timestamp`: off, the functions fail like stock's;
/// on, commits (subtransactions and prepared ones too) get their time in
/// `pg_commit_ts`, which survives a crash (replayed from the commit
/// records) and a clean restart.
#[test]
fn commit_timestamps() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let off = [
        "-c",
        "select pg_xact_commit_timestamp('3'::xid)",
        "-c",
        "select * from pg_last_committed_xact()",
    ];
    let (want, got) = (stock.psql(&off), ours.psql(&off));
    assert!(want.contains("HINT"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
    let start_ours = |s: &mut Server| {
        let _ = std::fs::remove_file(s.socket());
        s.child = Some(spawn_ours(s));
        let deadline = Instant::now() + Duration::from_secs(60);
        while !s.socket().exists() {
            assert!(Instant::now() < deadline, "ferrogres did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        stop(&bin, s);
        let conf = s.dir.join("data/postgresql.conf");
        let mut c = std::fs::read_to_string(&conf).unwrap();
        c += "track_commit_timestamp = on\nmax_prepared_transactions = 2\n";
        std::fs::write(&conf, c).unwrap();
        if is_stock {
            restart(&bin, s, true);
        } else {
            start_ours(s);
        }
    }
    let setup = [
        "-c",
        "create table cts (a int)",
        "-c",
        "insert into cts values (1)",
        "-c",
        "begin; insert into cts values (2); savepoint s; insert into cts values (3); commit",
        "-c",
        "begin; insert into cts values (4); prepare transaction 'p'",
        "-c",
        "commit prepared 'p'",
        "-c",
        "begin; insert into cts values (5); rollback",
    ];
    // the times themselves, to compare after the crash
    let times = "select a, pg_xact_commit_timestamp(xmin) from cts order by a";
    let check = [
        "-c",
        "select a, ts is not null and ts <= now() as ok, \
         ts = (select pg_xact_commit_timestamp(xmin) from cts where a = 2) as same_as_2, \
         o.roident from cts, pg_xact_commit_timestamp(xmin) ts, \
         pg_xact_commit_timestamp_origin(xmin) o order by a",
        "-c",
        "select xid = (select max(xmin::text::int)::text::xid from cts), timestamp is not null, roident \
         from pg_last_committed_xact()",
        "-c",
        "select pg_xact_commit_timestamp('2'::xid), * from pg_xact_commit_timestamp_origin('2'::xid)",
        "-c",
        "select pg_xact_commit_timestamp('0'::xid)",
        "-c",
        "select count(*) > 0 from pg_ls_dir('pg_commit_ts')",
    ];
    let mut before = Vec::new();
    for s in [&stock, &ours] {
        s.psql(&setup);
        before.push(s.psql(&["-At", "-c", times]));
    }
    let (want, got) = (stock.psql(&check), ours.psql(&check));
    assert!(want.contains("(4 rows)"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
    // crash both: the timestamps come back from the commit records
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(stock.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    restart(&bin, &mut stock, true);
    start_ours(&mut ours);
    for (i, s) in [&stock, &ours].into_iter().enumerate() {
        assert_eq!(s.psql(&["-At", "-c", times]), before[i], "after crash");
    }
    // replay sets pg_last_committed_xact too (xact_redo_commit)
    let (want, got) = (stock.psql(&check), ours.psql(&check));
    assert!(want == got, "after crash: {}", first_diff(&want, &got));
    // and after a clean restart (checkpointed pages)
    stop(&bin, &mut ours);
    start_ours(&mut ours);
    assert_eq!(ours.psql(&["-At", "-c", times]), before[1], "after restart");
}

/// P2-2: the WAL records a few statements make, as `pg_waldump` shows them
/// (rmgr, record and total length, record type), are stock's. Both start
/// from a clean shutdown, so full-page images fall on the same records.
/// Left out: stock's `FPI_FOR_HINT` (we set no hint bits) and
/// `RUNNING_XACTS` (its bgwriter logs them now and then); stock's
/// `HOT_UPDATE` is our `UPDATE` (no HOT yet; same layout).
#[test]
fn wal_records_match_stock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let setup = [
        "-c",
        "create table t (a int primary key, b text)",
        "-c",
        "create table h (a int, b text)",
        "-c",
        "insert into t select g, 'x' from generate_series(1, 10) g",
        "-c",
        "insert into h values (1, 'one'), (2, 'two')",
        "-c",
        "select count(*) from t, h",
        "-c",
        "create sequence q",
        "-c",
        "select nextval('q')",
    ];
    let work = [
        "-c",
        "insert into t values (11, 'eleven')",
        "-c",
        "insert into h values (3, 'three')",
        "-c",
        "update h set b = 'zwei' where a = 2",
        "-c",
        "delete from h where a = 1",
        "-c",
        "begin; insert into h values (5, 'x'); rollback",
        "-c",
        "begin; insert into h values (6, 'y'); savepoint a; insert into h values (7, 'z'); release a; commit",
        "-c",
        "begin; select * from h where a = 2 for update; select * from h where a = 3 for key share; select * from h where a = 3 for share; update h set b = 'drei' where a = 3; commit",
        "-c",
        "begin; select * from h where a = 2 for share; savepoint s; select * from h where a = 2 for update; release s; select * from h where a = 3 for key share; savepoint s2; update h set b = 'three' where a = 3; commit",
        "-c",
        "insert into t select g, 'y' from generate_series(12, 800) g",
        "-c",
        "delete from t where a < 5",
        "-c",
        "select nextval('q')",
        "-c",
        "select nextval('q')",
        "-c",
        "select setval('q', 50)",
        "-c",
        "select nextval('q')",
    ];
    let mut dumps = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let out = s.psql(&setup);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        restart(&bin, s, is_stock);
        let data = s.dir.join("data");
        let start = controldata(&bin, &data, "Latest checkpoint location");
        let out = s.psql(&work);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        let records: String = (waldump(&bin, &data, &start).lines())
            .filter(|l| !l.contains("FPI_FOR_HINT") && !l.contains("desc: RUNNING_XACTS"))
            .map(|l| {
                let rmgr = l.split_whitespace().nth(1).unwrap_or("");
                let lens = (l.split("(rec/tot):").nth(1))
                    .and_then(|r| r.split(',').next())
                    .unwrap_or("")
                    .replace(' ', "");
                let desc = l.split("desc: ").nth(1).unwrap_or("");
                let kind = desc.split_whitespace().next().unwrap_or("");
                let kind = if kind == "HOT_UPDATE" { "UPDATE" } else { kind };
                format!("{rmgr} {lens} {kind}\n")
            })
            .collect();
        dumps.push(records);
    }
    assert!(dumps[1].contains("SPLIT_R"), "{}", dumps[1]);
    assert!(dumps[1].contains("Sequence"), "{}", dumps[1]);
    assert!(dumps[1].contains(" LOCK\n"), "{}", dumps[1]);
    assert!(dumps[1].contains("CREATE_ID"), "{}", dumps[1]);
    assert!(dumps[0] == dumps[1], "{}", first_diff(&dumps[0], &dumps[1]));
}

/// P4-3: the hash index records (and the bucket pages' `FPI`s) a build,
/// inserts with splits and overflow pages, VACUUM of an aborted insert
/// and an unlogged index's init fork write, as `pg_waldump` shows them
/// (rmgr, lengths, record type), are stock's. Other rmgrs are left out:
/// stock's VACUUM also prunes the heap.
#[test]
fn hash_wal_records_match_stock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let setup = [
        "-c",
        "create table h (a int, b text) with (autovacuum_enabled = off)",
        "-c",
        "insert into h select g, md5(g::text) from generate_series(1, 1000) g",
        "-c",
        "create unlogged table hu (a int)",
    ];
    let work = [
        "-c",
        "create index h_a on h using hash (a)",
        "-c",
        "insert into h select g, 'x' from generate_series(1001, 4000) g",
        "-c",
        "insert into h select 7, 'y' from generate_series(1, 600) g",
        "-c",
        "begin; insert into h select 8, 'z' from generate_series(1, 700) g; rollback",
        "-c",
        "vacuum (index_cleanup on) h",
        "-c",
        "insert into h select 9, 'w' from generate_series(1, 100) g",
        "-c",
        "create index hu_a on hu using hash (a)",
        "-c",
        "insert into hu select generate_series(1, 10)",
    ];
    let mut dumps = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let out = s.psql(&setup);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        restart(&bin, s, is_stock);
        let data = s.dir.join("data");
        let start = controldata(&bin, &data, "Latest checkpoint location");
        let out = s.psql(&work);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        let wd = waldump(&bin, &data, &start);
        let records: String = (wd.lines())
            .filter_map(|l| {
                let rmgr = l.split_whitespace().nth(1).unwrap_or("");
                let lens = (l.split("(rec/tot):").nth(1))
                    .and_then(|r| r.split(',').next())
                    .unwrap_or("")
                    .replace(' ', "");
                let desc = l.split("desc: ").nth(1).unwrap_or("");
                let kind = desc.split_whitespace().next().unwrap_or("");
                // ponytail: VACUUM's heap truncation logs FSM/VM page images
                // (FreeSpaceMapPrepareTruncateRel, visibilitymap_prepare_truncate)
                // that we don't yet; not hash records, so left out here.
                let fsm_vm = l.contains(" fork fsm ") || l.contains(" fork vm ");
                (rmgr == "Hash" || (kind == "FPI" && !fsm_vm))
                    .then(|| format!("{rmgr} {lens} {kind}\n"))
            })
            .collect();
        dumps.push(records);
    }
    for kind in [
        "INIT_META_PAGE",
        "INIT_BITMAP_PAGE",
        "INSERT",
        "ADD_OVFL_PAGE",
        "SPLIT_ALLOCATE_PAGE",
        "SPLIT_PAGE",
        "SPLIT_COMPLETE",
        "SPLIT_CLEANUP",
        "DELETE",
        "UPDATE_META_PAGE",
    ] {
        assert!(
            dumps[0].contains(&format!(" {kind}\n")),
            "stock has no {kind}:\n{}",
            dumps[0]
        );
    }
    assert!(dumps[0] == dumps[1], "{}", first_diff(&dumps[0], &dumps[1]));
}

/// P1-135: VACUUM's heap, btree, hash and truncation records (rmgr,
/// length without page images, record type), as `pg_waldump` shows them,
/// are stock's: prune
/// records of the first pass (with the visibility map bits), the btree and
/// hash bulk deletes, the second pass's cleanup records, and the tail
/// truncation (the FSM and VM page images, then `TRUNCATE`). P1-141: freezing too (xmin, xmax
/// and lock-only multixact xmaxes, the all-frozen bits); ferrogres is then
/// killed and stock replays our WAL on our folder: the same frozen
/// tuples, map bits and `relminmxid` as in its own, and `pg_check_frozen`
/// finds no unfrozen tuple on an all-frozen page. P1-360: Heap records
/// (with their flags and registered blocks) of updates that lock the old
/// version before going to another page or TOASTing, and the pages stock
/// replays from them. P1-364: on all tables, with the hint-bit images
/// (`FPI_FOR_HINT`) of their heap, index and FSM pages.
#[test]
fn vacuum_wal_records_match_stock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let setup = [
        "-c",
        "create table vw (id int4, k int4, t text) with (autovacuum_enabled = off)",
        "-c",
        "insert into vw select g, g % 50, md5(g::text) from generate_series(1, 6000) g",
        "-c",
        "create index vw_id on vw (id)",
        "-c",
        "create index vw_k on vw using hash (k)",
        "-c",
        "create table vn (a int4) with (autovacuum_enabled = off)",
        "-c",
        "insert into vn select generate_series(1, 3000)",
        "-c",
        "create table vf (a int4, b text) with (autovacuum_enabled = off)",
        "-c",
        "insert into vf select g, md5(g::text) from generate_series(1, 2000) g",
        "-c",
        "delete from vf where a % 5 = 0",
        "-c",
        "create table vd (a int4) with (autovacuum_enabled = off)",
        "-c",
        "insert into vd select generate_series(1, 10000)",
        "-c",
        "create index vd_a on vd (a)",
        "-c",
        "create table vm (a int4, b text) with (autovacuum_enabled = off)",
        "-c",
        "insert into vm select g, md5(g::text) from generate_series(1, 1000) g",
        "-c",
        "create table vr (a int4, b text) with (autovacuum_enabled = off)",
        "-c",
        "insert into vr select g, md5(g::text) from generate_series(1, 3000) g",
        "-c",
        "create index vr_a on vr (a)",
        "-c",
        "create table vb (a int4, b int4, t text) with (autovacuum_enabled = off)",
        "-c",
        "insert into vb select g, 0, md5(g::text) from generate_series(1, 2000) g",
        "-c",
        "create index vb_a on vb (a)",
        "-c",
        "create table vu (a int4, b text) with (autovacuum_enabled = off)",
        "-c",
        "create index vu_a on vu (a)",
        "-c",
        "create table vt (a int4, b text) with (autovacuum_enabled = off)",
        "-c",
        "alter table vt alter b set storage external",
    ];
    // vf's first hints after the checkpoint log its pages (FPI_FOR_HINT),
    // so VACUUM freezes them too. vw's and vn's deletes come after the
    // checkpoint: their hints log nothing and nothing is frozen until
    // FREEZE; and no scan finds dead tuples to prune on access (not done
    // here).
    let work = [
        "-c",
        "vacuum vf",
        "-c",
        // every btree leaf keeps a row (no page deletion here)
        "delete from vw where id % 4 = 0 or id > 5000 and id % 10 <> 0",
        "-c",
        "delete from vn where a % 3 = 0 or a > 2000",
        "-c",
        "vacuum vw",
        "-c",
        "vacuum vn",
        "-c",
        "vacuum vw",
        "-c",
        "vacuum (freeze) vw",
        // P1-137: vd_a's emptied leaves are deleted (MARK_PAGE_HALFDEAD,
        // UNLINK_PAGE, META_CLEANUP); two xids later a cleanup-only scan
        // recycles them (META_CLEANUP) and inserts reuse them (REUSE_PAGE).
        // (Every heap page has a delete: no page is only read, which
        // stock's on-access pruning would mark all-visible.)
        "-c",
        "delete from vd where a between 1000 and 6000 or a % 100 = 0",
        "-c",
        "vacuum vd",
        "-c",
        "insert into vn values (0)",
        "-c",
        "insert into vn values (0)",
        "-c",
        "vacuum vd",
        // P1-141: lock-only multixacts (a FOR SHARE lock upgraded in a
        // subtransaction), frozen away with the xmins
        "-c",
        "begin; select count(*) from (select a from vm where a <= 300 for share) s; \
         savepoint s; select count(*) from (select a from vm where a <= 150 for update) s; commit",
        "-c",
        "vacuum (freeze) vm",
        "-c",
        "insert into vd select generate_series(1000, 1800)",
        // P1-141: reads prune (PRUNE_ON_ACCESS, the map bits set by
        // read-only statements): an index scan's pages first, then a seq
        // scan's; an UPDATE's scan prunes without setting the map
        "-c",
        "update vr set b = md5(b) where a % 4 = 0",
        "-c",
        "delete from vr where a % 10 = 1",
        "-c",
        "set enable_seqscan = off; set enable_bitmapscan = off; \
         select count(*) from vr where a between 200 and 900",
        "-c",
        "select count(*) from vr",
        "-c",
        "update vr set b = 'x' where a % 9 = 0",
        "-c",
        "update vr set b = 'y' where a % 13 = 0",
        "-c",
        "select count(*) from vr where b <> ''",
        // P1-359: non-HOT updates leaving vb_a unchanged delete the old
        // versions bottom-up before a split (Btree DELETE); LP_DEAD entries
        // an index scan set go with the dead entries of their heap blocks
        // (simple deletion)
        "-c",
        "update vb set b = b + 1 where a <= 300",
        "-c",
        "update vb set b = b + 1 where a <= 300",
        "-c",
        "update vb set b = b + 1 where a <= 300",
        "-c",
        "update vb set b = b + 1 where a <= 300",
        "-c",
        "delete from vb where a between 1200 and 1300",
        "-c",
        "set enable_seqscan = off; set enable_bitmapscan = off; \
         select count(*) from vb where a between 1200 and 1300",
        "-c",
        "insert into vb select g, 1, 'z' from generate_series(1200, 1400) g",
        // P1-360: an update whose new version goes to another page locks
        // the old one first (Heap LOCK, then UPDATE), indexed column
        // changed or not; so does one with out-of-line values, TOASTing
        // in between (the TOAST table's INSERTs and DELETEs)
        "-c",
        "insert into vu select g, md5(g::text) from generate_series(1, 1000) g",
        "-c",
        "update vu set a = a + 5000 where a % 50 = 0",
        "-c",
        "update vu set b = b || 'x' where a % 50 = 1",
        // P1-364: a plain INSERT carries no indexUnchanged hint: a full
        // leaf with old versions is deduplicated, not deleted bottom-up
        "-c",
        "insert into vu select g, md5(g::text) from generate_series(1001, 2000) g",
        "-c",
        "insert into vt select g, repeat(md5(g::text), 80) from generate_series(1, 20) g",
        "-c",
        "update vt set a = a + 100 where a % 2 = 0",
        "-c",
        "update vt set b = b || 'y' where a % 3 = 0",
        // a frozen page: the LOCK clears the all-frozen bit
        "-c",
        "vacuum (freeze) vt",
        "-c",
        "update vt set a = a + 1000 where a = 1",
    ];
    let mut dumps = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let out = s.psql(&setup);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        restart(&bin, s, is_stock);
        let data = s.dir.join("data");
        let start = controldata(&bin, &data, "Latest checkpoint location");
        let out = s.psql(&work);
        assert!(!out.contains("ERROR"), "{out}");
        match s.child.take() {
            // ours crashes: stock replays our WAL below
            Some(mut c) => {
                c.kill().unwrap();
                c.wait().unwrap();
            }
            None => stop(&bin, s),
        }
        let wd = waldump(&bin, &data, &start);
        let records: String = (wd.lines())
            .filter_map(|l| {
                let rmgr = l.split_whitespace().nth(1).unwrap_or("");
                let lens = (l.split("(rec/tot):").nth(1))
                    .and_then(|r| r.split(',').next())
                    .unwrap_or("")
                    .replace(' ', "");
                let desc = l.split("desc: ").nth(1).unwrap_or("");
                let kind = desc.split_whitespace().next().unwrap_or("");
                let fsm_vm = l.contains(" fork fsm ") || l.contains(" fork vm ");
                // Heap records and hint-bit images (heap, index and FSM
                // pages) of the tables, not the catalogs (stock's
                // relcache reads set hints of its own)
                let user = (l.split(": rel ").skip(1))
                    .filter_map(|r| r.split(['/', ' ']).nth(2)?.parse::<u32>().ok())
                    .any(|n| n >= 16384);
                let keep = matches!(rmgr, "Heap2" | "Btree" | "Hash" | "Storage")
                    || (matches!(kind, "FPI_FOR_HINT") || rmgr == "Heap") && user
                    || (kind == "FPI" && fsm_vm);
                // Heap: the flags and which blocks are registered too
                // (the map pages an update clears)
                let mut more = String::new();
                if rmgr == "Heap" {
                    let flags = desc.split("flags: ").nth(1).unwrap_or("");
                    more = format!(" {}", flags.split(',').next().unwrap_or(""));
                    for b in l.split("blkref ").skip(1) {
                        more += b.split(':').next().unwrap_or("");
                        more += if b.contains(" fork vm ") { "vm" } else { "" };
                    }
                }
                keep.then(|| format!("{rmgr} {lens} {kind}{more}\n"))
            })
            .collect();
        dumps.push(records);
    }
    for kind in [
        "FPI_FOR_HINT",
        "DEDUP",
        "PRUNE_VACUUM_SCAN",
        "PRUNE_VACUUM_CLEANUP",
        "PRUNE_ON_ACCESS",
        "VACUUM",
        "DELETE",
        "TRUNCATE",
        "MARK_PAGE_HALFDEAD",
        "UNLINK_PAGE",
        "META_CLEANUP",
        "REUSE_PAGE",
    ] {
        assert!(
            dumps[0].contains(&format!(" {kind}\n")),
            "stock has no {kind}:\n{}",
            dumps[0]
        );
    }
    assert!(
        (dumps[0].lines()).any(|l| l.starts_with("Btree ") && l.ends_with(" DELETE")),
        "stock has no Btree DELETE"
    );
    assert!(dumps[0] == dumps[1], "{}", first_diff(&dumps[0], &dumps[1]));
    restart(&bin, &mut stock, true);
    start_stock_on(&bin, &ours);
    let mut check = vec![
        "-c".to_string(),
        "create extension if not exists pg_visibility".into(),
        "-c".into(),
        "create extension if not exists pageinspect".into(),
        "-c".into(),
        // (relfrozenxid itself differs: stock's truncations take an xid
        // for the logged AccessExclusiveLock)
        "select relname, relminmxid, age(relfrozenxid) < age((select relfrozenxid \
         from pg_class where relname = 'pg_class')) from pg_class \
         where relname in ('vw', 'vn', 'vf', 'vd', 'vm', 'vr') order by 1"
            .into(),
    ];
    for t in ["vw", "vn", "vf", "vd", "vm", "vr"] {
        check.push("-c".into());
        check.push(format!(
            "select '{t}', s.*, (select count(*) from pg_check_frozen('{t}')) from pg_visibility_map_summary('{t}') s"
        ));
        // frozen xmins, invalid xmaxes, multixact xmaxes (not hints:
        // replay doesn't bring back unlogged hint bits)
        check.push("-c".into());
        check.push(format!(
            "select count(*) filter (where t_infomask & 768 = 768), \
             count(*) filter (where t_xmax = '0'), count(*) filter (where t_infomask & 4096 <> 0) \
             from generate_series(0, (pg_relation_size('{t}') / 8192)::int - 1) b, \
             heap_page_items(get_raw_page('{t}', b))"
        ));
    }
    for t in ["vu", "vt"] {
        check.push("-c".into());
        check.push(format!(
            "select '{t}', s.*, (select count(*) from pg_check_frozen('{t}')) from pg_visibility_map_summary('{t}') s"
        ));
        // line pointers, chains and header bits but hints
        check.push("-c".into());
        check.push(format!(
            "select md5(string_agg(format('%s %s %s %s %s %s', b, lp, lp_flags, t_ctid, \
             t_infomask2, t_infomask & ~3840), ',' order by b, lp)) \
             from generate_series(0, (pg_relation_size('{t}') / 8192)::int - 1) b, \
             heap_page_items(get_raw_page('{t}', b))"
        ));
        check.push("-c".into());
        check.push(format!(
            "select count(*), sum(a), md5(string_agg(b, ',' order by a, b)) from {t}"
        ));
    }
    let check: Vec<&str> = check.iter().map(String::as_str).collect();
    let (want, got) = (stock.psql(&check), ours.psql(&check));
    assert!(!want.contains("ERROR") && want.contains(" vm "), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-360: stock's WAL of updates that lock the old version first (Heap
/// LOCK, clearing all-frozen bits) to go to another page or TOAST, after
/// a crash: ferrogres replays a copy of the folder, and stock then finds
/// the same heap, index and map pages there as its own replay made.
#[test]
fn update_lock_wal_replayed_by_ours() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let out = stock.psql(&[
        "-c",
        "create table vu (a int4, b text) with (autovacuum_enabled = off)",
        "-c",
        "create index vu_a on vu (a)",
        "-c",
        "create table vt (a int4, b text) with (autovacuum_enabled = off)",
        "-c",
        "alter table vt alter b set storage external",
        "-c",
        "insert into vu select g, md5(g::text) from generate_series(1, 1000) g",
        "-c",
        "insert into vt select g, repeat(md5(g::text), 80) from generate_series(1, 20) g",
        "-c",
        "vacuum (freeze) vu, vt",
        "-c",
        "checkpoint",
        "-c",
        "update vu set a = a + 5000 where a % 50 = 0",
        "-c",
        "update vu set b = b || 'x' where a % 50 = 1",
        "-c",
        "update vt set a = a + 100 where a % 2 = 0",
        "-c",
        "update vt set b = b || 'y' where a % 3 = 0",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(stock.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    let mut c = ours.child.take().unwrap();
    c.kill().unwrap();
    c.wait().unwrap();
    let data = ours.dir.join("data");
    std::fs::remove_dir_all(&data).unwrap();
    let st = Command::new("cp")
        .arg("-Rp")
        .arg(stock.dir.join("data"))
        .arg(&data)
        .status()
        .unwrap();
    assert!(st.success());
    restart(&bin, &mut ours, false);
    stop(&bin, &mut ours);
    restart(&bin, &mut stock, true);
    start_stock_on(&bin, &ours);
    let check = [
        "-c",
        "create extension if not exists pageinspect",
        "-c",
        "select r, b, md5(get_raw_page(r::text, b)) from unnest(array['vu'::regclass, 'vu_a', \
         'vt', (select reltoastrelid from pg_class where relname = 'vt')::regclass]) r, \
         generate_series(0, (pg_relation_size(r) / 8192)::int - 1) b order by 1, 2",
        "-c",
        "select md5(get_raw_page('vu', 'vm', 0)), md5(get_raw_page('vt', 'vm', 0))",
        "-c",
        "select count(*), sum(a), md5(string_agg(b, ',' order by a, b)) from vu",
        "-c",
        "select count(*), sum(a), md5(string_agg(b, ',' order by a, b)) from vt",
    ];
    let (want, got) = (stock.psql(&check), ours.psql(&check));
    assert!(
        !want.contains("ERROR") && want.contains("pg_toast"),
        "{want}"
    );
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P4-4: the SP-GiST records (and the build's `FPI`s) of builds, inserts
/// (leaf chains moved, picksplits, added nodes, split prefixes), VACUUM of
/// aborted inserts (leaf pages, a leaf root, redirects) and an unlogged
/// index's init fork, as `pg_waldump` shows them (rmgr, lengths, record
/// type), are stock's. Keys don't repeat: stock picks allTheSame nodes at
/// random.
#[test]
fn spgist_wal_records_match_stock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let setup = [
        "-c",
        "create table s (id int4, p point, t text) with (autovacuum_enabled = off)",
        "-c",
        "insert into s select i, point(i % 97, (i * 31) % 89), 'w' || i from generate_series(1, 1500) i",
        "-c",
        "create table s2 (t text) with (autovacuum_enabled = off)",
        "-c",
        "create unlogged table su (p point)",
    ];
    let work = [
        "-c",
        "create index s_p on s using spgist (p)",
        "-c",
        "create index s_t on s using spgist (t)",
        "-c",
        "insert into s select i, point(i % 97 + 0.5, (i * 31) % 89 + 0.25), 'v' || i || repeat('y', (i - 1501) / 10) \
         from generate_series(1501, 3000) i",
        "-c",
        "begin; insert into s select i, point(i % 97 + 0.75, (i * 31) % 89 + 0.75), 'r' || i || repeat('z', 200) \
         from generate_series(3001, 3500) i; rollback",
        "-c",
        "create index s2_t on s2 using spgist (t)",
        "-c",
        "insert into s2 values ('abc'), ('abd')",
        "-c",
        "begin; insert into s2 values ('abcdef'), ('x'); rollback",
        "-c",
        "vacuum s, s2",
        "-c",
        "insert into s select i, point(i % 97 + 0.125, (i * 31) % 89 + 0.5), 'u' || i || repeat('q', 300) \
         from generate_series(4001, 4300) i",
        "-c",
        "create index su_p on su using spgist (p)",
        "-c",
        "insert into su select point(i, i) from generate_series(1, 10) i",
    ];
    let mut dumps = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let out = s.psql(&setup);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        restart(&bin, s, is_stock);
        let data = s.dir.join("data");
        let start = controldata(&bin, &data, "Latest checkpoint location");
        let out = s.psql(&work);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        let wd = waldump(&bin, &data, &start);
        let records: String = (wd.lines())
            .filter_map(|l| {
                let rmgr = l.split_whitespace().nth(1).unwrap_or("");
                let lens = (l.split("(rec/tot):").nth(1))
                    .and_then(|r| r.split(',').next())
                    .unwrap_or("")
                    .replace(' ', "");
                let desc = l.split("desc: ").nth(1).unwrap_or("");
                let kind = desc.split_whitespace().next().unwrap_or("");
                let fsm_vm = l.contains(" fork fsm ") || l.contains(" fork vm ");
                (rmgr == "SPGist" || (kind == "FPI" && !fsm_vm))
                    .then(|| format!("{rmgr} {lens} {kind}\n"))
            })
            .collect();
        dumps.push(records);
    }
    for kind in [
        "ADD_LEAF",
        "MOVE_LEAFS",
        "ADD_NODE",
        "SPLIT_TUPLE",
        "PICKSPLIT",
        "VACUUM_LEAF",
        "VACUUM_ROOT",
        "VACUUM_REDIRECT",
    ] {
        assert!(
            dumps[0].contains(&format!(" {kind}\n")),
            "stock has no {kind}:\n{}",
            dumps[0]
        );
    }
    assert!(dumps[0] == dumps[1], "{}", first_diff(&dumps[0], &dumps[1]));
}

/// P4-4: SP-GiST builds, inserts and VACUUM (`sql/spgist_oracle.sql`, then
/// `sql/spgist_oracle_more.sql`) after a checkpoint, then a crash: stock
/// recovers ferrogres's WAL and ferrogres stock's (`-m immediate`), and
/// both scan (`sql/spgist_oracle_check.sql`) as a stock that ran cleanly.
#[test]
fn spgist_wal_recovery() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut ours, stock_crashed, clean) = std::thread::scope(|s| {
        let a = s.spawn(|| Server::start(&bin, false, next_tag()));
        let b = s.spawn(|| Server::start(&bin, true, next_tag()));
        let c = s.spawn(|| Server::start(&bin, true, next_tag()));
        (a.join().unwrap(), b.join().unwrap(), c.join().unwrap())
    });
    let mut stock_crashed = stock_crashed;
    for s in [&ours, &stock_crashed, &clean] {
        let out = s.psql(&[
            "-q",
            "-c",
            "checkpoint",
            "-f",
            "spgist_oracle.sql",
            "-f",
            "spgist_oracle_more.sql",
        ]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(stock_crashed.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    restart(&bin, &mut stock_crashed, false);
    let check = |s: &Server| s.psql(&["-f", "spgist_oracle_check.sql"]);
    let want = check(&clean);
    assert!(!want.contains("ERROR"), "{want}");
    for s in [&ours, &stock_crashed] {
        let got = check(s);
        assert!(want == got, "{}", first_diff(&want, &got));
    }
}

/// P2-3b: GIN and GiST inserts, splits, pending lists, VACUUM, page
/// deletion and reuse after a checkpoint, then a crash. Stock crashes
/// after `sql/gin_gist_wal.sql` (every `Gin` and `Gist` record type, as
/// `pg_waldump` shows) and ferrogres recovers it; ferrogres crashes after
/// the smaller `sql/gin_gist_wal_ours.sql` (page images: about 20 MB of
/// WAL) and stock recovers it. Each reads through the indexes and through
/// seq scans (`sql/gin_gist_wal_check.sql`) what a stock that ran the same
/// workload cleanly reads (the small one in database `small`). Then stock
/// opens the folder ferrogres recovered without redo, and amcheck's
/// `gin_index_check` passes on both.
#[test]
fn gin_gist_wal_recovery() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut ours, mut stock_crashed, clean) = std::thread::scope(|s| {
        let a = s.spawn(|| Server::start(&bin, false, next_tag()));
        let b = s.spawn(|| Server::start(&bin, true, next_tag()));
        let c = s.spawn(|| Server::start(&bin, true, next_tag()));
        (a.join().unwrap(), b.join().unwrap(), c.join().unwrap())
    });
    let data = stock_crashed.dir.join("data");
    let out = clean.psql(&["-q", "-c", "create database small"]);
    assert!(out.trim().is_empty(), "{out}");
    for s in [&ours, &stock_crashed] {
        let out = s.psql(&["-q", "-c", "checkpoint"]);
        assert!(out.trim().is_empty(), "{out}");
    }
    let start = controldata(&bin, &data, "Latest checkpoint location");
    let in_small = |file| ["-q", "-c", "\\c small", "-f", file];
    let work = [
        (&ours, ["-q", "-f", "gin_gist_wal_ours.sql"].to_vec()),
        (&stock_crashed, ["-q", "-f", "gin_gist_wal.sql"].to_vec()),
        (&clean, ["-q", "-f", "gin_gist_wal.sql"].to_vec()),
        (&clean, in_small("gin_gist_wal_ours.sql").to_vec()),
    ];
    std::thread::scope(|sc| {
        for (s, args) in &work {
            sc.spawn(move || {
                let out = s.psql(args);
                assert!(!out.contains("ERROR"), "{out}");
            });
        }
    });
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(&data)
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    let kinds: std::collections::BTreeSet<String> = (waldump(&bin, &data, &start).lines())
        .filter_map(|l| {
            let rmgr = l.split_whitespace().nth(1)?;
            let kind = l.split("desc: ").nth(1)?.split_whitespace().next()?;
            matches!(rmgr, "Gin" | "Gist").then(|| format!("{rmgr} {kind}"))
        })
        .collect();
    for kind in [
        "Gin CREATE_PTREE",
        "Gin INSERT",
        "Gin SPLIT",
        "Gin VACUUM_PAGE",
        "Gin VACUUM_DATA_LEAF_PAGE",
        "Gin DELETE_PAGE",
        "Gin UPDATE_META_PAGE",
        "Gin INSERT_LISTPAGE",
        "Gin DELETE_LISTPAGE",
        "Gist PAGE_UPDATE",
        "Gist DELETE",
        "Gist PAGE_REUSE",
        "Gist PAGE_SPLIT",
        "Gist PAGE_DELETE",
    ] {
        assert!(kinds.contains(kind), "stock wrote no {kind}: {kinds:?}");
    }
    restart(&bin, &mut stock_crashed, false);
    let check = |s: &Server| s.psql(&["-q", "-f", "gin_gist_wal_check.sql"]);
    let want_big = check(&clean);
    let want_small = clean.psql(&in_small("gin_gist_wal_check.sql"));
    for want in [&want_big, &want_small] {
        assert!(!want.contains("ERROR"), "{want}");
    }
    for (s, want) in [(&ours, &want_small), (&stock_crashed, &want_big)] {
        let got = check(s);
        assert!(*want == got, "{}", first_diff(want, &got));
    }
    stop(&bin, &mut stock_crashed);
    restart(&bin, &mut stock_crashed, true);
    let log = std::fs::read_to_string(stock_crashed.dir.join("log")).unwrap();
    assert!(!log.contains("redo starts at"), "{log}");
    let amcheck = [
        "-c",
        "create extension amcheck",
        "-c",
        "select gin_index_check('g_a'), gin_index_check('g_t')",
    ];
    for (s, want) in [(&ours, &want_small), (&stock_crashed, &want_big)] {
        let got = s.psql(&amcheck);
        assert!(!got.contains("ERROR"), "{got}");
        let got = check(s);
        assert!(*want == got, "{}", first_diff(want, &got));
    }
}

/// P2-3b slice 5: splits a stock crash left half done. Stock fills a GIN
/// entry tree (`g1_a`), a GIN posting tree (`g2_b`) and a GiST index
/// (`p_pt`); for each, after a checkpoint it inserts more and stops with
/// `-m immediate`, its WAL is cut right after the first non-root leaf
/// split record (before the downlink insert), and stock recovers: the
/// split page keeps `incomplete_split` / `follow_right` (pageinspect).
/// Ferrogres then reads through the indexes what seq scans read and
/// inserts past the split pages, finishing the splits; stock then finds
/// no unfinished split, amcheck's `gin_index_check` passes and its index
/// scans agree with its seq scans.
#[test]
fn gin_gist_incomplete_split() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, true, next_tag());
    let data = s.dir.join("data");
    let ok = |s: &Server, sql: &str| {
        let out = s.psql(&["-qtA", "-c", sql]);
        assert!(!out.contains("ERROR"), "{sql}: {out}");
        out.trim().to_string()
    };
    ok(&s, "create extension pageinspect; create extension amcheck");
    ok(
        &s,
        "create table g1 (id int, a int[]) with (autovacuum_enabled = off);
         insert into g1 select i, array[i, i + 100000] from generate_series(1, 5000) i;
         create index g1_a on g1 using gin (a) with (fastupdate = off);
         create table g2 (id int, b int[]) with (autovacuum_enabled = off);
         insert into g2 select i, array[0, i % 10] from generate_series(1, 50000) i;
         create index g2_b on g2 using gin (b) with (fastupdate = off);
         create table p (id int, pt point) with (autovacuum_enabled = off);
         insert into p select i, point(i % 100, i / 100) from generate_series(1, 5000) i;
         create index p_pt on p using gist (pt)",
    );
    // (index, its split record in pg_waldump, the inserts that split it)
    let work = [
        (
            "g1_a",
            "isrootsplit: F isdata: F isleaf: T",
            "insert into g1 select i, array[i, i + 100000] from generate_series(5001, 10000) i",
        ),
        (
            "g2_b",
            "isrootsplit: F isdata: T isleaf: T",
            "insert into g2 select i, array[0, i % 10] from generate_series(50001, 100000) i",
        ),
        (
            "p_pt",
            "PAGE_SPLIT",
            "insert into p select i, point(i % 100 + 0.5, i / 100) from generate_series(5001, 10000) i",
        ),
    ];
    // pages of `ix` with an unfinished split
    let unfinished = |s: &Server, ix: &str| {
        let (info, flag, from) = if ix == "p_pt" {
            ("gist_page_opaque_info", "follow_right", 0)
        } else {
            ("gin_page_opaque_info", "incomplete_split", 1)
        };
        ok(
            s,
            &format!(
                "select count(*) from generate_series({from}, pg_relation_size('{ix}') / 8192 - 1) b
                 where '{flag}' = any(({info}(get_raw_page('{ix}', b::int))).flags)"
            ),
        )
    };
    for (ix, pat, sql) in work {
        ok(&s, "checkpoint");
        let start = controldata(&bin, &data, "Latest checkpoint location");
        let fnode = ok(&s, &format!("select pg_relation_filenode('{ix}')"));
        ok(&s, sql);
        let st = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .args(["-m", "immediate", "-w", "stop"])
            .output()
            .unwrap();
        assert!(st.status.success());
        let dump = waldump(&bin, &data, &start);
        let lines: Vec<&str> = dump.lines().collect();
        let rel = format!("/{fnode} blk ");
        // not a root split: the split page (first block) isn't block 0
        let at = lines
            .iter()
            .position(|l| {
                let first = l.split("blkref #1: rel ").nth(1).and_then(|r| {
                    let b = r.split(" blk ").nth(1)?;
                    b.split(|c: char| !c.is_ascii_digit()).next()
                });
                l.contains(pat) && l.contains(&rel) && first.is_some_and(|b| b != "0")
            })
            .unwrap_or_else(|| panic!("no {pat} of {ix} in\n{dump}"));
        let next = lines[at + 1].split("lsn: ").nth(1).unwrap();
        cut_wal(&data, next.split(',').next().unwrap());
        restart(&bin, &mut s, true);
        assert_eq!(unfinished(&s, ix), "1", "{}", lines[at]);
    }
    let check = |s: &Server| {
        let q = "select count(*), sum(id) from g1 where a @> array[4000];
                 select count(*), sum(id) from g1 where a && array[100, 4999, 104000, 100001];
                 select count(*), sum(id) from g1 where a @> array[7001];
                 select count(*), sum(id) from g2 where b @> array[0];
                 select count(*), sum(id) from g2 where b @> array[3];
                 select count(*), sum(id) from p where pt <@ box(point(10, 10), point(40, 90));
                 select count(*), sum(id) from p where pt <@ box(point(0, 0), point(100, 200))";
        let idx = ok(s, &format!("set enable_seqscan = off; {q}"));
        let seq = ok(
            s,
            &format!("set enable_indexscan = off; set enable_bitmapscan = off; {q}"),
        );
        assert_eq!(idx, seq);
        idx
    };
    let before = check(&s);
    stop(&bin, &mut s);
    restart(&bin, &mut s, false);
    assert_eq!(check(&s), before);
    ok(
        &s,
        "insert into g1 select i, array[i, i + 100000] from generate_series(1, 10000) i;
         insert into g2 select i, array[0, i % 10] from generate_series(1, 2000) i;
         insert into p select i, point(i % 100 + 0.25, i / 100) from generate_series(1, 10000) i",
    );
    let after = check(&s);
    assert_ne!(after, before);
    stop(&bin, &mut s);
    restart(&bin, &mut s, true);
    for ix in ["g1_a", "g2_b", "p_pt"] {
        assert_eq!(unfinished(&s, ix), "0", "{ix}");
    }
    ok(
        &s,
        "select gin_index_check('g1_a'), gin_index_check('g2_b')",
    );
    assert_eq!(check(&s), after);
}

/// P2-56: btree splits a stock crash left half done. Stock builds `t_k`
/// (two levels) and `r_k` (one root leaf); for each, after a checkpoint
/// it inserts more and stops with `-m immediate`, its WAL is cut right
/// after the first leaf split record (`SPLIT_L`/`SPLIT_R`, before the
/// downlink insert: into `t_k`'s parent, or `r_k`'s new root), and stock
/// recovers: one page keeps `BTP_INCOMPLETE_SPLIT` (pageinspect).
/// Ferrogres then reads through the indexes (forward and backward) what
/// seq scans read and inserts past the split pages, finishing the splits,
/// and is killed; stock replays that WAL, finds no unfinished split,
/// amcheck's `bt_index_parent_check`
/// (heapallindexed) passes and its index scans agree with its seq scans.
#[test]
fn btree_incomplete_split() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, true, next_tag());
    let data = s.dir.join("data");
    let ok = |s: &Server, sql: &str| {
        let out = s.psql(&["-qtA", "-c", sql]);
        assert!(!out.contains("ERROR"), "{sql}: {out}");
        out.trim().to_string()
    };
    ok(&s, "create extension pageinspect; create extension amcheck");
    ok(
        &s,
        "create table t (id int, k int) with (autovacuum_enabled = off);
         insert into t select i, i * 2 from generate_series(1, 20000) i;
         create index t_k on t (k);
         create table r (id int, k int) with (autovacuum_enabled = off);
         insert into r select i, i * 2 from generate_series(1, 100) i;
         create index r_k on r (k)",
    );
    // (index, its tree level after recovery, the inserts that split it)
    let work = [
        (
            "t_k",
            "1",
            "insert into t select i, i * 2 + 1 from generate_series(1, 20000) i",
        ),
        (
            "r_k",
            "0",
            "insert into r select i, i * 2 + 1 from generate_series(1, 2000) i",
        ),
    ];
    let unfinished = |s: &Server, ix: &str| {
        ok(
            s,
            &format!(
                "select count(*) from generate_series(1, pg_relation_size('{ix}') / 8192 - 1) b
                 where (bt_page_stats('{ix}', b::int)).btpo_flags & 128 <> 0"
            ),
        )
    };
    for (ix, level, sql) in work {
        ok(&s, "checkpoint");
        let start = controldata(&bin, &data, "Latest checkpoint location");
        let fnode = ok(&s, &format!("select pg_relation_filenode('{ix}')"));
        ok(&s, sql);
        let st = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .args(["-m", "immediate", "-w", "stop"])
            .output()
            .unwrap();
        assert!(st.status.success());
        let dump = waldump(&bin, &data, &start);
        let lines: Vec<&str> = dump.lines().collect();
        let rel = format!("/{fnode} blk ");
        let at = lines
            .iter()
            .position(|l| l.contains("desc: SPLIT_") && l.contains("level: 0,") && l.contains(&rel))
            .unwrap_or_else(|| panic!("no leaf split of {ix} in\n{dump}"));
        let next = lines[at + 1].split("lsn: ").nth(1).unwrap();
        cut_wal(&data, next.split(',').next().unwrap());
        restart(&bin, &mut s, true);
        assert_eq!(unfinished(&s, ix), "1", "{}", lines[at]);
        assert_eq!(
            ok(&s, &format!("select level from bt_metap('{ix}')")),
            level
        );
    }
    let check = |s: &Server| {
        let q = "select count(*), sum(id) from t where k between 100 and 3000;
                 select count(*), sum(id) from t where k = 19999;
                 select count(*), sum(k) from (select k from t order by k desc) x;
                 select count(*), sum(k) from (select k from t order by k) x;
                 select count(*), sum(id) from r where k between 50 and 150;
                 select count(*), sum(k) from (select k from r order by k desc) x";
        let idx = ok(
            s,
            &format!("set enable_seqscan = off; set enable_bitmapscan = off; {q}"),
        );
        let seq = ok(
            s,
            &format!("set enable_indexscan = off; set enable_bitmapscan = off; {q}"),
        );
        assert_eq!(idx, seq);
        idx
    };
    let before = check(&s);
    stop(&bin, &mut s);
    restart(&bin, &mut s, false);
    assert_eq!(check(&s), before);
    ok(
        &s,
        "insert into t select i, i * 2 from generate_series(1, 20000) i;
         insert into r select i, i * 2 from generate_series(1, 500) i",
    );
    let after = check(&s);
    assert_ne!(after, before);
    // a crash: stock replays ferrogres's WAL of the finished splits
    let mut child = s.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let seen = std::fs::read_to_string(s.dir.join("log")).unwrap().len();
    restart(&bin, &mut s, true);
    let log = std::fs::read_to_string(s.dir.join("log")).unwrap();
    assert!(log[seen..].contains("redo starts at"), "{log}");
    for ix in ["t_k", "r_k"] {
        assert_eq!(unfinished(&s, ix), "0", "{ix}");
    }
    ok(
        &s,
        "select bt_index_parent_check('t_k', true), bt_index_parent_check('r_k', true)",
    );
    assert_eq!(check(&s), after);
}

/// Cut `data`'s WAL at `lsn` (`X/Y`), as if a crash came before the
/// record there was written: zero the rest of its segment and remove the
/// later ones.
fn cut_wal(data: &Path, lsn: &str) {
    use std::os::unix::fs::FileExt;
    let (hi, lo) = lsn.split_once('/').unwrap();
    let lsn = u64::from_str_radix(hi, 16).unwrap() << 32 | u64::from_str_radix(lo, 16).unwrap();
    let seg_size = 16u64 << 20;
    let segno = lsn / seg_size;
    let name = format!("{:08X}{:08X}{:08X}", 1, segno / 256, segno % 256);
    let wal = data.join("pg_wal");
    for e in std::fs::read_dir(&wal).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.len() == 24 && n.chars().all(|c| c.is_ascii_hexdigit()) && n > name {
            std::fs::remove_file(e.path()).unwrap();
        }
    }
    let off = lsn % seg_size;
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(wal.join(&name))
        .unwrap();
    f.write_all_at(&vec![0u8; (seg_size - off) as usize], off)
        .unwrap();
}

/// `sql/brin.sql` (P4-5: BRIN minmax and inclusion opclasses: builds,
/// inserts, bitmap scans, summarize and desummarize functions, VACUUM,
/// REINDEX, TRUNCATE, plans, errors) through `difftest`, simple and
/// extended protocol: zero differences.
#[test]
fn brin() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/brin.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "brin.sql", &opts, &mut out).unwrap();
        assert!(sum.statements > 100, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// The pages of BRIN index `name` in `s`'s folder (after a checkpoint),
/// with `pd_lsn`, `pd_checksum` and the free space of regular pages (old
/// bytes) blanked.
fn brin_pages(s: &Server, name: &str) -> Vec<Vec<u8>> {
    let q = format!(
        "select (select oid from pg_database where datname = 'postgres') || '/' || relfilenode \
         from pg_class where relname = '{name}'"
    );
    let out = s.psql(&["-q", "-c", "checkpoint", "-A", "-t", "-c", &q]);
    let path = s.dir.join("data/base").join(out.trim());
    let file = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let u16_at = |p: &[u8], i: usize| u16::from_le_bytes([p[i], p[i + 1]]) as usize;
    file.chunks(8192)
        .map(|p| {
            let mut p = p.to_vec();
            p[..10].fill(0);
            let (lower, upper) = (u16_at(&p, 12), u16_at(&p, 14));
            // BRIN_PAGETYPE_REGULAR
            if u16_at(&p, 8192 - 2) == 0xF093 && lower >= 24 && lower <= upper {
                p[lower..upper].fill(0);
            }
            p
        })
        .collect()
}

/// P4-5: BRIN index files are stock's. `sql/brin_oracle.sql` (builds,
/// widened and moved summaries, a revmap past one page, summarize and
/// desummarize, VACUUM) on stock and on ferrogres gives the same index
/// pages (all bytes but LSN, checksum and free space). Stock opens our
/// folder and scans as in its own (`sql/brin_oracle_check.sql`); then
/// ferrogres opens stock's folder, both add rows to the other's indexes
/// (`sql/brin_oracle_more.sql`), and each scans the same.
#[test]
fn brin_index_files() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "brin_oracle.sql"]);
        assert!(!out.contains("ERROR") && !out.contains(" f\n"), "{out}");
    }
    for name in [
        "bo_id", "bo_incl", "bo_long", "bw_a", "bo_bloom", "bo_multi",
    ] {
        let (want, got) = (brin_pages(&stock, name), brin_pages(&ours, name));
        assert!(want.len() >= 3, "{name}: {} pages", want.len());
        assert_eq!(want.len(), got.len(), "{name}: page count");
        for (blk, (w, g)) in want.iter().zip(&got).enumerate() {
            let at = w.iter().zip(g).position(|(a, b)| a != b);
            assert!(
                at.is_none(),
                "{name} block {blk} differs at byte {at:?}\nstock {:02x?}\nours  {:02x?}",
                at.map(|a| &w[a.saturating_sub(40)..a + 40]),
                at.map(|a| &g[a.saturating_sub(40)..a + 40])
            );
        }
    }
    let check = |s: &Server| s.psql(&["-f", "brin_oracle_check.sql"]);
    let want = check(&stock);
    assert!(!want.contains("ERROR") && want.contains("lossy="), "{want}");
    stock_on_our_folder(&bin, &mut ours);
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    // ferrogres on stock's folder, stock on ours
    stop(&bin, &mut stock);
    restart(&bin, &mut stock, false);
    for s in [&stock, &ours] {
        let out = s.psql(&["-q", "-f", "brin_oracle_more.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let (want, got) = (check(&ours), check(&stock));
    assert!(!want.contains("ERROR"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
    stop(&bin, &mut stock);
    start_stock_on(&bin, &stock);
    let got = check(&stock);
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P4-5: the BRIN WAL records (and full-page images) of builds, inserts,
/// summarizing, desummarizing, a revmap extension and VACUUM are stock's,
/// as `pg_waldump` shows them (rmgr, lengths, record type).
#[test]
fn brin_wal_records_match_stock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let setup = [
        "-c",
        "create table b (id int4, t text, r int4range, pad text) with (autovacuum_enabled = off)",
        "-c",
        "insert into b select i, 'w' || i, int4range(i, i + 5), repeat('p', 400) \
         from generate_series(1, 2000) i",
        "-c",
        "create table bw (a int4, pad text) with (autovacuum_enabled = off)",
        "-c",
        "insert into bw select i, repeat('z', 900) from generate_series(1, 11000) i",
        "-c",
        "create unlogged table bu (a int4)",
    ];
    let work = [
        "-c",
        "create index b_id on b using brin (id, t) with (pages_per_range = 2)",
        "-c",
        "create index b_r on b using brin (r)",
        "-c",
        "create index b_bloom on b using brin (id int4_bloom_ops(n_distinct_per_range = 50), t text_bloom_ops) \
         with (pages_per_range = 4)",
        "-c",
        "create index b_multi on b using brin (id int4_minmax_multi_ops(values_per_range = 8)) \
         with (pages_per_range = 4)",
        "-c",
        "insert into b select i, 'v' || i, null, repeat('p', 400) from generate_series(2001, 2300) i",
        "-c",
        "select brin_summarize_new_values('b_id')",
        "-c",
        "insert into b select -i, repeat(md5(i::text), 20), int4range(-i, i), repeat('q', 400) \
         from generate_series(1, 20) i",
        "-c",
        "select brin_desummarize_range('b_id', 0)",
        "-c",
        "vacuum b",
        "-c",
        "create index bw_a on bw using brin (a) with (pages_per_range = 1)",
        "-c",
        "create index bu_a on bu using brin (a)",
        "-c",
        "insert into bu select generate_series(1, 10)",
    ];
    let mut dumps = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let out = s.psql(&setup);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        restart(&bin, s, is_stock);
        let data = s.dir.join("data");
        let start = controldata(&bin, &data, "Latest checkpoint location");
        let out = s.psql(&work);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, s);
        let wd = waldump(&bin, &data, &start);
        let records: String = (wd.lines())
            .filter_map(|l| {
                let rmgr = l.split_whitespace().nth(1).unwrap_or("");
                let lens = (l.split("(rec/tot):").nth(1))
                    .and_then(|r| r.split(',').next())
                    .unwrap_or("")
                    .replace(' ', "");
                let desc = l.split("desc: ").nth(1).unwrap_or("");
                let kind = desc.split_whitespace().next().unwrap_or("");
                (rmgr == "BRIN").then(|| format!("{rmgr} {lens} {kind}\n"))
            })
            .collect();
        dumps.push(records);
    }
    for kind in [
        "CREATE_INDEX",
        "INSERT",
        "UPDATE",
        "SAMEPAGE_UPDATE",
        "REVMAP_EXTEND",
        "DESUMMARIZE",
    ] {
        assert!(
            dumps[0].contains(&format!(" {kind}\n")),
            "stock has no {kind}:\n{}",
            dumps[0]
        );
    }
    assert!(dumps[0] == dumps[1], "{}", first_diff(&dumps[0], &dumps[1]));
}

/// P4-5: BRIN builds, inserts, summarizing and VACUUM
/// (`sql/brin_oracle.sql`, then `sql/brin_oracle_more.sql`) after a
/// checkpoint, then a crash: stock recovers ferrogres's WAL and ferrogres
/// stock's (`-m immediate`), and both scan (`sql/brin_oracle_check.sql`)
/// as a stock that ran cleanly.
#[test]
fn brin_wal_recovery() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut ours, stock_crashed, clean) = std::thread::scope(|s| {
        let a = s.spawn(|| Server::start(&bin, false, next_tag()));
        let b = s.spawn(|| Server::start(&bin, true, next_tag()));
        let c = s.spawn(|| Server::start(&bin, true, next_tag()));
        (a.join().unwrap(), b.join().unwrap(), c.join().unwrap())
    });
    let mut stock_crashed = stock_crashed;
    for s in [&ours, &stock_crashed, &clean] {
        let out = s.psql(&[
            "-q",
            "-c",
            "checkpoint",
            "-f",
            "brin_oracle.sql",
            "-f",
            "brin_oracle_more.sql",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(stock_crashed.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    restart(&bin, &mut stock_crashed, false);
    let check = |s: &Server| s.psql(&["-f", "brin_oracle_check.sql"]);
    let want = check(&clean);
    assert!(!want.contains("ERROR"), "{want}");
    for s in [&ours, &stock_crashed] {
        let got = check(s);
        assert!(
            want == got,
            "{}: {}",
            s.dir.display(),
            first_diff(&want, &got)
        );
    }
}

/// P8-4d: contrib/bloom on the extension API (`sql/bloom_wal.sql`) after a
/// checkpoint, then a crash: stock recovers ferrogres's generic WAL and
/// ferrogres stock's (`-m immediate`), and both scan
/// (`sql/bloom_wal_check.sql`) as a stock that ran cleanly. The generic
/// records (deltas and images) are stock's, as `pg_waldump` shows them.
#[test]
fn bloom_wal_recovery() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut ours, stock_crashed, clean) = std::thread::scope(|s| {
        let a = s.spawn(|| Server::start(&bin, false, next_tag()));
        let b = s.spawn(|| Server::start(&bin, true, next_tag()));
        let c = s.spawn(|| Server::start(&bin, true, next_tag()));
        (a.join().unwrap(), b.join().unwrap(), c.join().unwrap())
    });
    let mut stock_crashed = stock_crashed;
    let mut starts = Vec::new();
    for s in [&ours, &stock_crashed, &clean] {
        let out = s.psql(&[
            "-q",
            "-c",
            "create extension bloom",
            "-c",
            "create unlogged table blu (i int4, t text)",
            "-c",
            "create index blu_idx on blu using bloom (i, t)",
            "-c",
            "checkpoint",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        let data = s.dir.join("data");
        starts.push(controldata(&bin, &data, "Latest checkpoint location"));
        let out = s.psql(&["-q", "-f", "bloom_wal.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    // the generic records of the same work, stock's and ours
    let generic = |s: &Server, start: &str| -> String {
        (waldump(&bin, &s.dir.join("data"), start).lines())
            .filter(|l| l.split_whitespace().nth(1) == Some("Generic"))
            .map(|l| {
                let lens = (l.split("(rec/tot):").nth(1))
                    .and_then(|r| r.split(',').next())
                    .unwrap_or("")
                    .replace(' ', "");
                format!("{lens}\n")
            })
            .collect()
    };
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(stock_crashed.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    let (want, got) = (
        generic(&stock_crashed, &starts[1]),
        generic(&ours, &starts[0]),
    );
    assert!(want.lines().count() > 20, "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    restart(&bin, &mut stock_crashed, false);
    let check = |s: &Server| s.psql(&["-f", "bloom_wal_check.sql"]);
    let want = check(&clean);
    assert!(
        !want.contains("ERROR") && want.contains("Bitmap Index Scan on bl_idx"),
        "{want}"
    );
    for s in [&ours, &stock_crashed] {
        let got = check(s);
        assert!(
            want == got,
            "{}: {}",
            s.dir.display(),
            first_diff(&want, &got)
        );
    }
}

/// `sql/wal_check.sql` without its amcheck part (which creates the
/// extension), and that part followed by `drop extension amcheck`.
fn wal_check_ours() -> (String, String) {
    let all = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sql/wal_check.sql"),
    )
    .unwrap();
    let from = all.find("create extension amcheck;").unwrap();
    let to = all.find("set enable_seqscan").unwrap();
    (
        format!("{}{}", &all[..from], &all[to..]),
        format!("{}drop extension amcheck;\n", &all[from..to]),
    )
}

/// psql `-f` of `sql` (written next to `s`'s data folder).
fn psql_sql(s: &Server, name: &str, sql: &str) -> String {
    let path = s.dir.join(name);
    std::fs::write(&path, sql).unwrap();
    s.psql(&["-f", path.to_str().unwrap()])
}

/// P2-3a: `sql/wal.sql` (with a checkpoint in the middle) on ferrogres,
/// SIGKILLed; ferrogres restarts, replays its WAL and shows what stock
/// shows after running it cleanly. Then a clean shutdown, and stock opens
/// the folder without recovery and agrees, amcheck included.
#[test]
fn we_recover_our_wal() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    let want = stock.psql(&["-f", "wal.sql"]);
    let got = ours.psql(&["-f", "wal.sql"]);
    assert!(want == got, "{}", first_diff(&want, &got));
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    restart(&bin, &mut ours, false);
    let (sql, amcheck) = wal_check_ours();
    let want = psql_sql(&stock, "c.sql", &sql);
    let got = psql_sql(&ours, "c.sql", &sql);
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
    // our own amcheck of the indexes we replayed
    let got = psql_sql(&ours, "a.sql", &amcheck);
    assert!(
        !got.contains("ERROR") && got.contains("gin_index_check"),
        "{got}"
    );
    stop(&bin, &mut ours);
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(!log.contains("redo starts at"), "{log}");
    let check = |s: &Server| -> String {
        (s.psql(&["-f", "wal_check.sql"]).lines())
            .filter(|l| !l.contains("despite IgnoreSystemIndexes"))
            .map(|l| format!("{l}\n"))
            .collect()
    };
    let (want, got) = (check(&stock), check(&ours));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P2-77: kill the server (injection point, storage::injection) while
/// VACUUM FULL of a mapped catalog is at each step of the relmap switch;
/// the restart must recover and the catalogs read fine, for ours and for
/// stock reading the folder after a clean stop. Needs `--features injection-points`.
#[cfg(feature = "injection-points")]
#[test]
fn crash_in_mapped_catalog_rewrite() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    for (point, rel) in [
        ("relmap-after-wal", "pg_class"),
        ("relmap-after-file-write", "pg_class"),
        ("commit-before-record", "pg_class"),
        ("relmap-after-wal", "pg_attribute"),
        ("relmap-after-file-write", "pg_attribute"),
        ("commit-before-record", "pg_attribute"),
    ] {
        let mut s = Server::start(&bin, false, next_tag());
        let out = s.psql(&[
            "-c",
            "create table t1 (id int); insert into t1 select generate_series(1, 50); create table t2 (a text)",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        let count = "select (select count(*) from pg_class)::text || ' ' || (select count(*) from pg_attribute)";
        let before = s.psql(&["-Atc", count]).trim().to_string();
        stop(&bin, &mut s);
        // Ours, the point set to kill.
        let _ = std::fs::remove_file(s.socket());
        let mut cmd = spawn_ours_cmd(&s);
        cmd.env("FERROGRES_TEST_INJECT", format!("{point}=kill"));
        s.child = Some(cmd.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(60);
        while !s.socket().exists() {
            assert!(Instant::now() < deadline, "ferrogres did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = s.psql(&["-c", &format!("vacuum full {rel}")]);
        let st = s.child.take().unwrap().wait().unwrap();
        assert!(!st.success(), "{point} {rel}: server survived");
        restart(&bin, &mut s, false);
        let out = s.psql(&["-Atc", &format!("{count}; select count(*) from t1")]);
        assert_eq!(out, format!("{before}\n50\n"), "{point} {rel}");
        let out = s.psql(&["-c", &format!("vacuum full {rel}")]);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, &mut s);
        restart(&bin, &mut s, true);
        let out = s.psql(&["-Atc", &format!("{count}; select count(*) from t1")]);
        assert_eq!(out, format!("{before}\n50\n"), "stock after {point} {rel}");
        stop(&bin, &mut s);
    }
}

/// P2-76: a failed fsync is a PANIC, and like stock's postmaster the
/// server ends every session (stock's crash WARNING), runs crash recovery
/// in-process and takes connections again; connections meanwhile get
/// "the database system is in recovery mode". With restart_after_crash
/// off it exits nonzero instead, and the next start recovers.
#[cfg(feature = "injection-points")]
#[test]
fn panic_restarts_into_recovery() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let out = s.psql(&[
        "-c",
        "create table t (id int); insert into t select generate_series(1, 100); checkpoint",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    let path = s.psql(&["-Atc", "select pg_relation_filepath('t')"]);
    let path = path.trim().to_string();
    stop(&bin, &mut s);
    // Ours with the table's next fsync failing (main.rs test_faults).
    let spawn = |s: &mut Server, args: &[&str]| {
        let _ = std::fs::remove_file(s.socket());
        let mut cmd = spawn_ours_cmd(s);
        cmd.args(args).env("FERROGRES_TEST_FAIL_FSYNC", &path);
        s.child = Some(cmd.spawn().unwrap());
        let deadline = Instant::now() + Duration::from_secs(60);
        while !s.socket().exists() {
            assert!(Instant::now() < deadline, "ferrogres did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    spawn(&mut s, &[]);
    let (_idle, mut idle) = s.connect();
    until_ready(&mut idle);
    let out = s.psql(&["-c", "insert into t select generate_series(101, 200)"]);
    assert_eq!(out, "INSERT 0 100\n");
    // Counters of this run (P2-78: a crash restart discards them).
    let ins = "select n_tup_ins from pg_stat_user_tables where relname = 't'";
    assert_eq!(s.psql(&["-Atc", ins]), "100\n");
    let out = s.psql(&["-c", "checkpoint"]);
    let want = format!("PANIC:  could not fsync file \"{path}\": Input/output error");
    assert!(out.contains(&want), "{out}");
    // Connections during the restart are refused like stock's.
    let mut refused = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "no restart");
        let (_w, mut r) = s.connect();
        let m = wire::read_backend(&mut r).unwrap();
        if !matches!(m, B::ErrorResponse(_)) {
            break;
        }
        assert_eq!(field(&m, b'C').as_deref(), Some("57P03"), "{m:?}");
        assert_eq!(
            field(&m, b'M').as_deref(),
            Some("the database system is in recovery mode")
        );
        refused += 1;
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(refused > 0, "no connection saw the restart");
    // The idle session got stock's crash WARNING, then the connection ended.
    let m = wire::read_backend(&mut idle).unwrap();
    assert_eq!(field(&m, b'S').as_deref(), Some("WARNING"), "{m:?}");
    assert_eq!(field(&m, b'C').as_deref(), Some("57P02"));
    assert_eq!(
        field(&m, b'M').as_deref(),
        Some("terminating connection because of crash of another server process")
    );
    assert!(field(&m, b'H').is_some_and(|h| h.starts_with("In a moment")));
    assert!(wire::read_backend(&mut idle).is_err());
    // Same process, rows from before the PANIC replayed, writes work.
    assert!(s.child.as_mut().unwrap().try_wait().unwrap().is_none());
    let out = s.psql(&["-Atc", "insert into t values (201); select count(*) from t"]);
    assert_eq!(out, "INSERT 0 1\n201\n");
    // Statistics were reset by the restart, as in stock (only the row
    // inserted since counts).
    assert_eq!(s.psql(&["-Atc", ins]), "1\n");
    stop(&bin, &mut s);
    let log = std::fs::read_to_string(s.dir.join("ferro.log")).unwrap();
    assert!(
        log.contains("LOG:  database system was interrupted; last known up at 20"),
        "{log}"
    );
    assert!(
        log.contains("LOG:  server process (PID ")
            && log.contains(") was terminated by signal 6: Aborted"),
        "{log}"
    );
    for l in [
        "LOG:  terminating any other active server processes",
        "LOG:  all server processes terminated; reinitializing",
        "LOG:  database system was not properly shut down; automatic recovery in progress",
    ] {
        assert!(log.contains(l), "{l}\n{log}");
    }

    // restart_after_crash = off: the PANIC ends the server.
    spawn(&mut s, &["-c", "restart_after_crash=off"]);
    let out = s.psql(&["-c", "insert into t values (202)"]);
    assert_eq!(out, "INSERT 0 1\n");
    let out = s.psql(&["-c", "checkpoint"]);
    assert!(out.contains(&want), "{out}");
    let st = s.child.take().unwrap().wait().unwrap();
    assert_eq!(st.code(), Some(1));
    let log = std::fs::read_to_string(s.dir.join("ferro.log")).unwrap();
    assert!(
        log.contains("LOG:  shutting down because \"restart_after_crash\" is off"),
        "{log}"
    );
    restart(&bin, &mut s, false);
    let out = s.psql(&["-Atc", "select count(*) from t"]);
    assert_eq!(out, "202\n");
}

/// P2-78: a session blocked writing to a client that doesn't read can't see
/// the crash flag; stock SIGKILLs it after 5 s. The restart shuts down its
/// socket and carries on instead of exiting.
#[cfg(feature = "injection-points")]
#[test]
fn crash_restart_with_blocked_session() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let out = s.psql(&[
        "-c",
        "create table t (id int); insert into t select generate_series(1, 100); checkpoint",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    let path = s.psql(&["-Atc", "select pg_relation_filepath('t')"]);
    let path = path.trim().to_string();
    stop(&bin, &mut s);
    let _ = std::fs::remove_file(s.socket());
    let mut cmd = spawn_ours_cmd(&s);
    cmd.env("FERROGRES_TEST_FAIL_FSYNC", &path);
    s.child = Some(cmd.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    while !s.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    // A client that asks for ~1 GB and never reads it.
    let (mut w, mut stuck) = s.connect();
    until_ready(&mut stuck);
    F::Query("select repeat('x', 1000) from generate_series(1, 1000000)".into())
        .write(&mut w)
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let out = s.psql(&["-c", "insert into t select generate_series(101, 200)"]);
    assert_eq!(out, "INSERT 0 100\n");
    let out = s.psql(&["-c", "checkpoint"]);
    assert!(out.contains("PANIC:"), "{out}");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "no restart");
        let (_w, mut r) = s.connect();
        if !matches!(wire::read_backend(&mut r).unwrap(), B::ErrorResponse(_)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(s.child.as_mut().unwrap().try_wait().unwrap().is_none());
    let out = s.psql(&["-Atc", "select count(*) from t"]);
    assert_eq!(out, "200\n");
    drop((w, stuck));
    stop(&bin, &mut s);
    // (Whether the socket shutdown wakes the blocked write, or the thread
    // is abandoned, depends on the OS; either way the restart went on.)
}

/// P9-9: a full disk (`FERROGRES_TEST_DISK_FULL` switch file). Extending a
/// table is an ERROR like stock's mdzeroextend ("could not extend file",
/// HINT, SQLSTATE 53100) and the server carries on; a WAL segment that
/// can't be made is a PANIC and a crash restart. Once space is back the
/// committed rows are all there, the failed ones aren't, amcheck is clean,
/// and writes work again.
#[cfg(feature = "injection-points")]
#[test]
fn disk_full_wal_and_data() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    // no recycled segments: the next one must be made
    let out = s.psql(&["-c", "alter system set wal_recycle = off"]);
    assert!(!out.contains("ERROR"), "{out}");
    stop(&bin, &mut s);
    let switch = s.dir.join("disk-full");
    let _ = std::fs::remove_file(s.socket());
    let mut cmd = spawn_ours_cmd(&s);
    cmd.env("FERROGRES_TEST_DISK_FULL", &switch);
    s.child = Some(cmd.spawn().unwrap());
    let deadline = Instant::now() + Duration::from_secs(60);
    while !s.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let out = s.psql(&[
        "-c",
        "create extension amcheck",
        "-c",
        "create table t (id int primary key, pad text)",
        "-c",
        "insert into t select g, repeat('x', 100) from generate_series(1, 1000) g",
        // the visibility map exists before the disk fills
        "-c",
        "vacuum t",
        "-c",
        "select pg_switch_wal() is not null",
        "-c",
        "checkpoint",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    std::fs::write(&switch, "").unwrap();

    // data: an ERROR, the session goes on
    let out = s.psql(&[
        "-v",
        "VERBOSITY=verbose",
        "-c",
        "insert into t select g, repeat('x', 500) from generate_series(1001, 100000) g",
        "-c",
        "select 'still here'",
    ]);
    // (a scan now would prune the failed rows and pin the visibility map,
    // which needs space too: stock's heap_page_prune_opt does the same)
    assert!(
        out.contains("ERROR:  53100: could not extend file \"base/")
            && out.contains("\": No space left on device\nHINT:  Check free disk space.")
            && out.contains("still here"),
        "{out}"
    );

    // WAL: the next segment can't be made
    let out = s.psql(&[
        "-c",
        "select pg_switch_wal() is not null",
        "-c",
        "delete from t where id = 1",
    ]);
    assert!(
        out.contains("PANIC:  could not write to file \"pg_wal/")
            && out.contains("No space left on device"),
        "{out}"
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        assert!(Instant::now() < deadline, "no restart");
        let (_w, mut r) = s.connect();
        if !matches!(wire::read_backend(&mut r), Ok(B::ErrorResponse(_)) | Err(_)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(s.child.as_mut().unwrap().try_wait().unwrap().is_none());
    // still full after the restart
    let out = s.psql(&[
        "-c",
        "insert into t select g, repeat('x', 500) from generate_series(1001, 100000) g",
    ]);
    assert!(out.contains("could not extend file"), "{out}");

    // space is back
    std::fs::remove_file(&switch).unwrap();
    let out = s.psql(&[
        "-At",
        "-c",
        "select count(*), min(id), max(id) from t",
        "-c",
        "select bt_index_check('t_pkey', true)",
        "-c",
        "select count(*) from verify_heapam('t')",
        "-c",
        "insert into t select g, repeat('x', 500) from generate_series(1001, 5000) g",
        "-c",
        "checkpoint",
        "-c",
        "select count(*) from t",
    ]);
    assert_eq!(out, "1000|1|1000\n\n0\nINSERT 0 4000\nCHECKPOINT\n5000\n");
    stop(&bin, &mut s);
}

/// P2-3b: like [`we_recover_stock_wal`], with the records of the other
/// rmgrs stock's plain workloads write: `wal_compression = pglz` full-page
/// images, CREATE DATABASE (WAL_LOG strategy), sequences, VACUUM deleting
/// btree pages (half-dead, unlink, META_CLEANUP), and FOR SHARE from two
/// transactions (a multixact).
#[test]
fn we_recover_stock_rmgrs() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut crashed, clean) = std::thread::scope(|s| {
        let a = s.spawn(|| Server::start(&bin, true, next_tag()));
        let b = s.spawn(|| Server::start(&bin, true, next_tag()));
        (a.join().unwrap(), b.join().unwrap())
    });
    let work = [
        "-c",
        "alter system set wal_compression = pglz",
        "-c",
        "select pg_reload_conf()",
        "-c",
        "create table t (a int primary key, b text)",
        "-c",
        "insert into t select g, 'v' || g from generate_series(1, 1000) g",
        "-c",
        "checkpoint",
        "-c",
        "create database d2",
        "-c",
        "create sequence s",
        "-c",
        "select nextval('s') from generate_series(1, 50) offset 49",
        "-c",
        "create sequence s2 cache 5",
        "-c",
        "select nextval('s2')",
        "-c",
        "alter sequence s restart with 1000",
        "-c",
        "select setval('s2', 77)",
        "-c",
        "create table v (a int primary key)",
        "-c",
        "insert into v select generate_series(1, 20000)",
        "-c",
        "delete from v where a > 100",
        "-c",
        "vacuum v",
        "-c",
        "insert into t select g, md5(g::text) from generate_series(1001, 5000) g",
    ];
    for s in [&crashed, &clean] {
        let out = s.psql(&work);
        assert!(!out.contains("ERROR"), "{out}");
        // Two lockers of the same rows: a multixact xmax.
        std::thread::scope(|sc| {
            let a = sc.spawn(|| {
                s.psql(&[
                    "-c",
                    "begin; select * from t where a < 3 for share; select pg_sleep(1); commit",
                ])
            });
            std::thread::sleep(Duration::from_millis(300));
            let b = s.psql(&["-c", "begin; select * from t where a < 3 for share; commit"]);
            let a = a.join().unwrap();
            assert!(!a.contains("ERROR") && !b.contains("ERROR"), "{a}{b}");
        });
    }
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(crashed.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    restart(&bin, &mut crashed, false);
    let check = [
        "-c",
        "select count(*), sum(a), sum(length(b)) from t",
        "-c",
        "select count(*), sum(a) from v",
        "-c",
        "select last_value, is_called from s",
        "-c",
        "select last_value, is_called from s2",
        "-c",
        "select a, xmax <> '0' as locked from t where a < 4 order by a",
        "-c",
        "set enable_seqscan = off",
        "-c",
        "select count(*) from v where a > 50",
        "-c",
        "\\c d2",
        "-c",
        "select count(*) from pg_class",
    ];
    let (want, got) = (clean.psql(&check), crashed.psql(&check));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
    stop(&bin, &mut crashed);
    restart(&bin, &mut crashed, true);
    let log = std::fs::read_to_string(crashed.dir.join("log")).unwrap();
    assert!(!log.contains("redo starts at"), "{log}");
    let mut check = check.to_vec();
    check.splice(
        0..0,
        [
            "-c",
            "create extension amcheck",
            "-c",
            "select bt_index_check('t_pkey', true), bt_index_check('v_pkey', true)",
            "-c",
            "select m.mode from t, pg_get_multixact_members(t.xmax) m where a = 1",
            "-c",
            "checkpoint",
            "-c",
            "select next_multixact_id, next_multi_offset from pg_control_checkpoint()",
            "-c",
            "select nextval('s'), nextval('s2')",
        ],
    );
    let (want, got) = (clean.psql(&check), crashed.psql(&check));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P2-3b: full-page images a stock server compressed with
/// `wal_compression = zstd` (updates right after a checkpoint) are restored
/// by crash recovery.
#[test]
fn we_recover_stock_zstd_fpi() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut crashed, clean) = std::thread::scope(|s| {
        let a = s.spawn(|| Server::start(&bin, true, next_tag()));
        let b = s.spawn(|| Server::start(&bin, true, next_tag()));
        (a.join().unwrap(), b.join().unwrap())
    });
    let work = [
        "-c",
        "alter system set wal_compression = zstd",
        "-c",
        "select pg_reload_conf()",
        "-c",
        "create table t (a int primary key, b text)",
        "-c",
        "insert into t select g, 'v' || g from generate_series(1, 2000) g",
        "-c",
        "checkpoint",
        "-c",
        "update t set b = b || 'x' where a % 3 = 0",
        "-c",
        "delete from t where a % 7 = 0",
    ];
    for s in [&crashed, &clean] {
        let out = s.psql(&work);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(crashed.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    restart(&bin, &mut crashed, false);
    let check = ["-c", "select count(*), sum(a), sum(length(b)) from t"];
    let (want, got) = (clean.psql(&check), crashed.psql(&check));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// Turn on prepared transactions (`max_prepared_transactions = 10`):
/// configure, then restart.
fn enable_2pc(bin: &Path, s: &mut Server, stock: bool) {
    use std::io::Write;
    let conf = s.dir.join("data/postgresql.conf");
    let mut f = std::fs::OpenOptions::new().append(true).open(conf).unwrap();
    writeln!(f, "max_prepared_transactions = 10").unwrap();
    stop(bin, s);
    restart(bin, s, stock);
}

/// P2-3b: `sql/twophase_wal.sql` prepares transactions before and after a
/// checkpoint (subtransactions, a row lock in a multixact, DDL, DROP
/// TABLE), then a crash: ferrogres recovers stock's WAL, stock recovers
/// ferrogres's, ferrogres recovers its own. Each shows the transactions
/// still prepared with their locks held (`sql/twophase_wal_check.sql`) as
/// a stock that ran cleanly, then commits or rolls them back
/// (`sql/twophase_wal_finish.sql`) and prepares one more. Ferrogres shuts
/// down with two still prepared; stock opens its folders with no redo and
/// commits them.
#[test]
fn twophase_wal_recovery() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut a, mut b, mut c, mut clean) = std::thread::scope(|s| {
        let a = s.spawn(|| Server::start(&bin, true, next_tag()));
        let b = s.spawn(|| Server::start(&bin, false, next_tag()));
        let c = s.spawn(|| Server::start(&bin, false, next_tag()));
        let d = s.spawn(|| Server::start(&bin, true, next_tag()));
        (
            a.join().unwrap(),
            b.join().unwrap(),
            c.join().unwrap(),
            d.join().unwrap(),
        )
    });
    for (s, stock) in [
        (&mut a, true),
        (&mut b, false),
        (&mut c, false),
        (&mut clean, true),
    ] {
        enable_2pc(&bin, s, stock);
        let out = s.psql(&["-q", "-f", "twophase_wal.sql"]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    // the crashes
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(a.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    for s in [&mut b, &mut c] {
        let mut child = s.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
    }
    restart(&bin, &mut a, false);
    start_stock_on(&bin, &b);
    restart(&bin, &mut c, false);
    let log = std::fs::read_to_string(b.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    let check = |s: &Server| s.psql(&["-f", "twophase_wal_check.sql"]);
    let want = check(&clean);
    assert!(
        want.contains(" p6 ") && want.contains("lock timeout"),
        "{want}"
    );
    for (i, s) in [&a, &b, &c].into_iter().enumerate() {
        let got = check(s);
        assert!(want == got, "{i}: {}", first_diff(&want, &got));
    }
    let finish = |s: &Server| {
        s.psql(&[
            "-f",
            "twophase_wal_finish.sql",
            "-c",
            "begin; insert into t values (5001, 'p7'); prepare transaction 'p7'",
        ])
    };
    let want = finish(&clean);
    assert!(want.contains("does not exist"), "{want}");
    for s in [&a, &b, &c] {
        let got = finish(s);
        assert!(want == got, "{}", first_diff(&want, &got));
    }
    let end = |s: &Server| {
        s.psql(&[
            "-c",
            "select gid, owner, database from pg_prepared_xacts order by gid",
            "-c",
            "commit prepared 'p3'",
            "-c",
            "commit prepared 'p7'",
            "-c",
            "select count(*), sum(a) from t",
        ])
    };
    let want = end(&clean);
    for s in [&mut a, &mut c] {
        stop(&bin, s);
        restart(&bin, s, true);
        let log = std::fs::read_to_string(s.dir.join("log")).unwrap();
        assert!(!log.contains("redo starts at"), "{log}");
        let got = end(s);
        assert!(want == got, "{}", first_diff(&want, &got));
    }
}

/// P2-54: a SERIALIZABLE transaction prepared before a restart keeps its
/// SIREAD locks and is assumed to have rw-edges in and out
/// (predicate.c `predicatelock_twophase_recover`): a serializable reader
/// of its insert then fails, as in stock (before the restart it doesn't).
/// Each server restores what the other prepared: the records name
/// relations by OID, so the SIREAD lock lands on the right relation.
#[test]
fn twophase_serializable_restart() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    // prepared by stock or ours, restored by stock or ours
    let run = |stock: bool, restore_stock: bool| {
        let mut s = Server::start(&bin, stock, next_tag());
        enable_2pc(&bin, &mut s, stock);
        let out = s.psql(&[
            "-c",
            "create table r (a int)",
            "-c",
            "create table w (a int)",
            "-c",
            "truncate r", // a relfilenode other than its OID
            "-c",
            "begin isolation level serializable",
            "-c",
            "select * from r",
            "-c",
            "insert into w values (1)",
            "-c",
            "prepare transaction 'p'",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        stop(&bin, &mut s);
        restart(&bin, &mut s, restore_stock);
        s.psql(&[
            "-c",
            "select locktype, relation::regclass, mode, pid, \
             virtualtransaction = '-1/' || (select transaction from pg_prepared_xacts) as vxid \
             from pg_locks where mode = 'SIReadLock'",
            "-c",
            "begin isolation level serializable",
            "-c",
            "select * from w",
            "-c",
            "rollback",
            "-c",
            "commit prepared 'p'",
            "-c",
            "select * from w",
        ])
    };
    let [want, got @ ..] = std::thread::scope(|sc| {
        [(true, true), (false, false), (false, true), (true, false)]
            .map(|(p, r)| sc.spawn(move || run(p, r)))
            .map(|h| h.join().unwrap())
    });
    assert!(
        want.contains("could not serialize access") && want.contains(" r "),
        "{want}"
    );
    for (i, got) in got.iter().enumerate() {
        assert!(&want == got, "{i}: {}", first_diff(&want, got));
    }
}

/// P2-3b: stock, its next xid and multixact moved two segments on with
/// `pg_resetwal`, freezes every database after a checkpoint, which
/// truncates `pg_xact` and `pg_multixact/offsets` (`CLOG_TRUNCATE`,
/// `XLOG_MULTIXACT_TRUNCATE_ID`); it crashes, and the removed segments are
/// put back as if it crashed before unlinking them, and `pg_control`'s
/// max_connections as before the `XLOG_PARAMETER_CHANGE` of the restart
/// in between. Ferrogres's recovery removes the segments again, keeps the
/// rest, and takes the setting from the record; then stock opens the
/// folder with no redo and sees the same rows.
#[test]
fn we_recover_slru_truncation() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, true, next_tag());
    stop(&bin, &mut s);
    let data = s.dir.join("data");
    let st = Command::new(bin.join("pg_resetwal"))
        .args(["-x", "2097152", "-m", "65536,65536", "-D"])
        .arg(&data)
        .output()
        .unwrap();
    assert!(
        st.status.success(),
        "{}",
        String::from_utf8_lossy(&st.stderr)
    );
    for seg in ["pg_xact/0002", "pg_multixact/offsets/0002"] {
        std::fs::write(data.join(seg), vec![0u8; 32 * 8192]).unwrap();
    }
    restart(&bin, &mut s, true);
    let out = s.psql(&[
        "-c",
        "create table t (a int primary key, b text)",
        "-c",
        "insert into t select g, 'v' || g from generate_series(1, 100) g",
        "-c",
        "alter database template0 allow_connections true",
    ]);
    assert!(!out.contains("ERROR"), "{out}");
    // Two lockers of the same rows: multixact 65536.
    std::thread::scope(|sc| {
        let a = sc.spawn(|| {
            s.psql(&[
                "-c",
                "begin; select * from t where a < 3 for share; select pg_sleep(1); commit",
            ])
        });
        std::thread::sleep(Duration::from_millis(300));
        let b = s.psql(&["-c", "begin; select * from t where a < 3 for share; commit"]);
        let a = a.join().unwrap();
        assert!(!a.contains("ERROR") && !b.contains("ERROR"), "{a}{b}");
    });
    // A crash, and a restart with max_connections changed: after its
    // end-of-recovery checkpoint stock logs XLOG_PARAMETER_CHANGE.
    let immediate = || {
        let st = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .args(["-m", "immediate", "-w", "stop"])
            .output()
            .unwrap();
        assert!(st.status.success());
    };
    immediate();
    {
        use std::io::Write;
        let conf = data.join("postgresql.conf");
        let mut f = std::fs::OpenOptions::new().append(true).open(conf).unwrap();
        writeln!(f, "max_connections = 50").unwrap();
    }
    restart(&bin, &mut s, true);
    let old = ["pg_xact/0000", "pg_multixact/offsets/0000"];
    let saved: Vec<Vec<u8>> = old
        .iter()
        .map(|f| std::fs::read(data.join(f)).unwrap())
        .collect();
    for db in ["template0", "template1", "postgres"] {
        let out = s.psql(&["-c", &format!("\\c {db}"), "-c", "vacuum freeze"]);
        assert!(!out.contains("ERROR"), "{out}");
    }
    for f in old {
        assert!(!data.join(f).exists(), "stock kept {f}");
    }
    let check = [
        "-c",
        "select count(*), sum(a), sum(length(b)) from t",
        "-c",
        "select a, xmax <> '0' as locked from t where a < 4 order by a",
        "-c",
        "insert into t values (1000, 'after')",
        "-c",
        "select count(*) from t",
    ];
    immediate();
    for (f, b) in old.iter().zip(&saved) {
        std::fs::write(data.join(f), b).unwrap();
    }
    // pg_control as if the crash came before XLogReportParameters wrote it
    let ctl = data.join("global/pg_control");
    let mut c = std::fs::read(&ctl).unwrap();
    assert_eq!(c[188..192], 50i32.to_le_bytes());
    c[188..192].copy_from_slice(&100i32.to_le_bytes());
    let crc = types::digest::crc32c(&c[..308]) as u32;
    c[308..312].copy_from_slice(&crc.to_le_bytes());
    std::fs::write(&ctl, &c).unwrap();
    restart(&bin, &mut s, false);
    assert_eq!(controldata(&bin, &data, "max_connections setting"), "50");
    for f in old {
        assert!(!data.join(f).exists(), "recovery kept {f}");
    }
    for f in ["pg_xact/0002", "pg_multixact/offsets/0002"] {
        assert!(data.join(f).exists(), "recovery removed {f}");
    }
    let got = s.psql(&check);
    assert!(!got.contains("ERROR"), "{got}");
    assert!(got.contains("100 | 5050 | 292"), "{got}");
    stop(&bin, &mut s);
    restart(&bin, &mut s, true);
    let log = std::fs::read_to_string(s.dir.join("log")).unwrap();
    let last = log.rsplit("starting PostgreSQL").next().unwrap();
    assert!(!last.contains("redo starts at"), "{log}");
    let got = s.psql(&check[..2]);
    assert!(got.contains("101 | 6050"), "{got}");
}

/// P2-3b: stock fills heap pages with inserts, COPY, updates and a VACUUM
/// after a checkpoint and crashes; a copy of the folder is recovered by
/// stock, the folder itself by ferrogres. Redo records the free space of
/// the pages it fills or prunes in the FSM (`XLogRecordPageWithFreeSpace`)
/// as stock's does: the FSM forks come out byte for byte the same.
#[test]
fn fsm_redo_matches_stock() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, true, next_tag());
    let out = s.psql(&[
        "-q",
        "-c",
        "create table f (a int, b text) with (autovacuum_enabled = off)",
        "-c",
        "insert into f select g, repeat('x', 100) from generate_series(1, 5000) g",
        "-c",
        "vacuum f",
        "-c",
        "checkpoint",
        "-c",
        "insert into f select g, repeat('y', 100) from generate_series(1, 3000) g",
        "-c",
        "copy f (a) from program 'seq 1 3000'",
        "-c",
        "update f set b = repeat('z', 300) where a % 10 = 0",
        "-c",
        "delete from f where a % 3 = 0",
        "-c",
        "vacuum f",
        "-c",
        "insert into f select g, repeat('w', 150) from generate_series(1, 2000) g",
        "-t",
        "-c",
        "select pg_relation_filepath('f')",
    ]);
    let rel = out.trim().to_string();
    assert!(rel.starts_with("base/"), "{out}");
    let data = s.dir.join("data");
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(&data)
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    // stock recovers a copy (pg_ctl start, then stop: a clean shutdown)
    let copy = s.dir.join("copy");
    let st = Command::new("cp")
        .arg("-R")
        .arg(&data)
        .arg(&copy)
        .status()
        .unwrap();
    assert!(st.success());
    let opts = format!("-p {} -k {} -c listen_addresses=", s.port, s.dir.display());
    for args in [
        ["-w", "-o", &opts, "-l"].as_slice(),
        ["-m", "fast", "-w"].as_slice(),
    ] {
        let mut c = Command::new(bin.join("pg_ctl"));
        c.arg("-D").arg(&copy).args(args);
        if args[0] == "-w" {
            c.arg(s.dir.join("copy.log")).arg("start");
        } else {
            c.arg("stop");
        }
        assert!(c.output().unwrap().status.success());
    }
    restart(&bin, &mut s, false);
    stop(&bin, &mut s);
    let fsm = |d: &Path| std::fs::read(d.join(format!("{rel}_fsm"))).unwrap();
    let (want, got) = (fsm(&copy), fsm(&data));
    assert_eq!(want.len(), got.len(), "FSM fork sizes");
    let diff: Vec<usize> = (0..want.len()).filter(|&i| want[i] != got[i]).collect();
    let show: Vec<String> = diff
        .iter()
        .take(40)
        .map(|&i| format!("{i}:{:02x}/{:02x}", want[i], got[i]))
        .collect();
    assert!(diff.is_empty(), "FSM forks differ at bytes {show:?}");
}

/// P2-3a: stock runs heap and btree writes (splits, committed and aborted
/// transactions, a savepoint) after a checkpoint and is stopped with
/// `-m immediate`; ferrogres recovers the folder and sees what a clean
/// stock run sees, then stock opens the folder without recovery, amcheck
/// included.
#[test]
fn we_recover_stock_wal() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut crashed, clean) = std::thread::scope(|s| {
        let a = s.spawn(|| Server::start(&bin, true, next_tag()));
        let b = s.spawn(|| Server::start(&bin, true, next_tag()));
        (a.join().unwrap(), b.join().unwrap())
    });
    let work = [
        "-c",
        "create table t (a int primary key, b text)",
        "-c",
        "create index t_b on t (b)",
        "-c",
        "insert into t select g, 'v' || g from generate_series(1, 1000) g",
        "-c",
        "checkpoint",
        "-c",
        "insert into t select g, md5(g::text) from generate_series(1001, 5000) g",
        "-c",
        "update t set b = b || 'u' where a % 7 = 0",
        "-c",
        "delete from t where a % 11 = 0",
        "-c",
        "begin; insert into t values (100001, 'sp'); savepoint s; insert into t values (100002, 'gone'); rollback to s; commit",
        "-c",
        "begin; insert into t select g, 'rolled back' from generate_series(200000, 200500) g; rollback",
    ];
    for s in [&crashed, &clean] {
        let out = s.psql(&work);
        assert!(!out.contains("ERROR"), "{out}");
    }
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(crashed.dir.join("data"))
        .args(["-m", "immediate", "-w", "stop"])
        .output()
        .unwrap();
    assert!(st.status.success());
    restart(&bin, &mut crashed, false);
    let check = [
        "-c",
        "select count(*), sum(a), sum(length(b)) from t",
        "-c",
        "select a, b from t where a < 20 or a > 100000 order by a",
        "-c",
        "set enable_seqscan = off",
        "-c",
        "select count(*) from t where a between 100 and 3000",
        "-c",
        "select count(*) from t where b > 'v39'",
    ];
    let (want, got) = (clean.psql(&check), crashed.psql(&check));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
    stop(&bin, &mut crashed);
    restart(&bin, &mut crashed, true);
    let log = std::fs::read_to_string(crashed.dir.join("log")).unwrap();
    assert!(!log.contains("redo starts at"), "{log}");
    let mut check = check.to_vec();
    check.extend([
        "-c",
        "create extension amcheck",
        "-c",
        "select bt_index_check('t_pkey', true), bt_index_check('t_b', true)",
    ]);
    let (want, got) = (clean.psql(&check), crashed.psql(&check));
    assert!(!got.contains("ERROR"), "{got}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-119: `sql/catalog_rewrite.sql` (VACUUM FULL / CLUSTER of mapped and
/// non-mapped system catalogs, then DDL and queries in the same and in a
/// new session) on stock and on two ferrogres folders, which are then
/// SIGKILLed with `pg_filenode.map` put back as initdb left it: only
/// replaying our `XLOG_RELMAP_UPDATE` records finds the catalogs' new
/// files. Stock recovers one folder, we recover the other (then shut down
/// cleanly and stock opens it without recovery); all see what stock sees.
#[test]
fn catalog_rewrite() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    let mut ours2 = Server::start(&bin, false, next_tag());
    let maps = |s: &Server| -> Vec<(PathBuf, Vec<u8>)> {
        (["global", "base/5"].iter())
            .map(|d| {
                let p = s.dir.join("data").join(d).join("pg_filenode.map");
                let b = std::fs::read(&p).unwrap();
                (p, b)
            })
            .collect()
    };
    let initdb_maps = [maps(&ours), maps(&ours2)];
    let want = stock.psql(&["-f", "catalog_rewrite.sql"]);
    assert_eq!(want.matches("ERROR").count(), 1, "{want}");
    for s in [&ours, &ours2] {
        let got = s.psql(&["-f", "catalog_rewrite.sql"]);
        assert!(want == got, "{}", first_diff(&want, &got));
    }
    for (old, new) in initdb_maps[0].iter().zip(maps(&ours)) {
        assert!(old.1 != new.1, "{} unchanged", new.0.display());
    }
    // Without stock's warnings about our catalog indexes (and their LINE
    // and caret lines).
    let check = |s: &Server| -> String {
        let mut out = String::new();
        let mut skipping = false;
        for l in s.psql(&["-f", "catalog_rewrite_check.sql"]).lines() {
            skipping = l.contains("despite IgnoreSystemIndexes")
                || (skipping && (l.starts_with("LINE ") || l.trim() == "^"));
            if !skipping {
                out += l;
                out += "\n";
            }
        }
        out
    };
    let want = check(&stock);
    for (s, m) in [(&mut ours, &initdb_maps[0]), (&mut ours2, &initdb_maps[1])] {
        let mut child = s.child.take().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        for (p, b) in m {
            std::fs::write(p, b).unwrap();
        }
    }
    start_stock_on(&bin, &ours);
    let log = std::fs::read_to_string(ours.dir.join("log")).unwrap();
    assert!(log.contains("redo starts at"), "{log}");
    let got = check(&ours);
    assert!(want == got, "{}", first_diff(&want, &got));
    restart(&bin, &mut ours2, false);
    let got = check(&ours2);
    assert!(want == got, "{}", first_diff(&want, &got));
    stop(&bin, &mut ours2);
    start_stock_on(&bin, &ours2);
    let log = std::fs::read_to_string(ours2.dir.join("log")).unwrap();
    assert!(!log.contains("redo starts at"), "{log}");
    let got = check(&ours2);
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// A step of [`lock_steps`]: run `sql` in session `.0` and wait for its
/// reply; with `Blocks` check it is still waiting after a moment and
/// collect its reply at the session's next `Await`.
#[derive(Clone, Copy)]
enum Lk {
    Run(&'static str),
    /// Run until a reply line contains the text (state that arrives on
    /// its own time under load); the last reply is the output.
    RunUntil(&'static str, &'static str),
    Blocks(&'static str),
    /// Check the session's `Blocks` statement is still waiting.
    Pending,
    Await,
}

/// Run `steps` over sessions on `srv`, each on its own thread: the
/// rendered replies, in step order.
fn lock_steps(srv: &Server, n: usize, steps: &[(usize, Lk)]) -> Vec<String> {
    use std::sync::mpsc;
    let mut tx = Vec::new();
    let mut rx = Vec::new();
    let mut threads = Vec::new();
    for _ in 0..n {
        let (qt, qr) = mpsc::channel::<String>();
        let (at, ar) = mpsc::channel::<Vec<String>>();
        let mut s = difftest::Session::connect(config(srv)).unwrap();
        threads.push(std::thread::spawn(move || {
            for sql in qr {
                // "ext:": over the extended protocol; "parse:NAME:SQL":
                // Parse and Describe a named statement; "bind:NAME":
                // Bind and Execute it
                let (sql, ext) = sql
                    .strip_prefix("ext:")
                    .map_or((sql.as_str(), false), |q| (q, true));
                let o = if let Some(r) = sql.strip_prefix("parse:") {
                    let (name, q) = r.split_once(':').unwrap();
                    s.run_msgs(&[
                        F::Parse {
                            name: name.into(),
                            query: q.into(),
                            param_types: vec![],
                        },
                        F::Describe(wire::Target::Statement, name.into()),
                    ])
                } else if let Some(name) = sql.strip_prefix("bind:") {
                    s.run_msgs(&[
                        F::Bind {
                            portal: vec![],
                            statement: name.into(),
                            param_formats: vec![],
                            params: vec![],
                            result_formats: vec![],
                        },
                        F::Execute {
                            portal: vec![],
                            max_rows: 0,
                        },
                    ])
                } else {
                    s.run(sql, None, ext, false)
                };
                let ordered = difftest::diff::ordered(sql);
                if at
                    .send(difftest::diff::render(&o, ordered, &Default::default()))
                    .is_err()
                {
                    break;
                }
            }
        }));
        tx.push(qt);
        rx.push(ar);
    }
    let mut out = Vec::new();
    let reply = |i: usize| {
        rx[i]
            .recv_timeout(Duration::from_secs(120))
            .unwrap_or_else(|_| panic!("no reply from session {i}"))
    };
    for &(i, step) in steps {
        match step {
            Lk::Run(sql) => {
                tx[i].send(sql.into()).unwrap();
                out.push(format!("{i}: {sql}"));
                out.extend(reply(i));
            }
            Lk::RunUntil(sql, needle) => {
                let deadline = Instant::now() + Duration::from_secs(60);
                loop {
                    tx[i].send(sql.into()).unwrap();
                    let r = reply(i);
                    if r.iter().any(|l| l.contains(needle)) || Instant::now() > deadline {
                        out.push(format!("{i}: {sql}"));
                        out.extend(r);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            Lk::Blocks(sql) => {
                tx[i].send(sql.into()).unwrap();
                std::thread::sleep(Duration::from_millis(300));
                let early = rx[i].try_recv().ok();
                out.push(format!("{i}: {sql} (blocks: {})", early.is_none()));
                out.extend(early.unwrap_or_default());
            }
            Lk::Pending => {
                std::thread::sleep(Duration::from_millis(300));
                let early = rx[i].try_recv().ok();
                out.push(format!("{i}: (pending: {})", early.is_none()));
                out.extend(early.unwrap_or_default());
            }
            Lk::Await => {
                out.push(format!("{i}: (done)"));
                out.extend(reply(i));
            }
        }
    }
    drop(tx);
    for t in threads {
        t.join().unwrap();
    }
    out
}

/// P2-5: an UPDATE/DELETE of a row another transaction changed waits for
/// it to end, then goes ahead (it rolled back), skips the row (deleted,
/// READ COMMITTED) or fails (REPEATABLE READ); lock_timeout and
/// statement_timeout end the wait; a unique index insert waits for the
/// inserter of an equal key. Same replies as stock.
#[test]
fn row_lock_waits() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table lk (id int primary key, v text)")),
        (0, Run("insert into lk values (1, 'a'), (2, 'b'), (3, 'c')")),
        (0, Run("begin")),
        (0, Run("update lk set v = 'a0' where id = 1")),
        (1, Blocks("update lk set v = 'a1' where id = 1 returning *")),
        (0, Run("rollback")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("delete from lk where id = 2")),
        (1, Blocks("delete from lk where id = 2")),
        (0, Run("commit")),
        (1, Await),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select * from lk order by id")),
        (0, Run("update lk set v = 'c0' where id = 3")),
        (1, Run("update lk set v = 'c1' where id = 3")),
        (1, Run("rollback")),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select * from lk order by id")),
        (0, Run("begin")),
        (0, Run("delete from lk where id = 3")),
        (1, Blocks("update lk set v = 'c2' where id = 3")),
        (0, Run("commit")),
        (1, Await),
        (1, Run("rollback")),
        (0, Run("begin")),
        (0, Run("update lk set v = 'a2' where id = 1")),
        (1, Run("set lock_timeout = '100ms'")),
        (1, Run("delete from lk where id = 1")),
        (1, Run("reset lock_timeout")),
        (1, Run("set statement_timeout = '100ms'")),
        (1, Run("update lk set v = 'a3' where id = 1")),
        (1, Run("reset statement_timeout")),
        (0, Run("commit")),
        (0, Run("begin")),
        (0, Run("insert into lk values (5, 'e')")),
        (1, Blocks("insert into lk values (5, 'f')")),
        (0, Run("rollback")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("insert into lk values (6, 'g')")),
        (1, Blocks("insert into lk values (6, 'h')")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("select * from lk order by id")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-43: heavyweight tuple locks. Three sessions updating one row queue
/// in arrival order: the first waiter takes the row's tuple lock and
/// sleeps on the holder's xid, the second waits for the tuple lock
/// (`pg_locks` `tuple` rows), so as each one ends the next in line goes
/// first. Same replies as stock.
#[test]
fn tuple_lock_queue() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let locks = "select locktype, page, tuple, mode, granted from pg_locks \
                 where locktype = 'tuple' and relation = 'tq'::regclass \
                 or locktype = 'transactionid' and not granted \
                 order by locktype, granted desc";
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table tq (id int primary key, v int)")),
        (0, Run("insert into tq values (1, 0)")),
        (0, Run("begin")),
        (0, Run("update tq set v = 1 where id = 1")),
        (1, Run("begin")),
        (
            1,
            Blocks("update tq set v = v * 10 + 2 where id = 1 returning v"),
        ),
        (2, Run("begin")),
        (
            2,
            Blocks("update tq set v = v * 10 + 3 where id = 1 returning v"),
        ),
        (3, Run(locks)),
        // (a commit would send both to the new version, racing as in stock)
        (0, Run("rollback")),
        (1, Await),
        (2, Pending),
        (3, Run(locks)),
        (1, Run("commit")),
        (2, Await),
        (2, Run("commit")),
        (3, Run(locks)),
        // FOR UPDATE queues the same way; NOWAIT fails on the tuple lock
        (0, Run("begin")),
        (0, Run("select v from tq where id = 1 for update")),
        (1, Run("begin")),
        (1, Blocks("select v from tq where id = 1 for update")),
        (2, Run("select v from tq where id = 1 for update nowait")),
        (3, Run(locks)),
        (0, Run("rollback")),
        (1, Await),
        (1, Run("rollback")),
        (0, Run("drop table tq")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 4, steps), lock_steps(&ours, 4, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-33: object locks. Recording a dependency locks the referenced
/// object (AccessShareLock), DROP locks what it deletes
/// (AccessExclusiveLock): a DROP waits for the creator of a dependent and
/// then refuses, a CREATE waits for a DROP and then finds the object gone;
/// DROP ROLE waits for an owner change; `pg_locks` shows `object` locks.
/// Same replies as stock.
#[test]
fn object_lock_waits() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create domain dom as int")),
        (0, Run("create domain dom2 as int")),
        (0, Run("create schema s")),
        (0, Run("create role regress_objlock")),
        (0, Run("begin")),
        (0, Run("create table t (a dom)")),
        (1, Blocks("drop domain dom")),
        (0, Run("commit")),
        (1, Await),
        (1, Run("begin")),
        (1, Run("drop domain dom2")),
        (0, Blocks("create table t2 (a dom2)")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("begin")),
        (
            0,
            Run("create function s.f() returns int language sql return 1"),
        ),
        (1, Blocks("drop schema s")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("alter function s.f() owner to regress_objlock")),
        (1, Blocks("drop role regress_objlock")),
        (
            2,
            Run(
                "select mode, granted from pg_locks where locktype = 'object' \
                 and classid = 'pg_authid'::regclass and objid = 'regress_objlock'::regrole \
                 order by granted desc, mode",
            ),
        ),
        (0, Run("rollback")),
        (1, Await),
        (0, Run("drop schema s cascade")),
        (0, Run("drop table t")),
        (0, Run("drop domain dom")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 3, steps), lock_steps(&ours, 3, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-31: two sessions waiting for each other's rows or tables: the one
/// with the shorter deadlock_timeout fails with `deadlock detected` and
/// the other goes ahead; lock upgrades that wait for each other fail at
/// once. Same replies as stock (pids, xids, oids masked).
#[test]
fn deadlocks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table dl (id int primary key, v int)")),
        (0, Run("create table dl2 ()")),
        (0, Run("insert into dl values (1, 0), (2, 0)")),
        (1, Run("set deadlock_timeout = '10ms'")),
        // rows: both wait for the other's xid
        (0, Run("begin")),
        (1, Run("begin")),
        (0, Run("update dl set v = 1 where id = 1")),
        (1, Run("update dl set v = 2 where id = 2")),
        (0, Blocks("update dl set v = 1 where id = 2")),
        (1, Run("update dl set v = 2 where id = 1")),
        (0, Await),
        (1, Run("rollback")),
        (0, Run("commit")),
        // tables
        (0, Run("begin")),
        (1, Run("begin")),
        (0, Run("lock table dl")),
        (1, Run("lock table dl2")),
        (0, Blocks("lock table dl2")),
        (1, Run("lock table dl")),
        (0, Await),
        (1, Run("rollback")),
        (0, Run("commit")),
        // upgrades: the second one fails at once
        (0, Run("begin")),
        (1, Run("begin")),
        (0, Run("lock table dl in access share mode")),
        (1, Run("lock table dl in access share mode")),
        (0, Blocks("lock table dl in access exclusive mode")),
        (1, Run("reset deadlock_timeout")),
        (1, Run("lock table dl in access exclusive mode")),
        (0, Await),
        (1, Run("rollback")),
        (0, Run("commit")),
        (0, Run("select * from dl order by id")),
    ];
    let mask = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .map(|l| match l.strip_prefix("  detail: ") {
                Some(d) => format!("  detail: {}", d.replace(|c: char| c.is_ascii_digit(), "")),
                None => l,
            })
            .collect()
    };
    let (stock, ours) = both(&bin);
    let (a, b) = (
        mask(lock_steps(&stock, 2, steps)),
        mask(lock_steps(&ours, 2, steps)),
    );
    assert!(
        a.iter().any(|l| l.contains("deadlock detected")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-38: an advisory xact lock taken inside a parallel worker part (a
/// parallel-safe alias of pg_advisory_xact_lock, debug_parallel_query) goes
/// away when the part ends; one taken by the leader stays. Same replies as
/// stock.
#[test]
fn advisory_lock_in_worker() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (
            0,
            Run(
                "create function lock_excl(bigint) returns int language internal as 'pg_advisory_xact_lock_int8' strict parallel safe",
            ),
        ),
        (0, Run("begin")),
        (1, Run("begin")),
        (0, Run("set debug_parallel_query = on")),
        (0, Run("select lock_excl(1)")),
        (0, Run("set debug_parallel_query = off")),
        (0, Run("select lock_excl(2)")),
        (1, Run("select pg_try_advisory_xact_lock(1)")),
        (1, Run("select pg_try_advisory_xact_lock(2)")),
        (0, Run("rollback")),
        (1, Run("rollback")),
        (0, Run("drop function lock_excl(bigint)")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("t")) && a.iter().any(|l| l.contains("f")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-23: concurrent writers wait, then READ COMMITTED rechecks the newest
/// row version (EvalPlanQual): UPDATE recomputes from it and skips a row
/// that no longer qualifies, DELETE and SELECT FOR UPDATE follow it, MERGE
/// switches to NOT MATCHED; REPEATABLE READ fails with a serialization
/// error; ON CONFLICT waits for an in-progress insert and then updates or
/// skips it. Same replies as stock.
#[test]
fn concurrent_rechecks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table acc (id int primary key, bal int)")),
        (0, Run("insert into acc values (1, 600), (2, 600)")),
        // update-update: the waiter adds to the committed value
        (0, Run("begin")),
        (0, Run("update acc set bal = bal - 200 where id = 1")),
        (
            1,
            Blocks("update acc set bal = bal - 100 where id = 1 returning *"),
        ),
        (0, Run("commit")),
        (1, Await),
        // the newest version no longer qualifies: skipped
        (0, Run("begin")),
        (0, Run("update acc set bal = 0 where id = 2")),
        (
            1,
            Blocks("update acc set bal = bal + 1 where bal > 100 returning *"),
        ),
        (0, Run("commit")),
        (1, Await),
        // DELETE and SELECT FOR UPDATE follow the update chain
        (0, Run("begin")),
        (0, Run("update acc set bal = bal + 5 where id = 1")),
        (
            1,
            Blocks("select * from acc where bal > 200 order by id for update"),
        ),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("update acc set bal = bal + 5 where id = 1")),
        (1, Blocks("delete from acc where bal > 300 returning *")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("insert into acc values (1, 10)")),
        // MERGE: matched, updated meanwhile, and deleted meanwhile
        (0, Run("begin")),
        (0, Run("update acc set bal = bal + 1 where id = 1")),
        (
            1,
            Blocks(
                "merge into acc t using (values (1, 7)) s(id, v) on t.id = s.id when matched then update set bal = t.bal + s.v when not matched then insert values (s.id, s.v)",
            ),
        ),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("delete from acc where id = 1")),
        (
            1,
            Blocks(
                "merge into acc t using (values (1, 7)) s(id, v) on t.id = s.id when matched then update set bal = t.bal + s.v when not matched then insert values (s.id, s.v)",
            ),
        ),
        (0, Run("commit")),
        (1, Await),
        // REPEATABLE READ: serialization failures
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select * from acc order by id")),
        (0, Run("update acc set bal = bal + 1 where id = 1")),
        (1, Run("update acc set bal = bal + 1 where id = 1")),
        (1, Run("rollback")),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select * from acc order by id")),
        (0, Run("begin")),
        (0, Run("update acc set bal = bal + 1 where id = 2")),
        (1, Blocks("select * from acc where id = 2 for update")),
        (0, Run("commit")),
        (1, Await),
        (1, Run("rollback")),
        // ON CONFLICT racing an in-progress insert
        (0, Run("begin")),
        (0, Run("insert into acc values (3, 1)")),
        (
            1,
            Blocks(
                "insert into acc values (3, 2) on conflict (id) do update set bal = acc.bal + excluded.bal returning *",
            ),
        ),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("insert into acc values (4, 1)")),
        (
            1,
            Blocks("insert into acc values (4, 2) on conflict do nothing returning *"),
        ),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("insert into acc values (5, 1)")),
        (
            1,
            Blocks(
                "insert into acc values (5, 2) on conflict (id) do update set bal = 99 returning *",
            ),
        ),
        (0, Run("rollback")),
        (1, Await),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select count(*) from acc")),
        (0, Run("insert into acc values (6, 1)")),
        (
            1,
            Run("insert into acc values (6, 2) on conflict do nothing"),
        ),
        (1, Run("rollback")),
        (0, Run("select * from acc order by id")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-41 (isolation spec eval-plan-qual-rowtype-alter): EvalPlanQual
/// rechecks a FROM function's composite row from the whole row the plan
/// kept (ROW_MARK_COPY), not by calling the function again; after an
/// ALTER of its row type (by the statement itself, or by another session
/// whose lock it waited for) the stale row fails the datum version check.
/// Same replies as stock.
#[test]
fn epq_rowtype_alter() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let reset = "drop table if exists rta_tgt; drop type if exists rta_type cascade; \
        create type rta_type as (b bytea); \
        create function rta_func() returns rta_type language plpgsql as $$ begin return row('\\x4649584d45'::bytea); end $$; \
        create table rta_tgt (s text, n int); insert into rta_tgt values (null, null)";
    let steps: &[(usize, Lk)] = &[
        (
            0,
            Run(
                "create function rta_exec(cmd text) returns int language plpgsql as $$ begin execute cmd; return 1; end $$",
            ),
        ),
        (0, Run("create table rta_lockme ()")),
        (0, Run(reset)),
        // a recheck sees the row unchanged: no ALTER, no error
        (1, Run("begin")),
        (1, Run("update rta_tgt set n = 0")),
        (
            0,
            Blocks("update rta_tgt set s = x::text, n = 5 from rta_func() x returning s, n"),
        ),
        (1, Run("commit")),
        (0, Await),
        // the statement alters the type before the recheck
        (1, Run("begin")),
        (1, Run("update rta_tgt set n = 0")),
        (
            0,
            Blocks(
                "update rta_tgt set s = x.b::text, n = (select rta_exec('alter type rta_type alter attribute b type text')) from rta_func() x returning s",
            ),
        ),
        (1, Run("commit")),
        (0, Await),
        // another session alters it; the lock wait shows the change
        (0, Run(reset)),
        (1, Run("begin")),
        (1, Run("update rta_tgt set n = 0")),
        (2, Run("begin")),
        (2, Run("lock rta_lockme")),
        (
            0,
            Blocks(
                "update rta_tgt set s = x::text, n = (select rta_exec('lock rta_lockme')) from rta_func() x returning s",
            ),
        ),
        (2, Run("alter type rta_type alter attribute b type text")),
        (2, Run("commit")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from rta_tgt")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 3, steps), lock_steps(&ours, 3, steps));
    assert!(
        a.iter()
            .any(|l| l.contains("altered after the datum's creation")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-48 (isolation eval-plan-qual, MERGE from VALUES): EvalPlanQual
/// rechecks reuse the row the plan produced for every relation that isn't
/// a table (ROW_MARK_COPY): VALUES, subqueries, functions (also WITH
/// ORDINALITY, ROWS FROM, LATERAL), in UPDATE, MERGE and SELECT FOR
/// UPDATE. A volatile function there isn't called again. A MERGE source
/// table's row is the version at the ctid the plan read
/// (ROW_MARK_REFERENCE). Same replies as stock.
#[test]
fn epq_copy_marks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let reset = "drop table if exists cm_acc; drop sequence if exists cm_seq; \
        create table cm_acc (id text primary key, bal int); \
        insert into cm_acc values ('checking', 600), ('savings', 600); \
        create sequence cm_seq; drop table if exists cm_src; \
        create table cm_src as select * from (values ('checking', 610), ('savings', 620)) v(id, bal)";
    // each case: the concurrent update commits while `stmt` waits
    let cases: &[&'static str] = &[
        "merge into cm_acc using cm_src v \
         on v.id = cm_acc.id when matched then update set bal = v.bal \
         when not matched then insert values ('unmatched', -1)",
        "merge into cm_acc using (values ('checking', 610), ('savings', 620)) v(id, bal) \
         on v.id = cm_acc.id when matched then update set bal = v.bal \
         when not matched then insert values ('unmatched', -1)",
        "update cm_acc set bal = s.v from (select nextval('cm_seq') v) s returning id, bal",
        "merge into cm_acc using (select id, nextval('cm_seq') v from (values ('checking'), ('savings')) x(id)) s \
         on s.id = cm_acc.id when matched then update set bal = s.v \
         when not matched then insert values ('unmatched', -1) returning cm_acc.*",
        "update cm_acc set bal = f.v from nextval('cm_seq') f(v) returning id, bal",
        "update cm_acc set bal = f.v + f.o from nextval('cm_seq') with ordinality f(v, o) returning id, bal",
        "update cm_acc set bal = f.a + f.b from rows from (nextval('cm_seq'), nextval('cm_seq')) f(a, b) returning id, bal",
        "update cm_acc set bal = f.v from (values (1), (2)) x(k), lateral (select nextval('cm_seq') + x.k - x.k v) f \
         where x.k = 1 returning id, bal",
        "update cm_acc set bal = f.v from (values (1), (2)) x(k), \
         lateral nextval(('cm_seq' || repeat('', x.k))::regclass) f(v) where x.k = 1 returning id, bal",
        "select a.id, a.bal, s.v from cm_acc a, (select nextval('cm_seq') v) s order by a.id for update of a",
    ];
    let mut steps: Vec<(usize, Lk)> = Vec::new();
    for stmt in cases {
        steps.extend([
            (0, Run(reset)),
            (1, Run("begin")),
            (1, Run("update cm_acc set bal = bal + 100")),
            (0, Blocks(stmt)),
            (1, Run("commit")),
            (0, Await),
            (0, Run("select * from cm_acc order by id")),
            (0, Run("select last_value, is_called from cm_seq")),
        ]);
    }
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, &steps), lock_steps(&ours, 2, &steps));
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-26: a TOAST table renamed under allow_system_table_mods still works
/// (its index is found through pg_index); writing or deleting an
/// out-of-line value takes RowExclusiveLock on the TOAST table, so a
/// REINDEX CONCURRENTLY of it waits; DROP TABLE locks it exclusively; a
/// cross-partition UPDATE of a big row keeps the value. Same replies as stock.
#[test]
fn toast_table_locks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table tw (id int primary key, data text)")),
        (
            0,
            Run(
                "insert into tw select 1, string_agg(g::text || random()::text, '') from generate_series(1, 500) g",
            ),
        ),
        (0, Run("set allow_system_table_mods to true")),
        (
            0,
            Run(
                "do $$ declare r record; begin select into r reltoastrelid::regclass::text as t from pg_class where oid = 'tw'::regclass; execute 'alter table ' || r.t || ' rename to tw_toast'; select into r indexrelid::regclass::text as i from pg_index where indrelid = (select oid from pg_class where relname = 'tw_toast'); execute 'alter index ' || r.i || ' rename to tw_toast_idx'; end $$",
            ),
        ),
        (0, Run("begin")),
        (
            0,
            Run(
                "insert into tw select 2, string_agg(g::text || random()::text, '') from generate_series(1, 500) g",
            ),
        ),
        (1, Blocks("reindex table concurrently pg_toast.tw_toast")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("select id, length(data) > 5000 from tw order by id")),
        (0, Run("begin")),
        (0, Run("delete from tw where id = 2")),
        (
            1,
            Blocks("reindex index concurrently pg_toast.tw_toast_idx"),
        ),
        (0, Run("commit")),
        (1, Await),
        (0, Run("select id, length(data) > 5000 from tw order by id")),
        (0, Run("begin")),
        (0, Run("drop table tw")),
        (1, Blocks("reindex table concurrently pg_toast.tw_toast")),
        (0, Run("commit")),
        (1, Await),
        // a big row moved between partitions
        (
            0,
            Run("create table tp (k int, data text) partition by list (k)"),
        ),
        (0, Run("create table tp1 partition of tp for values in (1)")),
        (0, Run("create table tp2 partition of tp for values in (2)")),
        (
            0,
            Run(
                "insert into tp select 1, string_agg(g::text || random()::text, '') from generate_series(1, 500) g",
            ),
        ),
        (0, Run("update tp set k = 2")),
        (
            0,
            Run("select k, length(data) > 5000, tableoid::regclass from tp"),
        ),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-30: ALTER DOMAIN ... VALIDATE CONSTRAINT takes ShareLock on the
/// tables using the domain, so it waits for an in-progress INSERT of a
/// violating value and then fails; an inheritance parent's SELECT, UPDATE
/// and DELETE skip other sessions' temp children. Same replies as stock.
#[test]
fn domain_validate_and_other_temp_children() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create domain dv as int")),
        (0, Run("create table dt (a dv)")),
        (0, Run("begin")),
        (0, Run("insert into dt values (-1)")),
        (
            1,
            Run("alter domain dv add constraint dv_pos check (value > 0) not valid"),
        ),
        (1, Blocks("alter domain dv validate constraint dv_pos")),
        (0, Run("commit")),
        (1, Await),
        (
            0,
            Run("select convalidated from pg_constraint where conname = 'dv_pos'"),
        ),
        (0, Run("create table ip (a int)")),
        (0, Run("create temp table ic () inherits (ip)")),
        (0, Run("insert into ip values (1), (2)")),
        (0, Run("insert into ic values (3), (4)")),
        (1, Run("select a from ip order by a")),
        (1, Run("update ip set a = a + 10 returning a")),
        (1, Run("delete from ip returning a")),
        (0, Run("select a from ip order by a")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-37: two upserts that both pass the arbiter check before either one
/// inserts (an index expression holds each on an advisory lock while it
/// indexes its row): the loser kills its speculative row and updates or
/// skips instead of failing with a unique violation; one meeting a
/// speculative row waits on its token (`spectoken` in pg_locks), then on
/// the inserting transaction. Same replies as stock.
#[test]
fn speculative_insertion() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let upsert1 = "insert into up values (1, 's1') on conflict (lk(k)) do update set v = up.v || ' s1' returning *";
    let upsert2 = "insert into up values (1, 's2') on conflict (lk(k)) do update set v = up.v || ' s2' returning *";
    let upsert3 = "insert into up values (3, 's1') on conflict (lk(k)) do update set v = up.v || ' s1' returning *";
    let upsert4 = "insert into up values (3, 's2') on conflict (lk(k)) do update set v = up.v || ' s2' returning *";
    let spec_locks = "select locktype, mode, granted from pg_locks where locktype = 'spectoken' or (locktype = 'transactionid' and not granted) order by 1, 2, 3";
    let steps: &[(usize, Lk)] = &[
        // the first call (the arbiter check) passes, later ones wait for
        // advisory lock t.s
        (
            0,
            Run(
                "create function lk(k int) returns int immutable language plpgsql as $$ begin if current_setting('t.n', true) = '1' then perform pg_advisory_xact_lock(current_setting('t.s')::int); else perform set_config('t.n', '1', true); end if; return k; end $$",
            ),
        ),
        (
            0,
            Run(
                "create function lk2(k int) returns int immutable language plpgsql as $$ begin perform pg_advisory_xact_lock(current_setting('t.s')::int + 10); return k; end $$",
            ),
        ),
        (0, Run("create table up (k int, v text)")),
        (0, Run("create unique index up_k on up (lk(k))")),
        (0, Run("set t.s = 0")),
        (1, Run("set t.s = 1")),
        (2, Run("set t.s = 2")),
        // DO UPDATE: s2 inserts, s1 updates
        (0, Run("select pg_advisory_lock(1), pg_advisory_lock(2)")),
        (1, Blocks(upsert1)),
        (2, Blocks(upsert2)),
        (0, Run("select pg_advisory_unlock(2)")),
        (2, Await),
        (0, Run("select pg_advisory_unlock(1)")),
        (1, Await),
        // DO NOTHING: s1 inserts, s2 skips
        (0, Run("select pg_advisory_lock(1), pg_advisory_lock(2)")),
        (
            1,
            Blocks("insert into up values (2, 's1') on conflict do nothing returning *"),
        ),
        (
            2,
            Blocks("insert into up values (2, 's2') on conflict do nothing returning *"),
        ),
        (0, Run("select pg_advisory_unlock(1)")),
        (1, Await),
        (0, Run("select pg_advisory_unlock(2)")),
        (2, Await),
        // s2's row is indexed in up_k but not yet up_k2: s1 waits on its
        // token, then on its transaction
        (0, Run("create index up_k2 on up (lk2(k))")),
        (
            0,
            Run("select pg_advisory_lock(1), pg_advisory_lock(2), pg_advisory_lock(12)"),
        ),
        (2, Run("begin")),
        (1, Blocks(upsert3)),
        (2, Blocks(upsert4)),
        (0, Run("select pg_advisory_unlock(2)")),
        (2, Pending),
        (0, Run("select pg_advisory_unlock(1)")),
        (1, Pending),
        (0, Run(spec_locks)),
        (0, Run("select pg_advisory_unlock(12)")),
        (2, Await),
        (1, Pending),
        (0, Run(spec_locks)),
        (2, Run("commit")),
        (1, Await),
        (0, Run(spec_locks)),
        (0, Run("select * from up order by k")),
    ];
    let (stock, mut ours) = both(&bin);
    let data = ours.dir.join("data");
    let start = controldata(&bin, &data, "Latest checkpoint location");
    let (a, b) = (lock_steps(&stock, 3, steps), lock_steps(&ours, 3, steps));
    assert!(
        a.iter().any(|l| l.contains("spectoken")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
    // SIGKILL mid speculative insertion (a later commit flushes its
    // record): the records are stock's, stock recovers the folder
    let mut ctl = difftest::Session::connect(config(&ours)).unwrap();
    ctl.run("select pg_advisory_lock(1)", None, false, false);
    let mut s1 = difftest::Session::connect(config(&ours)).unwrap();
    let blocked = std::thread::spawn(move || {
        s1.run(
            "set t.s = 1; insert into up values (9, 'x') on conflict do nothing",
            None,
            false,
            false,
        );
    });
    std::thread::sleep(Duration::from_millis(300));
    ctl.run("create table flushed ()", None, false, false);
    let mut child = ours.child.take().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    blocked.join().unwrap();
    let wal = waldump(&bin, &data, &start);
    for want in ["desc: HEAP_CONFIRM", "flags: 0x08", "flags: 0x04"] {
        assert!(wal.contains(want), "no {want} in\n{wal}");
    }
    start_stock_on(&bin, &ours);
    let q = [
        "-c",
        "create extension amcheck",
        "-c",
        "select * from verify_heapam('up')",
        "-c",
        "select * from up order by k",
    ];
    let (want, got) = (stock.psql(&q), ours.psql(&q));
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P2-25: an FK insert's check (FOR KEY SHARE on the referenced row)
/// waits for a concurrent delete, also of a version newer than the one
/// it sees (a non-key update then a delete), then fails or, after a
/// rollback, succeeds; a non-key update alone doesn't block it. Under
/// REPEATABLE READ a check against a partitioned key sees rows committed
/// since, and a cascade reaching a row the transaction snapshot doesn't
/// see fails with a serialization error. Same replies as stock.
#[test]
fn concurrent_fk_checks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table pk (id int primary key, note text)")),
        (0, Run("create table fk (id int references pk)")),
        (
            0,
            Run("insert into pk values (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd')"),
        ),
        // delete commits: the insert fails
        (0, Run("begin")),
        (0, Run("delete from pk where id = 1")),
        (1, Blocks("insert into fk values (1)")),
        (0, Run("commit")),
        (1, Await),
        // non-key update, then delete of the new version
        (0, Run("begin")),
        (0, Run("update pk set note = 'x' where id = 2")),
        (0, Run("delete from pk where id = 2")),
        (1, Blocks("insert into fk values (2)")),
        (0, Run("rollback")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("update pk set note = 'y' where id = 4")),
        (0, Run("delete from pk where id = 4")),
        (1, Blocks("insert into fk values (4)")),
        (0, Run("commit")),
        (1, Await),
        // a non-key update alone doesn't block
        (0, Run("begin")),
        (0, Run("update pk set note = 'z' where id = 3")),
        (1, Run("insert into fk values (3)")),
        (0, Run("commit")),
        (0, Run("select * from fk order by id")),
        // REPEATABLE READ against a partitioned key
        (
            0,
            Run("create table ppk (id int primary key) partition by list (id)"),
        ),
        (
            0,
            Run("create table ppk1 partition of ppk for values in (1, 2)"),
        ),
        (0, Run("create table pfk (id int references ppk)")),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select count(*) from ppk")),
        (0, Run("insert into ppk values (1)")),
        (1, Run("insert into pfk values (1)")),
        (1, Run("commit")),
        // cascade reaching a row the transaction snapshot doesn't see
        (0, Run("create table root (id int primary key)")),
        (0, Run("insert into root values (5)")),
        (
            0,
            Run("create table leafr (id int references root on delete cascade)"),
        ),
        (0, Run("begin isolation level repeatable read")),
        (0, Run("insert into leafr values (5)")),
        (1, Run("begin isolation level repeatable read")),
        (1, Blocks("delete from root where id = 5")),
        (0, Run("commit")),
        (1, Await),
        (1, Run("rollback")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P1-89a: foreign keys under concurrency: REPEATABLE READ/SERIALIZABLE
/// checks after a concurrent delete or key update (serialization
/// failures), deferred checks at commit, cascades/SET NULL/SET DEFAULT vs
/// concurrent child inserts and updates (also of partitioned children),
/// row lock strengths (KEY SHARE vs non-key updates, FOR UPDATE), ADD
/// FOREIGN KEY / VALIDATE / ALTER CONSTRAINT ENFORCED / ATTACH / DETACH
/// [CONCURRENTLY] vs uncommitted writes. Same replies as stock.
#[test]
fn fk_audit_concurrent() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        // c1
        (0, Run("create schema c1")),
        (0, Run("set search_path = c1")),
        (1, Run("set search_path = c1")),
        (0, Run("create table pk (id int primary key, v int)")),
        (0, Run("create table fk (id int references pk)")),
        (
            0,
            Run("insert into pk select g, g from generate_series(1,10) g"),
        ),
        // RR: parent deleted by concurrent committed xact after snapshot
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select count(*) from pk")),
        (0, Run("delete from pk where id = 1")),
        (1, Run("insert into fk values (1)")),
        (1, Run("rollback")),
        // RR: parent key updated concurrently
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select count(*) from pk")),
        (0, Run("update pk set id = 11 where id = 2")),
        (1, Run("insert into fk values (2)")),
        (1, Run("rollback")),
        // RR: parent non-key update concurrently
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select count(*) from pk")),
        (0, Run("update pk set v = 0 where id = 3")),
        (1, Run("insert into fk values (3)")),
        (1, Run("commit")),
        // serializable
        (1, Run("begin isolation level serializable")),
        (1, Run("select count(*) from pk")),
        (0, Run("delete from pk where id = 4")),
        (1, Run("insert into fk values (4)")),
        (1, Run("rollback")),
        // RC: child insert then parent delete in other session waits
        (1, Run("begin")),
        (1, Run("insert into fk values (5)")),
        (0, Blocks("delete from pk where id = 5")),
        (1, Run("commit")),
        (0, Await),
        // RC: parent delete pending, child insert waits, delete rolls back
        (0, Run("begin")),
        (0, Run("delete from pk where id = 6")),
        (1, Blocks("insert into fk values (6)")),
        (0, Run("rollback")),
        (1, Await),
        // update fk to reference a concurrently deleted row
        (0, Run("begin")),
        (0, Run("delete from pk where id = 7")),
        (1, Blocks("update fk set id = 7 where id = 3")),
        (0, Run("commit")),
        (1, Await),
        // RR: parent row inserted concurrently, child refers (not visible in snapshot)
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select count(*) from pk")),
        (0, Run("insert into pk values (20, 20)")),
        (1, Run("insert into fk values (20)")),
        (1, Run("commit")),
        // RR delete parent while child inserted by concurrent committed xact (not visible)
        (0, Run("begin isolation level repeatable read")),
        (0, Run("select count(*) from fk")),
        (1, Run("insert into fk values (8)")),
        (0, Run("delete from pk where id = 8")),
        (0, Run("commit")),
        (0, Run("select * from fk order by 1")),
        (0, Run("select * from pk order by 1")),
        // c2
        (0, Run("create schema c2")),
        (0, Run("set search_path = c2")),
        (1, Run("set search_path = c2")),
        (0, Run("create table pk (id int primary key, v int)")),
        (
            0,
            Run(
                "create table fc (id int references pk on delete cascade on update cascade, n int)",
            ),
        ),
        (
            0,
            Run(
                "create table fn (id int references pk on delete set null on update set null, n int)",
            ),
        ),
        (
            0,
            Run("create table fd (id int default 0 references pk on delete set default, n int)"),
        ),
        (
            0,
            Run("insert into pk select g, g from generate_series(0,10) g"),
        ),
        // child insert in flight, cascade delete waits, then removes it
        (1, Run("begin")),
        (1, Run("insert into fc values (1, 1)")),
        (1, Run("insert into fn values (1, 1)")),
        (1, Run("insert into fd values (1, 1)")),
        (0, Blocks("delete from pk where id = 1")),
        (1, Run("commit")),
        (0, Await),
        (
            0,
            Run("select * from fc union all select * from fn union all select * from fd"),
        ),
        // cascade delete pending, child insert waits then fails
        (0, Run("insert into fc values (3, 3)")),
        (0, Run("begin")),
        (0, Run("delete from pk where id = 2")),
        (1, Blocks("insert into fc values (2, 2)")),
        (0, Run("commit")),
        (1, Await),
        // child moved away to another parent concurrently: survives
        (0, Run("insert into fc values (4, 4), (5, 5)")),
        (1, Run("begin")),
        (1, Run("update fc set id = 6 where n = 4")),
        (0, Blocks("delete from pk where id = 4")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from fc order by n")),
        // child moved onto the parent being deleted
        (1, Run("begin")),
        (1, Run("update fc set id = 7 where n = 5")),
        (0, Blocks("delete from pk where id = 7")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from fc order by n")),
        // cascade update with concurrent child insert
        (1, Run("begin")),
        (1, Run("insert into fc values (8, 8)")),
        (0, Blocks("update pk set id = 108 where id = 8")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from fc order by n")),
        // RR cascade update, child inserted concurrently
        (0, Run("begin isolation level repeatable read")),
        (0, Run("select count(*) from fc")),
        (1, Run("insert into fc values (9, 9)")),
        (0, Run("update pk set id = 109 where id = 9")),
        (0, Run("rollback")),
        // RR set null delete with concurrent child insert
        (0, Run("begin isolation level repeatable read")),
        (0, Run("select count(*) from fn")),
        (1, Run("insert into fn values (10, 10)")),
        (0, Run("delete from pk where id = 10")),
        (0, Run("rollback")),
        (
            0,
            Run(
                "select * from fc union all select * from fn union all select * from fd order by 1, 2",
            ),
        ),
        // set default where default parent gets deleted concurrently
        (0, Run("insert into fd values (3, 33)")),
        (1, Run("begin")),
        (1, Run("delete from pk where id = 0")),
        (0, Run("delete from pk where id = 3")),
        (1, Run("commit")),
        (0, Run("select * from fd order by n")),
        // c3
        (0, Run("create schema c3")),
        (0, Run("set search_path = c3")),
        (1, Run("set search_path = c3")),
        (0, Run("create table pk (id int primary key)")),
        (0, Run("create table fk (id int)")),
        (0, Run("insert into pk values (1), (2), (3)")),
        // ADD FOREIGN KEY vs uncommitted orphan insert
        (1, Run("begin")),
        (1, Run("insert into fk values (9)")),
        (
            0,
            Blocks("alter table fk add constraint f foreign key (id) references pk"),
        ),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from fk")),
        (0, Run("delete from fk")),
        // ADD FOREIGN KEY vs uncommitted parent delete
        (1, Run("begin")),
        (0, Run("insert into fk values (1)")),
        (1, Run("delete from pk where id = 1")),
        (
            0,
            Blocks("alter table fk add constraint f foreign key (id) references pk"),
        ),
        (1, Run("commit")),
        (0, Await),
        (0, Run("insert into pk values (1)")),
        (
            0,
            Run("alter table fk add constraint f foreign key (id) references pk"),
        ),
        // VALIDATE vs uncommitted parent delete
        (0, Run("alter table fk drop constraint f")),
        (
            0,
            Run("alter table fk add constraint f foreign key (id) references pk not valid"),
        ),
        (1, Run("begin")),
        (1, Run("delete from pk where id = 1")),
        (0, Run("alter table fk validate constraint f")),
        (1, Run("commit")),
        (0, Run("select * from fk")),
        (0, Run("insert into pk values (1)")),
        (0, Run("alter table fk validate constraint f")),
        // ENFORCED vs uncommitted orphan insert while NOT ENFORCED
        (0, Run("alter table fk alter constraint f not enforced")),
        (1, Run("begin")),
        (1, Run("insert into fk values (8)")),
        (0, Blocks("alter table fk alter constraint f enforced")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from fk order by 1")),
        (
            0,
            Run("select convalidated, conenforced from pg_constraint where conname = 'f'"),
        ),
        (0, Run("delete from fk where id = 8")),
        // ENFORCED vs uncommitted parent delete
        (0, Run("alter table fk alter constraint f not enforced")),
        (1, Run("begin")),
        (1, Run("delete from pk where id = 1")),
        (0, Blocks("alter table fk alter constraint f enforced")),
        (1, Run("commit")),
        (0, Await),
        (
            0,
            Run("select convalidated, conenforced from pg_constraint where conname = 'f'"),
        ),
        (0, Run("insert into pk values (1)")),
        // VALIDATE with a concurrent orphan insert after VALIDATE started (trigger checks)
        (0, Run("alter table fk alter constraint f enforced")),
        (0, Run("begin")),
        (0, Run("alter table fk validate constraint f")),
        (1, Run("insert into fk values (7)")),
        (0, Run("commit")),
        // ALTER COLUMN TYPE rechecks under lock
        (0, Run("insert into fk values (2)")),
        (1, Run("begin")),
        (1, Run("delete from pk where id = 2")),
        (0, Run("alter table fk alter column id type bigint")),
        (1, Run("rollback")),
        // ATTACH PARTITION on the referencing side vs uncommitted orphan in the new partition
        (
            0,
            Run("create table rc (id int references pk, k int) partition by list (k)"),
        ),
        (0, Run("create table rc2 (id int, k int)")),
        (1, Run("begin")),
        (1, Run("insert into rc2 values (99, 2)")),
        (
            0,
            Blocks("alter table rc attach partition rc2 for values in (2)"),
        ),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from rc")),
        // DETACH a referenced partition vs uncommitted child insert
        (
            0,
            Run("create table pp (id int primary key) partition by list (id)"),
        ),
        (0, Run("create table pp1 partition of pp for values in (1)")),
        (0, Run("create table pp2 partition of pp for values in (2)")),
        (0, Run("insert into pp values (1), (2)")),
        (0, Run("create table pc (id int references pp)")),
        (1, Run("begin")),
        (1, Run("insert into pc values (2)")),
        (0, Blocks("alter table pp detach partition pp2")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from pc")),
        (0, Run("select * from pp")),
        // detach concurrently vs child insert
        (0, Run("delete from pc")),
        (0, Run("insert into pc values (1)")),
        (1, Run("begin")),
        (1, Run("insert into pc values (2)")),
        (
            0,
            Blocks("alter table pp detach partition pp2 concurrently"),
        ),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from pc")),
        (0, Run("select * from pp")),
        // c4
        (0, Run("create schema c4")),
        (0, Run("set search_path = c4")),
        (1, Run("set search_path = c4")),
        (2, Run("set search_path = c4")),
        (
            0,
            Run("create table pk (id int primary key, u int unique, v int)"),
        ),
        (0, Run("create table fk (id int references pk)")),
        (
            0,
            Run("insert into pk select g, g, g from generate_series(1,10) g"),
        ),
        // child insert holds KEY SHARE: non-key update passes, key-ish update waits
        (1, Run("begin")),
        (1, Run("insert into fk values (1)")),
        (0, Run("update pk set v = 100 where id = 1")),
        (0, Blocks("update pk set u = 100 where id = 1")),
        (1, Run("commit")),
        (0, Await),
        // two children of one parent, parent delete waits for both
        (1, Run("begin")),
        (1, Run("insert into fk values (2)")),
        (2, Run("begin")),
        (2, Run("insert into fk values (2)")),
        (0, Blocks("delete from pk where id = 2")),
        (1, Run("commit")),
        (2, Run("rollback")),
        (0, Await),
        // FOR UPDATE on parent blocks child insert, FOR NO KEY UPDATE does not
        (0, Run("begin")),
        (0, Run("select id from pk where id = 3 for no key update")),
        (1, Run("insert into fk values (3)")),
        (0, Run("rollback")),
        (0, Run("begin")),
        (0, Run("select id from pk where id = 3 for update")),
        (1, Blocks("insert into fk values (3)")),
        (0, Run("commit")),
        (1, Await),
        // deferred check sees concurrent delete at commit
        (
            0,
            Run("create table dfk (id int references pk deferrable initially deferred)"),
        ),
        (1, Run("begin")),
        (1, Run("insert into dfk values (4)")),
        (0, Run("delete from pk where id = 4")),
        (1, Run("commit")),
        (0, Run("select * from dfk")),
        // deferred: parent deleted after child insert but before commit
        (1, Run("begin")),
        (1, Run("insert into dfk values (5)")),
        (1, Run("select 1")),
        (0, Run("begin")),
        (0, Run("delete from pk where id = 6")),
        (1, Run("insert into dfk values (6)")),
        (0, Run("commit")),
        (1, Run("commit")),
        // update that moves a pk row to another partition vs child insert
        (
            0,
            Run("create table ppk (id int primary key) partition by range (id)"),
        ),
        (
            0,
            Run("create table ppk1 partition of ppk for values from (0) to (10)"),
        ),
        (
            0,
            Run("create table ppk2 partition of ppk for values from (10) to (20)"),
        ),
        (0, Run("insert into ppk values (1), (2)")),
        (
            0,
            Run("create table pfk (id int references ppk on update cascade)"),
        ),
        (0, Run("begin")),
        (0, Run("update ppk set id = 11 where id = 1")),
        (1, Blocks("insert into pfk values (1)")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("insert into pfk values (2)")),
        (1, Run("begin")),
        (1, Run("insert into pfk values (2)")),
        (0, Blocks("update ppk set id = 12 where id = 2")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from pfk order by 1")),
        // RC: partitioned pk delete vs child insert
        (0, Run("insert into ppk values (3)")),
        (0, Run("begin")),
        (0, Run("delete from ppk where id = 3")),
        (1, Blocks("insert into pfk values (3)")),
        (0, Run("commit")),
        (1, Await),
        // self reference concurrency
        (
            0,
            Run("create table t (id int primary key, p int references t on delete cascade)"),
        ),
        (0, Run("insert into t values (1, null)")),
        (1, Run("begin")),
        (1, Run("insert into t values (2, 1)")),
        (0, Blocks("delete from t where id = 1")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from t")),
        // c5
        (0, Run("create schema c5")),
        (0, Run("set search_path = c5")),
        (1, Run("set search_path = c5")),
        (0, Run("create table pk (id int primary key)")),
        (
            0,
            Run("create table dfk (id int references pk deferrable initially deferred)"),
        ),
        (0, Run("insert into pk values (1), (2), (3), (4)")),
        // RR deferred check at commit after concurrent delete
        (1, Run("begin isolation level repeatable read")),
        (1, Run("insert into dfk values (1)")),
        (0, Run("delete from pk where id = 1")),
        (1, Run("commit")),
        // serializable deferred
        (1, Run("begin isolation level serializable")),
        (1, Run("insert into dfk values (2)")),
        (0, Run("delete from pk where id = 2")),
        (1, Run("commit")),
        // RR referencing partitioned table
        (
            0,
            Run("create table pfk (id int references pk, k int) partition by list (k)"),
        ),
        (
            0,
            Run("create table pfk1 partition of pfk for values in (1)"),
        ),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select 1")),
        (0, Run("delete from pk where id = 3")),
        (1, Run("insert into pfk values (3, 1)")),
        (1, Run("rollback")),
        // RR delete of parent whose child was deleted concurrently (not visible)
        (0, Run("insert into pfk values (4, 1)")),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select count(*) from pfk")),
        (0, Run("delete from pfk")),
        (1, Run("delete from pk where id = 4")),
        (1, Run("commit")),
        // serializable write skew: child insert vs parent delete in two serializable xacts
        (0, Run("insert into pk values (5)")),
        (0, Run("begin isolation level serializable")),
        (0, Run("select count(*) from dfk")),
        (1, Run("begin isolation level serializable")),
        (1, Run("insert into dfk values (5)")),
        (0, Run("delete from pk where id = 5")),
        (1, Blocks("commit")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("select * from pk order by 1")),
        (0, Run("select * from dfk order by 1")),
        // c6
        (0, Run("create schema c6")),
        (0, Run("set search_path = c6")),
        (1, Run("set search_path = c6")),
        (0, Run("create table pk (id int primary key)")),
        (0, Run("insert into pk values (1), (2), (3), (4)")),
        (
            0,
            Run("create table pf (id int, k int) partition by list (k)"),
        ),
        (0, Run("create table pf1 partition of pf for values in (1)")),
        (0, Run("create table pf2 partition of pf for values in (2)")),
        // ADD FK on a partitioned table vs uncommitted orphan in a partition
        (1, Run("begin")),
        (1, Run("insert into pf2 values (9, 2)")),
        (
            0,
            Blocks(
                "alter table pf add constraint f foreign key (id) references pk on delete set null",
            ),
        ),
        (1, Run("commit")),
        (0, Await),
        (0, Run("delete from pf")),
        (
            0,
            Run(
                "alter table pf add constraint f foreign key (id) references pk on delete set null",
            ),
        ),
        // cascade set null into partitions vs concurrent update of the child row
        (0, Run("insert into pf values (1, 1), (1, 2)")),
        (1, Run("begin")),
        (1, Run("update pf set id = 2 where k = 2")),
        (0, Blocks("delete from pk where id = 1")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from pf order by k")),
        // child row moved to the other partition concurrently
        (0, Run("insert into pf values (3, 1)")),
        (1, Run("begin")),
        (1, Run("update pf set k = 2 where id = 3")),
        (0, Blocks("delete from pk where id = 3")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from pf order by k, id")),
        // RR: set null reaching a row moved concurrently
        (0, Run("insert into pf values (4, 1)")),
        (0, Run("begin isolation level repeatable read")),
        (0, Run("select count(*) from pf")),
        (1, Run("update pf set k = 2 where id = 4")),
        (0, Run("delete from pk where id = 4")),
        (0, Run("rollback")),
        (0, Run("select * from pf order by k, id")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 3, steps), lock_steps(&ours, 3, steps));
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-24: DDL waits for DML and DML for DDL: CREATE TRIGGER (ShareRowExclusiveLock)
/// blocks an UPDATE and is blocked by one; ALTER SEQUENCE waits for the
/// lock nextval holds to the end of its transaction, and nextval for an
/// uncommitted ALTER SEQUENCE (it then sees the new MAXVALUE); REINDEX
/// CONCURRENTLY waits for a reader without blocking writers. Same replies
/// as stock.
#[test]
fn ddl_dml_lock_waits() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table a (i int)")),
        (0, Run("insert into a values (3)")),
        (
            0,
            Run(
                "create function f() returns trigger language plpgsql as $$ begin return null; end $$",
            ),
        ),
        (0, Run("begin")),
        (
            0,
            Run("create trigger t after update on a execute procedure f()"),
        ),
        (1, Blocks("update a set i = 4 where i = 3")),
        (0, Run("commit")),
        (1, Await),
        (1, Run("begin")),
        (1, Run("update a set i = 5 where i = 4")),
        (
            0,
            Blocks("create trigger t2 after update on a execute procedure f()"),
        ),
        (1, Run("commit")),
        (0, Await),
        // sequences
        (0, Run("create sequence s")),
        (0, Run("begin")),
        (0, Run("alter sequence s maxvalue 3")),
        (1, Blocks("select nextval('s') from generate_series(1, 5)")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("alter sequence s maxvalue 5")),
        (1, Run("begin")),
        (1, Run("select nextval('s')")),
        (0, Blocks("alter sequence s maxvalue 20 restart with 10")),
        (1, Run("commit")),
        (0, Await),
        (1, Run("select nextval('s')")),
        // REINDEX CONCURRENTLY
        (0, Run("create table r (id int primary key, d text)")),
        (0, Run("insert into r values (1, 'a'), (2, 'b')")),
        (1, Run("begin")),
        (1, Run("select d from r where id = 1")),
        (2, Blocks("reindex table concurrently r")),
        (0, Run("insert into r values (3, 'c')")),
        (1, Run("commit")),
        (2, Await),
        (0, Run("select * from r order by id")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 3, steps), lock_steps(&ours, 3, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-32: ALTER TABLE takes each subcommand's lock level: VALIDATE
/// CONSTRAINT (ShareUpdateExclusiveLock) lets readers and writers through;
/// ADD FOREIGN KEY (ShareRowExclusiveLock on both tables) lets readers of
/// the referenced table through but blocks its writers. A SELECT that
/// waited behind NO INHERIT still scans the child it found before the
/// wait; VACUUM (SKIP_LOCKED) skips a locked table with a warning. Same
/// replies as stock.
#[test]
fn alter_table_lock_levels() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table a (i int primary key)")),
        (0, Run("create table b (a_id int)")),
        (0, Run("insert into a values (0), (1), (2), (3)")),
        (
            0,
            Run("insert into b select g % 4 from generate_series(1, 100) g"),
        ),
        (
            0,
            Run("alter table b add constraint bfk foreign key (a_id) references a (i) not valid"),
        ),
        (0, Run("begin")),
        (0, Run("alter table b validate constraint bfk")),
        (1, Run("select count(*) from b where a_id = 1")),
        (1, Run("insert into b values (2)")),
        (0, Run("commit")),
        (0, Run("alter table b drop constraint bfk")),
        (0, Run("begin")),
        (
            0,
            Run("alter table b add constraint bfk foreign key (a_id) references a (i)"),
        ),
        (1, Run("select count(*) from a")),
        (1, Blocks("insert into a values (4)")),
        (0, Run("commit")),
        (1, Await),
        // inheritance children found before a wait
        (0, Run("create table p (a int)")),
        (0, Run("insert into p values (1)")),
        (0, Run("create table c1 () inherits (p)")),
        (0, Run("insert into c1 values (10)")),
        (0, Run("begin")),
        (0, Run("alter table c1 no inherit p")),
        (1, Blocks("select sum(a) from p")),
        (0, Run("commit")),
        (1, Await),
        (1, Run("select sum(a) from p")),
        // SKIP_LOCKED
        (0, Run("begin")),
        (0, Run("lock table b in share mode")),
        (1, Run("vacuum (skip_locked) a, b")),
        (1, Run("analyze (skip_locked) b")),
        (0, Run("commit")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-40: an INSERT through a partitioned parent locks each partition a
/// row reaches (RowExclusiveLock), so TRUNCATE of that leaf waits for it
/// while other leaves stay free; an INSERT that waited for TRUNCATE of
/// its leaf writes the new file (P2-42: it starts over); ATTACH PARTITION takes only
/// ShareUpdateExclusiveLock on the parent, and an INSERT that waited for
/// the default partition rechecks its narrowed constraint. ALTER INDEX
/// ... ATTACH PARTITION locks the tables and the index. Same replies as
/// stock.
#[test]
fn partition_routing_locks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (
            0,
            Run("create table pt (a int, b text) partition by range (a)"),
        ),
        (
            0,
            Run("create table pt1 partition of pt for values from (0) to (10)"),
        ),
        (0, Run("create table pdef partition of pt default")),
        (0, Run("create table pt2 (a int, b text)")),
        (0, Run("begin")),
        (0, Run("insert into pt values (1, 'x')")),
        (1, Blocks("truncate pt1")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("select count(*) from pt1")),
        // an insert that waited for TRUNCATE of its leaf writes the new file
        (1, Run("begin")),
        (1, Run("truncate pt1")),
        (0, Blocks("insert into pt values (3, 't')")),
        (1, Run("commit")),
        (0, Await),
        (1, Run("begin")),
        (1, Run("truncate pt1")),
        (0, Blocks("ext:insert into pt values (4, 'e')")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from pt1 order by a")),
        (0, Run("begin")),
        (0, Run("insert into pt values (50, 'y')")),
        (1, Run("truncate pt1")),
        (0, Run("commit")),
        (1, Run("begin")),
        (
            1,
            Run("alter table pt attach partition pt2 for values from (10) to (20)"),
        ),
        (0, Run("insert into pt values (2, 'w')")),
        (0, Blocks("insert into pt values (15, 'z')")),
        (1, Run("commit")),
        (0, Await),
        (1, Run("begin")),
        (1, Run("lock table pdef")),
        (0, Blocks("insert into pt values (70, 'v')")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select tableoid::regclass, * from pt order by a")),
        (0, Run("create index pti on only pt (a)")),
        (0, Run("create index pt1i on pt1 (a)")),
        (1, Run("begin")),
        (1, Run("lock table pt1")),
        (0, Blocks("alter index pti attach partition pt1i")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("create index pt2i on pt2 (a)")),
        (0, Run("begin")),
        (0, Run("alter index pti attach partition pt2i")),
        (1, Blocks("insert into pt2 values (12, 'u')")),
        (0, Run("commit")),
        (1, Await),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-42: a statement that waited for a table lock sees what the holder
/// committed (lmgr.c LockRelationOid's AcceptInvalidationMessages): a new
/// column and unique index at parse time, in both protocols, and a unique
/// index or check constraint made on the leaf partition an INSERT routes
/// to (locked at execution: the INSERT starts over). Same replies as stock.
#[test]
fn lock_wait_sees_ddl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table lw (a int)")),
        (0, Run("insert into lw values (1)")),
        (1, Run("begin")),
        (1, Run("alter table lw add column b int default 7")),
        (0, Blocks("select * from lw")),
        (1, Run("commit")),
        (0, Await),
        (1, Run("begin")),
        (1, Run("alter table lw add column c text default 'x'")),
        (0, Blocks("ext:select * from lw")),
        (1, Run("commit")),
        (0, Await),
        (1, Run("begin")),
        (1, Run("create unique index lwi on lw (a)")),
        (0, Blocks("insert into lw values (1)")),
        (1, Run("commit")),
        (0, Await),
        (
            0,
            Run("create table lp (a int, b text) partition by list (a)"),
        ),
        (
            0,
            Run("create table lp1 partition of lp for values in (1, 2)"),
        ),
        (0, Run("insert into lp values (1, 'x')")),
        (1, Run("begin")),
        (1, Run("create unique index lp1i on lp1 (a)")),
        (0, Blocks("insert into lp values (1, 'y')")),
        (1, Run("commit")),
        (0, Await),
        (1, Run("begin")),
        (
            1,
            Run("alter table lp1 add constraint lp1c check (b <> 'z')"),
        ),
        (0, Blocks("ext:insert into lp values (2, 'z')")),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select * from lp order by a")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-46: a DDL statement that waited for a lock while another session
/// committed DDL keeps its own earlier changes (CREATE SCHEMA's schema
/// under its CREATE TABLE element) and the other session's (a DO block's
/// DDL commits without dropping the table committed meanwhile).
#[test]
fn lock_wait_keeps_own_ddl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table lk (a int primary key)")),
        (1, Run("begin")),
        (1, Run("lock table lk in share row exclusive mode")),
        (1, Run("create table lk_other1 (x int)")),
        (
            0,
            Blocks("create schema lks create table abc (f1 int references lk)"),
        ),
        (1, Run("commit")),
        (0, Await),
        (0, Run("insert into lks.abc values (null)")),
        (0, Run("select count(*) from lk_other1")),
        (1, Run("begin")),
        (1, Run("lock table lk in share row exclusive mode")),
        (1, Run("create table lk_other2 (x int)")),
        (
            0,
            Blocks("do $$ begin create table lk_t2 (f int references lk); end $$"),
        ),
        (1, Run("commit")),
        (0, Await),
        (0, Run("select count(*) from lk_other2")),
        (1, Run("select count(*) from lk_other2")),
        (0, Run("select count(*) from lk_t2")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-62: cached plans of PL/pgSQL statements, SQL functions, prepared
/// statements and PL/pgSQL cursors are rechecked after DDL another
/// session committed (plancache.c CheckCachedPlan: AcquireExecutorLocks,
/// then replan if invalidated), whether or not the statement waited for
/// the DDL's lock. Same replies as stock.
#[test]
fn cached_plan_revalidation() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let s = |x: String| -> &'static str { Box::leak(x.into_boxed_str()) };
    let setup = "drop table if exists pc cascade; deallocate all; \
        create table pc (a int, b int); \
        insert into pc select g, g from generate_series(1, 2000) g; \
        create index pc_a on pc (a); analyze pc";
    let sel = "select pc::text from pc where a = 5";
    let rec = "select * into r from pc where a = 5; return r::text";
    // (DDL, PL/pgSQL statements, SQL function / PREPARE / cursor query)
    let cases: &[(&str, &str, &str)] = &[
        ("drop index pc_a", rec, sel),
        (
            "create unique index pc_b on pc (b)",
            "insert into pc values (0, -1); return 'ok'",
            "insert into pc values (0, -1) returning 'ok'",
        ),
        ("alter table pc add column c int default 9", rec, sel),
        (
            "alter table pc alter column b type text using b::text || 'x'",
            rec,
            sel,
        ),
        (
            "drop table pc; create table pc (a int, b text); insert into pc values (5, 'new')",
            rec,
            sel,
        ),
    ];
    let mut scenarios: Vec<(String, Vec<(usize, Lk)>)> = Vec::new();
    for &(ddl, pl, q) in cases {
        let callers = [
            (
                "plpgsql",
                format!(
                    "create or replace function pcf() returns text language plpgsql as $f$ declare r record; begin {pl}; end $f$"
                ),
                "select pcf()",
            ),
            (
                "sql function",
                format!(
                    "create or replace function pcf() returns text language sql as $f$ {q} $f$"
                ),
                "select pcf()",
            ),
            ("prepare", format!("prepare pcp as {q}"), "execute pcp"),
            (
                "plpgsql cursor",
                format!(
                    "create or replace function pcf() returns text language plpgsql as $f$ declare c cursor for {q}; r text; begin open c; fetch c into r; close c; return r; end $f$"
                ),
                "select pcf()",
            ),
        ];
        for (who, create, call) in callers {
            if who == "plpgsql cursor" && q.starts_with("insert") {
                continue;
            }
            let create = s(create);
            for wait in [false, true] {
                let mut steps = vec![(0, Run(setup)), (0, Run(create)), (0, Run(call))];
                if wait {
                    steps.push((1, Run("begin")));
                }
                for d in ddl.split("; ") {
                    steps.push((1, Run(d)));
                }
                if wait {
                    steps.push((0, Blocks(call)));
                    steps.push((1, Run("commit")));
                    steps.push((0, Await));
                } else {
                    steps.push((0, Run(call)));
                }
                steps.push((0, Run(call)));
                scenarios.push((format!("{who}, {ddl}, wait {wait}"), steps));
            }
        }
    }
    let (stock, ours) = both(&bin);
    let mut bad = Vec::new();
    for (name, steps) in &scenarios {
        let a = lock_steps(&stock, 2, steps);
        assert!(
            a.iter().any(|l| l.contains("blocks: true")) || !name.ends_with("true"),
            "{}",
            a.join("\n")
        );
        let b = lock_steps(&ours, 2, steps);
        if a != b {
            bad.push(format!(
                "{name}:\n--- stock\n{}\n--- ours\n{}",
                a.join("\n"),
                b.join("\n")
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// P2-63: a utility statement that waited for a lock behind a table
/// rewrite reads with the snapshot it started with or a new one, as stock
/// does (PortalRunUtility's snapshot comes before ProcessUtility's locks;
/// parse analysis locks before it; a rewrite is not MVCC-safe). Same
/// replies as stock.
#[test]
fn utility_lock_wait_snapshot() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let setup = "drop table if exists rw, rw2 cascade; \
        create table rw (a int, b int); insert into rw values (1, 1), (2, 2); \
        create materialized view rwm as select a from rw; \
        deallocate all; prepare rwp as select * from rw";
    let stmts = [
        "create table rw2 as select * from rw",
        "copy rw to stdout",
        "copy (select * from rw) to stdout",
        "refresh materialized view rwm",
        "explain (analyze, costs off, timing off, summary off, buffers off) select * from rw",
        "ext:create table rw2 as select * from rw",
        "ext:copy rw to stdout",
        "create table rw2 as execute rwp",
        "select * into rw2 from rw",
    ];
    let (stock, ours) = both(&bin);
    let mut bad = Vec::new();
    for stmt in stmts {
        let steps = [
            (0, Run(setup)),
            (1, Run("begin")),
            (
                1,
                Run("alter table rw alter column b type text using b || 'x'"),
            ),
            (0, Blocks(stmt)),
            (1, Run("commit")),
            (0, Await),
            (0, Run("select count(*) from rw2")),
            (0, Run("select count(*) from rwm")),
        ];
        let a = lock_steps(&stock, 2, &steps);
        let b = lock_steps(&ours, 2, &steps);
        if a != b {
            bad.push(format!(
                "{stmt}:\n--- stock\n{}\n--- ours\n{}",
                a.join("\n"),
                b.join("\n")
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// P2-63: a named statement over the extended protocol (Parse once, then
/// Bind/Execute) locks and rechecks its plan at Bind like stock's
/// exec_bind_message → GetCachedPlan (CheckCachedPlan, AcquireExecutorLocks,
/// RevalidateCachedQuery) after DDL another session committed, with or
/// without a lock wait; a changed result shape is `cached plan must not
/// change result type`. Same replies as stock.
#[test]
fn cached_plan_revalidation_extended() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let s = |x: String| -> &'static str { Box::leak(x.into_boxed_str()) };
    let setup = "drop table if exists pc cascade; deallocate all; \
        create table pc (a int, b int); \
        insert into pc select g, g from generate_series(1, 2000) g; \
        create index pc_a on pc (a); analyze pc";
    let sel = "select pc::text from pc where a = 5";
    let star = "select * from pc where a = 5";
    let ins = "insert into pc values (0, -1) returning 'ok'";
    let add = "alter table pc add column c int default 9";
    let typ = "alter table pc alter column b type text using b::text || 'x'";
    let cases: &[(&str, &str)] = &[
        ("drop index pc_a", sel),
        ("create unique index pc_b on pc (b)", ins),
        (add, sel),
        (add, star),
        (typ, sel),
        (typ, star),
        (
            "drop table pc; create table pc (a int, b text); insert into pc values (5, 'new')",
            sel,
        ),
        ("drop table pc", sel),
    ];
    let mut scenarios: Vec<(String, Vec<(usize, Lk)>)> = Vec::new();
    for &(ddl, q) in cases {
        let parse = s(format!("parse:pcn:{q}"));
        let call = "bind:pcn";
        for wait in [false, true] {
            let mut steps = vec![(0, Run(setup)), (0, Run(parse)), (0, Run(call))];
            if wait {
                steps.push((1, Run("begin")));
            }
            for d in ddl.split("; ") {
                steps.push((1, Run(d)));
            }
            if wait {
                steps.push((0, Blocks(call)));
                steps.push((1, Run("commit")));
                steps.push((0, Await));
            } else {
                steps.push((0, Run(call)));
            }
            steps.push((0, Run(call)));
            scenarios.push((format!("{ddl}, {q}, wait {wait}"), steps));
        }
    }
    let (stock, ours) = both(&bin);
    let mut bad = Vec::new();
    for (name, steps) in &scenarios {
        let a = lock_steps(&stock, 2, steps);
        assert!(
            a.iter().any(|l| l.contains("blocks: true")) || !name.ends_with("true"),
            "{}",
            a.join("\n")
        );
        let b = lock_steps(&ours, 2, steps);
        if a != b {
            bad.push(format!(
                "{name}:\n--- stock\n{}\n--- ours\n{}",
                a.join("\n"),
                b.join("\n")
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// P2-35: ALTER TABLE ... DETACH PARTITION CONCURRENTLY marks the
/// partition detach pending and commits, then waits for the parent's
/// lockers: READ COMMITTED statements from then on skip the partition,
/// a REPEATABLE READ snapshot from before still sees it. A detach stopped
/// while waiting (lock_timeout) stays pending: no second detach, no ALTER
/// of the partition, until FINALIZE. Not allowed in a transaction block.
/// Same replies as stock.
#[test]
fn detach_partition_concurrently() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let parts = "select relname, relispartition, relpartbound is null from pg_class where relname like 'dp_' order by 1";
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table dp (a int) partition by list (a)")),
        (0, Run("create table dp1 partition of dp for values in (1)")),
        (0, Run("create table dp2 partition of dp for values in (2)")),
        (0, Run("create table dp3 partition of dp for values in (3)")),
        (0, Run("create table dp4 partition of dp for values in (4)")),
        (0, Run("insert into dp values (1), (2), (3), (4)")),
        (0, Run("begin")),
        (0, Run("alter table dp detach partition dp4 concurrently")),
        (0, Run("rollback")),
        // READ COMMITTED: gone as soon as the mark commits
        (0, Run("begin")),
        (0, Run("select * from dp order by a")),
        (
            1,
            Blocks("alter table dp detach partition dp2 concurrently"),
        ),
        (0, Run("select * from dp order by a")),
        (0, Run(parts)),
        (0, Run("insert into dp values (2)")),
        (0, Run("rollback")),
        (1, Await),
        (0, Run(parts)),
        // REPEATABLE READ from before the mark: still there
        (0, Run("begin isolation level repeatable read")),
        (0, Run("select * from dp order by a")),
        (
            1,
            Blocks("alter table dp detach partition dp3 concurrently"),
        ),
        (0, Run("select * from dp order by a")),
        (0, Run("insert into dp values (3)")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("select * from dp3 order by a")),
        // stopped while waiting: pending until FINALIZE
        (0, Run("begin")),
        (0, Run("select * from dp order by a")),
        (1, Run("set lock_timeout = '200ms'")),
        (1, Run("alter table dp detach partition dp1 concurrently")),
        (1, Run("reset lock_timeout")),
        (0, Run("commit")),
        (0, Run("select * from dp order by a")),
        (0, Run("select * from pg_partition_tree('dp1')")),
        (1, Run("alter table dp detach partition dp4 concurrently")),
        (1, Run("alter table dp detach partition dp1")),
        (1, Run("alter table dp1 add column b int")),
        (1, Run("alter table dp detach partition dp4 finalize")),
        (1, Run("alter table dp detach partition dp1 finalize")),
        (0, Run(parts)),
        (
            0,
            Run("select count(*) from pg_inherits where inhparent = 'dp'::regclass"),
        ),
    ];
    let (stock, ours) = both(&bin);
    // (stock's lock timeout names the virtual transaction it waited for;
    // ours has no such context)
    let run = |srv| {
        let mut v = lock_steps(srv, 2, steps);
        v.retain(|l| !l.contains("on virtual transaction"));
        v
    };
    let (a, b) = (run(&stock), run(&ours));
    assert!(
        a.iter().any(|l| l.contains("blocks: true"))
            && a.iter().any(|l| l.contains("already pending detach")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-51: a partition whose detach is pending is still attached: its
/// constraint applies to writes on it, and its bound counts in the
/// overlap check of a new partition. DROP of a partition locks the
/// default partition. The second transaction of DETACH CONCURRENTLY
/// keeps catalogs another session committed meanwhile. Same replies as
/// stock.
#[test]
fn detach_partition_pending_gaps() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table dc (a int) partition by list (a)")),
        (0, Run("create table dc1 partition of dc for values in (1)")),
        (0, Run("create table dc2 partition of dc for values in (2)")),
        (0, Run("insert into dc values (1), (2)")),
        // a cancelled detach leaves dc2 pending
        (0, Run("begin")),
        (0, Run("select * from dc order by a")),
        (1, Run("set lock_timeout = '200ms'")),
        (1, Run("alter table dc detach partition dc2 concurrently")),
        (1, Run("reset lock_timeout")),
        (0, Run("commit")),
        (0, Run("select * from dc order by a")),
        // (1) its partition constraint still applies
        (0, Run("update dc2 set a = 5")),
        (0, Run("insert into dc2 values (7)")),
        (0, Run("update dc2 set a = 2")),
        (0, Run("select * from dc2 order by a")),
        // (4) its bound still counts
        (0, Run("create table dcx partition of dc for values in (2)")),
        (0, Run("create table dcy (a int)")),
        (
            0,
            Run("alter table dc attach partition dcy for values in (2)"),
        ),
        (0, Run("alter table dc detach partition dc2 finalize")),
        (0, Run("update dc2 set a = 5")),
        (
            0,
            Run("alter table dc attach partition dcy for values in (2)"),
        ),
        // (3) DROP of a partition locks the default partition
        (0, Run("create table dd (a int) partition by list (a)")),
        (0, Run("create table dd1 partition of dd for values in (1)")),
        (0, Run("create table dddef partition of dd default")),
        (1, Run("begin")),
        (1, Run("lock table dddef in access share mode")),
        (0, Blocks("drop table dd1")),
        (1, Run("commit")),
        (0, Await),
        // (2) DDL committed while DETACH CONCURRENTLY's second transaction
        // waited (on dq1's pg_class row) survives
        (0, Run("create table dq (a int) partition by list (a)")),
        (0, Run("create table dq1 partition of dq for values in (1)")),
        (1, Run("begin")),
        (
            1,
            Run("select relname from pg_class where relname = 'dq1' for update"),
        ),
        (
            0,
            Blocks("alter table dq detach partition dq1 concurrently"),
        ),
        (1, Run("create table dqz (a int)")),
        (1, Run("commit")),
        (0, Await),
        (2, Run("select count(*) from dqz")),
        (2, Run("select count(*) from dq")),
        (
            2,
            Run("select relname, relispartition from pg_class where relname like 'dq%' order by 1"),
        ),
        (0, Run("select count(*) from dqz")),
    ];
    let (stock, ours) = both(&bin);
    let run = |srv| {
        let mut v = lock_steps(srv, 3, steps);
        v.retain(|l| !l.contains("on virtual transaction"));
        v
    };
    let (a, b) = (run(&stock), run(&ours));
    assert!(
        a.iter().filter(|l| l.contains("blocks: true")).count() == 2,
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-21: SERIALIZABLE is SSI. Write skew (each reads what the other
/// writes) fails one COMMIT with 40001, whether the reads are seq scans
/// (relation SIREAD locks) or index scans (btree page and tuple locks,
/// also for a phantom insert); disjoint rows read through an index don't
/// conflict; SIREAD rows in pg_locks. Same replies as stock.
#[test]
fn serializable_write_skew() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let siread = "select locktype, relation::regclass, page, tuple, mode from pg_locks where mode = 'SIReadLock' order by 1, 2, 3, 4";
    let steps: &[(usize, Lk)] = &[
        (
            0,
            Run("create table doc (name text primary key, on_call bool)"),
        ),
        (
            0,
            Run("insert into doc values ('alice', true), ('bob', true)"),
        ),
        // seq scans
        (0, Run("begin isolation level serializable")),
        (1, Run("begin isolation level serializable")),
        (0, Run("select count(*) from doc where on_call")),
        (1, Run("select count(*) from doc where on_call")),
        (0, Run(siread)),
        (
            0,
            Run("update doc set on_call = false where name = 'alice'"),
        ),
        (1, Run("update doc set on_call = false where name = 'bob'")),
        (0, Run("commit")),
        (1, Run("commit")),
        (0, Run("select * from doc order by name")),
        // index scans: a phantom (both check, both insert)
        (0, Run("create table shift (day int, who text)")),
        (0, Run("create index on shift (day)")),
        (0, Run("set enable_seqscan = off")),
        (1, Run("set enable_seqscan = off")),
        (0, Run("begin isolation level serializable")),
        (1, Run("begin isolation level serializable")),
        (0, Run("select count(*) from shift where day = 1")),
        (1, Run("select count(*) from shift where day = 1")),
        (0, Run("insert into shift values (1, 'alice')")),
        (1, Run("insert into shift values (1, 'bob')")),
        (1, Run("commit")),
        (0, Run("commit")),
        // disjoint rows by primary key: no conflict
        (0, Run("update doc set on_call = true")),
        (0, Run("begin isolation level serializable")),
        (1, Run("begin isolation level serializable")),
        (0, Run("select * from doc where name = 'alice'")),
        (1, Run("select * from doc where name = 'bob'")),
        (1, Run(siread)),
        (
            0,
            Run("update doc set on_call = false where name = 'alice'"),
        ),
        (1, Run("update doc set on_call = false where name = 'bob'")),
        (0, Run("commit")),
        (1, Run("commit")),
        // the same rows: write skew through the index
        (0, Run("update doc set on_call = true")),
        (0, Run("begin isolation level serializable")),
        (1, Run("begin isolation level serializable")),
        (
            0,
            Run("select * from doc where name in ('alice', 'bob') order by name"),
        ),
        (
            1,
            Run("select * from doc where name in ('alice', 'bob') order by name"),
        ),
        (
            0,
            Run("update doc set on_call = false where name = 'alice'"),
        ),
        (1, Run("update doc set on_call = false where name = 'bob'")),
        (0, Run("commit")),
        (1, Run("commit")),
        (0, Run("select * from doc order by name")),
        (0, Run("select * from shift order by who")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("could not serialize")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-50: a bitmap heap scan SIREAD-locks every visible tuple of a page
/// when it enters the page (promoted to a page lock), so with LIMIT 1 a
/// concurrent update of a matching tuple the LIMIT didn't return still
/// makes an rw-conflict: with the write skew on `other`, one of the two
/// fails. Same replies as stock (also with the heap locks in pg_locks).
#[test]
fn serializable_bitmap_limit() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let heap_locks = "select locktype, relation::regclass, page, tuple, mode from pg_locks where mode = 'SIReadLock' and locktype in ('page', 'tuple') order by 1, 2, 3, 4";
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table bm (id int, k int)")),
        (
            0,
            Run("insert into bm select i, 1 from generate_series(1, 20) i"),
        ),
        (0, Run("create index bm_k on bm (k)")),
        (0, Run("create table other (v int)")),
        (0, Run("set enable_seqscan = off")),
        (0, Run("set enable_indexscan = off")),
        (0, Run("begin isolation level serializable")),
        (1, Run("begin isolation level serializable")),
        (0, Run("select id from bm where k = 1 limit 1")),
        (0, Run(heap_locks)),
        (1, Run("select count(*) from other")),
        (0, Run("insert into other values (1)")),
        (1, Run("update bm set k = 2 where id = 20")),
        (0, Run("commit")),
        (1, Run("commit")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("could not serialize")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-21 (b): GIN, GiST and hash scans SIREAD-lock index pages (GIN a
/// posting tree root or entry leaf, GiST the pages read, hash the bucket),
/// not the table: two serializable transactions that each read one key and
/// insert another, on pages the other didn't read, both commit. SIREAD
/// rows in pg_locks. Same replies as stock.
#[test]
fn serializable_index_pages() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    // the index locks only: a bitmap heap scan locks heap tuples
    // page-at-a-time in stock, one at a time in ours
    let siread = "select locktype, relation::regclass, page, mode from pg_locks l join pg_class c on c.oid = l.relation where mode = 'SIReadLock' and relkind = 'i' order by 1, 2, 3";
    let mut steps: Vec<(usize, Lk)> = vec![
        (0, Run("create table g (p int4[])")),
        (
            0,
            Run("insert into g select array[1] from generate_series(1, 8192)"),
        ),
        (
            0,
            Run("insert into g select array[i] from generate_series(2, 800) i"),
        ),
        (
            0,
            Run("create index g_p on g using gin (p) with (fastupdate = off)"),
        ),
        (0, Run("create table pt (id int, p point)")),
        (
            0,
            Run("insert into pt select i, point(i * 10, i * 10) from generate_series(1, 1000) i"),
        ),
        (0, Run("create index pt_p on pt using gist (p)")),
        (0, Run("create table h (id int, v int)")),
        (
            0,
            Run("insert into h select i, (i - 1) / 10 * 10 + 10 from generate_series(1, 40) i"),
        ),
        (0, Run("create index h_v on h using hash (v)")),
        (0, Run("create table other (v int)")),
    ];
    // (s0 reads, s1 reads, s0 writes, s1 writes); s1 also reads what s0
    // writes to `other`, so s1's write must miss s0's locks
    let pairs: &[(&str, &str, &str, &str)] = &[
        // GIN: a posting tree's root vs the last entry leaf
        (
            "select p from g where p @> array[1] limit 1",
            "select count(*) from g where p @> array[800]",
            "insert into g values (array[1])",
            "insert into g values (array[800])",
        ),
        // GiST: opposite corners
        (
            "select count(*) from pt where p << point(1000, 1000)",
            "select count(*) from pt where p >> point(9000, 9000)",
            "insert into pt values (0, point(500, 500))",
            "insert into pt values (0, point(9500, 9500))",
        ),
        // hash: different buckets
        (
            "select count(*) from h where v = 20",
            "select count(*) from h where v = 30",
            "insert into h values (0, 50)",
            "insert into h values (0, 60)",
        ),
    ];
    for &(r0, r1, w0, w1) in pairs {
        steps.extend([
            (0, Run("set enable_seqscan = off")),
            (1, Run("set enable_seqscan = off")),
            (0, Run("begin isolation level serializable")),
            (1, Run("begin isolation level serializable")),
            (0, Run(r0)),
            (1, Run("select count(*) from other")),
            (1, Run(r1)),
            (0, Run(siread)),
            (0, Run("insert into other values (1)")),
            (0, Run(w0)),
            (1, Run(w1)),
            (0, Run("commit")),
            (1, Run("commit")),
        ]);
    }
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, &steps), lock_steps(&ours, 2, &steps));
    assert!(
        !a.iter().any(|l| l.contains("could not serialize")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-21 (c): SERIALIZABLE READ ONLY DEFERRABLE waits for a safe
/// snapshot: until the concurrent read-write serializable transaction
/// ends (pg_safe_snapshot_blocking_pids names it), then runs. When that
/// writer commits with an rw-edge out to a transaction committed before
/// the reader's snapshot (the read-only anomaly), the reader takes a new
/// snapshot and sees its write. A read-only one with no writer running
/// doesn't wait. Same replies as stock.
#[test]
fn serializable_deferrable() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let deferrable = "begin isolation level serializable read only deferrable";
    let blockers = "select pg_safe_snapshot_blocking_pids((select pid from dp where k = 1)) \
                    = array[(select pid from dp where k = 0)], \
                    pg_isolation_test_session_is_blocked((select pid from dp where k = 1), '{0}')";
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table acct (id text primary key, bal int)")),
        (0, Run("insert into acct values ('X', 0), ('Y', 0)")),
        (0, Run("create table dp (k int, pid int)")),
        (0, Run("insert into dp values (0, pg_backend_pid())")),
        (1, Run("insert into dp values (1, pg_backend_pid())")),
        // no writer: no wait
        (1, Run(deferrable)),
        (1, Run("select * from acct order by id")),
        (1, Run("commit")),
        // a writer: wait until it commits
        (0, Run("begin isolation level serializable")),
        (0, Run("update acct set bal = 5 where id = 'X'")),
        (1, Run(deferrable)),
        (1, Blocks("select * from acct order by id")),
        (3, Run(blockers)),
        (0, Run("commit")),
        (1, Await),
        (1, Run("commit")),
        (3, Run(blockers)),
        // the read-only anomaly: the first snapshot turns unsafe
        (0, Run("update acct set bal = 0")),
        (2, Run("begin isolation level serializable")),
        (2, Run("select bal from acct where id = 'X'")),
        (2, Run("select bal from acct where id = 'Y'")),
        (0, Run("begin isolation level serializable")),
        (0, Run("select bal from acct where id = 'Y'")),
        (0, Run("update acct set bal = 20 where id = 'Y'")),
        (0, Run("commit")),
        (1, Run(deferrable)),
        (1, Blocks("select * from acct order by id")),
        (2, Run("update acct set bal = -11 where id = 'X'")),
        (2, Run("commit")),
        (1, Await),
        (1, Run("commit")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 4, steps), lock_steps(&ours, 4, steps));
    assert!(
        a.iter().filter(|l| l.contains("(blocks: true)")).count() == 2
            && a.iter().any(|l| l.contains("-11")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-21 (d): SIREAD locks survive DDL. T1 reads a row of `a` through
/// its index and writes `b`, which T2 read; after T1 commits, a rewrite
/// of `a` (VACUUM FULL, CLUSTER, ALTER TYPE), a REINDEX or DROP INDEX
/// moves T1's locks to `a`'s heap, so T2's insert
/// into `a` fails with 40001; so do T2's TRUNCATE and DROP TABLE of `a`.
/// A procedure's transaction after COMMIT is serializable too. A
/// transaction overlapping more than are kept still fails as a pivot.
/// Same replies as stock.
#[test]
fn serializable_ddl() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let mut steps: Vec<(usize, Lk)> = vec![
        (0, Run("create table a (id int, v int)")),
        (0, Run("create index a_id on a (id)")),
        (0, Run("insert into a values (1, 0), (2, 0)")),
        (0, Run("create table b (id int)")),
        (1, Run("set enable_seqscan = off")),
    ];
    let cases: &[(Option<&'static str>, &'static str, Option<&'static str>)] = &[
        (None, "insert into a values (5, 0)", None),
        (Some("vacuum full a"), "insert into a values (5, 0)", None),
        (
            Some("cluster a using a_id"),
            "insert into a values (5, 0)",
            None,
        ),
        (
            Some("alter table a alter v type bigint"),
            "insert into a values (5, 0)",
            None,
        ),
        (
            Some("reindex index a_id"),
            "insert into a values (5, 0)",
            None,
        ),
        (Some("reindex table a"), "insert into a values (5, 0)", None),
        (
            Some("drop index a_id"),
            "insert into a values (5, 0)",
            Some("create index a_id on a (id)"),
        ),
        (None, "truncate a", None),
        (None, "drop table a", None),
    ];
    for &(ddl, write, after) in cases {
        steps.extend([
            (1, Run("begin isolation level serializable")),
            (1, Run("select * from a where id = 1")),
            (2, Run("begin isolation level serializable")),
            (2, Run("select count(*) from b")),
            (1, Run("insert into b values (1)")),
            (1, Run("commit")),
        ]);
        steps.extend(ddl.map(|d| (0, Run(d))));
        steps.extend([
            (2, Run(write)),
            (2, Run("rollback")),
            (0, Run("delete from b")),
        ]);
        steps.extend(after.map(|d| (0, Run(d))));
    }
    // a procedure's next transaction: T2 reads b (T1's insert unseen) and
    // writes the row T1 read, then commits first; T1 fails
    steps.extend([
        (
            0,
            Run("create procedure p() language plpgsql as $$ begin commit; perform count(*) from b; update a set v = v + 1 where id = 1; end $$"),
        ),
        (1, Run("begin isolation level serializable")),
        (1, Run("select * from a where id = 1")),
        (1, Run("insert into b values (1)")),
        (2, Run("set default_transaction_isolation = serializable")),
        (2, Run("call p()")),
        (1, Run("commit")),
        (0, Run("select * from a order by id")),
        (0, Run("select * from b")),
        // T0 overlaps more serializable transactions than are kept (some
        // get summarized); reading their writes, then a write of what T3
        // read, makes T0 a pivot
        (
            0,
            Run("create procedure many(n int) language plpgsql as $$ begin for i in 1..n loop commit; insert into b values (i); end loop; end $$"),
        ),
        (1, Run("begin isolation level serializable")),
        (1, Run("select * from a where id = 2")),
        (2, Run("call many(1200)")),
        (1, Run("select count(*) from b")),
        (0, Run("begin isolation level serializable")),
        (0, Run("select * from a where id = 2")),
        (1, Run("update a set v = 9 where id = 2")),
        (1, Run("rollback")),
        (0, Run("commit")),
    ]);
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 3, &steps), lock_steps(&ours, 3, &steps));
    assert!(
        a.iter()
            .filter(|l| l.contains("could not serialize"))
            .count()
            >= 11,
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P1-122: relation locks. LOCK TABLE waits for conflicting holders and
/// NOWAIT fails; DROP TABLE waits for a reader's transaction; SELECT
/// waits behind ALTER TABLE / TRUNCATE and then sees what committed;
/// CREATE INDEX waits for a writer; lock_timeout and statement_timeout end
/// a wait; ROLLBACK TO releases the savepoint's locks; CREATE TABLE
/// waits for a pg_class lock. Same replies as stock.
#[test]
fn table_locks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table tl (a int, b text)")),
        (0, Run("insert into tl values (1, 'a'), (2, 'b')")),
        (0, Run("create schema tls")),
        (0, Run("create table tls.tl2 (a int)")),
        // LOCK TABLE
        (0, Run("begin")),
        (0, Run("lock table tl in share mode")),
        (1, Run("select * from tl order by a")),
        (1, Run("begin")),
        (1, Run("lock table tl in row exclusive mode nowait")),
        (1, Run("rollback")),
        (1, Blocks("insert into tl values (3, 'c')")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("lock table tls.tl2")),
        (1, Run("begin")),
        (1, Run("lock table tls.tl2 in access share mode nowait")),
        (1, Run("rollback")),
        (1, Blocks("select * from tls.tl2")),
        (0, Run("rollback")),
        (1, Await),
        // LOCK first in REPEATABLE READ takes no snapshot: the next
        // statement's is the transaction's (PlannedStmtRequiresSnapshot)
        (0, Run("begin isolation level repeatable read")),
        (0, Run("lock table tl in access share mode")),
        (1, Run("insert into tl values (9, 'rr')")),
        (0, Run("select a from tl where a = 9")),
        (1, Run("delete from tl where a = 9")),
        (0, Run("select a from tl where a = 9")),
        (0, Run("commit")),
        // DROP TABLE waits for a reader
        (0, Run("create table tld (a int)")),
        (0, Run("begin")),
        (0, Run("select * from tld")),
        (1, Blocks("drop table tld")),
        (0, Pending),
        (0, Run("commit")),
        (1, Await),
        (0, Run("select * from tld")),
        // SELECT waits behind ALTER TABLE and TRUNCATE
        (0, Run("begin")),
        (0, Run("alter table tl add column c int default 7")),
        (1, Blocks("select * from tl order by a")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("truncate tl")),
        (1, Blocks("select count(*) from tl")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("insert into tl values (1, 'x')")),
        // CREATE INDEX waits for a writer
        (0, Run("begin")),
        (0, Run("insert into tl values (2, 'y')")),
        (1, Blocks("create index tl_a on tl (a)")),
        (0, Run("commit")),
        (1, Await),
        // timeouts
        (0, Run("begin")),
        (0, Run("lock table tl in exclusive mode")),
        (1, Run("set lock_timeout = '100ms'")),
        (1, Run("update tl set b = 'z'")),
        (1, Run("reset lock_timeout")),
        (1, Run("set statement_timeout = '100ms'")),
        (1, Run("select * from tl for update")),
        (1, Run("reset statement_timeout")),
        (1, Run("select count(*) from tl")),
        (0, Run("commit")),
        // a savepoint's locks go with ROLLBACK TO
        (0, Run("begin")),
        (0, Run("savepoint s")),
        (0, Run("lock table tl")),
        (0, Run("rollback to s")),
        (1, Run("select count(*) from tl")),
        (0, Run("savepoint s2")),
        (0, Run("lock table tl")),
        (0, Run("release s2")),
        (1, Blocks("select count(*) from tl")),
        (0, Run("commit")),
        (1, Await),
        // catalog writers wait for a pg_class lock (our VACUUM FULL of a
        // catalog also waits for open DDL transactions, stock's doesn't:
        // it copies their uncommitted rows)
        (0, Run("create table tlc (a int)")),
        (1, Run("vacuum full pg_class")),
        (0, Run("begin")),
        (0, Run("lock table pg_class")),
        (1, Blocks("create table tlc2 (a int)")),
        (0, Run("commit")),
        (1, Await),
        (
            0,
            Run("select relname from pg_class where relname like 'tlc%' order by 1"),
        ),
        (0, Run("insert into tlc2 values (1) returning *")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-22: lock-wait introspection from a fourth session: pg_blocking_pids,
/// pg_isolation_test_session_is_blocked, pg_safe_snapshot_blocking_pids
/// and pg_locks' waiting rows, for a table lock (hard and soft blockers),
/// a row wait (on the updater's transactionid) and an advisory lock.
#[test]
fn lock_wait_introspection() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let blockers = "select k, pg_blocking_pids(pid) = coalesce((select array_agg(b.pid order by b.k) \
                    from bp b where b.k = any(string_to_array(w, ','))), '{}') as ok, \
                    pg_isolation_test_session_is_blocked(pid, (select array_agg(pid) from bp)) as blocked \
                    from bp, (values ('s0', ''), ('s1', 's0'), ('s2', 's1')) v(k2, w) where k = k2 order by k";
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table bp (k text primary key, pid int)")),
        (0, Run("create table blt (a int)")),
        (0, Run("insert into blt values (1)")),
        (0, Run("insert into bp values ('s0', pg_backend_pid())")),
        (1, Run("insert into bp values ('s1', pg_backend_pid())")),
        (2, Run("insert into bp values ('s2', pg_backend_pid())")),
        // table lock: s1 waits for s0 (hard), s2 queues behind s1 (soft)
        (0, Run("begin")),
        (0, Run("lock table blt in access share mode")),
        (1, Run("begin")),
        (1, Blocks("lock table blt in access exclusive mode")),
        (2, Blocks("select * from blt")),
        (3, Run(blockers)),
        (
            3,
            Run(
                "select k, l.mode, l.granted from pg_locks l join bp using (pid) \
                 where l.locktype = 'relation' and l.relation = 'blt'::regclass order by 1, 2, 3",
            ),
        ),
        (
            3,
            Run("select k, pg_safe_snapshot_blocking_pids(pid) from bp order by k"),
        ),
        (
            3,
            Run("select pg_isolation_test_session_is_blocked(pid, '{0}') from bp where k = 's1'"),
        ),
        (0, Run("commit")),
        (1, Await),
        (1, Run("commit")),
        (2, Await),
        // row wait: s1 waits for s0's transaction
        (0, Run("begin")),
        (0, Run("update blt set a = 2")),
        (1, Blocks("update blt set a = 3")),
        (
            3,
            Run(
                "select k, pg_blocking_pids(pid) = array[(select pid from bp where k = 's0')] \
                 from bp where k = 's1'",
            ),
        ),
        (
            3,
            Run(
                "select w.k, wl.mode, h.k as holder, hl.mode from pg_locks wl join bp w using (pid), \
                 pg_locks hl join bp h on h.pid = hl.pid where wl.locktype = 'transactionid' \
                 and not wl.granted and hl.locktype = 'transactionid' and hl.granted \
                 and hl.transactionid = wl.transactionid",
            ),
        ),
        // (rollback: a READ COMMITTED recheck after a commit is P2-23)
        (0, Run("rollback")),
        (1, Await),
        // advisory lock
        (0, Run("select pg_advisory_lock(42)")),
        (1, Blocks("select pg_advisory_lock(42)")),
        (3, Run(blockers)),
        (0, Run("select pg_advisory_unlock(42)")),
        (1, Await),
        (1, Run("select pg_advisory_unlock(42)")),
        (3, Run(blockers)),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 4, steps), lock_steps(&ours, 4, steps));
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-36: a NOTICE reaches the client when it is raised, not when the
/// statement ends: psql prints it while the DO block waits for a row lock
/// (elog.c send_message_to_frontend + pq_flush). Same on both servers.
#[test]
fn notice_before_lock_wait() {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    for srv in [&stock, &ours] {
        let mut s0 = difftest::Session::connect(config(srv)).unwrap();
        for sql in [
            "create table nt (a int)",
            "insert into nt values (1)",
            "begin",
            "update nt set a = 5",
        ] {
            s0.run(sql, None, false, false);
        }
        let mut psql = Command::new(srv.bin.join("psql"))
            .args(["-X", "-q", "-U", "postgres", "-d", "postgres", "-h"])
            .arg(&srv.dir)
            .args(["-p", &srv.port.to_string(), "-c"])
            .arg("do $$ begin raise notice 'before the wait'; update nt set a = 6; end $$")
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let err = psql.stderr.take().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut l = String::new();
            let _ = BufReader::new(err).read_line(&mut l);
            let _ = tx.send(l);
        });
        let line = rx.recv_timeout(Duration::from_secs(10));
        let still_waiting = psql.try_wait().unwrap().is_none();
        s0.run("commit", None, false, false);
        psql.wait().unwrap();
        let line = line.expect("no notice while the statement waits");
        assert!(line.contains("before the wait"), "{line}");
        assert!(
            still_waiting,
            "statement ended before the lock was released"
        );
    }
}

/// Starts a stopped server on its folder with no -p/-k/-h: the listen
/// settings come from postgresql.conf. Waits for `sock` (a socket file)
/// to appear. Logs to `dir/log` (stock) or `dir/ferro.log` (ours).
fn start_from_conf(bin: &Path, s: &mut Server, stock: bool, sock: &Path) {
    if stock {
        let st = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(s.dir.join("data"))
            .args(["-w", "-l"])
            .arg(s.dir.join("log"))
            .arg("start")
            .output()
            .unwrap();
        assert!(
            st.status.success(),
            "{}",
            String::from_utf8_lossy(&st.stderr)
        );
        return;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(s.dir.join("ferro.log"))
        .unwrap();
    s.child = Some(
        Command::new(env!("CARGO_BIN_EXE_ferrogres"))
            .arg("-D")
            .arg(s.dir.join("data"))
            .args(["-c", "ferrogres.allow_classical_crypto=on"])
            .stderr(log)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while !sock.exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// `pg_ctl stop -m mode` on either server (ours writes postmaster.pid
/// like stock); whether pg_ctl succeeded.
fn pg_ctl_stop(bin: &Path, s: &mut Server, mode: &str) -> bool {
    let st = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(s.dir.join("data"))
        .args(["-m", mode, "-w", "stop"])
        .output()
        .unwrap();
    if let Some(mut c) = s.child.take() {
        c.wait().unwrap();
    }
    st.status.success()
}

/// The server log's lines after byte `from` that contain one of `keys`,
/// from the severity on (stock's lines carry a timestamp and pid first),
/// `dir` masked.
fn log_lines(log: &Path, from: usize, dir: &Path, keys: &[&str]) -> String {
    let t = std::fs::read_to_string(log).unwrap_or_default();
    let t = t.get(from..).unwrap_or_default();
    let dir = dir.display().to_string();
    t.lines()
        .filter(|l| keys.iter().any(|k| l.contains(k)))
        .map(|l| {
            let l = l.find("LOG:  ").map_or(l, |i| &l[i..]);
            format!("{}\n", l.replace(&dir, "DIR"))
        })
        .collect()
}

/// P9-22: unix_socket_directories (two of them), port and
/// unix_socket_permissions from postgresql.conf, no command line: both
/// sockets accept connections, with the mode asked for.
#[test]
fn socket_dirs_from_config() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use std::os::unix::fs::PermissionsExt;
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        assert!(pg_ctl_stop(&bin, s, "fast"));
        let (a, b) = (s.dir.join("a"), s.dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let path = s.dir.join("data/postgresql.conf");
        let conf = std::fs::read_to_string(&path).unwrap()
            + &format!(
                "port = {}\nlisten_addresses = ''\n\
                 unix_socket_directories = '{}, {}'\nunix_socket_permissions = 0700\n",
                s.port,
                a.display(),
                b.display()
            );
        std::fs::write(&path, conf).unwrap();
        let port = s.port;
        let sock = |d: &Path| d.join(format!(".s.PGSQL.{port}"));
        start_from_conf(&bin, s, is_stock, &sock(&b));
        let mut out = String::new();
        for d in [&a, &b] {
            let mode = std::fs::metadata(sock(d)).unwrap().permissions().mode() & 0o777;
            let o = Command::new(bin.join("psql"))
                .args(["-X", "-At", "-h"])
                .arg(d)
                .args([
                    "-p",
                    &s.port.to_string(),
                    "-U",
                    "postgres",
                    "-d",
                    "postgres",
                ])
                .args(["-c", "select 1"])
                .output()
                .unwrap();
            out += &format!("{mode:o} {}", String::from_utf8_lossy(&o.stdout));
            out += &String::from_utf8_lossy(&o.stderr);
        }
        outs.push(out);
    }
    assert_eq!(outs[0], "700 1\n700 1\n");
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// P9-2: pg_hba.conf methods on a Unix socket, stock vs ours: trust,
/// reject, implicit reject, password, scram-sha-256 (good and bad
/// password, unknown role, no password), peer with a pg_ident.conf map;
/// the `connection authenticated` log lines; pg_hba_file_rules and
/// pg_ident_file_mappings with bad lines, whose reload is refused (old
/// rules kept: "was not reloaded").
#[test]
fn hba_auth_methods() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let os_user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout)
        .unwrap()
        .trim()
        .to_string();
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(&bin, s, is_stock, "log_connections = authentication\n");
        let out = s.psql(&[
            "-c",
            "create role scram_role login password 'pass'; create role pw_role login password 'pass'; \
             create role rej login; create role nopw login; create role peer_role login",
        ]);
        assert!(out.contains("CREATE ROLE"), "{out}");
        let data = s.dir.join("data");
        std::fs::write(
            data.join("pg_hba.conf"),
            "local all postgres trust\n\
             local all rej reject\n\
             local all pw_role password\n\
             local all scram_role,nopw,nosuch scram-sha-256\n\
             local all peer_role,other_peer peer map=m\n",
        )
        .unwrap();
        std::fs::write(
            data.join("pg_ident.conf"),
            format!("m {os_user} peer_role\n"),
        )
        .unwrap();
        let mut out = s.psql(&["-At", "-c", "select pg_reload_conf()"]);
        std::thread::sleep(Duration::from_secs(1));
        let try_as = |user: &str, pw: &str| {
            let o = Command::new(bin.join("psql"))
                .args(["-X", "-At", "-h"])
                .arg(&s.dir)
                .args(["-p", &s.port.to_string(), "-U", user, "-d", "postgres"])
                .args(["-c", "select current_user"])
                .env("PGPASSWORD", pw)
                .env_remove("PGOPTIONS")
                .output()
                .unwrap();
            let t = String::from_utf8_lossy(&o.stdout) + String::from_utf8_lossy(&o.stderr);
            mask_port(&t.replace(&s.dir.display().to_string(), "DIR"), s.port)
        };
        for (u, p) in [
            ("scram_role", "pass"),
            ("scram_role", "bad"),
            ("nosuch", "pass"),
            ("nopw", "pass"),
            ("pw_role", "pass"),
            ("pw_role", "bad"),
            ("rej", ""),
            ("other", ""),
            ("peer_role", ""),
            ("other_peer", ""),
        ] {
            out += &format!("{u}/{p}: {}", try_as(u, p));
        }
        // bad lines: the views show them, the reload keeps the old rules
        let hba = std::fs::read_to_string(data.join("pg_hba.conf")).unwrap();
        std::fs::write(
            data.join("pg_hba.conf"),
            hba + "local all all bogus\nhost all all 10.0.0.0/99 trust\nlocal db\n\
                   host \"q\"\"x\",/^a.*$ +grp 192.168.0.0 255.255.0.0 trust\n",
        )
        .unwrap();
        std::fs::write(data.join("pg_ident.conf"), "m a\nm /( b\n").unwrap();
        out += &s.psql(&[
            "-At",
            "-c",
            "select rule_number, regexp_replace(file_name, '.*/', ''), line_number, type, \
             database, user_name, address, netmask, auth_method, options, error \
             from pg_hba_file_rules",
            "-c",
            "select map_number, line_number, map_name, sys_name, pg_username, error \
             from pg_ident_file_mappings",
            "-c",
            "select pg_reload_conf()",
        ]);
        wait_log(&log, "pg_ident.conf was not reloaded", 10);
        out += &format!("scram_role/pass: {}", try_as("scram_role", "pass"));
        out += &log_lines(
            &log,
            0,
            &s.dir,
            &["connection authenticated", "was not reloaded"],
        );
        outs.push(out);
    }
    assert!(
        outs[0].contains("Peer authentication failed"),
        "{}",
        outs[0]
    );
    assert!(outs[1].contains("method=peer"), "{}", outs[1]);
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
    // the log-only detail of a failed password
    let flog = std::fs::read_to_string(ours.dir.join("ferro.log")).unwrap();
    assert!(
        flog.contains("DETAIL:  Role \"nosuch\" does not exist."),
        "{flog}"
    );
    assert!(flog.contains("Connection matched file"), "{flog}");
}

/// P9-16: `oauth` pg_hba.conf lines as stock parses them
/// (pg_hba_file_rules options and errors): issuer/scope required, the
/// validator from oauth_validator_libraries, `validator.*` names,
/// map vs delegate_ident_mapping.
#[test]
fn hba_oauth_lines() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for s in [&mut stock, &mut ours] {
        let data = s.dir.join("data");
        std::fs::write(
            data.join("pg_hba.conf"),
            "local all postgres trust\n\
             local all a oauth issuer=https://x scope=\"openid pg\"\n\
             local all b oauth issuer=https://x scope=s validator=v2 delegate_ident_mapping=1 validator.authn_id=x\n\
             local all c oauth issuer=https://x\n\
             local all d oauth scope=s\n\
             local all e oauth issuer=https://x scope=s validator=nope\n\
             local all f oauth issuer=https://x scope=s map=m delegate_ident_mapping=1\n\
             local all g oauth issuer=https://x scope=s validator.bad!name=1\n\
             local all h trust issuer=https://x\n",
        )
        .unwrap();
        let mut out = String::new();
        let show = |s: &Server| s.psql(&["-At", "-c", "show oauth_validator_libraries"]);
        for libs in ["v1", "v1,v2", "   "] {
            let before = show(s);
            s.psql(&[
                "-c",
                &format!("alter system set oauth_validator_libraries = '{libs}'"),
                "-c",
                "select pg_reload_conf()",
            ]);
            let deadline = Instant::now() + Duration::from_secs(10);
            while show(s) == before {
                assert!(Instant::now() < deadline, "reload did not happen");
                std::thread::sleep(Duration::from_millis(50));
            }
            out += &s.psql(&[
                "-At",
                "-c",
                "show oauth_validator_libraries",
                "-c",
                "select line_number, auth_method, options, error from pg_hba_file_rules",
            ]);
        }
        outs.push(out);
    }
    assert!(outs[0].contains("validator=v1"), "{}", outs[0]);
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// P9-3: copies the test certificates (crates/server/tests/certs) into
/// `s`'s data folder (keys 0600, git doesn't keep modes) and appends `conf`
/// to its postgresql.conf.
fn ssl_setup(s: &Server, conf: &str) {
    use std::os::unix::fs::PermissionsExt;
    let certs = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/certs");
    let data = s.dir.join("data");
    for f in [
        "ca.crt",
        "server.crt",
        "server.key",
        "server-mldsa.crt",
        "server-mldsa.key",
        "server-enc.key",
        "client.crt",
        "client.key",
    ] {
        std::fs::copy(certs.join(f), data.join(f)).unwrap();
        if f.ends_with(".key") {
            std::fs::set_permissions(data.join(f), std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }
    let path = data.join("postgresql.conf");
    let c = std::fs::read_to_string(&path).unwrap() + "ssl = on\n" + conf;
    std::fs::write(&path, c).unwrap();
}

/// Starts ours on `s` listening on TCP 127.0.0.1 (with the harness flag if
/// `flag`); its stderr file.
fn start_tcp(s: &mut Server, flag: bool) -> PathBuf {
    let log = s.dir.join("tcp.log");
    let _ = std::fs::remove_file(s.socket());
    let mut c = strict_cmd(s, flag);
    c.args(["-c", "listen_addresses=127.0.0.1"]);
    s.child = Some(
        c.stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while !s.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    log
}

/// psql over TCP with `conninfo` (host and port added); stdout+stderr.
/// `groups`: the client's TLS key exchange groups, through an OpenSSL
/// config file (libpq has no setting for them).
fn psql_tcp(s: &Server, conninfo: &str, groups: Option<&str>, sql: &str) -> String {
    let mut c = Command::new(s.bin.join("psql"));
    c.args(["-X", "-At", "-d"])
        .arg(format!(
            "host=127.0.0.1 port={} dbname=postgres {conninfo}",
            s.port
        ))
        .args(["-c", sql])
        .env_remove("PGOPTIONS");
    if let Some(g) = groups {
        let cnf = s.dir.join(format!("openssl-{}.cnf", g.replace(':', "_")));
        std::fs::write(
            &cnf,
            format!(
                "openssl_conf = init\n[init]\nssl_conf = ssl\n[ssl]\nsystem_default = sys\n[sys]\nGroups = {g}\n"
            ),
        )
        .unwrap();
        c.env("OPENSSL_CONF", cnf);
    }
    let o = c.output().unwrap();
    String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
}

/// P9-3: TLS with the default (post-quantum) settings: psql sslmode=require
/// and direct SSL get TLS 1.3 (pg_stat_ssl); hostssl/hostnossl lines;
/// SCRAM-SHA-256-PLUS (channel_binding=require); clientcert=verify-full
/// and `cert` auth with a client certificate; a client offering only
/// classical groups fails the handshake, one with ML-KEM (stock libpq on
/// OpenSSL 3.5+) succeeds; an ML-DSA server certificate works (Q11a);
/// the certificate is reloaded on SIGHUP.
#[test]
fn ssl_tls_connections() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let out = s.psql(&[
        "-c",
        "create role sc login password 'pw'; create role ssltestuser login; create role other login",
    ]);
    assert!(out.contains("CREATE ROLE"), "{out}");
    stop(&bin, &mut s);
    ssl_setup(&s, "ssl_ca_file = 'ca.crt'\n");
    std::fs::write(
        s.dir.join("data/pg_hba.conf"),
        "local all all trust\n\
         hostssl all sc 127.0.0.1/32 scram-sha-256\n\
         hostssl all ssltestuser,other 127.0.0.1/32 cert\n\
         hostnossl all postgres 127.0.0.1/32 reject\n\
         hostssl all postgres 127.0.0.1/32 trust clientcert=verify-ca\n",
    )
    .unwrap();
    let log = start_tcp(&mut s, false);
    let certs = s.dir.join("data");
    let client = format!(
        "sslcert={0}/client.crt sslkey={0}/client.key",
        certs.display()
    );
    let stat = "select ssl, version, cipher, bits, client_dn, client_serial is not null, issuer_dn \
                from pg_stat_ssl where pid = pg_backend_pid()";
    // no client certificate: hostssl ... clientcert refuses; no TLS: hostnossl rejects
    let o = psql_tcp(&s, "user=postgres sslmode=require sslcert=", None, stat);
    assert!(
        o.contains("FATAL:  connection requires a valid client certificate"),
        "{o}"
    );
    let o = psql_tcp(&s, "user=postgres sslmode=disable", None, "select 1");
    assert!(
        o.contains("pg_hba.conf rejects connection for host \"127.0.0.1\", user \"postgres\", database \"postgres\", no encryption"),
        "{o}"
    );
    let o = psql_tcp(
        &s,
        &format!("user=postgres sslmode=require {client}"),
        None,
        stat,
    );
    assert_eq!(
        o,
        "t|TLSv1.3|TLS_AES_256_GCM_SHA384|256|/CN=ssltestuser/O=Ferrogres|t|/CN=Ferrogres test CA\n"
    );
    // contrib sslinfo
    s.psql(&["-c", "create extension sslinfo"]);
    let o = psql_tcp(
        &s,
        &format!("user=postgres sslmode=require {client}"),
        None,
        "select ssl_is_used(), ssl_version(), ssl_cipher(), ssl_client_cert_present(), \
         ssl_client_serial() = client_serial, ssl_client_dn(), ssl_issuer_dn(), \
         ssl_client_dn_field('commonName'), ssl_client_dn_field('O'), \
         ssl_issuer_field('CN'), ssl_client_dn_field('title') is null \
         from pg_stat_ssl where pid = pg_backend_pid()",
    );
    assert_eq!(
        o,
        "t|TLSv1.3|TLS_AES_256_GCM_SHA384|t|t|/CN=ssltestuser/O=Ferrogres|/CN=Ferrogres test CA|ssltestuser|Ferrogres|Ferrogres test CA|t\n"
    );
    let o = psql_tcp(
        &s,
        &format!("user=postgres sslmode=require {client}"),
        None,
        "select ssl_client_dn_field('bogus')",
    );
    assert!(o.contains("invalid X.509 field name: \"bogus\""), "{o}");
    let o = s.psql(&["-At", "-c", "select ssl_is_used(), ssl_version() is null"]);
    assert_eq!(o, "f|t\n");
    // direct SSL (ALPN), verifying our certificate
    let o = psql_tcp(
        &s,
        &format!(
            "user=postgres sslmode=verify-full sslnegotiation=direct sslrootcert={}/ca.crt {client}",
            certs.display()
        ),
        None,
        "select ssl from pg_stat_ssl where pid = pg_backend_pid()",
    );
    assert_eq!(o, "t\n");
    // SCRAM with channel binding (SCRAM-SHA-256-PLUS)
    let o = psql_tcp(
        &s,
        "user=sc password=pw sslmode=require sslcert= channel_binding=require",
        None,
        "select current_user",
    );
    assert_eq!(o, "sc\n");
    let o = psql_tcp(
        &s,
        "user=sc password=bad sslmode=require sslcert= channel_binding=require",
        None,
        "select 1",
    );
    assert!(
        o.contains("password authentication failed for user \"sc\""),
        "{o}"
    );
    // cert auth: the CN must be the user
    let o = psql_tcp(
        &s,
        &format!("user=ssltestuser sslmode=require {client}"),
        None,
        "select system_user",
    );
    assert_eq!(o, "cert:O=Ferrogres,CN=ssltestuser\n");
    let o = psql_tcp(
        &s,
        &format!("user=other sslmode=require {client}"),
        None,
        "select 1",
    );
    assert!(
        o.contains("certificate authentication failed for user \"other\""),
        "{o}"
    );
    // key exchange: classical groups only fail, ML-KEM hybrids work
    let o = psql_tcp(
        &s,
        "user=sc password=pw sslmode=require sslcert=",
        Some("X25519:P-256"),
        "select 1",
    );
    assert!(o.contains("handshake failure"), "{o}");
    let t = wait_log(&log, "NoKxGroupsInCommon", 10);
    assert!(
        t.contains("could not accept SSL connection: peer is incompatible: NoKxGroupsInCommon"),
        "{t}"
    );
    for g in ["X25519MLKEM768", "SecP256r1MLKEM768"] {
        let o = psql_tcp(
            &s,
            "user=sc password=pw sslmode=require sslcert=",
            Some(g),
            "select 1",
        );
        assert_eq!(o, "1\n", "{g}");
    }
    // an ML-DSA certificate, swapped in by a reload
    let conf = s.dir.join("data/postgresql.conf");
    let c = std::fs::read_to_string(&conf).unwrap()
        + "ssl_cert_file = 'server-mldsa.crt'\nssl_key_file = 'server-mldsa.key'\n";
    std::fs::write(&conf, c).unwrap();
    s.psql(&["-c", "select pg_reload_conf()"]);
    wait_log(&log, "received SIGHUP", 10);
    std::thread::sleep(Duration::from_millis(300));
    let o = psql_tcp(
        &s,
        &format!(
            "user=postgres sslmode=verify-full sslrootcert={0}/server-mldsa.crt {client}",
            certs.display()
        ),
        None,
        "select ssl from pg_stat_ssl where pid = pg_backend_pid()",
    );
    assert_eq!(o, "t\n");
    stop(&bin, &mut s);
}

/// P9-16: `cert` with `clientname=DN` through a pg_ident map;
/// `clientcert=verify-full` on a trust line whose user isn't the CN; an
/// `ident` line whose client host has no Ident server (stock's messages).
#[test]
fn ssl_cert_dn_map_and_ident() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let out = s.psql(&[
        "-c",
        "create role dnuser login; create role vfuser login; create role ssltestuser login; \
         create role identuser login",
    ]);
    assert!(out.contains("CREATE ROLE"), "{out}");
    stop(&bin, &mut s);
    ssl_setup(
        &s,
        "ssl_ca_file = 'ca.crt'\nlog_connections = authentication\n",
    );
    let data = s.dir.join("data");
    std::fs::write(
        data.join("pg_hba.conf"),
        "local all all trust\n\
         hostssl all dnuser 127.0.0.1/32 cert clientname=DN map=dn\n\
         hostssl all vfuser,ssltestuser 127.0.0.1/32 trust clientcert=verify-full\n\
         hostnossl all identuser 127.0.0.1/32 ident\n",
    )
    .unwrap();
    std::fs::write(
        data.join("pg_ident.conf"),
        "dn \"O=Ferrogres,CN=ssltestuser\" dnuser\n",
    )
    .unwrap();
    let log = start_tcp(&mut s, false);
    let client = format!(
        "sslmode=require sslcert={0}/client.crt sslkey={0}/client.key",
        data.display()
    );
    let o = psql_tcp(
        &s,
        &format!("user=dnuser {client}"),
        None,
        "select system_user, client_dn from pg_stat_ssl where pid = pg_backend_pid()",
    );
    assert_eq!(
        o,
        "cert:O=Ferrogres,CN=ssltestuser|/CN=ssltestuser/O=Ferrogres\n"
    );
    // verify-full: the CN must be the user
    let o = psql_tcp(&s, &format!("user=ssltestuser {client}"), None, "select 1");
    assert_eq!(o, "1\n");
    let o = psql_tcp(&s, &format!("user=vfuser {client}"), None, "select 1");
    assert!(
        o.contains("FATAL:  \"trust\" authentication failed for user \"vfuser\""),
        "{o}"
    );
    let t = wait_log(&log, "CN mismatch", 10);
    assert!(
        t.contains("LOG:  certificate validation (clientcert=verify-full) failed for user \"vfuser\": CN mismatch"),
        "{t}"
    );
    // ident: nothing answers on the client's port 113
    let o = psql_tcp(&s, "user=identuser sslmode=disable", None, "select 1");
    assert!(
        o.contains("FATAL:  Ident authentication failed for user \"identuser\""),
        "{o}"
    );
    let t = wait_log(&log, "Ident server", 10);
    assert!(
        t.contains("LOG:  could not connect to Ident server at address \"127.0.0.1\", port 113: Connection refused"),
        "{t}"
    );
    stop(&bin, &mut s);
}

/// P9-25: `ssl_passphrase_command` unlocks an encrypted key (PKCS#8 PBES2);
/// a wrong passphrase stops the server ("could not load private key file");
/// a reload re-runs the command only with `..._supports_reload`, else the
/// old configuration stays ("cannot be reloaded because it requires a
/// passphrase").
#[test]
fn ssl_passphrase_command() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    stop(&bin, &mut s);
    ssl_setup(
        &s,
        "ssl_key_file = 'server-enc.key'\nssl_passphrase_command = 'echo wrong'\n\
         ssl_passphrase_command_supports_reload = off\n",
    );
    let err = refused_start(&s);
    assert!(
        err.contains("could not load private key file \"server-enc.key\": bad decrypt"),
        "{err}"
    );
    let conf = s.dir.join("data/postgresql.conf");
    let edit = |a: &str, b: &str| {
        let t = std::fs::read_to_string(&conf).unwrap();
        assert!(t.contains(a), "{a}");
        std::fs::write(&conf, t.replace(a, b)).unwrap();
    };
    edit("echo wrong", "echo secret1");
    let log = start_tcp(&mut s, false);
    let on = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";
    let o = psql_tcp(&s, "user=postgres sslmode=require sslcert=", None, on);
    assert_eq!(o, "t\n");
    // no reload support: the reload fails, the old configuration stays
    s.psql(&["-c", "select pg_reload_conf()"]);
    let t = wait_log(&log, "SSL configuration was not reloaded", 10);
    assert!(
        t.contains("private key file \"server-enc.key\" cannot be reloaded because it requires a passphrase"),
        "{t}"
    );
    let o = psql_tcp(&s, "user=postgres sslmode=require sslcert=", None, on);
    assert_eq!(o, "t\n");
    // with reload support the command runs again; a wrong one keeps the old context
    edit("supports_reload = off", "supports_reload = on");
    s.psql(&["-c", "select pg_reload_conf()"]);
    wait_log(&log, "supports_reload\" changed to \"on\"", 10);
    edit("echo secret1", "echo wrong");
    s.psql(&["-c", "select pg_reload_conf()"]);
    let t = wait_log(&log, "server-enc.key\": bad decrypt", 10);
    assert!(t.contains("could not load private key file"), "{t}");
    let o = psql_tcp(&s, "user=postgres sslmode=require sslcert=", None, on);
    assert_eq!(o, "t\n");
    // a failing command at start is reported with its status
    stop(&bin, &mut s);
    edit("echo wrong", "exit 3");
    let err = refused_start(&s);
    assert!(
        err.contains("command \"exit 3\" failed")
            && err.contains("child process exited with exit code 3"),
        "{err}"
    );
}

/// P9-25: `ssl_sni` with pg_hosts.conf: the certificate follows the SNI
/// name (case-insensitive), `*` is the default, without one an unknown or
/// missing name fails the handshake ("unrecognized name"); a reload picks
/// up the file.
#[test]
fn ssl_sni_hosts() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    stop(&bin, &mut s);
    ssl_setup(&s, "ssl_sni = on\n");
    let data = s.dir.join("data");
    let certs = data.display().to_string();
    // by name: the CA-signed cert for localhost, the self-signed ML-DSA one for other.example
    std::fs::write(
        data.join("pg_hosts.conf"),
        "localhost server.crt server.key\nother.example server-mldsa.crt server-mldsa.key\n",
    )
    .unwrap();
    let log = start_tcp(&mut s, false);
    let on = "select ssl from pg_stat_ssl where pid = pg_backend_pid()";
    let via = |name: &str, root: &str| {
        psql_tcp(
            &s,
            &format!(
                "user=postgres hostaddr=127.0.0.1 host={name} sslmode=verify-ca sslrootcert={certs}/{root} sslcert="
            ),
            None,
            on,
        )
    };
    assert_eq!(via("localhost", "ca.crt"), "t\n");
    assert_eq!(via("LocalHost", "ca.crt"), "t\n");
    assert_eq!(via("other.example", "server-mldsa.crt"), "t\n");
    // the name selects the certificate: the CA doesn't know the ML-DSA one
    assert!(via("other.example", "ca.crt").contains("certificate verify failed"));
    let o = via("nowhere.example", "ca.crt");
    assert!(o.contains("unrecognized name"), "{o}");
    let t = wait_log(&log, "no SSL configuration for the host name", 10);
    assert!(t.contains("could not accept SSL connection"), "{t}");
    // no name at all and no default or /no_sni/ entry
    let o = psql_tcp(
        &s,
        "user=postgres sslmode=require sslsni=0 sslcert=",
        None,
        on,
    );
    assert!(o.contains("handshake failure"), "{o}");
    // a default entry, picked up by a reload
    std::fs::write(
        data.join("pg_hosts.conf"),
        "* server-mldsa.crt server-mldsa.key\nlocalhost server.crt server.key\n",
    )
    .unwrap();
    s.psql(&["-c", "select pg_reload_conf()"]);
    wait_log(&log, "received SIGHUP", 10);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(via("nowhere.example", "server-mldsa.crt"), "t\n");
    let o = psql_tcp(
        &s,
        &format!(
            "user=postgres sslmode=verify-ca sslsni=0 sslrootcert={certs}/server-mldsa.crt sslcert="
        ),
        None,
        on,
    );
    assert_eq!(o, "t\n");
    // a broken pg_hosts.conf fails the reload and keeps the old configuration
    std::fs::write(data.join("pg_hosts.conf"), "localhost server.crt\n").unwrap();
    s.psql(&["-c", "select pg_reload_conf()"]);
    let t = wait_log(&log, "missing entry at end of line", 10);
    assert!(t.contains("SSL configuration was not reloaded"), "{t}");
    assert_eq!(via("localhost", "ca.crt"), "t\n");
    stop(&bin, &mut s);
}

/// P9-3 (plan.md "Post-quantum only"): with ssl on, a classical group in
/// ssl_groups or ssl_min_protocol_version below TLSv1.3 stops a default
/// server (FATAL with file and line); with the flag it starts and a
/// classical-only client connects.
#[test]
fn ssl_classical_crypto_refused() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    stop(&bin, &mut s);
    ssl_setup(
        &s,
        "ssl_groups = 'X25519MLKEM768:X25519'\nssl_min_protocol_version = 'TLSv1.2'\n",
    );
    let err = refused_start(&s);
    assert!(
        err.contains("FATAL:  classical (not post-quantum safe)"),
        "{err}"
    );
    assert!(
        err.contains("classical key exchange group X25519 in ssl_groups in \"")
            && err.contains("ssl_min_protocol_version = TLSv1.2 in \""),
        "{err}"
    );
    let log = start_tcp(&mut s, true);
    let t = wait_log(&log, "ready to accept", 10);
    assert!(
        t.contains(
            "WARNING:  classical cryptography is configured: classical key exchange group X25519"
        ),
        "{t}"
    );
    let o = psql_tcp(
        &s,
        "user=postgres sslmode=require",
        Some("X25519"),
        "select version from pg_stat_ssl where pid = pg_backend_pid()",
    );
    assert_eq!(o, "TLSv1.3\n");
    let o = psql_tcp(
        &s,
        "user=postgres sslmode=require ssl_max_protocol_version=TLSv1.2",
        // TLS 1.2 also needs the certificate's curve (P-256) offered
        Some("X25519:P-256"),
        "select version from pg_stat_ssl where pid = pg_backend_pid()",
    );
    assert_eq!(o, "TLSv1.2\n");
    stop(&bin, &mut s);
}

/// P9-18: a sighup setting edited in postgresql.conf and pg_reload_conf()
/// reach an existing session at its next command; a postmaster setting
/// is logged as needing a restart and shows pending_restart, and
/// pg_file_settings shows it as not applied.
#[test]
fn config_reload() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(&bin, s, is_stock, "");
        let from = std::fs::read_to_string(&log).unwrap_or_default().len();
        let path = s.dir.join("data/postgresql.conf");
        // edited before the session starts, applied by the reload
        let conf = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, conf + "work_mem = '8MB'\nshared_buffers = 64MB\n").unwrap();
        let mut out = s.psql(&[
            "-At",
            "-c",
            "show work_mem",
            "-c",
            "select pg_reload_conf()",
            "-c",
            "select pg_sleep(1)",
            "-c",
            "show work_mem",
            "-c",
            "select name, pending_restart from pg_settings \
             where name in ('work_mem', 'shared_buffers') order by 1",
            "-c",
            "select sourceline, seqno, name, setting, applied, error from pg_file_settings",
        ]);
        wait_log(&log, "contains errors", 10);
        out += &log_lines(
            &log,
            from,
            &s.dir,
            &["SIGHUP", "parameter \"", "contains errors"],
        );
        outs.push(out);
    }
    assert!(outs[0].contains("8MB"), "{}", outs[0]);
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// P9-9b: SIGHUP settings changed by ALTER SYSTEM + pg_reload_conf() take
/// effect in running sessions and background threads, as in stock:
/// allow_alter_system, log_line_prefix (a session's next message),
/// autovacuum_naptime and thresholds (the launcher was asleep for an
/// hour), archive_command (the archiver retried a failing command),
/// max_wal_size (a WAL-volume checkpoint appears).
#[test]
fn reload_sighup_gucs() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(
            &bin,
            s,
            is_stock,
            "autovacuum_naptime = 3600\nlog_checkpoints = on\narchive_mode = on\n\
             archive_command = 'false'\nautovacuum_vacuum_threshold = 100000\n\
             log_min_messages = log\n",
        );
        let arch = s.dir.join("arch");
        std::fs::create_dir_all(&arch).unwrap();
        let from = std::fs::read_to_string(&log).unwrap_or_default().len();
        // a failing archive_command, a table the launcher would vacuum
        // (once its naptime and the threshold change)
        let out = s.psql(&[
            "-c",
            "create table rt (a int) with (autovacuum_enabled = on)",
            "-c",
            "insert into rt select generate_series(1, 1000)",
            "-c",
            "delete from rt where a <= 100",
            "-c",
            "select pg_switch_wal() is not null",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        // one session sees the new prefix at its next command
        let out = s.psql(&[
            "-c",
            &format!(
                "alter system set archive_command = 'cp %p {}/%f'",
                arch.display()
            ),
            "-c",
            "alter system set autovacuum_naptime = 1",
            "-c",
            "alter system set autovacuum_vacuum_threshold = 5",
            "-c",
            "alter system set log_line_prefix = 'RELOAD:%u '",
            "-c",
            "alter system set max_wal_size = '32MB'",
            "-c",
            "select pg_reload_conf()",
            "-c",
            "select pg_sleep(0.5)",
            "-c",
            "do $$ begin raise log 'after reload'; end $$",
            "-c",
            "show max_wal_size",
        ]);
        assert!(out.contains("32MB"), "{out}");
        let t = wait_log(&log, "RELOAD:postgres LOG:  after reload", 10);
        assert!(
            t[from..].contains("RELOAD:postgres LOG:  after reload"),
            "{}",
            &t[from..]
        );
        // autovacuum: the launcher woke at the new naptime
        let out = poll(
            s,
            "select count(*) from pg_stat_user_tables where relname = 'rt' and last_autovacuum is not null",
            "1\n",
            60,
        );
        assert_eq!(out, "1\n", "autovacuum after reload");
        // the archiver's next attempt uses the new command
        let deadline = Instant::now() + Duration::from_secs(60);
        while std::fs::read_dir(&arch).unwrap().count() == 0 {
            assert!(Instant::now() < deadline, "nothing archived after reload");
            std::thread::sleep(Duration::from_millis(200));
        }
        // max_wal_size 32MB: ~100MB of WAL asks for a checkpoint by volume
        s.psql(&[
            "-c",
            "create table big as select g, repeat('x', 100) from generate_series(1, 600000) g",
        ]);
        let t = wait_log(&log, "checkpoint starting: wal", 60);
        assert!(
            t[from..].contains("checkpoint starting: wal"),
            "no WAL-volume checkpoint (stock: {is_stock})"
        );
        // allow_alter_system off in the file: refused like stock
        let conf = s.dir.join("data/postgresql.conf");
        let c = std::fs::read_to_string(&conf).unwrap() + "allow_alter_system = off\n";
        std::fs::write(&conf, c).unwrap();
        let out = s.psql(&[
            "-c",
            "select pg_reload_conf()",
            "-c",
            "select pg_sleep(0.5)",
            "-c",
            "alter system set work_mem = '8MB'",
        ]);
        assert!(
            out.contains("ERROR:  ALTER SYSTEM is not allowed in this environment"),
            "{out}"
        );
    }
}

/// P9-9b: a standby's walreceiver restarts when a reload changes
/// primary_slot_name (StartupRereadConfig): the primary sees the new slot
/// become active and the old one inactive.
#[test]
fn reload_restarts_walreceiver() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut ours = Server::start(&bin, false, next_tag());
    ours.psql(&[
        "-c",
        "select pg_create_physical_replication_slot('s1')",
        "-c",
        "select pg_create_physical_replication_slot('s2')",
    ]);
    stop(&bin, &mut ours);
    let standby = ferro_standby(
        &bin,
        &ours,
        "primary_slot_name = 's1'\nwal_retrieve_retry_interval = 100ms\n",
    );
    let _ = std::fs::remove_file(ours.socket());
    ours.child = Some(spawn_ours(&ours));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ours.socket().exists() {
        assert!(Instant::now() < deadline, "ferrogres did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let active = "select string_agg(slot_name || ':' || active, ',' order by slot_name) \
                  from pg_replication_slots";
    poll_until(&ours, active, "s1:true,s2:false\n");
    standby.psql(&[
        "-c",
        "alter system set primary_slot_name = 's2'",
        "-c",
        "select pg_reload_conf()",
    ]);
    poll_until(&ours, active, "s1:false,s2:true\n");
}

/// P9-9b: `log_lock_waits`: after deadlock_timeout a waiter logs "process
/// %d still waiting for %s on %s after %ld.%03d ms" with the holders and
/// the wait queue, "process %d acquired ..." when it gets the lock, and a
/// deadlock victim "process %d detected deadlock while waiting ..."; the
/// lines (pids and times masked) match stock's for a table lock, a row's
/// transaction lock and a two-table deadlock.
#[test]
fn log_lock_waits() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    // pids, times and xids masked
    let mask = |l: &str| -> String {
        let body = ["LOG:  ", "DETAIL:  "]
            .iter()
            .find_map(|k| l.find(k).map(|i| &l[i..]))
            .unwrap_or(l);
        let mut out = String::new();
        let mut digits = false;
        for ch in body.chars() {
            if ch.is_ascii_digit() {
                if !digits {
                    out.push('#');
                }
                digits = true;
            } else {
                digits = false;
                out.push(ch);
            }
        }
        out
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(&bin, s, is_stock, "log_lock_waits = on\n");
        let out = s.psql(&[
            "-c",
            "create table lw1 (a int primary key)",
            "-c",
            "create table lw2 (a int)",
            "-c",
            "create table lw3 (a int)",
            "-c",
            "insert into lw1 values (1)",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        let from = std::fs::read_to_string(&log).unwrap_or_default().len();
        let holder = |sql: &str| {
            Command::new(s.bin.join("psql"))
                .args(["-X", "-At", "-h"])
                .arg(&s.dir)
                .args([
                    "-p",
                    &s.port.to_string(),
                    "-U",
                    "postgres",
                    "-d",
                    "postgres",
                ])
                .args(["-c", sql])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        // a table lock
        let mut h = holder("begin; lock table lw2; select pg_sleep(1.5)");
        poll(
            s,
            "select count(*) from pg_locks where relation = 'lw2'::regclass and granted",
            "1\n",
            20,
        );
        let out = s.psql(&[
            "-c",
            "set deadlock_timeout = '200ms'",
            "-c",
            "select count(*) from lw2",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        h.wait().unwrap();
        // a row: the wait is for the updater's transaction
        let mut h = holder("begin; update lw1 set a = a; select pg_sleep(1.5)");
        poll(
            s,
            "select count(*) from pg_locks where locktype = 'transactionid' and granted \
             and pid <> pg_backend_pid()",
            "1\n",
            20,
        );
        let out = s.psql(&[
            "-c",
            "set deadlock_timeout = '200ms'",
            "-c",
            "update lw1 set a = a",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        h.wait().unwrap();
        // a deadlock between two tables: the later waiter's check finds it
        let mut a = holder(
            "set deadlock_timeout = '200ms'; begin; lock table lw2; select pg_sleep(1.0); \
             lock table lw3",
        );
        poll(
            s,
            "select count(*) from pg_locks where relation = 'lw2'::regclass and granted",
            "1\n",
            20,
        );
        let mut b = holder(
            "set deadlock_timeout = '200ms'; begin; lock table lw3; select pg_sleep(0.3); \
             lock table lw2",
        );
        a.wait().unwrap();
        b.wait().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let t = std::fs::read_to_string(&log).unwrap_or_default();
        let lines: String = t[from..]
            .lines()
            .filter(|l| {
                [
                    "still waiting",
                    "acquired ",
                    "detected deadlock",
                    "holding the lock",
                ]
                .iter()
                .any(|k| l.contains(k))
            })
            .map(|l| format!("{}\n", mask(l)))
            .collect();
        outs.push(lines);
    }
    for m in [
        "still waiting for AccessShareLock on relation",
        "acquired AccessShareLock on relation",
        "still waiting for ShareLock on transaction",
        "acquired ShareLock on transaction",
        "detected deadlock while waiting for AccessExclusiveLock on relation",
        "Process holding the lock: #. Wait queue: #.",
    ] {
        assert!(outs[0].contains(m), "{m}\n{}", outs[0]);
    }
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// P9-9b: values past `MaxAllocSize` (1 GB - 1) fail with stock's errors
/// (palloc's "invalid memory alloc request size", StringInfo's "string
/// buffer exceeds maximum allowed length", "requested length too large",
/// "array size exceeds the maximum allowed") instead of allocating without
/// bound; the session lives on and one just under the limit works.
#[test]
fn alloc_limits() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let queries = [
        "select length(repeat('x', 1000000000))",
        "select length(repeat('x', 2000000000))",
        "select length(lpad('x', 2000000000))",
        "select length(rpad('x', 1100000000, 'ab'))",
        "select length(repeat('ab', 600000000))",
        "select array_length(array_fill(0, ARRAY[2000000000]), 1)",
        "select array_length(array_fill(0, ARRAY[100000, 100000, 100000]), 1)",
        "select length(string_agg(repeat('x', 100000000), ',')) from generate_series(1, 12)",
        "select length(concat(repeat('x', 600000000), repeat('y', 600000000)))",
        "select length(repeat('x', 600000000) || repeat('y', 600000000))",
        "select length(repeat('x', 500000000) || repeat('y', 500000000) || repeat('z', 500000000))",
        "select length(format('%2000000000s', 'x'))",
        "select length(replace(repeat('a', 600000000), 'a', 'bb'))",
        "select length(encode(repeat('a', 600000000)::bytea, 'hex'))",
        "select array_length(array_agg(repeat('x', 100000000)), 1) from generate_series(1, 12)",
        "select length(array_to_string(array_fill(repeat('x', 100000000), ARRAY[12]), ''))",
        "select length(overlay(repeat('x', 700000000) placing repeat('y', 700000000) from 1 for 0))",
        "select length(jsonb_build_array(repeat('x', 600000000), repeat('y', 600000000))::text)",
        "select 'still here'",
    ];
    let (stock, ours) = both(&bin);
    let run = |s: &Server| {
        let mut args = vec!["-At"];
        for q in &queries {
            args.extend(["-c", q]);
        }
        s.psql(&args)
    };
    // one after the other: each holds a few GB at its peak
    let (a, b) = (run(&stock), run(&ours));
    for m in [
        "requested length too large",
        "string buffer exceeds maximum allowed length",
        "invalid memory alloc request size",
        "array size exceeds the maximum allowed",
        "still here",
    ] {
        assert!(a.contains(m), "{m}\n{a}");
    }
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// P9-23: max_connections with reserved_connections and
/// superuser_reserved_connections: the FATAL a connection gets when the
/// slots left are reserved, per role, and "too many clients" at the end.
#[test]
fn connection_slot_limits() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        reconfigure_logged(
            &bin,
            s,
            is_stock,
            "max_connections = 6\nreserved_connections = 2\nsuperuser_reserved_connections = 1\n",
        );
        let out = s.psql(&[
            "-c",
            "create user regress_regular login",
            "-c",
            "create user regress_reserved login",
            "-c",
            "grant pg_use_reserved_connections to regress_reserved",
            "-c",
            "create user regress_superuser login superuser",
        ]);
        assert!(!out.contains("ERROR"), "{out}");
        // the setup session's slot is free by now
        std::thread::sleep(Duration::from_millis(500));
        let mut held = Vec::new();
        let mut out = String::new();
        for user in [
            "regress_regular",
            "regress_regular",
            "regress_regular",
            "regress_regular",
            "regress_reserved",
            "regress_reserved",
            "regress_reserved",
            "regress_superuser",
            "regress_superuser",
        ] {
            let mut c = Command::new(s.bin.join("psql"))
                .args(["-X", "-At", "-h"])
                .arg(&s.dir)
                .args(["-p", &s.port.to_string(), "-U", user, "-d", "postgres"])
                .args(["-c", "select pg_sleep(600)"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            // a refused connection exits at once; an accepted one sleeps
            let deadline = Instant::now() + Duration::from_millis(1500);
            let mut failed = false;
            while Instant::now() < deadline {
                if c.try_wait().unwrap().is_some() {
                    failed = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if failed {
                use std::io::Read;
                let mut e = String::new();
                c.stderr.take().unwrap().read_to_string(&mut e).unwrap();
                let _ = c.wait();
                out += &format!("{user}: {e}");
            } else {
                out += &format!("{user}: connected\n");
                held.push(c);
            }
        }
        for mut c in held {
            let _ = c.kill();
            let _ = c.wait();
        }
        let dir = s.dir.display().to_string();
        let masked = format!("{}X", &dir[..dir.len() - 1]);
        outs.push(mask_port(&out.replace(&dir, &masked), s.port));
    }
    assert!(outs[0].contains("SUPERUSER attribute"), "{}", outs[0]);
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// (threads, open fds) of process `pid` (macOS `ps -M`, `lsof`).
fn thread_fd_count(pid: u32) -> (usize, usize) {
    let lines = |cmd: &str, args: &[&str]| {
        let o = Command::new(cmd).args(args).output().unwrap();
        String::from_utf8_lossy(&o.stdout).lines().count()
    };
    let p = pid.to_string();
    (
        lines("ps", &["-M", "-p", &p]).saturating_sub(1),
        lines("lsof", &["-n", "-P", "-p", &p]).saturating_sub(1),
    )
}

/// Waits up to 15 s for `pid`'s threads and fds to drop back to `base`
/// (a little slack for background workers); the last count.
fn back_to_baseline(pid: u32, base: (usize, usize)) -> (usize, usize) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let now = thread_fd_count(pid);
        if (now.0 <= base.0 + 2 && now.1 <= base.1 + 2) || Instant::now() > deadline {
            return now;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A StartupMessage for `user` (database postgres), encoded.
fn startup_bytes(version: u32, user: &str, extra: &[(&str, &str)]) -> Vec<u8> {
    let mut params = vec![
        (b"user".to_vec(), user.as_bytes().to_vec()),
        (b"database".to_vec(), b"postgres".to_vec()),
    ];
    params.extend(
        extra
            .iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec())),
    );
    let mut b = Vec::new();
    Startup::Message { version, params }.encode(&mut b);
    b
}

/// P9-9: the pre-auth trust boundary over TCP. A few hundred mutated
/// startup / SSLRequest / GSSENCRequest / CancelRequest / direct-SSL /
/// SASL streams: the server stays up, panics nothing, leaks no thread or
/// fd, and still serves a normal connection.
#[test]
fn startup_fuzz_live() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let out = s.psql(&["-c", "create user regress_pw password 'pw'"]);
    assert!(!out.contains("ERROR"), "{out}");
    stop(&bin, &mut s);
    ssl_setup(&s, "");
    let hba = s.dir.join("data/pg_hba.conf");
    let h = "host all regress_pw 127.0.0.1/32 scram-sha-256\n".to_string()
        + &std::fs::read_to_string(&hba).unwrap();
    std::fs::write(&hba, h).unwrap();
    let log = start_tcp(&mut s, true);
    let pid = s.child.as_ref().unwrap().id();
    let send = |bytes: &[u8]| {
        let Ok(mut c) = std::net::TcpStream::connect(("127.0.0.1", s.port)) else {
            panic!("connect failed");
        };
        c.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        c.set_write_timeout(Some(Duration::from_secs(10))).unwrap();
        let _ = std::io::Write::write_all(&mut c, bytes);
        let _ = c.shutdown(std::net::Shutdown::Write);
        let mut sink = Vec::new();
        let _ = std::io::Read::read_to_end(&mut c, &mut sink);
    };
    let mut normal = startup_bytes(wire::PROTOCOL_3_0, "postgres", &[]);
    F::Query(b"select 1".to_vec()).encode(&mut normal);
    F::Terminate.encode(&mut normal);
    send(&normal);
    let base = thread_fd_count(pid);

    let mut seeds = vec![normal.clone()];
    let mut scram = startup_bytes(wire::PROTOCOL_3_2, "regress_pw", &[("_pq_.x", "1")]);
    wire::SaslInitialResponse {
        mechanism: b"SCRAM-SHA-256".to_vec(),
        data: Some(b"n,,n=,r=abcdefghijklmnop".to_vec()),
    }
    .to_message()
    .encode(&mut scram);
    F::AuthResponse(b"c=biws,r=abcdefghijklmnop,p=AAAA".to_vec()).encode(&mut scram);
    seeds.push(scram);
    for req in [Startup::SslRequest, Startup::GssEncRequest] {
        let mut b = Vec::new();
        req.encode(&mut b);
        b.extend(startup_bytes(wire::PROTOCOL_3_0, "postgres", &[]));
        seeds.push(b);
    }
    let mut cancel = Vec::new();
    Startup::Cancel {
        pid: 12345,
        key: vec![7; 32],
    }
    .encode(&mut cancel);
    seeds.push(cancel);
    seeds.push(startup_bytes(
        wire::PROTOCOL_3_0,
        "postgres",
        &[
            ("options", "-c work_mem=64kB --search_path=x"),
            ("replication", "true"),
        ],
    ));
    // direct SSL: a ClientHello record header, then junk
    seeds.push(b"\x16\x03\x01\x00\x40\x01\x00\x00\x3c\x03\x03abcdefgh".to_vec());

    let mut seed = 0x853c_49e6_748f_ea9bu64;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for round in 0..400 {
        let mut x = seeds[round % seeds.len()].clone();
        for _ in 0..1 + rand() % 4 {
            let i = rand() as usize % (x.len() + 1);
            match rand() % 4 {
                0 if i < x.len() => x[i] = rand() as u8,
                1 if i < x.len() => {
                    x.truncate(i);
                }
                2 if i + 4 <= x.len() => {
                    let v = [0, 4, 8, 10005, 0x7fff_ffff, u32::MAX][rand() as usize % 6];
                    x[i..i + 4].copy_from_slice(&v.to_be_bytes());
                }
                _ => x.insert(i.min(x.len()), rand() as u8),
            }
        }
        send(&x);
        assert!(
            s.child.as_mut().unwrap().try_wait().unwrap().is_none(),
            "server exited after round {round}: {x:?}\n{}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
    }
    let after = back_to_baseline(pid, base);
    assert!(
        after.0 <= base.0 + 2 && after.1 <= base.1 + 2,
        "threads/fds {base:?} -> {after:?}"
    );
    let out = psql_tcp(&s, "user=postgres sslmode=disable", None, "select 1");
    assert_eq!(out, "1\n");
    let out = psql_tcp(
        &s,
        "user=regress_pw password=pw sslmode=require",
        None,
        "select 2",
    );
    assert_eq!(out, "2\n");
    let t = std::fs::read_to_string(&log).unwrap();
    assert!(!t.contains("panicked") && !t.contains("PANIC"), "{t}");
}

/// P9-9: connection floods. Half-open connections (no startup packet)
/// take no max_connections slot and are dropped after
/// authentication_timeout; past max_connections a client gets "sorry, too
/// many clients already" at once; past 2 * (max_connections +
/// max_wal_senders) live connections even before the slots run out
/// (pmchild.c dead-end child); a client stuck in authentication is cut
/// off with the log line stock writes; rapid connect/disconnect loops. Threads
/// and fds return to the baseline.
#[test]
fn connection_flood() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    let out = s.psql(&["-c", "create user regress_pw password 'pw'"]);
    assert!(!out.contains("ERROR"), "{out}");
    let hba = s.dir.join("data/pg_hba.conf");
    let h = "local all regress_pw scram-sha-256\n".to_string()
        + &std::fs::read_to_string(&hba).unwrap();
    std::fs::write(&hba, h).unwrap();
    let log = reconfigure_logged(
        &bin,
        &mut s,
        false,
        "max_connections = 5\nsuperuser_reserved_connections = 0\nmax_wal_senders = 2\nauthentication_timeout = 1\n",
    );
    let pid = s.child.as_ref().unwrap().id();
    let raw = || {
        let c = UnixStream::connect(s.socket()).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        c
    };
    // Startup as postgres: the first message back.
    let login = || {
        let mut c = raw();
        std::io::Write::write_all(&mut c, &startup_bytes(wire::PROTOCOL_3_0, "postgres", &[]))
            .unwrap();
        let mut r = BufReader::new(c.try_clone().unwrap());
        let first = wire::read_backend(&mut r).ok();
        let ok = matches!(first, Some(B::Authentication(_)));
        if ok {
            until_ready(&mut r);
        }
        (c, first)
    };
    let err_text = |m: &Option<B>| m.as_ref().and_then(|m| field(m, b'M')).unwrap_or_default();
    let _ = login();
    std::thread::sleep(Duration::from_millis(300));
    let base = thread_fd_count(pid);

    // Half-open: they hold no slot, and go after authentication_timeout.
    let idle: Vec<_> = (0..8).map(|_| raw()).collect();
    let held: Vec<_> = (0..5).map(|_| login()).collect();
    for (_, m) in &held {
        assert!(matches!(m, Some(B::Authentication(_))), "{m:?}");
    }
    let t0 = Instant::now();
    for mut c in idle {
        let mut b = [0; 1];
        let n = std::io::Read::read(&mut c, &mut b);
        assert!(matches!(n, Ok(0) | Err(_)), "{n:?}");
    }
    let waited = t0.elapsed();
    assert!(waited < Duration::from_secs(5), "{waited:?}");

    // Past max_connections: refused at once, all of them.
    let t0 = Instant::now();
    let refused: Vec<_> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..40).map(|_| sc.spawn(|| login().1)).collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for m in &refused {
        assert_eq!(err_text(m), "sorry, too many clients already");
    }
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    drop(held);

    // 2 * (5 + 2) = 14 live connections: the 15th is a dead-end one.
    std::thread::sleep(Duration::from_millis(300));
    let idle: Vec<_> = (0..14).map(|_| raw()).collect();
    std::thread::sleep(Duration::from_millis(300));
    let (_c, m) = login();
    assert_eq!(err_text(&m), "sorry, too many clients already");
    drop(idle);
    std::thread::sleep(Duration::from_millis(300));
    let (_c, m) = login();
    assert!(matches!(m, Some(B::Authentication(_))), "{m:?}");
    drop(_c);

    // Stuck in SCRAM: dropped, logged like stock.
    let mut c = raw();
    std::io::Write::write_all(
        &mut c,
        &startup_bytes(wire::PROTOCOL_3_0, "regress_pw", &[]),
    )
    .unwrap();
    let mut r = BufReader::new(c.try_clone().unwrap());
    let m = wire::read_backend(&mut r).unwrap();
    assert!(
        matches!(m, B::Authentication(wire::Authentication::Sasl(_))),
        "{m:?}"
    );
    assert!(matches!(wire::read_backend(&mut r), Err(wire::Error::Eof)));
    let t = wait_log(&log, "canceling authentication due to timeout", 5);
    assert!(
        t.contains("FATAL:  canceling authentication due to timeout"),
        "{t}"
    );

    // Rapid connect/disconnect.
    for i in 0..300 {
        if i % 2 == 0 {
            drop(raw());
        } else {
            let (mut c, _) = login();
            let _ = F::Terminate.write(&mut c);
        }
    }
    let after = back_to_baseline(pid, base);
    assert!(
        after.0 <= base.0 + 2 && after.1 <= base.1 + 2,
        "threads/fds {base:?} -> {after:?}"
    );
    let (_c, m) = login();
    assert!(matches!(m, Some(B::Authentication(_))), "{m:?}");
    let t = std::fs::read_to_string(&log).unwrap();
    assert!(!t.contains("panicked"), "{t}");
}

/// P9-9: max_files_per_process bounds the relation file cache: 300 tables
/// written and read with the setting at 64 leave the server well under
/// 300 open files, and every row is still there.
#[test]
fn max_files_per_process_fd_cache() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let mut s = Server::start(&bin, false, next_tag());
    reconfigure_logged(&bin, &mut s, false, "max_files_per_process = 64\n");
    let pid = s.child.as_ref().unwrap().id();
    let out = s.psql(&[
        "-At",
        "-c",
        "do $$ begin for i in 1..300 loop \
         execute format('create table f%s (x int); insert into f%s values (%s)', i, i, i); \
         end loop; end $$",
        "-c",
        "create function sumall() returns bigint language plpgsql as $$ \
         declare t bigint := 0; n bigint; begin for i in 1..300 loop \
         execute format('select sum(x) from f%s', i) into n; t := t + n; \
         end loop; return t; end $$",
        "-c",
        "checkpoint",
        "-c",
        "select sumall()",
    ]);
    assert_eq!(out, "DO\nCREATE FUNCTION\nCHECKPOINT\n45150\n");
    let (_, fds) = thread_fd_count(pid);
    assert!(fds < 64 + 80, "{fds} open files");
}

/// P9-18: pg_ctl stop -m smart waits for the clients (new ones are
/// refused meanwhile), fast ends their sessions, immediate skips the
/// shutdown checkpoint (the next start recovers, committed rows kept).
#[test]
fn shutdown_modes() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    let active = "select count(*) from pg_stat_activity \
                  where query like 'select pg_sleep(%' and state = 'active'";
    let sleeper = |s: &Server, secs: &str| {
        Command::new(bin.join("psql"))
            .args(["-X", "-At", "-h"])
            .arg(&s.dir)
            .args([
                "-p",
                &s.port.to_string(),
                "-U",
                "postgres",
                "-d",
                "postgres",
            ])
            .args(["-c", &format!("select pg_sleep({secs}), 'slept'")])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap()
    };
    let output = |c: Child| {
        let o = c.wait_with_output().unwrap();
        String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr)
    };
    let start = |s: &mut Server, stock: bool| {
        if stock {
            return restart(&bin, s, true);
        }
        let _ = std::fs::remove_file(s.socket());
        s.child = Some(spawn_ours(s));
        let deadline = Instant::now() + Duration::from_secs(60);
        while !s.socket().exists() {
            assert!(Instant::now() < deadline, "ferrogres did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let log = reconfigure_logged(&bin, s, is_stock, "");
        let from = std::fs::read_to_string(&log).unwrap_or_default().len();
        // smart: the running client finishes; a new one is refused
        let sl = sleeper(s, "2");
        let mut out = poll(s, active, "1", 10);
        let ctl = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(s.dir.join("data"))
            .args(["-m", "smart", "-w", "stop"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        out += &poll(s, "select 1", "shutting down", 10);
        out += &output(sl);
        let ctl = ctl.wait_with_output().unwrap();
        out += &format!("smart stopped: {}\n", ctl.status.success());
        if let Some(mut c) = s.child.take() {
            c.wait().unwrap();
        }
        // fast: the running client's session ends
        start(s, is_stock);
        let sl = sleeper(s, "60");
        out += &poll(s, active, "1", 10);
        out += &format!("fast stopped: {}\n", pg_ctl_stop(&bin, s, "fast"));
        out += &output(sl);
        // immediate: no shutdown checkpoint; the commit survives
        start(s, is_stock);
        out += &s.psql(&[
            "-c",
            "create table sd (a int)",
            "-c",
            "insert into sd values (1)",
        ]);
        // (a running client gets quickdie's WARNING)
        let sl = sleeper(s, "60");
        out += &poll(s, active, "1", 10);
        out += &format!("immediate stopped: {}\n", pg_ctl_stop(&bin, s, "immediate"));
        out += &output(sl);
        // the control file still says in production (StartupXLOG set it)
        out += &controldata(&bin, &s.dir.join("data"), "Database cluster state");
        out += "\n";
        start(s, is_stock);
        out += &s.psql(&["-At", "-c", "select a from sd"]);
        let keys = [
            "shutdown request",
            "aborting any active",
            "is shut down",
            "not properly shut down",
        ];
        out += &log_lines(&log, from, &s.dir, &keys);
        outs.push(out);
    }
    assert!(outs[0].contains("smart stopped: true"), "{}", outs[0]);
    assert!(
        outs[0].contains("due to immediate shutdown command") && outs[0].contains("production"),
        "{}",
        outs[0]
    );
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// P2-34: pg_cancel_backend ends another session's running statement
/// (pg_sleep, a lock wait) and keeps the session; pg_terminate_backend
/// (with and without a timeout) ends the session. Pids are never printed.
#[test]
fn signal_backends() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table sg (k int primary key, pid int)")),
        (0, Run("insert into sg values (0, pg_backend_pid())")),
        (1, Run("insert into sg values (1, pg_backend_pid())")),
        (2, Run("insert into sg values (2, pg_backend_pid())")),
        (3, Run("insert into sg values (3, pg_backend_pid())")),
        // a running pg_sleep is cancelled; the session lives on
        (1, Blocks("select pg_sleep(60)")),
        (0, Run("select pg_cancel_backend(pid) from sg where k = 1")),
        (1, Await),
        (1, Run("select 1")),
        // so is a lock wait
        (0, Run("begin")),
        (0, Run("lock table sg in access exclusive mode")),
        (2, Blocks("select count(*) from sg")),
        (0, Run("select pg_cancel_backend(pid) from sg where k = 2")),
        (2, Await),
        (0, Run("rollback")),
        (2, Run("select 2")),
        // a negative timeout is an error
        (
            0,
            Run("select pg_terminate_backend(pid, -1) from sg where k = 3"),
        ),
        // terminate an idle session, waiting for it to go
        (
            0,
            Run("select pg_terminate_backend(pid, 10000) from sg where k = 3"),
        ),
        // terminate a session sleeping in a statement, without waiting
        (1, Blocks("select pg_sleep(60)")),
        (
            0,
            Run("select pg_terminate_backend(pid) from sg where k = 1"),
        ),
        (1, Await),
        (
            0,
            Run("select pg_terminate_backend(pid, 10000) from sg where k = 1"),
        ),
    ];
    let (stock, ours) = both(&bin);
    // the "PID n is not a PostgreSQL backend process" warning names a pid
    let mask = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .map(|l| match l.find("PID ") {
                Some(i) if l[i + 4..].starts_with(|c: char| c.is_ascii_digit()) => {
                    let n = l[i + 4..].chars().take_while(char::is_ascii_digit).count();
                    format!("{}PID N{}", &l[..i], &l[i + 4 + n..])
                }
                _ => l,
            })
            .collect()
    };
    let (a, b) = (
        mask(lock_steps(&stock, 4, steps)),
        mask(lock_steps(&ours, 4, steps)),
    );
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P9-13: statement_timeout, transaction_timeout, idle_session_timeout
/// and idle_in_transaction_session_timeout: which fires in which state,
/// the ERROR or FATAL the client gets, and whether the session lives on.
#[test]
fn session_timeouts() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    // `Some(q)`: send q, read to ReadyForQuery or the end; `None`: what
    // comes unasked within 600 ms.
    let cases: &[&[Option<&str>]] = &[
        // statement_timeout: an ERROR, the session lives on
        &[
            Some("set statement_timeout = '100ms'"),
            Some("select pg_sleep(5)"),
            Some("select 1"),
        ],
        // not armed when transaction_timeout comes first: that FATAL
        &[
            Some("set statement_timeout = '200ms'"),
            Some("set transaction_timeout = '200ms'"),
            Some("select pg_sleep(5)"),
        ],
        // transaction_timeout outside a block: not while idle
        &[
            Some("set transaction_timeout = '200ms'"),
            None,
            Some("select pg_sleep(5)"),
        ],
        // inside a block: running, and idle in it
        &[
            Some("set transaction_timeout = '300ms'"),
            Some("begin"),
            Some("select pg_sleep(5)"),
        ],
        &[
            Some("set transaction_timeout = '300ms'"),
            Some("begin"),
            Some("select pg_sleep(0.1)"),
            None,
        ],
        // SET LOCAL inside a block arms it; commit ends it
        &[
            Some("begin"),
            Some("set local transaction_timeout = '200ms'"),
            None,
        ],
        &[
            Some("begin"),
            Some("set local transaction_timeout = '200ms'"),
            Some("commit"),
            None,
            Some("select pg_sleep(0.3)"),
        ],
        // set to 0 inside the block disarms it
        &[
            Some("set transaction_timeout = '300ms'"),
            Some("begin"),
            Some("set transaction_timeout = 0"),
            None,
            Some("commit"),
        ],
        // SET inside a block, then a long statement: it is armed already
        &[
            Some("begin"),
            Some("set transaction_timeout = '200ms'"),
            Some("select pg_sleep(5)"),
        ],
        // a procedure's COMMIT starts a fresh transaction, and a fresh
        // timeout: short ones in a loop outlive transaction_timeout
        &[
            Some("set transaction_timeout = '300ms'"),
            Some(
                "create procedure p9_20(n int, s float8) language plpgsql as $$ begin \
                 for i in 1..n loop perform pg_sleep(s); commit; end loop; end $$",
            ),
            Some("call p9_20(6, 0.1)"),
            Some("select 1"),
            Some("call p9_20(2, 0.5)"),
        ],
        // an error in the block stops it (disable_all_timeouts)
        &[
            Some("set transaction_timeout = '200ms'"),
            Some("begin"),
            Some("select 1/0"),
            None,
            Some("rollback"),
        ],
        // idle_in_transaction: only in a block, aborted ones too
        &[
            Some("set idle_in_transaction_session_timeout = '200ms'"),
            None,
            Some("begin"),
            None,
        ],
        &[
            Some("set idle_in_transaction_session_timeout = '200ms'"),
            Some("begin"),
            Some("select 1/0"),
            None,
        ],
        // not armed when transaction_timeout comes no later
        &[
            Some("set idle_in_transaction_session_timeout = '200ms'"),
            Some("set transaction_timeout = '200ms'"),
            Some("begin"),
            None,
        ],
        // idle_session: only outside a block
        &[
            Some("set idle_session_timeout = '200ms'"),
            Some("begin"),
            None,
            Some("commit"),
            None,
        ],
    ];
    let run = |srv: &Server| {
        let mut out = String::new();
        for steps in cases {
            let (mut s, mut r) = srv.connect();
            until_ready(&mut r);
            'steps: for st in *steps {
                out += &format!("{st:?}\n");
                let t = Duration::from_millis(if st.is_some() { 60_000 } else { 600 });
                r.get_ref().set_read_timeout(Some(t)).unwrap();
                if let Some(q) = st {
                    F::Query((*q).into()).write(&mut s).unwrap();
                }
                loop {
                    match wire::read_backend(&mut r) {
                        Ok(m) => {
                            let done = matches!(m, B::ReadyForQuery(_));
                            out += &match comparable(m) {
                                B::ErrorResponse(f) => {
                                    (f.iter())
                                        .map(|(c, v)| {
                                            format!(
                                                " {}={}",
                                                *c as char,
                                                String::from_utf8_lossy(v)
                                            )
                                        })
                                        .collect::<String>()
                                        + "\n"
                                }
                                m => format!("  {m:?}\n"),
                            };
                            if done && st.is_some() {
                                break;
                            }
                        }
                        Err(wire::Error::Io(e))
                            if st.is_none() && e.kind() != std::io::ErrorKind::UnexpectedEof =>
                        {
                            out += "  nothing\n";
                            break;
                        }
                        Err(_) => {
                            out += "  closed\n";
                            break 'steps;
                        }
                    }
                }
            }
        }
        out
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| run(&stock));
        let b = s.spawn(|| run(&ours));
        (a.join().unwrap(), b.join().unwrap())
    });
    for m in [
        "canceling statement due to statement timeout",
        "terminating connection due to transaction timeout",
        "terminating connection due to idle-in-transaction timeout",
        "terminating connection due to idle-session timeout",
    ] {
        assert!(a.contains(m), "{m}\n{a}");
    }
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// P9-20: statement_timeout and transaction_timeout fire while the server
/// waits for COPY FROM STDIN data the client has stopped sending.
#[test]
fn copy_in_timeouts() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let steps: &[(&str, &[&str])] = &[
        ("statement_timeout", &["set statement_timeout = '300ms'"]),
        (
            "transaction_timeout",
            &["set transaction_timeout = '300ms'"],
        ),
    ];
    let run = |srv: &Server| {
        let mut out = String::new();
        for (name, pre) in steps {
            out += &format!("== {name}\n");
            let (mut s, mut r) = srv.connect();
            until_ready(&mut r);
            for q in pre.iter().chain(&["create temp table cin(a int)"]) {
                F::Query((*q).into()).write(&mut s).unwrap();
                until_ready(&mut r);
            }
            F::Query("copy cin from stdin".into())
                .write(&mut s)
                .unwrap();
            F::CopyData(b"1\n".to_vec()).write(&mut s).unwrap();
            // the client stalls: read what comes
            r.get_ref()
                .set_read_timeout(Some(Duration::from_millis(1500)))
                .unwrap();
            loop {
                match wire::read_backend(&mut r) {
                    Ok(m) => {
                        let done = matches!(m, B::ReadyForQuery(_));
                        out += &match comparable(m) {
                            B::ErrorResponse(f) => {
                                (f.iter())
                                    .map(|(c, v)| {
                                        format!(" {}={}", *c as char, String::from_utf8_lossy(v))
                                    })
                                    .collect::<String>()
                                    + "\n"
                            }
                            m => format!("  {m:?}\n"),
                        };
                        if done {
                            break;
                        }
                    }
                    Err(_) => {
                        out += "  closed\n";
                        break;
                    }
                }
            }
            // the rest of the data and a new query: the session lives on
            // (statement_timeout) or is gone (transaction_timeout)
            let _ = F::CopyData(b"2\n".to_vec()).write(&mut s);
            let _ = F::CopyDone.write(&mut s);
            let _ = F::Query("select count(*) from cin".into()).write(&mut s);
            while let Ok(m) = wire::read_backend(&mut r) {
                let done = matches!(m, B::ReadyForQuery(_));
                out += &match comparable(m) {
                    B::ErrorResponse(f) => {
                        (f.iter())
                            .map(|(c, v)| format!(" {}={}", *c as char, String::from_utf8_lossy(v)))
                            .collect::<String>()
                            + "\n"
                    }
                    m => format!("  {m:?}\n"),
                };
                if done {
                    break;
                }
            }
        }
        out
    };
    let (stock, ours) = both(&bin);
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| run(&stock));
        let b = s.spawn(|| run(&ours));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert!(a.contains("due to statement timeout"), "{a}");
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// P9-9b: the timeouts in the places session_timeouts and copy_in_timeouts
/// don't cover, through psql scripts against stock and ours with the
/// output compared: extended protocol (`\bind`), PL/pgSQL (a nested
/// statement, an exception block, a loop of short statements), COPY TO,
/// and a statement waiting for a lock held by another session
/// (lock_timeout, statement_timeout, transaction_timeout, which of two
/// fires first, in a block and outside, ERROR vs FATAL).
#[test]
fn timeouts_extended_functions_locks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let plain = "\
set statement_timeout = '200ms';
select pg_sleep(5) \\bind \\g
select 'alive 1' \\bind \\g
select pg_sleep(5);
select 'alive 2';
do $$ begin for i in 1..40 loop perform pg_sleep(0.05); end loop; end $$;
do $$ begin begin perform pg_sleep(5); exception when query_canceled then raise notice 'caught: %', sqlerrm; end; perform pg_sleep(0.05); end $$;
create function slow_f() returns int language plpgsql as $f$ begin perform pg_sleep(5); return 1; end $f$;
select slow_f();
select slow_f() \\bind \\g
copy (select pg_sleep(5)) to stdout;
copy (select pg_sleep(5)) to stdout \\bind \\g
prepare pq as select pg_sleep(5);
execute pq;
select 'alive 3';
reset statement_timeout;
";
    let locked = "\
set lock_timeout = '200ms';
select * from lt;
select * from lt \\bind \\g
do $$ begin begin perform * from lt; exception when lock_not_available then raise notice 'caught: %', sqlerrm; end; end $$;
set lock_timeout = 0;
set statement_timeout = '200ms';
select * from lt;
select * from lt \\bind \\g
do $$ begin perform * from lt; end $$;
set lock_timeout = '200ms';
set statement_timeout = '5s';
lock table lt;
set lock_timeout = '5s';
set statement_timeout = '200ms';
lock table lt;
reset lock_timeout;
reset statement_timeout;
begin;
set local lock_timeout = '200ms';
select * from lt;
select 'in aborted block';
rollback;
select 'alive';
";
    let fatal_lock = "\
set transaction_timeout = '300ms';
begin;
lock table lt;
select 'not reached';
";
    let fatal_idle = "\
set idle_in_transaction_session_timeout = '200ms';
begin \\bind \\g
\\! sleep 1
select 'not reached';
";
    let fatal_idle_session = "\
set idle_session_timeout = '200ms';
select 'before' \\bind \\g
\\! sleep 1
select 'not reached';
";
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for s in [&mut stock, &mut ours] {
        std::fs::create_dir_all(s.dir.join("t")).unwrap();
        let mut scripts = Vec::new();
        for (i, t) in [plain, locked, fatal_lock, fatal_idle, fatal_idle_session]
            .iter()
            .enumerate()
        {
            let f = s.dir.join(format!("t/s{i}.sql"));
            std::fs::write(&f, t).unwrap();
            scripts.push(f.display().to_string());
        }
        let out = s.psql(&["-c", "create table lt (a int)"]);
        assert!(!out.contains("ERROR"), "{out}");
        let mut holder = Command::new(s.bin.join("psql"))
            .args(["-X", "-At", "-h"])
            .arg(&s.dir)
            .args([
                "-p",
                &s.port.to_string(),
                "-U",
                "postgres",
                "-d",
                "postgres",
            ])
            .args(["-c", "begin; lock table lt; select pg_sleep(60)"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        poll(
            s,
            "select count(*) from pg_locks where relation = 'lt'::regclass and granted",
            "1\n",
            20,
        );
        let mut out = String::new();
        for (i, f) in scripts.iter().enumerate() {
            out += &format!("== script {i}\n");
            out += &s.psql(&["-At", "-f", f]);
        }
        let _ = holder.kill();
        let _ = holder.wait();
        outs.push(out);
    }
    for m in [
        "canceling statement due to statement timeout",
        "canceling statement due to lock timeout",
        "terminating connection due to transaction timeout",
        "terminating connection due to idle-in-transaction timeout",
        "terminating connection due to idle-session timeout",
        "caught: canceling statement due to statement timeout",
        "caught: canceling statement due to lock timeout",
    ] {
        assert!(outs[0].contains(m), "{m}\n{}", outs[0]);
    }
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// Spawn psql on `s` running `sql`, its stderr piped.
fn spawn_psql(s: &Server, sql: &str) -> std::process::Child {
    Command::new(s.bin.join("psql"))
        .args(["-X", "-At", "-h"])
        .arg(&s.dir)
        .args([
            "-p",
            &s.port.to_string(),
            "-U",
            "postgres",
            "-d",
            "postgres",
        ])
        .args(["-c", sql])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap()
}

/// The pid of the other backend running the backtracking regex query.
fn wait_backtrack_backend(s: &Server) -> String {
    let find = "select pid from pg_stat_activity where query like '%\\\\1\\\\2%' and pid <> pg_backend_pid()";
    let t = Instant::now();
    loop {
        let out = s.psql(&["-At", "-c", find]);
        if let Some(l) = out
            .lines()
            .next()
            .filter(|l| l.trim().parse::<i32>().is_ok())
        {
            return l.trim().to_string();
        }
        assert!(t.elapsed() < Duration::from_secs(10), "no backend: {out}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// P9-28: statement_timeout stops long builtins (regex backtracking,
/// regexp_replace over a huge string, repeat/replace/string_to_array
/// chains) like stock does; pg_cancel_backend from another session does
/// the same; a fast shutdown (SIGINT) completes while one runs.
#[test]
fn long_builtins_cancel() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let backtrack = r"select repeat('a', 600) || 'b' ~ '^(.*)(.*)(.*)(.*)(.*)(.*)\1\2\3\4\5\6$'";
    let queries = [
        backtrack,
        "select length(regexp_replace(repeat('abc ', 50000000), 'b', 'xx', 'g'))",
        "select length(repeat('x', 100000000 + g)) from generate_series(1, 100) g",
        "select length(replace(repeat('abc ', 50000000), 'b', 'xx'))",
        "select array_length(string_to_array(repeat('abc ', 50000000), ' '), 1)",
    ];
    let (stock, mut ours) = both(&bin);
    for q in queries {
        let (mut want, mut got) = (String::new(), String::new());
        for (s, out) in [(&stock, &mut want), (&ours, &mut got)] {
            let t = Instant::now();
            *out = s.psql(&["-At", "-c", "set statement_timeout = '500ms'", "-c", q]);
            assert!(
                t.elapsed() < Duration::from_secs(4),
                "{q}: {:?}",
                t.elapsed()
            );
        }
        assert!(
            want.contains("ERROR:  canceling statement due to statement timeout"),
            "{q}: stock {want}"
        );
        assert_eq!(want, got, "{q}");
    }
    // pg_cancel_backend while the regex runs
    let runner = spawn_psql(&ours, &format!("select 'victim'; {backtrack}"));
    let pid = wait_backtrack_backend(&ours);
    std::thread::sleep(Duration::from_millis(300));
    let t = Instant::now();
    ours.psql(&["-At", "-c", &format!("select pg_cancel_backend({pid})")]);
    let out = runner.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("canceling statement due to user request"),
        "{err}"
    );
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    // fast shutdown with one running
    let runner = spawn_psql(&ours, backtrack);
    wait_backtrack_backend(&ours);
    let t = Instant::now();
    let mut c = ours.child.take().unwrap();
    assert!(
        Command::new("kill")
            .args(["-INT", &c.id().to_string()])
            .status()
            .unwrap()
            .success()
    );
    assert!(c.wait().unwrap().success());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let out = runner.wait_with_output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("terminating connection due to administrator command"),
        "{err}"
    );
}

/// P1-122: one session creating tables while another runs VACUUM FULL
/// pg_class keeps every committed table (the rewrite used to copy
/// pg_class without the rows committed meanwhile).
#[test]
fn catalog_rewrite_race() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    let n = 60;
    let mut a = difftest::Session::connect(config(&ours)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let creator = std::thread::spawn(move || {
        for i in 0..n {
            let sql = format!("create table rc_{i} (a int, b text)");
            let o = a.run(&sql, None, false, false);
            let r = difftest::diff::render(&o, false, &Default::default()).join("\n");
            assert!(!r.contains("ERROR") && o.lost.is_none(), "{sql}: {r}");
        }
        a
    });
    for _ in 0..15 {
        let o = b.run("vacuum full pg_class", None, false, false);
        let r = difftest::diff::render(&o, false, &Default::default()).join("\n");
        assert!(!r.contains("ERROR") && o.lost.is_none(), "{r}");
    }
    let mut a = creator.join().unwrap();
    let o = a.run(
        "select count(*) from pg_class where relname like 'rc\\_%'",
        None,
        false,
        false,
    );
    let got = difftest::diff::render(&o, false, &Default::default()).join("\n");
    assert!(got.contains(&format!("{n}")), "{got}");
}

/// P2-5: SELECT ... FOR UPDATE / NO KEY UPDATE / SHARE: LockRows in
/// EXPLAIN, a locked row blocks other lockers and updaters until its
/// transaction ends, NOWAIT fails and SKIP LOCKED skips it, REPEATABLE
/// READ can't lock a row changed since its snapshot. Same replies as stock.
#[test]
fn row_locks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table fl (id int primary key, v text)")),
        (0, Run("insert into fl values (1, 'a'), (2, 'b'), (3, 'c')")),
        (0, Run("explain (costs off) select * from fl for update")),
        (
            0,
            Run("explain (costs off) select v from fl where id < 3 order by v limit 1 for share"),
        ),
        (
            0,
            Run("explain (costs off) select * from fl for no key update skip locked"),
        ),
        (0, Run("explain select * from fl for update")),
        (0, Run("select count(*) from fl for update")),
        (0, Run("select distinct v from fl for key share")),
        (0, Run("select v from fl group by v for no key update")),
        (0, Run("begin")),
        (0, Run("select * from fl where id = 1 for update")),
        (1, Blocks("select * from fl where id = 1 for update")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("select * from fl where id = 2 for no key update")),
        (
            1,
            Run("select * from fl order by id for update skip locked"),
        ),
        (1, Run("select * from fl where id = 2 for update nowait")),
        (1, Run("set lock_timeout = '100ms'")),
        (1, Run("select * from fl where id = 2 for share")),
        (1, Run("reset lock_timeout")),
        (1, Blocks("update fl set v = 'b1' where id = 2")),
        (0, Run("commit")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("update fl set v = 'c1' where id = 3")),
        (1, Blocks("select * from fl where id = 3 for update")),
        (0, Run("rollback")),
        (1, Await),
        (0, Run("begin")),
        (0, Run("delete from fl where id = 3")),
        (1, Blocks("select * from fl order by id for share")),
        (0, Run("commit")),
        (1, Await),
        (1, Run("begin isolation level repeatable read")),
        (1, Run("select * from fl order by id")),
        (0, Run("update fl set v = 'a2' where id = 1")),
        (1, Run("select * from fl where id = 1 for update")),
        (1, Run("rollback")),
        (0, Run("begin")),
        (0, Run("select * from fl where id = 1 for share")),
        (0, Run("select * from fl where id = 1 for update")),
        (0, Run("update fl set v = 'a3' where id = 1")),
        (0, Run("select * from fl where id = 1 for update")),
        (0, Run("commit")),
        (0, Run("begin")),
        (0, Run("select * from fl where id = 2 for key share")),
        (0, Run("savepoint s")),
        (0, Run("select * from fl where id = 2 for update")),
        (0, Run("update fl set v = 'b2' where id = 2")),
        (0, Run("release s")),
        (0, Run("commit")),
        (0, Run("select * from fl order by id")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 2, steps), lock_steps(&ours, 2, steps));
    if std::env::var("LK_DUMP").is_ok() {
        eprintln!("{}", b.join("\n"));
    }
    assert!(
        a.iter().any(|l| l.contains("blocks: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P2-5: row locks several transactions share (multixacts): two and three
/// FOR SHARE / FOR KEY SHARE lockers on one row, an UPDATE waiting until
/// every conflicting locker ends, FOR KEY SHARE and a non-key UPDATE at
/// once (a multixact with an updater), a lock upgraded in a
/// subtransaction, concurrent foreign key inserts referencing one parent
/// row while a DELETE of it waits. Same replies as stock.
#[test]
fn multixact_locks() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    use Lk::*;
    let steps: &[(usize, Lk)] = &[
        (0, Run("create table ml (id int primary key, v text)")),
        (0, Run("insert into ml values (1, 'a'), (2, 'b'), (3, 'c')")),
        // three lockers; the update waits for the two share lockers only
        (0, Run("begin")),
        (0, Run("select * from ml where id = 1 for share")),
        (1, Run("begin")),
        (1, Run("select * from ml where id = 1 for share")),
        (2, Run("begin")),
        (2, Run("select * from ml where id = 1 for key share")),
        (1, Run("select * from ml where id = 1 for key share nowait")),
        (
            2,
            Run("select * from ml order by id for update skip locked"),
        ),
        (
            3,
            Run("select * from ml where id = 1 for no key update nowait"),
        ),
        (3, Blocks("update ml set v = 'a1' where id = 1 returning *")),
        (0, Run("commit")),
        (3, Pending),
        (1, Run("commit")),
        (3, Await),
        // a key update conflicts with the key share lock carried over
        (0, Blocks("update ml set id = 10 where id = 1")),
        (2, Run("commit")),
        (0, Await),
        (0, Run("select * from ml order by id")),
        // key share and a non-key update at once; FOR UPDATE waits for both
        (0, Run("begin")),
        (0, Run("select * from ml where id = 2 for key share")),
        (1, Run("begin")),
        (1, Run("update ml set v = 'b1' where id = 2")),
        (0, Run("select * from ml where id = 2 for key share")),
        (2, Blocks("select * from ml where id = 2 for update")),
        (1, Run("rollback")),
        (2, Pending),
        (0, Run("commit")),
        (2, Await),
        // a third member joins a multixact with an updater
        (1, Run("begin")),
        (1, Run("select * from ml where id = 2 for key share")),
        (0, Run("begin")),
        (0, Run("update ml set v = 'b2' where id = 2")),
        (2, Run("select * from ml where id = 2 for key share")),
        (
            1,
            Run(
                "select m.mode from ml, pg_get_multixact_members(ml.xmax) m where ml.id = 2 order by m.xid::text::bigint",
            ),
        ),
        (2, Run("select * from pg_get_multixact_members('0')")),
        (3, Blocks("delete from ml where id = 2")),
        (1, Run("commit")),
        (3, Pending),
        (0, Run("rollback")),
        (3, Await),
        (0, Run("select * from ml order by id")),
        // our own lock upgraded in a subtransaction, then other lockers
        (0, Run("begin")),
        (0, Run("select * from ml where id = 3 for share")),
        (0, Run("savepoint s")),
        (0, Run("select * from ml where id = 3 for update")),
        (1, Run("select * from ml where id = 3 for key share nowait")),
        (1, Run("select * from ml where id = 3 for share nowait")),
        (0, Run("release s")),
        (1, Blocks("delete from ml where id = 3")),
        (0, Run("commit")),
        (1, Await),
        // foreign keys: the inserts all lock the parent row
        (0, Run("create table mp (id int primary key, n text)")),
        (0, Run("create table mc (r int references mp)")),
        (0, Run("insert into mp values (1, 'one'), (2, 'two')")),
        (0, Run("begin")),
        (0, Run("insert into mc values (1)")),
        (1, Run("begin")),
        (1, Run("insert into mc values (1)")),
        (2, Run("begin")),
        (2, Run("insert into mc values (1)")),
        (3, Run("update mp set n = 'uno' where id = 1")),
        (3, Blocks("delete from mp where id = 1")),
        (0, Run("commit")),
        (3, Pending),
        (1, Run("rollback")),
        (2, Run("commit")),
        (3, Await),
        (0, Run("begin")),
        (0, Run("insert into mc values (2)")),
        (1, Blocks("update mp set id = 3 where id = 2")),
        (0, Run("rollback")),
        (1, Await),
        (0, Run("select * from mp order by id")),
        (0, Run("select r, count(*) from mc group by r order by r")),
    ];
    let (stock, ours) = both(&bin);
    let (a, b) = (lock_steps(&stock, 4, steps), lock_steps(&ours, 4, steps));
    if std::env::var("LK_DUMP").is_ok() {
        eprintln!("{}", b.join("\n"));
    }
    assert!(
        a.iter().any(|l| l.contains("pending: true")),
        "{}",
        a.join("\n")
    );
    assert!(a == b, "{}", first_diff(&a.join("\n"), &b.join("\n")));
}

/// P1-129: `sql/rowtype_deps.sql` (ALTERs that change the layout of a row
/// type stored in another table, array, domain, index expression, view or
/// constraint are refused like `find_composite_type_dependencies`) through
/// `difftest` on both protocols: zero differences.
#[test]
fn rowtype_deps() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/rowtype_deps.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(&mut a, &mut b, &script, "rowtype_deps.sql", &opts, &mut out)
            .unwrap();
        assert!(sum.statements > 60, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-231: `sql/datum_versions.sql` (composite datums read after an ALTER
/// of their row type: cached plans that keep them, PL/pgSQL variables'
/// descriptors, `composite_type_mismatch`) through `difftest` on both
/// protocols: zero differences.
#[test]
fn datum_versions() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/datum_versions.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "datum_versions.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 35, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// P1-203: `sql/row_convert.sql` (ConvertRowtypeExpr: a child's row cast to
/// an ancestor's row type by column name, record coercions): zero differences.
#[test]
fn row_convert() {
    difftest_file("row_convert.sql", include_str!("sql/row_convert.sql"), 40);
}

/// P1-371: a NOTIFY reaches an idle listener without it sending anything
/// (ProcessClientReadInterrupt); inside its transaction block delivery
/// waits for the commit, and a LISTEN counts from its commit on.
#[test]
fn notify_wakes_idle_listener() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let run = |srv: &Server| {
        let (mut a, mut ra) = srv.connect();
        until_ready(&mut ra);
        let (mut b, mut rb) = srv.connect();
        until_ready(&mut rb);
        let mask = |m: B| match m {
            B::NotificationResponse {
                channel, payload, ..
            } => B::NotificationResponse {
                pid: 0,
                channel,
                payload,
            },
            m => comparable(m),
        };
        let mut out = Vec::new();
        let mut step = |w: &mut UnixStream, r: &mut BufReader<UnixStream>, q: &str| {
            F::Query(q.into()).write(w).unwrap();
            out.extend(until_ready(r).into_iter().map(mask));
            out.len()
        };
        // What A got without asking: one message, or `None` if nothing
        // came within a moment.
        let idle = |r: &mut BufReader<UnixStream>, wait: bool| {
            let t = Duration::from_millis(if wait { 10_000 } else { 300 });
            r.get_ref().set_read_timeout(Some(t)).unwrap();
            let m = match wire::read_backend(r) {
                Ok(m) => Some(mask(m)),
                Err(_) if !wait => None,
                Err(e) => panic!("{e:?}"),
            };
            r.get_ref()
                .set_read_timeout(Some(Duration::from_secs(60)))
                .unwrap();
            m
        };
        let mut got = Vec::new();
        step(&mut a, &mut ra, "listen c1");
        step(&mut b, &mut rb, "notify c1, 'outside'");
        got.push(idle(&mut ra, true));
        step(&mut b, &mut rb, "begin; notify c1, 'inside'");
        got.push(idle(&mut ra, false));
        step(&mut b, &mut rb, "notify c1, 'inside 2'; commit");
        got.push(idle(&mut ra, true));
        got.push(idle(&mut ra, true));
        step(&mut b, &mut rb, "select pg_notify('c1', 'via fn')");
        got.push(idle(&mut ra, true));
        // A's own transaction block: held until it commits.
        step(&mut a, &mut ra, "begin; notify c1, 'self'");
        step(&mut b, &mut rb, "notify c1, 'held'");
        got.push(idle(&mut ra, false));
        step(&mut a, &mut ra, "commit");
        // LISTEN takes effect at commit.
        step(&mut a, &mut ra, "begin; listen c2");
        step(&mut b, &mut rb, "notify c2, 'early'");
        step(&mut a, &mut ra, "commit");
        step(&mut b, &mut rb, "notify c2, 'late'");
        got.push(idle(&mut ra, true));
        got.push(idle(&mut ra, false));
        step(&mut a, &mut ra, "select 1");
        (out, got)
    };
    let (sa, oa) = (run(&stock), run(&ours));
    assert!(sa == oa, "{sa:?}\nvs\n{oa:?}");
}

/// LISTEN/NOTIFY across two sessions (P1-134): delivery at commit, nothing
/// for a rolled-back NOTIFY, dedupe, `pg_notify`, `pg_listening_channels`.
/// Same messages as stock (the sender's pid masked).
#[test]
fn notify_two_sessions() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let run = |srv: &Server| {
        let (mut a, mut ra) = srv.connect();
        until_ready(&mut ra);
        let (mut b, mut rb) = srv.connect();
        until_ready(&mut rb);
        let mut out = Vec::new();
        let mut step = |w: &mut UnixStream, r: &mut BufReader<UnixStream>, q: &str| {
            F::Query(q.into()).write(w).unwrap();
            for m in until_ready(r) {
                out.push(match m {
                    B::NotificationResponse {
                        channel, payload, ..
                    } => B::NotificationResponse {
                        pid: 0,
                        channel,
                        payload,
                    },
                    m => comparable(m),
                });
            }
        };
        step(&mut b, &mut rb, "listen c1; listen c2");
        step(&mut a, &mut ra, "notify c1, 'hello'");
        step(&mut b, &mut rb, "select 1");
        step(&mut a, &mut ra, "begin; notify c1, 'rolled back'; rollback");
        step(
            &mut a,
            &mut ra,
            "begin; notify c2, 'x'; notify c2, 'x'; notify c3",
        );
        step(&mut b, &mut rb, "select 2");
        step(&mut a, &mut ra, "commit; select pg_notify('c2', 'viafn')");
        step(
            &mut b,
            &mut rb,
            "select * from pg_listening_channels() order by 1",
        );
        step(&mut b, &mut rb, "unlisten c1; select 3");
        step(&mut a, &mut ra, "notify c1; notify c2, 'last'");
        step(&mut b, &mut rb, "select 4");
        step(&mut a, &mut ra, "select pg_notify('', 'x')");
        // P2-26: subtransactions and deferred LISTEN
        step(&mut b, &mut rb, "listen c1");
        step(
            &mut a,
            &mut ra,
            "begin; notify c1, 'kept'; savepoint s; notify c1, 'dropped'; \
             savepoint t; notify c1, 'merged'; release t; rollback to s; \
             notify c1, 'dropped'; commit",
        );
        step(&mut b, &mut rb, "select 5");
        step(
            &mut b,
            &mut rb,
            "begin; savepoint s; listen c2; rollback to s; commit; \
             select * from pg_listening_channels() order by 1",
        );
        step(&mut a, &mut ra, "notify c2, 'nobody'");
        step(&mut b, &mut rb, "select 6");
        step(
            &mut b,
            &mut rb,
            "begin; listen c2; select count(*) from pg_listening_channels(); commit; \
             begin; listen c3; unlisten *; commit; \
             select count(*) from pg_listening_channels()",
        );
        step(&mut a, &mut ra, "select pg_notification_queue_usage()");
        out
    };
    let (sa, oa) = (run(&stock), run(&ours));
    assert!(sa == oa, "{sa:?}\nvs\n{oa:?}");
}

/// Temp-schema cleanup cascades (P1-136): a session leaves temp tables with
/// dependent views, sequences, types, functions, indexes and partitions;
/// after it exits (and after DISCARD TEMP) the same names are creatable
/// again, with the same output as stock.
#[test]
fn temp_cleanup() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let setup = "create temp table t(a serial, b int, primary key (a, b)) partition by range (b); \
        create temp table t1 partition of t for values from (0) to (10); \
        create temp view v as select * from t; \
        create temp sequence sq; create temp table u(x int default nextval('sq')); \
        create index u_x on u(x); create type pg_temp.ty as (a int); \
        create temp table tt(c pg_temp.ty); \
        create function pg_temp.f() returns pg_temp.ty language sql as 'select null::pg_temp.ty'; \
        select count(*) from pg_class where relnamespace = pg_my_temp_schema()";
    let run = |srv: &Server| {
        let mut out = Vec::new();
        for round in 0..3 {
            let (mut a, mut ra) = srv.connect();
            until_ready(&mut ra);
            let mut qs = vec![
                "select count(*) from pg_class c join pg_namespace n on n.oid = relnamespace \
                 where nspname like 'pg\\_%temp\\_%'",
                setup,
            ];
            if round == 1 {
                qs.push("discard temp");
                qs.push(setup);
            }
            for q in qs {
                F::Query(q.into()).write(&mut a).unwrap();
                out.extend(until_ready(&mut ra).into_iter().map(comparable));
            }
            drop((a, ra));
            // backend exit runs the cleanup; let it finish
            std::thread::sleep(std::time::Duration::from_millis(1000));
        }
        out
    };
    let (sa, oa) = (run(&stock), run(&ours));
    assert!(sa == oa, "{sa:?}\nvs\n{oa:?}");
}

/// P1-138: the small gaps of the 60/243 regression run (error texts,
/// deparse, ANALYZE of dead inheritance trees, role and owner checks,
/// degenerate HAVING, DROP OWNED batches, restricted search_path) through
/// `difftest`: zero differences.
#[test]
fn near_pass_60() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/near_pass_60.sql"));
    let (stock, ours) = both(&bin);
    let mut a = difftest::Session::connect(config(&stock)).unwrap();
    let mut b = difftest::Session::connect(config(&ours)).unwrap();
    let mut out = Vec::new();
    let sum = difftest::compare(
        &mut a,
        &mut b,
        &script,
        "near_pass_60.sql",
        &difftest::Options::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
    assert!(sum.statements >= 80, "{sum:?}");
}

/// `sql/near_pass_91.sql` (P1-145: type I/O functions by name, oidvector
/// operators, user types with built-in I/O, publication object addresses,
/// REASSIGN OWNED of databases, extended range/record hashes, currtid2,
/// COPY (DML) with rules, ...) through `difftest`: zero differences.
#[test]
fn near_pass_91() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/near_pass_91.sql"));
    let (stock, ours) = both(&bin);
    for extended in [false, true] {
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let mut out = Vec::new();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let sum = difftest::compare(&mut a, &mut b, &script, "near_pass_91.sql", &opts, &mut out)
            .unwrap();
        assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
        assert!(sum.statements >= 80, "{sum:?}");
    }
}

/// `sql/near_pass_106.sql` (P1-149: xml without libxml, ALTER DATABASE SET
/// TABLESPACE, btree kill_prior_tuple, plpgsql index scans, index expression
/// statistics, toast_tuple_target, TRUNCATE RESTART IDENTITY, ON CONFLICT
/// inference, ...) through `difftest`: zero differences on both protocols.
#[test]
fn near_pass_106() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/near_pass_106.sql"));
    let (stock, mut ours) = both(&bin);
    for extended in [false, true] {
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let mut out = Vec::new();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "near_pass_106.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
        assert!(sum.statements >= 80, "{sum:?}");
    }
    // stock reads a database we moved and our index expression statistics
    let q = "select spcname, (select string_agg(attname || ':' || n_distinct, ',') \
             from pg_stats where tablename = 'np106_ei') from pg_database d \
             join pg_tablespace t on t.oid = d.dattablespace where datname = current_database()";
    let o = ours.psql(&[
        "-c",
        "set allow_in_place_tablespaces = true",
        "-c",
        "create tablespace np106_ts location ''",
        "-c",
        "create database np106_m template template0",
        "-c",
        "alter database np106_m set tablespace np106_ts",
    ]);
    assert!(!o.contains("ERROR"), "{o}");
    let o = ours.psql(&[
        "-d",
        "np106_m",
        "-c",
        "create table np106_e(a int); insert into np106_e select g % 7 from generate_series(1, 700) g; \
         create index np106_ei on np106_e((a + 1)); analyze np106_e",
    ]);
    assert!(!o.contains("ERROR"), "{o}");
    let want = ours.psql(&["-d", "np106_m", "-At", "-c", q]);
    assert_eq!(want.trim(), "np106_ts|expr:7", "ours: {want}");
    stock_on_our_folder(&bin, &mut ours);
    let got = ours.psql(&["-d", "np106_m", "-At", "-c", q]);
    assert_eq!(want, got);
}

/// `sql/near_pass_109b.sql` (P1-152: INSERT's command id, DECLARE CURSOR in SQL
/// functions, satisfies_hash_partition, column COMPRESSION, generated column
/// function privileges and NEW.col in rules, unsafe new enum values, CREATE
/// SCHEMA foreign keys, GIN pending list function, REINDEX SCHEMA, ...)
/// through `difftest`: zero differences on both protocols.
#[test]
fn near_pass_109b() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/near_pass_109b.sql"));
    let (stock, ours) = both(&bin);
    for extended in [false, true] {
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let mut out = Vec::new();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "near_pass_109b.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert_eq!(sum.differ, 0, "{}", String::from_utf8_lossy(&out));
        assert!(sum.statements >= 80, "{sum:?}");
    }
}

/// `sql/analyze_stats.sql` (P2-9: ANALYZE's pg_statistic rows through
/// pg_stats, column lists, SET STATISTICS, n_distinct, and the planner's
/// estimates from the statistics).
#[test]
fn analyze_stats() {
    difftest_file(
        "analyze_stats.sql",
        include_str!("sql/analyze_stats.sql"),
        10,
    );
}

/// P1-139: partition keys with SQL-function operator classes, typed tables
/// (`CREATE TABLE ... OF type`), `pg_get_object_address` argument checks,
/// views that use each other, DROP/REASSIGN OWNED of types, multirange
/// privileges through `difftest` on both protocols: zero differences.
#[test]
fn p1_139() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/p1_139.sql"));
    for extended in [false, true] {
        let (stock, ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum =
            difftest::compare(&mut a, &mut b, &script, "p1_139.sql", &opts, &mut out).unwrap();
        assert!(sum.statements >= 80, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
    }
}

/// `sql/param_index_scans.sql` (P1-123 slice 2: parameterized inner index
/// scans on nested loops, plain and LEFT joins, equivalence-class index
/// conditions, semi joins made unique).
#[test]
fn param_index_scans() {
    difftest_file(
        "param_index_scans.sql",
        include_str!("sql/param_index_scans.sql"),
        60,
    );
}

/// P1-142: `sql/record_gaps.sql` (INSERT/UPDATE subfield and nested
/// subscript assignment, merged per column; `(expr).*` of records;
/// composite FROM functions over row types with dropped columns) through
/// `difftest`, both protocols.
#[test]
fn record_gaps() {
    difftest_file("record_gaps.sql", include_str!("sql/record_gaps.sql"), 70);
}

/// P1-143: table-level NOT NULL constraints and NO INHERIT, btree
/// exclusion constraints, PRIMARY KEY on inheritance parents, ALTER
/// CONSTRAINT [NO] INHERIT with children, through `difftest` on both
/// protocols: zero differences; then stock reads the rows we wrote.
#[test]
fn constraint_gaps() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/constraint_gaps.sql"));
    for extended in [false, true] {
        let (stock, mut ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "constraint_gaps.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements >= 80, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        if extended {
            continue;
        }
        drop((a, b));
        let check = ["-q", "-f", "constraint_gaps_check.sql"];
        let want = stock.psql(&check);
        assert!(want.contains(" checked \n---------\n       7\n"), "{want}");
        stock_on_our_folder(&bin, &mut ours);
        let got = ours.psql(&check);
        assert!(
            want == got,
            "constraint_gaps_check.sql: {}",
            first_diff(&want, &got)
        );
    }
}

/// `sql/memoize_lateral.sql` (P1-123 slice 3: LATERAL items in the join
/// search, quals pushed into subqueries, Memoize).
#[test]
fn memoize_lateral() {
    difftest_file(
        "memoize_lateral.sql",
        include_str!("sql/memoize_lateral.sql"),
        25,
    );
}

/// `sql/lateral_unique.sql` (P1-311: Memoize over LATERAL subqueries,
/// unique anti joins, clause orientation in parameterized scans, views'
/// FOR UPDATE).
#[test]
fn lateral_unique() {
    difftest_file(
        "lateral_unique.sql",
        include_str!("sql/lateral_unique.sql"),
        15,
    );
}

/// `sql/lateral_phv.sql` (P1-300: LATERAL outputs reading another table as
/// lateral PlaceHolderVars under outer joins; IS NOT NULL of NOT NULL
/// columns dropped).
#[test]
fn lateral_phv() {
    difftest_file("lateral_phv.sql", include_str!("sql/lateral_phv.sql"), 25);
}

/// `sql/qfuzz_regress.sql` over difftest's qfuzz schema (P1-361: pulled-up
/// LATERAL quals under outer joins, Memoize keys of SubPlan clauses,
/// gating quals of partial paths).
#[test]
fn qfuzz_regress() {
    let text = format!(
        "SET search_path = qf;\n{}{}",
        difftest::qgen::schema_sql(),
        include_str!("sql/qfuzz_regress.sql")
    );
    difftest_file("qfuzz_regress.sql", &text, 25);
}

/// `sql/pullup.sql` (P1-123 slices 4-5: FROM subqueries pulled up, PlaceHolderVars, one-row
/// VALUES, LATERAL join clauses as Subquery Scan filters, nested IN).
#[test]
fn pullup() {
    difftest_file("pullup.sql", include_str!("sql/pullup.sql"), 20);
}

/// `sql/pullup_lone_join.sql` (P1-356: a pulled-up subquery of one join
/// whose WHERE has a variable-free conjunct keeps the join's ON clause).
#[test]
fn pullup_lone_join() {
    difftest_file(
        "pullup_lone_join.sql",
        include_str!("sql/pullup_lone_join.sql"),
        20,
    );
}

/// `sql/pullup_guards.sql` (P1-181: subqueries is_simple_subquery keeps
/// whole, results compared; tlist SRFs and volatile columns after the
/// Sort / Unique, make_sort_input_target).
#[test]
fn pullup_guards() {
    difftest_file(
        "pullup_guards.sql",
        include_str!("sql/pullup_guards.sql"),
        60,
    );
}

/// P1-143b: foreign keys on partitioned tables (both sides, ATTACH /
/// PARTITION OF / DETACH, ENFORCED, VALIDATE, actions, cross-partition
/// updates, TRUNCATE, SET CONSTRAINTS) through `difftest` on both
/// protocols: zero differences; then stock reads the rows and triggers we
/// wrote and enforces the same constraints.
#[test]
fn fk_partitions() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let script = difftest::split::split(include_str!("sql/fk_partitions.sql"));
    for extended in [false, true] {
        let (stock, mut ours) = both(&bin);
        let mut a = difftest::Session::connect(config(&stock)).unwrap();
        let mut b = difftest::Session::connect(config(&ours)).unwrap();
        let opts = difftest::Options {
            extended,
            ..Default::default()
        };
        let mut out = Vec::new();
        let sum = difftest::compare(
            &mut a,
            &mut b,
            &script,
            "fk_partitions.sql",
            &opts,
            &mut out,
        )
        .unwrap();
        assert!(sum.statements > 90, "{sum:?}");
        assert_eq!(
            sum.differ,
            0,
            "extended={extended}:\n{}",
            String::from_utf8_lossy(&out)
        );
        if extended {
            continue;
        }
        drop((a, b));
        let check = ["-q", "-f", "fk_partitions_check.sql"];
        let want = stock.psql(&check);
        assert!(want.contains("violates foreign key constraint"), "{want}");
        stock_on_our_folder(&bin, &mut ours);
        let got = ours.psql(&check);
        assert!(
            want == got,
            "fk_partitions_check.sql: {}",
            first_diff(&want, &got)
        );
    }
}

/// `sql/from_items.sql` (P1-146: TABLESAMPLE, JOIN USING aliases, fields
/// of composite SQL-function parameters, LATERAL functions inside a JOIN).
#[test]
fn from_items() {
    difftest_file("from_items.sql", include_str!("sql/from_items.sql"), 50);
}

/// P1-147: cumulative statistics (`sql/pgstat.sql`): table, index and
/// function counters after a scripted workload with savepoints, TRUNCATE,
/// VACUUM and ANALYZE, resets, `pg_stat_activity`; both protocols.
#[test]
fn pgstat() {
    difftest_file("pgstat.sql", include_str!("sql/pgstat.sql"), 60);
}

/// P1-253: pg_stat_io vacuum/bulkwrite contexts, pg_stat_lock
/// fastpath_exceeded, catalog row counts (`sql/pgstat_io.sql`).
#[test]
fn pgstat_io() {
    difftest_file("pgstat_io.sql", include_str!("sql/pgstat_io.sql"), 15);
}

/// P1-151: small features (subscripts, width_bucket, advisory locks, visibility,
/// amutils, WITH TIES, SQL record functions, SRFs in GROUP BY, misc functions).
#[test]
fn small_features_109() {
    difftest_file(
        "small_features_109.sql",
        include_str!("sql/small_features_109.sql"),
        40,
    );
}

/// `sql/objaddr_kinds.sql` (P1-162: pg_get_object_address for every object
/// kind, identify/describe of missing objects, pg_get_acl); both protocols.
#[test]
fn objaddr_kinds() {
    difftest_file(
        "objaddr_kinds.sql",
        include_str!("sql/objaddr_kinds.sql"),
        70,
    );
}

/// `sql/agg_gaps.sql` (P1-150: regr/corr aggregates, transition and final
/// functions in any language, polymorphic and variadic aggregates, CREATE
/// [OR REPLACE] AGGREGATE checks, moving aggregates, RANGE offsets of
/// session-dependent types); both protocols.
#[test]
fn agg_gaps() {
    difftest_file("agg_gaps.sql", include_str!("sql/agg_gaps.sql"), 70);
}

/// `sql/agg_window_plans.sql` (P1-153: MIN/MAX InitPlans over an index,
/// WindowAgg run conditions, quals pushed into window subqueries, window
/// sort keys); results and plans, both protocols.
#[test]
fn agg_window_plans() {
    difftest_file(
        "agg_window_plans.sql",
        include_str!("sql/agg_window_plans.sql"),
        60,
    );
}

/// `sql/qfuzz_plans.sql` (P1-330: fuzzer-found planner errors: window
/// functions const-folded away, LATERAL references to a partitioned
/// table's pushed-qual column, Gather Merge sorted on an aggregate).
#[test]
fn qfuzz_plans() {
    difftest_file("qfuzz_plans.sql", include_str!("sql/qfuzz_plans.sql"), 25);
}

/// `sql/small_plans2.sql` (P1-301: sorted grouping order of a subquery,
/// join-alias GROUP BY deparse, MIN/MAX costs, parallel UNION ALL
/// aggregation, ICU ANALYZE, var = var estimates, COLLATE sort keys,
/// GROUPING() InitPlans); results and plans, both protocols.
#[test]
fn small_plans2() {
    difftest_file("small_plans2.sql", include_str!("sql/small_plans2.sql"), 40);
}

/// `sql/incremental_sort.sql` (P1-154: Incremental Sort over sorted
/// subqueries, index prefixes and window orders; bounded sorts, rescans,
/// EXPLAIN ANALYZE group info); results and plans, both protocols.
#[test]
fn incremental_sort() {
    difftest_file(
        "incremental_sort.sql",
        include_str!("sql/incremental_sort.sql"),
        40,
    );
}

/// `sql/dummy_rels.sql` (P1-161: provably empty scans, joins and set
/// operations, NOT NULL columns in constant folding, constraint
/// exclusion); results and plans, both protocols.
#[test]
fn dummy_rels() {
    difftest_file("dummy_rels.sql", include_str!("sql/dummy_rels.sql"), 75);
}

/// The pg_aggregate, pg_proc and pg_depend rows of `sql/agg_gaps.sql`'s
/// CREATE AGGREGATEs, read back by stock from our folder, equal stock's own.
#[test]
fn agg_gaps_rows() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, mut ours) = both(&bin);
    std::thread::scope(|s| {
        s.spawn(|| stock.psql(&["-f", "agg_gaps.sql"]));
        s.spawn(|| ours.psql(&["-f", "agg_gaps.sql"]));
    });
    stock_on_our_folder(&bin, &mut ours);
    let q = [
        "-c",
        "set enable_indexscan = off",
        "-c",
        "select a.aggfnoid::regprocedure, a.aggkind, a.aggnumdirectargs, a.aggtransfn, \
         a.aggfinalfn, a.aggcombinefn, a.aggserialfn, a.aggdeserialfn, a.aggmtransfn, \
         a.aggminvtransfn, a.aggmfinalfn, a.aggfinalextra, a.aggmfinalextra, \
         a.aggfinalmodify, a.aggmfinalmodify, a.aggsortop, a.aggtranstype::regtype, \
         a.aggtransspace, a.aggmtranstype::regtype, a.aggmtransspace, a.agginitval, \
         a.aggminitval, p.prorettype::regtype, p.provariadic::regtype, p.prokind, \
         p.proargtypes::regtype[], p.proallargtypes::regtype[], p.proargmodes, \
         p.proargnames, p.proparallel, p.prosrc \
         from pg_aggregate a join pg_proc p on p.oid = a.aggfnoid \
         where a.aggfnoid >= 16384 order by a.aggfnoid::regprocedure::text",
        "-c",
        "select pg_describe_object(classid, objid, objsubid) o, \
         pg_describe_object(refclassid, refobjid, refobjsubid) r, deptype \
         from pg_depend d join pg_aggregate a on d.objid = a.aggfnoid \
         where classid = 1255 and objid >= 16384 order by 1, 2, 3",
    ];
    let (a, b) = (stock.psql(&q), ours.psql(&q));
    // Stock on our folder warns that it reads TOAST through its index.
    let b: String = b
        .lines()
        .filter(|l| !l.starts_with("WARNING:"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(a.contains("log_agg") && a.contains("my_pdisc"), "{a}");
    assert!(a == b, "{}", first_diff(&a, &b));
}

/// `sql/transforms.sql` (P1-163: pg_transform, CREATE/DROP TRANSFORM,
/// CREATE FUNCTION ... TRANSFORM FOR TYPE); both protocols.
#[test]
fn transforms() {
    difftest_file("transforms.sql", include_str!("sql/transforms.sql"), 70);
}

/// `sql/near_pass_126.sql` (P1-164: small fixes from the near-pass sweep);
/// both protocols.
#[test]
fn near_pass_126() {
    difftest_file(
        "near_pass_126.sql",
        include_str!("sql/near_pass_126.sql"),
        5,
    );
}

/// `sql/near_pass_138.sql` (P1-175: unsafe enum literal position, COPY DML
/// RETURNING row order, composite NullTest deparse, range_agg and
/// comparison over user-defined range types); both protocols.
#[test]
fn near_pass_138() {
    difftest_file(
        "near_pass_138.sql",
        include_str!("sql/near_pass_138.sql"),
        15,
    );
}

/// `sql/near_pass_154.sql` (P1-190: function SET clauses at call time, bad
/// text search config in function SET, pg_locks virtualxid, own query_id,
/// ALTER TYPE under a domain CHECK, set-returning operators); both protocols.
#[test]
fn near_pass_154() {
    difftest_file(
        "near_pass_154.sql",
        include_str!("sql/near_pass_154.sql"),
        15,
    );
}

/// `sql/near_pass_159.sql` (P1-193: arbiter inference over a simplified
/// COALESCE, EXISTS subplans for their first row, ProjectSet references,
/// constant ORDER BY keys, VIRTUAL NOT NULL on rewrite and on an empty
/// nullable side, constant function calls in FROM); both protocols.
#[test]
fn near_pass_159() {
    difftest_file(
        "near_pass_159.sql",
        include_str!("sql/near_pass_159.sql"),
        30,
    );
}

/// `sql/near_pass_159b.sql` (P1-194: partition whole-row Var deparsed with its
/// cast, JSON_VALUE in a CHECK without extra parentheses, mutable jsonpath
/// datetime methods in an index, closing a cursor being set up); both protocols.
#[test]
fn near_pass_159b() {
    difftest_file(
        "near_pass_159b.sql",
        include_str!("sql/near_pass_159b.sql"),
        15,
    );
}

/// `sql/near_pass_167.sql` (P1-200: trivial subquery scan over a subquery
/// with resjunk columns, index-only scan index expressions parenthesized,
/// final projection Result over a Sort, no projection under another);
/// both protocols.
#[test]
fn near_pass_167() {
    difftest_file(
        "near_pass_167.sql",
        include_str!("sql/near_pass_167.sql"),
        25,
    );
}

/// `sql/near_pass_167b.sql` (P1-201: user-defined text-I/O base types without
/// RECEIVE/SEND, FK lock in a read-only transaction, ALTER CONSTRAINT changing
/// enforceability and deferrability, COPY SET_NULL into a NOT NULL domain,
/// JSON_TABLE deparse, PASSING string-category types, child-to-parent cast);
/// both protocols.
#[test]
fn near_pass_167b() {
    difftest_file(
        "near_pass_167b.sql",
        include_str!("sql/near_pass_167b.sql"),
        25,
    );
}

/// P2-66: COPY FREEZE's eligibility errors and results are stock's, and
/// the frozen tuples and visibility map bits (`pg_visibility`,
/// `pageinspect`) are stock's after our server crashes and stock replays
/// our WAL.
#[test]
fn copy_freeze() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (mut stock, mut ours) = both(&bin);
    let mut outs = Vec::new();
    for (s, is_stock) in [(&mut stock, true), (&mut ours, false)] {
        let csv = s.dir.join("cf66.csv");
        let rows: String = (1..=2000)
            .map(|i| format!("{i},{}\n", "x".repeat(100)))
            .collect();
        std::fs::write(&csv, rows).unwrap();
        let v = format!("csv={}", csv.display());
        let out = s.psql(&["-a", "-v", &v, "-f", "copy_freeze.sql"]);
        assert!(
            out.contains("cannot perform COPY FREEZE because of prior"),
            "{out}"
        );
        outs.push(out);
        if !is_stock {
            // crash: nothing but the WAL has these pages
            let mut c = s.child.take().unwrap();
            c.kill().unwrap();
            c.wait().unwrap();
        }
    }
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
    start_stock_on(&bin, &ours);
    let mut check = vec![
        "-c".to_string(),
        "create extension pg_visibility".into(),
        "-c".into(),
        "create extension pageinspect".into(),
    ];
    for t in ["cf66", "cf66b"] {
        for q in [
            format!(
                "select '{t}', s.*, (select count(*) from pg_check_frozen('{t}')) \
                 from pg_visibility_map_summary('{t}') s"
            ),
            // (the pages bulk extension left unused past the end differ
            // even for plain COPY)
            format!(
                "select m.* from pg_visibility_map('{t}') m where blkno < \
                 (select max((ctid::text::point)[0]) from {t}) order by 1"
            ),
            format!(
                "select count(*) filter (where t_infomask & 768 = 768), count(*) \
                 from generate_series(0, (pg_relation_size('{t}') / 8192)::int - 1) b, \
                 heap_page_items(get_raw_page('{t}', b))"
            ),
            format!(
                "select count(*) filter (where flags & 4 = 4) from generate_series(0, \
                 (pg_relation_size('{t}') / 8192)::int - 1) b, page_header(get_raw_page('{t}', b))"
            ),
            format!("select count(*) from {t}"),
            format!(
                "select b, count(*), min(lp), max(lp) from generate_series(0, \
                 (pg_relation_size('{t}') / 8192)::int - 1) b, \
                 heap_page_items(get_raw_page('{t}', b)) group by b order by b"
            ),
        ] {
            check.push("-c".into());
            check.push(q);
        }
    }
    let check: Vec<&str> = check.iter().map(String::as_str).collect();
    let (want, got) = (stock.psql(&check), ours.psql(&check));
    assert!(!want.contains("ERROR") && want.contains("cf66b"), "{want}");
    assert!(want == got, "{}", first_diff(&want, &got));
}

/// P1-342: with another session's snapshot held, on-access pruning sets a
/// temporary table's VM bits (its horizon is only ours) and
/// `pg_check_visible` checks them against that same horizon, as stock;
/// a plain table's bits stay unset.
#[test]
fn visibility_with_snapshot_held() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let sql = "create extension pg_visibility;\n".to_string()
        + &["t", "p"]
            .map(|t| {
                let temp = if t == "t" { "temp" } else { "" };
                format!(
                    "create {temp} table {t}(a int, b text) \
                     with (fillfactor = 90, autovacuum_enabled = off);\n\
                     insert into {t} select g, repeat('x', 99) from generate_series(1, 500) g;\n\
                     update {t} set b = b where a % 20 = 0;\n\
                     select count(*) from {t};\n\
                     select pg_visibility_map_summary('{t}');\n\
                     select count(*) from pg_check_visible('{t}');\n"
                )
            })
            .concat();
    let outs = [&stock, &ours].map(|s| {
        let (mut w, mut r) = s.connect();
        until_ready(&mut r);
        F::Query("begin isolation level repeatable read; select 1".into())
            .write(&mut w)
            .unwrap();
        until_ready(&mut r);
        psql_sql(s, "vis342.sql", &sql)
    });
    assert!(outs[0].contains(" (9,0)\n"), "{}", outs[0]);
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// P2-69: a snapshot held in another database holds back only the shared
/// catalogs' horizon (on-access pruning sets a plain table's VM bits,
/// VACUUM removes dead rows of plain tables and catalogs, not of a shared
/// catalog); one held in the same database holds back all of them. What
/// VACUUM left is counted by pgstattuple (we print no VACUUM VERBOSE).
#[test]
fn horizons_per_database() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = both(&bin);
    let vacuum = |r: &str| {
        format!("vacuum {r};\nselect tuple_count > 0, dead_tuple_count from pgstattuple('{r}');\n")
    };
    let script = |t: &str| {
        format!(
            "create table {t}(a int, b text) with (fillfactor = 90, autovacuum_enabled = off);\n\
             insert into {t} select g, repeat('x', 99) from generate_series(1, 500) g;\n\
             update {t} set b = b where a % 20 = 0;\n\
             select count(*) from {t};\n\
             select pg_visibility_map_summary('{t}');\n\
             select count(*) from pg_check_visible('{t}');\n\
             create table {t}v(a int) with (autovacuum_enabled = off);\n\
             insert into {t}v select generate_series(1, 100);\n\
             delete from {t}v where a % 2 = 0;\n"
        ) + &vacuum(&format!("{t}v"))
            + &format!(
                "comment on table {t} is 'a';\n\
                 comment on table {t} is 'b';\n\
                 comment on table {t} is null;\n"
            )
            + &vacuum("pg_description")
            + "comment on database other is 'a';\n\
               comment on database other is 'b';\n\
               comment on database other is null;\n"
            + &vacuum("pg_shdescription")
    };
    let outs = [&stock, &ours].map(|s| {
        let setup = "create extension pg_visibility;\ncreate extension pgstattuple;\n\
                     create database other;\n";
        psql_sql(s, "hz69a.sql", setup);
        let mut out = String::new();
        for (db, t) in [("other", "o"), ("postgres", "s")] {
            let (mut w, mut r) = s.connect_to(db);
            until_ready(&mut r);
            F::Query("begin isolation level repeatable read; select 1".into())
                .write(&mut w)
                .unwrap();
            until_ready(&mut r);
            out += &psql_sql(s, "hz69.sql", &script(t));
            drop(w);
        }
        out
    });
    assert!(outs[0].contains(" (9,0)\n"), "{}", outs[0]);
    assert!(outs[0] == outs[1], "{}", first_diff(&outs[0], &outs[1]));
}

/// `sql/sweep_145.sql` (P1-179: generic ALTER FUNCTION/AGGREGATE checks,
/// COPY FREEZE after a subtransaction TRUNCATE, whole-row CHECK names,
/// composite domains in SQL functions, hard CHECK errors in
/// pg_input_error_info); both protocols.
#[test]
fn sweep_145() {
    difftest_file("sweep_145.sql", include_str!("sql/sweep_145.sql"), 15);
}

/// P1-165: ALTER COLUMN TYPE under a view over a composite-returning
/// function (wrong type / dropped column errors) and under statistics.
#[test]
fn datum_panics() {
    difftest_file("datum_panics.sql", include_str!("sql/datum_panics.sql"), 30);
}

/// P1-166: `%TYPE` function types, `rel.col` functional notation, ALTER
/// TABLE ADD CONSTRAINT / ATTACH PARTITION on partitioned relations.
#[test]
fn pcttype_partalter() {
    difftest_file(
        "pcttype_partalter.sql",
        include_str!("sql/pcttype_partalter.sql"),
        30,
    );
}

/// `sql/subquery_stats.sql` (P1-159: column statistics and widths through
/// subqueries and CTEs; DISTINCT / GROUP BY keys unique; set operations
/// and grouping sets punt; set operation inputs' group estimates);
/// plans with costs, both protocols.
#[test]
fn subquery_stats() {
    difftest_file(
        "subquery_stats.sql",
        include_str!("sql/subquery_stats.sql"),
        40,
    );
}

/// `sql/join_removal.sql` (P1-176: left joins to a relation distinct for
/// the join quals and read nowhere else are removed; semi joins to one are
/// inner joins).
#[test]
fn join_removal() {
    difftest_file("join_removal.sql", include_str!("sql/join_removal.sql"), 20);
}

/// `sql/result_rtes.sql` (P1-268: FROM-less subqueries, single-row VALUES
/// and constant functions in FROM are RESULT entries, removed where their
/// one row changes nothing; their PlaceHolderVars move to what stays).
#[test]
fn result_rtes() {
    difftest_file("result_rtes.sql", include_str!("sql/result_rtes.sql"), 30);
}

/// `sql/join_tlist.sql` (P1-290: a join's output columns by attr_needed,
/// EC join filter operand order,
/// presorted subquery merge keys, ANY-SubPlan strictness).
#[test]
fn join_tlist() {
    difftest_file("join_tlist.sql", include_str!("sql/join_tlist.sql"), 20);
}

/// `sql/lateral_partial.sql` (P1-295: a join forms while a LATERAL item
/// still needs a relation outside it, joined later as the outer side).
#[test]
fn lateral_partial() {
    difftest_file(
        "lateral_partial.sql",
        include_str!("sql/lateral_partial.sql"),
        30,
    );
}

/// `sql/lateral_phv_param.sql` (P1-315: a table computing lateral
/// PlaceHolderVars gets parameterized paths, partitioned and
/// partitionwise too).
#[test]
fn lateral_phv_param() {
    difftest_file(
        "lateral_phv_param.sql",
        include_str!("sql/lateral_phv_param.sql"),
        30,
    );
}

/// `sql/lateral_join_phv.sql` (P1-333: lateral PlaceHolderVars evaluated
/// at joins, parameterized join rels inside LATERAL problems and child
/// joins).
#[test]
fn lateral_join_phv() {
    difftest_file(
        "lateral_join_phv.sql",
        include_str!("sql/lateral_join_phv.sql"),
        30,
    );
}

/// `sql/join_pullup_345.sql` (P1-345: EXISTS over GROUP BY, RESULT rtes
/// over LEFT joins, top-level 'nullable expr = constant', LATERAL WHERE
/// over a nullable rel, parameterized sub-partitioned Appends).
#[test]
fn join_pullup_345() {
    difftest_file(
        "join_pullup_345.sql",
        include_str!("sql/join_pullup_345.sql"),
        30,
    );
}

/// `sql/join_347.sql` (P1-347: index-made EC join clauses keep the indexed
/// member first, partitionwise Merge Append keys over PlaceHolderVars,
/// loop parameters that read a lower loop's parameter).
#[test]
fn join_347() {
    difftest_file("join_347.sql", include_str!("sql/join_347.sql"), 30);
}

/// `sql/join_348.sql` (P1-348: LATERAL subquery pull-up with PlaceHolderVars:
/// sort keys over PHVs computed below, lateral whole-row join references,
/// lateral references to join PHVs).
#[test]
fn join_348() {
    difftest_file("join_348.sql", include_str!("sql/join_348.sql"), 12);
}

/// `sql/join_349.sql` (P1-349: merge keys in the ORDER BY's direction, dummy rels' rows, VALUES columns' distinct values, PHVs in sublinks preprocessed first, LATERAL UNION ALL leaves pulled up, their members' join clauses).
/// P1-349b: LEFT join ON clauses moved into LATERAL inner joins, join PHVs
/// in hash clauses and join order restrictions, parallel semi joins.
#[test]
fn join_349() {
    difftest_file("join_349.sql", include_str!("sql/join_349.sql"), 5);
}

/// `sql/collapse_limit.sql` (P1-316: join_collapse_limit and
/// from_collapse_limit keep sub-joinlists, planned as sub-problems).
#[test]
fn collapse_limit() {
    difftest_file(
        "collapse_limit.sql",
        include_str!("sql/collapse_limit.sql"),
        30,
    );
}

/// `sql/join_search.sql` (P1-338: the join search over 10 to 33 items:
/// exhaustive below geqo_threshold, a beam search past it); and planning
/// a 12-table star stays quick (it once took seconds).
#[test]
fn join_search() {
    let text = include_str!("sql/join_search.sql");
    difftest_file("join_search.sql", text, 20);
    let Some(bin) = bindir() else {
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    let mut s = difftest::Session::connect(config(&ours)).unwrap();
    let setup = text.split("-- end setup").next().unwrap();
    assert!(s.run(setup, None, false, false).lost.is_none());
    let fr: Vec<String> = (1..12).map(|i| format!("js_d{i}")).collect();
    let quals: Vec<String> = (1..12).map(|i| format!("js_f.k{i} = js_d{i}.id")).collect();
    let q = format!(
        "explain select count(*) from js_f, {} where {}",
        fr.join(", "),
        quals.join(" and ")
    );
    let t = Instant::now();
    assert!(s.run(&q, None, false, false).lost.is_none());
    let took = t.elapsed();
    // 2 s flaked on a loaded machine; the unfixed search took far longer
    assert!(took < Duration::from_secs(6), "planning took {took:?}");
}

/// `sql/param_join.sql` (P1-308: parameterized join paths: a LEFT join's
/// nullable side or a star schema's fact table joined under a nested loop
/// as a join needing the outer side's rows).
#[test]
fn param_join() {
    difftest_file("param_join.sql", include_str!("sql/param_join.sql"), 20);
}

/// `sql/join_leftovers.sql` (P1-312: gating Result for variable-free quals
/// of a nested join problem, foreign key join selectivity, outer join
/// commuting, GROUP BY () without aggregates, semi join unique-ification).
#[test]
fn join_leftovers() {
    difftest_file(
        "join_leftovers.sql",
        include_str!("sql/join_leftovers.sql"),
        20,
    );
}

/// `sql/modify_row_layout.sql` (P1-296: UPDATE/DELETE junk columns in
/// stock's order, read by the executor where the planner put them; join
/// output columns in the join relation's order).
#[test]
fn modify_row_layout() {
    difftest_file(
        "modify_row_layout.sql",
        include_str!("sql/modify_row_layout.sql"),
        15,
    );
}

/// `sql/self_join_elim.sql` (P1-233: an inner self-join on a unique key is
/// one scan; not across outer joins, differing row marks, the result
/// relation or TABLESAMPLE).
#[test]
fn self_join_elim() {
    difftest_file(
        "self_join_elim.sql",
        include_str!("sql/self_join_elim.sql"),
        40,
    );
}

/// `sql/join_wholerow_scoping.sql` (P1-220: whole-row references are NULL
/// above the outer join that null-extends them; UPDATE FROM / DELETE USING
/// items can't see the target; FOR UPDATE of a join alias).
#[test]
fn join_wholerow_scoping() {
    difftest_file(
        "join_wholerow_scoping.sql",
        include_str!("sql/join_wholerow_scoping.sql"),
        30,
    );
}

/// `sql/planner_costs.sql` (P1-169: innerrel_is_unique for unique indexes
/// and DISTINCT / GROUP BY / UNION / aggregate subqueries, "Inner Unique"
/// and the first-match join costs; mergejoinscansel); plans with costs,
/// both protocols.
#[test]
fn planner_costs() {
    difftest_file(
        "planner_costs.sql",
        include_str!("sql/planner_costs.sql"),
        40,
    );
}

/// `sql/planner_sweep.sql` (P1-232: expression index statistics in
/// selectivity, with the privilege and leakproof checks; P1-235: window
/// and LIMIT join plans, volatile and partial DISTINCT); plans with
/// costs, both protocols.
#[test]
fn planner_sweep() {
    difftest_file(
        "planner_sweep.sql",
        include_str!("sql/planner_sweep.sql"),
        20,
    );
}

/// `sql/parallel_plans.sql` (P1-224: Gather / Gather Merge over a parallel
/// seq scan, partial aggregation, debug_parallel_query); plans and
/// results, both protocols.
#[test]
fn parallel_plans() {
    difftest_file(
        "parallel_plans.sql",
        include_str!("sql/parallel_plans.sql"),
        40,
    );
}

/// `sql/parallel_hash.sql` (P1-284: hash join batch counts in EXPLAIN
/// ANALYZE, private and Parallel Hash; SubPlans of hash keys under the
/// Hash; select_parallel plan shapes); plans and results, both protocols.
#[test]
fn parallel_hash() {
    difftest_file(
        "parallel_hash.sql",
        include_str!("sql/parallel_hash.sql"),
        40,
    );
}

/// `sql/parallel_workers.sql` (P4-6: Gather and Gather Merge start worker
/// threads sharing the parallel seq scans' blocks: same rows, Workers
/// Launched and per-worker loops, LIMIT, worker errors and notices with
/// `CONTEXT: parallel worker`, debug_parallel_query, max_parallel_workers);
/// both protocols.
#[test]
fn parallel_workers() {
    difftest_file(
        "parallel_workers.sql",
        include_str!("sql/parallel_workers.sql"),
        40,
    );
}

/// P4-6: sessions running parallel plans at once (seq, index and bitmap
/// heap scans, Parallel Append, Parallel Hash incl. spilling right/full
/// joins; more workers wanted than
/// max_parallel_workers allows) each get the rows the plan gives without
/// workers.
#[test]
fn parallel_workers_concurrent() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let ours = Server::start(&bin, false, next_tag());
    let mut s = difftest::Session::connect(config(&ours)).unwrap();
    for sql in [
        "create table cbig as select g as a, g % 100 as b from generate_series(1, 60000) g",
        "alter table cbig set (parallel_workers = 3)",
        "create index cbig_a on cbig (a)",
        "create index cbig_b on cbig (b)",
        "create table cpart (a int, b int) partition by range (a)",
        "create table cpart1 partition of cpart for values from (0) to (20000)",
        "create table cpart2 partition of cpart for values from (20000) to (60001)",
        "insert into cpart select * from cbig",
        "vacuum analyze cbig, cpart",
    ] {
        let o = s.run(sql, None, false, false);
        assert!(o.lost.is_none(), "{sql}: {o:?}");
    }
    let spill = "set work_mem = '64kB'; set hash_mem_multiplier = 1; \
                 set enable_mergejoin = off; set enable_nestloop = off;";
    let queries: [(&str, &str); 7] = [
        ("", "select count(*), sum(b) from cbig where b < 50"),
        (
            "set enable_seqscan = off; set enable_bitmapscan = off;",
            "select count(*), sum(b) from cbig where a < 40000",
        ),
        (
            "set enable_seqscan = off; set enable_indexscan = off;",
            "select count(*), sum(a) from cbig where b between 10 and 30",
        ),
        ("", "select count(*), sum(a) from cpart where b < 70"),
        (
            "",
            "select count(*), sum(r.b) from cbig r join cbig t using (a) where t.b < 90",
        ),
        (
            spill,
            "select count(*), sum(r.a), sum(t.a), count(r.a), count(t.a) \
             from cbig r full join (select * from cbig where b < 60) t on r.a = t.b * 700",
        ),
        (
            spill,
            "select count(*), sum(r.a), sum(t.a) \
             from cbig r full join (select * from cbig where b < 25) t on r.a = t.a * 2 + t.b",
        ),
    ];
    let render = |s: &mut difftest::Session, sql: &str| {
        let o = s.run(sql, None, false, false);
        difftest::diff::render(&o, false, &Default::default())
    };
    let want: Vec<_> = (queries.iter())
        .map(|(set, q)| {
            s.run(
                &format!("set max_parallel_workers_per_gather = 0; {set}"),
                None,
                false,
                false,
            );
            let r = render(&mut s, q);
            s.run("reset all", None, false, false);
            r
        })
        .collect();
    let par = "set parallel_setup_cost = 0; set parallel_tuple_cost = 0; \
               set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0;";
    for (set, q) in &queries {
        s.run(&format!("{par} {set}"), None, false, false);
        let plan = render(&mut s, &format!("explain (costs off) {q}")).join("\n");
        assert!(plan.contains("Gather"), "{q}: {plan}");
        if *set == spill {
            // workers share the spilled Parallel Hash
            let a = "explain (analyze, costs off, timing off, summary off, buffers off)";
            let plan = render(&mut s, &format!("{a} {q}")).join("\n");
            assert!(
                plan.contains("Parallel Hash Right Join")
                    || plan.contains("Parallel Hash Full Join"),
                "{q}: {plan}"
            );
            assert!(!plan.contains("Workers Launched: 0"), "{q}: {plan}");
            assert!(!plan.contains("Batches: 1 "), "{q}: {plan}");
        }
        s.run("reset all", None, false, false);
    }
    std::thread::scope(|sc| {
        for t in 0..6 {
            let (ours, want, queries) = (&ours, &want, &queries);
            sc.spawn(move || {
                let mut s = difftest::Session::connect(config(ours)).unwrap();
                s.run(par, None, false, false);
                for round in 0..4 {
                    for k in 0..queries.len() {
                        let i = (k + t + round) % queries.len();
                        let (set, q) = queries[i];
                        let reset = "reset enable_seqscan; reset enable_indexscan; \
                                     reset enable_bitmapscan; reset work_mem; \
                                     reset hash_mem_multiplier; reset enable_mergejoin; \
                                     reset enable_nestloop;";
                        s.run(&format!("{reset} {set}"), None, false, false);
                        assert_eq!(render(&mut s, q), want[i], "session {t}: {q}");
                    }
                }
            });
        }
    });
}

/// `sql/work_mem_spill.sql` (P2-57: sorts and hash joins past work_mem
/// spill to temporary files: same rows and order, EXPLAIN ANALYZE sort
/// methods and batch counts, temp_file_limit, no files left behind);
/// both protocols.
#[test]
fn work_mem_spill() {
    difftest_file(
        "work_mem_spill.sql",
        include_str!("sql/work_mem_spill.sql"),
        30,
    );
}

/// `sql/hash_skew.sql` (P2-71: a hash join in batches keeps the outer
/// key's most common values' inner rows in skew buckets: row order and
/// EXPLAIN ANALYZE, in memory and spilled); both protocols.
#[test]
fn hash_skew() {
    difftest_file("hash_skew.sql", include_str!("sql/hash_skew.sql"), 20);
}

/// `sql/work_mem_spill_store.sql` (P2-57: tuplestores and hash aggregates
/// past work_mem spill: Material, CTEs, windows, recursive CTEs, scroll
/// cursors, hashed grouping; EXPLAIN ANALYZE storage and batch lines);
/// both protocols.
#[test]
fn work_mem_spill_store() {
    difftest_file(
        "work_mem_spill_store.sql",
        include_str!("sql/work_mem_spill_store.sql"),
        20,
    );
}

/// `sql/work_mem_spill_more.sql` (P2-57: scroll and WITH HOLD cursor
/// stores, function scans, lazily read window partitions, sorts inside
/// aggregates and incremental sorts past work_mem); both protocols.
#[test]
fn work_mem_spill_more() {
    difftest_file(
        "work_mem_spill_more.sql",
        include_str!("sql/work_mem_spill_more.sql"),
        10,
    );
}

/// `sql/agg_partial.sql` (P1-267: Finalize Agg combining partial states,
/// shared transition states, count(x) to count(*), useless GROUP BY
/// columns, partitionwise aggregation); plans and results, both protocols.
#[test]
fn agg_partial() {
    difftest_file("agg_partial.sql", include_str!("sql/agg_partial.sql"), 40);
}

/// `sql/agg_eager.sql` (P1-270: eager aggregation below inner, outer,
/// semi and anti joins, parallel; results with it on and off).
#[test]
fn agg_eager() {
    difftest_file("agg_eager.sql", include_str!("sql/agg_eager.sql"), 40);
}

/// `sql/agg_zero_keys.sql` (P1-274: GROUP BY keys all redundant give a
/// sorted Agg with no keys: no row for no input; plain, joined, parallel).
#[test]
fn agg_zero_keys() {
    difftest_file(
        "agg_zero_keys.sql",
        include_str!("sql/agg_zero_keys.sql"),
        40,
    );
}

/// `sql/typmod_exprs.sql` (P1-331: RowDescription typmods of set operations,
/// NULLIF, COALESCE, CASE, GREATEST/LEAST, ARRAY); both protocols.
#[test]
fn typmod_exprs() {
    difftest_file("typmod_exprs.sql", include_str!("sql/typmod_exprs.sql"), 20);
}

/// `sql/setop_plans.sql` (P1-177: quals pushed into set-operation leaves,
/// DISTINCT and grouped subqueries); results and plans, both protocols.
#[test]
fn setop_plans() {
    difftest_file("setop_plans.sql", include_str!("sql/setop_plans.sql"), 20);
}

/// `sql/union_appendrel.sql` (P1-282: UNION ALL subqueries in FROM as
/// appendrels: flattened Appends, member projections and quals,
/// parameterized member paths, Merge Appends); results and plans, both
/// protocols.
#[test]
fn union_appendrel() {
    difftest_file(
        "union_appendrel.sql",
        include_str!("sql/union_appendrel.sql"),
        40,
    );
}

/// `sql/ec_setop_p1279.sql` (P1-279: zero-column set ops, broken
/// cross-type equivalence classes, leaky quals under RLS, UNION ALL leaves
/// under a LIMIT); results and plans, both protocols.
#[test]
fn ec_setop_p1279() {
    difftest_file(
        "ec_setop_p1279.sql",
        include_str!("sql/ec_setop_p1279.sql"),
        40,
    );
}

/// `sql/merge_append.sql` (P1-183: Merge Append, ordered appends of
/// inheritance and partitioned tables, ordered UNION ALL; P1-303: a
/// sub-partition's own ordered Append, windows over ordered Appends,
/// parallel UNION ALL).
#[test]
fn merge_append() {
    difftest_file("merge_append.sql", include_str!("sql/merge_append.sql"), 20);
}

/// `sql/merge_append_wholerow.sql` (P1-387: whole rows of UNION ALL
/// subqueries and inheritance/partitioned parents over Merge Appends whose
/// members sort themselves; SELECT, merge joins, UPDATE/DELETE RETURNING).
#[test]
fn merge_append_wholerow() {
    difftest_file(
        "merge_append_wholerow.sql",
        include_str!("sql/merge_append_wholerow.sql"),
        40,
    );
}

/// `sql/outer_join_wholerow.sql` (P1-388: whole rows of UNION ALL
/// subqueries, partitioned/inheritance parents and kept subqueries on the
/// nullable side of an outer join are NULL, not ROW(NULL, ...)).
#[test]
fn outer_join_wholerow() {
    difftest_file(
        "outer_join_wholerow.sql",
        include_str!("sql/outer_join_wholerow.sql"),
        30,
    );
}

/// P1-168: anycompatiblerange/multirange resolution, defaults of polymorphic
/// parameters, cstring literals, `array_larger` over row arrays.
#[test]
fn poly_ranges() {
    difftest_file("poly_ranges.sql", include_str!("sql/poly_ranges.sql"), 30);
}

/// `sql/group_presorted.sql` (P1-158: grouping and DISTINCT over presorted
/// index scans, sorted subqueries and merge joins; GROUP BY keys reordered
/// to the input's order; keys an equivalence class makes redundant);
/// results and plans, both protocols.
#[test]
fn group_presorted() {
    difftest_file(
        "group_presorted.sql",
        include_str!("sql/group_presorted.sql"),
        40,
    );
}
