//! `pg_node_tree` text against stock 19.0: every `adbin`, `conbin` and
//! `proargdefaults` of a stock cluster reads and writes back to the same
//! text, and the defaults our CREATE TABLE stores (`adbin` and the
//! `pg_depend` rows for what they use) equal stock's for the same table,
//! and writes check stock-made CHECK constraints (`conbin`) like stock.
//! Skips (passes with a message) when the stock binaries aren't built:
//! `scripts/build-upstream.sh`, or set `PG_BIN`.

use catalog::CatalogSnapshot;
use query::nodes::{out, read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use storage::Cluster;

/// Column lists: stock creates `s<i>`, we create `o<i>`; defaults must match.
const TABLES: &[&str] = &[
    "a int default 1+2, b text default 'x', c timestamptz default now()",
    "a varchar(5) default 'ab', b int8 default 7, c bool default true, d float8 default -1.5",
    "a name default 'n', b text default 'a' || 'b', c int2 default -3, d numeric default 1.5",
    "a char(3) default 'q', b int default null, c text default current_user, d date default current_date",
    "a int default -2147483648, b \"char\" default 'x', c float4 default -1.5, d oid default 4294967295",
    "a int8 default 9223372036854775807, b timestamp default localtimestamp, c time default localtime",
    "a text default case when 1 = 1 then 'y' else null end, b int default coalesce(null, 4)",
    "a bool default (1 in (1, 2)), b bool default (2 is distinct from 3), c int default nullif(1, 2)",
    "a bool default (not (true and false or null is null)), b bool default ((1 < 2) is not false)",
    "a text default 1::text, b int default '12'::int4, c varchar default 'v'::text",
    "a int default case 2 when 1 then 10 when 2 then 20 end, b text default case 'a' when 'b' then 'c' end",
    "a int default fd(1), b int default fd(1, 2, 'z')",
    "a int default fd(1, c => 'q'), b int default fd(d := 2, a => 1), c int default fd(b => 1, a => 2)",
    "a regclass default 'pg_class'::regclass, b regclass default 'ser'::regclass",
    "a name default current_schema, b text default session_user, c name default current_catalog",
];

/// Made by stock only, for more node kinds in the round trip.
const EXTRA: &str = "
create function fd(a int, b int default 2, c text default 'x' || 'y', d float8 default 1.5)
  returns int language sql as 'select a';
create domain dpos as int check (value > 0);
create domain dyn as varchar(3) check (value in ('yes', 'no'));
create table chk (a int, b text, c varchar(3),
  check (a > 0 and b is not null), check (b in ('x', 'y')),
  check (case when a = 1 then b = 'q' else coalesce(b, 'z') <> 'w' end),
  check (a is distinct from 5), check (nullif(a, 3) is not null), check (b::int > 0),
  check (c::text = 'x'), check (not (a = 2 or a = 3)), check ((a > 1) is true),
  check (b = any (array['p', c])), check (case b when 'p' then true end));
create table ser (id serial, n bigserial);
create table gen (a int, b int generated always as (a * 2) stored, c text default 'q' collate \"C\");
create table arr (a int[] default '{1,2}', b text[] default array['a', 'b']);
create table chk2 (a int check (a > 0), b text default 'd', constraint b_ok check (b <> 'bad'),
  constraint a_small check (a < 100));
create table chk3 (a int, b text, check (b::int > 0), check (a is distinct from 5),
  check (case when a = 1 then b = 'q' else coalesce(b, 'z') <> 'w' end));
";

/// Run by stock (one at a time) and then by us on the folder stock left.
const WRITES: &[&str] = &[
    "insert into chk2 values (1, 'ok') returning *",
    "insert into chk2 values (0, 'ok')",
    "insert into chk2 values (200, 'bad')",
    "insert into chk2 values (null, null) returning a, b",
    "insert into chk2 (a) values (5) returning *",
    "update chk2 set b = 'bad' where a = 1",
    "update chk2 set a = a + 1000 where a = 1",
    "insert into chk3 values (4, 'x')",
    "insert into chk3 values (5, '7')",
    "insert into chk3 values (1, 'q')",
    "insert into chk3 values (2, null), (3, '3') returning *",
    "insert into chk3 values (3, 'w')",
];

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

struct StopServer<'a>(&'a Path, &'a Path);
impl Drop for StopServer<'_> {
    fn drop(&mut self) {
        let _ = Command::new(self.0.join("pg_ctl"))
            .args(["stop", "-w", "-m", "fast", "-D"])
            .arg(self.1)
            .output();
    }
}

/// Stock's answers: `table|attnum|adbin` lines, the defaults'
/// dependencies other than on their column (`table|attnum|refclassid|
/// refobjid|refobjsubid|deptype`), and the output of each of [`WRITES`].
fn stock(bin: &Path, dir: &Path) -> (Vec<String>, Vec<String>, Vec<String>) {
    run(Command::new(bin.join("initdb"))
        .args(["-U", "postgres", "--auth=trust", "--no-sync", "--locale=C"])
        .args(["-E", "UTF8", "--no-instructions", "-D"])
        .arg(dir));
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    run(Command::new(bin.join("pg_ctl"))
        .args(["start", "-w", "-l"])
        .arg(dir.join("server.log"))
        .arg("-o")
        .arg(format!(
            "-p {port} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c autovacuum=off"
        ))
        .arg("-D")
        .arg(dir));
    let _stop = StopServer(bin, dir);
    let psql = |sql: &str| {
        run(Command::new(bin.join("psql"))
            .args([
                "-X",
                "-q",
                "-At",
                "-v",
                "ON_ERROR_STOP=1",
                "-h",
                "127.0.0.1",
            ])
            .args([
                "-p",
                &port.to_string(),
                "-U",
                "postgres",
                "-d",
                "postgres",
                "-c",
            ])
            .arg(sql))
    };
    psql(EXTRA);
    for (i, cols) in TABLES.iter().enumerate() {
        psql(&format!("create table s{i} ({cols})"));
    }
    let lines = |s: String| s.lines().map(str::to_string).collect::<Vec<_>>();
    let adbins = lines(psql(
        "select substr(c.relname, 2) || '|' || a.adnum || '|' || a.adbin::text from pg_attrdef a
         join pg_class c on c.oid = a.adrelid where c.relname ~ '^s[0-9]+$'
         order by c.relname, a.adnum",
    ));
    let deps = lines(psql(
        "select substr(c.relname, 2) || '|' || a.adnum || '|' || d.refclassid || '|' ||
           d.refobjid || '|' || d.refobjsubid || '|' || d.deptype::text
         from pg_depend d join pg_attrdef a on d.classid = 'pg_attrdef'::regclass and d.objid = a.oid
         join pg_class c on c.oid = a.adrelid
         where c.relname ~ '^s[0-9]+$' and d.refobjid <> a.adrelid
         order by c.relname, a.adnum, d.refclassid, d.refobjid",
    ));
    let writes = WRITES
        .iter()
        .map(|w| {
            let out = Command::new(bin.join("psql"))
                .args(["-X", "-q", "-At", "-h", "127.0.0.1"])
                .args([
                    "-p",
                    &port.to_string(),
                    "-U",
                    "postgres",
                    "-d",
                    "postgres",
                    "-c",
                ])
                .arg(w)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr)
        })
        .collect();
    (adbins, deps, writes)
}

