//! Btree indexes against stock 19.0: stock builds indexes on a table; we
//! build the same indexes from the same heap and must write the same bytes.
//! Then the same rows are inserted by stock (in a copy of the folder) and
//! by us (heap + every index): the index files must match again, and stock
//! must accept ours (amcheck's `bt_index_parent_check` with
//! `heapallindexed`, and index scans returning what a seqscan does).
//! Skips when the stock binaries aren't built.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use storage::nbtree::scan::BtScan;
use storage::nbtree::{self, BtIndex, KeyCol};
use storage::{Attr, Cluster, Fork, RelFileLocator, Transaction, heapam};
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

/// An index as stock describes it, plus the heap columns it covers.
struct Ix {
    bt: BtIndex,
    heap_cols: Vec<usize>,
    rel: u32,
}

fn attrs(s: &Stock, rel: &str) -> Vec<Attr> {
    s.psql(&format!("select attname, atttypid, attlen, attbyval, attalign, attstorage from pg_attribute where attrelid = '{rel}'::regclass and attnum > 0 order by attnum"))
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
        .collect()
}

fn cmp_for(typid: u32) -> types::Builtin {
    types::builtin(match typid {
        23 => "btint4cmp",
        20 => "btint8cmp",
        25 => "bttextcmp",
        _ => panic!("type {typid}"),
    })
    .unwrap()
}

fn describe(s: &Stock, db: u32, name: &str) -> Ix {
    let info = s.psql(&format!("select c.relfilenode, i.indkey, i.indoption, i.indisunique, i.indnkeyatts, coalesce(array_to_string(c.reloptions, ','), '') from pg_class c join pg_index i on i.indexrelid = c.oid where c.relname = '{name}'"));
    let f: Vec<&str> = info.trim().split('|').collect();
    let heap_cols: Vec<usize> = f[1].split(' ').map(|v| v.parse().unwrap()).collect();
    let opts: Vec<i16> = f[2].split(' ').map(|v| v.parse().unwrap()).collect();
    let nkey: usize = f[4].parse().unwrap();
    let atts = attrs(s, name);
    let keys = (0..nkey)
        .map(|i| KeyCol {
            cmp: cmp_for(atts[i].typid).into(),
            desc: opts[i] & 1 != 0,
            nulls_first: opts[i] & 2 != 0,
        })
        .collect();
    let rel: u32 = f[0].parse().unwrap();
    Ix {
        bt: BtIndex {
            loc: RelFileLocator {
                spc: storage::smgr::DEFAULT_TABLESPACE,
                db,
                rel,
                backend: None,
            },
            name: name.into(),
            heap_name: "t".into(),
            atts,
            keys,
            unique: f[3] == "t",
            nulls_not_distinct: false,
            enc: "UTF8",
            shapes: None,
            fillfactor: if f[5].contains("fillfactor=50") {
                50
            } else {
                90
            },
            deduplicate: !f[5].contains("deduplicate_items=off"),
        },
        heap_cols,
        rel,
    }
}

const SETUP: &str = "
create table t (a int4, b text, c int8, d int4);
insert into t select i % 1000, 'val' || (i % 377), i, case when i % 10 = 0 then null else i % 7 end
  from generate_series(1, 20000) i;
