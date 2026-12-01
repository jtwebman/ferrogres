//! Two stock 19.0 servers (temp data dirs, unused ports, private socket
//! dirs): `mixed.sql` gives zero diffs in both protocols, and injected
//! differences are reported. Skipped (with a message) when the stock
//! binaries aren't built (`scripts/build-upstream.sh`); `PG_BIN` overrides.

use difftest::client::{Client, Config};
use difftest::{Options, Session, compare, split};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn bin_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("PG_BIN") {
        return Some(p.into());
    }
    let here = env!("CARGO_MANIFEST_DIR");
    let out = Command::new("git")
        .args(["-C", here, "rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    let common = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    let bin = Path::new(here)
        .join(common)
        .parent()?
        .join("build/pg-install/bin");
    bin.join("postgres").exists().then_some(bin)
}

struct Server {
    bin: PathBuf,
    data: PathBuf,
    sock: PathBuf,
    port: u16,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(&self.data)
            .args(["-m", "immediate", "-w", "stop"])
            .output();
        let _ = std::fs::remove_dir_all(&self.data);
        let _ = std::fs::remove_dir_all(&self.sock);
    }
}

fn run(cmd: &mut Command) {
    let out = cmd.output().expect("spawn");
    assert!(
        out.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn start(bin: &Path, name: &str, port: u16, listen: &str) -> Server {
    let id = std::process::id();
    // Unix socket paths must stay short (~104 bytes on macOS).
    let s = Server {
        bin: bin.into(),
        data: std::env::temp_dir().join(format!("difftest-{id}-{name}")),
        sock: PathBuf::from(format!("/tmp/dt-{id}-{name}")),
        port,
    };
    let _ = std::fs::remove_dir_all(&s.data);
    std::fs::create_dir_all(&s.sock).unwrap();
    run(Command::new(bin.join("initdb"))
        .arg("-D")
        .arg(&s.data)
        .args([
            "-U",
            "postgres",
            "--no-instructions",
            "--no-sync",
            "-E",
            "UTF8",
        ])
        .args(["--locale=C"]));
    let opts = format!(
        "-p {port} -k {} -c listen_addresses={listen} -c fsync=off",
        s.sock.display()
    );
    run(Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(&s.data)
        .args(["-w", "-o", &opts, "-l"])
        .arg(s.data.join("log"))
        .arg("start"));
    s
}

fn config(host: String, port: u16) -> Config {
    Config {
        host,
        port,
        user: "postgres".into(),
        dbname: "postgres".into(),
        params: vec![],
        timeout: Some(std::time::Duration::from_secs(30)),
    }
}

const MIXED: &str = include_str!("mixed.sql");

/// Runs `MIXED` on fresh sessions; returns (statements, differ, output).
fn mixed(a: &Config, b: &Config, opts: &Options) -> (usize, usize, String) {
    let mut sa = Session::connect(a.clone()).unwrap();
    let mut sb = Session::connect(b.clone()).unwrap();
    let mut out = Vec::new();
    let s = compare(
        &mut sa,
        &mut sb,
        &split::split(MIXED),
        "mixed.sql",
        opts,
        &mut out,
    )
    .unwrap();
    (s.statements, s.differ, String::from_utf8(out).unwrap())
}

#[test]
fn stock_vs_stock() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)");
        return;
    };
    // Two distinct unused ports: hold both listeners while picking.
    let l: Vec<_> = (0..2)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let ports: Vec<u16> = l.iter().map(|l| l.local_addr().unwrap().port()).collect();
    drop(l);
    let sa = start(&bin, "a", ports[0], "''");
    let sb = start(&bin, "b", ports[1], "127.0.0.1");
    // A over its Unix socket, B over TCP.
    let a = config(sa.sock.display().to_string(), sa.port);
    let b = config("127.0.0.1".into(), sb.port);

    // Same servers, same statements: no diffs, in either protocol.
    let (n, d, out) = mixed(&a, &b, &Options::default());
    assert_eq!(n, 32);
    assert_eq!(d, 0, "{out}");
    let ext = Options {
        extended: true,
        ..Options::default()
    };
    let (_, d, out) = mixed(&a, &b, &ext);
    assert_eq!(d, 0, "{out}");

    // Injected: B's session prints floats with extra_float_digits = 0.
    let mut b0 = b.clone();
    b0.params.push(("extra_float_digits".into(), "0".into()));
    let (_, d, out) = mixed(&a, &b0, &Options::default());
    assert_eq!(d, 1, "{out}");
    assert!(
        out.contains("0.30000000000000004") && out.contains("+ row:"),
        "{out}"
    );

    // Injected: a table only B has, through the CLI.
    let mut c = Client::connect(&b).unwrap();
    let o = c.run(
        "create table only_b (x int); insert into only_b values (7);",
        None,
        false,
        false,
    );
    assert!(o.lost.is_none());
    let mut cli = Command::new(env!("CARGO_BIN_EXE_difftest"))
        .arg("--a")
        .arg(format!("{}:{}", sa.sock.display(), sa.port))
        .args([
            "--b",
            &format!("127.0.0.1:{}", sb.port),
            "-U",
            "postgres",
            "-d",
            "postgres",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    cli.stdin
        .take()
        .unwrap()
        .write_all(b"select 1;\nselect * from only_b;\n\\echo hi\n")
        .unwrap();
    let out = cli.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("=== -:2 (rows unordered)\n"), "{text}");
    assert!(
        text.contains("relation \\\"only_b\\\" does not exist"),
        "{text}"
    );
    assert!(text.contains("+ row: \"7\""), "{text}");
    assert!(
        text.ends_with("1 psql meta-command lines skipped\n2 statements, 1 differ\n"),
        "{text}"
    );

    // And the CLI on a file with no differences exits 0.
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/mixed.sql");
    let out = Command::new(env!("CARGO_BIN_EXE_difftest"))
        .arg("--a")
        .arg(format!("{}:{}", sa.sock.display(), sa.port))
        .args([
            "--b",
            &format!("127.0.0.1:{}", sb.port),
            "-U",
            "postgres",
            "-d",
            "postgres",
            "--extended",
        ])
        .arg(&file)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(
        text.ends_with(" differ\n") && text.contains(", 0 differ"),
        "{text}"
    );
}