#[test]
fn node_trees_match_stock() {
    let Some(bin) = bin_dir() else {
        eprintln!("skipping: stock 19.0 binaries not found (scripts/build-upstream.sh or PG_BIN)");
        return;
    };
    let dir =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("nodes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (stock_adbins, stock_deps, stock_writes) = stock(&bin, &dir);
    let cluster = Arc::new(Cluster::open(&dir).unwrap());
    let cat = CatalogSnapshot::load(&cluster, "postgres").unwrap();

    // Read → write gives back every stored tree.
    let mut trees = Vec::new();
    trees.extend(cat.rows.attrdef.iter().map(|d| (false, d.adbin.clone())));
    trees.extend(
        cat.rows
            .constraint
            .iter()
            .filter_map(|c| c.conbin.clone())
            .map(|t| (false, t)),
    );
    trees.extend(
        cat.rows
            .proc
            .iter()
            .filter_map(|p| p.proargdefaults.clone())
            .map(|t| (true, t)),
    );
    let mut bad = Vec::new();
    for (is_list, t) in &trees {
        let back = if *is_list {
            read::string_to_list(t).map(|l| out::list_to_string(&l))
        } else {
            read::string_to_node(t).map(|e| out::node_to_string(&e))
        };
        match back {
            Ok(b) if &b == t => {}
            Ok(b) => bad.push(format!("in:  {t}\nout: {b}")),
            Err(e) => bad.push(format!("in:  {t}\nerr: {}", e.message.render())),
        }
    }
    assert!(trees.len() > 70, "only {} trees", trees.len());
    assert!(
        bad.is_empty(),
        "{} of {} differ:\n{}",
        bad.len(),
        trees.len(),
        bad.join("\n")
    );

    // Function defaults of the parameters a call leaves out.
    let fd = cat.procs_named("fd").next().unwrap().oid;
    let types = |n: usize| {
        query::exec::expr::function_defaults(&cat, fd, n..4)
            .unwrap()
            .iter()
            .map(|e| e.typ())
            .collect::<Vec<_>>()
    };
    assert_eq!(types(1), [23, 25, 701]);
    assert_eq!(types(3), [701]);
    assert_eq!(types(4), [0u32; 0]);
    assert!(query::exec::expr::function_defaults(&cat, fd, [0]).is_err());
    let named = query::exec::expr::function_defaults(&cat, fd, [3, 1]).unwrap();
    assert_eq!(named.iter().map(|e| e.typ()).collect::<Vec<_>>(), [701, 23]);

    // Our CREATE TABLE stores the same defaults.
    let role = cat.authid_by_name("postgres").unwrap().oid;
    let public = cat.namespace_by_name("public").unwrap().oid;
    let flag = AtomicBool::new(false);
    let mut gucs = guc::Guc::new();
    let guc = std::cell::RefCell::new(&mut gucs);
    let session = query::Session::new(1);
    let xact = storage::Transaction::start(&cluster);
    let mut owned: Option<CatalogSnapshot> = None;
    for (i, cols) in TABLES.iter().enumerate() {
        let snap = owned.as_ref().unwrap_or(&cat);
        let sql = format!("create table o{i} ({cols})");
        let sp = snap.search_path("\"$user\", public", role, None).unwrap();
        let snapshot = xact.snapshot();
        let ctx = query::QueryCtx {
            xact: &xact,
            snapshot: &snapshot,
            xact_snapshot: false,
            read_only: false,
            role,
            superuser: true,
            catalog: snap,
            search_path: &sp,
            output: Default::default(),
            cancel: &flag,
            guc: &guc,
            session: &session,
            dt: query::exec::typeio::default_dt(),
        };
        let stmt = parser::raw_parser(&sql, Default::default(), &mut Vec::new())
            .unwrap()
            .remove(0);
        let r = query::utility::utility(&sql, &stmt.stmt, &ctx)
            .unwrap_or_else(|e| panic!("{sql}: {}", e.message.render()));
        let next = r.catalog.unwrap();
        owned = Some(next);
        xact.command_counter_increment().unwrap();
    }
    let snap = owned.as_ref().unwrap();
    let mut ours = Vec::new();
    let mut attrdef_of = std::collections::HashMap::new();
    for i in 0..TABLES.len() {
        let rel = snap.rel_by_name(&format!("o{i}"), public).unwrap();
        for a in snap.columns(rel.oid) {
            if let Some(d) = snap.attrdef(rel.oid, a.attnum) {
                ours.push(format!("{i}|{}|{}", a.attnum, d.adbin));
                attrdef_of.insert(d.oid, (i, a.attnum, rel.oid));
            }
        }
    }
    let diff = |what: &str, s: &[String], o: &[String]| {
        let only_s: Vec<_> = s.iter().filter(|l| !o.contains(l)).collect();
        let only_o: Vec<_> = o.iter().filter(|l| !s.contains(l)).collect();
        assert!(
            only_s.is_empty() && only_o.is_empty(),
            "{what} differ\nstock only:\n{only_s:#?}\nours only:\n{only_o:#?}"
        );
    };
    diff("adbin", &stock_adbins, &ours);

    // pg_depend rows of our defaults (classid pg_attrdef).
    let loc = snap.locator(&cluster, 2608).unwrap();
    let desc = snap.tuple_desc(2608);
    let mut deps = Vec::new();
    for t in xact.scan(loc, &xact.snapshot()).unwrap() {
        let v = t.unwrap().deform(xact.cluster(), snap, &desc).unwrap();
        let g = |i: usize| v[i].as_ref().unwrap().word();
        let (classid, objid) = (g(0) as u32, g(1) as u32);
        if classid != 2604 {
            continue;
        }
        let Some(&(i, attnum, relid)) = attrdef_of.get(&objid) else {
            continue;
        };
        if g(4) as u32 == relid {
            continue;
        }
        deps.push(format!(
            "{i}|{attnum}|{}|{}|{}|{}",
            g(3) as u32,
            g(4) as u32,
            g(5) as i32,
            g(6) as u8 as char
        ));
    }
    assert!(!stock_deps.is_empty());
    diff("dependencies", &stock_deps, &deps);
    xact.abort().unwrap();

    // Writes through CHECK constraints (in a fresh transaction).
    let xact = storage::Transaction::start(&cluster);
    let sp = cat.search_path("\"$user\", public", role, None).unwrap();
    for (w, theirs) in WRITES.iter().zip(&stock_writes) {
        let snapshot = xact.snapshot();
        let ctx = query::QueryCtx {
            xact: &xact,
            snapshot: &snapshot,
            xact_snapshot: false,
            read_only: false,
            role,
            superuser: true,
            catalog: &cat,
            search_path: &sp,
            output: Default::default(),
            cancel: &flag,
            guc: &guc,
            session: &session,
            dt: query::exec::typeio::default_dt(),
        };
        let stmt = parser::raw_parser(w, Default::default(), &mut Vec::new())
            .unwrap()
            .remove(0);
        let mine = match query::run(w, &stmt, &ctx) {
            Ok(r) => r
                .rows
                .iter()
                .map(|r| {
                    let v: Vec<&str> = r.iter().map(|v| v.as_deref().unwrap_or("")).collect();
                    v.join("|") + "\n"
                })
                .collect::<String>(),
            Err(e) => {
                let mut s = format!("ERROR:  {}\n", e.message.render());
                if let Some(d) = &e.detail {
                    s += &format!("DETAIL:  {}\n", d.render());
                }
                s
            }
        };
        assert_eq!(&mine, theirs, "{w}");
        xact.command_counter_increment().unwrap();
    }
    xact.abort().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
