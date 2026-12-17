//! CREATE/DROP TABLE through our catalog writes, checked against stock:
//! stock creates `s1.<name>`, we create the same `s2.<name>`; with OIDs
//! mapped, every catalog row must match. Stock then reads our table
//! through its catalog indexes, which our catalog writes maintain (see
//! the `indexing` module). Skips when the stock binaries aren't built.

use catalog::{CatalogSnapshot, ColumnDef, CreateTable};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use storage::{Cluster, Oid, Transaction, heapam};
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
    fn start(&self, extra: &str) {
        run(Command::new(self.bin.join("pg_ctl"))
            .args(["start", "-w", "-l"])
            .arg(self.dir.join("server.log"))
            .arg("-o")
            .arg(format!(
                "-p {} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c autovacuum=off {extra}",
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

/// Stock's `CREATE TABLE` bodies; we build the same from `ColumnDef`s.
const TABLES: &[(&str, &str)] = &[
    (
        "t",
        "(x int not null, y text default 'q', z int8, w name, v varchar(10) collate \"C\" not null)",
    ),
    ("small", "(a int, b varchar(10))"),
];

fn columns(cat: &CatalogSnapshot, table: &str, adbin: &HashMap<i16, String>) -> Vec<ColumnDef> {
    let ty = |n: &str| {
        cat.typ_by_name(n, catalog::PG_CATALOG_NAMESPACE)
            .unwrap()
            .oid
    };
    let col = |name: &str, t: &str, typmod: i32, not_null: bool, attnum: i16| ColumnDef {
        name: name.into(),
        typid: ty(t),
        typmod,
        ndims: 0,
        collation: None,
        not_null,
        not_null_name: None,
        default: adbin.get(&attnum).filter(|_| table == "t").cloned(),
        default_deps: Vec::new(),
        generated: 0,
        inhcount: 0,
        is_local: true,
        compression: 0,
        storage: 0,
        storage_clause: 0,
    };
    match table {
        "t" => vec![
            col("x", "int4", -1, true, 1),
            col("y", "text", -1, false, 2),
            col("z", "int8", -1, false, 3),
            col("w", "name", -1, false, 4),
            ColumnDef {
                collation: Some(950),
                ..col("v", "varchar", 14, true, 5)
            },
        ],
        "small" => vec![
            col("a", "int4", -1, false, 1),
            col("b", "varchar", 14, false, 2),
        ],
        "o" => vec![col("a", "int4", -1, false, 1)],
        _ => vec![col("a", "text", -1, false, 1)],
    }
}

/// The OIDs a table owns: itself, its types, defaults, constraints, TOAST
/// table and index.
fn objects(s: &Stock, qual: &str) -> Vec<String> {
    let q = format!(
        "with r as (select '{qual}'::regclass::oid o), tt as (select reltoastrelid o from pg_class where oid = (select o from r))
         select o from r union select reltype from pg_class where oid = (select o from r)
         union select typarray from pg_type where typrelid = (select o from r)
         union select o from tt where o <> 0 union select indexrelid from pg_index where indrelid = (select o from tt)
         union select oid from pg_attrdef where adrelid = (select o from r)
         union select oid from pg_constraint where conrelid = (select o from r) order by 1"
    );
    s.psql(&q).lines().map(String::from).collect()
}

/// Every catalog row about `objs`, numbers mapped through `map`.
fn dump(s: &Stock, objs: &[String], map: &HashMap<String, String>) -> Vec<String> {
    let set = format!("array[{}]::oid[]", objs.join(","));
    let class_cols = "oid, relname, relnamespace, reltype, reloftype, relowner, relam, relfilenode, reltablespace, relpages, reltuples, relallvisible, relallfrozen, reltoastrelid, relhasindex, relisshared, relpersistence, relkind, relnatts, relchecks, relhasrules, relhastriggers, relhassubclass, relrowsecurity, relforcerowsecurity, relispopulated, relreplident, relispartition, relrewrite, relfrozenxid <> 0, relminmxid, relacl, reloptions, relpartbound";
    let queries = [
        format!("select 'class', {class_cols} from pg_class where oid = any({set})"),
        format!("select 'att', * from pg_attribute where attrelid = any({set})"),
        format!("select 'type', * from pg_type where oid = any({set})"),
        format!("select 'con', * from pg_constraint where oid = any({set})"),
        format!("select 'def', * from pg_attrdef where oid = any({set})"),
        format!("select 'idx', * from pg_index where indexrelid = any({set})"),
        format!("select 'dep', * from pg_depend where objid = any({set}) or refobjid = any({set})"),
        format!(
            "select 'shdep', classid, objid, objsubid, refclassid, refobjid::regrole, deptype from pg_shdepend where objid = any({set})"
        ),
    ];
    let mut out: Vec<String> = queries
        .iter()
        .flat_map(|q| {
            s.psql(q)
                .lines()
                .map(|l| renumber(l, map))
                .collect::<Vec<_>>()
        })
        .collect();
    out.sort();
    out
}

/// Replace whole digit runs found in `map`, and the attribute version.
fn renumber(line: &str, map: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let mut digits = String::new();
    for ch in line.chars().chain(std::iter::once('\0')) {
        if ch.is_ascii_digit() {
            digits.push(ch);
            continue;
        }
        if !digits.is_empty() {
            let v = if out.ends_with("pg_attver=") {
                "V"
            } else {
                map.get(&digits).map_or(&digits[..], |s| s)
            };
            out.push_str(v);
            digits.clear();
        }
        if ch != '\0' {
            out.push(ch);
        }
    }
    out
}

#[test]
fn create_and_drop_like_stock() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found (scripts/build-upstream.sh or PG_BIN)");
        return;
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("catalog-ddl-{}", std::process::id()));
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
    let s = Stock { bin, dir, port };
    s.start("");
    s.psql("create role alice");
    s.psql("create schema s1 authorization alice");
    s.psql("create schema s2 authorization alice");
    for (name, body) in TABLES {
        s.psql(&format!("create table s1.{name} {body}"));
    }
    s.psql("set role alice; create table s1.o (a int)");
    s.psql("create table s1.victim (a text not null); comment on table s1.victim is 'bye'");
    let adbin: HashMap<i16, String> = s
        .psql("select adnum, adbin from pg_attrdef where adrelid = 's1.t'::regclass")
        .lines()
        .map(|l| {
            let (n, b) = l.split_once('|').unwrap();
            (n.parse().unwrap(), b.to_string())
        })
        .collect();
    let toast_index_file = |s: &Stock, qual: &str| {
        let p = s.psql(&format!(
            "select pg_relation_filepath(indexrelid) from pg_index where indrelid = (select reltoastrelid from pg_class where oid = '{qual}'::regclass)"
        ));
        s.dir.join(p.trim())
    };
    let stock_meta = std::fs::read(toast_index_file(&s, "s1.t")).unwrap();
    let victim_file = s
        .dir
        .join(s.psql("select pg_relation_filepath('s1.victim')").trim());
    s.stop();

    let c = Arc::new(Cluster::open(&s.dir).unwrap());
    let cat = CatalogSnapshot::load(&c, "postgres").unwrap();
    let s2 = cat.namespace_by_name("s2").unwrap().oid;
    let alice = cat.authid_by_name("alice").unwrap().oid;
    let def = |name: &str, owner: Oid| CreateTable {
        name: name.into(),
        namespace: s2,
        owner,
        columns: columns(&cat, name, &adbin),
        persistence: b'p',
        options: Vec::new(),
        toast_options: Vec::new(),
        tablespace: 0,
        parents: Vec::new(),
        reserved_constraint_names: Vec::new(),
        inherited_not_nulls: Vec::new(),
        kind: b'r',
        am: 2,
        allow_anyarray: false,
    };

    // 1. Create the twins and fill one; committed.
    let x = Transaction::start(&c);
    let (t_oid, cat2) = cat.create_table(&x, &def("t", 10)).unwrap();
    x.command_counter_increment().unwrap();
    let (_, cat2) = cat2.create_table(&x, &def("small", 10)).unwrap();
    x.command_counter_increment().unwrap();
    let (_, cat2) = cat2.create_table(&x, &def("o", alice)).unwrap();
    x.command_counter_increment().unwrap();
    let e = cat2.create_table(&x, &def("t", 10)).err().unwrap();
    assert_eq!(e.message.render(), "relation \"t\" already exists");
    let desc = cat2.tuple_desc(t_oid);
    let loc = cat2.locator(&c, t_oid).unwrap();
    for i in 0..5 {
        let vals = vec![
            Some(Datum::from_i32(i)),
            (i != 2).then(|| Datum::from_bytes(format!("row {i}").into_bytes())),
            Some(Datum::from_i64(i as i64 * 1_000_000_000_000)),
            Some(Datum::from_bytes(types::namein("nm"))),
            Some(Datum::from_bytes(&b"v"[..])),
        ];
        heapam::insert(&x, loc, &desc, &vals).unwrap();
    }
    x.commit().unwrap();

    // 2. Drop a stock-made table and one made and dropped in one transaction.
    let x = Transaction::start(&c);
    let victim = cat2
        .rel_by_name("victim", cat2.namespace_by_name("s1").unwrap().oid)
        .unwrap()
        .oid;

    // (the allow_system_table_mods "is a system catalog" check is the
    // caller's, query/tablecmds.rs; past it, the catalog is pinned)
    let e = cat2.drop_table(&x, 1259).err().unwrap();
    assert_eq!(
        e.message.render(),
        "cannot drop table pg_class because it is required by the database system"
    );
    let cat3 = cat2.drop_table(&x, victim).unwrap();
    let s1 = cat2.namespace_by_name("s1").unwrap().oid;
    assert!(cat3.rel(victim).is_none() && cat3.typ_by_name("victim", s1).is_none());
    x.command_counter_increment().unwrap();
    let (tmp, cat3) = cat3.create_table(&x, &def("tmp", 10)).unwrap();
    x.command_counter_increment().unwrap();
    let tmp_file = c
        .smgr
        .exists(&cat3.locator(&c, tmp).unwrap(), storage::Fork::Main);
    assert!(tmp_file);
    let tmp_loc = cat3.locator(&c, tmp).unwrap();
    let cat3 = cat3.drop_table(&x, tmp).unwrap();
    x.commit().unwrap();
    // empty tombstones until the next checkpoint (md.c mdunlinkfork)
    assert_eq!(std::fs::metadata(&victim_file).unwrap().len(), 0);
    assert!(c.smgr.is_tombstone(&tmp_loc) && c.smgr.file_number_taken(&tmp_loc));
    c.checkpoint().unwrap();
    assert!(!victim_file.exists());
    assert!(!c.smgr.exists(&tmp_loc, storage::Fork::Main));
    assert!(!c.smgr.file_number_taken(&tmp_loc));
    // Published `cat` while step 1 and 2 committed: merging step 2's
    // changes rereads what it touched and matches a fresh load.
    let fresh = CatalogSnapshot::load(&c, "postgres").unwrap();
    let merged = cat.merge(&c, &cat2, &cat3).unwrap();
    assert!(merged.rel(victim).is_none() && merged.rel(t_oid).is_some());
    let n = |s: &CatalogSnapshot| (s.rows.class.len(), s.rows.attribute.len(), s.rows.typ.len());
    assert_eq!(n(&merged), n(&fresh));

    // 3. Aborted create: rows dead, file gone.
    let x = Transaction::start(&c);
    let (ab, cat4) = cat3.create_table(&x, &def("aborted", 10)).unwrap();
    let ab_loc = cat4.locator(&c, ab).unwrap();
    assert!(c.smgr.exists(&ab_loc, storage::Fork::Main));
    x.abort().unwrap();
    assert!(c.smgr.is_tombstone(&ab_loc));
    c.checkpoint().unwrap();
    assert!(!c.smgr.exists(&ab_loc, storage::Fork::Main));

    // Reloading from disk gives the same tables as the edited snapshots.
    let fresh = CatalogSnapshot::load(&c, "postgres").unwrap();
    let names = |k: &CatalogSnapshot| {
        let mut v: Vec<String> = k
            .rows
            .class
            .iter()
            .filter(|r| r.oid >= 16384)
            .map(|r| r.relname.clone())
            .collect();
        v.sort();
        v
    };
    assert_eq!(names(&fresh), names(&cat3));
    assert!(
        names(&fresh).contains(&"t".to_string()) && !names(&fresh).contains(&"victim".to_string())
    );
    assert_eq!(fresh.tuple_desc(t_oid), desc);
    c.shutdown().unwrap();
    drop(c);

    // Stock, looking at catalogs by heap scan only.
    s.start("");
    // (table, owned objects, catalog rows): t has rel, 2 types, a default,
    // 2 NOT NULLs, TOAST table + index.
    for (name, nobj, nrows) in [("t", 8, 40), ("small", 3, 14), ("o", 3, 14)] {
        let (a, b) = (
            objects(&s, &format!("s1.{name}")),
            objects(&s, &format!("s2.{name}")),
        );
        assert_eq!((a.len(), b.len()), (nobj, nobj), "{name}: {a:?} vs {b:?}");
        let mut map: HashMap<String, String> = b.iter().cloned().zip(a.iter().cloned()).collect();
        map.insert(
            s2.to_string(),
            s.psql("select 's1'::regnamespace::oid").trim().to_string(),
        );
        let want = dump(&s, &a, &HashMap::new());
        assert_eq!(want.len(), nrows, "{name}: {want:#?}");
        assert_eq!(dump(&s, &b, &map), want, "{name}");
    }
    assert_eq!(
        s.psql("select x, y, z, w, v from s2.t order by x"),
        "0|row 0|0|nm|v\n1|row 1|1000000000000|nm|v\n2||2000000000000|nm|v\n3|row 3|3000000000000|nm|v\n4|row 4|4000000000000|nm|v\n"
    );
    assert_eq!(
        s.psql("select count(*) from pg_class where relname in ('victim', 'tmp', 'aborted')"),
        "0\n"
    );
    assert_eq!(
        s.psql("select count(*) from pg_description"),
        s.psql("select count(*) from pg_description where objoid < 16384")
    );
    // Our empty btree is the one stock builds (but for LSN and checksum),
    // and stock can insert through it: a value big enough to go to TOAST.
    let ours = std::fs::read(toast_index_file(&s, "s2.t")).unwrap();
    assert_eq!(ours.len(), stock_meta.len());
    assert_eq!(ours[10..], stock_meta[10..]);
    s.psql("insert into s2.t (x, y, v) values (9, (select string_agg(md5(i::text), '') from generate_series(1, 2000) i), 'big')");
    assert_eq!(s.psql("select length(y) from s2.t where x = 9"), "64000\n");
    assert_eq!(
        s.psql(&format!(
            "select count(*) > 0 from pg_toast.pg_toast_{t_oid}"
        )),
        "t\n"
    );
    s.stop();
    let _ = std::fs::remove_dir_all(&s.dir);
}
