//! GIN indexes against stock 19.0 (int4[] with array_ops,
//! `fastupdate = off`): stock builds indexes on a table; we build the same
//! indexes from the same heap and must write the same bytes. Then the same
//! rows are inserted by stock (in a copy of the folder) and by us: the
//! files must match again, stock must accept ours (amcheck's
//! `gin_index_check`, bitmap scans returning what a seqscan does), and our
//! scans of stock's files must find what stock does.
//! Skips when the stock binaries aren't built.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use storage::gin::{self, GinIndex, Key, build::BuildRow};
use storage::{Attr, Cluster, Fork, RelFileLocator, Transaction, heapam, nbtree};
use types::Datum;
use types::array::{Array, Elem};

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
    fn at(bin: &Path, dir: PathBuf) -> Stock {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
            .to_string();
        Stock {
            bin: bin.into(),
            dir,
            port,
        }
    }
    fn start(&self) {
        run(Command::new(self.bin.join("pg_ctl"))
            .args(["start", "-w", "-l"])
            .arg(self.dir.join("server.log"))
            .arg("-o")
            .arg(format!(
                "-p {} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c autovacuum=off -c max_parallel_maintenance_workers=0",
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
        run(Command::new(self.bin.join("psql"))
            .args(["-X", "-At", "-v", "ON_ERROR_STOP=1", "-h", "127.0.0.1"])
            .args([
                "-p", &self.port, "-U", "postgres", "-d", "postgres", "-c", q,
            ]))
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

const SETUP: &str = "
create table t (a int4[], b int4[]);
insert into t select
  case when i % 500 = 0 then null
       when i % 501 = 0 then '{}'::int4[]
       when i % 97 = 0 then array[i % 100, null]
       else array[i % 100, (i * 7) % 1000, 1, i] end,
  array[i % 13]
  from generate_series(1, 20000) i;
create index t_a on t using gin (a) with (fastupdate = off);
create index t_ab on t using gin (a, b) with (fastupdate = off);
checkpoint;";

const INDEXES: [&str; 2] = ["t_a", "t_ab"];

fn new_row(i: i32) -> Vec<Option<Datum>> {
    let a = if i % 333 == 0 {
        None
    } else {
        Some(int_array(&[Some((i * 7919) % 3000), Some(1), Some(i % 50)]))
    };
    vec![a, Some(int_array(&[Some(i % 13)]))]
}
const NEW_ROWS: &str = "insert into t select case when i % 333 = 0 then null else array[(i * 7919) % 3000, 1, i % 50] end, array[i % 13] from generate_series(1, 15000) i;";

const INT4: Elem = Elem {
    typ: 23,
    len: 4,
    byval: true,
    align: b'i',
    delim: b',',
};

fn int_array(v: &[Option<i32>]) -> Datum {
    Array::from_items(23, v.iter().map(|x| x.map(Datum::from_i32)).collect()).encode(&INT4)
}

fn elems(d: &Option<Datum>) -> gin::build::Extracted {
    let d = d.as_ref()?;
    Some(Array::decode(d.as_bytes(), &INT4).unwrap().items)
}

fn int4_attr() -> Attr {
    Attr {
        name: "a".into(),
        typid: 23,
        len: 4,
        byval: true,
        align: b'i',
        storage: b'p',
    }
}

fn gin_index(db: u32, rel: u32, ncols: usize, name: &str) -> GinIndex {
    GinIndex {
        loc: RelFileLocator {
            spc: storage::smgr::DEFAULT_TABLESPACE,
            db,
            rel,
            backend: None,
        },
        name: name.into(),
        keys: vec![int4_attr(); ncols],
        cmp: vec![types::builtin("btint4cmp").unwrap(); ncols],
    }
}

fn entries(ix: &GinIndex, row: &[Option<Datum>]) -> Vec<Key> {
    let mut out = Vec::new();
    for (col, v) in row.iter().enumerate().take(ix.keys.len()) {
        out.extend(gin::build::extract_entries(ix, col as u16 + 1, elems(v)).unwrap());
    }
    out
}

fn file(dir: &Path, db: u32, rel: u32) -> Vec<u8> {
    std::fs::read(dir.join(format!("base/{db}/{rel}"))).unwrap()
}

/// Pages equal except `pd_lsn` and `pd_checksum`.
fn same_pages(name: &str, ours: &[u8], stock: &[u8]) {
    assert_eq!(
        ours.len() / 8192,
        stock.len() / 8192,
        "{name}: block count differs"
    );
    for (blk, (a, b)) in ours.chunks(8192).zip(stock.chunks(8192)).enumerate() {
        if a[10..] != b[10..] {
            let at = (10..8192).find(|&i| a[i] != b[i]).unwrap();
            panic!("{name}: block {blk} differs first at byte {at}");
        }
    }
}

#[test]
fn builds_and_inserts_match_stock() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let ours = root.join(format!("gin-ours-{}", std::process::id()));
    let theirs = root.join(format!("gin-stock-{}", std::process::id()));
    for d in [&ours, &theirs] {
        let _ = std::fs::remove_dir_all(d);
    }
    run(Command::new(bin.join("initdb"))
        .args([
            "-U",
            "postgres",
            "--auth=trust",
            "--no-sync",
            "--no-instructions",
            "-D",
        ])
        .arg(&ours));
    let s = Stock::at(&bin, ours.clone());
    s.start();
    s.psql(SETUP);
    let oid = |q: &str| -> u32 { s.psql(q).trim().parse().unwrap() };
    let db = oid("select oid from pg_database where datname = 'postgres'");
    let heap = oid("select relfilenode from pg_class where relname = 't'");
    let rels: Vec<u32> = INDEXES
        .iter()
        .map(|n| {
            oid(&format!(
                "select relfilenode from pg_class where relname = '{n}'"
            ))
        })
        .collect();
    s.stop();
    run(Command::new("cp").arg("-R").arg(&ours).arg(&theirs));
    let hloc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel: heap,
        backend: None,
    };
    let arr = Attr {
        name: "a".into(),
        typid: 1007,
        len: -1,
        byval: false,
        align: b'i',
        storage: b'x',
    };
    let hdesc = vec![arr.clone(), arr];
    let ixs: Vec<GinIndex> = INDEXES
        .iter()
        .zip(&rels)
        .enumerate()
        .map(|(i, (n, &r))| gin_index(db, r, i + 1, n))
        .collect();

    // 1. Our builds from stock's heap = stock's builds.
    let c = Arc::new(Cluster::open(&ours).unwrap());
    let x = Transaction::start(&c);
    let mut rows = Vec::new();
    nbtree::build::heap_scan(&x, hloc, "t", None, |tid, t, _| {
        rows.push((tid, t.deform(&c, &hdesc)?));
        Ok(())
    })
    .unwrap();
    assert_eq!(rows.len(), 20000);
    for (i, ix) in ixs.iter().enumerate() {
        let mut ix = ix.clone();
        ix.loc.rel = 900_000 + i as u32;
        c.smgr.create(&ix.loc, Fork::Main).unwrap();
        let brows = rows
            .iter()
            .map(|(tid, r)| BuildRow {
                tid: *tid,
                entries: entries(&ix, r),
            })
            .collect();
        gin::build::build(&c, &ix, brows).unwrap();
    }
    drop(x);

    // Our scans of stock's build.
    let one = Key::norm(1, Datum::from_i32(1));
    assert_eq!(
        gin::scan::entry_tids(&c, &ixs[0], &one, None)
            .unwrap()
            .len(),
        s_count(&rows, |a| a.contains(&Some(1)))
    );
    let empty = Key::special(1, gin::GIN_CAT_EMPTY_ITEM);
    assert_eq!(
        gin::scan::entry_tids(&c, &ixs[0], &empty, None)
            .unwrap()
            .len(),
        s_count(&rows, |a| a.is_empty())
    );
    let start = Key::special(1, gin::GIN_CAT_EMPTY_QUERY);
    let all = gin::scan::matching_tids(
        &c,
        &ixs[1],
        &start,
        gin::scan::Walk::Column { all: false },
        None,
    )
    .unwrap();
    assert_eq!(all.len(), 20000);
    let mut lt5 = |d: &Datum| -> errors::Result<i32> { Ok(if d.as_i32() < 5 { 0 } else { 1 }) };
    let got = gin::scan::matching_tids(
        &c,
        &ixs[0],
        &Key::norm(1, Datum::from_i32(i32::MIN)),
        gin::scan::Walk::Partial(&mut lt5),
        None,
    )
    .unwrap();
    assert_eq!(
        got.len(),
        s_count(&rows, |a| a.iter().any(|e| e.is_some_and(|v| v < 5)))
    );

    // 2. The same new rows, by us into ours and by stock into its copy.
    let x = Transaction::start(&c);
    for i in 1..=15000 {
        let row = new_row(i);
        let tid = heapam::insert(&x, hloc, &hdesc, &row).unwrap();
        for ix in &ixs {
            gin::build::insert(&x, ix, &entries(ix, &row), tid).unwrap();
        }
    }
    x.commit().unwrap();
    c.shutdown().unwrap();
    drop(c);

    for (i, ix) in ixs.iter().enumerate() {
        let built = file(&ours, db, 900_000 + i as u32);
        same_pages(
            &format!("build of {}", ix.name),
            &built,
            &file(&theirs, db, rels[i]),
        );
    }
    let st = Stock::at(&bin, theirs.clone());
    st.start();
    st.psql(NEW_ROWS);
    st.psql("checkpoint");
    st.stop();
    for (i, ix) in ixs.iter().enumerate() {
        let name = format!("inserts into {}", ix.name);
        same_pages(
            &name,
            &file(&ours, db, rels[i]),
            &file(&theirs, db, rels[i]),
        );
    }

    // 3. Stock checks our files and uses them.
    s.start();
    s.psql("create extension amcheck");
    for n in INDEXES {
        s.psql(&format!("select gin_index_check('{n}')"));
    }
    for q in [
        "select count(*) from t where a @> '{1}'",
        "select count(*) from t where a && '{3, 77, 2999}'",
        "select count(*) from t where a <@ '{1, 2, 3, 14, 50}'",
        "select count(*) from t where a = '{}'",
        "select count(*) from t where a @> '{5}' and b @> '{5}'",
    ] {
        let seq = s.psql(q);
        let idx = s.psql(&format!("set enable_seqscan = off; {q}"));
        assert_eq!(seq, idx.trim_start_matches("SET\n"), "{q}");
        let plan = s.psql(&format!("set enable_seqscan = off; explain {q}"));
        assert!(plan.contains("Bitmap Index Scan"), "{plan}");
    }
    s.stop();
    let _ = std::fs::remove_dir_all(&ours);
    let _ = std::fs::remove_dir_all(&theirs);
}

fn s_count(
    rows: &[(storage::Tid, Vec<Option<Datum>>)],
    f: impl Fn(&[Option<i32>]) -> bool,
) -> usize {
    rows.iter()
        .filter(|(_, r)| {
            elems(&r[0]).is_some_and(|v| {
                let v: Vec<Option<i32>> =
                    v.iter().map(|d| d.as_ref().map(|d| d.as_i32())).collect();
                f(&v)
            })
        })
        .count()
}
