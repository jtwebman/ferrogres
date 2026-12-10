//! Hash indexes under concurrent writers: stock builds the index, we
//! insert, scan and VACUUM it from many threads, then stock's index scans
//! must answer like its seqscans. Skips when the stock binaries aren't
//! built.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use storage::hash::{self, HashIndex};
use storage::{Attr, Cluster, RelFileLocator, Tid, Transaction, heapam};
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

/// `hashint4`.
fn hashint4(v: i32) -> u32 {
    types::hashfn::hash_bytes(&(v as u32).to_le_bytes())
}

/// The tuples on the bucket and overflow pages of the index file `path`
/// (hash.h `HashPageOpaqueData.hasho_flag`: `LH_OVERFLOW_PAGE`,
/// `LH_BUCKET_PAGE`), lookups or not: what a split left behind in the old
/// bucket and its cleanup missed is counted too.
fn file_tuples(path: &Path) -> usize {
    let f = std::fs::read(path).unwrap();
    f.chunks(8192)
        .filter(|p| u16::from_le_bytes([p[8188], p[8189]]) & 3 != 0)
        .map(|p| {
            let lower = u16::from_le_bytes([p[12], p[13]]) as usize;
            (24..lower)
                .step_by(4)
                .filter(|&o| {
                    let lp = u32::from_le_bytes(p[o..o + 4].try_into().unwrap());
                    (lp >> 15) & 3 != 0 // LP_NORMAL or LP_DEAD
                })
                .count()
        })
        .sum()
}

/// The heap rows `search` gives for key `id` (entries of other keys with
/// the same hash code left out).
fn index_tids(c: &Cluster, ix: &HashIndex, id: i32, ids: &HashMap<Tid, i32>) -> Vec<Tid> {
    hash::search(c, ix, hashint4(id), None)
        .unwrap()
        .into_iter()
        .filter(|t| ids.get(t).is_none_or(|&k| k == id))
        .collect()
}

/// A stopped stock folder `name` with table `h (id int4)` of ids
/// `0..rows` and its hash index `h_id`: the server, the folder, the heap
/// and the index.
fn setup(name: &str, rows: i32) -> Option<(Stock, PathBuf, RelFileLocator, HashIndex)> {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return None;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("{name}-{}", std::process::id()));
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
    let s = Stock {
        bin: bin.clone(),
        dir: dir.clone(),
        port,
    };
    s.start();
    s.psql(&format!(
        "create table h (id int4);
         insert into h select i from generate_series(0, {}) i;
         create index h_id on h using hash (id);
         checkpoint;",
        rows - 1
    ));
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let heap = q("select relfilenode from pg_class where relname = 'h'");
    let rel = q("select relfilenode from pg_class where relname = 'h_id'");
    s.stop();
    let loc = |rel| RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel,
        backend: None,
    };
    let ix = HashIndex {
        loc: loc(rel),
        name: "h_id".into(),
        procid: 450,
        fillfactor: hash::HASH_DEFAULT_FILLFACTOR,
    };
    Some((s, dir, loc(heap), ix))
}

