//! GIN indexes against stock 19.0 (int4[] with array_ops,
//! `fastupdate = off`): stock builds indexes on a table; we build the same
//! indexes from the same heap and must write the same bytes. Then the same
//! rows are inserted by stock (in a copy of the folder) and by us: the
//! files must match again, stock must accept ours (amcheck's
//! `gin_index_check`, bitmap scans returning what a seqscan does), and our
//! scans of stock's files must find what stock does.
//! Skips when the stock binaries aren't built.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use storage::gin::{self, GinIndex, Key, build::BuildRow};
use storage::{Attr, Cluster, Fork, RelFileLocator, Tid, Transaction, heapam, nbtree};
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
        cmp: vec![types::builtin("btint4cmp").unwrap().into(); ncols],
        enc: "UTF8",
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

/// The TIDs a bitmap scan of `ix` for `key` collects: the pending list
/// first, then the entry tree (`scanPendingInsert`, `startScanEntry`).
fn scan_tids(c: &Cluster, ix: &GinIndex, key: &Key) -> Vec<Tid> {
    let mut out = pending_tids(c, ix, key);
    out.extend(gin::scan::entry_tids(c, ix, key, None).unwrap());
    out
}

/// The pending list's rows with `key`. Each must be one of
/// [`concurrent_writers`]' (`[1, id, id % 50]`): a list page read after
/// it was deleted and reused shows other tuples (and debug builds check
/// that no page read was deleted).
fn pending_tids(c: &Cluster, ix: &GinIndex, key: &Key) -> Vec<Tid> {
    let one = Key::norm(1, Datum::from_i32(1));
    let mut out: Vec<Tid> = Vec::new();
    for (t, keys) in gin::scan::pending_rows(c, ix, None).unwrap() {
        let n = if keys.contains(&one) { keys.len() } else { 0 };
        assert!(
            (2..=3).contains(&n),
            "{}: pending row {t:?}: {keys:?}",
            ix.name
        );
        if keys.contains(key) {
            out.push(t);
        }
    }
    out
}

