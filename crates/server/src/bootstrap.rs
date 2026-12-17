//! Bootstrap mode, `ferrogres --boot`: what initdb runs first, with the
//! BKI script (`postgres.bki` with initdb's substitutions) on stdin. It
//! writes the first WAL segment and `pg_control` (storage's
//! `xlog::bootstrap`), then creates template1's catalogs from the script:
//! `create` makes a catalog (and for all but the four bootstrap catalogs its
//! `pg_class`, `pg_attribute` and `pg_type` rows, as `heap_create_with_catalog`
//! does in bootstrap mode), `insert` adds a row, `declare index` / `declare
//! toast` make catalog indexes and TOAST tables, `build indices` fills the
//! indexes. Then a shutdown checkpoint.
//!
//! The script is upstream's (genbki.pl output, read from stdin as stock's
//! bootstrap does); we are the same catalog version.
// ponytail: postgres.bki comes from the stock build's share dir; generating
// it from our own catalog definitions is P9-7's later work.
// matches src/backend/bootstrap/bootstrap.c, bootparse.y, bootscanner.l

use errors::{PgError, Result, error, sqlstate};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use storage::nbtree::build::BuildTuple;
use storage::{Attr, Cluster, Oid, RelFileLocator, Transaction};
use types::Datum;

const C_COLLATION: Oid = 950;
const PG_CATALOG: Oid = 11;
const PG_TOAST: Oid = 99;

/// What a column needs from its type (`struct typinfo` / `Form_pg_type`).
#[derive(Clone, Debug)]
struct Typ {
    oid: Oid,
    elem: Oid,
    len: i16,
    byval: bool,
    align: u8,
    storage: u8,
    collation: Oid,
}

