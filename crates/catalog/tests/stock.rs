//! Load the catalogs of a folder made by stock 19.0 `initdb` (plus some
//! schemas, tables, a function, an operator and a type) and compare lookups
//! with what a stock server says. Skips (passes with a message) when the
//! stock binaries aren't built: `scripts/build-upstream.sh`, or set `PG_BIN`.

use catalog::{CatalogSnapshot, FuncOpts, SearchPath};
use guc::split_identifier_string;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use storage::{Cluster, Oid};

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

const SETUP: &[&str] = &[
    "create schema s1",
    "create table s1.t (a int)",
    "create table public.t (b int not null default 42, c text)",
    "alter table public.t add column d int default 7",
    "create table public.pg_class (x int)",
    "create role alice",
    "create schema alice authorization alice",
    "create table alice.t (z int)",
    "create function s1.int4pl(int4, int4) returns int4 language sql as 'select 1'",
    "create operator s1.+ (function = s1.int4pl, leftarg = int4, rightarg = int4)",
    "create type s1.int4 as (q int)",
];

const CATALOGS: &[&str] = &[
    "pg_database",
    "pg_authid",
    "pg_namespace",
    "pg_class",
    "pg_attribute",
    "pg_type",
    "pg_proc",
    "pg_aggregate",
    "pg_operator",
    "pg_cast",
    "pg_attrdef",
    "pg_constraint",
    "pg_collation",
    "pg_am",
    "pg_opclass",
    "pg_opfamily",
    "pg_amop",
    "pg_amproc",
];

/// Whole-catalog dumps compared row by row.
const DUMPS: &[&str] = &[
    "select oid, oprname, oprleft, oprright, oprnamespace from pg_operator",
    "select oid, castsource, casttarget from pg_cast",
    "select oid, amopfamily, amoplefttype, amoprighttype, amopstrategy, amopopr from pg_amop",
    "select oid, amprocfamily, amproclefttype, amprocrighttype, amprocnum, amproc::oid from pg_amproc",
    "select oid, typname, typnamespace, typinput::oid, typarray from pg_type",
    "select oid, proname, pronamespace, proargtypes, prorettype, prolang, prosrc, proallargtypes, proargmodes from pg_proc",
    "select attrelid, attnum, attname, atttypid, attnotnull, atthasdef, atthasmissing, attisdropped from pg_attribute",
    "select oid, conname, contype, conrelid, conkey from pg_constraint",
    "select aggfnoid::oid, aggkind, aggtransfn::oid, aggfinalfn::oid, aggsortop, aggtranstype, agginitval from pg_aggregate",
    "select adrelid, adnum, adbin from pg_attrdef",
    "select oid, opcmethod, opcintype from pg_opclass where opcdefault",
    "select oid, rolname, rolsuper from pg_authid",
    "select oid, collname, collencoding, collnamespace from pg_collation",
];

const PATHS: &[&str] = &[
    "\"$user\", public",
    "public, pg_catalog",
    "s1",
    "s1, pg_catalog",
    "nosuch, s1, public",
    "pg_catalog, s1",
    "",
    "public, public, S1",
    "\"S1\", public",
];

/// Per search path: (stock query, how we answer it).
const PATH_ITEMS: &[&str] = &[
    "select current_schemas(true)::text",
    "select 't'::regclass::oid",
    "select 'pg_class'::regclass::oid",
    "select 'int4'::regtype::oid",
    "select 'int4pl'::regproc::oid",
    "select '+(int4,int4)'::regoperator::oid",
];

const LOOKUPS: &[&str] = &[
    "select 'int4pl'::regproc::oid",
    "select 'pg_catalog.int4'::regtype::oid",
    "select 'pg_catalog.int4[]'::regtype::oid",
    "select 'nosuch.t'::regclass::oid",
    "select 's1.nosuch'::regclass::oid",
    "select 'nosuchtype'::regtype::oid",
    "select 'nosuch.int4'::regtype::oid",
    "select 'otherdb.public.t'::regclass::oid",
    "select 'postgres.public.t'::regclass::oid",
    "select 'pg_temp.t'::regclass::oid",
    "select oid from pg_opclass where opcname = 'text_ops' and opcmethod = 403",
    // RangeVarGetRelid without missing_ok, as table_openrv does.
    "truncate nosuch.t",
    "truncate s1.nosuch",
    "truncate nosuch",
    "truncate otherdb.s1.t",
];

