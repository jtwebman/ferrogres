//! Values a stock server compressed (pglz, lz4) and/or moved to a TOAST
//! table read back plain through `HeapTuple::deform`. Skips when the stock
//! binaries aren't built (`scripts/build-upstream.sh`, or set `PG_BIN`).

use std::path::{Path, PathBuf};
use std::process::Command;
use storage::{Attr, Cluster, Db};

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
    bin.join("initdb").exists().then_some(bin)
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().expect("spawn");
    assert!(
        out.status.success(),
        "{cmd:?} failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// 375 pseudo-random hex words (~3 kB), as the SQL below builds them.
fn block() -> String {
    (1..=375u64)
        .map(|k| format!("{:x}", k * 2654435761 % 4294967296))
        .collect()
}
const BLOCK_SQL: &str = "(select string_agg(to_hex(k * 2654435761 % 4294967296), '') from generate_series(1, 375::bigint) k)";

fn expected() -> [String; 5] {
    let b = block();
    [
        "abcdefghij".repeat(1000),
        "abcdefghij".repeat(1000),
        b.repeat(7),
        b.repeat(20),
        b.repeat(20),
    ]
}

#[test]
fn compressed_and_external_values_read_plain() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock binaries not found");
        return;
    };
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = tmp.join(format!("storage-toast-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    run(Command::new(bin.join("initdb"))
        .args([
            "-U",
            "postgres",
            "--auth=trust",
            "--no-sync",
            "--no-instructions",
            "-D",
        ])
        .arg(&dir));
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    run(Command::new(bin.join("pg_ctl"))
        .args(["start", "-w", "-l"])
        .arg(dir.join("server.log"))
        .arg("-o")
        .arg(format!(
            "-p {port} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c autovacuum=off"
        ))
        .arg("-D")
        .arg(&dir));
    let psql = |q: &str| {
        run(Command::new(bin.join("psql"))
            .args(["-X", "-At", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1"])
            .args(["-p", &port, "-U", "postgres", "-d", "postgres", "-c", q]))
    };
    let setup = [
        "create table tt (id int, a text, b text, c text, d text, e text)".to_string(),
        "alter table tt alter a set compression pglz, alter b set compression lz4, \
         alter c set storage external, alter d set compression pglz, alter e set compression lz4"
            .to_string(),
        format!(
            "insert into tt select g, repeat('abcdefghij', 1000), repeat('abcdefghij', 1000), \
             repeat({BLOCK_SQL}, 7), repeat({BLOCK_SQL}, 20), repeat({BLOCK_SQL}, 20) \
             from generate_series(1, 3) g"
        ),
    ];
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        setup.iter().for_each(|q| _ = psql(q));
        // The point is the storage forms: inline compressed, external plain,
        // external compressed, each with both methods.
        let forms = psql(
            "select pg_column_compression(a), pg_column_compression(b), \
             pg_column_compression(c), pg_column_compression(d), pg_column_compression(e), \
             pg_column_size(a) < 2000, pg_column_size(c) > 8000, pg_column_size(d) < 20000, \
             pg_column_size(e) < 20000 from tt limit 1",
        );
        assert_eq!(forms.trim(), "pglz|lz4||pglz|lz4|t|t|t|t");
        psql("checkpoint");
        psql(
            "select oid || ',' || relfilenode || ',' || reltoastrelid from pg_class where relname = 'tt'",
        )
    }));
    let _ = Command::new(bin.join("pg_ctl"))
        .args(["stop", "-w", "-m", "fast", "-D"])
        .arg(&dir)
        .output();
    let info = result.unwrap();
    let ids: Vec<u32> = info.trim().split(',').map(|s| s.parse().unwrap()).collect();
    assert_ne!(ids[2], 0, "no TOAST table");

    let c = Cluster::open(&dir).unwrap();
    let db = Db {
        oid: 5,
        tablespace: 1663,
    }; // postgres, as initdb creates it
    let a = |name: &str, typid, len, byval| Attr {
        name: name.into(),
        typid,
        len,
        byval,
        align: b'i',
        storage: b'x',
    };
    let mut desc = vec![a("id", 23, 4, true)];
    desc.extend(["a", "b", "c", "d", "e"].map(|n| a(n, 25, -1, false)));
    let loc = c.locator(Some(db), ids[0], "tt", ids[1], 0).unwrap();
    let want = expected();
    let mut n = 0;
    for t in c.scan(loc).unwrap() {
        let v = t.unwrap().deform(&c, &desc).unwrap();
        for (i, w) in want.iter().enumerate() {
            let got = v[i + 1].as_ref().unwrap().as_bytes();
            assert!(
                got == w.as_bytes(),
                "column {} differs ({} vs {} bytes)",
                i + 1,
                got.len(),
                w.len()
            );
        }
        n += 1;
    }
    assert_eq!(n, 3);
    let _ = std::fs::remove_dir_all(&dir);
}