/// (name, oid, elem, len, byval, align, storage, collation)
type TypInfo = (&'static str, Oid, Oid, i16, bool, u8, u8, Oid);

/// bootstrap.c `TypInfo`: the types known before `pg_type` is filled.
#[rustfmt::skip]
const TYPINFO: &[TypInfo] = &[
    ("bool", 16, 0, 1, true, b'c', b'p', 0),
    ("bytea", 17, 0, -1, false, b'i', b'x', 0),
    ("char", 18, 0, 1, true, b'c', b'p', 0),
    ("cstring", 2275, 0, -2, false, b'c', b'p', 0),
    ("int2", 21, 0, 2, true, b's', b'p', 0),
    ("int4", 23, 0, 4, true, b'i', b'p', 0),
    ("int8", 20, 0, 8, true, b'd', b'p', 0),
    ("float4", 700, 0, 4, true, b'i', b'p', 0),
    ("float8", 701, 0, 8, true, b'd', b'p', 0),
    ("name", 19, 18, 64, false, b'c', b'p', C_COLLATION),
    ("regproc", 24, 0, 4, true, b'i', b'p', 0),
    ("text", 25, 0, -1, false, b'i', b'x', 100),
    ("jsonb", 3802, 0, -1, false, b'i', b'x', 0),
    ("oid", 26, 0, 4, true, b'i', b'p', 0),
    ("aclitem", 1033, 0, 16, false, b'd', b'p', 0),
    ("pg_node_tree", 194, 0, -1, false, b'i', b'x', 100),
    ("int2vector", 22, 21, -1, false, b'i', b'p', 0),
    ("oidvector", 30, 26, -1, false, b'i', b'p', 0),
    ("_int4", 1007, 23, -1, false, b'i', b'x', 0),
    ("_text", 1009, 25, -1, false, b'i', b'x', 100),
    ("_oid", 1028, 26, -1, false, b'i', b'x', 0),
    ("_char", 1002, 18, -1, false, b'i', b'x', 0),
    ("_aclitem", 1034, 1033, -1, false, b'd', b'x', 0),
];

/// bootstrap.c `RolInfo`: the roles ACLs in the script may name
/// (pg_authid.dat), besides the bootstrap superuser.
const ROLINFO: &[(&str, Oid)] = &[
    ("pg_database_owner", 6171),
    ("pg_read_all_data", 6181),
    ("pg_write_all_data", 6182),
    ("pg_monitor", 3373),
    ("pg_read_all_settings", 3374),
    ("pg_read_all_stats", 3375),
    ("pg_stat_scan_tables", 3377),
    ("pg_read_server_files", 4569),
    ("pg_write_server_files", 4570),
    ("pg_execute_server_program", 4571),
    ("pg_signal_backend", 4200),
    ("pg_checkpoint", 4544),
    ("pg_maintain", 6337),
    ("pg_use_reserved_connections", 4550),
    ("pg_create_subscription", 6304),
    ("pg_signal_autovacuum_worker", 6392),
];

#[derive(Clone, Debug)]
struct Col {
    name: String,
    typ: Typ,
    notnull: bool,
}

#[derive(Clone, Debug)]
struct Rel {
    oid: Oid,
    name: String,
    shared: bool,
    mapped: bool,
    cols: Vec<Col>,
}

impl Rel {
    fn loc(&self) -> RelFileLocator {
        RelFileLocator {
            spc: if self.shared {
                storage::smgr::GLOBAL_TABLESPACE
            } else {
                storage::smgr::DEFAULT_TABLESPACE
            },
            db: if self.shared { 0 } else { 1 },
            rel: self.oid,
            backend: None,
        }
    }

    fn attrs(&self) -> Vec<Attr> {
        (self.cols.iter())
            .map(|c| Attr {
                name: c.name.clone(),
                typid: c.typ.oid,
                len: c.typ.len,
                byval: c.typ.byval,
                align: c.typ.align,
                storage: c.typ.storage,
            })
            .collect()
    }
}

/// A `pg_class` row made by `create`/`declare`, written at `build indices`
/// (its later changes, `relhasindex` and `reltoastrelid`, are stock's
/// in-place updates).
type ClassRow = Vec<(&'static str, Option<String>)>;

struct Boot {
    cluster: Arc<Cluster>,
    x: Transaction,
    user: String,
    rels: HashMap<String, Rel>,
    open: Option<String>,
    /// `Typ` once `pg_type` has rows (`populate_typ_list`).
    types: HashMap<String, Typ>,
    procs: HashMap<String, Oid>,
    /// (opcmethod, opcname) -> (oid, opcintype, opckeytype)
    opclasses: HashMap<(Oid, String), (Oid, Oid, Oid)>,
    ams: HashMap<String, Oid>,
    classes: Vec<(Oid, ClassRow)>,
    /// (heap, index) in declaration order.
    indexes: Vec<(Oid, Oid)>,
    /// mapped relations: (oid, shared)
    mapped: Vec<(Oid, bool)>,
    /// `build indices` is writing the `pg_class` rows.
    building: bool,
}

/// `ferrogres --boot [-F] [-c name=value] [-X segsize] [-k] [-d n] [-D dir]`.
pub fn main(args: &[String], libraries: Arc<ext::Libraries>) -> Result<()> {
    let mut data_dir = std::env::var_os("PGDATA").map(PathBuf::from);
    let mut seg_size: u64 = 16 << 20;
    let mut checksums = 0;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |opt: &str| {
            let rest = &a[opt.len()..];
            if rest.is_empty() {
                it.next().cloned().unwrap_or_default()
            } else {
                rest.to_string()
            }
        };
        match a.get(..2).unwrap_or(a) {
            "-D" => data_dir = Some(val("-D").into()),
            "-X" => seg_size = val("-X").parse().unwrap_or(seg_size),
            "-k" => checksums = 1,
            "-c" | "-d" | "-B" | "-r" => drop(val(&a[..2])),
            _ => {}
        }
    }
    let data_dir = data_dir.ok_or_else(|| {
        error!(
            sqlstate::SYNTAX_ERROR,
            "%s does not know where to find the database system data.\nYou must specify the directory that contains the database system\neither by specifying the -D invocation option or by setting the\nPGDATA environment variable.",
            "ferrogres"
        )
    })?;
    let mut script = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut script).map_err(|e| {
        error!(
            sqlstate::IO_ERROR,
            "could not read from file \"%s\": %m",
            "stdin",
            e.to_string()
        )
    })?;
    let smgr = storage::Smgr::new(&data_dir);
    let g = guc::Guc::new();
    let wal_level = match g.enum_str("wal_level") {
        "minimal" => 0,
        "replica" => 1,
        _ => 2,
    };
    let params = [
        wal_level,
        g.bool("wal_log_hints") as u32,
        g.int("max_connections") as u32,
        g.int("max_worker_processes") as u32,
        g.int("max_wal_senders") as u32,
        g.int("max_prepared_transactions") as u32,
        g.int("max_locks_per_transaction") as u32,
        g.bool("track_commit_timestamp") as u32,
    ];
    storage::xlog::bootstrap(&smgr, seg_size, checksums, params)?;
    if !smgr.dir_exists("base/1") {
        smgr.create_dir("base/1")?;
    }
    let wal = storage::xlog::WalSettings::default();
    let cluster = Arc::new(Cluster::startup(&data_dir, wal, 1024, &mut |_| {})?);
    cluster.set_standalone();
    let x = boot_xact(&cluster);
    x.set_database(1);
    let mut b = Boot {
        cluster: cluster.clone(),
        x,
        user: String::new(),
        rels: HashMap::new(),
        open: None,
        types: HashMap::new(),
        procs: HashMap::new(),
        opclasses: HashMap::new(),
        ams: HashMap::new(),
        classes: Vec::new(),
        indexes: Vec::new(),
        mapped: Vec::new(),
        building: false,
    };
    let toks = tokenize(&script)?;
    let mut p = Parser { toks, at: 0 };
    while p.peek().is_some() {
        b.statement(&mut p, &libraries)?;
    }
    cluster.shutdown()?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Id(String),
    Null,
    Comma,
    Eq,
    LParen,
    RParen,
}

/// bootscanner.l
fn tokenize(s: &str) -> Result<Vec<Tok>> {
    let mut out = Vec::new();
    for (lineno, line) in s.lines().enumerate() {
        if line.starts_with('#') {
            continue;
        }
        let b = line.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            match c {
                b' ' | b'\t' | b'\r' => i += 1,
                b',' => (out.push(Tok::Comma), i += 1).1,
                b'=' => (out.push(Tok::Eq), i += 1).1,
                b'(' => (out.push(Tok::LParen), i += 1).1,
                b')' => (out.push(Tok::RParen), i += 1).1,
                b'\'' => {
                    // '([^']|'')*'
                    let mut j = i + 1;
                    loop {
                        match b.get(j) {
                            Some(b'\'') if b.get(j + 1) == Some(&b'\'') => j += 2,
                            Some(b'\'') => break,
                            Some(_) => j += 1,
                            None => {
                                return Err(error!(
                                    sqlstate::SYNTAX_ERROR,
                                    "syntax error at line %d: unexpected character \"%s\"",
                                    lineno as i32 + 1,
                                    "'"
                                ));
                            }
                        }
                    }
                    let v = guc::deescape_quoted_string(&b[i..=j]);
                    out.push(Tok::Id(String::from_utf8_lossy(&v).into_owned()));
                    i = j + 1;
                }
                c if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' => {
                    let j = (i..b.len())
                        .find(|&j| !(b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] == b'-'))
                        .unwrap_or(b.len());
                    let w = &line[i..j];
                    out.push(if w == "_null_" {
                        Tok::Null
                    } else {
                        Tok::Id(w.to_string())
                    });
                    i = j;
                }
                _ => {
                    return Err(error!(
                        sqlstate::SYNTAX_ERROR,
                        "syntax error at line %d: unexpected character \"%s\"",
                        lineno as i32 + 1,
                        (c as char).to_string()
                    ));
                }
            }
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
}