/// Concurrent GIN inserts with scans and VACUUM, through a small pool:
/// writer threads insert and delete rows, each into `g_f` through the
/// pending list (small enough that inserts keep cleaning it into the
/// tree) and into `g_d` directly (entry and posting tree splits, posting
/// lists turning into trees). Two threads look up every permanent row
/// over and over, by its own key and by the key every row has (a big
/// posting tree split under the scan); one VACUUMs heap and indexes.
/// Each lookup must find its row (once, in `g_d`); a stuck thread fails
/// the test. At rest each key's TIDs are its live rows', and stock's
/// `gin_index_check` passes and its bitmap scans answer like its seqscans.
#[test]
fn concurrent_writers() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("gin-conc-{}", std::process::id()));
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
        "create table g (a int4[]);
         insert into g select array[1, 1000000000 + i, i % 50] from generate_series(0, {}) i;
         create index g_f on g using gin (a) with (fastupdate = on);
         create index g_d on g using gin (a) with (fastupdate = off);
         checkpoint;",
        PERMANENT - 1
    ));
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let heap = q("select relfilenode from pg_class where relname = 'g'");
    let ixf = gin_index(
        db,
        q("select relfilenode from pg_class where relname = 'g_f'"),
        1,
        "g_f",
    );
    let ixd = gin_index(
        db,
        q("select relfilenode from pg_class where relname = 'g_d'"),
        1,
        "g_d",
    );
    s.stop();
    let hloc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel: heap,
        backend: None,
    };
    let hdesc = Arc::new(vec![Attr {
        name: "a".into(),
        typid: 1007,
        len: -1,
        byval: false,
        align: b'i',
        storage: b'x',
    }]);
    let (ixf, ixd) = (Arc::new(ixf), Arc::new(ixd));
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    c.set_stress_jitter(200);
    let row_of = |id: i32| vec![Some(int_array(&[Some(1), Some(id), Some(id % 50)]))];
    let rows = |c: &Arc<Cluster>| -> HashMap<Tid, i32> {
        let x = Transaction::start(c);
        let snap = x.snapshot();
        let v = x
            .scan(hloc, &snap)
            .unwrap()
            .map(|r| {
                let r = r.unwrap();
                let a = elems(
                    &r.deform(c, &storage::toast::SharedCatalogs, &hdesc)
                        .unwrap()[0],
                )
                .unwrap();
                (r.tid, a[1].as_ref().unwrap().as_i32())
            })
            .collect();
        drop(x);
        v
    };
    let first = rows(&c);
    assert_eq!(first.len(), PERMANENT as usize);
    // rows that stay: the first ones, then the writers' committed ones
    let perm: Arc<Mutex<Vec<(Tid, i32)>>> = Arc::new(Mutex::new(first.into_iter().collect()));
    const THREADS: i32 = 6;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut workers = Vec::new();
    for t in 0..THREADS {
        let (c, ixf, ixd, hdesc, done, perm) = (
            c.clone(),
            ixf.clone(),
            ixd.clone(),
            hdesc.clone(),
            done_tx.clone(),
            perm.clone(),
        );
        workers.push(std::thread::spawn(move || {
            let mut kept = 0;
            // a cleanup batch of one list page, or of the whole list
            let work_mem = if t % 2 == 0 { 64 } else { 1024 };
            for round in 0..25 {
                let x = Transaction::start(&c);
                let mut tids = Vec::new();
                for k in 0..100 {
                    let id = 1000 + t * 100_000 + round * 1000 + k;
                    let row = row_of(id);
                    let tid = heapam::insert(&x, hloc, &hdesc, &row).unwrap();
                    gin::fast::insert(&x, &ixf, &entries(&ixf, &row), tid, 64, work_mem).unwrap();
                    gin::build::insert(&x, &ixd, &entries(&ixd, &row), tid).unwrap();
                    tids.push((tid, id));
                }
                x.command_counter_increment().unwrap();
                // most of them go again (dead entries for VACUUM)
                for &(tid, _) in tids.iter().skip(10) {
                    heapam::delete(&x, hloc, tid).unwrap().expect("own row");
                }
                if round % 4 == 3 {
                    drop(x);
                } else {
                    x.commit().unwrap();
                    kept += 10;
                    perm.lock().unwrap().extend(&tids[..10]);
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
    let one = Key::norm(1, Datum::from_i32(1));
    let scanners: Vec<_> = (0..2)
        .map(|_| {
            let (c, ixf, ixd, stop, perm, one) = (
                c.clone(),
                ixf.clone(),
                ixd.clone(),
                stop.clone(),
                perm.clone(),
                one.clone(),
            );
            let done = Done(side_tx.clone());
            std::thread::spawn(move || {
                let _done = done;
                let mut scans = 0;
                while !stop.load(Ordering::Relaxed) {
                    let rows = perm.lock().unwrap().clone();
                    for ix in [&ixf, &ixd] {
                        let all: HashSet<Tid> = scan_tids(&c, ix, &one).into_iter().collect();
                        for (tid, id) in &rows {
                            assert!(all.contains(tid), "{}: key 1 lost {id} {tid:?}", ix.name);
                        }
                    }
                    for (tid, id) in rows.iter().step_by(7) {
                        let key = Key::norm(1, Datum::from_i32(*id));
                        let got = gin::scan::entry_tids(&c, &ixd, &key, None).unwrap();
                        let n = got.iter().filter(|&t| t == tid).count();
                        assert_eq!(n, 1, "g_d: key {id}: {tid:?} found {n} times");
                        let got = scan_tids(&c, &ixf, &key);
                        assert!(got.contains(tid), "g_f: key {id}: {tid:?} lost");
                    }
                    scans += 1;
                }
                scans
            })
        })
        .collect();
    let vacuum = move |c: &Arc<Cluster>, ixs: &[&GinIndex]| -> f64 {
        let mut removed = 0.0;
        let x = Transaction::start(c);
        let params = storage::vacuumlazy::Params {
            index_cleanup: Some(true),
            nindexes: ixs.len(),
            old_rel_pages: 0,
            old_rel_tuples: 0.0,
            ..Default::default()
        };
        let mut bulk = |gone: &HashSet<Tid>| -> storage::Result<()> {
            for ix in ixs {
                removed += gin::vacuum::bulk_delete(c, ix, gone, 1024)?.tuples_removed;
            }
            Ok(())
        };
        let out = storage::vacuumlazy::vacuum_heap(&x, hloc, &params, &mut bulk).unwrap();
        for ix in ixs {
            gin::vacuum::cleanup(c, ix, out.new_rel_tuples, 1024).unwrap();
        }
        x.commit().unwrap();
        removed
    };
    let vac = {
        let (c, ixf, ixd, stop) = (c.clone(), ixf.clone(), ixd.clone(), stop.clone());
        let done = Done(side_tx.clone());
        std::thread::spawn(move || {
            let _done = done;
            let mut removed = 0.0;
            // a pass's horizon is its start: with fast writers every
            // pass may start before their deletes commit, so go on past
            // the stop until one removed something
            while !stop.load(Ordering::Relaxed) || removed == 0.0 {
                removed += vacuum(&c, &[&ixf, &ixd]);
                // leave the pending list to grow and the inserts to clean it
                std::thread::sleep(Duration::from_millis(20));
            }
            removed
        })
    };
    // the pending list alone, read over and over as cleanups delete it
    let pending = {
        let (c, ixf, stop) = (c.clone(), ixf.clone(), stop.clone());
        let done = Done(side_tx.clone());
        std::thread::spawn(move || {
            let _done = done;
            let mut scans = 0;
            while !stop.load(Ordering::Relaxed) {
                pending_tids(&c, &ixf, &Key::norm(1, Datum::from_i32(1)));
                scans += 1;
            }
            scans
        })
    };
    for _ in 0..THREADS {
        (done_rx.recv_timeout(Duration::from_secs(300))).expect("a writer is stuck (deadlock?)");
    }
    stop.store(true, Ordering::Relaxed);
    for _ in 0..4 {
        (side_rx.recv_timeout(Duration::from_secs(300))).expect("VACUUM or a scan is stuck");
    }
    for h in scanners.into_iter().chain([pending]) {
        assert!(h.join().unwrap() > 0);
    }
    assert!(vac.join().unwrap() > 0.0, "VACUUM removed nothing");
    let kept: i32 = workers.into_iter().map(|h| h.join().unwrap()).sum();
    // at rest, after a last VACUUM (which empties the pending list): each
    // key's TIDs are its live rows'
    vacuum(&c, &[&ixf, &ixd]);
    let live = rows(&c);
    assert_eq!(live.len(), (PERMANENT + kept) as usize);
    let want: HashSet<Tid> = live.keys().copied().collect();
    for ix in [&ixf, &ixd] {
        assert!(gin::scan::pending_rows(&c, ix, None).unwrap().is_empty());
        let got = gin::scan::entry_tids(&c, ix, &one, None).unwrap();
        let set: HashSet<Tid> = got.iter().copied().collect();
        assert_eq!(set.len(), got.len(), "{}: a tid twice", ix.name);
        assert_eq!(set, want, "{}: key 1", ix.name);
        for (tid, id) in &live {
            let key = Key::norm(1, Datum::from_i32(*id));
            let got = gin::scan::entry_tids(&c, ix, &key, None).unwrap();
            assert_eq!(got, vec![*tid], "{}: key {id}", ix.name);
        }
    }
    c.shutdown().unwrap();
    drop(c);
    s.start();
    s.psql("create extension amcheck");
    for n in ["g_f", "g_d"] {
        s.psql(&format!("select gin_index_check('{n}')"));
    }
    assert_eq!(q("select count(*) from g"), (PERMANENT + kept) as u32);
    for q in [
        "select count(*) from g where a @> '{1}'",
        "select count(*) from g where a && '{7, 1000000005, 1001003}'",
        "select count(*) from g where a @> '{1, 13}'",
    ] {
        let seq = s.psql(q);
        let idx = s.psql(&format!("set enable_seqscan = off; {q}"));
        assert_eq!(seq, idx.trim_start_matches("SET\n"), "{q}");
    }
    s.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Entry tree splits racing for the same parents: eight writers, each
/// appending keys to its own key ranges of one index (every leaf split
/// gives a parent a downlink while the other writers split its other
/// children), with page jitter. Parents are locked child-first and
/// changed only under the lock (`ginFinishSplit`); a parent changed from
/// an unlocked copy loses downlinks or leaves writers moving right
/// forever. Writers that make no progress for 30 s fail the test, and
/// at the end every key finds its row once.
#[test]
fn concurrent_splits() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("gin-split-{}", std::process::id()));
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
    s.psql(
        "create table g (a int4[]);
         create index g_d on g using gin (a) with (fastupdate = off);
         checkpoint;",
    );
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let rel = q("select relfilenode from pg_class where relname = 'g_d'");
    s.stop();
    let ix = Arc::new(gin_index(db, rel, 1, "g_d"));
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    c.set_stress_jitter(200);
    const THREADS: i32 = 8;
    const ROWS: i32 = 3000;
    // four keys a row, in four ranges per writer
    let row_of = |t: i32, i: i32| {
        let id = t * 1_000_000 + i;
        vec![Some(int_array(&[
            Some(id),
            Some(id + 100_000_000),
            Some(id + 200_000_000),
            Some(id + 300_000_000),
        ]))]
    };
    let tid = |t: i32, i: i32| (100_000 + (t * ROWS + i) as u32 / 100, (i % 100 + 1) as u16);
    let progress = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    struct Done(std::sync::mpsc::Sender<()>);
    impl Drop for Done {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let workers: Vec<_> = (0..THREADS)
        .map(|t| {
            let (c, ix, progress) = (c.clone(), ix.clone(), progress.clone());
            let done = Done(done_tx.clone());
            std::thread::spawn(move || {
                let _done = done;
                for chunk in 0..ROWS / 100 {
                    let x = Transaction::start(&c);
                    for i in chunk * 100..(chunk + 1) * 100 {
                        let row = row_of(t, i);
                        gin::build::insert(&x, &ix, &entries(&ix, &row), tid(t, i)).unwrap();
                        progress.fetch_add(1, Ordering::Relaxed);
                    }
                    x.commit().unwrap();
                }
            })
        })
        .collect();
    // a watchdog: fail, not hang, when the writers stop getting anywhere
    let (mut finished, mut last, mut since) = (0, 0, std::time::Instant::now());
    while finished < THREADS {
        match done_rx.recv_timeout(Duration::from_secs(1)) {
            Ok(()) => finished += 1,
            Err(_) => {
                let p = progress.load(Ordering::Relaxed);
                if p != last {
                    (last, since) = (p, std::time::Instant::now());
                }
                assert!(
                    since.elapsed() < Duration::from_secs(30),
                    "writers made no progress for 30 s at {p} rows (livelock or deadlock)"
                );
            }
        }
    }
    for h in workers {
        h.join().unwrap();
    }
    for t in 0..THREADS {
        for i in (0..ROWS).step_by(3) {
            for k in entries(&ix, &row_of(t, i)) {
                let got = gin::scan::entry_tids(&c, &ix, &k, None).unwrap();
                assert_eq!(got, vec![tid(t, i)], "writer {t} row {i}: {k:?}");
            }
        }
    }
    c.shutdown().unwrap();
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}
