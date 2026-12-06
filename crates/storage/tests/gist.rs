//! GiST indexes against stock 19.0: stock builds point, int4range,
//! (point, int4range) and box indexes; we build the same from the same
//! heap. Sorted builds (opclasses with sortsupport) must write the same
//! bytes; the box index (an insert build, whose `gistchoose` breaks ties
//! at random in stock) must at least answer like stock. Then we insert
//! more rows into stock's files and stock must answer index scans on
//! them like seqscans; our scans of stock's files must match too.
//! Skips when the stock binaries aren't built.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use storage::gist::scan::{self, KeyTest, Mode, OrderBy, ScanKey};
use storage::gist::{GistIndex, build};
use storage::{Attr, Cluster, Fork, RelFileLocator, Transaction, heapam, nbtree};
use types::Datum;
use types::geo::{GeoBox, Point};
use types::gist::{GistOpclass, RangeOps, RangeType};
use types::range::{Bound, Canonical};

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
create table t (p point, b box, r int4range, id int4);
insert into t select
  case when i % 997 = 0 then null else point((i * 37) % 1000, (i * 91) % 1000) end,
  box(point((i * 13) % 1000, (i * 7) % 1000), point((i * 13) % 1000 + i % 20, (i * 7) % 1000 + i % 30)),
  case when i % 211 = 0 then 'empty'::int4range
       when i % 503 = 0 then null
       when i % 401 = 0 then int4range(null, i)
       else int4range((i * 17) % 5000, (i * 17) % 5000 + i % 50 + 1) end,
  i
  from generate_series(1, 20000) i;
create index t_p on t using gist (p);
create index t_r on t using gist (r);
create index t_pr on t using gist (p, r);
create index t_b on t using gist (b);
checkpoint;";

const INDEXES: [&str; 4] = ["t_p", "t_r", "t_pr", "t_b"];
/// Index columns (heap column numbers, 0-based) of each index.
const COLS: [&[usize]; 4] = [&[0], &[2], &[0, 2], &[1]];

fn new_row(i: i32) -> Vec<Option<Datum>> {
    let p = |x: i32, y: i32| Point {
        x: x as f64,
        y: y as f64,
    };
    vec![
        Some(p((i * 53) % 1200, (i * 29) % 900).datum()),
        Some(
            GeoBox {
                high: p(i % 700 + 5, i % 300 + 5),
                low: p(i % 700, i % 300),
            }
            .datum(),
        ),
        Some(range(i % 3000, i % 3000 + 10)),
        Some(Datum::from_i32(i)),
    ]
}

fn int4range_type() -> RangeType {
    RangeType {
        typid: 3904,
        elem: types::array::elem_ops(23).unwrap().elem,
        storage: b'p',
        canonical: Canonical::Int4,
        cmp: types::builtin("btint4cmp").unwrap(),
        subdiff: Some(types::builtin("int4range_subdiff").unwrap()),
    }
}

fn range(a: i32, b: i32) -> Datum {
    int4range_type()
        .with(|i| {
            Ok(types::range::make_range(
                i,
                Bound::new(Some(Datum::from_i32(a)), true, true),
                Bound::new(Some(Datum::from_i32(b)), false, false),
                false,
            )?
            .encode(i))
        })
        .unwrap()
}

fn attr(name: &str, typid: u32, len: i16, align: u8, storage: u8) -> Attr {
    Attr {
        name: name.into(),
        typid,
        len,
        byval: false,
        align,
        storage,
    }
}

fn box_attr() -> Attr {
    attr("b", 603, 32, b'd', b'p')
}
fn range_attr() -> Attr {
    attr("r", 3904, -1, b'i', b'x')
}