fn syntax() -> PgError {
    error!(sqlstate::SYNTAX_ERROR, "syntax error")
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }
    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.at).cloned();
        self.at += 1;
        t
    }
    fn ident(&mut self) -> Result<String> {
        match self.next() {
            Some(Tok::Id(s)) => Ok(s),
            _ => Err(syntax()),
        }
    }
    fn expect(&mut self, t: Tok) -> Result<()> {
        (self.next() == Some(t)).then_some(()).ok_or_else(syntax)
    }
    fn word(&mut self, w: &str) -> bool {
        if matches!(self.peek(), Some(Tok::Id(s)) if s == w) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn oid(&mut self) -> Result<Oid> {
        self.ident()?.parse().map_err(|_| syntax())
    }
}

impl Boot {
    fn statement(&mut self, p: &mut Parser, libraries: &Arc<ext::Libraries>) -> Result<()> {
        let kw = p.ident()?;
        match kw.as_str() {
            "open" => self.open = Some(p.ident()?),
            "close" => {
                if matches!(p.peek(), Some(Tok::Id(s)) if !is_keyword(s)) {
                    p.next();
                }
                self.open = None;
            }
            "create" => self.create(p)?,
            "insert" => {
                p.expect(Tok::LParen)?;
                let mut vals = Vec::new();
                loop {
                    match p.next() {
                        Some(Tok::RParen) => break,
                        Some(Tok::Comma) => {}
                        Some(Tok::Id(s)) => vals.push(Some(s)),
                        Some(Tok::Null) => vals.push(None),
                        _ => return Err(syntax()),
                    }
                }
                let name = self.open.clone().ok_or_else(|| {
                    errors::report!(Fatal, sqlstate::INTERNAL_ERROR, "relation not open")
                })?;
                self.insert(&name, vals)?;
            }
            "declare" => {
                if p.word("toast") {
                    let (toid, ioid) = (p.oid()?, p.oid()?);
                    p.word("on");
                    let rel = p.ident()?;
                    self.toast(&rel, toid, ioid)?;
                } else {
                    let unique = p.word("unique");
                    p.word("index");
                    let name = p.ident()?;
                    let oid = p.oid()?;
                    p.word("on");
                    let rel = p.ident()?;
                    p.word("using");
                    let am = p.ident()?;
                    p.expect(Tok::LParen)?;
                    let mut keys = Vec::new();
                    loop {
                        let col = p.ident()?;
                        let opclass = p.ident()?;
                        keys.push((col, opclass));
                        match p.next() {
                            Some(Tok::Comma) => {}
                            Some(Tok::RParen) => break,
                            _ => return Err(syntax()),
                        }
                    }
                    self.index(&name, oid, &rel, &am, &keys, unique, PG_CATALOG)?;
                }
            }
            "build" => {
                p.word("indices");
                self.build_indices(libraries)?;
            }
            _ => return Err(syntax()),
        }
        Ok(())
    }

    fn typ(&self, name: &str) -> Result<Typ> {
        if let Some(t) = self.types.get(name) {
            return Ok(t.clone());
        }
        TYPINFO
            .iter()
            .find(|t| t.0 == name)
            .map(|t| Typ {
                oid: t.1,
                elem: t.2,
                len: t.3,
                byval: t.4,
                align: t.5,
                storage: t.6,
                collation: t.7,
            })
            .ok_or_else(|| error!(sqlstate::INTERNAL_ERROR, "unrecognized type \"%s\"", name))
    }

    fn typ_by_oid(&self, oid: Oid) -> Result<Typ> {
        if let Some(t) = self.types.values().find(|t| t.oid == oid) {
            return Ok(t.clone());
        }
        let name = TYPINFO.iter().find(|t| t.1 == oid).map(|t| t.0);
        self.typ(name.unwrap_or("?"))
    }

    fn create(&mut self, p: &mut Parser) -> Result<()> {
        let name = p.ident()?;
        let oid = p.oid()?;
        let bootstrap = p.word("bootstrap");
        let shared = p.word("shared_relation");
        let rowtype = if p.word("rowtype_oid") { p.oid()? } else { 0 };
        p.expect(Tok::LParen)?;
        let mut cols: Vec<Col> = Vec::new();
        loop {
            let cname = p.ident()?;
            p.expect(Tok::Eq)?;
            let typ = self.typ(&p.ident()?)?;
            // DefineAttr
            let notnull = if p.word("FORCE") {
                let not = p.word("NOT");
                p.word("NULL");
                not
            } else {
                typ.len > 0 && cols.iter().all(|c| c.typ.len > 0 && c.notnull)
            };
            cols.push(Col {
                name: cname,
                typ,
                notnull,
            });
            match p.next() {
                Some(Tok::Comma) => {}
                Some(Tok::RParen) => break,
                _ => return Err(syntax()),
            }
        }
        let rel = Rel {
            oid,
            name: name.clone(),
            shared,
            mapped: bootstrap || shared,
            cols,
        };
        self.x.create_storage(rel.loc())?;
        if rel.mapped {
            self.mapped.push((oid, shared));
        }
        if bootstrap {
            self.open = Some(name.clone());
        } else {
            // heap_create_with_catalog: the array type's OID first
            let array = self.cluster.new_oid()?;
            let rowtype = if rowtype == 0 {
                self.cluster.new_oid()?
            } else {
                rowtype
            };
            self.type_rows(&rel, rowtype, array)?;
            self.attribute_rows(rel.oid, &rel.cols, true)?;
            self.class_row(&rel, rowtype, PG_CATALOG, b'r', 2)?;
        }
        self.rels.insert(name, rel);
        Ok(())
    }

