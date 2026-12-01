//! Compare ferrogres with stock Postgres 19: both run on fresh stock-initdb
//! folders (unused ports, private socket dirs) and get the same psql
//! sessions; the output must match byte for byte.
//!
//! What can't match yet is left out of `sql/session.sql`: statements that
//! need an executor we don't have (CREATE TABLE, ...) give "query execution
//! is not implemented yet" here; [`executor_statements`] checks that they
//! still go through the transaction machinery. In SHOW ALL, paths and ports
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

impl Server {
    /// `tag`: one letter, unique per test.
    fn start(bin: &Path, stock: bool, tag: char) -> Server {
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
            .args(["-U", "postgres", "-A", "trust", "--no-instructions"])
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
                    .args(["-p", &port.to_string(), "-c", "listen_addresses=", "-k"])
                    .arg(&s.dir)
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap(),
            );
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
        s.replace(&dir, &masked)
            .replace(&self.port.to_string(), "PORT_")
            .lines()
            .map(|l| {
                let name = l.split('|').next().unwrap_or("").trim();
                if l.contains('|') && ["num_os_semaphores", "shared_memory_size"].contains(&name) {
                    format!("{name} (masked)\n")
                } else {
                    format!("{l}\n")
                }
            })
            .collect()
    }

    fn connect(&self) -> (UnixStream, BufReader<UnixStream>) {
        let mut s = UnixStream::connect(self.socket()).unwrap();
        let r = BufReader::new(s.try_clone().unwrap());
        Startup::Message {
            version: wire::PROTOCOL_3_0,
            params: vec![(b"user".to_vec(), b"postgres".to_vec())],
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
    let (stock, ours) = std::thread::scope(|s| {
        let st = s.spawn(|| Server::start(&bin, true, 'm'));
        let ou = s.spawn(|| Server::start(&bin, false, 'm'));
        (st.join().unwrap(), ou.join().unwrap())
    });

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
    let srv = Server::start(&bin, false, 'e');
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
    assert_eq!(q("CREATE TABLE t (a int)"), (Some("0A000".into()), Failed));
    assert_eq!(q("SHOW work_mem"), (Some("25P02".into()), Failed));
    assert_eq!(q("ROLLBACK"), (None, Idle));
    assert_eq!(
        q("SET work_mem = '1MB'; CREATE TABLE t (a int)"),
        (Some("0A000".into()), Idle)
    );
    // The failed implicit block took the SET with it.
    F::Query("SHOW work_mem".into()).write(&mut s).unwrap();
    let m = until_ready(&mut r);
    assert!(
        m.contains(&B::DataRow(vec![Some(b"4MB".to_vec())])),
        "{m:?}"
    );
}

/// `sql/catalog.sql` through `difftest`, simple and extended protocol:
/// zero differences.
#[test]
fn catalog_queries() {
    let Some(bin) = bindir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    let (stock, ours) = std::thread::scope(|s| {
        let st = s.spawn(|| Server::start(&bin, true, 'c'));
        let ou = s.spawn(|| Server::start(&bin, false, 'c'));
        (st.join().unwrap(), ou.join().unwrap())
    });
    let config = |s: &Server| difftest::client::Config {
        host: s.dir.display().to_string(),
        port: s.port,
        user: "postgres".into(),
        dbname: "postgres".into(),
        params: vec![],
        timeout: Some(Duration::from_secs(30)),
    };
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
