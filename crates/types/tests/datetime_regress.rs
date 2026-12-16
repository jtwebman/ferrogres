//! Runs upstream's date/time expected files (`date`, `time`, `timetz`,
//! `timestamp`, `timestamptz`, `interval`, `horology`) through a small SQL
//! evaluator built on the parser crate and this crate's functions: each
//! statement's result rows, or its ERROR/DETAIL/HINT lines, must match the
//! `.out` file.
//!
//! Function and operator resolution follow `parse_func.c` /
//! `parse_oper.c` using upstream's `pg_proc.dat`, `pg_operator.dat`,
//! `pg_cast.dat` and `pg_type.dat`; SQL-language functions come from
//! `system_functions.sql`. Statements needing what the evaluator lacks
//! (aggregates other than count, subqueries, joins with ON, `\` commands,
//! functions without a Rust implementation, ...) are skipped and counted;
//! `SHOW_SKIPS=1` lists them, `SHOW_FAILS=1` prints failures without
//! failing the test (the pass counts are the metric).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

use parser::ast::*;
use types::datetime::*;
use types::*;

const UNKNOWN: u32 = 705;
const TEXT: u32 = 25;
const BOOL: u32 = 16;

// ---------- catalog from the .dat files ----------

fn upstream(path: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../upstream")
        .join(path);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Entries of a genbki `.dat` file as key → value maps.
fn dat(name: &str) -> Vec<HashMap<String, String>> {
    let text = upstream(&format!("src/include/catalog/{name}.dat"));
    let b = text.as_bytes();
    let mut out = vec![];
    let mut cur: Option<HashMap<String, String>> = None;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'#' if cur.is_none() => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'{' => cur = Some(HashMap::new()),
            b'}' => out.extend(cur.take()),
            c if c.is_ascii_alphabetic() && cur.is_some() => {
                let st = i;
                while b[i].is_ascii_alphanumeric() || b[i] == b'_' {
                    i += 1;
                }
                let key = text[st..i].to_string();
                while b[i] != b'\'' {
                    i += 1;
                }
                i += 1;
                let mut v = String::new();
                while b[i] != b'\'' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    v.push(b[i] as char);
                    i += 1;
                }
                cur.as_mut().unwrap().insert(key, v);
            }
            _ => {}
        }
        i += 1;
    }
    out
}

#[derive(Clone, Debug)]
struct Ty {
    oid: u32,
    name: String,
    cat: u8,
    pref: bool,
}

#[derive(Clone, Debug)]
struct Proc {
    name: String,
    args: Vec<u32>,
    ret: u32,
    src: String,
    strict: bool,
    /// SQL-language body (an expression over `$n`).
    sql: Option<String>,
    retset: bool,
    agg: bool,
    /// `proargdefaults` as literal texts (for the last arguments).
    defaults: Vec<String>,
    /// `provariadic` element type (0 if none).
    variadic: u32,
    /// `proargnames` (input arguments).
    argnames: Vec<String>,
}

#[derive(Clone, Debug)]
struct Opr {
    name: String,
    left: u32,
    right: u32,
    proc_: Option<usize>,
}

#[derive(Clone, Debug)]
struct Cast {
    src: u32,
    dst: u32,
    func: Option<usize>,
    ctx: u8,
    method: u8,
}

struct Cat {
    types: Vec<Ty>,
    /// array type -> element type
    elem_of: HashMap<u32, u32>,
    by_name: HashMap<String, usize>,
    by_oid: HashMap<u32, usize>,
    procs: Vec<Proc>,
    procs_by_name: HashMap<String, Vec<usize>>,
    oprs: Vec<Opr>,
    casts: Vec<Cast>,
}

impl Cat {
    fn load() -> Cat {
        let mut types = vec![];
        let mut elem_of = HashMap::new();
        for e in dat("pg_type") {
            let oid: u32 = e["oid"].parse().unwrap();
            types.push(Ty {
                oid,
                name: e["typname"].clone(),
                cat: e.get("typcategory").map_or(b'U', |c| c.as_bytes()[0]),
                pref: e.get("typispreferred").is_some_and(|v| v == "t"),
            });
            // genbki's auto-generated array types
            if let Some(a) = e.get("array_type_oid") {
                let a: u32 = a.parse().unwrap();
                types.push(Ty {
                    oid: a,
                    name: format!("_{}", e["typname"]),
                    cat: b'A',
                    pref: false,
                });
                elem_of.insert(a, oid);
            }
        }
        // Pseudo-types and aliases the .dat files use by name.
        let by_name: HashMap<String, usize> = types
            .iter()
            .enumerate()
            .map(|(i, t)| (t.name.clone(), i))
            .collect();
        let by_oid = types.iter().enumerate().map(|(i, t)| (t.oid, i)).collect();
        let mut cat = Cat {
            types,
            elem_of,
            by_name,
            by_oid,
            procs: vec![],
            procs_by_name: HashMap::new(),
            oprs: vec![],
            casts: vec![],
        };
        let sqlfns = system_functions();
        for e in dat("pg_proc") {
            let args: Vec<u32> = e
                .get("proargtypes")
                .map(|a| a.split_whitespace().map(|t| cat.oid(t)).collect())
                .unwrap_or_default();
            let name = e["proname"].clone();
            let lang_sql = e.get("prolang").is_some_and(|l| l == "sql");
            let sql = if lang_sql {
                let key = format!("{name}({})", e.get("proargtypes").map_or("", |s| s));
                sqlfns.get(&key).cloned().or_else(|| {
                    let s = e["prosrc"].trim().to_string();
                    let l = s.to_ascii_lowercase();
                    l.starts_with("select ").then(|| s[7..].to_string())
                })
            } else {
                None
            };
            let p = Proc {
                name: name.clone(),
                args,
                ret: cat.oid(&e["prorettype"]),
                src: e["prosrc"].clone(),
                strict: e.get("proisstrict").is_none_or(|v| v == "t"),
                sql,
                retset: e.get("proretset").is_some_and(|v| v == "t"),
                agg: e.get("prokind").is_some_and(|v| v == "a"),
                defaults: e
                    .get("proargdefaults")
                    .map(|d| split_defaults(d))
                    .unwrap_or_default(),
                variadic: e.get("provariadic").map_or(0, |t| cat.oid(t)),
                argnames: e
                    .get("proargnames")
                    .map(|d| {
                        split_defaults(d)
                            .into_iter()
                            .map(|s| s.trim().to_string())
                            .collect()
                    })
                    .unwrap_or_default(),
            };
            cat.procs_by_name
                .entry(name)
                .or_default()
                .push(cat.procs.len());
            cat.procs.push(p);
        }
        for e in dat("pg_operator") {
            let left = e.get("oprleft").map_or(0, |t| cat.oid(t));
            let right = cat.oid(&e["oprright"]);
            let code = e["oprcode"].split('(').next().unwrap();
            let want: Vec<u32> = if left == 0 {
                vec![right]
            } else {
                vec![left, right]
            };
            let proc_ = cat.procs_by_name.get(code).and_then(|v| {
                v.iter()
                    .copied()
                    .find(|&i| cat.procs[i].args == want)
                    .or(v.first().copied())
            });
            cat.oprs.push(Opr {
                name: e["oprname"].clone(),
                left,
                right,
                proc_,
            });
        }
        for e in dat("pg_cast") {
            let func = e.get("castfunc").filter(|f| *f != "0").and_then(|f| {
                let Some((n, a)) = f.split_once('(') else {
                    // a unique name: the overload taking the source type
                    let src = cat.oid(&e["castsource"]);
                    return cat
                        .procs_by_name
                        .get(f.as_str())?
                        .iter()
                        .copied()
                        .find(|&i| cat.procs[i].args.first() == Some(&src));
                };
                let args: Vec<u32> = a
                    .trim_end_matches(')')
                    .split(',')
                    .filter(|s| !s.is_empty())
                    .map(|t| cat.oid(t.trim()))
                    .collect();
                cat.procs_by_name
                    .get(n)?
                    .iter()
                    .copied()
                    .find(|&i| cat.procs[i].args == args)
            });
            cat.casts.push(Cast {
                src: cat.oid(&e["castsource"]),
                dst: cat.oid(&e["casttarget"]),
                func,
                ctx: e["castcontext"].as_bytes()[0],
                method: e.get("castmethod").map_or(b'f', |m| m.as_bytes()[0]),
            });
        }
        cat
    }

    fn oid(&self, name: &str) -> u32 {
        let n = match name {
            "integer" => "int4",
            "bigint" => "int8",
            "smallint" => "int2",
            "double precision" => "float8",
            n => n,
        };
        self.by_name.get(n).map_or(0, |&i| self.types[i].oid)
    }
    fn ty(&self, oid: u32) -> Option<&Ty> {
        self.by_oid.get(&oid).map(|&i| &self.types[i])
    }
    fn tname(&self, oid: u32) -> String {
        self.ty(oid).map_or(oid.to_string(), |t| t.name.clone())
    }
    fn category(&self, oid: u32) -> u8 {
        self.ty(oid).map_or(b'U', |t| t.cat)
    }
    fn preferred(&self, oid: u32) -> bool {
        self.ty(oid).is_some_and(|t| t.pref)
    }
    fn cast(&self, src: u32, dst: u32) -> Option<&Cast> {
        self.casts.iter().find(|c| c.src == src && c.dst == dst)
    }
    /// `can_coerce_type` for one implicit coercion.
    fn can_coerce(&self, from: u32, to: u32) -> bool {
        from == to
            || from == UNKNOWN
            || to == self.oid("any")
            || self.cast(from, to).is_some_and(|c| c.ctx == b'i')
    }
}