struct Stock {
    dir: PathBuf,
    answers: HashMap<String, String>,
}

/// psql's answer: the output, or `ERROR: <message>`.
fn psql(bin: &Path, port: &str, cmds: &[&str]) -> String {
    let mut cmd = Command::new(bin.join("psql"));
    cmd.args([
        "-X",
        "-q",
        "-At",
        "-v",
        "ON_ERROR_STOP=1",
        "-h",
        "127.0.0.1",
    ])
    .args(["-p", port, "-U", "postgres", "-d", "postgres"]);
    for c in cmds {
        cmd.args(["-c", c]);
    }
    let out = cmd.output().expect("spawn psql");
    if out.status.success() {
        return String::from_utf8(out.stdout)
            .unwrap()
            .trim_end()
            .to_string();
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let line = err
        .lines()
        .find_map(|l| l.split_once("ERROR:  "))
        .unwrap_or_else(|| panic!("psql failed: {err}"));
    format!("ERROR: {}", line.1)
}

fn path_key(path: &str, role: &str, item: &str) -> String {
    format!("{role}|{path}|{item}")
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

fn stock() -> Option<&'static Stock> {
    static S: OnceLock<Option<Stock>> = OnceLock::new();
    S.get_or_init(|| {
        let Some(bin) = bin_dir() else {
            eprintln!(
                "skipping: stock 19.0 binaries not found (scripts/build-upstream.sh or PG_BIN)"
            );
            return None;
        };
        let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        for e in std::fs::read_dir(&tmp).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with("catalog-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let dir = tmp.join(format!("catalog-stock-{}", std::process::id()));
        run(Command::new(bin.join("initdb"))
            .args(["-U", "postgres", "--auth=trust", "--no-sync"])
            .args(["--no-instructions", "-D"])
            .arg(&dir));
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
            .to_string();
        run(Command::new(bin.join("pg_ctl"))
            .args(["start", "-w", "-l"])
            .arg(dir.join("server.log"))
            .arg("-o")
            .arg(format!(
                "-p {port} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' -c autovacuum=off"
            ))
            .arg("-D")
            .arg(&dir));
        let stop = StopServer(&bin, &dir);
        for q in SETUP {
            let r = psql(&bin, &port, &[q]);
            assert!(!r.starts_with("ERROR"), "{q}: {r}");
        }
        let mut answers = HashMap::new();
        let mut ask = |key: String, cmds: &[&str]| {
            answers.insert(key, psql(&bin, &port, cmds));
        };
        for c in CATALOGS {
            let q = format!("select count(*) from {c}");
            ask(q.clone(), &[&q]);
        }
        for q in DUMPS.iter().chain(LOOKUPS) {
            ask(q.to_string(), &[q]);
        }
        let cols = "select attname, atttypid, attnum from pg_attribute where attrelid = 'pg_catalog.pg_class'::regclass and attnum > 0 order by attnum";
        ask(cols.into(), &[cols]);
        ask("internal".into(), &["select count(*) from pg_proc where prolang = 12"]);
        // SET would quote a string literal as one name; set_config doesn't.
        for path in PATHS {
            let set = format!("select set_config('search_path', $${path}$$, false) is null");
            for item in PATH_ITEMS {
                ask(path_key(path, "postgres", item), &[&set, item]);
            }
        }
        for item in PATH_ITEMS {
            let set = "select current_user is null; set role alice";
            ask(path_key("\"$user\", public", "alice", item), &[set, item]);
        }
        // Drop the "f" line the first command printed.
        for v in answers.values_mut() {
            if let Some(rest) = v.strip_prefix("f\n") {
                *v = rest.to_string();
            }
        }
        drop(stop);
        Some(Stock { dir, answers })
    })
    .as_ref()
}

fn snapshot() -> Option<(&'static Stock, &'static CatalogSnapshot)> {
    static C: OnceLock<Option<CatalogSnapshot>> = OnceLock::new();
    let s = stock()?;
    let c = C.get_or_init(|| {
        let cluster = Cluster::open(&s.dir).unwrap();
        Some(CatalogSnapshot::load(&cluster, "postgres").unwrap())
    });
    Some((s, c.as_ref()?))
}

impl Stock {
    fn get(&self, key: &str) -> &str {
        self.answers
            .get(key)
            .unwrap_or_else(|| panic!("no answer for {key}"))
    }
    fn sorted(&self, key: &str) -> Vec<String> {
        let mut v: Vec<String> = self.get(key).lines().map(String::from).collect();
        v.sort();
        v
    }
}

fn err(e: errors::PgError) -> String {
    format!("ERROR: {}", e.message.render())
}

/// psql text of an array of numbers (or `"char"`s).
fn arr<T: ToString>(v: &[T]) -> String {
    format!(
        "{{{}}}",
        v.iter().map(T::to_string).collect::<Vec<_>>().join(",")
    )
}
fn opt<T: ToString>(v: &Option<Vec<T>>) -> String {
    v.as_ref().map_or(String::new(), |v| arr(v))
}
fn b(v: bool) -> &'static str {
    if v { "t" } else { "f" }
}
fn ch(c: u8) -> char {
    c as char
}

fn role(c: &CatalogSnapshot, name: &str) -> Oid {
    c.authid_by_name(name).unwrap().oid
}

/// `RangeVarGetRelid` on a dotted name.
fn relid(
    c: &CatalogSnapshot,
    sp: &SearchPath,
    s: &str,
    missing_ok: bool,
) -> Result<Option<Oid>, String> {
    let names = split_identifier_string(s, b'.', "UTF8").unwrap();
    let (cat, schema, rel) = match names.as_slice() {
        [r] => (None, None, r),
        [s, r] => (None, Some(s.as_str()), r),
        [d, s, r] => (Some(d.as_str()), Some(s.as_str()), r),
        _ => unreachable!(),
    };
    c.range_var_get_relid(sp, cat, schema, rel, missing_ok)
        .map_err(err)
}

/// `'<s>'::regclass::oid` our way (regclassin: missing_ok, own message).
fn regclass(c: &CatalogSnapshot, sp: &SearchPath, s: &str) -> String {
    match relid(c, sp, s, true) {
        Ok(Some(oid)) => oid.to_string(),
        Ok(None) => format!("ERROR: relation \"{s}\" does not exist"),
        Err(e) => e,
    }
}

/// `'<s>'::regtype::oid` for `name` or `schema.name`, maybe with `[]`.
fn regtype(c: &CatalogSnapshot, sp: &SearchPath, s: &str) -> String {
    let (s, array) = match s.strip_suffix("[]") {
        Some(s) => (s, true),
        None => (s, false),
    };
    let names = split_identifier_string(s, b'.', "UTF8").unwrap();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    match c.typename_type_id(sp, &names, array) {
        Ok(oid) => oid.to_string(),
        Err(e) => err(e),
    }
}

/// `'<name>'::regproc::oid` (regprocin: the name must be unique).
fn regproc(c: &CatalogSnapshot, sp: &SearchPath, name: &str) -> String {
    let (cands, _) = c
        .func_candidates(sp, &[name], None, FuncOpts::default())
        .unwrap();
    match cands.as_slice() {
        [one] => one.oid.to_string(),
        [] => format!("ERROR: function \"{name}\" does not exist"),
        _ => format!("ERROR: more than one function named \"{name}\""),
    }
}

/// `'<op>(<l>,<r>)'::regoperator::oid`.
fn regoperator(c: &CatalogSnapshot, sp: &SearchPath, op: &str, ln: &str, rn: &str) -> String {
    let (Ok(l), Ok(r)) = (
        c.typename_type_id(sp, &[ln], false),
        c.typename_type_id(sp, &[rn], false),
    ) else {
        unreachable!()
    };
    match c.oper_get_oprid(sp, &[op], l, r).unwrap() {
        Some(oid) => oid.to_string(),
        None => format!("ERROR: operator does not exist: {op}({ln},{rn})"),
    }
}

fn path_item(c: &CatalogSnapshot, sp: &SearchPath, item: &str) -> String {
    match item {
        "select current_schemas(true)::text" => {
            let names: Vec<&str> = sp
                .path
                .iter()
                .map(|&n| c.namespace(n).unwrap().nspname.as_str())
                .collect();
            arr(&names)
        }
        "select 't'::regclass::oid" => regclass(c, sp, "t"),
        "select 'pg_class'::regclass::oid" => regclass(c, sp, "pg_class"),
        "select 'int4'::regtype::oid" => regtype(c, sp, "int4"),
        "select 'int4pl'::regproc::oid" => regproc(c, sp, "int4pl"),
        "select '+(int4,int4)'::regoperator::oid" => regoperator(c, sp, "+", "int4", "int4"),
        _ => unreachable!("{item}"),
    }
}

#[test]
fn row_counts_match() {
    let Some((s, c)) = snapshot() else { return };
    let r = &c.rows;
    let ours = [
        r.database.len(),
        r.authid.len(),
        r.namespace.len(),
        r.class.len(),
        r.attribute.len(),
        r.typ.len(),
        r.proc.len(),
        r.aggregate.len(),
        r.operator.len(),
        r.cast.len(),
        r.attrdef.len(),
        r.constraint.len(),
        r.collation.len(),
        r.am.len(),
        r.opclass.len(),
        r.opfamily.len(),
        r.amop.len(),
        r.amproc.len(),
    ];
    for (cat, n) in CATALOGS.iter().zip(ours) {
        assert_eq!(
            n.to_string(),
            s.get(&format!("select count(*) from {cat}")),
            "{cat}"
        );
    }
}

#[test]
fn dumps_match() {
    let Some((s, c)) = snapshot() else { return };
    let r = &c.rows;
    for q in DUMPS {
        let mut ours: Vec<String> = match q.split(" from ").nth(1).unwrap() {
            "pg_operator" => r
                .operator
                .iter()
                .map(|o| {
                    // Through OPERNAMENSP, so the cache key is checked too.
                    let o = c.oper_by_key(&o.oprname, o.oprleft, o.oprright, o.oprnamespace);
                    let o = o.unwrap();
                    let n = &o.oprname;
                    format!(
                        "{}|{n}|{}|{}|{}",
                        o.oid, o.oprleft, o.oprright, o.oprnamespace
                    )
                })
                .collect(),
            "pg_cast" => r
                .cast
                .iter()
                .map(|x| c.cast(x.castsource, x.casttarget).unwrap())
                .map(|x| format!("{}|{}|{}", x.oid, x.castsource, x.casttarget))
                .collect(),
            "pg_amop" => r
                .amop
                .iter()
                .map(|a| {
                    let a = c.amop(
                        a.amopfamily,
                        a.amoplefttype,
                        a.amoprighttype,
                        a.amopstrategy,
                    );
                    let a = a.unwrap();
                    assert!(c.amops_of(a.amopopr).any(|x| x.oid == a.oid));
                    format!(
                        "{}|{}|{}|{}|{}|{}",
                        a.oid,
                        a.amopfamily,
                        a.amoplefttype,
                        a.amoprighttype,
                        a.amopstrategy,
                        a.amopopr
                    )
                })
                .collect(),
            "pg_amproc" => r
                .amproc
                .iter()
                .map(|a| {
                    let a = c.amproc(
                        a.amprocfamily,
                        a.amproclefttype,
                        a.amprocrighttype,
                        a.amprocnum,
                    );
                    let a = a.unwrap();
                    let (f, l, rt) = (a.amprocfamily, a.amproclefttype, a.amprocrighttype);
                    format!("{}|{f}|{l}|{rt}|{}|{}", a.oid, a.amprocnum, a.amproc)
                })
                .collect(),
            "pg_type" => r
                .typ
                .iter()
                .map(|t| c.typ_by_name(&t.typname, t.typnamespace).unwrap())
                .map(|t| {
                    let n = &t.typname;
                    format!(
                        "{}|{n}|{}|{}|{}",
                        t.oid, t.typnamespace, t.typinput, t.typarray
                    )
                })
                .collect(),
            "pg_proc" => r
                .proc
                .iter()
                .map(|p| {
                    let args: Vec<String> = p.proargtypes.iter().map(Oid::to_string).collect();
                    let modes = p
                        .proargmodes
                        .as_ref()
                        .map(|m| m.iter().map(|&x| ch(x)).collect());
                    format!(
                        "{}|{}|{}|{}|{}|{}|{}|{}|{}",
                        p.oid,
                        p.proname,
                        p.pronamespace,
                        args.join(" "),
                        p.prorettype,
                        p.prolang,
                        p.prosrc,
                        opt(&p.proallargtypes),
                        opt::<char>(&modes)
                    )
                })
                .collect(),
            "pg_attribute" => r
                .attribute
                .iter()
                .map(|a| {
                    let a = c.attribute(a.attrelid, a.attnum).unwrap();
                    assert_eq!(c.attribute_by_name(a.attrelid, &a.attname), Some(a));
                    format!(
                        "{}|{}|{}|{}|{}|{}|{}|{}",
                        a.attrelid,
                        a.attnum,
                        a.attname,
                        a.atttypid,
                        b(a.attnotnull),
                        b(a.atthasdef),
                        b(a.atthasmissing),
                        b(a.attisdropped)
                    )
                })
                .collect(),
            "pg_constraint" => r
                .constraint
                .iter()
                .map(|k| {
                    let (n, t) = (&k.conname, ch(k.contype));
                    format!("{}|{n}|{t}|{}|{}", k.oid, k.conrelid, opt(&k.conkey))
                })
                .collect(),
            "pg_aggregate" => r
                .aggregate
                .iter()
                .map(|a| c.aggregate(a.aggfnoid).unwrap())
                .map(|a| {
                    format!(
                        "{}|{}|{}|{}|{}|{}|{}",
                        a.aggfnoid,
                        ch(a.aggkind),
                        a.aggtransfn,
                        a.aggfinalfn,
                        a.aggsortop,
                        a.aggtranstype,
                        a.agginitval.as_deref().unwrap_or("")
                    )
                })
                .collect(),
            "pg_attrdef" => r
                .attrdef
                .iter()
                .map(|d| c.attrdef(d.adrelid, d.adnum).unwrap())
                .map(|d| format!("{}|{}|{}", d.adrelid, d.adnum, d.adbin))
                .collect(),
            "pg_opclass where opcdefault" => r
                .opclass
                .iter()
                .filter(|o| o.opcdefault)
                .map(|o| format!("{}|{}|{}", o.oid, o.opcmethod, o.opcintype))
                .collect(),
            "pg_authid" => r
                .authid
                .iter()
                .map(|a| format!("{}|{}|{}", a.oid, a.rolname, b(a.rolsuper)))
                .collect(),
            "pg_collation" => r
                .collation
                .iter()
                .map(|x| c.collation_by_name(&x.collname, x.collencoding, x.collnamespace))
                .map(|x| x.unwrap())
                .map(|x| {
                    let n = &x.collname;
                    format!("{}|{n}|{}|{}", x.oid, x.collencoding, x.collnamespace)
                })
                .collect(),
            other => unreachable!("{other}"),
        };
        ours.sort();
        assert_eq!(ours, s.sorted(q), "{q}");
    }
}

#[test]
fn pg_class_columns() {
    let Some((s, c)) = snapshot() else { return };
    let sp = c
        .search_path("\"$user\", public", role(c, "postgres"), None)
        .unwrap();
    let relid = c
        .range_var_get_relid(&sp, None, Some("pg_catalog"), "pg_class", false)
        .unwrap()
        .unwrap();
    let ours: Vec<String> = c
        .columns(relid)
        .iter()
        .map(|a| format!("{}|{}|{}", a.attname, a.atttypid, a.attnum))
        .collect();
    let q = "select attname, atttypid, attnum from pg_attribute where attrelid = 'pg_catalog.pg_class'::regclass and attnum > 0 order by attnum";
    assert_eq!(ours.join("\n"), s.get(q));
    // The hardcoded bootstrap descriptor agrees with the one we build.
    assert_eq!(
        c.tuple_desc(relid),
        storage::bootstrap::desc(storage::bootstrap::PG_CLASS).unwrap()
    );
}

#[test]
fn lookups_match() {
    let Some((s, c)) = snapshot() else { return };
    let sp = c
        .search_path("\"$user\", public", role(c, "postgres"), None)
        .unwrap();
    for q in LOOKUPS {
        if let Some(name) = q.strip_prefix("truncate ") {
            let e = relid(c, &sp, name, false).unwrap_err();
            assert_eq!(e, s.get(q), "{q}");
            continue;
        }
        let lit = q.split('\'').nth(1).unwrap();
        let ours = if q.contains("regproc") {
            regproc(c, &sp, lit)
        } else if q.contains("regtype") {
            regtype(c, &sp, lit)
        } else if q.contains("regclass") {
            regclass(c, &sp, lit)
        } else {
            let opc = c.default_opclass(types::typoid::VARCHAR, 403).unwrap();
            opc.unwrap().to_string()
        };
        assert_eq!(ours, s.get(q), "{q}");
    }
    let plus = regoperator(c, &sp, "+", "int4", "int4");
    assert_eq!(plus, "551");
    // Exact-match default opclasses.
    for o in c.rows.opclass.iter().filter(|o| o.opcdefault) {
        let got = c.default_opclass(o.opcintype, o.opcmethod).unwrap();
        assert_eq!(got, Some(o.oid), "{}", o.opcname);
    }
}

#[test]
fn search_paths_match() {
    let Some((s, c)) = snapshot() else { return };
    let mut cases: Vec<(&str, &str)> = PATHS.iter().map(|p| (*p, "postgres")).collect();
    cases.push(("\"$user\", public", "alice"));
    for (path, who) in cases {
        let sp = c.search_path(path, role(c, who), None).unwrap();
        for item in PATH_ITEMS {
            let key = path_key(path, who, item);
            assert_eq!(path_item(c, &sp, item), s.get(&key), "{key}");
        }
    }
    let sp = c
        .search_path("pg_temp, public", role(c, "postgres"), None)
        .unwrap();
    assert!(sp.temp_creation_pending);
    let sp = c
        .search_path("\"\", s1", role(c, "postgres"), None)
        .unwrap();
    assert_eq!(sp.creation, c.namespace_by_name("s1").map(|n| n.oid));
}

#[test]
fn defaults_and_missing_values() {
    let Some((_, c)) = snapshot() else { return };
    let sp = c.search_path("public", role(c, "postgres"), None).unwrap();
    let t = c
        .range_var_get_relid(&sp, None, None, "t", false)
        .unwrap()
        .unwrap();
    let cols = c.columns(t);
    assert_eq!(cols.len(), 3);
    assert!(cols[0].attnotnull && cols[0].atthasdef);
    assert!(
        c.attrdef(t, 1)
            .unwrap()
            .adbin
            .contains(":constvalue 4 [ 42 0 0 0 0 0 0 0 ]")
    );
    assert_eq!(cols[0].missing_value(), None);
    assert_eq!(cols[2].missing_value(), Some(types::Datum::from_i32(7)));
    let nn: Vec<_> = c.constraints_of(t).filter(|k| k.contype == b'n').collect();
    assert_eq!(nn.len(), 1);
    assert_eq!(nn[0].conkey.as_deref(), Some(&[1i16][..]));
}

#[test]
fn builtin_registry() {
    let Some((s, c)) = snapshot() else { return };
    let sp = c.search_path("", role(c, "postgres"), None).unwrap();
    let (cands, _) = c
        .func_candidates(&sp, &["int4pl"], Some(2), FuncOpts::default())
        .unwrap();
    let f = c.builtin(cands[0].oid).expect("int4pl is implemented");
    let three = f(&[types::Datum::from_i32(1), types::Datum::from_i32(2)]).unwrap();
    assert_eq!(three.as_i32(), 3);
    let io = c.type_io(types::typoid::INT4).unwrap();
    assert_eq!((io.input)("42", -1).unwrap().as_i32(), 42);
    assert!(c.type_io(1007).is_none()); // int4[]: array_in not done yet

    let internal: usize = s.get("internal").parse().unwrap();
    let missing = c.unimplemented_builtins().count();
    eprintln!("internal functions without a Rust implementation: {missing} of {internal}");
    assert!(missing > 0 && missing < internal);
}

#[test]
fn unknown_database() {
    let Some(s) = stock() else { return };
    let cluster = Cluster::open(&s.dir).unwrap();
    let e = CatalogSnapshot::load(&cluster, "nosuch").err().unwrap();
    assert_eq!(e.message.render(), "database \"nosuch\" does not exist");
    let c = CatalogSnapshot::load(&cluster, "template1").unwrap();
    assert!(
        c.rel_by_name("pg_class", catalog::PG_CATALOG_NAMESPACE)
            .is_some()
    );
}
