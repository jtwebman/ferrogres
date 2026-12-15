//! TOAST writes against stock: we insert/update/delete rows with big values
//! (compressible and not, pglz/lz4 columns, EXTENDED/EXTERNAL/MAIN storage)
//! into a table stock made, and stock does the same to an identical table.
//! Stock must read ours back, and the two must agree on every value, its
//! compression method and stored size, and on the TOAST table's chunk data
//! (value by value). Skips when the stock binaries aren't built.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use storage::heapam;
use storage::{Attr, Cluster, Db, Transaction};
use types::Datum;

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

struct Stock {
    bin: PathBuf,
    dir: PathBuf,
    port: String,
}

impl Stock {
    fn init() -> Option<Stock> {
        let bin = bin_dir().or_else(|| {
            eprintln!("skipping: stock binaries not found (scripts/build-upstream.sh or PG_BIN)");
            None
        })?;
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("storage-toastw-{}", std::process::id()));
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
        Some(Stock { bin, dir, port })
    }
    fn start(&self) {
        run(Command::new(self.bin.join("pg_ctl"))
            .args(["start", "-w", "-l"])
            .arg(self.dir.join("server.log"))
            .arg("-o")
            .arg(format!(
                "-p {} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c autovacuum=off",
                self.port
            ))
            .arg("-D")
            .arg(&self.dir));
    }
    fn stop(&self) {
        run(Command::new(self.bin.join("pg_ctl"))
            .args(["stop", "-w", "-m", "fast", "-D"])
            .arg(&self.dir));
    }
    fn psql(&self, q: &str) -> String {
        // From a file: the 4 MB literals don't fit an argument.
        let f = self.dir.with_extension("sql");
        std::fs::write(&f, q).unwrap();
        run(Command::new(self.bin.join("psql"))
            .args(["-X", "-At", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1"])
            .args(["-p", &self.port, "-U", "postgres", "-d", "postgres", "-f"])
            .arg(&f))
    }
}

impl Drop for Stock {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl"))
            .args(["stop", "-w", "-m", "immediate", "-D"])
            .arg(&self.dir)
            .output();
    }
}

/// xorshift hex: incompressible text.
fn noise(seed: u64, n: usize) -> String {
    let mut s = seed | 1;
    let mut out = String::with_capacity(n + 16);
    while out.len() < n {
        s ^= s >> 12;
        s ^= s << 25;
        s ^= s >> 27;
        out.push_str(&format!("{:016x}", s.wrapping_mul(0x2545_F491_4F6C_DD1D)));
    }
    out.truncate(n);
    out
}

/// Text-like, compressible but not trivially so.
fn words(n: usize) -> String {
    (1..)
        .map(|k: u64| format!("{:x} ", k * 2654435761 % 100_003))
        .take(n / 4)
        .collect::<String>()
        .repeat(8)
}

/// (id, a pglz, b lz4, c external, d main, e lz4 default-ish); `None` = NULL.
type Row = (i32, [Option<String>; 5]);

fn rows() -> Vec<Row> {
    let s = |v: String| Some(v);
    vec![
        // compressible everywhere, one incompressible
        (
            1,
            [
                s("abcdefghij".repeat(1000)),
                s("abcdefghij".repeat(1000)),
                s(words(21000)),
                s(words(3000)),
                s(noise(1, 5000)),
            ],
        ),
        // one big incompressible value among small ones
        (
            2,
            [
                s(noise(2, 30000)),
                s("small".into()),
                s("small".into()),
                s("small".into()),
                s("small".into()),
            ],
        ),
        // all big, a NULL in the middle (null bitmap changes the header size)
        (
            3,
            [
                s(words(70000)),
                s(words(70000)),
                None,
                s(words(9000)),
                s(words(60000)),
            ],
        ),
        // a MAIN value that must go out of line only as a last resort
        (
            4,
            [
                s(noise(4, 3000)),
                s(noise(5, 3000)),
                s(noise(6, 3000)),
                s(noise(7, 12000)),
                s(noise(8, 1500)),
            ],
        ),
        // just over the threshold, compressible
        (5, [s("xy".repeat(1100)), None, None, None, None]),
        // short
        (6, [s("tiny".into()), None, None, None, None]),
        // 4 MB: many chunks
        (
            7,
            [s(words(4_000_000)), None, s(noise(9, 400_000)), None, None],
        ),
    ]
}