    /// `AddNewRelationType` and its array type (pg_type rows as text).
    fn type_rows(&mut self, rel: &Rel, rowtype: Oid, array: Oid) -> Result<()> {
        let procs = self.procs.clone();
        let proc = |n: &str| procs.get(n).copied().unwrap_or(0).to_string();
        let ns = PG_CATALOG.to_string();
        let common = |oid: Oid, name: String| -> Vec<(&'static str, Option<String>)> {
            vec![
                ("oid", Some(oid.to_string())),
                ("typname", Some(name)),
                ("typnamespace", Some(ns.clone())),
                ("typowner", Some("10".into())),
                ("typlen", Some("-1".into())),
                ("typbyval", Some("f".into())),
                ("typispreferred", Some("f".into())),
                ("typisdefined", Some("t".into())),
                ("typdelim", Some(",".into())),
                ("typmodin", Some("0".into())),
                ("typmodout", Some("0".into())),
                ("typalign", Some("d".into())),
                ("typstorage", Some("x".into())),
                ("typnotnull", Some("f".into())),
                ("typbasetype", Some("0".into())),
                ("typtypmod", Some("-1".into())),
                ("typndims", Some("0".into())),
                ("typcollation", Some("0".into())),
                ("typdefaultbin", None),
                ("typdefault", None),
                ("typacl", None),
            ]
        };
        let mut row = common(rowtype, rel.name.clone());
        row.extend([
            ("typtype", Some("c".into())),
            ("typcategory", Some("C".into())),
            ("typrelid", Some(rel.oid.to_string())),
            ("typsubscript", Some("0".into())),
            ("typelem", Some("0".into())),
            ("typarray", Some(array.to_string())),
            ("typinput", Some(proc("record_in"))),
            ("typoutput", Some(proc("record_out"))),
            ("typreceive", Some(proc("record_recv"))),
            ("typsend", Some(proc("record_send"))),
            ("typanalyze", Some("0".into())),
        ]);
        self.insert_named("pg_type", row)?;
        let mut arr = common(array, format!("_{}", rel.name));
        arr.extend([
            ("typtype", Some("b".into())),
            ("typcategory", Some("A".into())),
            ("typrelid", Some("0".into())),
            ("typsubscript", Some(proc("array_subscript_handler"))),
            ("typelem", Some(rowtype.to_string())),
            ("typarray", Some("0".into())),
            ("typinput", Some(proc("array_in"))),
            ("typoutput", Some(proc("array_out"))),
            ("typreceive", Some(proc("array_recv"))),
            ("typsend", Some(proc("array_send"))),
            ("typanalyze", Some(proc("array_typanalyze"))),
        ]);
        self.insert_named("pg_type", arr)
    }

    /// `AddNewAttributeTuples` (`system`: and the system columns) or
    /// `AppendAttributeTuples` of an index.
    fn attribute_rows(&mut self, relid: Oid, cols: &[Col], system: bool) -> Result<()> {
        let mut rows: Vec<(String, Typ, i16, bool, i16, Oid)> = Vec::new();
        for (i, c) in cols.iter().enumerate() {
            let ndims = (c.typ.elem != 0 && c.typ.len < 0) as i16;
            let coll = if c.typ.collation != 0 { C_COLLATION } else { 0 };
            rows.push((
                c.name.clone(),
                c.typ.clone(),
                i as i16 + 1,
                c.notnull,
                ndims,
                coll,
            ));
        }
        if system {
            // heap.c SysAtt
            for (name, typ, num) in [
                ("ctid", "tid", -1),
                ("xmin", "xid", -2),
                ("cmin", "cid", -3),
                ("xmax", "xid", -4),
                ("cmax", "cid", -5),
                ("tableoid", "oid", -6),
            ] {
                rows.push((name.into(), self.typ(typ)?, num, true, 0, 0));
            }
        }
        for (name, t, num, notnull, ndims, coll) in rows {
            let b = |v: bool| Some(if v { "t" } else { "f" }.to_string());
            self.insert_named(
                "pg_attribute",
                vec![
                    ("attrelid", Some(relid.to_string())),
                    ("attname", Some(name)),
                    ("atttypid", Some(t.oid.to_string())),
                    ("attlen", Some(t.len.to_string())),
                    ("attnum", Some(num.to_string())),
                    ("atttypmod", Some("-1".into())),
                    ("attndims", Some(ndims.to_string())),
                    ("attbyval", b(t.byval)),
                    ("attalign", Some((t.align as char).to_string())),
                    ("attstorage", Some((t.storage as char).to_string())),
                    ("attcompression", Some(String::new())),
                    ("attnotnull", b(notnull)),
                    ("atthasdef", b(false)),
                    ("atthasmissing", b(false)),
                    ("attidentity", Some(String::new())),
                    ("attgenerated", Some(String::new())),
                    ("attisdropped", b(false)),
                    ("attislocal", b(true)),
                    ("attinhcount", Some("0".into())),
                    ("attcollation", Some(coll.to_string())),
                    ("attstattarget", None),
                    ("attacl", None),
                    ("attoptions", None),
                    ("attfdwoptions", None),
                    ("attmissingval", None),
                ],
            )?;
        }
        Ok(())
    }

