//! BRIN under concurrent writers: the revmap and regular pages' locks,
//! revmap extension over regular pages (evacuation), and scans that start
//! over when a summary moved under them. Needs stock 19.0's `initdb` (a
//! data folder) and pageinspect; skips when the binaries aren't built.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use storage::brin::{self, BrinIndex, MemTuple, Values};
use storage::{Attr, Cluster, RelFileLocator, Transaction};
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

fn int4() -> Attr {
    Attr {
        name: "v".into(),
        typid: 23,
        len: 4,
        byval: true,
        align: b'i',
        storage: b'p',
    }
}

/// Writer threads widen int4 minmax summaries (`brininsert`: read the
/// range's tuple, update it, start over if it moved) of ranges spread
/// over three revmap pages' worth, while one thread summarizes the upper
/// ranges in order (extending the revmap over regular pages, which
/// evacuates them) and one scans every range and VACUUMs. Afterwards each value a
/// writer got in is inside its range's summary, and every regular page
/// tuple is the summary of one range (none lost, none left behind).
#[test]
fn concurrent_writers() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found");
        return;
    };
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let dir = root.join(format!("brin-conc-{}", std::process::id()));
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
        "create extension pageinspect;
         create table b (v int4);
         create index b_v on b using brin (v) with (pages_per_range = 1);
         checkpoint;",
    );
    let q = |sql: &str| -> u32 { s.psql(sql).trim().parse().unwrap() };
    let db = q("select oid from pg_database where datname = 'postgres'");
    let rel = q("select relfilenode from pg_class where relname = 'b_v'");
    s.stop();
    let ix = Arc::new(BrinIndex {
        loc: RelFileLocator {
            spc: storage::smgr::DEFAULT_TABLESPACE,
            db,
            rel,
            backend: None,
        },
        name: "b_v".into(),
    });
    let c = Arc::new(Cluster::open(&dir).unwrap());
    c.set_shared_buffers(64);
    let stored = Arc::new(vec![vec![int4(), int4()]]);
    // ranges below FIRST are summarized up front, the rest while writers run
    const FIRST: u32 = 500;
    const RANGES: u32 = 3200;
    {
        let x = Transaction::start(&c);
        for blk in 0..FIRST {
            // (stock's build summarized range 0, empty)
            if brin::get_tuple(&c, &ix, blk).unwrap().is_some() {
                continue;
            }
            let t = brin::form_tuple(&stored, blk, &MemTuple::new(1), b'p', "UTF8").unwrap();
            brin::insert_tuple(&x, &ix, blk, &t).unwrap();
        }
        x.commit().unwrap();
    }
    const THREADS: u64 = 4;
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let mut workers = Vec::new();
    for t in 0..THREADS {
        let (c, ix, stored, done) = (c.clone(), ix.clone(), stored.clone(), done_tx.clone());
        workers.push(std::thread::spawn(move || {
            let mut rng = t * 2654435761 + 7;
            let mut rand = |n: u64| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng % n
            };
            let mut got = Vec::new();
            for _ in 0..3000 {
                let blk = rand(RANGES as u64) as u32;
                let v = rand(1_000_000) as i32;
                let x = Transaction::start(&c);
                // (none: not summarized yet)
                while let Some((tid, orig)) = brin::get_tuple(&c, &ix, blk).unwrap() {
                    let mut mt = brin::deform_tuple(&stored, &orig, "UTF8").unwrap();
                    let col = &mut mt.cols[0];
                    if mt.empty_range || col.allnulls {
                        *col = Values {
                            hasnulls: false,
                            allnulls: false,
                            values: vec![Datum::from_i32(v), Datum::from_i32(v)],
                            mem: None,
                        };
                        mt.empty_range = false;
                    } else {
                        let (lo, hi) = (col.values[0].as_i32(), col.values[1].as_i32());
                        col.values = vec![Datum::from_i32(lo.min(v)), Datum::from_i32(hi.max(v))];
                    }
                    let new = brin::form_tuple(&stored, blk, &mt, b'p', "UTF8").unwrap();
                    if brin::update_tuple(&x, &ix, blk, tid, &orig, &new).unwrap() {
                        got.push((blk, v));
                        break;
                    }
                }
                x.commit().unwrap();
            }
            done.send(()).unwrap();
            got
        }));
    }
    let stop = Arc::new(AtomicBool::new(false));
    let summarizer = {
        let (c, ix, stored) = (c.clone(), ix.clone(), stored.clone());
        std::thread::spawn(move || {
            for blk in FIRST..RANGES {
                let x = Transaction::start(&c);
                let t = brin::form_tuple(&stored, blk, &MemTuple::new(1), b'p', "UTF8").unwrap();
                brin::insert_tuple(&x, &ix, blk, &t).unwrap();
                x.commit().unwrap();
            }
        })
    };
    let scanner = {
        let (c, ix, stored, stop) = (c.clone(), ix.clone(), stored.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut scans = 0;
            while !stop.load(Ordering::Relaxed) {
                let (ppr, all) = brin::ranges(&c, &ix, RANGES).unwrap();
                assert_eq!(ppr, 1);
                for (blk, t) in all.iter().enumerate() {
                    match t {
                        Some(t) => {
                            assert_eq!(brin::tuple_blkno(t), blk as u32);
                            brin::deform_tuple(&stored, t, "UTF8").unwrap();
                        }
                        None => assert!(blk as u32 >= FIRST, "range {blk} lost its summary"),
                    }
                }
                // VACUUM's FSM pass meanwhile
                brin::vacuum_scan(&c, &ix).unwrap();
                scans += 1;
            }
            scans
        })
    };
    for _ in 0..THREADS {
        (done_rx.recv_timeout(Duration::from_secs(300))).expect("a writer is stuck (deadlock?)");
    }
    summarizer.join().unwrap();
    stop.store(true, Ordering::Relaxed);
    assert!(scanner.join().unwrap() > 0);
    let (_, all) = brin::ranges(&c, &ix, RANGES).unwrap();
    assert!(all.iter().all(|t| t.is_some()));
    for h in workers {
        for (blk, v) in h.join().unwrap() {
            let mt =
                brin::deform_tuple(&stored, all[blk as usize].as_ref().unwrap(), "UTF8").unwrap();
            let col = &mt.cols[0];
            assert!(!mt.empty_range && !col.allnulls, "range {blk} empty");
            let (lo, hi) = (col.values[0].as_i32(), col.values[1].as_i32());
            assert!(lo <= v && v <= hi, "range {blk}: {v} not in {lo}..{hi}");
        }
    }
    c.shutdown().unwrap();
    drop(c);
    s.start();
    let pages = q("select pg_relation_size('b_v') / 8192");
    let tuples = q(&format!(
        "select count(blknum) from generate_series(1, {}) g,
           brin_page_items(get_raw_page('b_v', g::int4), 'b_v')
         where brin_page_type(get_raw_page('b_v', g::int4)) = 'regular'",
        pages - 1
    ));
    assert_eq!(tuples, RANGES);
    s.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
