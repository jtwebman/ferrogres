//! SP-GiST under concurrent writers, scans and VACUUM (text_ops), checked
//! afterwards by stock. Skips when the stock binaries aren't built.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use storage::gist::scan::{KeyTest, ScanKey};
use storage::spgist::{self, SpgIndex};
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

fn key(id: i32) -> Vec<u8> {
    // shared prefixes (inner tuples, prefix splits), long chains of
    // near keys on leaf pages (picksplits, moved chains: redirects)
    format!(
        "k{:02}/{:05}/{}",
        id % 37,
        id,
        "x".repeat((id % 7) as usize)
    )
    .into_bytes()
}

fn eq(c: &Cluster, ix: &SpgIndex, k: &[u8]) -> Vec<Tid> {
    let key = ScanKey {
        attno: 1,
        test: KeyTest::Op {
            strategy: 3,
            subtype: 25,
            arg: Datum::from_bytes(k),
        },
    };
    spgist::scan::search(c, ix, &[key], &[], false)
        .unwrap()
        .into_iter()
        .map(|h| h.tid)
        .collect()
}

/// Concurrent SP-GiST inserts (prefix splits, picksplits and moved leaf
/// chains, leaving redirects) with scans and VACUUM (which turns old
/// redirects into placeholders and follows new ones), through a small
/// pool: writer threads insert and delete rows, two threads look up
/// every permanent key and walk the whole index over and over, each
/// under a snapshot (which keeps the redirects it may still follow), one
/// VACUUMs heap and index. Each lookup must find its row once and each
/// walk every permanent row; a stuck thread fails the test. At rest each
/// live row is in the index once, and stock's index scans answer like
/// its seqscans.
#[test]
fn concurrent_writers() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("spgist-conc-{}", std::process::id()));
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
        "create table s (t text);
         insert into s select format('k%s/%s/%s', lpad((i % 37)::text, 2, '0'),
           lpad(i::text, 5, '0'), repeat('x', i % 7)) from generate_series(0, {}) i;
         create index s_t on s using spgist (t);
         checkpoint;",
        PERMANENT - 1
    ));
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let heap = q("select relfilenode from pg_class where relname = 's'");
    let rel = q("select relfilenode from pg_class where relname = 's_t'");
    s.stop();
    let loc = |rel| RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel,
        backend: None,
    };
    let hloc = loc(heap);
    let text = Attr {
        name: "t".into(),
        typid: 25,
        len: -1,
        byval: false,
        align: b'i',
        storage: b'x',
    };
    let hdesc = Arc::new(vec![text.clone()]);
    let ops: Arc<dyn types::spgist::SpgOpclass> =
        types::spgist::opclass("spg_text_config").unwrap().into();
    let ix = Arc::new(SpgIndex {
        loc: loc(rel),
        name: "s_t".into(),
        atts: vec![text],
        key_varlena: true,
        config: ops.config(),
        ops,
        fillfactor: spgist::DEFAULT_FILLFACTOR,
    });
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    c.set_stress_jitter(200);
    let rows = |c: &Arc<Cluster>| -> HashMap<Tid, Vec<u8>> {
        let x = Transaction::start(c);
        let snap = x.snapshot();
        let v = x
            .scan(hloc, &snap)
            .unwrap()
            .map(|r| {
                let r = r.unwrap();
                let t = r
                    .deform(c, &storage::toast::SharedCatalogs, &hdesc)
                    .unwrap()[0]
                    .clone()
                    .unwrap();
                (r.tid, t.as_bytes().to_vec())
            })
            .collect();
        drop(x);
        v
    };
    let first = rows(&c);
    assert_eq!(first.len(), PERMANENT as usize);
    // rows that stay: the first ones, then the writers' committed ones
    let perm = Arc::new(Mutex::new(first.into_iter().collect::<Vec<_>>()));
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
            for round in 0..50 {
                let x = Transaction::start(&c);
                let mut tids = Vec::new();
                for k in 0..120 {
                    let id = 1000 + t * 10_000 + round * 120 + k;
                    let v = Some(Datum::from_bytes(key(id)));
                    let tid = heapam::insert(&x, hloc, &hdesc, std::slice::from_ref(&v)).unwrap();
                    spgist::insert::insert(&x, &ix, &[v], tid).unwrap();
                    tids.push((tid, key(id)));
                }
                x.command_counter_increment().unwrap();
                // most of them go again (dead entries for VACUUM)
                for (tid, _) in tids.iter().skip(15) {
                    heapam::delete(&x, hloc, *tid).unwrap().expect("own row");
                }
                if round % 4 == 3 {
                    drop(x);
                } else {
                    x.commit().unwrap();
                    kept += 15;
                    perm.lock().unwrap().extend(tids[..15].iter().cloned());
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
    let scanners: Vec<_> = (0..2)
        .map(|_| {
            let (c, ix, stop, perm) = (c.clone(), ix.clone(), stop.clone(), perm.clone());
            let done = Done(side_tx.clone());
            std::thread::spawn(move || {
                let _done = done;
                let mut scans = 0;
                while !stop.load(Ordering::Relaxed) {
                    let rows = perm.lock().unwrap().clone();
                    // a scan's snapshot keeps the redirects it may follow
                    let x = Transaction::start(&c);
                    let _snap = x.snapshot();
                    let all: HashSet<Tid> = spgist::scan::search(&c, &ix, &[], &[], false)
                        .unwrap()
                        .into_iter()
                        .map(|h| h.tid)
                        .collect();
                    for (tid, _) in &rows {
                        assert!(all.contains(tid), "walk lost {tid:?}");
                    }
                    for (tid, k) in rows.iter().step_by(5) {
                        let got = eq(&c, &ix, k);
                        let n = got.iter().filter(|&t| t == tid).count();
                        assert_eq!(n, 1, "{tid:?} found {n} times");
                    }
                    drop(x);
                    scans += 1;
                }
                scans
            })
        })
        .collect();
    let vacuum = move |c: &Arc<Cluster>, ix: &SpgIndex| -> usize {
        let mut removed = 0;
        let x = Transaction::start(c);
        let params = storage::vacuumlazy::Params {
            index_cleanup: Some(true),
            nindexes: 1,
            old_rel_pages: 0,
            old_rel_tuples: 0.0,
            ..Default::default()
        };
        let mut bulk = |gone: &HashSet<Tid>| -> storage::Result<()> {
            removed += gone.len();
            spgist::vacuum::bulk_delete(&x, ix, gone)?;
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
            let mut removed = 0;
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
    assert!(vac.join().unwrap() > 0, "VACUUM removed nothing");
    let kept: i32 = workers.into_iter().map(|h| h.join().unwrap()).sum();
    // at rest, after a last VACUUM: each live row in the index once
    vacuum(&c, &ix);
    let live = rows(&c);
    assert_eq!(live.len(), (PERMANENT + kept) as usize);
    let all = spgist::scan::search(&c, &ix, &[], &[], false).unwrap();
    let set: HashSet<Tid> = all.iter().map(|h| h.tid).collect();
    assert_eq!(set.len(), all.len(), "a tid twice in the index");
    assert_eq!(set, live.keys().copied().collect::<HashSet<_>>());
    for (tid, k) in &live {
        assert_eq!(eq(&c, &ix, k), vec![*tid]);
    }
    c.shutdown().unwrap();
    drop(c);
    s.start();
    assert_eq!(q("select count(*) from s"), (PERMANENT + kept) as u32);
    for q in [
        "select count(*) from s where t = 'k05/01005/xxxxx'",
        "select count(*) from s where t >= 'k10' and t < 'k20'",
        "select count(*) from s where t ^@ 'k3'",
    ] {
        let seq = s.psql(q);
        let idx = s.psql(&format!(
            "set enable_seqscan = off; set enable_bitmapscan = off; {q}"
        ));
        assert_eq!(seq, idx.trim_start_matches("SET\nSET\n"), "{q}");
        let plan = s.psql(&format!(
            "set enable_seqscan = off; set enable_bitmapscan = off; explain {q}"
        ));
        assert!(plan.contains("s_t"), "{plan}");
    }
    s.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// VACUUM passes while one writer keeps moving leaf chains (inserts
/// into full leaf pages: moveLeafs and picksplits leave redirects),
/// with page jitter. Half the entries count as dead (their TIDs are in
/// every pass's set). A chain moved during a pass from a page ahead of
/// it to one behind it leaves a redirect newer than the pass's horizon,
/// which the pass must follow (`spgAddPendingTID`): after each pass no
/// dead entry inserted before it began may be left.
#[test]
fn vacuum_follows_new_redirects() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("spgist-redir-{}", std::process::id()));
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
    s.psql("create table s (t text); create index s_t on s using spgist (t); checkpoint;");
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let rel = q("select relfilenode from pg_class where relname = 's_t'");
    s.stop();
    let text = Attr {
        name: "t".into(),
        typid: 25,
        len: -1,
        byval: false,
        align: b'i',
        storage: b'x',
    };
    let ops: Arc<dyn types::spgist::SpgOpclass> =
        types::spgist::opclass("spg_text_config").unwrap().into();
    let ix = Arc::new(SpgIndex {
        loc: RelFileLocator {
            spc: storage::smgr::DEFAULT_TABLESPACE,
            db,
            rel,
            backend: None,
        },
        name: "s_t".into(),
        atts: vec![text],
        key_varlena: true,
        config: ops.config(),
        ops,
        fillfactor: spgist::DEFAULT_FILLFACTOR,
    });
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    c.set_stress_jitter(200);
    const N: i32 = 40_000;
    // index entries only; the odd ones are dead
    let tid = |i: i32| (100_000 + (i / 100) as u32, (i % 100 + 1) as u16);
    let dead: Arc<HashSet<Tid>> = Arc::new((1..N).step_by(2).map(tid).collect());
    // entries inserted so far
    let inserted = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    struct Done(std::sync::mpsc::Sender<()>);
    impl Drop for Done {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let writer = {
        let (c, ix, inserted) = (c.clone(), ix.clone(), inserted.clone());
        let done = Done(done_tx.clone());
        std::thread::spawn(move || {
            let _done = done;
            for chunk in 0..N / 500 {
                let x = Transaction::start(&c);
                // an xid, as every inserter has (the redirects carry it)
                x.xid().unwrap();
                for i in chunk * 500..(chunk + 1) * 500 {
                    let v = Some(Datum::from_bytes(key(i)));
                    spgist::insert::insert(&x, &ix, &[v], tid(i)).unwrap();
                    inserted.store(i + 1, Ordering::Release);
                }
                x.commit().unwrap();
            }
        })
    };
    let stop = Arc::new(AtomicBool::new(false));
    let vac = {
        let (c, ix, stop, dead) = (c.clone(), ix.clone(), stop.clone(), dead.clone());
        let done = Done(done_tx.clone());
        std::thread::spawn(move || {
            let _done = done;
            let mut passes = 0;
            while !stop.load(Ordering::Relaxed) {
                let before = inserted.load(Ordering::Acquire);
                let x = Transaction::start(&c);
                spgist::vacuum::bulk_delete(&x, &ix, &dead).unwrap();
                x.commit().unwrap();
                let left: Vec<Tid> = spgist::scan::search(&c, &ix, &[], &[], false)
                    .unwrap()
                    .into_iter()
                    .map(|h| h.tid)
                    .filter(|t| {
                        dead.contains(t) && ((t.0 - 100_000) * 100 + t.1 as u32 - 1) < before as u32
                    })
                    .collect();
                assert!(
                    left.is_empty(),
                    "pass {passes} left {} dead entries: {:?}",
                    left.len(),
                    &left[..left.len().min(5)]
                );
                passes += 1;
            }
            passes
        })
    };
    (done_rx.recv_timeout(Duration::from_secs(120))).expect("the writer or VACUUM is stuck");
    stop.store(true, Ordering::Relaxed);
    (done_rx.recv_timeout(Duration::from_secs(60))).expect("VACUUM is stuck");
    writer.join().unwrap();
    assert!(vac.join().unwrap() > 0);
    c.shutdown().unwrap();
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}