create index t_a on t (a);
create index t_b on t (b collate \"C\");
create index t_ad on t (a, d desc nulls first);
create unique index t_c on t (c);
create index t_cf on t (c) with (fillfactor = 50, deduplicate_items = off);
create index t_inc on t (d) include (a);
checkpoint;";

const INDEXES: [&str; 6] = ["t_a", "t_b", "t_ad", "t_c", "t_cf", "t_inc"];

/// The rows both sides insert after the build, out of order.
fn new_row(i: i64) -> Vec<Option<Datum>> {
    let a = ((i * 7919) % 3000) as i32;
    let d = (i % 11 != 0).then(|| Datum::from_i32((i % 13) as i32));
    vec![
        Some(Datum::from_i32(a)),
        Some(Datum::from_bytes(
            format!("v{}", (i * 31) % 500).into_bytes(),
        )),
        Some(Datum::from_i64(100_000 + (i * 7919) % 30_000)),
        d,
    ]
}
const NEW_ROWS: &str = "insert into t select (i * 7919) % 3000, 'v' || ((i * 31) % 500), 100000 + (i * 7919) % 30000, case when i % 11 = 0 then null else i % 13 end from generate_series(1, 30000) i;";

fn file(dir: &Path, db: u32, rel: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let base = dir.join(format!("base/{db}/{rel}"));
    out.extend(std::fs::read(&base).unwrap());
    for seg in 1.. {
        match std::fs::read(format!("{}.{seg}", base.display())) {
            Ok(b) => out.extend(b),
            Err(_) => break,
        }
    }
    out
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

fn values(ix: &Ix, row: &[Option<Datum>]) -> Vec<Option<Datum>> {
    ix.heap_cols.iter().map(|&c| row[c - 1].clone()).collect()
}

#[test]
fn builds_and_inserts_match_stock() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let ours = root.join(format!("nbtree-ours-{}", std::process::id()));
    let theirs = root.join(format!("nbtree-stock-{}", std::process::id()));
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
    let db: u32 = s
        .psql("select oid from pg_database where datname = 'postgres'")
        .trim()
        .parse()
        .unwrap();
    let heap: u32 = s
        .psql("select relfilenode from pg_class where relname = 't'")
        .trim()
        .parse()
        .unwrap();
    let hdesc = attrs(&s, "t");
    let ixs: Vec<Ix> = INDEXES.iter().map(|n| describe(&s, db, n)).collect();
    s.stop();
    run(Command::new("cp").arg("-R").arg(&ours).arg(&theirs));
    let hloc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel: heap,
        backend: None,
    };

    // 1. Our builds from stock's heap = stock's builds.
    let c = Arc::new(Cluster::open(&ours).unwrap());
    let x = Transaction::start(&c);
    let mut rows = Vec::new();
    nbtree::build::heap_scan(&x, hloc, "t", None, |tid, t, alive| {
        rows.push((
            tid,
            t.deform(&c, &storage::toast::SharedCatalogs, &hdesc)?,
            alive,
        ));
        Ok(())
    })
    .unwrap();
    assert_eq!(rows.len(), 20000);
    for (i, ix) in ixs.iter().enumerate() {
        let mut bt = ix.bt.clone();
        bt.loc.rel = 900_000 + i as u32;
        c.smgr.create(&bt.loc, Fork::Main).unwrap();
        let tuples = rows
            .iter()
            .map(|(tid, r, alive)| nbtree::build::BuildTuple {
                tid: *tid,
                values: values(ix, r),
                alive: *alive,
            })
            .collect();
        // int4, int8 and "C" text: all equalimage, unless INCLUDE columns.
        let allequalimage = bt.atts.len() == bt.keys.len();
        let n = nbtree::build::build(&c, &bt, allequalimage, tuples, &|_| panic!("dup")).unwrap();
        assert_eq!(n, 20000.0);
    }
    drop(x);

    // 2. The same new rows, by us into ours and by stock into its copy.
    let x = Transaction::start(&c);
    for i in 1..=30000 {
        let row = new_row(i);
        let tid = heapam::insert(&x, hloc, &hdesc, &row).unwrap();
        for ix in &ixs {
            nbtree::insert::insert(
                &x,
                &ix.bt,
                hloc,
                &values(ix, &row),
                tid,
                ix.bt.unique,
                &|| panic!("unexpected duplicate in {}", ix.bt.name),
            )
            .unwrap();
        }
    }
    x.commit().unwrap();
    // Our scans of the result: forward and backward, ASC and DESC columns.
    let all_a: Vec<i32> = rows
        .iter()
        .map(|r| r.1[0].as_ref().unwrap().as_i32())
        .chain((1..=30000).map(|i: i32| (i * 7919) % 3000))
        .collect();
    let want = all_a.iter().filter(|a| (100..=200).contains(*a)).count();
    use nbtree::scan::{BT_EQUAL, BT_GREATER_EQUAL, BT_LESS_EQUAL, ScanKey};
    let key = |attno, strategy, v: i32| ScanKey {
        attno,
        strategy,
        arg: Some(Datum::from_i32(v)),
        cmp: types::builtin("btint4cmp").unwrap().into(),
    };
    for backward in [false, true] {
        let keys = vec![key(1, BT_GREATER_EQUAL, 100), key(1, BT_LESS_EQUAL, 200)];
        let got: Vec<_> = BtScan::new(&c, &ixs[0].bt, keys, backward)
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(got.len(), want, "t_a backward={backward}");
        let a: Vec<i32> = got
            .iter()
            .map(|(_, t)| {
                nbtree::deform(t, &ixs[0].bt.atts, 1).unwrap()[0]
                    .as_ref()
                    .unwrap()
                    .as_i32()
            })
            .collect();
        assert!(
            a.windows(2)
                .all(|w| if backward { w[0] >= w[1] } else { w[0] <= w[1] })
        );
        // t_ad (a, d desc nulls first): a = 5, in index order.
        let got: Vec<Option<i32>> =
            BtScan::new(&c, &ixs[2].bt, vec![key(1, BT_EQUAL, 5)], backward)
                .map(|r| {
                    nbtree::deform(&r.unwrap().1, &ixs[2].bt.atts, 2).unwrap()[1]
                        .as_ref()
                        .map(|d| d.as_i32())
                })
                .collect();
        assert_eq!(got.len(), all_a.iter().filter(|&&a| a == 5).count());
        let mut sorted = got.clone();
        sorted.sort_by(|x, y| match (x, y) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, _) => std::cmp::Ordering::Less,
            (_, None) => std::cmp::Ordering::Greater,
            (Some(x), Some(y)) => y.cmp(x),
        });
        if backward {
            sorted.reverse();
        }
        assert_eq!(got, sorted);
    }
    // Starting on a hinted leaf (BtScan::near) finds what a descent does,
    // whichever block the hint names: the last scan's leaf, or any other.
    use nbtree::scan::{BT_GREATER, BT_LESS};
    use storage::Tid;
    let nblocks = c.nblocks(ixs[0].bt.loc).unwrap();
    let mut last = None;
    for v in (0..3000).step_by(41) {
        for (lo, hi) in [(BT_GREATER_EQUAL, BT_LESS_EQUAL), (BT_GREATER, BT_LESS)] {
            for backward in [false, true] {
                let keys = vec![key(1, lo, v), key(1, hi, v + 3)];
                let scan = |hint| {
                    let mut s = BtScan::new(&c, &ixs[0].bt, keys.clone(), backward).near(hint);
                    let got: Vec<Tid> = s.by_ref().map(|r| r.unwrap().0).collect();
                    (got, s.leaf())
                };
                let (want, leaf) = scan(None);
                for hint in [last, Some(1), Some(v as u32 % nblocks), Some(nblocks - 1)] {
                    assert_eq!(
                        scan(hint).0,
                        want,
                        "v={v} backward={backward} hint={hint:?}"
                    );
                }
                last = leaf;
            }
        }
    }
    // A duplicate of a live row is refused.
    let x = Transaction::start(&c);
    let row = new_row(5);
    let tid = heapam::insert(&x, hloc, &hdesc, &row).unwrap();
    let t_c = &ixs[3];
    let err = nbtree::insert::insert(&x, &t_c.bt, hloc, &values(t_c, &row), tid, true, &|| {
        errors::error!(errors::sqlstate::UNIQUE_VIOLATION, "dup")
    })
    .unwrap_err();
    assert_eq!(err.code, errors::sqlstate::UNIQUE_VIOLATION);
    drop(x); // abort
    c.shutdown().unwrap();
    drop(c);

    for (i, ix) in ixs.iter().enumerate() {
        let built = file(&ours, db, 900_000 + i as u32);
        let name = format!("build of {}", ix.bt.name);
        same_pages(&name, &built, &file(&theirs, db, ix.rel));
    }
    let st = Stock::at(&bin, theirs.clone());
    st.start();
    st.psql(NEW_ROWS);
    st.psql("checkpoint");
    st.stop();
    for ix in &ixs {
        let name = format!("inserts into {}", ix.bt.name);
        same_pages(&name, &file(&ours, db, ix.rel), &file(&theirs, db, ix.rel));
    }

    // 3. Stock checks our files and uses them.
    s.start();
    s.psql("create extension amcheck");
    for n in INDEXES {
        s.psql(&format!("select bt_index_parent_check('{n}', true, true)"));
    }
    let q = "select count(*), sum(c), count(d) from t where a between 100 and 200";
    let seq = s.psql(q);
    let idx = s.psql(&format!(
        "set enable_seqscan = off; set enable_bitmapscan = off; {q}"
    ));
    assert_eq!(seq, idx.trim_start_matches("SET\n"));
    let plan = s.psql(&format!(
        "set enable_seqscan = off; set enable_bitmapscan = off; explain {q}"
    ));
    assert!(plan.contains("Index"), "{plan}");
    s.stop();
    let _ = std::fs::remove_dir_all(&ours);
    let _ = std::fs::remove_dir_all(&theirs);
}

