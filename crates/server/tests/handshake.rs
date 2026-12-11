//! Spawns `ferrogres` on a stock-initdb folder and drives it with the
//! `wire` crate. Skipped (with a message) when the stock binaries aren't
//! built (`scripts/build-upstream.sh`); `PG_BIN` overrides their location.

use std::io::{BufReader, Read};
use std::net::TcpStream;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};
use wire::{BackendMessage as B, FrontendMessage as F, Startup, TransactionStatus};

struct Server {
    child: Child,
    dir: PathBuf,
    port: u16,
}

fn bindir() -> Option<PathBuf> {
    if let Ok(b) = std::env::var("PG_BIN") {
        return Some(b.into());
    }
    // build/ lives in the main checkout, shared by all worktrees.
    let here = env!("CARGO_MANIFEST_DIR");
    let out = Command::new("git")
        .args(["-C", here, "rev-parse", "--git-common-dir"])
        .output()
        .ok()?;
    let common = Path::new(here).join(String::from_utf8(out.stdout).ok()?.trim());
    let b = common.parent()?.join("build/pg-install/bin");
    b.join("initdb").exists().then_some(b)
}

impl Server {
    /// `None` (after a message) without the stock binaries.
    fn start(name: &str) -> Option<Server> {
        let Some(bin) = bindir() else {
            eprintln!(
                "skipping: stock Postgres binaries not found (run scripts/build-upstream.sh)"
            );
            return None;
        };
        // Short path: Unix socket paths are limited to ~104 bytes.
        let dir = std::env::temp_dir().join(format!("fg{}{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let st = Command::new(bin.join("initdb"))
            .arg("-D")
            .arg(&dir)
            .args([
                "-U",
                "postgres",
                "-A",
                "trust",
                "--no-instructions",
                "--no-sync",
            ])
            .output()
            .unwrap();
        assert!(
            st.status.success(),
            "initdb: {}",
            String::from_utf8_lossy(&st.stderr)
        );
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = Command::new(env!("CARGO_BIN_EXE_ferrogres"))
            .arg("-D")
            .arg(&dir)
            .args(["-p", &port.to_string(), "-h", "127.0.0.1", "-k"])
            .arg(&dir)
            .args([
                "-c",
                "TimeZone=UTC",
                "-c",
                "ferrogres.allow_classical_crypto=on",
                "--application-name=boot",
            ])
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let s = Server { child, dir, port };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !s.socket().exists() {
            assert!(Instant::now() < deadline, "server did not start");
            std::thread::sleep(Duration::from_millis(20));
        }
        Some(s)
    }
    fn socket(&self) -> PathBuf {
        self.dir.join(format!(".s.PGSQL.{}", self.port))
    }
    fn unix(&self) -> UnixStream {
        UnixStream::connect(self.socket()).unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn b(s: &str) -> Vec<u8> {
    s.into()
}

fn startup(version: u32, params: &[(&str, &str)]) -> Startup {
    Startup::Message {
        version,
        params: params.iter().map(|(k, v)| (b(k), b(v))).collect(),
    }
}

/// Reads messages up to and including ReadyForQuery (or the end).
fn until_ready(r: &mut impl Read) -> Vec<B> {
    let mut v = Vec::new();
    while let Ok(m) = wire::read_backend(r) {
        let done = matches!(m, B::ReadyForQuery(_));
        v.push(m);
        if done {
            break;
        }
    }
    v
}

fn error_code(m: &B) -> Option<&[u8]> {
    match m {
        B::ErrorResponse(f) => f.iter().find(|(c, _)| *c == b'C').map(|(_, v)| &v[..]),
        _ => None,
    }
}

#[test]
fn handshake_query_terminate() {
    let Some(srv) = Server::start("a") else {
        return;
    };
    let mut s = srv.unix();
    let mut r = BufReader::new(s.try_clone().unwrap());

    // SSL is refused, then the client goes on in the clear.
    Startup::SslRequest.write(&mut s).unwrap();
    let mut n = [0];
    r.read_exact(&mut n).unwrap();
    assert_eq!(&n, b"N");

    startup(
        wire::PROTOCOL_3_0,
        &[("user", "postgres"), ("timezone", "Europe/Paris")],
    )
    .write(&mut s)
    .unwrap();
    let msgs = until_ready(&mut r);
    assert_eq!(msgs[0], B::Authentication(wire::Authentication::Ok));
    let status: Vec<(String, String)> = msgs
        .iter()
        .filter_map(|m| match m {
            B::ParameterStatus { name, value } => Some((
                String::from_utf8(name.clone()).unwrap(),
                String::from_utf8(value.clone()).unwrap(),
            )),
            _ => None,
        })
        .collect();
    let want = [
        ("IntervalStyle", "postgres"),
        ("search_path", "\"$user\", public"),
        ("is_superuser", "on"),
        ("standard_conforming_strings", "on"),
        ("session_authorization", "postgres"),
        ("client_encoding", "UTF8"),
        ("server_version", "19.0"),
        ("server_encoding", "UTF8"),
        ("in_hot_standby", "off"),
        ("integer_datetimes", "on"),
        ("TimeZone", "Europe/Paris"),
        ("application_name", "boot"),
        ("default_transaction_read_only", "off"),
        ("scram_iterations", "4096"),
        ("DateStyle", "ISO, MDY"),
    ];
    let want: Vec<(String, String)> = want
        .iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect();
    assert_eq!(status, want);
    let n = msgs.len();
    assert!(matches!(&msgs[n - 2], B::BackendKeyData { key, .. } if key.len() == 4));
    assert_eq!(msgs[n - 1], B::ReadyForQuery(TransactionStatus::Idle));

    F::Query(b("select 1")).write(&mut s).unwrap();
    let msgs = until_ready(&mut r);
    assert_eq!(msgs.len(), 4);
    assert!(matches!(&msgs[0], B::RowDescription(f) if f[0].type_oid == 23));
    assert_eq!(msgs[1], B::DataRow(vec![Some(b("1"))]));
    assert_eq!(msgs[2], B::CommandComplete(b("SELECT 1")));

    F::Query(b(" ; ")).write(&mut s).unwrap();
    assert_eq!(
        until_ready(&mut r),
        [
            B::EmptyQueryResponse,
            B::ReadyForQuery(TransactionStatus::Idle)
        ]
    );

    // Extended protocol: Parse and Bind work, Execute fails (function f(internal) does not exist).
    for m in [
        F::Parse {
            name: vec![],
            query: b("create transform for int language sql (from sql with function f(internal))"),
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
    ] {
        m.write(&mut s).unwrap();
    }
    let msgs = until_ready(&mut r);
    assert_eq!(msgs.len(), 4);
    assert_eq!(msgs[..2], [B::ParseComplete, B::BindComplete]);
    assert_eq!(error_code(&msgs[2]), Some(&b"42883"[..]));

    F::Terminate.write(&mut s).unwrap();
    assert!(matches!(wire::read_backend(&mut r), Err(wire::Error::Eof)));
}

#[test]
fn protocol_3_2_and_shutdown() {
    let Some(mut srv) = Server::start("b") else {
        return;
    };
    let mut s = TcpStream::connect(("127.0.0.1", srv.port)).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    startup(
        wire::protocol(3, 9999),
        &[("user", "postgres"), ("_pq_.foo", "1")],
    )
    .write(&mut s)
    .unwrap();
    let msgs = until_ready(&mut r);
    assert_eq!(
        msgs[0],
        B::NegotiateProtocolVersion {
            newest_minor: wire::PROTOCOL_3_2,
            unrecognized: vec![b("_pq_.foo")],
        }
    );
    let n = msgs.len();
    let B::BackendKeyData { pid, key } = msgs[n - 2].clone() else {
        panic!("{:?}", msgs[n - 2]);
    };
    assert_eq!(key.len(), 32);

    // A cancel connection gets no answer, just closed.
    let mut c = srv.unix();
    Startup::Cancel { pid, key }.write(&mut c).unwrap();
    assert_eq!(c.read(&mut [0]).unwrap(), 0);

    // Unknown role, unknown database (InitPostgres), in that order.
    for (user, db, code) in [
        ("nobody", "nosuch", "28000"),
        ("postgres", "nosuch", "3D000"),
        ("postgres", "template0", "55000"),
    ] {
        let mut c = srv.unix();
        startup(wire::PROTOCOL_3_0, &[("user", user), ("database", db)])
            .write(&mut c)
            .unwrap();
        assert_eq!(
            wire::read_backend(&mut c).unwrap(),
            B::Authentication(wire::Authentication::Ok)
        );
        let m = wire::read_backend(&mut c).unwrap();
        assert_eq!(error_code(&m), Some(code.as_bytes()), "{m:?}");
    }

    // No user name.
    let mut c = srv.unix();
    startup(wire::PROTOCOL_3_0, &[("database", "x")])
        .write(&mut c)
        .unwrap();
    assert_eq!(
        error_code(&wire::read_backend(&mut c).unwrap()),
        Some(&b"28000"[..])
    );

    // SIGINT: idle sessions get a FATAL, the socket file goes away.
    let st = Command::new("kill")
        .args(["-INT", &srv.child.id().to_string()])
        .status()
        .unwrap();
    assert!(st.success());
    let m = wire::read_backend(&mut r).unwrap();
    assert_eq!(error_code(&m), Some(&b"57P01"[..]));
    assert!(srv.child.wait().unwrap().success());
    assert!(!srv.socket().exists());
}
