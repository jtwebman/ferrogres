//! Read a folder made by stock 19.0 `initdb` and compare with what a stock
//! server says about it. Skips (passes with a message) when the stock
//! binaries aren't built: `scripts/build-upstream.sh`, or set `PG_BIN`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use storage::{Attr, Cluster, Db, RelFileLocator, bootstrap};
use types::{Datum, OutputConfig};

const POSTGRES_DB: &str = "postgres";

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

/// What stock said, keyed by query.
struct Stock {
    dir: PathBuf,
    answers: Vec<(&'static str, String)>,
}

impl Stock {
    fn answer(&self, sql: &str) -> Vec<String> {
        let a = &self.answers.iter().find(|a| a.0 == sql).unwrap().1;
        let mut v: Vec<String> = a.lines().map(String::from).collect();
        v.sort();
        v
    }
}

const QUERIES: &[&str] = &[
    "select relname from pg_class",
    "select oid, relname, relnamespace, relkind, relnatts, relfilenode, reltuples, relisshared from pg_class",
    "select attrelid, attname, atttypid, attlen, attnum, attbyval, attalign, attstorage, attnotnull from pg_attribute",
    "select oid, typname, typnamespace, typlen, typbyval, typtype, typalign, typstorage, typelem, typarray, typdefault from pg_type",
    "select oid, nspname, nspowner from pg_namespace",
    "select oid, datname, encoding, datistemplate, datcollate, datctype from pg_database",
    "show data_checksums",
];

/// A user table with deleted, updated, aborted and never-read rows. Nothing
/// reads `t` afterwards, so many of its tuples carry no hint bits and need
/// `pg_xact`; the expected rows are computed in `user_table_matches`.
const SETUP: &[&str] = &[
    "create table t (id int, name text, big int8, n int2)",
    "insert into t select g, case when g % 3 = 0 then null else repeat('x', g % 300) end, g::int8 * 1000000000, case when g % 5 = 0 then null else g end from generate_series(1, 2000) g",
    "delete from t where id % 10 = 1",
    "update t set name = 'updated' where id % 10 = 2",
    "begin; insert into t values (-1, 'aborted', 0, 0); rollback",
    "insert into t values (5000, 'last', null, null)",
];

struct StopServer<'a>(&'a Path, &'a Path);
impl Drop for StopServer<'_> {
    fn drop(&mut self) {
        let _ = Command::new(self.0.join("pg_ctl"))
            .args(["stop", "-w", "-m", "fast", "-D"])
            .arg(self.1)
            .output();
    }
}