fn lit(v: &Option<String>) -> String {
    v.as_ref().map_or("null".into(), |s| format!("'{s}'"))
}

fn insert_sql(table: &str, r: &Row) -> String {
    let cols: Vec<String> = r.1.iter().map(lit).collect();
    format!("insert into {table} values ({}, {})", r.0, cols.join(", "))
}

const SETUP: &str = "(id int, a text, b text, c text, d text, e text);
alter table TT alter a set compression pglz, alter b set compression lz4, \
alter c set storage external, alter d set storage main, alter e set compression lz4";

/// What stock says about a table, to compare: each row's values (hash),
/// methods and sizes, and its TOAST table's values (hash of the chunks).
fn report(s: &Stock, table: &str) -> String {
    let toast = s.psql(&format!(
        "select oid from pg_class where relname = '{table}'"
    ));
    let toast = toast.trim();
    let rows = s.psql(&format!(
        "select id, md5(a), md5(b), md5(c), md5(d), md5(e), length(a), length(b), length(c), length(d), length(e), \
         pg_column_compression(a), pg_column_compression(b), pg_column_compression(c), pg_column_compression(d), pg_column_compression(e), \
         pg_column_size(a), pg_column_size(b), pg_column_size(c), pg_column_size(d), pg_column_size(e) \
         from {table} order by id"
    ));
    let chunks = s.psql(&format!(
        "select md5(string_agg(chunk_data, ''::bytea order by chunk_seq)), count(*), sum(length(chunk_data)) \
         from pg_toast.pg_toast_{toast} group by chunk_id order by 1"
    ));
    format!("{rows}\n--\n{chunks}")
}