/// VACUUM passes while one writer keeps splitting buckets (unique keys,
/// none deleted; stock's sleep-free `hashbulkdelete` loop, with page
/// jitter). A bucket split after a pass read the metapage is cleaned up
/// by the pass with the split's masks (`hasho_prevblkno` past its
/// `maxbucket`: read the metapage again), else the tuples the split
/// moved stay behind in the old bucket. At rest the index file holds
/// each row once, and each key is found once.
#[test]
fn vacuum_during_splits() {
    let Some((s, dir, _, ix)) = setup("hash-split", 100) else {
        return;
    };
    let ix = Arc::new(ix);
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    c.set_stress_jitter(200);
    const N: i32 = 60_000;
    // index entries only: VACUUM gets no dead rows, splits leave garbage
    let tid = |i: i32| (100_000 + (i / 100) as u32, (i % 100 + 1) as u16);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let writer = {
        let (c, ix, done) = (c.clone(), ix.clone(), Done(done_tx.clone()));
        std::thread::spawn(move || {
            let _done = done;
            for chunk in 0..N / 1000 {
                let x = Transaction::start(&c);
                for i in chunk * 1000..(chunk + 1) * 1000 {
                    hash::insert::insert(&x, &ix, hashint4(1000 + i), tid(i)).unwrap();
                }
                x.commit().unwrap();
            }
        })
    };
    let stop = Arc::new(AtomicBool::new(false));
    let vac = {
        let (c, ix, stop, done) = (c.clone(), ix.clone(), stop.clone(), Done(done_tx.clone()));
        std::thread::spawn(move || {
            let _done = done;
            let mut passes = 0;
            while !stop.load(Ordering::Relaxed) {
                let x = Transaction::start(&c);
                hash::vacuum::bulk_delete(&x, &ix, &HashSet::new()).unwrap();
                x.commit().unwrap();
                passes += 1;
            }
            passes
        })
    };
    (done_rx.recv_timeout(Duration::from_secs(120))).expect("the writer is stuck");
    stop.store(true, Ordering::Relaxed);
    (done_rx.recv_timeout(Duration::from_secs(60))).expect("VACUUM is stuck");
    writer.join().unwrap();
    assert!(vac.join().unwrap() > 0);
    let x = Transaction::start(&c);
    hash::vacuum::bulk_delete(&x, &ix, &HashSet::new()).unwrap();
    x.commit().unwrap();
    for i in (0..N).step_by(7) {
        let got = hash::search(&c, &ix, hashint4(1000 + i), None).unwrap();
        assert_eq!(got.iter().filter(|&&t| t == tid(i)).count(), 1, "key {i}");
    }
    c.shutdown().unwrap();
    drop(c);
    let path = dir.join(format!("base/{}/{}", ix.loc.db, ix.loc.rel));
    assert_eq!(file_tuples(&path), 100 + N as usize, "index tuples at rest");
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Sent when a thread ends, panicking or not (join tells which).
struct Done(std::sync::mpsc::Sender<()>);
impl Drop for Done {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

/// Concurrent hash inserts (bucket splits, overflow pages on long
/// chains of one key, through a small pool) with scans and VACUUM
/// (bucket cleanups and squeezes): writer threads insert and delete
/// rows, two threads look up every permanent key over and over, one
/// VACUUMs heap and index. Every lookup must find its permanent row
/// exactly once (a squeeze or split cleanup under a scan loses or
/// doubles rows); a stuck thread fails the test. At rest the index
/// holds each live row once, and stock's index scans answer like its
/// seqscans.
#[test]
fn concurrent_writers() {
    const PERMANENT: i32 = 300;
    let Some((s, dir, hloc, ix)) = setup("hash-conc", PERMANENT) else {
        return;
    };
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let hdesc = Arc::new(vec![Attr {
        name: "id".into(),
        typid: 23,
        len: 4,
        byval: true,
        align: b'i',
        storage: b'p',
    }]);
    let ix = Arc::new(ix);
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    c.set_stress_jitter(200);
    let rows = |c: &Arc<Cluster>| -> HashMap<Tid, i32> {
        let x = Transaction::start(c);
        let snap = x.snapshot();
        let v = x
            .scan(hloc, &snap)
            .unwrap()
            .map(|r| {
                let r = r.unwrap();
                (
                    r.tid,
                    r.deform(c, &storage::toast::SharedCatalogs, &hdesc)
                        .unwrap()[0]
                        .as_ref()
                        .unwrap()
                        .as_i32(),
                )
            })
            .collect();
        drop(x);
        v
    };
    let first = rows(&c);
    assert_eq!(first.len(), PERMANENT as usize);
    // rows that stay: the first ones, then the writers' committed ones
    let perm: Arc<std::sync::Mutex<Vec<(Tid, i32)>>> =
        Arc::new(std::sync::Mutex::new(first.into_iter().collect()));
    const THREADS: i32 = 6;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut workers = Vec::new();
    for t in 0..THREADS {
        let (c, ix, hdesc, done, perm) = (
            c.clone(),
            ix.clone(),
            hdesc.clone(),
            done_tx.clone(),
            perm.clone(),
        );
        workers.push(std::thread::spawn(move || {
            let mut kept = 0;
            for round in 0..25 {
                let x = Transaction::start(&c);
                let mut tids = Vec::new();
                for k in 0..150 {
                    // half unique keys (splits), half one of 40 keys (long
                    // overflow chains)
                    let id = if k % 2 == 0 {
                        1000 + t * 100_000 + round * 1000 + k
                    } else {
                        100_000_000 + k % 40
                    };
                    let row = vec![Some(Datum::from_i32(id))];
                    let tid = heapam::insert(&x, hloc, &hdesc, &row).unwrap();
                    hash::insert::insert(&x, &ix, hashint4(id), tid).unwrap();
                    tids.push((tid, id));
                }
                x.command_counter_increment().unwrap();
                // most of them go again (dead entries for VACUUM)
                for &(tid, _) in tids.iter().skip(20) {
                    heapam::delete(&x, hloc, tid).unwrap().expect("own row");
                }
                if round % 4 == 3 {
                    drop(x);
                } else {
                    x.commit().unwrap();
                    kept += 20;
                    perm.lock().unwrap().extend(&tids[..20]);
                }
            }
            done.send(()).unwrap();
            kept
        }));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (side_tx, side_rx) = std::sync::mpsc::channel();
    let scanners: Vec<_> = (0..2)
        .map(|_| {
            let (c, ix, stop, perm) = (c.clone(), ix.clone(), stop.clone(), perm.clone());
            let done = Done(side_tx.clone());
            std::thread::spawn(move || {
                let _done = done;
                let mut scans = 0;
                while !stop.load(Ordering::Relaxed) {
                    let rows = perm.lock().unwrap().clone();
                    for (tid, id) in rows {
                        let got = hash::search(&c, &ix, hashint4(id), None).unwrap();
                        let n = got.iter().filter(|&&t| t == tid).count();
                        assert_eq!(n, 1, "key {id}: {tid:?} found {n} times");
                    }
                    scans += 1;
                }
                scans
            })
        })
        .collect();
    let vacuum = move |c: &Arc<Cluster>, ix: &HashIndex| -> f64 {
        let mut removed = 0.0;
        let x = Transaction::start(c);
        let params = storage::vacuumlazy::Params {
            index_cleanup: Some(true),
            nindexes: 1,
            old_rel_pages: 0,
            old_rel_tuples: 0.0,
            ..Default::default()
        };
        let mut bulk = |gone: &HashSet<Tid>| -> storage::Result<()> {
            removed += hash::vacuum::bulk_delete(&x, ix, gone)?.tuples_removed;
            Ok(())
        };
        storage::vacuumlazy::vacuum_heap(&x, hloc, &params, &mut bulk).unwrap();
        x.commit().unwrap();
        removed
    };
    let vac = {
        let (c, ix, stop) = (c.clone(), ix.clone(), stop.clone());
        let done = Done(side_tx.clone());
        std::thread::spawn(move || {
            let _done = done;
            let mut removed = 0.0;
            while !stop.load(Ordering::Relaxed) {
                removed += vacuum(&c, &ix);
            }
            removed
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
    assert!(vac.join().unwrap() > 0.0, "VACUUM removed nothing");
    let kept: i32 = workers.into_iter().map(|h| h.join().unwrap()).sum();
    // at rest, after a last VACUUM: each live row in the index once
    vacuum(&c, &ix);
    let live = rows(&c);
    assert_eq!(live.len(), (PERMANENT + kept) as usize);
    let mut by_id: HashMap<i32, HashSet<Tid>> = HashMap::new();
    for (&t, &id) in &live {
        by_id.entry(id).or_default().insert(t);
    }
    for (&id, want) in &by_id {
        let got = index_tids(&c, &ix, id, &live);
        let set: HashSet<Tid> = got.iter().copied().collect();
        assert_eq!(set.len(), got.len(), "key {id}: a tid twice in the index");
        assert_eq!(&set, want, "key {id}");
    }
    c.shutdown().unwrap();
    drop(c);
    // and nothing else: the tuples splits moved away are gone from the
    // old buckets (VACUUM's split cleanup with the masks of the split,
    // not of an older metapage copy)
    let path = dir.join(format!("base/{}/{}", ix.loc.db, ix.loc.rel));
    assert_eq!(file_tuples(&path), live.len(), "index tuples at rest");
    s.start();
    assert_eq!(q("select count(*) from h"), (PERMANENT + kept) as u32);
    let join = "select count(*) from (select i from generate_series(0, 400) i
                union all select i from generate_series(100000000, 100000039) i
                union all select 1000 + t * 100000 + r * 1000 + k
                  from generate_series(0, 5) t, generate_series(0, 24) r,
                       generate_series(0, 149, 2) k) ids join h on h.id = ids.i";
    let seq = s.psql(&format!(
        "set enable_indexscan = off; set enable_bitmapscan = off; {join}"
    ));
    let idx = s.psql(&format!(
        "set enable_seqscan = off; set enable_bitmapscan = off; set enable_hashjoin = off; set enable_mergejoin = off; {join}"
    ));
    let plan = s.psql(&format!(
        "set enable_seqscan = off; set enable_bitmapscan = off; set enable_hashjoin = off; set enable_mergejoin = off; explain {join}"
    ));
    assert!(plan.contains("h_id"), "{plan}");
    assert_eq!(
        seq.trim_start_matches("SET\nSET\n"),
        idx.trim_start_matches("SET\nSET\nSET\nSET\n")
    );
    assert_eq!(
        seq.trim_start_matches("SET\nSET\n").trim(),
        (PERMANENT + kept).to_string()
    );
    s.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