    /// The `pg_class` row, written at `build indices`.
    fn class_row(&mut self, rel: &Rel, reltype: Oid, nsp: Oid, kind: u8, am: Oid) -> Result<()> {
        let index = kind == b'i';
        let b = |v: bool| Some(if v { "t" } else { "f" }.to_string());
        let row = vec![
            ("oid", Some(rel.oid.to_string())),
            ("relname", Some(rel.name.clone())),
            ("relnamespace", Some(nsp.to_string())),
            ("reltype", Some(reltype.to_string())),
            ("reloftype", Some("0".into())),
            ("relowner", Some("10".into())),
            ("relam", Some(am.to_string())),
            (
                "relfilenode",
                Some(if rel.mapped { 0 } else { rel.oid }.to_string()),
            ),
            (
                "reltablespace",
                Some(if rel.shared { 1664 } else { 0 }.to_string()),
            ),
            ("relpages", Some("0".into())),
            ("reltuples", Some(if index { "0" } else { "-1" }.into())),
            ("relallvisible", Some("0".into())),
            ("relallfrozen", Some("0".into())),
            ("reltoastrelid", Some("0".into())),
            ("relhasindex", b(false)),
            ("relisshared", b(rel.shared)),
            ("relpersistence", Some("p".into())),
            ("relkind", Some((kind as char).to_string())),
            ("relnatts", Some(rel.cols.len().to_string())),
            ("relchecks", Some("0".into())),
            ("relhasrules", b(false)),
            ("relhastriggers", b(false)),
            ("relhassubclass", b(false)),
            ("relrowsecurity", b(false)),
            ("relforcerowsecurity", b(false)),
            ("relispopulated", b(true)),
            ("relreplident", Some("n".into())),
            ("relispartition", b(false)),
            ("relrewrite", Some("0".into())),
            // heap_create: RecentXmin and the oldest multixact; none for an index
            ("relfrozenxid", Some(if index { "0" } else { "3" }.into())),
            ("relminmxid", Some(if index { "0" } else { "1" }.into())),
            ("relacl", None),
            ("reloptions", None),
            ("relpartbound", None),
        ];
        self.classes.push((rel.oid, row));
        Ok(())
    }

    fn set_class(&mut self, oid: Oid, col: &str, v: String) {
        if let Some((_, row)) = self.classes.iter_mut().find(|r| r.0 == oid)
            && let Some(e) = row.iter_mut().find(|e| e.0 == col)
        {
            e.1 = Some(v);
        }
    }

    /// `BootstrapToastTable` -> `create_toast_table`.
    fn toast(&mut self, relname: &str, toid: Oid, ioid: Oid) -> Result<()> {
        let rel = self.rel(relname)?.clone();
        let col = |n: &str, t: &str| -> Result<Col> {
            Ok(Col {
                name: n.into(),
                typ: self.typ(t)?,
                notnull: false,
            })
        };
        let mut data = col("chunk_data", "bytea")?;
        data.typ.storage = b'p';
        let t = Rel {
            oid: toid,
            name: format!("pg_toast_{}", rel.oid),
            shared: rel.shared,
            mapped: rel.mapped,
            cols: vec![col("chunk_id", "oid")?, col("chunk_seq", "int4")?, data],
        };
        self.x.create_storage(t.loc())?;
        if t.mapped {
            self.mapped.push((toid, t.shared));
        }
        self.attribute_rows(toid, &t.cols, true)?;
        self.class_row(&t, 0, PG_TOAST, b't', 2)?;
        self.set_class(toid, "relhasindex", "t".into());
        let name = t.name.clone();
        self.rels.insert(name.clone(), t);
        self.set_class(rel.oid, "reltoastrelid", toid.to_string());
        self.index(
            &format!("{name}_index"),
            ioid,
            &name,
            "btree",
            &[
                ("chunk_id".into(), "oid_ops".into()),
                ("chunk_seq".into(), "int4_ops".into()),
            ],
            true,
            PG_TOAST,
        )
    }