#[test]
fn stock_reads_our_toast_writes() {
    // stock links the distro liblz4 (1.10 on Ubuntu) whose compressed sizes differ from the 1.11.1 we reproduce
    if cfg!(target_os = "linux") {
        eprintln!("skipping on Linux: liblz4 version");
        return;
    }
    let Some(s) = Stock::init() else { return };
    s.start();
    s.psql(&format!("create table tt {}", SETUP.replace("TT", "tt")));
    s.psql(&format!("create table rf {}", SETUP.replace("TT", "rf")));
    let info =
        s.psql("select c.oid, c.relfilenode, c.reltoastrelid from pg_class c where relname = 'tt'");
    let ids: Vec<u32> = info.trim().split('|').map(|v| v.parse().unwrap()).collect();
    let tinfo = s.psql(
        "select t.oid, t.relfilenode, t.relname, ix.oid, ix.relfilenode, ix.relname \
         from pg_class c join pg_class t on t.oid = c.reltoastrelid \
         join pg_index i on i.indrelid = t.oid join pg_class ix on ix.oid = i.indexrelid \
         where c.relname = 'tt'",
    );
    let attrs = s.psql(
        "select attname, atttypid, attlen, attbyval, attalign, attstorage, attcompression from pg_attribute \
         where attrelid = 'tt'::regclass and attnum > 0 order by attnum",
    );
    let comp: Vec<u8> = attrs
        .lines()
        .map(|l| l.split('|').nth(6).unwrap().bytes().next().unwrap_or(0))
        .collect();
    let desc: Vec<Attr> = attrs
        .lines()
        .map(|l| {
            let f: Vec<&str> = l.split('|').collect();
            Attr {
                name: f[0].into(),
                typid: f[1].parse().unwrap(),
                len: f[2].parse().unwrap(),
                byval: f[3] == "t",
                align: f[4].as_bytes()[0],
                storage: f[5].as_bytes()[0],
            }
        })
        .collect();
    // Stock's side.
    let all = rows();
    for r in &all {
        s.psql(&insert_sql("rf", r));
    }
    let new_a = words(50000);
    s.psql(&format!("update rf set a = '{new_a}' where id = 2"));
    s.psql("delete from rf where id = 3");
    let db: u32 = s
        .psql("select oid from pg_database where datname = 'postgres'")
        .trim()
        .parse()
        .unwrap();
    s.stop();

    // Ours.
    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let loc = c
        .locator(
            Some(Db {
                oid: db,
                tablespace: 1663,
            }),
            ids[0],
            "tt",
            ids[1],
            0,
        )
        .unwrap();
    let tf: Vec<&str> = tinfo.trim().split('|').collect();
    let at = |i: usize, name: &str, node: &str| {
        let db = Db {
            oid: db,
            tablespace: 1663,
        };
        c.locator(
            Some(db),
            tf[i].parse().unwrap(),
            name,
            node.parse().unwrap(),
            0,
        )
        .unwrap()
    };
    let toast = at(0, tf[2], tf[1]);
    let index = at(3, tf[5], tf[4]);
    let info = storage::toast::ToastInfo {
        toastrelid: tf[0].parse().unwrap(),
        toast,
        toast_name: tf[2].into(),
        tuple_target: None,
        compression: comp.clone(),
        indexes: vec![storage::toast::ToastIndex {
            loc: index,
            name: tf[5].into(),
            ready: true,
            valid: true,
        }],
    };
    let set_toast = |x: &Transaction| x.set_toast(loc, Some(info.clone()));
    let toasts = vec![info.clone()];
    let datum_row = |id: i32, v: &[Option<String>; 5]| -> Vec<Option<Datum>> {
        let mut out = vec![Some(Datum::from_i32(id))];
        out.extend(
            v.iter()
                .map(|s| s.as_ref().map(|s| Datum::from_bytes(s.as_bytes()))),
        );
        out
    };
    let x = Transaction::start(&c);
    set_toast(&x);
    for r in &all {
        heapam::insert(&x, loc, &desc, &datum_row(r.0, &r.1)).unwrap();
    }
    x.commit().unwrap();
    let x = Transaction::start(&c);
    set_toast(&x);
    let snap = x.snapshot();
    let found: Vec<_> = x
        .scan(loc, &snap)
        .unwrap()
        .map(|t| t.unwrap())
        .map(|t| (t.tid, t.deform(&c, &toasts, &desc).unwrap()))
        .collect();
    assert_eq!(found.len(), all.len());
    for (tid, v) in &found {
        let id = v[0].as_ref().unwrap().as_i32();
        if id == 2 {
            let mut v = v.clone();
            v[1] = Some(Datum::from_bytes(new_a.as_bytes()));
            heapam::update(&x, loc, *tid, &desc, &v).unwrap().unwrap();
        } else if id == 3 {
            heapam::delete_toasted(&x, loc, *tid, &desc)
                .unwrap()
                .unwrap();
        }
    }
    x.commit().unwrap();
    c.shutdown().unwrap();
    drop(c);

    s.start();
    let want = report(&s, "rf");
    let got = report(&s, "tt");
    assert!(!want.is_empty() && want.contains("--"));
    if want != got {
        let (w, g): (Vec<&str>, Vec<&str>) = (want.lines().collect(), got.lines().collect());
        for i in 0..w.len().max(g.len()) {
            if w.get(i) != g.get(i) {
                eprintln!(
                    "line {i}:\n  stock: {:?}\n  ours:  {:?}",
                    w.get(i),
                    g.get(i)
                );
            }
        }
        panic!("TOAST contents differ from stock's");
    }
    // Vacuum reads everything stock wrote... and ours.
    s.psql("vacuum tt");
    assert_eq!(
        s.psql("select count(*) from tt where length(a) > 0").trim(),
        "6"
    );
    let log = std::fs::read_to_string(s.dir.join("server.log")).unwrap();
    assert!(!log.contains("not properly shut down"), "{log}");
    s.stop();
    let _ = std::fs::remove_dir_all(&s.dir);
}