/// Concurrent writers on one heap and btree through a small pool: eight
/// threads insert, update (never HOT) and delete their own rows and
/// update shared ones (locked in id order, so no heavyweight deadlock),
/// while checkpoints run. A stuck writer fails the test. Afterwards every
/// visible row is found through the index under its tid, the counts and
/// the shared rows' sums add up, and stock's amcheck (heapallindexed,
/// verify_heapam) accepts the files.
#[test]
fn concurrent_writers() {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use storage::Tid;
    use storage::heapam::LockMode;
    use storage::lmgr::{Wait, WaitPolicy};
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("nbtree-conc-{}", std::process::id()));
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
        "create extension amcheck;
         create table w (id int4, v int4, pad text);
         insert into w select i, 0, repeat('x', 100) from generate_series(0, 49) i;
         create index w_id on w (id);
         checkpoint;",
    );
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let heap = q("select relfilenode from pg_class where relname = 'w'");
    let hdesc = attrs(&s, "w");
    let ix = describe(&s, db, "w_id");
    s.stop();
    let hloc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel: heap,
        backend: None,
    };
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    let int = |d: &Option<Datum>| d.as_ref().unwrap().as_i32();
    // The shared rows (ids below 1000) as stock left them.
    let shared: Vec<(i32, Tid)> = {
        let x = Transaction::start(&c);
        let snap = x.snapshot();
        let mut v: Vec<_> = (x.scan(hloc, &snap).unwrap())
            .map(|r| r.unwrap())
            .map(|r| {
                (
                    int(&r
                        .deform(&c, &storage::toast::SharedCatalogs, &hdesc)
                        .unwrap()[0]),
                    r.tid,
                )
            })
            .collect();
        v.sort();
        v
    };
    let shared = Arc::new(shared);
    const THREADS: i32 = 8;
    const ROUNDS: i32 = 60;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut workers = Vec::new();
    for t in 0..THREADS {
        let (c, hdesc, bt) = (c.clone(), hdesc.clone(), ix.bt.clone());
        let (shared, done) = (shared.clone(), done_tx.clone());
        workers.push(std::thread::spawn(move || {
            let row = |id: i32, v: i32| {
                vec![
                    Some(Datum::from_i32(id)),
                    Some(Datum::from_i32(v)),
                    Some(Datum::from_bytes(
                        format!("{:0>120}", id * 7 + v).into_bytes(),
                    )),
                ]
            };
            let cancel = AtomicBool::new(false);
            let w = Wait {
                cancel: &cancel,
                lock_timeout: 0,
                rel: "w",
            };
            let index = |x: &Transaction, id: i32, tid| {
                let key = [Some(Datum::from_i32(id))];
                nbtree::insert::insert(x, &bt, hloc, &key, tid, false, &|| panic!("unique"))
                    .unwrap()
            };
            // own rows: id -> (tid, v); committed shared increments
            let mut live: HashMap<i32, (Tid, i32)> = HashMap::new();
            let mut bumps = 0;
            let mut next = 1000 + t * 100_000;
            let mut rng = t as u64 * 2654435761 + 1;
            let mut rand = |n: usize| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                (rng % n as u64) as usize
            };
            for round in 0..ROUNDS {
                let x = Transaction::start(&c);
                let mut mine = live.clone();
                for _ in 0..15 {
                    let tid = heapam::insert(&x, hloc, &hdesc, &row(next, 0)).unwrap();
                    index(&x, next, tid);
                    mine.insert(next, (tid, 0));
                    next += 1;
                }
                x.command_counter_increment().unwrap();
                let mut ids: Vec<i32> = mine.keys().copied().collect();
                ids.sort();
                for _ in 0..8 {
                    let id = ids[rand(ids.len())];
                    let Some(&(tid, v)) = mine.get(&id) else {
                        continue;
                    };
                    let new = row(id, v + 1);
                    let r =
                        heapam::update_wait(&x, Some(&w), hloc, tid, &hdesc, &new, false, false);
                    let new = r.unwrap().expect("own row");
                    index(&x, id, new);
                    mine.insert(id, (new, v + 1));
                    x.command_counter_increment().unwrap();
                }
                for _ in 0..4 {
                    let id = ids[rand(ids.len())];
                    if let Some((tid, _)) = mine.remove(&id) {
                        heapam::delete(&x, hloc, tid).unwrap().expect("own row");
                    }
                }
                x.command_counter_increment().unwrap();
                // up to two shared rows, lower id first
                let (a, b) = (rand(shared.len()), rand(shared.len()));
                let mut pick = vec![a.min(b), a.max(b)];
                pick.dedup();
                let n = pick.len();
                for i in pick {
                    let (id, first) = shared[i];
                    let (cid, mode) = (x.command_id(false), LockMode::NoKeyExclusive);
                    let tid =
                        heapam::lock_latest(&x, &w, WaitPolicy::Block, hloc, first, mode, cid)
                            .unwrap()
                            .expect("shared rows are only updated");
                    let old = heapam::read_tuple(&c, hloc, tid).unwrap().unwrap();
                    let v = int(&old
                        .deform(&c, &storage::toast::SharedCatalogs, &hdesc)
                        .unwrap()[1]);
                    x.command_counter_increment().unwrap();
                    let new = row(id, v + 1);
                    let new =
                        heapam::update_wait(&x, Some(&w), hloc, tid, &hdesc, &new, false, false)
                            .unwrap()
                            .expect("locked");
                    index(&x, id, new);
                    x.command_counter_increment().unwrap();
                }
                if round % 7 == 3 {
                    drop(x); // abort: nothing changes
                } else {
                    x.commit().unwrap();
                    live = mine;
                    bumps += n;
                }
            }
            done.send(()).unwrap();
            (live, bumps)
        }));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let ck = {
        let (c, stop) = (c.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                c.checkpoint().unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    for _ in 0..THREADS {
        (done_rx.recv_timeout(Duration::from_secs(300))).expect("a writer is stuck (deadlock?)");
    }
    stop.store(true, Ordering::Relaxed);
    ck.join().unwrap();
    let (mut want, mut bumps) = (HashMap::new(), 0);
    for h in workers {
        let (live, b) = h.join().unwrap();
        want.extend(live.into_iter().map(|(id, (_, v))| (id, v)));
        bumps += b;
    }
    // Every own row as its thread left it, every shared row once, each
    // found through the index under its tid.
    let x = Transaction::start(&c);
    let snap = x.snapshot();
    let seen: Vec<(Tid, i32, i32)> = (x.scan(hloc, &snap).unwrap())
        .map(|r| r.unwrap())
        .map(|r| {
            let d = r
                .deform(&c, &storage::toast::SharedCatalogs, &hdesc)
                .unwrap();
            (r.tid, int(&d[0]), int(&d[1]))
        })
        .collect();
    let in_index: HashSet<(Tid, i32)> = (BtScan::new(&c, &ix.bt, vec![], false))
        .map(|r| r.unwrap())
        .map(|(tid, t)| (tid, int(&nbtree::deform(&t, &ix.bt.atts, 1).unwrap()[0])))
        .collect();
    for &(tid, id, v) in &seen {
        assert!(
            in_index.contains(&(tid, id)),
            "row {id} at {tid:?} not in the index"
        );
        if id >= 1000 {
            assert_eq!(want.get(&id), Some(&v), "row {id}");
        }
    }
    let own = seen.iter().filter(|r| r.1 >= 1000).count();
    assert_eq!(own, want.len());
    let sh: Vec<_> = seen.iter().filter(|r| r.1 < 1000).collect();
    assert_eq!(sh.len(), shared.len());
    assert_eq!(sh.iter().map(|r| r.2 as usize).sum::<usize>(), bumps);
    drop(x);
    c.shutdown().unwrap();
    drop(c);
    s.start();
    s.psql("select bt_index_check('w_id', true)");
    assert_eq!(
        s.psql("select count(*) from verify_heapam('w')").trim(),
        "0"
    );
    let n: usize = s.psql("select count(*) from w").trim().parse().unwrap();
    assert_eq!(n, want.len() + shared.len());
    s.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Btree VACUUM with inserts, deletes and scans running: writer threads
/// insert batches of ids and later delete whole batches (so leaves empty
/// out and are deleted), one thread VACUUMs heap and index over and over,
/// two scan the index forward and backward. Every scan must see the
/// permanent rows exactly once and in key order (page deletion and splits
/// under it); a stuck thread fails the test. Afterwards every visible row
/// is in the index under its tid, and stock's amcheck accepts the files.
#[test]
fn concurrent_vacuum() {
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use storage::Tid;
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("nbtree-vac-{}", std::process::id()));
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
    const PERMANENT: i32 = 2000;
    let s = Stock::at(&bin, dir.clone());
    s.start();
    s.psql(&format!(
        "create extension amcheck;
         create table v (id int4, pad text);
         insert into v select i, 'p' from generate_series(0, {}) i;
         create index v_id on v (id);
         checkpoint;",
        PERMANENT - 1
    ));
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let heap = q("select relfilenode from pg_class where relname = 'v'");
    let hdesc = attrs(&s, "v");
    let ix = describe(&s, db, "v_id");
    s.stop();
    let hloc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db,
        rel: heap,
        backend: None,
    };
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(128);
    let int = |d: &Option<Datum>| d.as_ref().unwrap().as_i32();
    /// VACUUM of heap and index; the index pages it deleted.
    fn vacuum(c: &Arc<Cluster>, hloc: RelFileLocator, bt: &BtIndex) -> u32 {
        let x = Transaction::start(c);
        let params = storage::vacuumlazy::Params {
            index_cleanup: Some(true),
            nindexes: 1,
            old_rel_pages: 0,
            old_rel_tuples: 0.0,
            ..Default::default()
        };
        let mut stats = None;
        let mut bulk = |gone: &HashSet<Tid>| -> storage::Result<()> {
            stats = Some(nbtree::vacuum::bulk_delete(&x, bt, gone, stats)?);
            Ok(())
        };
        let out = storage::vacuumlazy::vacuum_heap(&x, hloc, &params, &mut bulk).unwrap();
        let s = nbtree::vacuum::cleanup(&x, bt, stats, out.new_rel_tuples, true).unwrap();
        x.commit().unwrap();
        s.map_or(0, |s| s.pages_newly_deleted)
    }
    const THREADS: i32 = 6;
    const ROUNDS: i32 = 30;
    const BATCH: i32 = 300;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut workers = Vec::new();
    for t in 0..THREADS {
        let (c, hdesc, bt) = (c.clone(), hdesc.clone(), ix.bt.clone());
        let done = done_tx.clone();
        workers.push(std::thread::spawn(move || {
            let row = |id: i32| {
                vec![
                    Some(Datum::from_i32(id)),
                    Some(Datum::from_bytes(b"w".to_vec())),
                ]
            };
            // committed batches, oldest first
            let mut batches: Vec<Vec<(i32, Tid)>> = Vec::new();
            let mut next = 1_000_000 * (t + 1);
            for round in 0..ROUNDS {
                let x = Transaction::start(&c);
                let mut b = Vec::new();
                for _ in 0..BATCH {
                    let tid = heapam::insert(&x, hloc, &hdesc, &row(next)).unwrap();
                    let key = [Some(Datum::from_i32(next))];
                    nbtree::insert::insert(&x, &bt, hloc, &key, tid, false, &|| panic!("unique"))
                        .unwrap();
                    b.push((next, tid));
                    next += 1;
                }
                if round % 5 == 4 {
                    drop(x); // abort: dead entries for VACUUM too
                } else {
                    x.commit().unwrap();
                    batches.push(b);
                }
                if batches.len() > 2 {
                    let x = Transaction::start(&c);
                    for (_, tid) in batches.remove(0) {
                        heapam::delete(&x, hloc, tid).unwrap().expect("own row");
                    }
                    x.commit().unwrap();
                }
            }
            done.send(()).unwrap();
            batches.into_iter().flatten().collect::<Vec<_>>()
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
    let vac = {
        let (c, stop, bt, side) = (c.clone(), stop.clone(), ix.bt.clone(), side_tx.clone());
        std::thread::spawn(move || {
            let _done = Done(side);
            let mut deleted = 0;
            while !stop.load(Ordering::Relaxed) {
                deleted += vacuum(&c, hloc, &bt);
            }
            deleted
        })
    };
    let scanners: Vec<_> = [false, true]
        .into_iter()
        .map(|backward| {
            let (c, stop, bt, side) = (c.clone(), stop.clone(), ix.bt.clone(), side_tx.clone());
            std::thread::spawn(move || {
                let _done = Done(side);
                let mut scans = 0;
                while !stop.load(Ordering::Relaxed) {
                    let got: Vec<(i32, Tid)> = BtScan::new(&c, &bt, vec![], backward)
                        .map(|r| r.unwrap())
                        .map(|(tid, t)| {
                            let k = nbtree::deform(&t, &bt.atts, 1).unwrap();
                            (k[0].as_ref().unwrap().as_i32(), tid)
                        })
                        .collect();
                    for w in got.windows(2) {
                        let ordered = if backward { w[0] > w[1] } else { w[0] < w[1] };
                        assert!(ordered, "scan out of order: {w:?}");
                    }
                    let perm = got.iter().filter(|e| e.0 < PERMANENT).count();
                    assert_eq!(perm, PERMANENT as usize, "permanent rows seen");
                    scans += 1;
                }
                scans
            })
        })
        .collect();
    for _ in 0..THREADS {
        (done_rx.recv_timeout(Duration::from_secs(300))).expect("a writer is stuck (deadlock?)");
    }
    stop.store(true, Ordering::Relaxed);
    for _ in 0..3 {
        (side_rx.recv_timeout(Duration::from_secs(300))).expect("VACUUM or a scan is stuck");
    }
    let deleted = vac.join().unwrap();
    assert!(deleted > 0, "no page was deleted");
    for h in scanners {
        assert!(h.join().unwrap() > 0);
    }
    let want: HashMap<i32, Tid> = workers
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    // With nothing running, VACUUM leaves only the live rows' entries: an
    // entry a concurrent VACUUM missed (a split moved it behind the scan)
    // would still be there.
    vacuum(&c, hloc, &ix.bt);
    let x = Transaction::start(&c);
    let snap = x.snapshot();
    let seen: Vec<(Tid, i32)> = (x.scan(hloc, &snap).unwrap())
        .map(|r| r.unwrap())
        .map(|r| {
            (
                r.tid,
                int(&r
                    .deform(&c, &storage::toast::SharedCatalogs, &hdesc)
                    .unwrap()[0]),
            )
        })
        .collect();
    let in_index: HashSet<(Tid, i32)> = (BtScan::new(&c, &ix.bt, vec![], false))
        .map(|r| r.unwrap())
        .map(|(tid, t)| (tid, int(&nbtree::deform(&t, &ix.bt.atts, 1).unwrap()[0])))
        .collect();
    for &(tid, id) in &seen {
        assert!(
            in_index.contains(&(tid, id)),
            "row {id} at {tid:?} not in the index"
        );
        if id >= PERMANENT {
            assert_eq!(want.get(&id), Some(&tid), "row {id}");
        }
    }
    assert_eq!(seen.len(), want.len() + PERMANENT as usize);
    assert_eq!(in_index.len(), seen.len(), "index entries left over");
    drop(x);
    c.shutdown().unwrap();
    drop(c);
    s.start();
    s.psql("select bt_index_check('v_id', true)");
    s.psql("select bt_index_parent_check('v_id', true)");
    assert_eq!(
        s.psql("select count(*) from verify_heapam('v')").trim(),
        "0"
    );
    s.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