    fn rel(&self, name: &str) -> Result<&Rel> {
        self.rels.get(name).ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_TABLE,
                "relation \"%s\" does not exist", name
            )
        })
    }

    /// `DefineIndex` with `skip_build` -> `index_create`: the index's
    /// `pg_class`, `pg_attribute` and `pg_index` rows and its (empty) file.
    #[allow(clippy::too_many_arguments)]
    fn index(
        &mut self,
        name: &str,
        oid: Oid,
        relname: &str,
        am: &str,
        keys: &[(String, String)],
        unique: bool,
        nsp: Oid,
    ) -> Result<()> {
        let heap = self.rel(relname)?.clone();
        let amoid = *self.ams.get(am).ok_or_else(|| {
            error!(
                sqlstate::UNDEFINED_OBJECT,
                "access method \"%s\" does not exist", am
            )
        })?;
        let mut cols = Vec::new();
        let (mut indkey, mut indcoll, mut indclass) = (Vec::new(), Vec::new(), Vec::new());
        for (col, opc) in keys {
            let (attnum, c) = (heap.cols.iter().enumerate())
                .find(|(_, c)| &c.name == col)
                .ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_COLUMN,
                        "column \"%s\" does not exist", col
                    )
                })?;
            let &(opcoid, _, keytype) =
                self.opclasses.get(&(amoid, opc.clone())).ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_OBJECT,
                        "operator class \"%s\" does not exist for access method \"%s\"", opc, am
                    )
                })?;
            let mut typ = if keytype != 0 {
                self.typ_by_oid(keytype)?
            } else {
                c.typ.clone()
            };
            let coll = if c.typ.collation != 0 { C_COLLATION } else { 0 };
            typ.collation = coll;
            cols.push(Col {
                name: col.clone(),
                typ,
                notnull: false,
            });
            indkey.push((attnum + 1).to_string());
            indcoll.push(coll.to_string());
            indclass.push(opcoid.to_string());
        }
        let ix = Rel {
            oid,
            name: name.into(),
            shared: heap.shared,
            mapped: heap.mapped,
            cols,
        };
        self.x.create_storage(ix.loc())?;
        if ix.mapped {
            self.mapped.push((oid, ix.shared));
        }
        self.class_row(&ix, 0, nsp, b'i', amoid)?;
        self.attribute_rows(oid, &ix.cols, false)?;
        let b = |v: bool| Some(if v { "t" } else { "f" }.to_string());
        let n = keys.len().to_string();
        self.insert_named(
            "pg_index",
            vec![
                ("indexrelid", Some(oid.to_string())),
                ("indrelid", Some(heap.oid.to_string())),
                ("indnatts", Some(n.clone())),
                ("indnkeyatts", Some(n)),
                ("indisunique", b(unique)),
                ("indnullsnotdistinct", b(false)),
                ("indisprimary", b(nsp == PG_TOAST)),
                ("indisexclusion", b(false)),
                ("indimmediate", b(true)),
                ("indisclustered", b(false)),
                ("indisvalid", b(true)),
                ("indcheckxmin", b(false)),
                ("indisready", b(true)),
                ("indislive", b(true)),
                ("indisreplident", b(false)),
                ("indkey", Some(indkey.join(" "))),
                ("indcollation", Some(indcoll.join(" "))),
                ("indclass", Some(indclass.join(" "))),
                ("indoption", Some(vec!["0"; keys.len()].join(" "))),
                ("indexprs", None),
                ("indpred", None),
            ],
        )?;
        self.rels.insert(name.into(), ix);
        self.indexes.push((heap.oid, oid));
        Ok(())
    }

    fn insert_named(
        &mut self,
        relname: &str,
        row: Vec<(&'static str, Option<String>)>,
    ) -> Result<()> {
        let rel = self.rel(relname)?;
        let vals = (rel.cols.iter())
            .map(|c| {
                (row.iter().find(|e| e.0 == c.name))
                    .unwrap_or_else(|| panic!("bootstrap: no value for {relname}.{}", c.name))
                    .1
                    .clone()
            })
            .collect();
        self.insert(relname, vals)
    }

    /// `InsertOneTuple`, remembering what later statements look up.
    fn insert(&mut self, relname: &str, vals: Vec<Option<String>>) -> Result<()> {
        let rel = self.rel(relname)?.clone();
        if vals.len() != rel.cols.len() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "incorrect number of columns in row (expected %d, got %d)",
                rel.cols.len() as i32,
                vals.len() as i32
            ));
        }
        let get = |n: &str| -> &str {
            let i = rel.cols.iter().position(|c| c.name == n).unwrap();
            vals[i].as_deref().unwrap_or("")
        };
        match relname {
            "pg_proc" => {
                self.procs
                    .entry(get("proname").into())
                    .or_insert(get("oid").parse().unwrap_or(0));
            }
            "pg_type" => {
                let t = Typ {
                    oid: get("oid").parse().unwrap_or(0),
                    elem: get("typelem").parse().unwrap_or(0),
                    len: get("typlen").parse().unwrap_or(0),
                    byval: get("typbyval") == "t",
                    align: get("typalign").bytes().next().unwrap_or(b'c'),
                    storage: get("typstorage").bytes().next().unwrap_or(b'p'),
                    collation: get("typcollation").parse().unwrap_or(0),
                };
                self.types.insert(get("typname").into(), t);
            }
            "pg_am" => {
                self.ams
                    .insert(get("amname").into(), get("oid").parse().unwrap_or(0));
            }
            "pg_opclass" => {
                let n = |c: &str| get(c).parse().unwrap_or(0);
                self.opclasses.insert(
                    (n("opcmethod"), get("opcname").into()),
                    (n("oid"), n("opcintype"), n("opckeytype")),
                );
            }
            "pg_authid" if get("oid") == "10" => self.user = get("rolname").into(),
            // pg_class.dat's rows: written with the others at `build indices`
            "pg_class" if !self.building => {
                let row = (rel.cols.iter().zip(&vals))
                    .map(|(c, v)| (class_col(&c.name), v.clone()))
                    .collect();
                self.classes.push((get("oid").parse().unwrap_or(0), row));
                return Ok(());
            }
            _ => {}
        }
        let mut values = Vec::with_capacity(vals.len());
        for (c, v) in rel.cols.iter().zip(&vals) {
            let Some(v) = v else {
                if c.notnull {
                    return Err(error!(
                        sqlstate::INTERNAL_ERROR,
                        "NULL value specified for not-null column \"%s\" of relation \"%s\"",
                        &c.name,
                        &rel.name
                    ));
                }
                values.push(None);
                continue;
            };
            if c.typ.oid == 194 {
                if relname == "pg_proc" && c.name == "proargdefaults" {
                    values.push(Some(self.proargdefaults(&rel, &values, v)?));
                    // pronargdefaults
                    let n = parse_array(v).len() as i16;
                    let at = rel.cols.iter().position(|c| c.name == "pronargdefaults");
                    if let Some(at) = at {
                        values[at] = Some(Datum::from_i16(n));
                    }
                    continue;
                }
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "can't handle pg_node_tree input for %s.%s", &rel.name, &c.name
                ));
            }
            values.push(Some(self.input(&c.typ, v)?));
        }
        storage::heapam::insert(&self.x, rel.loc(), &rel.attrs(), &values)?;
        Ok(())
    }

    /// `InsertOneProargdefaultsValue`: a list of Const nodes for the last
    /// arguments.
    fn proargdefaults(&self, rel: &Rel, values: &[Option<Datum>], v: &str) -> Result<Datum> {
        let col = |n: &str| rel.cols.iter().position(|c| c.name == n).unwrap();
        let argtypes: Vec<Oid> = (values[col("proargtypes")].as_ref())
            .and_then(|d| catalog::array_elems(d.as_bytes(), 4, b'i'))
            .unwrap_or_default()
            .into_iter()
            .map(|d| d.map_or(0, |d| d.as_oid()))
            .collect();
        let elems = parse_array(v);
        if elems.len() > argtypes.len() {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "too many proargdefaults entries"
            ));
        }
        let mut consts = Vec::new();
        for (i, e) in elems.iter().enumerate() {
            let t = self.typ_by_oid(argtypes[argtypes.len() - elems.len() + i])?;
            let value = match e {
                None => None,
                Some(s) => Some(self.input(&t, s)?),
            };
            consts.push(query::nodes::Expr::Const(query::nodes::Const {
                consttype: t.oid,
                consttypmod: -1,
                constcollid: t.collation,
                constlen: t.len,
                value,
                location: query::nodes::Loc(-1),
            }));
        }
        Ok(Datum::from_bytes(
            query::nodes::out::list_to_string(&consts).as_bytes(),
        ))
    }

    /// The type's input function on a BKI value (`OidInputFunctionCall`),
    /// for the types catalogs have.
    fn input(&self, t: &Typ, s: &str) -> Result<Datum> {
        Ok(match t.oid {
            16 => Datum::from_bool(types::boolin(s)?),
            17 => Datum::from_bytes(&types::byteain(s)?[..]),
            18 => Datum::from_char(types::charin(s)?),
            19 => Datum::from_bytes(&types::name_padded(s)[..]),
            20 => Datum::from_i64(types::int8in(s)?),
            21 => Datum::from_i16(types::int2in(s)?),
            23 => Datum::from_i32(types::int4in(s)?),
            700 => Datum::from_f32(types::float4in(s)?),
            701 => Datum::from_f64(types::float8in(s)?),
            // regproc: genbki gives OIDs; "-" is none
            24 if s == "-" => Datum::from_oid(0),
            24 if !s.bytes().all(|b| b.is_ascii_digit()) => {
                Datum::from_oid(*self.procs.get(s).ok_or_else(|| {
                    error!(
                        sqlstate::UNDEFINED_FUNCTION,
                        "function \"%s\" does not exist", s
                    )
                })?)
            }
            24 | 26 | 28 => Datum::from_oid(types::uint32in_prefix(s, "oid")?.0),
            25 | 194 | 2275 => Datum::from_bytes(s.as_bytes()),
            3802 => Datum::from_bytes(&types::jsonb::jsonb_in(s, 2048, "UTF8")?[..]),
            1033 => self.aclitem(s)?,
            22 | 30 => {
                let elem = if t.oid == 22 { 21 } else { 26 };
                let e = self.typ_by_oid(elem)?;
                let v = (s.split_ascii_whitespace())
                    .map(|w| self.input(&e, w))
                    .collect::<Result<Vec<_>>>()?;
                catalog::make_array(elem, 0, &v, e.len, e.align)
            }
            _ if t.elem != 0 && t.len == -1 => {
                let e = self.typ_by_oid(t.elem)?;
                let mut v = Vec::new();
                for x in parse_array(s) {
                    let x = x.ok_or_else(|| {
                        error!(
                            sqlstate::INTERNAL_ERROR,
                            "null array element in bootstrap data"
                        )
                    })?;
                    v.push(self.input(&e, &x)?);
                }
                if v.is_empty() {
                    // construct_empty_array: ndim 0, no dimensions
                    let mut b = vec![0u8; 8];
                    b.extend(t.elem.to_le_bytes());
                    Datum::from_bytes(&b[..])
                } else {
                    catalog::make_array(t.elem, 1, &v, e.len, e.align)
                }
            }
            _ => {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "type %u has no bootstrap input", t.oid
                ));
            }
        })
    }

    /// `aclitemin` on `[name]=privs[/grantor]`; bootstrap only knows the
    /// bootstrap superuser (`boot_get_role_oid`) and PUBLIC.
    fn aclitem(&self, s: &str) -> Result<Datum> {
        let (who, rest) = s
            .split_once('=')
            .ok_or_else(|| error!(sqlstate::INVALID_TEXT_REPRESENTATION, "missing \"=\" sign"))?;
        let role = |n: &str| -> Result<Oid> {
            match n {
                "" => Ok(0),
                n if let Some(r) = ROLINFO.iter().find(|r| r.0 == n) => Ok(r.1),
                // the bootstrap superuser (POSTGRES in postgres.bki)
                n if n == self.user || self.user.is_empty() => Ok(10),
                n => Err(error!(
                    sqlstate::UNDEFINED_OBJECT,
                    "role \"%s\" does not exist", n
                )),
            }
        };
        let (privs, grantor) = rest.split_once('/').unwrap_or((rest, ""));
        let mut mode: u64 = 0;
        let mut last = 0u64;
        for c in privs.chars() {
            if c == '*' {
                mode |= last << 32;
                continue;
            }
            let i = catalog::ACL_ALL_RIGHTS_STR.find(c).ok_or_else(|| {
                error!(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "invalid mode character: must be one of \"%s\"",
                    catalog::ACL_ALL_RIGHTS_STR
                )
            })?;
            last = 1 << i;
            mode |= last;
        }
        let item = catalog::AclItem {
            grantee: role(who.trim_matches('"'))?,
            grantor: if grantor.is_empty() {
                10
            } else {
                role(grantor)?
            },
            privs: mode,
        };
        Ok(item.to_datum())
    }

    /// `build_indices`: the `pg_class` rows made so far, the relation maps,
    /// then each declared index filled, newest first, with its and its
    /// table's `pg_class` statistics (`index_build` -> `index_update_stats`).
    fn build_indices(&mut self, libraries: &Arc<ext::Libraries>) -> Result<()> {
        self.building = true;
        for (_, row) in std::mem::take(&mut self.classes) {
            self.insert_named("pg_class", row)?;
        }
        let smgr = &self.cluster.smgr;
        for (shared, dir) in [(true, "global"), (false, "base/1")] {
            let map = storage::relmap::RelMap(
                (self.mapped.iter())
                    .filter(|m| m.1 == shared)
                    .map(|m| (m.0, m.0))
                    .collect(),
            );
            smgr.replace_file(
                &format!("{dir}/pg_filenode.map.tmp"),
                &format!("{dir}/pg_filenode.map"),
                &map.to_bytes(),
            )?;
        }
        let x = std::mem::replace(&mut self.x, Transaction::start(&self.cluster));
        x.commit()?;
        self.x.set_database(1);
        let c = &self.cluster;
        let mut cat = catalog::CatalogSnapshot::load_with(c, "template1", libraries.clone())?;
        // bootstrap.c's IgnoreSystemIndexes: no lookup through (nor insert
        // into) an index before it is built
        cat.rows.pending_reindex = self.indexes.iter().map(|i| i.1).collect();
        for &(heap, index) in self.indexes.iter().rev() {
            let bt = cat.btree(c, index)?;
            let ind = cat.index(index).cloned().ok_or_else(|| {
                error!(
                    sqlstate::INTERNAL_ERROR,
                    "cache lookup failed for index %u", index
                )
            })?;
            let desc = cat.tuple_desc(heap);
            let heap_loc = cat.locator(c, heap)?;
            let name = cat.rel(heap).map_or(String::new(), |r| r.relname.clone());
            let mut tuples = Vec::new();
            let stats = storage::nbtree::build::heap_scan(
                &self.x,
                heap_loc,
                &name,
                None,
                |tid, t, alive| {
                    let row = t.deform(c, &cat, &desc)?;
                    let values = (ind.indkey.iter())
                        .map(|&k| row[k as usize - 1].clone())
                        .collect();
                    tuples.push(BuildTuple { tid, values, alive });
                    Ok(())
                },
            )?;
            let allequal = cat.index_allequalimage(index);
            // an empty table's index still has its metapage
            let loc = cat.locator(c, index)?;
            if c.nblocks(loc)? == 0 {
                catalog::build_empty_btree(c, loc, b'p', allequal)?;
            }
            let dup = |_: &[Option<Datum>]| {
                error!(
                    sqlstate::UNIQUE_VIOLATION,
                    "could not create unique index \"%s\"", &bt.name
                )
            };
            let n = storage::nbtree::build::build(c, &bt, allequal, tuples, &dup)?;
            cat.rows.pending_reindex.retain(|&i| i != index);
            cat = cat.index_update_stats(&self.x, heap, true, stats.heap_tuples, true)?;
            cat = cat.index_update_stats(&self.x, index, false, n, true)?;
            self.x.command_counter_increment()?;
        }
        let x = std::mem::replace(&mut self.x, Transaction::start(&self.cluster));
        x.commit()
    }
}