/// initdb into a temp dir, ask a stock server our queries, stop it.
fn stock() -> Option<&'static Stock> {
    static S: OnceLock<Option<Stock>> = OnceLock::new();
    S.get_or_init(|| {
        let Some(bin) = bin_dir() else {
            eprintln!(
                "skipping: stock 19.0 binaries not found (scripts/build-upstream.sh or PG_BIN)"
            );
            return None;
        };
        // Clear folders left by earlier runs.
        let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        for e in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with("storage-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let dir = tmp.join(format!("storage-stock-{}", std::process::id()));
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
        let stop = StopServer(&bin, &dir);
        let psql = |q: &str| {
            run(Command::new(bin.join("psql"))
                .args(["-X", "-At", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1"])
                .args(["-p", &port, "-U", "postgres", "-d", POSTGRES_DB, "-c", q]))
        };
        SETUP.iter().for_each(|q| _ = psql(q));
        let mut answers: Vec<_> = QUERIES.iter().map(|&q| (q, psql(q))).collect();
        drop(stop);
        let control = run(Command::new(bin.join("pg_controldata")).arg(&dir));
        answers.push(("pg_controldata", control));
        Some(Stock { dir, answers })
    })
    .as_ref()
}

/// psql -At text for a value (NULL is empty).
fn text(v: &Option<Datum>, a: &Attr) -> String {
    let Some(d) = v else { return String::new() };
    let io = types::type_io(a.typid)
        .unwrap_or_else(|| panic!("no output function for {} ({})", a.name, a.typid));
    (io.output)(d, &OutputConfig::default())
}

/// Every visible row of a relation, as psql -At would print `cols`.
fn rows(c: &Cluster, loc: RelFileLocator, desc: &[Attr], cols: &[&str]) -> Vec<String> {
    let idx: Vec<usize> = cols
        .iter()
        .map(|n| desc.iter().position(|a| a.name == *n).unwrap())
        .collect();
    let mut scan = c.scan(loc).unwrap();
    let mut out: Vec<String> = (&mut scan)
        .map(|t| {
            let vals = t
                .unwrap()
                .deform(c, &storage::toast::SharedCatalogs, desc)
                .unwrap();
            idx.iter()
                .map(|&i| text(&vals[i], &desc[i]))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect();
    let (notices, _) = c.io.take_damaged();
    assert!(notices.is_empty(), "{notices:?}");
    out.sort();
    out
}

fn cols(sql: &str) -> Vec<&str> {
    let list = sql
        .strip_prefix("select ")
        .unwrap()
        .split(" from ")
        .next()
        .unwrap();
    list.split(", ").collect()
}

/// Open the cluster and find the postgres database through pg_database.
fn open(s: &Stock) -> (Cluster, Db) {
    let c = Cluster::open(&s.dir).unwrap();
    let loc = c
        .locator(None, bootstrap::PG_DATABASE, "pg_database", 0, 0)
        .unwrap();
    let desc = bootstrap::desc(bootstrap::PG_DATABASE).unwrap();
    let db = c
        .scan(loc)
        .unwrap()
        .map(|t| {
            t.unwrap()
                .deform(&c, &storage::toast::SharedCatalogs, &desc[..12])
                .unwrap()
        })
        .find(|v| text(&v[1], &desc[1]) == POSTGRES_DB)
        .map(|v| Db {
            oid: v[0].as_ref().unwrap().as_oid(),
            tablespace: v[11].as_ref().unwrap().as_oid(),
        })
        .unwrap();
    (c, db)
}

fn catalog(c: &Cluster, db: Db, relid: u32) -> RelFileLocator {
    // pg_namespace isn't mapped; initdb gives catalogs relfilenode = oid.
    let filenode = if relid == bootstrap::PG_NAMESPACE {
        relid
    } else {
        0
    };
    let shared = relid == bootstrap::PG_DATABASE;
    c.locator((!shared).then_some(db), relid, "catalog", filenode, 0)
        .unwrap()
}

#[test]
fn control_file() {
    let Some(s) = stock() else { return };
    let c = Cluster::open(&s.dir).unwrap();
    assert_eq!(c.control.state, storage::control::DbState::Shutdowned);
    assert_eq!(c.control.data_checksum_version, 1);
    assert!(c.checksums());
    assert_eq!(s.answer("show data_checksums"), ["on"]);
    // Compare with pg_controldata's view of the same file.
    let pcd = s.answer("pg_controldata");
    let field = |name: &str| {
        let line = pcd.iter().find(|l| l.starts_with(name)).unwrap();
        line[line.find(':').unwrap() + 1..].trim().to_string()
    };
    let k = &c.control;
    let lsn = |v: u64| format!("{:X}/{:08X}", v >> 32, v as u32);
    assert_eq!(
        field("Database system identifier"),
        k.system_identifier.to_string()
    );
    assert_eq!(field("Latest checkpoint location"), lsn(k.checkpoint));
    assert_eq!(field("Latest checkpoint's REDO location"), lsn(k.redo));
    let next_xid = format!("{}:{}", k.next_xid >> 32, k.next_xid as u32);
    assert_eq!(field("Latest checkpoint's NextXID"), next_xid);
    assert_eq!(field("Latest checkpoint's NextOID"), k.next_oid.to_string());
    let offset = k.next_multi_offset.to_string();
    assert_eq!(field("Latest checkpoint's NextMultiOffset"), offset);
    assert_eq!(
        field("Latest checkpoint's oldestXID:"),
        k.oldest_xid.to_string()
    );
    assert_eq!(field("Data page checksum version"), "1");
}

#[test]
fn relnames_match_stock() {
    let Some(s) = stock() else { return };
    let (c, db) = open(s);
    let desc = bootstrap::desc(bootstrap::PG_CLASS).unwrap();
    let loc = catalog(&c, db, bootstrap::PG_CLASS);
    for q in &QUERIES[..2] {
        let ours = rows(&c, loc, &desc, &cols(q));
        assert!(ours.len() > 400, "{}", ours.len());
        assert_eq!(ours, s.answer(q), "{q}");
    }
}

#[test]
fn catalog_rows_match_stock() {
    let Some(s) = stock() else { return };
    let (c, db) = open(s);
    for (q, relid) in [
        (QUERIES[2], bootstrap::PG_ATTRIBUTE),
        (QUERIES[3], bootstrap::PG_TYPE),
        (QUERIES[4], bootstrap::PG_NAMESPACE),
        (QUERIES[5], bootstrap::PG_DATABASE),
    ] {
        let desc = bootstrap::desc(relid).unwrap();
        let ours = rows(&c, catalog(&c, db, relid), &desc, &cols(q));
        assert_eq!(ours, s.answer(q), "{q}");
    }
}

/// A user table, described from pg_class + pg_attribute as P1-7 will.
#[test]
fn user_table_matches() {
    let Some(s) = stock() else { return };
    let (c, db) = open(s);
    let cdesc = bootstrap::desc(bootstrap::PG_CLASS).unwrap();
    let class = c
        .scan(catalog(&c, db, bootstrap::PG_CLASS))
        .unwrap()
        .map(|t| {
            t.unwrap()
                .deform(&c, &storage::toast::SharedCatalogs, &cdesc[..9])
                .unwrap()
        })
        .find(|r| text(&r[1], &cdesc[1]) == "t" && r[2].as_ref().unwrap().as_oid() == 2200)
        .unwrap();
    let oid = |i: usize| class[i].as_ref().unwrap().as_oid();
    let (relid, relfilenode, reltablespace) = (oid(0), oid(7), oid(8));

    let adesc = bootstrap::desc(bootstrap::PG_ATTRIBUTE).unwrap();
    let mut atts: Vec<(i16, Attr)> = c
        .scan(catalog(&c, db, bootstrap::PG_ATTRIBUTE))
        .unwrap()
        .map(|t| {
            t.unwrap()
                .deform(&c, &storage::toast::SharedCatalogs, &adesc[..17])
                .unwrap()
        })
        .filter(|r| r[0].as_ref().unwrap().as_oid() == relid)
        .map(|r| {
            let v = |i: usize| r[i].clone().unwrap();
            (
                v(4).as_i16(),
                Attr {
                    name: text(&r[1], &adesc[1]),
                    typid: v(2).as_oid(),
                    len: v(3).as_i16(),
                    byval: v(7).as_bool(),
                    align: v(8).as_char(),
                    storage: v(9).as_char(),
                },
            )
        })
        .filter(|a| a.0 > 0)
        .collect();
    atts.sort_by_key(|a| a.0);
    let desc: Vec<Attr> = atts.into_iter().map(|a| a.1).collect();
    assert_eq!(desc.len(), 4);

    let loc = c
        .locator(Some(db), relid, "t", relfilenode, reltablespace)
        .unwrap();
    let mut unhinted = 0;
    let mut ours: Vec<String> = c
        .scan(loc)
        .unwrap()
        .map(|t| {
            let t = t.unwrap();
            let m = t.infomask;
            unhinted += (m
                & (storage::heap::HEAP_XMIN_COMMITTED | storage::heap::HEAP_XMIN_INVALID)
                == 0) as usize;
            let v = t
                .deform(&c, &storage::toast::SharedCatalogs, &desc)
                .unwrap();
            (0..4)
                .map(|i| text(&v[i], &desc[i]))
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect();
    ours.sort();
    assert!(unhinted > 0, "no tuple needed pg_xact");

    let mut want: Vec<String> = (1..=2000i64)
        .filter(|g| g % 10 != 1)
        .map(|g| {
            let name = if g % 10 == 2 {
                "updated".to_string()
            } else if g % 3 == 0 {
                String::new()
            } else {
                "x".repeat((g % 300) as usize)
            };
            let n = if g % 5 == 0 {
                String::new()
            } else {
                g.to_string()
            };
            format!("{g}|{name}|{}|{n}", g * 1_000_000_000)
        })
        .chain(["5000|last||".to_string()])
        .collect();
    want.sort();
    assert_eq!(ours, want);
}

/// The hardcoded descriptors agree with pg_attribute on disk.
#[test]
fn bootstrap_descriptors_match_pg_attribute() {
    let Some(s) = stock() else { return };
    let (c, db) = open(s);
    let adesc = bootstrap::desc(bootstrap::PG_ATTRIBUTE).unwrap();
    let all: Vec<Vec<Option<Datum>>> = c
        .scan(catalog(&c, db, bootstrap::PG_ATTRIBUTE))
        .unwrap()
        .map(|t| {
            t.unwrap()
                .deform(&c, &storage::toast::SharedCatalogs, &adesc[..20])
                .unwrap()
        })
        .collect();
    let v = |r: &[Option<Datum>], i: usize| r[i].clone().unwrap();
    for relid in [
        bootstrap::PG_CLASS,
        bootstrap::PG_ATTRIBUTE,
        bootstrap::PG_TYPE,
        bootstrap::PG_NAMESPACE,
        bootstrap::PG_DATABASE,
    ] {
        let mut disk: Vec<(i16, Attr)> = all
            .iter()
            .filter(|r| v(r, 0).as_oid() == relid && v(r, 4).as_i16() > 0)
            .map(|r| {
                let name = v(r, 1);
                let name = name.as_bytes();
                let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
                (
                    v(r, 4).as_i16(),
                    Attr {
                        name: String::from_utf8(name[..end].to_vec()).unwrap(),
                        typid: v(r, 2).as_oid(),
                        len: v(r, 3).as_i16(),
                        byval: v(r, 7).as_bool(),
                        align: v(r, 8).as_char(),
                        storage: v(r, 9).as_char(),
                    },
                )
            })
            .collect();
        disk.sort_by_key(|d| d.0);
        let disk: Vec<Attr> = disk.into_iter().map(|d| d.1).collect();
        assert_eq!(bootstrap::desc(relid).unwrap(), disk, "relid {relid}");
    }
}

/// A small fake data folder with pg_control, pg_xact and one copied
/// relation (pg_class of `postgres`), for corruption tests.
fn fake_dir(s: &Stock, name: &str) -> (PathBuf, RelFileLocator) {
    let (c, db) = open(s);
    let loc = catalog(&c, db, bootstrap::PG_CLASS);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("storage-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let rel = loc.path(storage::Fork::Main);
    for f in ["global/pg_control", "pg_xact/0000", &rel] {
        let to = dir.join(f);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(s.dir.join(f), to).unwrap();
    }
    (dir, loc)
}

#[test]
fn corrupt_pages_error_not_panic() {
    let Some(s) = stock() else { return };
    let (dir, loc) = fake_dir(s, "corrupt");
    let file = dir.join(loc.path(storage::Fork::Main));
    let orig = std::fs::read(&file).unwrap();
    let desc = bootstrap::desc(bootstrap::PG_CLASS).unwrap();

    // One flipped bit: checksum LOG, then the ERROR.
    let mut bad = orig.clone();
    bad[4000] ^= 0x10;
    std::fs::write(&file, &bad).unwrap();
    let c = Cluster::open(&dir).unwrap();
    let mut scan = c.scan(loc).unwrap();
    let e = scan.find_map(|t| t.err()).unwrap();
    assert_eq!(
        e.message.render(),
        format!(
            "invalid page in block 0 of relation \"{}\"",
            loc.path(storage::Fork::Main)
        )
    );
    assert_eq!(e.code, errors::sqlstate::DATA_CORRUPTED);
    let (notices, failures) = c.io.take_damaged();
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].severity, errors::Severity::Log);
    assert_eq!(failures, [(loc.db, 1)]);
    let w = notices[0].message.render();
    assert!(
        w.starts_with("page verification failed, calculated checksum ")
            && w.contains(" but expected "),
        "{w}"
    );

    // Random damage with a valid checksum, so the parsers see it.
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..300 {
        let mut page = orig[..storage::BLCKSZ].to_vec();
        for _ in 0..1 + rnd() % 8 {
            let i = (rnd() % storage::BLCKSZ as u64) as usize;
            page[i] = rnd() as u8;
        }
        let sum = storage::page::checksum(&page, 0);
        page[8..10].copy_from_slice(&sum.to_le_bytes());
        std::fs::write(&file, &page).unwrap();
        for t in c.scan(loc).unwrap() {
            let Ok(t) = t else { break };
            let _ = t.deform(&c, &storage::toast::SharedCatalogs, &desc);
        }
    }
}

#[test]
fn corrupt_control_file() {
    let Some(s) = stock() else { return };
    let (dir, _) = fake_dir(s, "control");
    let path = dir.join("global/pg_control");
    let mut b = std::fs::read(&path).unwrap();
    b[100] ^= 1;
    std::fs::write(&path, &b).unwrap();
    let e = Cluster::open(&dir).unwrap_err();
    assert_eq!(e.message.render(), "incorrect checksum in control file");
    std::fs::remove_file(&path).unwrap();
    let e = Cluster::open(&dir).unwrap_err();
    assert_eq!(
        e.message.render(),
        "could not open file \"global/pg_control\": No such file or directory"
    );
    assert_eq!(e.code, errors::sqlstate::UNDEFINED_FILE);
}