/// `{"{}",false}` -> `["{}", "false"]`.
fn split_defaults(d: &str) -> Vec<String> {
    let inner = d.trim().trim_start_matches('{').trim_end_matches('}');
    let mut out = vec![];
    let mut cur = String::new();
    let mut q = false;
    for c in inner.chars() {
        match c {
            '"' => q = !q,
            ',' if !q => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// `CREATE FUNCTION name(args) ... RETURN expr;` bodies from
/// system_functions.sql, keyed `name(argtypes)` like pg_proc.dat.
fn system_functions() -> HashMap<String, String> {
    let text = upstream("src/backend/catalog/system_functions.sql");
    let mut out = HashMap::new();
    for chunk in text.split("CREATE OR REPLACE FUNCTION").skip(1) {
        let Some((head, rest)) = chunk.split_once(')') else {
            continue;
        };
        let (name, args) = head.split_once('(').unwrap();
        let args: Vec<String> = args
            .split(',')
            .map(|a| {
                let a = a.trim();
                match a {
                    "integer" => "int4".to_string(),
                    "bigint" => "int8".to_string(),
                    "double precision" => "float8".to_string(),
                    _ => a.to_string(),
                }
            })
            .filter(|a| !a.is_empty())
            .collect();
        let Some(body) = rest.split("\nRETURN ").nth(1) else {
            continue;
        };
        let body = body.split(";\n").next().unwrap().trim().to_string();
        out.insert(
            format!("{}({})", name.trim().trim_matches('"'), args.join(" ")),
            body,
        );
    }
    out
}

// ---------- values and errors ----------

#[derive(Clone, Debug)]
struct V {
    typ: u32,
    typmod: i32,
    d: Option<Datum>,
}

impl V {
    fn null(typ: u32) -> V {
        V {
            typ,
            typmod: -1,
            d: None,
        }
    }
    fn unknown(s: &str) -> V {
        V {
            typ: UNKNOWN,
            typmod: -1,
            d: Some(Datum::from_bytes(s.as_bytes().to_vec())),
        }
    }
    fn boolean(b: Option<bool>) -> V {
        V {
            typ: BOOL,
            typmod: -1,
            d: b.map(Datum::from_bool),
        }
    }
    fn as_bool(&self) -> Option<bool> {
        self.d.as_ref().map(|d| d.as_bool())
    }
}

enum E {
    Sql(Box<PgError>),
    Skip(String),
}
impl From<PgError> for E {
    fn from(e: PgError) -> E {
        E::Sql(Box::new(e))
    }
}
type R<X> = std::result::Result<X, E>;
fn skip<X>(why: impl Into<String>) -> R<X> {
    Err(E::Skip(why.into()))
}

// ---------- session ----------

#[derive(Clone)]
struct Table {
    cols: Vec<(String, u32, i32)>,
    rows: Vec<Vec<V>>,
}

struct Db {
    cat: Cat,
    cfg: DateTimeConfig,
    out: OutputConfig,
    tables: HashMap<String, Table>,
    /// Tables a skipped write may have left incomplete.
    tainted: std::collections::HashSet<String>,
    /// Inside BEGIN: the settings at BEGIN (restored by ROLLBACK) and the
    /// names SET LOCAL changed (restored by COMMIT too).
    xact: Option<(DateTimeConfig, Vec<String>)>,
    /// `COPY ... FROM STDIN;` line (lower-cased) -> its data lines from the
    /// .sql file (the .out file doesn't echo them).
    copy_data: HashMap<String, Vec<String>>,
    /// The session's uuidv7 clock.
    uuid_clock: std::cell::RefCell<types::uuid::UuidV7Clock>,
    /// Unique indexes per table: (index name, column).
    unique: HashMap<String, Vec<(String, String)>>,
    /// `\set filename :abs_srcdir '/data/x'`: the file `COPY ... FROM
    /// :'filename'` reads.
    copy_file: Option<String>,
    /// Text search catalogs and dictionaries.
    ts: TsCache,
    /// `default_text_search_config`.
    ts_config: String,
    /// `\copy t from stdin` blocks of the .sql file, in order.
    pending_copies: std::collections::VecDeque<String>,
}

type Row<'a> = Vec<(&'a str, &'a [(String, u32, i32)], &'a [V])>;

impl Db {
    fn new() -> Db {
        let dir = TzDb::find_dir().expect("stock tzdata (build/pg-install) not found");
        let tzdb = Arc::new(TzDb::new(dir));
        let mut cfg = DateTimeConfig::from_gucs(
            tzdb,
            AbbrevTable::default_set(),
            "Postgres, MDY",
            "postgres_verbose",
            "America/Los_Angeles",
        );
        cfg.xact_start.set(current_timestamp());
        cfg.stmt_start = cfg.xact_start.get();
        Db {
            cat: Cat::load(),
            cfg,
            tables: HashMap::new(),
            tainted: Default::default(),
            xact: None,
            copy_data: HashMap::new(),
            uuid_clock: Default::default(),
            unique: Default::default(),
            copy_file: None,
            out: OutputConfig::default(),
            ts: new_ts_cache(),
            ts_config: "pg_catalog.english".into(),
            pending_copies: Default::default(),
        }
    }

    fn io(&self, typ: u32) -> R<TypeIo> {
        type_io(typ).map_or_else(|| skip(format!("no I/O for {}", self.cat.tname(typ))), Ok)
    }

    fn output(&self, v: &V) -> R<String> {
        let Some(d) = &v.d else {
            return Ok(String::new());
        };
        if v.typ == UNKNOWN || v.typ == TEXT {
            return Ok(String::from_utf8_lossy(d.as_bytes()).into_owned());
        }
        if v.typ == BOOL {
            return Ok(if d.as_bool() { "t" } else { "f" }.into());
        }
        if let Some(s) = self.ts_output(v) {
            return Ok(s);
        }
        if let Some(&et) = self.cat.elem_of.get(&v.typ) {
            let Some(e) = types::json::builtin_elem(et) else {
                return skip("array of this type");
            };
            let io = self.io(et)?;
            return Ok(types::array::array_out(d.as_bytes(), &e, &mut |x| {
                Ok(io.output_with(x, &self.out, &self.cfg))
            })?);
        }
        let io = self.io(v.typ)?;
        Ok(io.output_with(d, &self.out, &self.cfg))
    }

    /// The array type of an element type.
    fn array_of(&self, elem: u32) -> R<u32> {
        self.cat
            .elem_of
            .iter()
            .find(|p| *p.1 == elem)
            .map(|(&a, _)| a)
            .map_or_else(|| skip("array type"), Ok)
    }

    fn input(&self, s: &str, typ: u32, typmod: i32) -> R<V> {
        if let Some(v) = self.ts_input(s, typ)? {
            return Ok(v);
        }
        if let Some(&et) = self.cat.elem_of.get(&typ) {
            let Some(e) = types::json::builtin_elem(et) else {
                return skip("array of this type");
            };
            let d = if et == TEXT {
                types::array::array_in(s, &e, &mut |x| {
                    Ok(Datum::from_bytes(x.as_bytes().to_vec()))
                })?
            } else {
                let io = self.io(et)?;
                types::array::array_in(s, &e, &mut |x| io.input_with(x, -1, &self.cfg))?
            };
            return Ok(V {
                typ,
                typmod,
                d: Some(d),
            });
        }
        let io = self.io(typ)?;
        let d = io.input_with(s, typmod, &self.cfg)?;
        Ok(V {
            typ,
            typmod,
            d: Some(d),
        })
    }

    fn call(&self, p: usize, args: Vec<V>) -> R<V> {
        let pr = &self.cat.procs[p];
        if pr.retset || pr.agg {
            return skip(format!("set/agg function {}", pr.name));
        }
        if let Some(v) = self.ts_call(&pr.src, pr.ret, pr.strict, &args)? {
            return Ok(v);
        }
        if let Some(f) = builtin_full(&pr.src) {
            let ds: Vec<Option<Datum>> = args.iter().map(|a| a.d.clone()).collect();
            return Ok(V {
                typ: pr.ret,
                typmod: -1,
                d: f(&ds, &self.cfg)?,
            });
        }
        if pr.strict && args.iter().any(|a| a.d.is_none()) {
            return Ok(V::null(pr.ret));
        }
        if let Some(body) = pr.sql.clone() {
            let typed: Vec<V> = args
                .into_iter()
                .zip(&pr.args)
                .map(|(mut a, &t)| {
                    a.typ = t;
                    a
                })
                .collect();
            let sql = format!("select {body}");
            let stmts = parse(&sql)?;
            let Stmt::Select(s) = &stmts[0].stmt else {
                return skip("sql function body");
            };
            let e = s.target_list[0].val.as_ref().unwrap();
            let v = self.eval(e, &Row::new(), &typed)?;
            return self.coerce(v, pr.ret, -1, Ctx::Implicit);
        }
        let ds: Vec<Datum> = args.iter().filter_map(|a| a.d.clone()).collect();
        let d = if let Some(f) = builtin(&pr.src) {
            f(&ds)?
        } else if let Some(f) = builtin_cx(&pr.src) {
            f(&ds, &self.cfg)?
        } else {
            return skip(format!("no builtin {}", pr.src));
        };
        Ok(V {
            typ: pr.ret,
            typmod: -1,
            d: Some(d),
        })
    }

    // ---------- coercion ----------

    fn coerce(&self, v: V, to: u32, typmod: i32, ctx: Ctx) -> R<V> {
        if to == self.cat.oid("any") {
            return Ok(v);
        }
        let mut v = if v.typ == to {
            v
        } else if v.typ == UNKNOWN {
            match &v.d {
                None => V::null(to),
                Some(d) => {
                    let s = String::from_utf8_lossy(d.as_bytes()).into_owned();
                    if to == TEXT {
                        V {
                            typ: TEXT,
                            typmod: -1,
                            d: v.d.clone(),
                        }
                    } else {
                        // coerce_type: input with typmod -1 (interval
                        // excepted), then the length coercion
                        let tm = if ctx != Ctx::Implicit && to == 1186 {
                            typmod
                        } else {
                            -1
                        };
                        let r = self.input(&s, to, tm)?;
                        if tm == typmod {
                            return Ok(r);
                        }
                        r
                    }
                }
            }
        } else if let Some(c) = self.cat.cast(v.typ, to).cloned() {
            let ok = match ctx {
                Ctx::Explicit => true,
                Ctx::Assignment => c.ctx != b'e',
                Ctx::Implicit => c.ctx == b'i',
            };
            if !ok {
                return self.cannot_cast(v.typ, to);
            }
            match (c.method, c.func) {
                (b'f', Some(p)) => {
                    let nargs = self.cat.procs[p].args.len();
                    let mut args = vec![v];
                    if nargs >= 2 {
                        args.push(int4(-1));
                    }
                    if nargs >= 3 {
                        args.push(V::boolean(Some(ctx == Ctx::Explicit)));
                    }
                    self.call(p, args)?
                }
                (b'b', _) => V {
                    typ: to,
                    typmod: -1,
                    d: v.d,
                },
                _ => self.io_cast(v, to)?,
            }
        } else if ctx != Ctx::Implicit
            && (matches!(self.cat.category(to), b'S')
                || matches!(self.cat.category(v.typ), b'S') && ctx == Ctx::Explicit)
        {
            self.io_cast(v, to)?
        } else {
            return self.cannot_cast(v.typ, to);
        };
        v.typ = to;
        if typmod >= 0 && v.typmod != typmod {
            if let Some(c) = self.cat.cast(to, to).cloned()
                && let Some(p) = c.func
            {
                let nargs = self.cat.procs[p].args.len();
                let mut args = vec![v, int4(typmod)];
                if nargs >= 3 {
                    args.push(V::boolean(Some(ctx == Ctx::Explicit)));
                }
                v = self.call(p, args)?;
                v.typ = to;
            }
            v.typmod = typmod;
        }
        Ok(v)
    }

    fn io_cast(&self, v: V, to: u32) -> R<V> {
        if v.d.is_none() {
            return Ok(V::null(to));
        }
        let s = self.output(&v)?;
        if self.cat.category(to) == b'S' {
            return Ok(V {
                typ: to,
                typmod: -1,
                d: Some(Datum::from_bytes(s.into_bytes())),
            });
        }
        self.input(&s, to, -1)
    }

    fn cannot_cast<X>(&self, from: u32, to: u32) -> R<X> {
        skip(format!(
            "cannot cast {} to {}",
            self.cat.tname(from),
            self.cat.tname(to)
        ))
    }

    // ---------- resolution (parse_func.c / parse_oper.c) ----------

    fn select_candidate(&self, input: &[u32], cands: Vec<(usize, Vec<u32>)>) -> Option<usize> {
        let n = input.len();
        let cands: Vec<(usize, Vec<u32>)> = cands
            .into_iter()
            .filter(|(_, a)| a.len() == n && (0..n).all(|i| self.cat.can_coerce(input[i], a[i])))
            .collect();
        if cands.len() == 1 {
            return Some(cands[0].0);
        }
        if cands.is_empty() {
            return None;
        }
        let best = |cands: Vec<(usize, Vec<u32>)>, score: &dyn Fn(&[u32]) -> usize| {
            let m = cands.iter().map(|c| score(&c.1)).max().unwrap();
            cands
                .into_iter()
                .filter(|c| score(&c.1) == m)
                .collect::<Vec<_>>()
        };
        let cands = best(cands, &|a| {
            (0..n)
                .filter(|&i| input[i] != UNKNOWN && a[i] == input[i])
                .count()
        });
        if cands.len() == 1 {
            return Some(cands[0].0);
        }
        let cands = best(cands, &|a| {
            (0..n)
                .filter(|&i| {
                    input[i] != UNKNOWN
                        && (a[i] == input[i]
                            || (self.cat.preferred(a[i])
                                && self.cat.category(a[i]) == self.cat.category(input[i])))
                })
                .count()
        });
        if cands.len() == 1 {
            return Some(cands[0].0);
        }
        let nunknowns = input.iter().filter(|&&t| t == UNKNOWN).count();
        if nunknowns == 0 {
            return None;
        }
        let mut cands = cands;
        let mut resolved = true;
        let mut slot = vec![(0u8, false); n];
        for i in 0..n {
            if input[i] != UNKNOWN {
                continue;
            }
            let mut cat = 0u8;
            let mut pref = false;
            let mut conflict = false;
            for c in &cands {
                let (cc, cp) = (self.cat.category(c.1[i]), self.cat.preferred(c.1[i]));
                if cat == 0 {
                    cat = cc;
                    pref = cp;
                } else if cc == cat {
                    pref |= cp;
                } else if cc == b'S' {
                    cat = cc;
                    pref = cp;
                } else {
                    conflict = true;
                }
            }
            if conflict && cat != b'S' {
                resolved = false;
                break;
            }
            slot[i] = (cat, pref);
        }
        if resolved {
            let keep: Vec<_> = cands
                .iter()
                .filter(|c| {
                    (0..n).all(|i| {
                        input[i] != UNKNOWN
                            || (self.cat.category(c.1[i]) == slot[i].0
                                && (!slot[i].1 || self.cat.preferred(c.1[i])))
                    })
                })
                .cloned()
                .collect();
            if keep.len() == 1 {
                return Some(keep[0].0);
            }
            if !keep.is_empty() {
                cands = keep;
            }
        }
        if nunknowns < n {
            let known: Vec<u32> = input.iter().copied().filter(|&t| t != UNKNOWN).collect();
            if known.iter().all(|&t| t == known[0]) {
                let k = known[0];
                let ok: Vec<_> = cands
                    .iter()
                    .filter(|c| c.1.iter().all(|&a| self.cat.can_coerce(k, a)))
                    .collect();
                if ok.len() == 1 {
                    return Some(ok[0].0);
                }
            }
        }
        None
    }

    fn resolve_func(&self, name: &str, input: &[u32]) -> R<usize> {
        let Some(list) = self.cat.procs_by_name.get(name) else {
            return skip(format!("no function {name}"));
        };
        let cands: Vec<(usize, Vec<u32>)> = list
            .iter()
            .map(|&i| (i, self.cat.procs[i].args.clone()))
            .collect();
        if let Some(c) = cands.iter().find(|c| c.1 == input) {
            return Ok(c.0);
        }
        match self.select_candidate(input, cands) {
            Some(p) => Ok(p),
            None => skip(format!(
                "can't resolve {name}({})",
                input
                    .iter()
                    .map(|&t| self.cat.tname(t))
                    .collect::<Vec<_>>()
                    .join(",")
            )),
        }
    }

    fn resolve_op(&self, name: &str, l: Option<u32>, r: u32) -> R<usize> {
        let cands: Vec<(usize, &Opr)> = self
            .cat
            .oprs
            .iter()
            .filter(|o| o.name == name && (o.left == 0) == l.is_none())
            .filter_map(|o| Some((o.proc_?, o)))
            .collect();
        let input: Vec<u32> = l.into_iter().chain([r]).collect();
        let key = |o: &Opr| -> Vec<u32> {
            if o.left == 0 {
                vec![o.right]
            } else {
                vec![o.left, o.right]
            }
        };
        // binary_oper_exact
        let mut exact = input.clone();
        if exact.len() == 2 {
            if exact[0] == UNKNOWN && exact[1] != UNKNOWN {
                exact[0] = exact[1];
            } else if exact[1] == UNKNOWN && exact[0] != UNKNOWN {
                exact[1] = exact[0];
            }
        }
        if let Some(c) = cands.iter().find(|c| key(c.1) == exact) {
            return Ok(c.0);
        }
        let list: Vec<(usize, Vec<u32>)> = cands.iter().map(|c| (c.0, key(c.1))).collect();
        match self.select_candidate(&input, list) {
            Some(p) => Ok(p),
            None => skip(format!(
                "can't resolve operator {name} {input:?} {:?}",
                cands.iter().map(|c| key(c.1)).collect::<Vec<_>>()
            )),
        }
    }

    // ---------- expressions ----------

    fn eval(&self, e: &Node, row: &Row, params: &[V]) -> R<V> {
        match e {
            Node::AConst(c) => Ok(match &c.val {
                None => V::null(UNKNOWN),
                Some(Value::Integer(i)) => int4(*i),
                Some(Value::Float(f)) if f.parse::<i64>().is_ok() => {
                    let v: i64 = f.parse().unwrap();
                    match i32::try_from(v) {
                        Ok(i) => int4(i),
                        Err(_) => V {
                            typ: 20,
                            typmod: -1,
                            d: Some(Datum::from_i64(v)),
                        },
                    }
                }
                Some(Value::Float(f)) => {
                    let n = numeric_in(f, -1)?;
                    V {
                        typ: 1700,
                        typmod: -1,
                        d: Some(Datum::from_bytes(n)),
                    }
                }
                Some(Value::Boolean(b)) => V::boolean(Some(*b)),
                Some(Value::String(s)) => V::unknown(s),
                // make_const: bit_in of "b0101" / "x1F"
                Some(Value::BitString(s)) => self.input(s, 1560, -1)?,
            }),
            Node::ParamRef(p) => Ok(params[p.number as usize - 1].clone()),
            Node::ColumnRef(c) => self.column(c, row),
            Node::TypeCast(tc) => {
                let (typ, typmod) = self.type_name(&tc.type_name)?;
                let v = self.eval(&tc.arg, row, params)?;
                self.coerce(v, typ, typmod, Ctx::Explicit)
            }
            Node::AExpr(a) => self.aexpr(a, row, params),
            Node::BoolExpr(b) => {
                let vals: Vec<Option<bool>> = b
                    .args
                    .iter()
                    .map(|x| {
                        let v = self.eval(x, row, params)?;
                        Ok(self.coerce(v, BOOL, -1, Ctx::Implicit)?.as_bool())
                    })
                    .collect::<R<_>>()?;
                Ok(V::boolean(match b.boolop {
                    BoolExprType::Not => vals[0].map(|x| !x),
                    BoolExprType::And => {
                        if vals.contains(&Some(false)) {
                            Some(false)
                        } else if vals.contains(&None) {
                            None
                        } else {
                            Some(true)
                        }
                    }
                    BoolExprType::Or => {
                        if vals.contains(&Some(true)) {
                            Some(true)
                        } else if vals.contains(&None) {
                            None
                        } else {
                            Some(false)
                        }
                    }
                }))
            }
            Node::NullTest(n) => {
                let v = self.eval(&n.arg, row, params)?;
                Ok(V::boolean(Some(
                    v.d.is_none() == (n.nulltesttype == NullTestType::IsNull),
                )))
            }
            Node::FuncCall(f) => self.func(f, row, params),
            Node::AArrayExpr(a) => {
                let vals: Vec<V> = a
                    .elements
                    .iter()
                    .map(|x| self.eval(x, row, params))
                    .collect::<R<_>>()?;
                let et = vals
                    .iter()
                    .map(|v| v.typ)
                    .find(|&t| t != UNKNOWN)
                    .unwrap_or(TEXT);
                if self.cat.elem_of.contains_key(&et) {
                    return skip("multidimensional ARRAY[]");
                }
                let Some(e) = types::json::builtin_elem(et) else {
                    return skip("array of this type");
                };
                let items = vals
                    .into_iter()
                    .map(|v| Ok(self.coerce(v, et, -1, Ctx::Implicit)?.d))
                    .collect::<R<Vec<_>>>()?;
                let arr = types::array::Array::from_items(et, items).encode(&e);
                Ok(V {
                    typ: self.array_of(et)?,
                    typmod: -1,
                    d: Some(arr),
                })
            }
            Node::SqlValueFunction(f) => self.sql_value_function(f),
            Node::CoalesceExpr(c) => {
                for a in &c.args {
                    let v = self.eval(a, row, params)?;
                    if v.d.is_some() {
                        return Ok(v);
                    }
                }
                Ok(V::null(UNKNOWN))
            }
            // raw_array_subscript_handler: point[0], box[1], ... (0-based,
            // out of range is NULL)
            Node::AIndirection(ind)
                if !ind.indirection.is_empty()
                    && ind
                        .indirection
                        .iter()
                        .all(|e| matches!(e, IndirectionEl::AIndices(_)))
                    && {
                        // jsonb subscripting (jsonbsubs.c)
                        matches!(self.eval(&ind.arg, row, params), Ok(V { typ: 3802, .. }))
                    } =>
            {
                let v = self.eval(&ind.arg, row, params)?;
                let mut path = vec![];
                let mut null = v.d.is_none();
                for el in &ind.indirection {
                    let IndirectionEl::AIndices(ix) = el else {
                        unreachable!()
                    };
                    if ix.is_slice {
                        return Err(errors::error!(
                            errors::sqlstate::DATATYPE_MISMATCH,
                            "jsonb subscript does not support slices"
                        )
                        .into());
                    }
                    let Some(u) = &ix.uidx else {
                        return skip("jsonb subscript");
                    };
                    let sv = self.eval(u, row, params)?;
                    let t = if sv.typ == UNKNOWN || sv.typ == TEXT {
                        TEXT
                    } else if self.cat.can_coerce(sv.typ, 23) && !self.cat.can_coerce(sv.typ, TEXT)
                    {
                        23
                    } else {
                        return skip("jsonb subscript type");
                    };
                    let sv = self.coerce(sv, t, -1, Ctx::Implicit)?;
                    match sv.d {
                        None => null = true,
                        Some(d) if t == 23 => path.push(d.as_i32().to_string()),
                        Some(d) => path.push(String::from_utf8_lossy(d.as_bytes()).into_owned()),
                    }
                }
                if null {
                    return Ok(V::null(3802));
                }
                let jv = types::jsonb::from_datum(v.d.as_ref().unwrap())?;
                Ok(V {
                    typ: 3802,
                    typmod: -1,
                    d: types::jsonb::funcs::get_path(&jv, &path)
                        .map(|x| types::jsonb::to_datum(&x))
                        .transpose()?,
                })
            }
            Node::AIndirection(ind) => {
                let [IndirectionEl::AIndices(ix)] = &ind.indirection[..] else {
                    return skip("indirection");
                };
                let (false, None, Some(u)) = (ix.is_slice, &ix.lidx, &ix.uidx) else {
                    return skip("indirection");
                };
                let v = self.eval(&ind.arg, row, params)?;
                let (elem, len, n) = match v.typ {
                    600 => (701, 8, 2),
                    601 | 603 => (600, 16, 2),
                    628 => (701, 8, 3),
                    _ => return skip("indirection"),
                };
                let i = self.eval(u, row, params)?;
                let i = self.coerce(i, 23, -1, Ctx::Implicit)?;
                let d = match (&v.d, &i.d) {
                    (Some(d), Some(i)) if (0..n).contains(&i.as_i32()) => {
                        let b = &d.as_bytes()[i.as_i32() as usize * len..][..len];
                        Some(if len == 8 {
                            Datum::from_f64(f64::from_le_bytes(b.try_into().unwrap()))
                        } else {
                            Datum::from_bytes(b.to_vec())
                        })
                    }
                    _ => None,
                };
                Ok(V {
                    typ: elem,
                    typmod: -1,
                    d,
                })
            }
            _ => skip(format!("expr {:?}", std::mem::discriminant(e))),
        }
    }

    fn sql_value_function(&self, f: &SqlValueFunction) -> R<V> {
        match types::datetime::sql_value_function(f.op, f.typmod, &self.cfg) {
            None => skip("sql value function"),
            Some(r) => {
                let (typ, d) = r?;
                Ok(V {
                    typ,
                    typmod: -1,
                    d: Some(d),
                })
            }
        }
    }

    fn column(&self, c: &ColumnRef, row: &Row) -> R<V> {
        let names: Vec<&str> = c
            .fields
            .iter()
            .map(|f| match f {
                ColumnField::String(s) => s.as_str(),
                ColumnField::AStar => "*",
            })
            .collect();
        let (q, col) = match names.as_slice() {
            [c] => (None, *c),
            [t, c] => (Some(*t), *c),
            _ => return skip("qualified column"),
        };
        for (alias, cols, vals) in row {
            if q.is_some_and(|q| q != *alias) {
                continue;
            }
            if let Some(i) = cols.iter().position(|c| c.0 == col) {
                let mut v = vals[i].clone();
                v.typmod = cols[i].2;
                return Ok(v);
            }
        }
        skip(format!("column {col}"))
    }

    fn aexpr(&self, a: &AExpr, row: &Row, params: &[V]) -> R<V> {
        let opname = a.name.last().cloned().unwrap_or_default();
        match a.kind {
            AExprKind::Op => {
                let l = match &a.lexpr {
                    Some(x) => Some(self.eval(x, row, params)?),
                    None => None,
                };
                let r = self.eval(a.rexpr.as_ref().unwrap(), row, params)?;
                self.op(&opname, l, r)
            }
            AExprKind::Between | AExprKind::NotBetween => {
                let x = self.eval(a.lexpr.as_ref().unwrap(), row, params)?;
                let Some(Node::List(bounds)) = &a.rexpr else {
                    return skip("between");
                };
                let lo = self.eval(&bounds[0], row, params)?;
                let hi = self.eval(&bounds[1], row, params)?;
                let ge = self.op(">=", Some(x.clone()), lo)?.as_bool();
                let le = self.op("<=", Some(x), hi)?.as_bool();
                let v = match (ge, le) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                };
                Ok(V::boolean(if a.kind == AExprKind::NotBetween {
                    v.map(|b| !b)
                } else {
                    v
                }))
            }
            AExprKind::In => {
                let x = self.eval(a.lexpr.as_ref().unwrap(), row, params)?;
                let Some(Node::List(items)) = &a.rexpr else {
                    return skip("in");
                };
                let mut any_null = false;
                for it in items {
                    let v = self.eval(it, row, params)?;
                    match self.op("=", Some(x.clone()), v)?.as_bool() {
                        Some(true) => return Ok(V::boolean(Some(opname == "="))),
                        None => any_null = true,
                        _ => {}
                    }
                }
                Ok(V::boolean(if any_null {
                    None
                } else {
                    Some(opname != "=")
                }))
            }
            AExprKind::Distinct | AExprKind::NotDistinct => {
                let l = self.eval(a.lexpr.as_ref().unwrap(), row, params)?;
                let r = self.eval(a.rexpr.as_ref().unwrap(), row, params)?;
                let same = match (&l.d, &r.d) {
                    (None, None) => true,
                    (None, _) | (_, None) => false,
                    _ => self.op("=", Some(l), r)?.as_bool() == Some(true),
                };
                Ok(V::boolean(Some(same == (a.kind == AExprKind::NotDistinct))))
            }
            _ => skip(format!("aexpr {:?}", a.kind)),
        }
    }

    fn op(&self, name: &str, l: Option<V>, r: V) -> R<V> {
        if let (true, Some(lv)) = (name == "||", &l) {
            let texty = |t: u32| t == TEXT || t == UNKNOWN;
            // jsonb || unknown is jsonb_concat
            let jsonb = lv.typ == 3802 || r.typ == 3802;
            // tsvector || unknown, tsquery || unknown
            let jsonb = jsonb
                || [TSVECTOR, TSQUERY]
                    .iter()
                    .any(|t| *t == lv.typ || *t == r.typ);
            if texty(lv.typ) != texty(r.typ) && !jsonb {
                // textanycat / anytextcat (polymorphic): `$1 || $2::text`
                let (Some(_), Some(_)) = (&lv.d, &r.d) else {
                    return Ok(V::null(TEXT));
                };
                let s = self.output(lv)? + &self.output(&r)?;
                return Ok(V {
                    typ: TEXT,
                    typmod: -1,
                    d: Some(Datum::from_bytes(s.into_bytes())),
                });
            }
        }
        let p = self.resolve_op(name, l.as_ref().map(|v| v.typ), r.typ)?;
        let at = self.cat.procs[p].args.clone();
        let mut args = vec![];
        if let Some(l) = l {
            args.push(self.coerce(l, at[0], -1, Ctx::Implicit)?);
        }
        args.push(self.coerce(r, *at.last().unwrap(), -1, Ctx::Implicit)?);
        self.call(p, args)
    }

    fn func(&self, f: &FuncCall, row: &Row, params: &[V]) -> R<V> {
        let name = f.funcname.last().unwrap().as_str();
        if f.agg_star || f.agg_distinct || !f.agg_order.is_empty() {
            return skip("aggregate");
        }
        if name == "pg_input_is_valid" && f.args.len() == 2 {
            let a: Vec<String> = f
                .args
                .iter()
                .map(|x| const_str(x).map_or_else(|| skip("args"), Ok))
                .collect::<R<_>>()?;
            return Ok(V::boolean(Some(input_error(self, &a[0], &a[1])?.is_none())));
        }
        if name == "make_interval" {
            // defaults: all 0 (system_functions.sql)
            const NAMES: [&str; 7] = ["years", "months", "weeks", "days", "hours", "mins", "secs"];
            let mut vals: Vec<V> = (0..6).map(|_| int4(0)).collect();
            vals.push(V {
                typ: 701,
                typmod: -1,
                d: Some(Datum::from_f64(0.0)),
            });
            for (i, a) in f.args.iter().enumerate() {
                let (pos, e) = match a {
                    Node::NamedArgExpr(n) => match NAMES.iter().position(|x| *x == n.name) {
                        Some(p) => (p, &n.arg),
                        None => return skip("make_interval arg"),
                    },
                    e => (i, e),
                };
                vals[pos] = self.eval(e, row, params)?;
            }
            let p = self.resolve_func("make_interval", &[23, 23, 23, 23, 23, 23, 701])?;
            let at = self.cat.procs[p].args.clone();
            let args = vals
                .into_iter()
                .zip(&at)
                .map(|(a, &t)| self.coerce(a, t, -1, Ctx::Implicit))
                .collect::<R<Vec<_>>>()?;
            return self.call(p, args);
        }
        if name == "uuidv7" && f.args.len() <= 1 {
            // session state (the v7 clock): not a strict builtin
            let mut clock = self.uuid_clock.borrow_mut();
            let u = match f.args.first() {
                None => types::uuid::uuidv7(&mut clock)?,
                Some(a) => {
                    let v = self.eval(a, row, params)?;
                    let v = self.coerce(v, 1186, -1, Ctx::Implicit)?;
                    let Some(d) = v.d else {
                        return Ok(V::null(2950));
                    };
                    types::uuid::uuidv7_interval(
                        &mut clock,
                        &Interval::from_bytes(d.as_bytes()),
                        &self.cfg,
                    )?
                }
            };
            return Ok(V {
                typ: 2950,
                typmod: -1,
                d: Some(Datum::from_bytes(u.to_vec())),
            });
        }
        if name == "pg_sleep" {
            let v = self.eval(&f.args[0], row, params)?;
            let secs = self.coerce(v, 701, -1, Ctx::Implicit)?;
            std::thread::sleep(std::time::Duration::from_secs_f64(secs.d.unwrap().as_f64()));
            return Ok(V::unknown(""));
        }
        let args = self.eval_args(name, f, row, params)?;
        let input: Vec<u32> = args.iter().map(|a| a.typ).collect();
        // func_get_detail: typename('literal') is a coercion unless a
        // function matches exactly
        if input == [UNKNOWN]
            && self.cat.by_name.contains_key(name)
            && !self
                .cat
                .procs_by_name
                .get(name)
                .is_some_and(|l| l.iter().any(|&p| self.cat.procs[p].args == input))
        {
            let t = self.cat.oid(name);
            return self.coerce(args.into_iter().next().unwrap(), t, -1, Ctx::Explicit);
        }
        if let Some(v) = self.json_special(name, &args, f.func_variadic)? {
            return Ok(v);
        }
        let (p, args) = match self.resolve_and_coerce(name, args.clone(), f.func_variadic) {
            Ok(x) => x,
            Err(e) => {
                // func-style cast: typename(x)
                if args.len() == 1 && self.cat.by_name.contains_key(name) {
                    let t = self.cat.oid(name);
                    return self.coerce(args.into_iter().next().unwrap(), t, -1, Ctx::Explicit);
                }
                return Err(e);
            }
        };
        self.call(p, args)
    }

    /// Function resolution with default arguments and VARIADIC (as
    /// `func_get_detail`), then the arguments coerced, defaults added and
    /// variadic ones packed into an array.
    fn resolve_and_coerce(
        &self,
        name: &str,
        args: Vec<V>,
        func_variadic: bool,
    ) -> R<(usize, Vec<V>)> {
        let input: Vec<u32> = args.iter().map(|a| a.typ).collect();
        let Some(list) = self.cat.procs_by_name.get(name) else {
            return skip(format!("no function {name}"));
        };
        let n = input.len();
        let any = self.cat.oid("any");
        // (proc, effective arg types, missing defaults, fixed count if variadic)
        let mut cands: Vec<(usize, Vec<u32>, usize, Option<usize>)> = vec![];
        for &i in list {
            let p = &self.cat.procs[i];
            let na = p.args.len();
            if na == n {
                cands.push((i, p.args.clone(), 0, None));
            } else if na > n && na - p.defaults.len() <= n {
                cands.push((i, p.args[..n].to_vec(), na - n, None));
            }
            if p.variadic != 0 && p.variadic != any && !func_variadic && na >= 1 && n >= na - 1 {
                let mut a = p.args[..na - 1].to_vec();
                a.extend(std::iter::repeat_n(p.variadic, n - (na - 1)));
                cands.push((i, a, 0, Some(na - 1)));
            }
        }
        // FuncnameGetCandidates: a variadic expansion loses to a plain
        // function with the same argument types
        let plain: Vec<Vec<u32>> = cands
            .iter()
            .filter(|c| c.3.is_none())
            .map(|c| c.1.clone())
            .collect();
        cands.retain(|c| c.3.is_none() || !plain.contains(&c.1));
        let pick = cands.iter().position(|c| c.1 == input).or_else(|| {
            let list: Vec<(usize, Vec<u32>)> = cands
                .iter()
                .enumerate()
                .map(|(k, c)| (k, c.1.clone()))
                .collect();
            self.select_candidate(&input, list)
        });
        let Some(k) = pick else {
            return skip(format!("can't resolve {name}"));
        };
        let (p, at, missing, variadic) = cands[k].clone();
        let mut out = args
            .into_iter()
            .zip(&at)
            .map(|(a, &t)| self.coerce(a, t, -1, Ctx::Implicit))
            .collect::<R<Vec<_>>>()?;
        let pr = &self.cat.procs[p];
        if missing > 0 {
            let defs = &pr.defaults[pr.defaults.len() - missing..];
            for (d, &t) in defs.iter().zip(&pr.args[n..]) {
                out.push(self.coerce(V::unknown(d), t, -1, Ctx::Implicit)?);
            }
        }
        if let Some(fixed) = variadic {
            let et = pr.variadic;
            let rest: Vec<Option<Datum>> = out.split_off(fixed).into_iter().map(|v| v.d).collect();
            let Some(e) = types::json::builtin_elem(et) else {
                return skip("variadic of this type");
            };
            out.push(V {
                typ: self.array_of(et)?,
                typmod: -1,
                d: Some(types::array::Array::from_items(et, rest).encode(&e)),
            });
        }
        Ok((p, out))
    }

    /// The arguments of a call; named ones (`silent => true`) are put in
    /// place by `proargnames`, the gaps filled from `proargdefaults`.
    fn eval_args(&self, name: &str, f: &FuncCall, row: &Row, params: &[V]) -> R<Vec<V>> {
        if !f.args.iter().any(|a| matches!(a, Node::NamedArgExpr(_))) {
            return f.args.iter().map(|a| self.eval(a, row, params)).collect();
        }
        let mut pos = vec![];
        let mut named = vec![];
        for a in &f.args {
            match a {
                Node::NamedArgExpr(n) => {
                    named.push((n.name.clone(), self.eval(&n.arg, row, params)?))
                }
                e => pos.push(self.eval(e, row, params)?),
            }
        }
        let Some(list) = self.cat.procs_by_name.get(name) else {
            return skip(format!("no function {name}"));
        };
        for &i in list {
            let p = &self.cat.procs[i];
            let na = p.args.len();
            let mut slots: Vec<Option<V>> = vec![None; na];
            if pos.len() > na {
                continue;
            }
            for (k, v) in pos.iter().enumerate() {
                slots[k] = Some(v.clone());
            }
            let mut ok = true;
            for (n, v) in &named {
                match p.argnames.iter().position(|x| x == n) {
                    Some(k) if k < na && slots[k].is_none() => slots[k] = Some(v.clone()),
                    _ => ok = false,
                }
            }
            let first_default = na - p.defaults.len();
            let last = slots.iter().rposition(Option::is_some).unwrap_or(0);
            for (k, s) in slots.iter_mut().enumerate().take(last + 1) {
                if s.is_none() {
                    if k < first_default {
                        ok = false;
                    } else {
                        *s = Some(V::unknown(&p.defaults[k - first_default]));
                    }
                }
            }
            if ok {
                return Ok(slots
                    .into_iter()
                    .take(last + 1)
                    .map(Option::unwrap)
                    .collect());
            }
        }
        skip("named args")
    }

    /// The json functions taking "any"/anyelement arguments.
    fn json_special(&self, name: &str, args: &[V], variadic: bool) -> R<Option<V>> {
        use types::json;
        let expanded;
        let args = if variadic
            && matches!(
                name,
                "json_build_object"
                    | "json_build_array"
                    | "jsonb_build_object"
                    | "jsonb_build_array"
            ) {
            // extract_variadic_args: the array's elements are the arguments
            let Some(last) = args.last() else {
                return Ok(None);
            };
            let Some(d) = &last.d else {
                let t = if name.starts_with("jsonb") { 3802 } else { 114 };
                return Ok(Some(V::null(t)));
            };
            let Some(&et) = self.cat.elem_of.get(&last.typ) else {
                return skip("VARIADIC non-array");
            };
            let Some(e) = types::json::builtin_elem(et) else {
                return skip("array of this type");
            };
            let a = types::array::Array::decode(d.as_bytes(), &e)?;
            let mut v = args[..args.len() - 1].to_vec();
            v.extend(a.items.into_iter().map(|d| V {
                typ: et,
                typmod: -1,
                d,
            }));
            expanded = v;
            &expanded[..]
        } else {
            args
        };
        let h = json::BuiltinHooks {
            cfg: &self.cfg,
            out: self.out,
        };
        let anyargs = |args: &[V]| -> R<Vec<json::AnyArg>> {
            args.iter()
                .map(|a| {
                    let a = if a.typ == UNKNOWN {
                        self.coerce(a.clone(), TEXT, -1, Ctx::Implicit)?
                    } else {
                        a.clone()
                    };
                    Ok((a.typ, a.d))
                })
                .collect()
        };
        let text = |s: String| V {
            typ: 114,
            typmod: -1,
            d: Some(Datum::from_bytes(s.into_bytes())),
        };
        let jsonb = |v: types::jsonb::Jv| -> R<V> {
            Ok(V {
                typ: 3802,
                typmod: -1,
                d: Some(types::jsonb::to_datum(&v)?),
            })
        };
        Ok(Some(match name {
            "to_json" | "to_jsonb" if args.len() == 1 => {
                let a = &anyargs(args)?[0];
                let Some(d) = &a.1 else {
                    return Ok(Some(V::null(if name == "to_json" { 114 } else { 3802 })));
                };
                if name == "to_json" {
                    text(json::to_json(d, a.0, &h)?)
                } else {
                    jsonb(json::to_jsonb(d, a.0, &h)?)?
                }
            }
            "json_build_object" | "json_build_array" | "jsonb_build_object"
            | "jsonb_build_array"
                if args.is_empty() =>
            {
                let t = if name.starts_with("jsonb") { 3802 } else { 114 };
                let s = if name.ends_with("object") { "{}" } else { "[]" };
                return Ok(Some(V {
                    typ: t,
                    typmod: -1,
                    d: Some(if t == 114 {
                        Datum::from_bytes(s.as_bytes().to_vec())
                    } else {
                        types::jsonb::to_datum(&types::jsonb::parse(s, false, 2048, "UTF8")?)?
                    }),
                }));
            }
            "json_build_object" if !args.is_empty() => {
                text(json::json_build_object(&anyargs(args)?, false, false, &h)?)
            }
            "json_build_array" if !args.is_empty() => {
                text(json::json_build_array(&anyargs(args)?, false, &h)?)
            }
            "jsonb_build_object" if !args.is_empty() => {
                jsonb(json::jsonb_build_object(&anyargs(args)?, false, false, &h)?)?
            }
            "jsonb_build_array" if !args.is_empty() => {
                jsonb(json::jsonb_build_array(&anyargs(args)?, false, &h)?)?
            }
            "array_to_json" if !args.is_empty() => {
                let a = &anyargs(args)?;
                let Some(d) = &a[0].1 else {
                    return Ok(Some(V::null(114)));
                };
                let pretty = a
                    .get(1)
                    .and_then(|p| p.1.as_ref())
                    .is_some_and(|p| p.as_bool());
                text(json::array_to_json(d, pretty, &h)?)
            }
            _ => return Ok(None),
        }))
    }

    /// The json set-returning functions: (column names, types, rows).
    #[allow(clippy::type_complexity)]
    fn srf(
        &self,
        f: &FuncCall,
        row: &Row,
        params: &[V],
    ) -> R<Option<(Vec<String>, Vec<u32>, Vec<Vec<V>>)>> {
        use types::json::funcs as tf;
        use types::jsonb::{self, funcs as jf};
        if let Some(r) = self.ts_srf(f, row, params)? {
            return Ok(Some(r));
        }
        let name = f.funcname.last().unwrap().as_str();
        let srfs = [
            "json_each",
            "json_each_text",
            "jsonb_each",
            "jsonb_each_text",
            "json_array_elements",
            "json_array_elements_text",
            "jsonb_array_elements",
            "jsonb_array_elements_text",
            "json_object_keys",
            "jsonb_object_keys",
            "jsonb_path_query",
            "jsonb_path_query_tz",
        ];
        if !srfs.contains(&name) {
            return Ok(None);
        }
        let args = self.eval_args(name, f, row, params)?;
        let (p, args) = self.resolve_and_coerce(name, args, f.func_variadic)?;
        let src = self.cat.procs[p].src.clone();
        let t = |s: String| V {
            typ: TEXT,
            typmod: -1,
            d: Some(Datum::from_bytes(s.into_bytes())),
        };
        let jt = |s: Option<String>, typ: u32| V {
            typ,
            typmod: -1,
            d: s.map(|s| Datum::from_bytes(s.into_bytes())),
        };
        let jb = |v: &jsonb::Jv| -> R<V> {
            Ok(V {
                typ: 3802,
                typmod: -1,
                d: Some(jsonb::to_datum(v)?),
            })
        };
        if args.iter().any(|a| a.d.is_none()) {
            return Ok(Some((vec!["value".into()], vec![TEXT], vec![])));
        }
        let d0 = args[0].d.clone().unwrap();
        let s0 = || String::from_utf8_lossy(d0.as_bytes()).into_owned();
        let kv = |a: &str, b: &str| vec![a.to_string(), b.to_string()];
        Ok(Some(match src.as_str() {
            "json_each" | "json_each_text" => {
                let as_text = src.ends_with("text");
                let vt = if as_text { TEXT } else { 114 };
                let rows = tf::each(&s0(), as_text)?
                    .into_iter()
                    .map(|(k, v)| vec![t(k), jt(v, vt)])
                    .collect();
                (kv("key", "value"), vec![TEXT, vt], rows)
            }
            "jsonb_each" => {
                let rows = jf::each(&jsonb::from_datum(&d0)?, "jsonb_each")?
                    .iter()
                    .map(|(k, v)| Ok(vec![t(k.clone()), jb(v)?]))
                    .collect::<R<_>>()?;
                (kv("key", "value"), vec![TEXT, 3802], rows)
            }
            "jsonb_each_text" => {
                let rows = jf::each_text(&jsonb::from_datum(&d0)?)?
                    .into_iter()
                    .map(|(k, v)| vec![t(k), jt(v, TEXT)])
                    .collect();
                (kv("key", "value"), vec![TEXT, TEXT], rows)
            }
            "json_array_elements" | "json_array_elements_text" => {
                let as_text = src.ends_with("text");
                let vt = if as_text { TEXT } else { 114 };
                let rows = tf::array_elements(&s0(), as_text)?
                    .into_iter()
                    .map(|v| vec![jt(v, vt)])
                    .collect();
                (vec!["value".into()], vec![vt], rows)
            }
            "jsonb_array_elements" => {
                let rows = jf::array_elements(&jsonb::from_datum(&d0)?)?
                    .iter()
                    .map(|v| Ok(vec![jb(v)?]))
                    .collect::<R<_>>()?;
                (vec!["value".into()], vec![3802], rows)
            }
            "jsonb_array_elements_text" => {
                let rows = jf::array_elements_text(&jsonb::from_datum(&d0)?)?
                    .into_iter()
                    .map(|v| vec![jt(v, TEXT)])
                    .collect();
                (vec!["value".into()], vec![TEXT], rows)
            }
            "json_object_keys" => {
                let rows = tf::object_keys(&s0())?
                    .into_iter()
                    .map(|k| vec![t(k)])
                    .collect();
                (vec![name.into()], vec![TEXT], rows)
            }
            "jsonb_object_keys" => {
                let rows = jf::object_keys(&jsonb::from_datum(&d0)?)?
                    .into_iter()
                    .map(|k| vec![t(k)])
                    .collect();
                (vec![name.into()], vec![TEXT], rows)
            }
            "jsonb_path_query" | "jsonb_path_query_tz" => {
                let d = |i: usize| args[i].d.clone().unwrap();
                let rows = types::jsonpath::exec::path_query(
                    &d(0),
                    &d(1),
                    &d(2),
                    d(3).as_bool(),
                    src.ends_with("_tz"),
                    &self.cfg,
                )?
                .iter()
                .map(|v| Ok(vec![jb(v)?]))
                .collect::<R<_>>()?;
                (vec![name.into()], vec![3802], rows)
            }
            _ => return Ok(None),
        }))
    }

    fn type_name(&self, t: &TypeName) -> R<(u32, i32)> {
        if !t.array_bounds.is_empty() {
            let mut t2 = t.clone();
            t2.array_bounds.clear();
            let (et, _) = self.type_name(&t2)?;
            return Ok((self.array_of(et)?, -1));
        }
        let name = t.names.last().unwrap().as_str();
        let typ = self.cat.oid(name);
        if typ == 0 {
            return skip(format!("type {name}"));
        }
        let mods: Vec<i32> = t
            .typmods
            .iter()
            .map(|m| match m {
                Node::AConst(AConst {
                    val: Some(Value::Integer(i)),
                    ..
                }) => Ok(*i),
                _ => skip("typmod expr"),
            })
            .collect::<R<_>>()?;
        if mods.is_empty() {
            return Ok((typ, -1));
        }
        let typmod = match name {
            "interval" => {
                // intervaltypmodin
                let (range, prec) = match mods.as_slice() {
                    [r] => (*r, 0xFFFF),
                    [r, p] => (*r, *p),
                    _ => return skip("interval typmod"),
                };
                if prec != 0xFFFF && !(0..=6).contains(&prec) {
                    return skip("interval precision");
                }
                ((range & 0x7FFF) << 16) | (prec & 0xFFFF)
            }
            "timestamp" | "timestamptz" | "time" | "timetz" => {
                if !(0..=6).contains(&mods[0]) {
                    return skip("precision warning");
                }
                mods[0]
            }
            "varchar" | "bpchar" => mods[0] + 4,
            "numeric" => numerictypmodin(&mods)?,
            "bit" | "varbit" => types::varbit::anybit_typmodin(&mods, name)?,
            _ => return skip(format!("typmod for {name}")),
        };
        Ok((typ, typmod))
    }

    fn compare(&self, a: &V, b: &V) -> R<Ordering> {
        match (&a.d, &b.d) {
            (None, None) => return Ok(Ordering::Equal),
            (None, _) => return Ok(Ordering::Greater),
            (_, None) => return Ok(Ordering::Less),
            _ => {}
        }
        if self.op("<", Some(a.clone()), b.clone())?.as_bool() == Some(true) {
            Ok(Ordering::Less)
        } else if self.op(">", Some(a.clone()), b.clone())?.as_bool() == Some(true) {
            Ok(Ordering::Greater)
        } else {
            Ok(Ordering::Equal)
        }
    }
}

fn int4(i: i32) -> V {
    V {
        typ: 23,
        typmod: -1,
        d: Some(Datum::from_i32(i)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    Implicit,
    Assignment,
    Explicit,
}

fn parse(sql: &str) -> R<Vec<RawStmt>> {
    let mut notices = vec![];
    parser::raw_parser(sql, Default::default(), &mut notices)
        .or_else(|e| skip(format!("parse: {}", e.message.render())))
}

// ---------- statements ----------

enum Res {
    Nothing,
    /// Rows, right-aligned (numeric) columns, ORDER BY given.
    Rows(Vec<Vec<String>>, Vec<bool>, bool),
}

fn const_str(n: &Node) -> Option<String> {
    match n {
        Node::AConst(AConst {
            val: Some(Value::String(s)),
            ..
        }) => Some(s.clone()),
        Node::AConst(AConst {
            val: Some(Value::Integer(i)),
            ..
        }) => Some(i.to_string()),
        Node::AConst(AConst {
            val: Some(Value::Float(f)),
            ..
        }) => Some(f.clone()),
        _ => None,
    }
}

fn restore(cfg: &mut DateTimeConfig, saved: &DateTimeConfig, names: &[&str]) {
    for n in names {
        match *n {
            "datestyle" => {
                cfg.date_style = saved.date_style;
                cfg.date_order = saved.date_order;
            }
            "intervalstyle" => cfg.interval_style = saved.interval_style,
            "timezone" => cfg.timezone = saved.timezone.clone(),
            _ => {}
        }
    }
}

fn statement(sql: &str, db: &mut Db) -> R<Res> {
    if let Some(rest) = sql.trim().strip_prefix("\\set filename :abs_srcdir ") {
        db.copy_file = Some(rest.trim_matches('\'').trim_start_matches('/').to_string());
        return Ok(Res::Nothing);
    }
    if sql.trim() == "\\set ECHO none" {
        if let Some(k) = db.pending_copies.pop_front() {
            return copy(&k, db);
        }
        return Ok(Res::Nothing);
    }
    if sql.trim_start().starts_with('\\') {
        return skip("psql command");
    }
    // Outside a transaction block every statement starts a new one.
    let now = current_timestamp();
    if db.xact.is_none() {
        db.cfg.xact_start.set(now);
    }
    db.cfg.stmt_start = now;
    let words: Vec<String> = sql
        .split_whitespace()
        .map(|w| w.trim_end_matches(';').to_ascii_lowercase())
        .collect();
    if words.first().map(String::as_str) == Some("truncate") {
        let t = words.get(1).cloned().unwrap_or_default();
        return match db.tables.get_mut(&t) {
            Some(t) => {
                t.rows.clear();
                Ok(Res::Nothing)
            }
            None => skip("truncate"),
        };
    }
    // CREATE UNIQUE INDEX name ON t [USING m] (col): enforced on INSERT
    if words.len() > 4 && words[..3] == ["create", "unique", "index"] {
        let k = words.iter().position(|w| w == "on");
        let col = sql.split_once('(').and_then(|(_, r)| r.split_once(')'));
        let (Some(k), Some((col, _))) = (k, col) else {
            return skip("unique index");
        };
        let t = words[k + 1].clone();
        if col.contains(',') || !db.tables.contains_key(&t) {
            return skip("unique index");
        }
        db.unique
            .entry(t)
            .or_default()
            .push((words[3].clone(), col.trim().to_ascii_lowercase()));
        return Ok(Res::Nothing);
    }
    if words.first().map(String::as_str) == Some("copy") {
        return copy(sql, db);
    }
    let stmts = parse(sql)?;
    let Some(raw) = stmts.into_iter().next() else {
        return Ok(Res::Nothing);
    };
    if let Some(r) = db.ts_ddl(&raw.stmt)? {
        return Ok(r);
    }
    match raw.stmt {
        Stmt::Transaction(t) => {
            use TransactionStmtKind::*;
            match t.kind {
                Begin | Start => {
                    db.xact = Some((db.cfg.clone(), vec![]));
                }
                Commit | Rollback => {
                    if let Some((saved, locals)) = db.xact.take() {
                        if t.kind == Rollback {
                            restore(
                                &mut db.cfg,
                                &saved,
                                &["datestyle", "intervalstyle", "timezone"],
                            );
                        } else {
                            let l: Vec<&str> = locals.iter().map(String::as_str).collect();
                            restore(&mut db.cfg, &saved, &l);
                        }
                    }
                }
                _ => return skip("savepoint"),
            }
            Ok(Res::Nothing)
        }
        Stmt::VariableSet(s) => set(db, &s).map(|_| Res::Nothing),
        Stmt::Create(c) => {
            let mut cols = vec![];
            for elt in &c.table_elts {
                let TableElt::ColumnDef(cd) = elt else {
                    return skip("constraint");
                };
                let (t, m) = db.type_name(&cd.type_name)?;
                cols.push((cd.colname.clone(), t, m));
            }
            db.tables
                .insert(c.relation.relname.clone(), Table { cols, rows: vec![] });
            Ok(Res::Nothing)
        }
        Stmt::Drop(d) => {
            fn last_name(n: &Node) -> Option<&str> {
                match n {
                    Node::String(s) => Some(s),
                    Node::List(l) => l.last().and_then(last_name),
                    _ => None,
                }
            }
            for o in &d.objects {
                if let Some(n) = last_name(o)
                    && db.tables.remove(n).is_none()
                    && d.remove_type == ObjectType::Table
                    && !d.missing_ok
                    && !db.tainted.contains(n)
                {
                    return Err(errors::error!(
                        errors::sqlstate::UNDEFINED_TABLE,
                        "table \"%s\" does not exist",
                        n
                    )
                    .into());
                }
            }
            Ok(Res::Nothing)
        }
        Stmt::Insert(ins) => {
            let tname = ins.relation.relname.clone();
            let Some(t) = db.tables.get(&tname).cloned() else {
                return skip("insert into unknown table");
            };
            let Some(sel) = &ins.select_stmt else {
                return skip("insert default values");
            };
            // target column positions
            let targets: Vec<usize> = if ins.cols.is_empty() {
                (0..t.cols.len()).collect()
            } else {
                ins.cols
                    .iter()
                    .map(|c| {
                        let n = c.name.clone().unwrap_or_default();
                        t.cols
                            .iter()
                            .position(|x| x.0 == n)
                            .map_or_else(|| skip("insert column"), Ok)
                    })
                    .collect::<R<_>>()?
            };
            let (_, rows) = select(db, sel)?;
            let mut new = vec![];
            for r in rows {
                let mut out: Vec<V> = t.cols.iter().map(|c| V::null(c.1)).collect();
                for (i, v) in r.into_iter().enumerate() {
                    let Some(&pos) = targets.get(i) else {
                        return skip("too many values");
                    };
                    let col = &t.cols[pos];
                    out[pos] = db.coerce(v, col.1, col.2, Ctx::Assignment)?;
                }
                for (idx, cname) in db.unique.get(&tname).into_iter().flatten() {
                    let Some(c) = t.cols.iter().position(|x| x.0 == *cname) else {
                        return skip("unique index column");
                    };
                    for old in t.rows.iter().chain(&new) {
                        if db.op("=", Some(old[c].clone()), out[c].clone())?.as_bool() == Some(true)
                        {
                            return Err(errors::error!(
                                errors::sqlstate::UNIQUE_VIOLATION,
                                "duplicate key value violates unique constraint \"%s\"",
                                idx
                            )
                            .detail(
                                "Key (%s)=(%s) already exists.",
                                errors::args![cname, db.output(&out[c])?],
                            )
                            .into());
                        }
                    }
                }
                new.push(out);
            }
            db.tables.get_mut(&tname).unwrap().rows.extend(new);
            Ok(Res::Nothing)
        }
        Stmt::Update(up) if up.from_clause.is_empty() && up.returning_clause.is_none() => {
            let tname = up.relation.relname.clone();
            if db.tainted.contains(&tname) {
                return skip("tainted table");
            }
            let Some(t) = db.tables.get(&tname).cloned() else {
                return skip("update unknown table");
            };
            let mut new_rows = vec![];
            for r in &t.rows {
                let row: Row = vec![(tname.as_str(), &t.cols[..], &r[..])];
                let hit = match &up.where_clause {
                    None => true,
                    Some(w) => {
                        let v = db.eval(w, &row, &[])?;
                        db.coerce(v, BOOL, -1, Ctx::Implicit)?.as_bool() == Some(true)
                    }
                };
                let mut out = r.clone();
                if hit {
                    for rt in &up.target_list {
                        let (Some(n), Some(e)) = (&rt.name, &rt.val) else {
                            return skip("update target");
                        };
                        if !rt.indirection.is_empty() {
                            return skip("update indirection");
                        }
                        let Some(c) = t.cols.iter().position(|x| &x.0 == n) else {
                            return skip("update column");
                        };
                        let v = db.eval(e, &row, &[])?;
                        out[c] = db.coerce(v, t.cols[c].1, t.cols[c].2, Ctx::Assignment)?;
                    }
                }
                new_rows.push(out);
            }
            db.tables.get_mut(&tname).unwrap().rows = new_rows;
            Ok(Res::Nothing)
        }
        Stmt::AlterTable(at)
            if at.cmds.len() == 1 && at.cmds[0].subtype == AlterTableType::AddColumn =>
        {
            let Some(Node::ColumnDef(cd)) = &at.cmds[0].def else {
                return skip("alter table");
            };
            let (ty, m) = db.type_name(&cd.type_name)?;
            let Some(t) = db.tables.get_mut(&at.relation.relname) else {
                return skip("alter unknown table");
            };
            t.cols.push((cd.colname.clone(), ty, m));
            for r in t.rows.iter_mut() {
                r.push(V::null(ty));
            }
            Ok(Res::Nothing)
        }
        Stmt::Delete(del) => {
            let tname = del.relation.relname.clone();
            let Some(t) = db.tables.get(&tname).cloned() else {
                return skip("delete from unknown table");
            };
            let mut keep = vec![];
            for r in &t.rows {
                let row: Row = vec![(tname.as_str(), &t.cols[..], &r[..])];
                let del_it = match &del.where_clause {
                    None => true,
                    Some(w) => {
                        let v = db.eval(w, &row, &[])?;
                        db.coerce(v, BOOL, -1, Ctx::Implicit)?.as_bool() == Some(true)
                    }
                };
                if !del_it {
                    keep.push(r.clone());
                }
            }
            db.tables.get_mut(&tname).unwrap().rows = keep;
            Ok(Res::Nothing)
        }
        Stmt::Select(s) => {
            let (ties, rows) = select(db, &s)?;
            let ordered = !s.sort_clause.is_empty() && !ties;
            let out = rows
                .iter()
                .map(|r| r.iter().map(|v| db.output(v)).collect::<R<Vec<_>>>())
                .collect::<R<Vec<_>>>()?;
            // psql right-aligns number columns
            let right = rows.first().map_or(vec![], |r| {
                r.iter()
                    .map(|v| {
                        [20, 21, 23, 26, 28, 29, 700, 701, 790, 1700, 5069, 6437].contains(&v.typ)
                    })
                    .collect()
            });
            Ok(Res::Rows(out, right, ordered))
        }
        _ => skip("statement kind"),
    }
}

/// `COPY t FROM STDIN;` with its data lines (tab-separated, `\N` = NULL).
fn copy(sql: &str, db: &mut Db) -> R<Res> {
    let head = sql.trim().to_ascii_lowercase();
    let mut lines = db.copy_data.get(&head).cloned().unwrap_or_default();
    let w: Vec<&str> = head.split_whitespace().collect();
    if w.len() >= 4
        && w[2] == "from"
        && w[3].starts_with(":'filename'")
        && let Some(f) = &db.copy_file
    {
        lines = upstream(&format!("src/test/regress/{f}"))
            .lines()
            .map(String::from)
            .collect();
    } else if w.len() < 4 || w[2] != "from" || !w[3].starts_with("stdin") {
        return skip("copy form");
    }
    let Some(t) = db.tables.get(w[1]).cloned() else {
        return skip("copy into unknown table");
    };
    let mut rows = vec![];
    for l in &lines {
        let mut row = vec![];
        for (i, f) in l.split('\t').enumerate() {
            let Some(col) = t.cols.get(i) else {
                return skip("copy columns");
            };
            row.push(if f == "\\N" {
                V::null(col.1)
            } else {
                db.input(f, col.1, col.2)?
            });
        }
        rows.push(row);
    }
    db.tables.get_mut(w[1]).unwrap().rows.extend(rows);
    Ok(Res::Nothing)
}

/// The soft error of input `s` for type name `typ` (`pg_input_is_valid`,
/// `pg_input_error_info`), or None if it's valid.
fn input_error(db: &Db, s: &str, typ: &str) -> R<Option<PgError>> {
    let sql = format!("select null::{typ}");
    let stmts = parse(&sql)?;
    let Stmt::Select(sel) = &stmts[0].stmt else {
        return skip("type");
    };
    let Some(Node::TypeCast(tc)) = &sel.target_list[0].val else {
        return skip("type");
    };
    let (t, m) = db.type_name(&tc.type_name)?;
    match db.input(s, t, m) {
        Ok(_) => Ok(None),
        Err(E::Sql(e)) => Ok(Some(*e)),
        Err(e) => Err(e),
    }
}

fn set(db: &mut Db, s: &VariableSetStmt) -> R<()> {
    let name = s.name.clone().unwrap_or_default();
    if s.is_local
        && let Some((_, locals)) = &mut db.xact
    {
        locals.push(name.clone());
    }
    let value = match s.kind {
        VariableSetKind::Value => {
            let parts: Vec<String> = s
                .args
                .iter()
                .map(|a| match a {
                    Node::TypeCast(tc) => {
                        let (t, m) = db.type_name(&tc.type_name)?;
                        let v = db.eval(a, &Row::new(), &[])?;
                        let _ = (t, m);
                        Ok(format!("INTERVAL '{}'", db.output(&v)?))
                    }
                    _ => const_str(a).map_or_else(|| skip("set arg"), Ok),
                })
                .collect::<R<_>>()?;
            parts.join(", ")
        }
        VariableSetKind::Default | VariableSetKind::Reset => match name.as_str() {
            "datestyle" => "Postgres, MDY".into(),
            "intervalstyle" => "postgres_verbose".into(),
            "timezone" => "America/Los_Angeles".into(),
            "extra_float_digits" => "1".into(),
            "max_stack_depth" => "2048kB".into(),
            _ => return Ok(()),
        },
        _ => return skip("set kind"),
    };
    let bad = |v: &str, detail: Option<String>| {
        let mut e = errors::error!(
            errors::sqlstate::INVALID_PARAMETER_VALUE,
            "invalid value for parameter \"%s\": \"%s\"",
            if name == "timezone" {
                "TimeZone"
            } else if name == "datestyle" {
                "DateStyle"
            } else {
                name.as_str()
            },
            v
        );
        if let Some(d) = detail {
            e = e.detail("%s", errors::args![d]);
        }
        E::from(e)
    };
    match name.as_str() {
        "datestyle" => {
            let (st, ord, _) = check_datestyle(
                &value,
                (db.cfg.date_style, db.cfg.date_order),
                "Postgres, MDY",
            )
            .map_err(|d| bad(&value, Some(d)))?;
            db.cfg.date_style = st;
            db.cfg.date_order = ord;
        }
        "intervalstyle" => {
            db.cfg.interval_style = interval_style(&value).ok_or_else(|| bad(&value, None))?;
        }
        "timezone" => {
            db.cfg.timezone =
                check_timezone(&value, &db.cfg.tzdb).map_err(|(_, d)| bad(&value, d))?;
        }
        "extra_float_digits" => {
            db.out.extra_float_digits = value.parse().map_err(|_| bad(&value, None))?;
        }
        "max_stack_depth" => {
            let kb = value.trim_end_matches("kB").trim();
            db.cfg.max_stack_depth_kb = kb.parse().map_err(|_| bad(&value, None))?;
        }
        // planner switches: results are the same
        n if n.starts_with("enable_") => {}
        "default_text_search_config" => db.ts_config = value,
        _ => return skip(format!("set {name}")),
    }
    Ok(())
}

/// A VALUES list as a table: columns typed like the first row (unknown →
/// text), named `colnames` or `columnN`.
fn values_table(db: &Db, q: &SelectStmt, colnames: &[String]) -> R<Table> {
    let (_, rows) = select(db, q)?;
    let mut cols = vec![];
    for (i, v) in rows[0].iter().enumerate() {
        let name = colnames
            .get(i)
            .cloned()
            .unwrap_or(format!("column{}", i + 1));
        let t = if v.typ == UNKNOWN { TEXT } else { v.typ };
        cols.push((name, t, -1));
    }
    let rows = rows
        .into_iter()
        .map(|r| {
            r.into_iter()
                .zip(&cols)
                .map(|(v, c)| db.coerce(v, c.1, -1, Ctx::Implicit))
                .collect::<R<Vec<_>>>()
        })
        .collect::<R<Vec<_>>>()?;
    Ok(Table { cols, rows })
}

/// The rows, and whether ORDER BY left ties (rows whose order stock's
/// unstable sort may differ in).
fn select(db: &Db, s: &SelectStmt) -> R<(bool, Vec<Vec<V>>)> {
    if s.op != SetOperation::None {
        return skip("set operation");
    }
    if !s.values_lists.is_empty() {
        let rows = s
            .values_lists
            .iter()
            .map(|r| {
                r.iter()
                    .map(|e| db.eval(e, &Row::new(), &[]))
                    .collect::<R<Vec<_>>>()
            })
            .collect::<R<Vec<_>>>()?;
        return Ok((false, rows));
    }
    if s.distinct_clause.is_some() || !s.group_clause.is_empty() || s.having_clause.is_some() {
        return skip("distinct/group");
    }
    if s.limit_count.is_some() || s.limit_offset.is_some() {
        return skip("limit");
    }
    // WITH: CTEs of VALUES only
    let mut ctes: HashMap<String, Table> = HashMap::new();
    for c in s.with_clause.iter().flat_map(|w| &w.ctes) {
        match &*c.ctequery {
            Stmt::Select(q) if !q.values_lists.is_empty() => {
                let t = values_table(db, q, &c.aliascolnames)?;
                ctes.insert(c.ctename.clone(), t);
            }
            _ => return skip("cte"),
        }
    }
    // FROM: cross product of plain tables.
    let mut sources: Vec<(String, std::borrow::Cow<Table>)> = vec![];
    for f in &s.from_clause {
        match f {
            TableRef::RangeVar(rv) => {
                let alias = rv
                    .alias
                    .as_ref()
                    .map_or(rv.relname.clone(), |a| a.aliasname.clone());
                if let Some(t) = ctes.remove(&rv.relname) {
                    sources.push((alias, std::borrow::Cow::Owned(t)));
                    continue;
                }
                if db.tainted.contains(&rv.relname) {
                    return skip("tainted table");
                }
                let Some(t) = db.tables.get(&rv.relname) else {
                    return skip(format!("table {}", rv.relname));
                };
                sources.push((alias, std::borrow::Cow::Borrowed(t)));
            }
            TableRef::RangeSubselect(rs) if !rs.subquery.values_lists.is_empty() => {
                let Some(alias) = &rs.alias else {
                    return skip("values alias");
                };
                let t = values_table(db, &rs.subquery, &alias.colnames)?;
                sources.push((alias.aliasname.clone(), std::borrow::Cow::Owned(t)));
            }
            TableRef::RangeFunction(rf) if rf.functions.len() == 1 => {
                let Node::FuncCall(fc) = &rf.functions[0] else {
                    return skip("from function");
                };
                let fname = fc.funcname.last().map(String::as_str);
                if rf.coldeflist.is_empty()
                    && !rf.ordinality
                    && let Some((mut names, types_, rows)) = db.srf(fc, &Row::new(), &[])?
                {
                    let alias = rf
                        .alias
                        .as_ref()
                        .map_or(fname.unwrap_or("f").to_string(), |a| a.aliasname.clone());
                    if let Some(a) = &rf.alias {
                        if names.len() == 1 && a.colnames.is_empty() {
                            names[0] = a.aliasname.clone();
                        }
                        for (i, c) in a.colnames.iter().enumerate() {
                            if i < names.len() {
                                names[i] = c.clone();
                            }
                        }
                    }
                    let cols = names
                        .into_iter()
                        .zip(types_)
                        .map(|(n, t)| (n, t, -1))
                        .collect();
                    sources.push((alias, std::borrow::Cow::Owned(Table { cols, rows })));
                    continue;
                }
                if fname == Some("generate_series") && fc.args.len() == 2 {
                    // integer series: one int4 column named after the alias
                    let mut ends = vec![];
                    for a in &fc.args {
                        let v = db.eval(a, &Row::new(), &[])?;
                        let v = db.coerce(v, 23, -1, Ctx::Implicit)?;
                        let Some(d) = v.d else {
                            return skip("from function");
                        };
                        ends.push(d.as_i32());
                    }
                    let alias = rf
                        .alias
                        .as_ref()
                        .map_or("generate_series".to_string(), |a| a.aliasname.clone());
                    let rows = (ends[0]..=ends[1]).map(|i| vec![int4(i)]).collect();
                    sources.push((
                        alias.clone(),
                        std::borrow::Cow::Owned(Table {
                            cols: vec![(alias, 23, -1)],
                            rows,
                        }),
                    ));
                    continue;
                }
                if fname != Some("pg_input_error_info") {
                    // a scalar function: one row
                    let v = db.eval(&rf.functions[0], &Row::new(), &[])?;
                    let alias = rf
                        .alias
                        .as_ref()
                        .map_or(fname.unwrap_or("f").to_string(), |a| a.aliasname.clone());
                    let col = rf
                        .alias
                        .as_ref()
                        .and_then(|a| a.colnames.first().cloned())
                        .unwrap_or_else(|| alias.clone());
                    sources.push((
                        alias,
                        std::borrow::Cow::Owned(Table {
                            cols: vec![(col, v.typ, -1)],
                            rows: vec![vec![v]],
                        }),
                    ));
                    continue;
                }
                let a: Vec<String> = fc
                    .args
                    .iter()
                    .map(|x| const_str(x).map_or_else(|| skip("args"), Ok))
                    .collect::<R<_>>()?;
                let e = input_error(db, &a[0], &a[1])?;
                let txt = |s: Option<String>| V {
                    typ: TEXT,
                    typmod: -1,
                    d: s.map(|s| Datum::from_bytes(s.into_bytes())),
                };
                let cols = ["message", "detail", "hint", "sql_error_code"]
                    .iter()
                    .map(|c| (c.to_string(), TEXT, -1))
                    .collect();
                let row = match e {
                    None => vec![txt(None), txt(None), txt(None), txt(None)],
                    Some(e) => vec![
                        txt(Some(e.message.render())),
                        txt(e.detail.as_ref().map(|d| d.render())),
                        txt(e.hint.as_ref().map(|d| d.render())),
                        txt(Some(e.code.as_str().to_string())),
                    ],
                };
                let alias = rf
                    .alias
                    .as_ref()
                    .map_or("pg_input_error_info".to_string(), |a| a.aliasname.clone());
                sources.push((
                    alias,
                    std::borrow::Cow::Owned(Table {
                        cols,
                        rows: vec![row],
                    }),
                ));
            }
            _ => return skip("from item"),
        }
    }
    let mut combos: Vec<Vec<usize>> = vec![vec![]];
    for (_, t) in &sources {
        combos = combos
            .into_iter()
            .flat_map(|c| {
                (0..t.rows.len()).map(move |i| {
                    let mut c = c.clone();
                    c.push(i);
                    c
                })
            })
            .collect();
    }
    let count_star = s.target_list.len() == 1
        && matches!(&s.target_list[0].val, Some(Node::FuncCall(f)) if f.funcname.last().unwrap() == "count");
    let mut out: Vec<(Vec<V>, Vec<V>)> = vec![];
    let mut nmatch = 0i64;
    for c in combos {
        let row: Row = sources
            .iter()
            .zip(&c)
            .map(|((a, t), &i)| (a.as_str(), &t.cols[..], &t.rows[i][..]))
            .collect();
        if let Some(w) = &s.where_clause {
            let v = db.eval(w, &row, &[])?;
            if db.coerce(v, BOOL, -1, Ctx::Implicit)?.as_bool() != Some(true) {
                continue;
            }
        }
        nmatch += 1;
        if count_star {
            continue;
        }
        let mut vals = vec![];
        // a set-returning function in the target list: (position, rows)
        let mut srf_rows: Option<(usize, Vec<V>)> = None;
        for t in &s.target_list {
            if let Some(Node::FuncCall(fc)) = &t.val
                && let Some((_, _, rows)) = db.srf(fc, &row, &[])?
            {
                if srf_rows.is_some() {
                    return skip("two SRFs in target list");
                }
                let vs = rows
                    .into_iter()
                    .map(|r| {
                        if r.len() == 1 {
                            return Ok(r.into_iter().next().unwrap());
                        }
                        record_out(db, &r)
                    })
                    .collect::<R<Vec<_>>>()?;
                srf_rows = Some((vals.len(), vs));
                vals.push(V::null(TEXT));
                continue;
            }
            match &t.val {
                Some(Node::ColumnRef(c)) if matches!(c.fields.last(), Some(ColumnField::AStar)) => {
                    let q = match c.fields.first() {
                        Some(ColumnField::String(q)) if c.fields.len() == 2 => Some(q.as_str()),
                        _ => None,
                    };
                    for (alias, cols, vs) in &row {
                        if q.is_some_and(|q| q != *alias) {
                            continue;
                        }
                        for (i, v) in vs.iter().enumerate() {
                            let mut v = v.clone();
                            v.typmod = cols[i].2;
                            vals.push(v);
                        }
                    }
                }
                Some(e) => vals.push(db.eval(e, &row, &[])?),
                None => return skip("target"),
            }
        }
        let expanded: Vec<Vec<V>> = match srf_rows.take() {
            None => vec![vals],
            Some((pos, vs)) => vs
                .into_iter()
                .map(|v| {
                    let mut r = vals.clone();
                    r[pos] = v;
                    r
                })
                .collect(),
        };
        for vals in expanded {
            let mut keys = vec![];
            for sb in &s.sort_clause {
                // ORDER BY n / alias / expression
                let k = match &sb.node {
                    Node::AConst(AConst {
                        val: Some(Value::Integer(n)),
                        ..
                    }) => vals[*n as usize - 1].clone(),
                    Node::ColumnRef(c) if c.fields.len() == 1 => {
                        let ColumnField::String(name) = &c.fields[0] else {
                            return skip("order by *");
                        };
                        match s
                            .target_list
                            .iter()
                            .position(|t| t.name.as_deref() == Some(name.as_str()))
                        {
                            Some(i) => vals[i].clone(),
                            None => db.eval(&sb.node, &row, &[])?,
                        }
                    }
                    e => db.eval(e, &row, &[])?,
                };
                keys.push(k);
            }
            out.push((keys, vals));
        }
    }
    if count_star {
        let f = match &s.target_list[0].val {
            Some(Node::FuncCall(f)) => f,
            _ => unreachable!(),
        };
        if !(f.agg_star || f.args.len() == 1) || f.agg_distinct {
            return skip("count form");
        }
        let v = V {
            typ: 20,
            typmod: -1,
            d: Some(Datum::from_i64(nmatch)),
        };
        return Ok((false, vec![vec![v]]));
    }
    if s.target_list.iter().any(|t| matches!(&t.val, Some(Node::FuncCall(f)) if db.cat.procs_by_name.get(f.funcname.last().unwrap().as_str()).is_some_and(|v| v.iter().all(|&p| db.cat.procs[p].agg)))) {
        return skip("aggregate");
    }
    if !s.sort_clause.is_empty() {
        let mut err = None;
        out.sort_by(|a, b| {
            for (i, sb) in s.sort_clause.iter().enumerate() {
                let o = match db.compare(&a.0[i], &b.0[i]) {
                    Ok(o) => o,
                    Err(e) => {
                        err.get_or_insert(e);
                        Ordering::Equal
                    }
                };
                let o = if sb.sortby_dir == SortByDir::Desc {
                    o.reverse()
                } else {
                    o
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        });
        if let Some(e) = err {
            return Err(e);
        }
    }
    let mut ties = false;
    if !s.sort_clause.is_empty() {
        for w in out.windows(2) {
            let same_keys = (0..w[0].0.len())
                .all(|i| matches!(db.compare(&w[0].0[i], &w[1].0[i]), Ok(Ordering::Equal)));
            let show = |r: &[V]| r.iter().map(|v| db.output(v).ok()).collect::<Vec<_>>();
            if same_keys && show(&w[0].1) != show(&w[1].1) {
                ties = true;
            }
        }
    }
    Ok((ties, out.into_iter().map(|r| r.1).collect()))
}

// ---------- the .out files ----------

fn blocks(text: &str) -> Vec<(String, Vec<String>)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = vec![];
    let mut i = 0;
    let is_output = |l: &str| {
        l.is_empty()
            || l.starts_with([' ', '-', '('])
            || [
                "ERROR:", "DETAIL:", "HINT:", "LINE ", "CONTEXT:", "NOTICE:", "WARNING:", "QUERY:",
                "\\.",
            ]
            .iter()
            .any(|p| l.starts_with(p))
    };
    while i < lines.len() {
        let l = lines[i];
        if is_output(l) {
            i += 1;
            continue;
        }
        let mut sql = String::new();
        // inside a quoted literal at the end of the last line
        let mut q = false;
        loop {
            let l = lines[i];
            sql.push_str(l);
            sql.push('\n');
            i += 1;
            let mut code_end = l.len();
            for (k, ch) in l.char_indices() {
                if ch == '\'' {
                    q = !q;
                } else if !q && l[k..].starts_with("--") {
                    code_end = k;
                    break;
                }
            }
            let code = &l[..code_end];
            if (!q && code.trim_end().ends_with(';')) || l.starts_with('\\') || i >= lines.len() {
                break;
            }
        }

        let mut output = vec![];
        let comment = |l: &str| l.starts_with("--") && !l.bytes().all(|c| c == b'-' || c == b'+');
        while i < lines.len() && is_output(lines[i]) && !comment(lines[i]) {
            output.push(lines[i].to_string());
            i += 1;
        }
        out.push((sql, output));
    }
    out
}

fn expected(output: &[String], ctx: bool) -> (Vec<Vec<String>>, Vec<String>) {
    let errs: Vec<String> = output
        .iter()
        .filter(|l| {
            l.starts_with("ERROR:")
                || l.starts_with("DETAIL:")
                || l.starts_with("HINT:")
                || (ctx && l.starts_with("CONTEXT:"))
        })
        .cloned()
        .collect();
    let mut rows = vec![];
    if let Some(d) = output
        .iter()
        .position(|l| l.starts_with("---") || l.starts_with("-+"))
    {
        let mut cont: Option<String> = None;
        let mut mcont: Option<(Vec<String>, Vec<bool>)> = None;
        for l in &output[d + 1..] {
            if l.starts_with('(') && l.ends_with(')') && l.contains(" row") {
                break;
            }
            // a multi-line value: psql ends each of its lines but the
            // last with '+'
            if output[d].find('+').is_none()
                && let Some(prev) = cont.take()
            {
                let line = l.trim_end().trim_end_matches('+').trim().to_string();
                let joined = format!("{prev}\n{line}");
                if l.trim_end().ends_with('+') {
                    cont = Some(joined);
                } else {
                    rows.push(vec![joined.trim().to_string()]);
                }
                continue;
            }
            if output[d].find('+').is_none() && l.trim_end().ends_with('+') {
                cont = Some(l.trim_end().trim_end_matches('+').trim().to_string());
                continue;
            }
            // several columns, some with multi-line values: a '+' just
            // before a column's end marks a value continued on the next line
            if output[d].contains('+') && l.is_ascii() {
                let h = &output[d];
                let bounds: Vec<usize> = h
                    .char_indices()
                    .filter(|c| c.1 == '+')
                    .map(|c| c.0)
                    .collect();
                let mut cells = vec![];
                let mut marks = vec![];
                let mut st = 0;
                for j in 0..=bounds.len() {
                    let end = bounds.get(j).copied().unwrap_or(l.len().max(st));
                    let raw = l.get(st..end).unwrap_or("");
                    let mark = raw.ends_with('+') && (j < bounds.len() || l.len() >= h.len());
                    let txt = if mark { &raw[..raw.len() - 1] } else { raw };
                    cells.push(txt.trim().to_string());
                    marks.push(mark);
                    st = end + 1;
                }
                let norm = |c: &str| {
                    c.trim()
                        .split('\n')
                        .map(str::trim)
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let (row, pending) = match mcont.take() {
                    Some((mut prev, pm)) => {
                        for j in 0..prev.len().min(cells.len()) {
                            if pm[j] {
                                prev[j] = format!("{}\n{}", prev[j], cells[j]);
                            }
                        }
                        (prev, marks)
                    }
                    None => (cells, marks),
                };
                if pending.iter().any(|m| *m) {
                    mcont = Some((row, pending));
                } else {
                    rows.push(row.iter().map(|c| norm(c)).collect());
                }
                continue;
            }
            // split at the column boundaries of the --+-- line (values
            // may contain '|')
            let mut cells = vec![];
            let mut st = 0;
            for (i, ch) in output[d].char_indices() {
                if ch == '+' {
                    cells.push(l.get(st..i).unwrap_or("").trim().to_string());
                    st = i + 1;
                }
            }
            cells.push(l.get(st..).unwrap_or("").trim().to_string());
            if !l.is_ascii() {
                cells = l.split('|').map(|c| c.trim().to_string()).collect();
            }
            rows.push(cells);
        }
    }
    (rows, errs)
}

/// The data lines of a result exactly as psql printed them, and the column
/// widths from the `---+---` line.
fn raw_rows(output: &[String]) -> (Vec<usize>, Vec<String>) {
    let Some(d) = output
        .iter()
        .position(|l| l.starts_with("---") || l.starts_with("-+"))
    else {
        return (vec![], vec![]);
    };
    let widths = output[d].split('+').map(|s| s.len() - 2).collect();
    let rows = output[d + 1..]
        .iter()
        .take_while(|l| !(l.starts_with('(') && l.ends_with(')') && l.contains(" row")))
        .cloned()
        .collect();
    (widths, rows)
}

/// A row as psql's aligned format (border 1) prints it.
fn psql_line(cells: &[String], right: &[bool], widths: &[usize]) -> String {
    let n = cells.len();
    let parts: Vec<String> = cells
        .iter()
        .enumerate()
        .map(|(j, c)| {
            let w = widths.get(j).copied().unwrap_or(0);
            if right.get(j) == Some(&true) {
                format!("{c:>w$}")
            } else if j + 1 == n {
                c.clone()
            } else {
                format!("{c:<w$}")
            }
        })
        .collect();
    format!(" {}", parts.join(" | "))
}

fn err_lines(e: &PgError, ctx: bool) -> Vec<String> {
    let mut v = vec![format!("ERROR:  {}", e.message.render())];
    if let Some(d) = &e.detail {
        v.push(format!("DETAIL:  {}", d.render()));
    }
    if let Some(h) = &e.hint {
        v.push(format!("HINT:  {}", h.render()));
    }
    if ctx && let Some(c) = &e.context {
        v.push(format!("CONTEXT:  {}", c.render()));
    }
    v
}

/// A record value's text (`record_out`).
fn record_out(db: &Db, r: &[V]) -> R<V> {
    let mut out = String::from("(");
    for (i, v) in r.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if v.d.is_none() {
            continue;
        }
        let s = db.output(v)?;
        let q = s.is_empty()
            || s.chars()
                .any(|c| matches!(c, '"' | '\\' | '(' | ')' | ',') || c.is_ascii_whitespace());
        if q {
            out.push('"');
            for c in s.chars() {
                if c == '"' || c == '\\' {
                    out.push(c);
                }
                out.push(c);
            }
            out.push('"');
        } else {
            out.push_str(&s);
        }
    }
    out.push(')');
    Ok(V {
        typ: TEXT,
        typmod: -1,
        d: Some(Datum::from_bytes(out.into_bytes())),
    })
}

/// Files whose errors are compared with their CONTEXT lines.
const CONTEXT_FILES: [&str; 5] = [
    "json",
    "jsonb",
    "jsonpath",
    "jsonb_jsonpath",
    "json_encoding",
];

struct Stats {
    total: usize,
    run: usize,
    failures: Vec<String>,
    /// Statements calling formatting.c functions: (total, run, failed).
    fmt: (usize, usize, usize),
}

/// Calls to_char / to_number / to_date / to_timestamp(text, text).
fn is_formatting(sql: &str) -> bool {
    let l = sql.to_ascii_lowercase();
    if ["to_char(", "to_number(", "to_date("]
        .iter()
        .any(|f| l.contains(f))
    {
        return true;
    }
    // to_timestamp with two arguments (one is the float8 form)
    l.match_indices("to_timestamp(").any(|(i, _)| {
        let mut depth = 0;
        for c in l[i + 13..].chars() {
            match c {
                '(' => depth += 1,
                ')' if depth == 0 => return false,
                ')' => depth -= 1,
                ',' if depth == 0 => return true,
                _ => {}
            }
        }
        false
    })
}

/// Marks the table a skipped INSERT/UPDATE/DELETE writes as incomplete.
fn taint(sql: &str, db: &mut Db) {
    let w: Vec<String> = sql
        .split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .collect();
    let target = match w.first().map(String::as_str) {
        Some("insert") => w.get(2).cloned(),
        Some("update") | Some("delete") => w.get(1).cloned(),
        // a skipped CREATE TABLE; a trigger changes later writes
        Some("create") if w.get(1).map(String::as_str) == Some("trigger") => {
            let k = w.iter().position(|x| x == "on");
            k.and_then(|k| w.get(k + 1).cloned())
        }
        Some("create") => {
            let k = w.iter().position(|x| x == "table");
            k.and_then(|k| w.get(k + 1).cloned())
        }
        _ => None,
    };
    if let Some(t) = target {
        db.tainted.insert(
            t.split('(')
                .next()
                .unwrap()
                .trim_matches(|c: char| !c.is_alphanumeric() && c != '_')
                .to_string(),
        );
    }
}

/// Runs one expected file. With `only_fmt`, only statements calling
/// formatting functions count as failures (the rest is setup).
fn run_file(name: &str, only_fmt: bool) -> Stats {
    run_file_after(name, only_fmt, &[])
}

/// `run_file` after running the files `pre` (unchecked), for their tables.
fn run_file_after(name: &str, only_fmt: bool, pre: &[&str]) -> Stats {
    let text = upstream(&format!("src/test/regress/expected/{name}.out"));
    let mut db = Db::new();
    if only_fmt || !pre.is_empty() {
        // test_setup.sql's small tables (INT8_TBL, ...), as pg_regress
        // runs it first
        for (sql, _) in blocks(&upstream("src/test/regress/expected/test_setup.out")) {
            let l = sql.to_ascii_lowercase();
            if (l.starts_with("create table") || l.starts_with("insert into"))
                && l.split_whitespace()
                    .nth(2)
                    .is_some_and(|t| t.contains("_tbl"))
            {
                let _ = statement(&sql, &mut db);
            }
        }
    }
    let load_copy = |name: &str, db: &mut Db| {
        let src = upstream(&format!("src/test/regress/sql/{name}.sql"));
        let mut it = src.lines();
        while let Some(l) = it.next() {
            let low = l.to_ascii_lowercase();
            if low.trim_end().ends_with("from stdin;") {
                let data = it
                    .by_ref()
                    .take_while(|l| *l != "\\.")
                    .map(String::from)
                    .collect();
                db.copy_data.insert(l.trim().to_ascii_lowercase(), data);
            } else if low.starts_with("\\copy ") && low.trim_end().ends_with("from stdin") {
                // run when its `\set ECHO none` comes by (the .out file
                // doesn't echo it)
                let data = it
                    .by_ref()
                    .take_while(|l| *l != "\\.")
                    .map(String::from)
                    .collect();
                let key = format!("{};", low[1..].trim());
                db.copy_data.insert(key.clone(), data);
                db.pending_copies.push_back(key);
            }
        }
    };
    for p in pre.iter().filter(|p| **p != "test_setup") {
        load_copy(p, &mut db);
        for (sql, _) in blocks(&upstream(&format!("src/test/regress/expected/{p}.out"))) {
            if let Err(E::Skip(_)) = statement(&sql, &mut db) {
                taint(&sql, &mut db);
            }
        }
        // each file is a new session
        db.out = OutputConfig::default();
    }
    load_copy(name, &mut db);
    let mut st = Stats {
        total: 0,
        run: 0,
        failures: vec![],
        fmt: (0, 0, 0),
    };
    let mut skipped: HashMap<String, usize> = HashMap::new();
    for (sql, output) in blocks(&text) {
        st.total += 1;
        let ctx = CONTEXT_FILES.contains(&name);
        let (want_rows, want_err) = expected(&output, ctx);
        let got = statement(&sql, &mut db);
        let fmt_stmt = is_formatting(&sql);
        st.fmt.0 += fmt_stmt as usize;
        st.fmt.1 += (fmt_stmt && !matches!(got, Err(E::Skip(_)))) as usize;
        let failed_before = st.failures.len();
        if let Err(E::Skip(_)) = &got {
            taint(&sql, &mut db);
        }
        let fail = |st: &mut Stats, got: String| {
            st.failures.push(format!(
                "{name}: {}\n  want: {:?} {:?}\n  got:  {got}",
                sql.trim(),
                want_err,
                want_rows.iter().take(3).collect::<Vec<_>>()
            ))
        };
        match got {
            Err(E::Skip(why)) => {
                if std::env::var("SHOW_SKIPS").is_ok() {
                    eprintln!("skip ({why}): {}", sql.trim());
                }
                let key: String = why.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
                *skipped.entry(key).or_default() += 1;
            }
            Err(E::Sql(e)) => {
                st.run += 1;
                let got = err_lines(&e, ctx);
                if got != want_err {
                    fail(&mut st, format!("{got:?}"));
                }
            }
            Ok(Res::Nothing) => {
                st.run += 1;
                if !want_err.is_empty() || !want_rows.is_empty() {
                    fail(&mut st, "no output".into());
                }
            }
            Ok(Res::Rows(rows, right, ordered)) if fmt_stmt => {
                // exact psql lines: to_char's padding is the point
                st.run += 1;
                let (widths, mut want) = raw_rows(&output);
                let mut got: Vec<String> =
                    rows.iter().map(|r| psql_line(r, &right, &widths)).collect();
                if !ordered {
                    got.sort();
                    want.sort();
                }
                if !want_err.is_empty() || got != want {
                    let diff = got
                        .iter()
                        .zip(&want)
                        .find(|(a, b)| a != b)
                        .map(|(a, b)| format!("first diff: got {a:?} want {b:?}"))
                        .unwrap_or_else(|| format!("{} rows vs {}", got.len(), want.len()));
                    fail(&mut st, diff);
                }
            }
            Ok(Res::Rows(mut rows, _, ordered)) => {
                st.run += 1;
                for r in rows.iter_mut() {
                    for c in r.iter_mut() {
                        // as psql shows it, lines trimmed
                        *c = c
                            .trim()
                            .split('\n')
                            .map(str::trim)
                            .collect::<Vec<_>>()
                            .join("\n");
                    }
                }
                let mut want = want_rows.clone();
                if !ordered {
                    rows.sort();
                    want.sort();
                }
                if !want_err.is_empty() || rows != want {
                    let diff = rows
                        .iter()
                        .zip(&want)
                        .find(|(a, b)| a != b)
                        .map(|(a, b)| format!("first diff: got {a:?} want {b:?}"))
                        .unwrap_or_else(|| format!("{} rows vs {}", rows.len(), want.len()));
                    fail(&mut st, diff);
                }
            }
        }
        if st.failures.len() > failed_before {
            if fmt_stmt {
                st.fmt.2 += 1;
            } else if only_fmt {
                st.failures.pop();
            }
        }
    }
    let mut sk: Vec<_> = skipped.into_iter().collect();
    sk.sort_by_key(|k| std::cmp::Reverse(k.1));
    if !only_fmt {
        eprintln!(
            "{name}: {} statements, {} run, {} pass; skipped: {sk:?}",
            st.total,
            st.run,
            st.run - st.failures.len()
        );
    }
    let (t, r, f) = st.fmt;
    eprintln!(
        "{name}: formatting statements: {t}, {r} run, {} pass",
        r - f
    );
    st
}

#[test]
fn datetime_expected() {
    if TzDb::find_dir().is_none() {
        eprintln!("skipping: stock tzdata (build/pg-install) not found");
        return;
    }
    let mut failures = vec![];
    for name in [
        "date",
        "time",
        "timetz",
        "timestamp",
        "timestamptz",
        "interval",
        "horology",
    ] {
        failures.extend(run_file(name, false).failures);
    }
    if std::env::var("SHOW_FAILS").is_ok() {
        for f in &failures {
            eprintln!("{f}");
        }
        return;
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// to_char / to_number cases of the numeric and integer files (the
/// date/time files' are checked by `datetime_expected`).
#[test]
fn formatting_expected() {
    let mut failures = vec![];
    for name in ["numeric", "int4", "int8", "float4", "float8"] {
        failures.extend(run_file(name, true).failures);
    }
    if std::env::var("SHOW_FAILS").is_ok() {
        for f in &failures {
            eprintln!("{f}");
        }
        return;
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The geometric types' files; `geometry` uses the tables the others
/// create (pg_regress runs them first).
#[test]
fn geometry_expected() {
    let files = [
        "test_setup",
        "point",
        "lseg",
        "line",
        "box",
        "path",
        "polygon",
        "circle",
    ];
    let mut failures = vec![];
    for name in &files[1..] {
        failures.extend(run_file_after(name, false, &files[..1]).failures);
    }
    failures.extend(run_file_after("geometry", false, &files).failures);
    if std::env::var("SHOW_FAILS").is_ok() {
        for f in &failures {
            eprintln!("{f}");
        }
        return;
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The small scalar types' files (uuid, money, bit, inet, macaddr,
/// macaddr8, pg_lsn, xid, txid, oid8).
#[test]
fn smalltypes_expected() {
    let mut failures = vec![];
    for name in [
        "uuid", "money", "bit", "inet", "macaddr", "macaddr8", "pg_lsn", "xid", "txid", "oid8",
    ] {
        failures.extend(run_file_after(name, false, &["test_setup"]).failures);
    }
    if std::env::var("SHOW_FAILS").is_ok() {
        for f in &failures {
            eprintln!("{f}");
        }
        return;
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The json, jsonb and jsonpath files.
#[test]
fn json_expected() {
    let mut failures = vec![];
    for name in [
        "json",
        "jsonb",
        "jsonpath",
        "jsonb_jsonpath",
        "json_encoding",
    ] {
        failures.extend(run_file_after(name, false, &["test_setup"]).failures);
    }
    if std::env::var("SHOW_FAILS").is_ok() {
        for f in &failures {
            eprintln!("{f}");
        }
        return;
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// ---------- text search ----------

use types::tsearch::config::{ConfigRow, DictRow, MapRow, TsCache, TsCatalogData};
use types::tsearch::dict::{DefArg, DefElem as TsDefElem, DictEnv, Dictionary};

const REGCONFIG: u32 = 3734;
const REGDICTIONARY: u32 = 3769;
const TSVECTOR: u32 = 3614;
const TSQUERY: u32 = 3615;

fn new_ts_cache() -> TsCache {
    let dir = DictEnv::find_stock_dir().unwrap_or_default();
    TsCache::new(TsCatalogData::stock(), dir)
}

/// `stringToQualifiedNameList`, roughly: dot-separated, unquoted parts
/// lower-cased.
fn qualified_name(s: &str) -> String {
    s.split('.')
        .map(|p| {
            if p.starts_with('"') && p.ends_with('"') && p.len() >= 2 {
                p[1..p.len() - 1].replace("\"\"", "\"")
            } else {
                p.to_ascii_lowercase()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

fn ts_defelem(d: &DefElem) -> R<TsDefElem> {
    let arg = match &d.arg {
        None => None,
        Some(Node::Integer(i)) => Some(DefArg::Int(*i)),
        Some(Node::Float(s)) => Some(DefArg::Float(s.clone())),
        Some(Node::Boolean(b)) => Some(DefArg::Bool(*b)),
        Some(Node::String(s)) => Some(DefArg::Str(s.clone())),
        Some(Node::TypeName(t)) => Some(DefArg::Str(t.names.join("."))),
        Some(Node::List(l)) => Some(DefArg::Str(
            l.iter()
                .map(|n| match n {
                    Node::String(s) => Ok(s.clone()),
                    _ => skip("defelem list"),
                })
                .collect::<R<Vec<_>>>()?
                .join("."),
        )),
        _ => return skip("defelem arg"),
    };
    Ok(TsDefElem {
        name: d.defname.clone(),
        arg,
    })
}

fn names_str(n: &[String]) -> String {
    n.join(".")
}

impl Db {
    fn ts_dict_oid(&self, name: &str) -> R<u32> {
        self.ts.data.dict_oid(name).map_or_else(
            || {
                Err(errors::error!(
                    errors::sqlstate::UNDEFINED_OBJECT,
                    "text search dictionary \"%s\" does not exist",
                    name
                )
                .into())
            },
            Ok,
        )
    }
    fn ts_config_oid(&self, name: &str) -> R<u32> {
        self.ts.data.config_oid(name).map_or_else(
            || {
                Err(errors::error!(
                    errors::sqlstate::UNDEFINED_OBJECT,
                    "text search configuration \"%s\" does not exist",
                    name
                )
                .into())
            },
            Ok,
        )
    }

    /// regconfig / regdictionary input.
    fn ts_input(&self, s: &str, typ: u32) -> R<Option<V>> {
        if typ != REGCONFIG && typ != REGDICTIONARY {
            return Ok(None);
        }
        let oid = if !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()) {
            s.parse().unwrap_or(0)
        } else {
            let n = qualified_name(s.trim());
            if typ == REGCONFIG {
                self.ts_config_oid(&n)?
            } else {
                self.ts_dict_oid(&n)?
            }
        };
        Ok(Some(V {
            typ,
            typmod: -1,
            d: Some(Datum::from_oid(oid)),
        }))
    }

    fn ts_name(&self, typ: u32, oid: u32) -> String {
        let n = if typ == REGCONFIG {
            self.ts
                .data
                .configs
                .iter()
                .find(|c| c.oid == oid)
                .map(|c| c.name.clone())
        } else {
            self.ts
                .data
                .dicts
                .iter()
                .find(|c| c.oid == oid)
                .map(|c| c.name.clone())
        };
        n.map_or_else(
            || oid.to_string(),
            |n| String::from_utf8_lossy(&types::quote_identifier(n.as_bytes())).into_owned(),
        )
    }

    fn ts_output(&self, v: &V) -> Option<String> {
        let d = v.d.as_ref()?;
        match v.typ {
            REGCONFIG | REGDICTIONARY => Some(self.ts_name(v.typ, d.as_oid())),
            3770 => {
                // regdictionary[]
                let e = types::array::Elem {
                    typ: REGDICTIONARY,
                    len: 4,
                    byval: true,
                    align: b'i',
                    delim: b',',
                };
                types::array::array_out(d.as_bytes(), &e, &mut |x| {
                    Ok(self.ts_name(REGDICTIONARY, x.as_oid()))
                })
                .ok()
            }
            _ => None,
        }
    }

    fn ts_default_config(&self) -> R<u32> {
        self.ts_config_oid(&qualified_name(&self.ts_config))
    }

    fn text_array(items: Vec<Vec<u8>>) -> V {
        V {
            typ: 1009,
            typmod: -1,
            d: Some(
                types::array::Array::from_items(
                    TEXT,
                    items
                        .into_iter()
                        .map(|w| Some(Datum::from_bytes(w)))
                        .collect(),
                )
                .encode(&types::json::builtin_elem(TEXT).unwrap()),
            ),
        }
    }

    /// Runs `sql` (a SELECT) for ts_stat / ts_rewrite.
    fn ts_subquery(&self, sql: &[u8]) -> R<Vec<Vec<V>>> {
        let sql = String::from_utf8_lossy(sql).into_owned();
        let stmts = parse(&sql)?;
        let Some(Stmt::Select(s)) = stmts.into_iter().next().map(|r| r.stmt) else {
            return skip("ts subquery");
        };
        Ok(select(self, &s)?.1)
    }

    /// Text search built-ins needing configurations or dictionaries.
    fn ts_call(&self, src: &str, ret: u32, strict: bool, args: &[V]) -> R<Option<V>> {
        let null = |t| Ok(Some(V::null(t)));
        if let Some((f, has_cfg)) = types::tsearch::registry::builtin_ts(src) {
            if strict && args.iter().any(|a| a.d.is_none()) {
                return null(ret);
            }
            let (oid, rest) = if has_cfg {
                (args[0].d.as_ref().unwrap().as_oid(), &args[1..])
            } else {
                (self.ts_default_config()?, args)
            };
            let cfg = self.ts.config(oid)?;
            let ds: Vec<Datum> = rest.iter().map(|a| a.d.clone().unwrap()).collect();
            let d = f(&cfg, &ds, &mut Vec::new())?;
            return Ok(Some(V {
                typ: ret,
                typmod: -1,
                d: Some(d),
            }));
        }
        match src {
            "ts_lexize" => {
                if args.iter().any(|a| a.d.is_none()) {
                    return null(ret);
                }
                let dict = self.ts.dictionary(args[0].d.as_ref().unwrap().as_oid())?;
                let r =
                    types::tsearch::dict::ts_lexize(&dict, args[1].d.as_ref().unwrap().as_bytes())?;
                Ok(Some(match r {
                    None => V::null(ret),
                    Some(l) => Self::text_array(l),
                }))
            }
            "get_current_ts_config" => Ok(Some(V {
                typ: REGCONFIG,
                typmod: -1,
                d: Some(Datum::from_oid(self.ts_default_config()?)),
            })),
            "tsquery_rewrite_query" => {
                if args.iter().any(|a| a.d.is_none()) {
                    return null(ret);
                }
                let q = args[0].d.as_ref().unwrap().as_bytes().to_vec();
                if types::tsearch::tsquery::numnode(&q) == 0 {
                    return Ok(Some(args[0].clone()));
                }
                let rows = self.ts_subquery(args[1].d.as_ref().unwrap().as_bytes())?;
                if rows
                    .first()
                    .is_some_and(|r| r.len() != 2 || r.iter().any(|v| v.typ != TSQUERY))
                {
                    return Err(errors::error!(
                        errors::sqlstate::INVALID_PARAMETER_VALUE,
                        "ts_rewrite query must return two tsquery columns"
                    )
                    .into());
                }
                let pairs = rows.into_iter().map(|r| {
                    (
                        r[0].d.as_ref().map(|d| d.as_bytes().to_vec()),
                        r[1].d.as_ref().map(|d| d.as_bytes().to_vec()),
                    )
                });
                let out = types::tsearch::tsquery::tsquery_rewrite_rows(&q, pairs)?;
                Ok(Some(V {
                    typ: TSQUERY,
                    typmod: -1,
                    d: Some(Datum::from_bytes(out)),
                }))
            }
            _ => Ok(None),
        }
    }

    /// Text search set-returning functions.
    #[allow(clippy::type_complexity)]
    fn ts_srf(
        &self,
        f: &FuncCall,
        row: &Row,
        params: &[V],
    ) -> R<Option<(Vec<String>, Vec<u32>, Vec<Vec<V>>)>> {
        let name = f.funcname.last().unwrap().as_str();
        if !["unnest", "ts_parse", "ts_token_type", "ts_debug", "ts_stat"].contains(&name) {
            return Ok(None);
        }
        let args = self.eval_args(name, f, row, params)?;
        if name == "unnest" && args.first().map(|a| a.typ) != Some(TSVECTOR) {
            return Ok(None);
        }
        let (p, args) = self.resolve_and_coerce(name, args, f.func_variadic)?;
        let src = self.cat.procs[p].src.clone();
        let t = |b: &[u8]| V {
            typ: TEXT,
            typmod: -1,
            d: Some(Datum::from_bytes(b.to_vec())),
        };
        let cols = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        if args.iter().any(|a| a.d.is_none()) {
            return Ok(Some((vec!["x".into()], vec![TEXT], vec![])));
        }
        let d = |i: usize| args[i].d.clone().unwrap();
        let check_parser = |i: usize| -> R<()> {
            let a = &args[i];
            let ok = if a.typ == 26 {
                d(i).as_oid() == 3722
            } else {
                let n = qualified_name(&String::from_utf8_lossy(d(i).as_bytes()));
                n == "default" || n == "pg_catalog.default"
            };
            if ok {
                Ok(())
            } else {
                skip("text search parser")
            }
        };
        Ok(Some(match src.as_str() {
            "tsvector_unnest" => {
                let rows = types::tsearch::tsvector::unnest(d(0).as_bytes())
                    .map(|(w, pos, wt)| {
                        let (p, q) = match (pos, wt) {
                            (Some(p), Some(w)) => {
                                let (a, b) = types::tsearch::tsvector::unnest_arrays(&p, &w);
                                (
                                    V {
                                        typ: 1005,
                                        typmod: -1,
                                        d: Some(a),
                                    },
                                    V {
                                        typ: 1009,
                                        typmod: -1,
                                        d: Some(b),
                                    },
                                )
                            }
                            _ => (V::null(1005), V::null(1009)),
                        };
                        vec![t(&w), p, q]
                    })
                    .collect();
                (
                    cols(&["lexeme", "positions", "weights"]),
                    vec![TEXT, 1005, 1009],
                    rows,
                )
            }
            "ts_parse_byname" | "ts_parse_byid" => {
                check_parser(0)?;
                let rows = types::tsearch::wparser::parse(d(1).as_bytes(), Default::default())
                    .into_iter()
                    .map(|(ty, tok)| vec![int4(ty), t(tok)])
                    .collect();
                (cols(&["tokid", "token"]), vec![23, TEXT], rows)
            }
            "ts_token_type_byname" | "ts_token_type_byid" => {
                check_parser(0)?;
                let rows = types::tsearch::wparser::token_types()
                    .map(|(i, a, ds)| vec![int4(i), t(a.as_bytes()), t(ds.as_bytes())])
                    .collect();
                (
                    cols(&["tokid", "alias", "description"]),
                    vec![23, TEXT, TEXT],
                    rows,
                )
            }
            "ts_stat1" | "ts_stat2" => {
                let rows = self.ts_subquery(d(0).as_bytes())?;
                let mut st = types::tsearch::tsvector::TsStat::new(
                    (args.len() > 1)
                        .then(|| d(1))
                        .as_ref()
                        .map(|x| x.as_bytes()),
                );
                for r in rows {
                    if let Some(x) = &r[0].d {
                        st.accum(x.as_bytes());
                    }
                }
                let rows = st
                    .rows()
                    .map(|(w, nd, ne)| vec![t(w), int4(nd), int4(ne)])
                    .collect();
                (cols(&["word", "ndoc", "nentry"]), vec![TEXT, 23, 23], rows)
            }
            _ => {
                // ts_debug: a SQL function in stock
                let (cfg_oid, text) = if args.len() == 2 {
                    (d(0).as_oid(), d(1))
                } else {
                    (self.ts_default_config()?, d(0))
                };
                let cfg = self.ts.config(cfg_oid)?;
                let name_of = |oid: u32| self.ts_name(REGDICTIONARY, oid);
                let rows = types::tsearch::config::ts_debug(&cfg, text.as_bytes(), &name_of)?
                    .into_iter()
                    .map(|(alias, descr, tok, dicts, dict, lex)| {
                        let e = types::array::Elem {
                            typ: REGDICTIONARY,
                            len: 4,
                            byval: true,
                            align: b'i',
                            delim: b',',
                        };
                        let oids: Vec<Option<Datum>> = dicts
                            .iter()
                            .map(|n| Some(Datum::from_oid(self.ts.data.dict_oid(n).unwrap_or(0))))
                            .collect();
                        let da = types::array::Array::from_items(REGDICTIONARY, oids).encode(&e);
                        vec![
                            t(alias.as_bytes()),
                            t(descr.as_bytes()),
                            t(&tok),
                            V {
                                typ: 3770,
                                typmod: -1,
                                d: Some(da),
                            },
                            match dict {
                                Some(n) => V {
                                    typ: REGDICTIONARY,
                                    typmod: -1,
                                    d: Some(Datum::from_oid(
                                        self.ts.data.dict_oid(&n).unwrap_or(0),
                                    )),
                                },
                                None => V::null(REGDICTIONARY),
                            },
                            match lex {
                                Some(l) => Self::text_array(l),
                                None => V::null(1009),
                            },
                        ]
                    })
                    .collect();
                (
                    cols(&[
                        "alias",
                        "description",
                        "token",
                        "dictionaries",
                        "dictionary",
                        "lexemes",
                    ]),
                    vec![TEXT, TEXT, TEXT, 3770, REGDICTIONARY, 1009],
                    rows,
                )
            }
        }))
    }

    fn ts_verify(&self, tmpl: u32, opts: &[TsDefElem]) -> R<()> {
        let Some(t) = self.ts.data.templates.iter().find(|t| t.oid == tmpl) else {
            return skip("template");
        };
        if let Some(init) = &t.init {
            let lookup = |n: &str| -> types::Result<std::sync::Arc<Dictionary>> {
                let oid = self.ts.data.dict_oid(n).ok_or_else(|| {
                    errors::error!(
                        errors::sqlstate::UNDEFINED_OBJECT,
                        "text search dictionary \"%s\" does not exist",
                        n
                    )
                })?;
                self.ts.dictionary(oid)
            };
            let env = DictEnv {
                tsearch_data: self.ts.tsearch_data.clone(),
                lookup_dict: &lookup,
            };
            Dictionary::init(init, opts, &env, None)?;
        }
        Ok(())
    }

    fn ts_next_oid(&self) -> u32 {
        let d = self.ts.data.dicts.iter().map(|x| x.oid);
        let c = self.ts.data.configs.iter().map(|x| x.oid);
        d.chain(c).max().unwrap_or(30000).max(30000) + 1
    }

    /// CREATE/ALTER/DROP TEXT SEARCH ... (tsearchcmds.c).
    fn ts_ddl(&mut self, stmt: &Stmt) -> R<Option<Res>> {
        match stmt {
            Stmt::Define(d) if d.kind == ObjectType::TsDictionary => {
                let name = d.defnames.last().unwrap().clone();
                let mut tmpl = None;
                let mut opts = vec![];
                for e in &d.definition {
                    let e = ts_defelem(e)?;
                    if e.name == "template" {
                        let n = qualified_name(&e.get_string()?);
                        let t = self
                            .ts
                            .data
                            .templates
                            .iter()
                            .find(|t| t.name == n)
                            .map(|t| t.oid);
                        tmpl = Some(t.map_or_else(
                            || {
                                Err(errors::error!(
                                    errors::sqlstate::UNDEFINED_OBJECT,
                                    "text search template \"%s\" does not exist",
                                    n
                                ))
                            },
                            Ok,
                        )?);
                    } else {
                        opts.push(e);
                    }
                }
                let Some(tmpl) = tmpl else {
                    return Err(errors::error!(
                        errors::sqlstate::INVALID_OBJECT_DEFINITION,
                        "text search template is required"
                    )
                    .into());
                };
                self.ts_verify(tmpl, &opts)?;
                let oid = self.ts_next_oid();
                let options = if opts.is_empty() {
                    None
                } else {
                    Some(types::tsearch::dict::serialize_deflist(&opts)?)
                };
                self.ts.data.dicts.push(DictRow {
                    oid,
                    name,
                    schema: "public".into(),
                    template: tmpl,
                    options,
                });
                self.ts.invalidate();
                Ok(Some(Res::Nothing))
            }
            Stmt::Define(d) if d.kind == ObjectType::TsConfiguration => {
                let name = d.defnames.last().unwrap().clone();
                let oid = self.ts_next_oid();
                let mut maps = vec![];
                for e in &d.definition {
                    let e = ts_defelem(e)?;
                    match e.name.as_str() {
                        "copy" => {
                            let src = self.ts_config_oid(&qualified_name(&e.get_string()?))?;
                            maps = self
                                .ts
                                .data
                                .maps
                                .iter()
                                .filter(|m| m.cfg == src)
                                .map(|m| MapRow { cfg: oid, ..*m })
                                .collect();
                        }
                        "parser" => {}
                        _ => return skip("ts config option"),
                    }
                }
                self.ts.data.configs.push(ConfigRow {
                    oid,
                    name,
                    schema: "public".into(),
                    parser: 3722,
                });
                self.ts.data.maps.extend(maps);
                Ok(Some(Res::Nothing))
            }
            Stmt::AlterTSDictionary(a) => {
                let oid = self.ts_dict_oid(&names_str(&a.dictname))?;
                let row = self
                    .ts
                    .data
                    .dicts
                    .iter()
                    .find(|d| d.oid == oid)
                    .unwrap()
                    .clone();
                let mut opts = match &row.options {
                    Some(o) => types::tsearch::dict::deserialize_deflist(o.as_bytes())?,
                    None => vec![],
                };
                for e in &a.options {
                    let e = ts_defelem(e)?;
                    opts.retain(|o| o.name != e.name);
                    if e.arg.is_some() {
                        opts.push(e);
                    }
                }
                self.ts_verify(row.template, &opts)?;
                let options = if opts.is_empty() {
                    None
                } else {
                    Some(types::tsearch::dict::serialize_deflist(&opts)?)
                };
                self.ts
                    .data
                    .dicts
                    .iter_mut()
                    .find(|d| d.oid == oid)
                    .unwrap()
                    .options = options;
                self.ts.invalidate();
                Ok(Some(Res::Nothing))
            }
            Stmt::AlterTSConfiguration(a) => {
                use AlterTSConfigType::*;
                let cfg = self.ts_config_oid(&names_str(&a.cfgname))?;
                // getTokenTypes
                let mut tokens: Vec<(i32, String)> = vec![];
                for t in &a.tokentype {
                    if tokens.iter().any(|x| &x.1 == t) {
                        continue;
                    }
                    let Some(i) = types::tsearch::wparser::TOK_ALIAS
                        .iter()
                        .position(|x| x == t)
                        .filter(|&i| i > 0)
                    else {
                        return Err(errors::error!(
                            errors::sqlstate::INVALID_PARAMETER_VALUE,
                            "token type \"%s\" does not exist",
                            t.clone()
                        )
                        .into());
                    };
                    tokens.push((i as i32, t.clone()));
                }
                if a.kind == DropMapping {
                    for (num, tname) in &tokens {
                        let before = self.ts.data.maps.len();
                        self.ts
                            .data
                            .maps
                            .retain(|m| !(m.cfg == cfg && m.tokentype == *num));
                        if before == self.ts.data.maps.len() && !a.missing_ok {
                            return Err(errors::error!(
                                errors::sqlstate::UNDEFINED_OBJECT,
                                "mapping for token type \"%s\" does not exist",
                                tname.clone()
                            )
                            .into());
                        }
                    }
                    return Ok(Some(Res::Nothing));
                }
                if a.override_ {
                    for (num, _) in &tokens {
                        self.ts
                            .data
                            .maps
                            .retain(|m| !(m.cfg == cfg && m.tokentype == *num));
                    }
                }
                let dicts = a
                    .dicts
                    .iter()
                    .map(|n| self.ts_dict_oid(&names_str(n)))
                    .collect::<R<Vec<_>>>()?;
                if a.replace {
                    let (old, new) = (dicts[0], dicts[1]);
                    for m in self.ts.data.maps.iter_mut() {
                        if m.cfg == cfg
                            && (tokens.is_empty() || tokens.iter().any(|t| t.0 == m.tokentype))
                            && m.dict == old
                        {
                            m.dict = new;
                        }
                    }
                } else {
                    for (num, _) in &tokens {
                        for (j, &dict) in dicts.iter().enumerate() {
                            self.ts.data.maps.push(MapRow {
                                cfg,
                                tokentype: *num,
                                seqno: j as i32 + 1,
                                dict,
                            });
                        }
                    }
                }
                Ok(Some(Res::Nothing))
            }
            Stmt::Drop(d)
                if matches!(
                    d.remove_type,
                    ObjectType::TsConfiguration | ObjectType::TsDictionary
                ) =>
            {
                Ok(Some(Res::Nothing))
            }
            _ => Ok(None),
        }
    }
}

/// The text search files.
#[test]
fn tsearch_expected() {
    if DictEnv::find_stock_dir().is_none() {
        eprintln!("skipping: stock tsearch_data (build/pg-install) not found");
        return;
    }
    let mut failures = vec![];
    for name in ["tstypes", "tsearch", "tsdicts"] {
        failures.extend(run_file_after(name, false, &["test_setup"]).failures);
    }
    if std::env::var("SHOW_FAILS").is_ok() {
        for f in &failures {
            eprintln!("{f}");
        }
        return;
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