fn gist_index(db: u32, rel: u32, n: usize, name: &str) -> GistIndex {
    let point: Arc<dyn GistOpclass> =
        Arc::from(types::gist::opclass("gist_point_consistent").unwrap());
    let boxes: Arc<dyn GistOpclass> =
        Arc::from(types::gist::opclass("gist_box_consistent").unwrap());
    let range: Arc<dyn GistOpclass> = Arc::new(RangeOps {
        t: int4range_type(),
        multi: false,
    });
    let (atts, ops) = match n {
        0 => (vec![box_attr()], vec![point]),
        1 => (vec![range_attr()], vec![range]),
        2 => (vec![box_attr(), range_attr()], vec![point, range]),
        _ => (vec![box_attr()], vec![boxes]),
    };
    GistIndex {
        loc: RelFileLocator {
            spc: storage::smgr::DEFAULT_TABLESPACE,
            db,
            rel,
            backend: None,
        },
        name: name.into(),
        nkey: atts.len(),
        atts,
        ops,
    }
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

fn values(row: &[Option<Datum>], n: usize) -> Vec<Option<Datum>> {
    COLS[n].iter().map(|&c| row[c].clone()).collect()
}

#[test]
fn builds_and_scans_match_stock() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let ours = root.join(format!("gist-ours-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&ours);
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
    let counts: Vec<String> = [
        "select count(*) from t where p <@ box '((100,100),(300,400))'",
        "select count(*) from t where r && int4range(1000, 1200)",
        "select count(*) from t where b && box '((10,10),(50,50))'",
        "select count(*) from t where r @> 2500",
    ]
    .iter()
    .map(|q| s.psql(q).trim().to_string())
    .collect();
    let knn = s
        .psql("set enable_seqscan = off; select id from t order by p <-> point(500, 500) limit 25");
    s.stop();
    let stock_files: Vec<Vec<u8>> = rels.iter().map(|&r| file(&ours, db, r)).collect();
    let hloc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel: heap,
        backend: None,
    };
    let hdesc = vec![
        attr("p", 600, 16, b'd', b'p'),
        box_attr(),
        range_attr(),
        Attr {
            name: "id".into(),
            typid: 23,
            len: 4,
            byval: true,
            align: b'i',
            storage: b'p',
        },
    ];
    let ixs: Vec<GistIndex> = INDEXES
        .iter()
        .zip(&rels)
        .enumerate()
        .map(|(i, (n, &r))| gist_index(db, r, i, n))
        .collect();

    // 1. Our builds from stock's heap = stock's sorted builds.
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
            .map(|(tid, r)| build::BuildRow {
                tid: *tid,
                values: values(r, i),
            })
            .collect();
        build::build(&c, &ix, brows, build::Options::default()).unwrap();
    }
    drop(x);

    // Our scans of stock's builds answer like stock.
    let q = |ix: &GistIndex, strategy: u16, subtype: u32, arg: Datum| {
        scan::search(
            &c,
            ix,
            &[ScanKey {
                attno: 1,
                test: KeyTest::Op {
                    strategy,
                    subtype,
                    arg,
                },
            }],
            &[],
            Mode::Bitmap,
            None,
        )
        .unwrap()
    };
    let pt = |x: f64, y: f64| Point { x, y };
    let qbox = GeoBox {
        high: pt(300.0, 400.0),
        low: pt(100.0, 100.0),
    }
    .datum();
    assert_eq!(q(&ixs[0], 28, 603, qbox).len().to_string(), counts[0]);
    let overl = q(&ixs[1], 3, 3831, range(1000, 1200));
    assert_eq!(overl.len().to_string(), counts[1]);
    let bq = GeoBox {
        high: pt(50.0, 50.0),
        low: pt(10.0, 10.0),
    }
    .datum();
    assert_eq!(q(&ixs[3], 3, 603, bq).len().to_string(), counts[2]);
    assert_eq!(
        q(&ixs[1], 16, 2283, Datum::from_i32(2500))
            .len()
            .to_string(),
        counts[3]
    );
    let hits = scan::search(
        &c,
        &ixs[0],
        &[],
        &[OrderBy {
            attno: 1,
            strategy: 15,
            subtype: 600,
            arg: Some(pt(500.0, 500.0).datum()),
        }],
        Mode::Tuples { want_itup: false },
        None,
    )
    .unwrap();
    let ids: Vec<String> = hits[..25]
        .iter()
        .map(|h| {
            let r = &rows.iter().find(|(t, _)| *t == h.tid).unwrap().1;
            r[3].as_ref().unwrap().as_i32().to_string()
        })
        .collect();
    assert_eq!(ids.join("\n"), knn.trim().trim_start_matches("SET\n"));

    // 2. New rows by us into stock's indexes.
    let x = Transaction::start(&c);
    for i in 1..=15000 {
        let row = new_row(i);
        let tid = heapam::insert(&x, hloc, &hdesc, &row).unwrap();
        for (n, ix) in ixs.iter().enumerate() {
            storage::gist::insert::insert(&x, ix, &values(&row, n), tid).unwrap();
        }
    }
    x.commit().unwrap();
    c.shutdown().unwrap();
    drop(c);
    for (i, ix) in ixs.iter().enumerate().take(3) {
        same_pages(
            &format!("build of {}", ix.name),
            &file(&ours, db, 900_000 + i as u32),
            &stock_files[i],
        );
    }

    // 3. Stock answers index scans on our inserts like seqscans.
    s.start();
    for q in [
        "select count(*) from t where p <@ box '((100,100),(300,400))'",
        "select count(*) from t where p << point(300, 0)",
        "select count(*) from t where r && int4range(1000, 1200)",
        "select count(*) from t where r @> 2500",
        "select count(*) from t where r = 'empty'",
        "select count(*) from t where b && box '((10,10),(50,50))'",
        "select count(*) from t where b @> box '((101,101),(102,102))'",
        "select count(*) from t where p <@ box '((0,0),(500,500))' and r && int4range(0, 2000)",
    ] {
        let seq = s.psql(q);
        let idx = s.psql(&format!(
            "set enable_seqscan = off; set enable_bitmapscan = off; {q}"
        ));
        assert_eq!(seq, idx.trim_start_matches("SET\nSET\n"), "{q}");
        let bm = s.psql(&format!(
            "set enable_seqscan = off; set enable_indexscan = off; {q}"
        ));
        assert_eq!(seq, bm.trim_start_matches("SET\nSET\n"), "{q}");
    }
    let a = s.psql(
        "select id, p <-> point(600, 300) from t order by p <-> point(600, 300), id limit 40",
    );
    let b = s.psql("set enable_seqscan = off; select id, p <-> point(600, 300) from t order by p <-> point(600, 300) limit 40");
    let dist = |s: &str| -> Vec<String> {
        s.lines()
            .filter(|l| l.contains('|'))
            .map(|l| l.split('|').nth(1).unwrap().to_string())
            .collect()
    };
    assert_eq!(dist(&a), dist(&b));
    s.stop();
    let _ = std::fs::remove_dir_all(&ours);
}
