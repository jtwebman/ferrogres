//! Write into a folder made by stock 19.0, then let stock read it: stock
//! creates and fills a table, stops; we insert/update/delete in committed
//! and aborted transactions and shut down cleanly; stock starts again and
//! must see exactly our committed rows. Plus MVCC rules on the same folder.
//! Skips when the stock binaries aren't built (`scripts/build-upstream.sh`
//! or `PG_BIN`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use storage::heapam;
use storage::{Attr, Cluster, RelFileLocator, Tid, TmFailure, Transaction};
use types::{Datum, OutputConfig};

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

/// A stock server on a temp folder, started and stopped on demand.
struct Stock {
    bin: PathBuf,
    dir: PathBuf,
    port: String,
}

impl Stock {
    fn init(name: &str) -> Option<Stock> {
        let Some(bin) = bin_dir() else {
            eprintln!(
                "skipping: stock 19.0 binaries not found (scripts/build-upstream.sh or PG_BIN)"
            );
            return None;
        };
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("storage-write-{name}-{}", std::process::id()));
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

/// Table `t`'s files and descriptor (dropped columns included), as stock
/// reports them, plus each column's typmod.
struct Table {
    loc: RelFileLocator,
    desc: Vec<Attr>,
    typmods: Vec<i32>,
}

/// Ask a running stock server.
fn describe(s: &Stock) -> Table {
    let ids = s.psql("select d.oid, c.relfilenode from pg_class c, pg_database d where c.relname = 't' and d.datname = 'postgres'");
    let ids: Vec<u32> = ids.trim().split('|').map(|v| v.parse().unwrap()).collect();
    let loc = RelFileLocator {
        spc: storage::smgr::DEFAULT_TABLESPACE,
        db: ids[0],
        rel: ids[1],
        backend: None,
    };
    let mut desc = Vec::new();
    let mut typmods = Vec::new();
    for line in s
        .psql("select attname, atttypid, attlen, attbyval, attalign, attstorage, atttypmod from pg_attribute where attrelid = 't'::regclass and attnum > 0 order by attnum")
        .lines()
    {
        let f: Vec<&str> = line.split('|').collect();
        desc.push(Attr {
            name: f[0].into(),
            typid: f[1].parse().unwrap(),
            len: f[2].parse().unwrap(),
            byval: f[3] == "t",
            align: f[4].as_bytes()[0],
            storage: f[5].as_bytes()[0],
        });
        typmods.push(f[6].parse().unwrap());
    }
    Table { loc, desc, typmods }
}

impl Table {
    /// A row from text values (`None` = NULL; dropped columns skipped in `vals`).
    fn row(&self, vals: &[Option<&str>]) -> Vec<Option<Datum>> {
        let mut it = vals.iter();
        self.desc
            .iter()
            .zip(&self.typmods)
            .map(|(a, &m)| {
                if a.typid == 0 {
                    return None; // dropped
                }
                let v = it.next().unwrap();
                v.map(|v| (types::type_io(a.typid).unwrap().input)(v, m).unwrap())
            })
            .collect()
    }