/// A transaction with bootstrap mode's xid.
fn boot_xact(c: &Arc<Cluster>) -> Transaction {
    let x = Transaction::start(c);
    x.use_bootstrap_xid();
    x
}

/// A `pg_class` column name as the `'static` str [`ClassRow`] keys by.
fn class_col(name: &str) -> &'static str {
    const COLS: &[&str] = &[
        "oid",
        "relname",
        "relnamespace",
        "reltype",
        "reloftype",
        "relowner",
        "relam",
        "relfilenode",
        "reltablespace",
        "relpages",
        "reltuples",
        "relallvisible",
        "relallfrozen",
        "reltoastrelid",
        "relhasindex",
        "relisshared",
        "relpersistence",
        "relkind",
        "relnatts",
        "relchecks",
        "relhasrules",
        "relhastriggers",
        "relhassubclass",
        "relrowsecurity",
        "relforcerowsecurity",
        "relispopulated",
        "relreplident",
        "relispartition",
        "relrewrite",
        "relfrozenxid",
        "relminmxid",
        "relacl",
        "reloptions",
        "relpartbound",
    ];
    COLS.iter().find(|c| **c == name).copied().unwrap_or("?")
}

fn is_keyword(s: &str) -> bool {
    matches!(
        s,
        "open" | "close" | "create" | "insert" | "declare" | "build"
    )
}

/// The elements of a one-dimensional array literal (`{a,"b c",NULL}`).
// ponytail: unquoted elements lose trailing whitespace even if escaped
fn parse_array(s: &str) -> Vec<Option<String>> {
    let elem = |mut v: String, quoted: bool| {
        if !quoted {
            v.truncate(v.trim_end().len());
        }
        (quoted || v != "NULL").then_some(v)
    };
    let inner = s.trim().trim_start_matches('{').trim_end_matches('}');
    let mut out = Vec::new();
    if inner.trim().is_empty() {
        return out;
    }
    let mut cur = String::new();
    let (mut quoted, mut was_quoted, mut esc) = (false, false, false);
    for ch in inner.chars() {
        if esc {
            cur.push(ch);
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            quoted = !quoted;
            was_quoted = true;
        } else if ch == ',' && !quoted {
            out.push(elem(std::mem::take(&mut cur), was_quoted));
            was_quoted = false;
        } else if !(cur.is_empty() && !quoted && ch.is_ascii_whitespace()) {
            cur.push(ch);
        }
    }
    out.push(elem(cur, was_quoted));
    out
}
