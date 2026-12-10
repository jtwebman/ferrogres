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
        enc: "UTF8",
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
        rows.push((tid, t.deform(&c, &storage::toast::SharedCatalogs, &hdesc)?));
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

/// Concurrent GiST inserts (splits all the way up, through a small pool)
/// with scans and VACUUM: writer threads insert and delete points, two
/// threads scan the whole index over and over (bitmap and ordered by
/// distance), one VACUUMs heap and index. Every scan must find each
/// permanent row exactly once (the LSN/NSN interlock: a split under the
/// scan is followed right, never twice); a stuck thread fails the test.
/// Afterwards stock's index scans answer like its seqscans.
#[test]
fn concurrent_writers() {
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use storage::Tid;
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("gist-conc-{}", std::process::id()));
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
    const PERMANENT: i32 = 300;
    let s = Stock::at(&bin, dir.clone());
    s.start();
    s.psql(&format!(
        "create table g (p point, id int4);
         insert into g select point(i % 100, i / 100), i from generate_series(0, {}) i;
         create index g_p on g using gist (p);
         checkpoint;",
        PERMANENT - 1
    ));
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let heap = q("select relfilenode from pg_class where relname = 'g'");
    let rel = q("select relfilenode from pg_class where relname = 'g_p'");
    s.stop();
    let hloc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel: heap,
        backend: None,
    };
    let hdesc = Arc::new(vec![
        attr("p", 600, 16, b'd', b'p'),
        Attr {
            name: "id".into(),
            typid: 23,
            len: 4,
            byval: true,
            align: b'i',
            storage: b'p',
        },
    ]);
    let ix = Arc::new(gist_index(db, rel, 0, "g_p"));
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    let pt = |x: f64, y: f64| Point { x, y };
    // every point: x in 0..100, y in 0..10_000
    let all = GeoBox {
        high: pt(1000.0, 100_000.0),
        low: pt(-1.0, -1.0),
    }
    .datum();
    // permanent rows' tids
    let perm: Arc<HashSet<Tid>> = Arc::new({
        let x = Transaction::start(&c);
        let snap = x.snapshot();
        let v = x
            .scan(hloc, &snap)
            .unwrap()
            .map(|r| r.unwrap().tid)
            .collect();
        drop(x);
        v
    });
    const THREADS: i32 = 6;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut workers = Vec::new();
    for t in 0..THREADS {
        let (c, ix, hdesc, done) = (c.clone(), ix.clone(), hdesc.clone(), done_tx.clone());
        workers.push(std::thread::spawn(move || {
            let mut kept = 0;
            for round in 0..25 {
                let x = Transaction::start(&c);
                let mut tids = Vec::new();
                for k in 0..150 {
                    let id = 1000 + t * 100_000 + round * 1000 + k;
                    // the rounds rolled back have x 200..300, y
                    // 20_000..30_000 to themselves: VACUUM empties and
                    // deletes those leaves, splits reuse them
                    let off = if round % 4 == 3 { 1 } else { 0 };
                    let p = Point {
                        x: (off * 200 + (id * 37) % 100) as f64,
                        y: (off * 20_000 + (id * 91) % 10_000) as f64,
                    };
                    let row = vec![Some(p.datum()), Some(Datum::from_i32(id))];
                    let tid = heapam::insert(&x, hloc, &hdesc, &row).unwrap();
                    storage::gist::insert::insert(&x, &ix, &row[..1], tid).unwrap();
                    tids.push(tid);
                }
                x.command_counter_increment().unwrap();
                // most of them go again (dead entries for VACUUM)
                for &tid in tids.iter().skip(20) {
                    heapam::delete(&x, hloc, tid).unwrap().expect("own row");
                }
                if round % 4 == 3 {
                    drop(x);
                } else {
                    x.commit().unwrap();
                    kept += 20;
                }
            }
            done.send(()).unwrap();
            kept
        }));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (side_tx, side_rx) = std::sync::mpsc::channel();
    // sent when a side thread ends, panicking or not (join tells which)
    struct Done(std::sync::mpsc::Sender<()>);
    impl Drop for Done {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let scanners: Vec<_> = [false, true]
        .into_iter()
        .map(|ordered| {
            let (c, ix, stop, perm, all) = (
                c.clone(),
                ix.clone(),
                stop.clone(),
                perm.clone(),
                all.clone(),
            );
            let done = Done(side_tx.clone());
            std::thread::spawn(move || {
                let _done = done;
                let mut scans = 0;
                while !stop.load(Ordering::Relaxed) {
                    // a snapshot as stock's scans have: what keeps the
                    // pages VACUUM deletes under the scan from reuse
                    let x = Transaction::start(&c);
                    let _snap = x.snapshot();
                    let orderbys = [OrderBy {
                        attno: 1,
                        strategy: 15,
                        subtype: 600,
                        arg: Some(Point { x: 50.0, y: 50.0 }.datum()),
                    }];
                    let hits = scan::search(
                        &c,
                        &ix,
                        &[ScanKey {
                            attno: 1,
                            test: KeyTest::Op {
                                strategy: 28,
                                subtype: 603,
                                arg: all.clone(),
                            },
                        }],
                        if ordered { &orderbys[..] } else { &[] },
                        if ordered {
                            Mode::Tuples { want_itup: false }
                        } else {
                            Mode::Bitmap
                        },
                        None,
                    )
                    .unwrap();
                    // a dead row's tid can come back twice: VACUUM took its
                    // entry from a page after the scan read it and a writer
                    // reused the tid (stock's heap fetch sorts that out);
                    // a permanent row twice means a split was followed twice
                    let mut seen = HashSet::new();
                    for h in &hits {
                        assert!(
                            seen.insert(h.tid) || !perm.contains(&h.tid),
                            "{:?} found twice",
                            h.tid
                        );
                    }
                    let n = perm.iter().filter(|t| seen.contains(t)).count();
                    assert_eq!(n, perm.len(), "permanent rows found");
                    scans += 1;
                }
                scans
            })
        })
        .collect();
    let vac = {
        let (c, ix, stop) = (c.clone(), ix.clone(), stop.clone());
        let done = Done(side_tx.clone());
        std::thread::spawn(move || {
            let _done = done;
            let (mut removed, mut deleted) = (0.0, 0);
            loop {
                // one more pass after the writers: the last rolled-back
                // rounds' leaves go too
                let last = stop.load(Ordering::Relaxed);
                let x = Transaction::start(&c);
                let params = storage::vacuumlazy::Params {
                    index_cleanup: Some(true),
                    nindexes: 1,
                    old_rel_pages: 0,
                    old_rel_tuples: 0.0,
                    ..Default::default()
                };
                let mut bulk = |gone: &HashSet<Tid>| -> storage::Result<()> {
                    let s = storage::gist::vacuum::vacuum_scan(&c, &ix, Some(gone))?;
                    removed += s.tuples_removed;
                    deleted += s.pages_newly_deleted;
                    Ok(())
                };
                storage::vacuumlazy::vacuum_heap(&x, hloc, &params, &mut bulk).unwrap();
                x.commit().unwrap();
                if last {
                    break;
                }
            }
            (removed, deleted)
        })
    };
    for _ in 0..THREADS {
        (done_rx.recv_timeout(Duration::from_secs(300))).expect("a writer is stuck (deadlock?)");
    }
    stop.store(true, Ordering::Relaxed);
    for _ in 0..3 {
        (side_rx.recv_timeout(Duration::from_secs(300))).expect("VACUUM or a scan is stuck");
    }
    for h in scanners {
        assert!(h.join().unwrap() > 0);
    }
    let (removed, deleted) = vac.join().unwrap();
    assert!(removed > 0.0, "VACUUM removed nothing");
    assert!(deleted > 0, "VACUUM deleted no page");
    let kept: i32 = workers.into_iter().map(|h| h.join().unwrap()).sum();
    // at rest no tid is in the index twice (no dead entry VACUUM missed)
    let hits = scan::search(
        &c,
        &ix,
        &[ScanKey {
            attno: 1,
            test: KeyTest::Op {
                strategy: 28,
                subtype: 603,
                arg: all.clone(),
            },
        }],
        &[],
        Mode::Bitmap,
        None,
    )
    .unwrap();
    let seen: HashSet<Tid> = hits.iter().map(|h| h.tid).collect();
    assert_eq!(seen.len(), hits.len(), "a tid twice in the index");
    c.shutdown().unwrap();
    drop(c);
    s.start();
    assert_eq!(q("select count(*) from g"), (PERMANENT + kept) as u32);
    for qs in [
        "select count(*) from g where p <@ box '((-1,-1),(1000,100000))'",
        "select count(*) from g where p <@ box '((10,100),(40,4000))'",
    ] {
        let seq = s.psql(qs);
        let idx = s.psql(&format!(
            "set enable_seqscan = off; set enable_bitmapscan = off; {qs}"
        ));
        assert_eq!(seq, idx.trim_start_matches("SET\nSET\n"), "{qs}");
    }
    s.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// VACUUM deletes the leaves it empties (stock's format: `F_DELETED` with
/// the next full xid, the downlink gone, `XLOG_GIST_PAGE_DELETE`),
/// recycles them through the FSM once no snapshot can reach them, and
/// inserts reuse them before extending the file (`XLOG_GIST_PAGE_REUSE`).
/// Then we crash: stock replays our WAL, answers index scans like
/// seqscans, VACUUMs the index and inserts into it.
#[test]
fn vacuum_deletes_and_reuses_pages() {
    use std::collections::HashSet;
    use storage::Tid;
    use storage::gist::vacuum::{self, Stats};
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("gist-del-{}", std::process::id()));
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
    let s = Stock::at(&bin, dir.clone());
    s.start();
    // the rows with y < 60 go: whole leaves of the sorted build empty
    s.psql(
        "create table g (p point, id int4);
         insert into g select point(i % 100, i / 100), i from generate_series(0, 9999) i;
         create index g_p on g using gist (p);
         delete from g where id < 6000;
         checkpoint;",
    );
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let heap = q("select relfilenode from pg_class where relname = 'g'");
    let rel = q("select relfilenode from pg_class where relname = 'g_p'");
    s.stop();
    let hloc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel: heap,
        backend: None,
    };
    let hdesc = vec![
        attr("p", 600, 16, b'd', b'p'),
        Attr {
            name: "id".into(),
            typid: 23,
            len: 4,
            byval: true,
            align: b'i',
            storage: b'p',
        },
    ];
    let ix = gist_index(db, rel, 0, "g_p");
    let c = Arc::new(Cluster::open(&dir).unwrap());
    let insert = |n: i32, from: i32| {
        let x = Transaction::start(&c);
        for id in from..from + n {
            let p = Point {
                x: ((id * 37) % 100) as f64,
                y: ((id * 7) % 60) as f64,
            };
            let row = vec![Some(p.datum()), Some(Datum::from_i32(id))];
            let tid = heapam::insert(&x, hloc, &hdesc, &row).unwrap();
            storage::gist::insert::insert(&x, &ix, &row[..1], tid).unwrap();
        }
        x.commit().unwrap();
    };
    let mut bulk_stats = None;
    {
        let x = Transaction::start(&c);
        let params = storage::vacuumlazy::Params {
            index_cleanup: Some(true),
            nindexes: 1,
            old_rel_pages: 0,
            old_rel_tuples: 0.0,
            ..Default::default()
        };
        let mut bulk = |gone: &HashSet<Tid>| -> storage::Result<()> {
            bulk_stats = Some(vacuum::vacuum_scan(&c, &ix, Some(gone))?);
            Ok(())
        };
        storage::vacuumlazy::vacuum_heap(&x, hloc, &params, &mut bulk).unwrap();
        x.commit().unwrap();
    }
    let s1: Stats = bulk_stats.unwrap();
    assert_eq!(s1.tuples_removed, 6000.0);
    assert!(s1.pages_newly_deleted > 0, "{s1:?}");
    // an xid goes by: the deleted pages are older than every snapshot
    insert(1, 100_000);
    let s2 = vacuum::vacuum_scan(&c, &ix, None).unwrap();
    assert!(s2.pages_free >= s1.pages_newly_deleted, "{s1:?} {s2:?}");
    assert_eq!(s2.pages_deleted, s2.pages_free);
    // splits take the free pages before extending the file
    let before = c.nblocks(ix.loc).unwrap();
    insert(s2.pages_free as i32 * 40, 200_000);
    assert_eq!(c.nblocks(ix.loc).unwrap(), before, "no page reused");
    let s3 = vacuum::vacuum_scan(&c, &ix, None).unwrap();
    assert!(s3.pages_deleted < s2.pages_deleted, "{s2:?} {s3:?}");
    // die: stock replays our records
    std::mem::forget(c);
    s.start();
    let check = |what: &str| {
        for qs in [
            "select count(*) from g where p <@ box '((-1,-1),(1000,100000))'",
            "select count(*) from g where p <@ box '((10,10),(40,70))'",
            "select count(*) from g where p <@ box '((0,50),(99,99))'",
        ] {
            let seq = s.psql(qs);
            let idx = s.psql(&format!(
                "set enable_seqscan = off; set enable_bitmapscan = off; {qs}"
            ));
            assert_eq!(seq, idx.trim_start_matches("SET\nSET\n"), "{what}: {qs}");
        }
    };
    check("after replay");
    assert_eq!(q("select count(*) from g"), 4001 + s2.pages_free * 40);
    s.psql("delete from g where id >= 200000 and id % 2 = 0");
    s.psql("vacuum g");
    s.psql("insert into g select point(i % 100, i % 60), i from generate_series(300000, 305000) i");
    check("after stock's VACUUM and inserts");
    s.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