    /// psql -At text of a row.
    fn text(&self, row: &[Option<Datum>]) -> String {
        self.desc
            .iter()
            .zip(row)
            .filter(|(a, _)| a.typid != 0)
            .map(|(a, v)| match v {
                None => String::new(),
                Some(d) => (types::type_io(a.typid).unwrap().output)(d, &OutputConfig::default()),
            })
            .collect::<Vec<_>>()
            .join("|")
    }
}

const COLS: &str = "id, name, big, n, f, b, c, v, nm";

/// Stock's rows, keyed by id.
fn stock_rows(s: &Stock) -> Vec<String> {
    s.psql(&format!("select {COLS} from t order by id"))
        .lines()
        .map(String::from)
        .collect()
}

fn id_of(t: &Table, row: &[Option<Datum>]) -> i32 {
    let i = t.desc.iter().position(|a| a.name == "id").unwrap();
    row[i].as_ref().unwrap().as_i32()
}

/// All rows our MVCC scan sees, with their tids.
fn scan(x: &Transaction, t: &Table) -> Vec<(Tid, Vec<Option<Datum>>)> {
    let snap = x.snapshot();
    x.scan(t.loc, &snap)
        .unwrap()
        .map(|r| r.unwrap())
        .map(|r| {
            (
                r.tid,
                r.deform(x.cluster(), &storage::toast::SharedCatalogs, &t.desc)
                    .unwrap(),
            )
        })
        .collect()
}

#[test]
fn stock_reads_our_writes() {
    let Some(s) = Stock::init("rt") else { return };
    s.start();
    for q in [
        "create table t (id int, junk int, name text, big int8, n int2, f float8, b bool, c char(5), v varchar(10), nm name)",
        "alter table t drop column junk",
        "insert into t select g, repeat('s', g % 200), g * 10000000000, (g % 100)::int2, g / 3.0, g % 2 = 0, 'c' || g % 10, 'v' || g, 'n' || g from generate_series(1, 3000) g",
        // all-visible pages and a visibility map our writes must clear
        "vacuum t",
    ] {
        s.psql(q);
    }
    let before = stock_rows(&s);
    let t = describe(&s);
    s.stop();

    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    assert!(
        c.smgr.exists(&t.loc, storage::Fork::Vm),
        "vacuum made no VM"
    );
    // Model: id -> psql text.
    let mut want: BTreeMap<i32, String> = before
        .iter()
        .map(|l| (l.split('|').next().unwrap().parse().unwrap(), l.clone()))
        .collect();

    // 1. committed: inserts (one with a 4-byte-header varlena), deletes, updates.
    let x = Transaction::start(&c);
    let rows = scan(&x, &t);
    assert_eq!(rows.len(), 3000);
    let big = "L".repeat(3000);
    for (id, name) in [
        (5001, Some("new")),
        (5002, None),
        (5003, Some(big.as_str())),
    ] {
        let idt = id.to_string();
        let r = t.row(&[
            Some(&idt),
            name,
            Some("-1"),
            None,
            Some("1.5"),
            Some("t"),
            Some("ab"),
            Some("vv"),
            Some("nn"),
        ]);
        heapam::insert(&x, t.loc, &t.desc, &r).unwrap();
        want.insert(id, t.text(&r));
    }
    for (tid, row) in &rows {
        let id = id_of(&t, row);
        if id % 7 == 0 {
            heapam::delete(&x, t.loc, *tid).unwrap().unwrap();
            want.remove(&id);
        } else if id % 11 == 0 {
            let mut r = row.clone();
            r[2] = Some(Datum::from_bytes(&b"updated"[..])); // name
            heapam::update(&x, t.loc, *tid, &t.desc, &r)
                .unwrap()
                .unwrap();
            want.insert(id, t.text(&r));
        }
    }
    x.command_counter_increment().unwrap();
    assert_eq!(scan(&x, &t).len(), want.len());
    x.commit().unwrap();

    // 2. aborted: none of it may show.
    let x = Transaction::start(&c);
    let rows = scan(&x, &t);
    heapam::insert(
        &x,
        t.loc,
        &t.desc,
        &t.row(&[
            Some("-1"),
            Some("aborted"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ]),
    )
    .unwrap();
    for (tid, row) in &rows {
        match id_of(&t, row) {
            1 => heapam::delete(&x, t.loc, *tid).unwrap().unwrap(),
            2 => {
                heapam::update(&x, t.loc, *tid, &t.desc, &rows[0].1)
                    .unwrap()
                    .unwrap();
            }
            _ => {}
        }
    }
    x.abort().unwrap();

    // 3. dropped without commit = abort.
    {
        let x = Transaction::start(&c);
        heapam::insert(
            &x,
            t.loc,
            &t.desc,
            &t.row(&[Some("-2"), None, None, None, None, None, None, None, None]),
        )
        .unwrap();
    }

    // 4. own changes within one transaction (combo cids), committed.
    let x = Transaction::start(&c);
    let a = heapam::insert(
        &x,
        t.loc,
        &t.desc,
        &t.row(&[
            Some("6001"),
            Some("a"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ]),
    )
    .unwrap();
    let b = heapam::insert(
        &x,
        t.loc,
        &t.desc,
        &t.row(&[
            Some("6002"),
            Some("b"),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ]),
    )
    .unwrap();
    x.command_counter_increment().unwrap();
    let r = t.row(&[
        Some("6001"),
        Some("a2"),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    ]);
    heapam::update(&x, t.loc, a, &t.desc, &r).unwrap().unwrap();
    heapam::delete(&x, t.loc, b).unwrap().unwrap();
    want.insert(6001, t.text(&r));
    x.commit().unwrap();

    // Our own reader agrees before stock sees anything.
    let x = Transaction::start(&c);
    let mut ours: Vec<String> = scan(&x, &t).iter().map(|(_, r)| t.text(r)).collect();
    ours.sort_by_key(|l| l.split('|').next().unwrap().parse::<i32>().unwrap());
    let want: Vec<String> = want.into_values().collect();
    assert_eq!(ours, want);
    drop(x);
    let xid_used = c.written_control().is_some();
    assert!(xid_used);
    c.shutdown().unwrap();
    drop(c);

    // Stock: clean start (no recovery), exactly our rows, and it goes on
    // from our xids.
    s.start();
    assert_eq!(stock_rows(&s), want);
    let log = std::fs::read_to_string(s.dir.join("server.log")).unwrap();
    assert!(!log.contains("not properly shut down"), "{log}");
    assert_eq!(
        s.psql("select count(*) from t where name = 'updated'")
            .trim(),
        (want.iter().filter(|l| l.contains("|updated|")).count()).to_string()
    );
    s.psql("insert into t (id, name) values (7000, 'stock again')");
    assert_eq!(
        s.psql("select count(*) from t").trim(),
        (want.len() + 1).to_string()
    );
    // A seqscan with all-visible pages skips visibility checks: our VM
    // clears must have happened for deleted rows to stay gone after vacuum.
    s.psql("vacuum t");
    assert_eq!(
        s.psql("select count(*) from t").trim(),
        (want.len() + 1).to_string()
    );
    s.stop();
    let _ = std::fs::remove_dir_all(&s.dir);
}

#[test]
fn mvcc_rules() {
    let Some(s) = Stock::init("mvcc") else { return };
    s.start();
    s.psql("create table t (id int, name text, big int8, n int2, f float8, b bool, c char(5), v varchar(10), nm name)");
    s.psql("insert into t (id) values (1), (2)");
    let t = describe(&s);
    s.stop();
    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let row = |id: &str| t.row(&[Some(id), None, None, None, None, None, None, None, None]);
    let ids = |x: &Transaction, snap: &storage::Snapshot| -> Vec<i32> {
        let mut v: Vec<i32> = x
            .scan(t.loc, snap)
            .unwrap()
            .map(|r| {
                id_of(
                    &t,
                    &r.unwrap()
                        .deform(x.cluster(), &storage::toast::SharedCatalogs, &t.desc)
                        .unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    };

    // Own insert: invisible to the command that made it, visible after CCI.
    let a = Transaction::start(&c);
    let s0 = a.snapshot();
    let tid10 = heapam::insert(&a, t.loc, &t.desc, &row("10")).unwrap();
    assert_eq!(ids(&a, &a.snapshot()), [1, 2]);
    a.command_counter_increment().unwrap();
    let s1 = a.snapshot();
    assert_eq!(ids(&a, &s1), [1, 2, 10]);
    // Own delete of an own insert (combo cid 0/1): s1 still sees it.
    heapam::delete(&a, t.loc, tid10).unwrap().unwrap();
    // Deleting it again in the same command: self-modified.
    assert!(matches!(
        heapam::delete(&a, t.loc, tid10).unwrap(),
        Err(TmFailure::SelfModified { .. })
    ));
    assert_eq!(ids(&a, &s1), [1, 2, 10]);
    assert_eq!(ids(&a, &s0), [1, 2]);
    a.command_counter_increment().unwrap();
    assert_eq!(ids(&a, &a.snapshot()), [1, 2]);

    // Another transaction sees none of a's work until a commits, and a
    // snapshot taken before the commit never does.
    let b = Transaction::start(&c);
    let tid11 = heapam::insert(&a, t.loc, &t.desc, &row("11")).unwrap();
    a.command_counter_increment().unwrap();
    let before = b.snapshot();
    assert_eq!(ids(&b, &before), [1, 2]);
    assert!(before.xid_in_snapshot(&c, a.xid_if_any().unwrap()));
    // a deletes row 1; b trying to delete it too is blocked by a running xact.
    let row1 = b
        .scan(t.loc, &before)
        .unwrap()
        .map(|r| r.unwrap())
        .find(|r| {
            id_of(
                &t,
                &r.deform(b.cluster(), &storage::toast::SharedCatalogs, &t.desc)
                    .unwrap(),
            ) == 1
        })
        .unwrap()
        .tid;
    heapam::delete(&a, t.loc, row1).unwrap().unwrap();
    let axid = a.xid_if_any().unwrap();
    assert_eq!(
        heapam::delete(&b, t.loc, row1).unwrap(),
        Err(TmFailure::BeingModified { xmax: axid })
    );
    a.commit().unwrap();
    assert_eq!(ids(&b, &before), [1, 2]);
    assert_eq!(ids(&b, &b.snapshot()), [2, 11]);
    assert_eq!(
        heapam::delete(&b, t.loc, row1).unwrap(),
        Err(TmFailure::Deleted { xmax: axid })
    );

    // Updated rows point to their new version.
    let new11 = heapam::update(&b, t.loc, tid11, &t.desc, &row("12"))
        .unwrap()
        .unwrap();
    let bxid = b.xid_if_any().unwrap();
    b.commit().unwrap();
    let d = Transaction::start(&c);
    assert_eq!(
        heapam::delete(&d, t.loc, tid11).unwrap(),
        Err(TmFailure::Updated {
            ctid: new11,
            xmax: bxid
        })
    );
    assert!(d.fetch(t.loc, tid11, &d.snapshot()).unwrap().is_none());
    assert!(d.fetch(t.loc, new11, &d.snapshot()).unwrap().is_some());

    // Aborted delete leaves the row; aborted insert never shows.
    heapam::delete(&d, t.loc, new11).unwrap().unwrap();
    heapam::insert(&d, t.loc, &t.desc, &row("13")).unwrap();
    d.abort().unwrap();
    let e = Transaction::start(&c);
    assert_eq!(ids(&e, &e.snapshot()), [2, 12]);
    // Read-only transactions take no xid.
    assert_eq!(e.xid_if_any(), None);
    drop(e);

    c.shutdown().unwrap();
    s.start();
    assert_eq!(s.psql("select id from t order by id"), "2\n12\n");
    s.stop();
    let _ = std::fs::remove_dir_all(&s.dir);
}

#[test]
fn subtransactions() {
    let Some(s) = Stock::init("subx") else { return };
    s.start();
    s.psql("create table t (id int, name text, big int8, n int2, f float8, b bool, c char(5), v varchar(10), nm name)");
    s.psql("insert into t (id) values (1)");
    let t = describe(&s);
    s.stop();
    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let row = |id: i32| {
        let id = id.to_string();
        t.row(&[Some(&id), None, None, None, None, None, None, None, None])
    };
    let ids = |x: &Transaction| -> Vec<i32> {
        let mut v: Vec<i32> = x
            .scan(t.loc, &x.snapshot())
            .unwrap()
            .map(|r| {
                id_of(
                    &t,
                    &r.unwrap()
                        .deform(x.cluster(), &storage::toast::SharedCatalogs, &t.desc)
                        .unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    };
    let a = Transaction::start(&c);
    heapam::insert(&a, t.loc, &t.desc, &row(2)).unwrap();
    let top = a.xid_if_any().unwrap();
    // RELEASE keeps the row, with the subxact's own xid.
    a.begin_sub();
    heapam::insert(&a, t.loc, &t.desc, &row(3)).unwrap();
    let sub3 = a.xid_if_any().unwrap();
    assert!(sub3 > top && a.is_current(sub3));
    a.commit_sub();
    assert!(a.is_current(sub3));
    // ROLLBACK TO drops it.
    a.begin_sub();
    heapam::insert(&a, t.loc, &t.desc, &row(4)).unwrap();
    let sub4 = a.xid_if_any().unwrap();
    a.abort_sub().unwrap();
    assert!(!a.is_current(sub4) && !c.xid_in_progress(sub4));
    // A released child of a rolled-back savepoint goes with it.
    a.begin_sub();
    a.begin_sub();
    heapam::insert(&a, t.loc, &t.desc, &row(5)).unwrap();
    a.commit_sub();
    a.abort_sub().unwrap();
    // A rolled-back delete leaves the row.
    a.command_counter_increment().unwrap();
    let tid1 = a
        .scan(t.loc, &a.snapshot())
        .unwrap()
        .map(|r| r.unwrap())
        .find(|r| {
            id_of(
                &t,
                &r.deform(&c, &storage::toast::SharedCatalogs, &t.desc)
                    .unwrap(),
            ) == 1
        })
        .unwrap()
        .tid;
    a.begin_sub();
    heapam::delete(&a, t.loc, tid1).unwrap().unwrap();
    a.command_counter_increment().unwrap();
    assert_eq!(ids(&a), [2, 3]);
    a.abort_sub().unwrap();
    a.command_counter_increment().unwrap();
    assert_eq!(ids(&a), [1, 2, 3]);
    // More subxacts than the proc array caches: the rest via pg_subtrans.
    let b = Transaction::start(&c);
    let mut last = 0;
    for i in 0..140 {
        a.begin_sub();
        heapam::insert(&a, t.loc, &t.desc, &row(100 + i)).unwrap();
        last = a.xid_if_any().unwrap();
        if i % 2 == 0 {
            a.commit_sub();
        } else {
            a.abort_sub().unwrap();
        }
    }
    a.begin_sub();
    a.begin_sub();
    heapam::insert(&a, t.loc, &t.desc, &row(300)).unwrap();
    let deep = a.xid_if_any().unwrap();
    assert!(c.xid_in_progress(deep) && c.xid_in_progress(last - 1));
    assert!(!c.xid_in_progress(last));
    let bs = b.snapshot();
    assert!(bs.suboverflowed && bs.xid_in_snapshot(&c, deep));
    assert_eq!(ids(&b), [1]);
    a.commit_sub();
    a.commit_sub();
    a.command_counter_increment().unwrap();
    let mut want = vec![1, 2, 3];
    want.extend((100..240).step_by(2));
    want.push(300);
    assert_eq!(ids(&a), want);
    a.commit().unwrap();
    assert_eq!(ids(&b), want);
    drop(b);

    c.shutdown().unwrap();
    s.start();
    let got: Vec<i32> = s
        .psql("select id from t order by id")
        .lines()
        .map(|l| l.parse().unwrap())
        .collect();
    assert_eq!(got, want);
    s.stop();
    let _ = std::fs::remove_dir_all(&s.dir);
}

/// P2-2: writes (on all-visible pages: the records clear the visibility
/// map too), an online checkpoint, more writes, then the process dies
/// without a shutdown: stock recovers from our checkpoint's redo point and
/// sees exactly the committed rows.
#[test]
fn crash_after_checkpoint() {
    let Some(s) = Stock::init("ckpt") else { return };
    s.start();
    s.psql("create table t (id int, name text)");
    s.psql("insert into t select g, 'stock' from generate_series(1, 500) g");
    s.psql("vacuum t");
    let t = describe(&s);
    s.stop();

    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let ins = |x: &Transaction, ids: std::ops::RangeInclusive<i32>, name: &str| {
        for i in ids {
            let row = t.row(&[Some(&i.to_string()), Some(name)]);
            heapam::insert(x, t.loc, &t.desc, &row).unwrap();
        }
    };
    let x = Transaction::start(&c);
    ins(&x, 1001..=1100, "before");
    x.commit().unwrap();
    c.checkpoint().unwrap();
    let control = storage::ControlFile::parse(&c.written_control().unwrap()).unwrap();
    let x = Transaction::start(&c);
    ins(&x, 2001..=2050, "after");
    x.command_counter_increment().unwrap();
    for (tid, row) in scan(&x, &t) {
        if id_of(&t, &row) % 10 == 0 {
            heapam::delete(&x, t.loc, tid).unwrap().unwrap();
        }
    }
    x.commit().unwrap();
    let x = Transaction::start(&c);
    ins(&x, 3001..=3001, "in flight");
    // Die: no abort record, no shutdown checkpoint.
    std::mem::forget(x);
    std::mem::forget(c);

    s.start();
    assert_eq!(
        s.psql("select name, count(*) from t group by name order by name"),
        "after|45\nbefore|90\nstock|450\n"
    );
    let log = std::fs::read_to_string(s.dir.join("server.log")).unwrap();
    let redo = format!(
        "redo starts at {:X}/{:08X}",
        control.redo >> 32,
        control.redo as u32
    );
    assert!(log.contains(&redo), "{log}");
    assert!(control.checkpoint > control.redo);
}

/// P5-18: a spread checkpoint naps between buffer writes while ahead of
/// schedule, stops napping once a CHECKPOINT waits for it, and reports
/// the WAL distance between redo points.
#[test]
fn spread_checkpoint_paces_and_yields() {
    let Some(s) = Stock::init("spread") else {
        return;
    };
    s.start();
    s.psql("create table t (id int, name text)");
    let t = describe(&s);
    s.stop();
    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let fill = |name: &str| {
        let x = Transaction::start(&c);
        for i in 0..5000 {
            let row = t.row(&[Some(&i.to_string()), Some(name)]);
            heapam::insert(&x, t.loc, &t.desc, &row).unwrap();
        }
        x.commit().unwrap();
    };
    let timeout = std::time::Duration::from_secs(300);
    fill("one");
    let mut naps = 0;
    let st = c
        .checkpoint_with(Some((timeout, &mut || naps += 1)))
        .unwrap();
    assert!(st.bufs_written > 10, "{st:?}");
    assert!(naps as u64 >= st.bufs_written - 1, "{naps} naps, {st:?}");
    fill("two");
    let (mut naps, mut fast) = (0, None);
    let mut nap = || {
        naps += 1;
        if fast.is_none() {
            let c = c.clone();
            fast = Some(std::thread::spawn(move || c.checkpoint().unwrap()));
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    };
    let st = c.checkpoint_with(Some((timeout, &mut nap))).unwrap();
    fast.unwrap().join().unwrap();
    assert_eq!(naps, 1, "{st:?}");
    assert!(st.bufs_written > 10 && st.distance > 0 && st.estimate >= st.distance);
}

/// `name|count` lines of our committed rows of `t`, like stock's
/// `select name, count(*) from t group by name order by name`.
fn name_counts(c: &Arc<Cluster>, t: &Table) -> String {
    let x = Transaction::start(c);
    let mut m: BTreeMap<String, usize> = BTreeMap::new();
    let i = t.desc.iter().position(|a| a.name == "name").unwrap();
    for (_, row) in scan(&x, t) {
        let v = row[i].as_ref().unwrap();
        *m.entry((types::type_io(25).unwrap().output)(
            v,
            &OutputConfig::default(),
        ))
        .or_default() += 1;
    }
    x.commit().unwrap();
    m.iter().map(|(k, n)| format!("{k}|{n}\n")).collect()
}

/// P2-3a: a crash like [`crash_after_checkpoint`]'s, recovered by us: redo
/// from the checkpoint's redo point; then stock opens the folder as
/// cleanly shut down and sees the same rows.
#[test]
fn we_recover_our_crash() {
    let Some(s) = Stock::init("redo") else { return };
    s.start();
    s.psql("create table t (id int, name text)");
    s.psql("insert into t select g, 'stock' from generate_series(1, 500) g");
    s.psql("vacuum t");
    let t = describe(&s);
    s.stop();

    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let ins = |x: &Transaction, ids: std::ops::RangeInclusive<i32>, name: &str| {
        for i in ids {
            let row = t.row(&[Some(&i.to_string()), Some(name)]);
            heapam::insert(x, t.loc, &t.desc, &row).unwrap();
        }
    };
    let x = Transaction::start(&c);
    ins(&x, 1001..=1100, "before");
    x.commit().unwrap();
    c.checkpoint().unwrap();
    let x = Transaction::start(&c);
    ins(&x, 2001..=2050, "after");
    x.command_counter_increment().unwrap();
    for (tid, row) in scan(&x, &t) {
        if id_of(&t, &row) % 10 == 0 {
            heapam::delete(&x, t.loc, tid).unwrap().unwrap();
        }
    }
    x.commit().unwrap();
    let x = Transaction::start(&c);
    ins(&x, 2101..=2110, "aborted");
    x.abort().unwrap();
    let x = Transaction::start(&c);
    for (tid, row) in scan(&x, &t) {
        if id_of(&t, &row) == 2001 {
            let row = t.row(&[Some("2001"), Some("updated")]);
            heapam::update(&x, t.loc, tid, &t.desc, &row)
                .unwrap()
                .unwrap();
        }
    }
    x.commit().unwrap();
    let x = Transaction::start(&c);
    ins(&x, 3001..=3001, "in flight");
    std::mem::forget(x);
    std::mem::forget(c);

    let mut log = Vec::new();
    let c = Cluster::startup(&s.dir, Default::default(), 16384, &mut |m| {
        log.push(m.message.render())
    })
    .unwrap();
    let c = Arc::new(c);
    assert!(
        log.iter().any(|l| l.starts_with("redo starts at")),
        "{log:?}"
    );
    assert!(log.iter().any(|l| l.starts_with("redo done at")), "{log:?}");
    assert_eq!(
        name_counts(&c, &t),
        "after|44\nbefore|90\nstock|450\nupdated|1\n"
    );
    // New writes continue the recovered WAL.
    let x = Transaction::start(&c);
    ins(&x, 4001..=4001, "later");
    x.commit().unwrap();
    c.shutdown().unwrap();
    drop(c);

    s.start();
    assert_eq!(
        s.psql("select name, count(*) from t group by name order by name"),
        "after|44\nbefore|90\nlater|1\nstock|450\nupdated|1\n"
    );
    let log = std::fs::read_to_string(s.dir.join("server.log")).unwrap();
    assert!(!log.contains("redo starts at"), "{log}");
}

/// P5-6: commits flush outside the WAL lock (group commit, partial pages
/// rewritten by whichever flusher is newest, full tails written while
/// others flush): every commit that returned survives a crash.
#[test]
fn concurrent_commits_survive_a_crash() {
    let Some(s) = Stock::init("group") else {
        return;
    };
    s.start();
    s.psql("create table t (id int, name text)");
    let t = describe(&s);
    s.stop();

    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let long = "x".repeat(1500);
    std::thread::scope(|sc| {
        for th in 0..8 {
            let (c, t, long) = (&c, &t, &long);
            sc.spawn(move || {
                for i in 0..150 {
                    let x = Transaction::start(c);
                    let id = (th * 1000 + i).to_string();
                    let row = t.row(&[Some(&id), Some(long)]);
                    heapam::insert(&x, t.loc, &t.desc, &row).unwrap();
                    x.commit().unwrap();
                }
            });
        }
    });
    std::mem::forget(c);

    let c = Cluster::startup(&s.dir, Default::default(), 16384, &mut |_| {}).unwrap();
    let c = Arc::new(c);
    assert_eq!(name_counts(&c, &t), format!("{long}|1200\n"));
    c.shutdown().unwrap();
    drop(c);
    s.start();
    assert_eq!(s.psql("select count(*) from t"), "1200\n");
}

/// P5-7: snapshots and horizons under the shared transaction state lock,
/// xmins in lock-free slots. While writers assign xids and commit:
/// an xid whose commit returned before a snapshot isn't running to it,
/// one still running is, and no horizon passes a live snapshot's xmin.
#[test]
fn snapshots_and_horizons_race_commits() {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use storage::xact::xid_precedes;
    let Some(s) = Stock::init("snaprace") else {
        return;
    };
    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let (committed, running) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
    let live = Mutex::new(Vec::<(usize, u32)>::new());
    let stop = AtomicBool::new(false);
    let seen = |s: &storage::Snapshot, x: u32| !xid_precedes(x, s.xmax) || s.xip.contains(&x);
    std::thread::scope(|sc| {
        let (c, committed, running, live, stop) = (&c, &committed, &running, &live, &stop);
        for _ in 0..4 {
            sc.spawn(move || {
                for _ in 0..1500 {
                    let x = Transaction::start(c);
                    let xid = x.top_xid().unwrap();
                    running.lock().unwrap().push(xid);
                    std::thread::yield_now();
                    running.lock().unwrap().retain(|&r| r != xid);
                    x.commit().unwrap();
                    committed.lock().unwrap().push(xid);
                }
            });
        }
        let readers: Vec<_> = (0..4)
            .map(|id| {
                sc.spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let x = Transaction::start(c);
                        let before = committed.lock().unwrap().clone();
                        let snap = x.snapshot();
                        live.lock().unwrap().push((id, snap.xmin));
                        for &w in &before {
                            assert!(!seen(&snap, w), "committed {w} running to {snap:?}");
                        }
                        for &w in running.lock().unwrap().iter() {
                            assert!(seen(&snap, w), "running {w} not in {snap:?}");
                        }
                        live.lock().unwrap().retain(|e| e.0 != id);
                        x.commit().unwrap();
                    }
                })
            })
            .collect();
        sc.spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let h = c.oldest_nonremovable(None, None);
                for &(_, xmin) in live.lock().unwrap().iter() {
                    assert!(!xid_precedes(xmin, h), "horizon {h} past live xmin {xmin}");
                }
            }
        });
        // the writers end first
        while committed.lock().unwrap().len() < 4 * 1500 {
            std::thread::yield_now();
        }
        stop.store(true, Ordering::Relaxed);
        for r in readers {
            r.join().unwrap();
        }
    });
}

/// P5-19: weak relation locks taken on the fast path (lock.c
/// `FastPathGrantRelationLock`) never coexist with another transaction's
/// AccessExclusiveLock: strong lockers move them to the shared table first
/// (`FastPathTransferRelationLocks`), and pg_locks shows them.
#[test]
fn fast_path_locks_exclude_strong() {
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering::SeqCst};
    use storage::lmgr::{ACCESS_EXCLUSIVE, ACCESS_SHARE, ROW_EXCLUSIVE};
    let Some(s) = Stock::init("fastlock") else {
        return;
    };
    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let (weak, strong, stop) = (
        AtomicI32::new(0),
        AtomicBool::new(false),
        AtomicBool::new(false),
    );
    let rel = |x: &Transaction, mode| x.lock_relation(5, 16384, mode).unwrap();
    {
        let x = Transaction::start(&c);
        x.set_pid(4242);
        rel(&x, ROW_EXCLUSIVE);
        let mine = |l: &&storage::lmgr::LockInstance| l.pid == 4242;
        assert_eq!(c.lock_status().iter().filter(mine).count(), 1);
        let y = Transaction::start(&c);
        assert_eq!(
            y.try_lock_relation(5, 16384, ACCESS_EXCLUSIVE).unwrap(),
            storage::lmgr::Got::No
        );
        x.commit().unwrap();
        assert_eq!(
            y.try_lock_relation(5, 16384, ACCESS_EXCLUSIVE).unwrap(),
            storage::lmgr::Got::Now
        );
        y.commit().unwrap();
    }
    std::thread::scope(|sc| {
        let (c, weak, strong, stop) = (&c, &weak, &strong, &stop);
        for i in 0..4 {
            sc.spawn(move || {
                while !stop.load(SeqCst) {
                    let x = Transaction::start(c);
                    rel(
                        &x,
                        if i % 2 == 0 {
                            ACCESS_SHARE
                        } else {
                            ROW_EXCLUSIVE
                        },
                    );
                    weak.fetch_add(1, SeqCst);
                    assert!(!strong.load(SeqCst), "weak lock granted under a strong one");
                    std::thread::yield_now();
                    weak.fetch_sub(1, SeqCst);
                    x.commit().unwrap();
                }
            });
        }
        for _ in 0..300 {
            let x = Transaction::start(c);
            rel(&x, ACCESS_EXCLUSIVE);
            strong.store(true, SeqCst);
            assert_eq!(weak.load(SeqCst), 0, "strong lock granted under weak ones");
            std::thread::yield_now();
            strong.store(false, SeqCst);
            x.commit().unwrap();
        }
        stop.store(true, SeqCst);
    });
}

/// P2-72: a failed write keeps what it was writing for the next checkpoint;
/// a failed fsync is a PANIC: no later checkpoint (shutdown's included)
/// succeeds, so crash recovery replays what the kernel may have dropped.
#[test]
fn failed_write_or_fsync_loses_nothing() {
    let Some(s) = Stock::init("fsyncfail") else {
        return;
    };
    s.start();
    s.psql("create table t (id int, name text)");
    s.psql("insert into t select g, 'stock' from generate_series(1, 100) g");
    let t = describe(&s);
    s.stop();

    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let ins = |ids: std::ops::RangeInclusive<i32>, name: &str| {
        let x = Transaction::start(&c);
        for i in ids {
            let row = t.row(&[Some(&i.to_string()), Some(name)]);
            heapam::insert(&x, t.loc, &t.desc, &row).unwrap();
        }
        x.commit().unwrap();
    };
    // A pg_xact write fails: the checkpoint errors, the page stays dirty.
    ins(1001..=1100, "clog");
    c.smgr.fail_once("pg_xact/0000", false);
    let e = c.checkpoint().unwrap_err();
    assert_eq!(e.severity, errors::Severity::Error);
    assert!(e.message.render().starts_with("could not write to file"));
    c.checkpoint().unwrap();

    // The table's fsync fails: PANIC, and the WAL stays stopped.
    let path = t.loc.path(storage::Fork::Main);
    let synced = std::fs::read(s.dir.join(&path)).unwrap();
    ins(2001..=2050, "after");
    c.smgr.fail_once(&path, true);
    let e = c.checkpoint().unwrap_err();
    assert_eq!(e.severity, errors::Severity::Panic);
    assert_eq!(
        e.message.render(),
        format!("could not fsync file \"{path}\": Input/output error")
    );
    assert!(c.checkpoint().is_err());
    assert!(c.shutdown().is_err());
    // The kernel dropped the writes the fsync failed on.
    std::fs::write(s.dir.join(&path), synced).unwrap();
    std::mem::forget(c);

    let c = Cluster::startup(&s.dir, Default::default(), 16384, &mut |_| {}).unwrap();
    let c = Arc::new(c);
    assert_eq!(name_counts(&c, &t), "after|50\nclog|100\nstock|100\n");
    c.shutdown().unwrap();
}

/// The records after the last checkpoint of a crashed folder, and the WAL
/// segment size.
fn records_after_checkpoint(dir: &Path) -> (Vec<storage::xlogreader::Rec>, u64) {
    let smgr = storage::Smgr::new(dir);
    let control = storage::ControlFile::read(&smgr).unwrap();
    let mut reader = storage::xlogreader::Reader::new(&smgr, &control);
    let ckpt = reader.read(control.checkpoint, None).unwrap().unwrap();
    let (mut pos, mut prev, mut out) = (ckpt.end, Some(ckpt.lsn), Vec::new());
    while let Ok(r) = reader.read(pos, prev).unwrap() {
        (pos, prev) = (r.end, Some(r.lsn));
        out.push(r);
    }
    (out, reader.seg_size())
}

/// Tear the WAL at `mid` as a crash in the middle of writing it would:
/// the bytes from there to the end of the segment are zeros.
fn tear(dir: &Path, mid: u64, seg_size: u64) {
    use std::io::{Seek, Write};
    let segno = mid / seg_size;
    let per_id = 0x1_0000_0000 / seg_size;
    let name = format!("{:08X}{:08X}{:08X}", 1, segno / per_id, segno % per_id);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join("pg_wal").join(name))
        .unwrap();
    f.seek(std::io::SeekFrom::Start(mid % seg_size)).unwrap();
    f.write_all(&vec![0; (seg_size - mid % seg_size) as usize])
        .unwrap();
}

/// P2-3b: the crash tore the last WAL record. Recovery stops cleanly at
/// the last complete record (xlogreader.c: a record failing its checks is
/// the end of WAL), the torn transaction counts as never committed, and
/// new WAL continues from there: first a commit record cut in half within
/// a page, then a heap insert carrying a page image (so spanning WAL
/// pages) cut in half, its commit lost with it. Stock then opens the folder
/// with no redo and sees the same rows.
#[test]
fn recovery_stops_at_a_torn_record() {
    let Some(s) = Stock::init("torn") else { return };
    s.start();
    s.psql("create table t (id int, name text)");
    s.psql("insert into t select g, 'stock' from generate_series(1, 100) g");
    s.psql("vacuum t");
    let t = describe(&s);
    s.stop();
    let ins = |c: &Arc<Cluster>, ids: std::ops::RangeInclusive<i32>, name: &str| -> u32 {
        let x = Transaction::start(c);
        for i in ids {
            let row = t.row(&[Some(&i.to_string()), Some(name)]);
            heapam::insert(&x, t.loc, &t.desc, &row).unwrap();
        }
        let xid = x.xid().unwrap();
        x.commit().unwrap();
        xid
    };
    let startup = |log: &mut Vec<String>| {
        let c = Cluster::startup(&s.dir, Default::default(), 16384, &mut |m| {
            log.push(m.message.render())
        })
        .unwrap();
        Arc::new(c)
    };

    // A commit record torn within its page.
    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    ins(&c, 1001..=1010, "a");
    c.checkpoint().unwrap();
    ins(&c, 2001..=2010, "b");
    let torn = ins(&c, 3001..=3001, "torn commit");
    std::mem::forget(c);
    let (recs, seg_size) = records_after_checkpoint(&s.dir);
    let last = recs.last().unwrap();
    assert_eq!((last.rmid, last.xid), (storage::xlog::RM_XACT_ID, torn));
    tear(&s.dir, last.lsn + (last.end - last.lsn) / 2, seg_size);
    let mut log = Vec::new();
    let c = startup(&mut log);
    assert!(
        log.iter()
            .any(|l| l.starts_with("incorrect resource manager data checksum")),
        "{log:?}"
    );
    assert!(log.iter().any(|l| l.starts_with("redo done at")), "{log:?}");
    assert_eq!(name_counts(&c, &t), "a|10\nb|10\nstock|100\n");

    // A record of a committed transaction spanning two WAL pages, its
    // second page never written.
    ins(&c, 3501..=3510, "c");
    let torn = ins(&c, 4001..=4300, "torn insert");
    std::mem::forget(c);
    let (recs, seg_size) = records_after_checkpoint(&s.dir);
    let page = |l: u64| l / 8192;
    let r = (recs.iter())
        .find(|r| r.xid == torn && page(r.lsn) != page(r.end - 1))
        .unwrap();
    tear(&s.dir, (page(r.lsn) + 1) * 8192, seg_size);
    let mut log = Vec::new();
    let c = startup(&mut log);
    assert!(
        log.iter()
            .any(|l| l.starts_with("invalid magic number 0000")),
        "{log:?}"
    );
    assert!(log.iter().any(|l| l.starts_with("redo done at")), "{log:?}");
    assert_eq!(name_counts(&c, &t), "a|10\nb|10\nc|10\nstock|100\n");
    ins(&c, 5001..=5001, "later");
    std::mem::forget(c);

    // 039_end_of_wal: a garbage header after the last record, its length
    // asking for more pages: the prev-link check ends WAL first.
    let (recs, seg_size) = records_after_checkpoint(&s.dir);
    let end = recs.last().unwrap().end;
    assert!(end % 8192 <= 8192 - 24, "header must fit on its page");
    {
        use std::io::{Seek, Write};
        let segno = end / seg_size;
        let name = format!("{:08X}{:08X}{:08X}", 1, 0, segno);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .open(s.dir.join("pg_wal").join(name))
            .unwrap();
        f.seek(std::io::SeekFrom::Start(end % seg_size)).unwrap();
        let mut h = Vec::new();
        h.extend(0x8000_0000u32.to_ne_bytes()); // xl_tot_len 2 GB
        h.extend(0u32.to_ne_bytes()); // xl_xid
        h.extend(0xdead_beefu64.to_ne_bytes()); // xl_prev
        h.extend([0u8; 8]); // info, rmid, pad, crc
        f.write_all(&h).unwrap();
    }
    let mut log = Vec::new();
    let c = startup(&mut log);
    assert!(
        log.iter()
            .any(|l| l.starts_with("record with incorrect prev-link 0/DEADBEEF")),
        "{log:?}"
    );
    c.shutdown().unwrap();
    drop(c);

    s.start();
    assert_eq!(
        s.psql("select name, count(*) from t group by name order by name"),
        "a|10\nb|10\nc|10\nlater|1\nstock|100\n"
    );
    let log = std::fs::read_to_string(s.dir.join("server.log")).unwrap();
    assert!(!log.contains("redo starts at"), "{log}");
}

/// P2-3a: stock crashes (immediate stop) after heap writes, committed and
/// aborted, with a checkpoint in between; we recover the folder.
#[test]
fn we_recover_stock_crash() {
    let Some(s) = Stock::init("stockcrash") else {
        return;
    };
    s.start();
    s.psql("create table t (id int, name text)");
    s.psql("insert into t select g, 'before' from generate_series(1, 300) g");
    s.psql("checkpoint");
    s.psql("insert into t select g, 'after' from generate_series(301, 700) g");
    s.psql("delete from t where id % 10 = 0");
    s.psql("update t set name = 'updated' where id % 7 = 0");
    s.psql("begin; insert into t select g, 'aborted' from generate_series(1, 50) g; rollback");
    let t = describe(&s);
    run(Command::new(s.bin.join("pg_ctl"))
        .args(["stop", "-w", "-m", "immediate", "-D"])
        .arg(&s.dir));

    let mut log = Vec::new();
    let c = Cluster::startup(&s.dir, Default::default(), 16384, &mut |m| {
        log.push(m.message.render())
    })
    .unwrap();
    let c = Arc::new(c);
    assert!(
        log.iter().any(|l| l.starts_with("redo starts at")),
        "{log:?}"
    );
    let want = "after|308\nbefore|232\nupdated|90\n";
    assert_eq!(name_counts(&c, &t), want);
    // (reads set hint bits: with checksums, logged)
    c.shutdown().unwrap();
    drop(c);
    s.start();
    assert_eq!(
        s.psql("select name, count(*) from t group by name order by name"),
        want
    );
    let log = std::fs::read_to_string(s.dir.join("server.log")).unwrap();
    assert!(!log.contains("redo starts at"), "{log}");
}

/// P2-39: recovery replays through a pool far smaller than what it
/// touches (16 frames; several MB of heap and btree pages), evicting as
/// it goes; the result matches what stock had committed, indexes too.
#[test]
fn we_recover_through_a_small_pool() {
    let Some(s) = Stock::init("smallpool") else {
        return;
    };
    s.start();
    s.psql("create table t (id int, name text)");
    s.psql("create index t_id on t (id)");
    s.psql("insert into t select g, 'before' from generate_series(1, 300) g");
    s.psql("checkpoint");
    s.psql("insert into t select g, 'after' from generate_series(301, 40000) g");
    s.psql("delete from t where id % 10 = 0");
    s.psql("update t set name = 'updated' where id % 7 = 0");
    let want = s.psql("select name, count(*) from t group by name order by name");
    let t = describe(&s);
    run(Command::new(s.bin.join("pg_ctl"))
        .args(["stop", "-w", "-m", "immediate", "-D"])
        .arg(&s.dir));

    let c = Cluster::startup(&s.dir, Default::default(), 16, &mut |_| {}).unwrap();
    let c = Arc::new(c);
    assert_eq!(name_counts(&c, &t), want);
    // (reads set hint bits: with checksums, logged)
    c.shutdown().unwrap();
    drop(c);
    s.start();
    s.psql("create extension if not exists amcheck");
    s.psql("select bt_index_check('t_id', true)");
    assert_eq!(
        s.psql("select name, count(*) from t group by name order by name"),
        want
    );
}
