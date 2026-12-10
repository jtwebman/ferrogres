//! Randomized differential test of json/jsonb (and jsonpath) against the
//! shared stock 19.0 server: random JSON documents (deep nesting, unicode
//! and escapes, numbers at the edges, duplicate keys, random whitespace)
//! and mangled ones through json/jsonb input (text or error with
//! DETAIL/CONTEXT), `jsonb_send` bytes, the on-disk jsonb bytes (read back
//! through pageinspect from a `storage plain` table in database
//! `ferro_json`), and the operators/functions with random arguments.
//!
//! Skips quietly when the stock server is not running. `JSON_DIFF_N` sets
//! the rounds (default 60), `JSON_DIFF_SEED` the seed, `SHOW_CASES=1`
//! prints every case.

use difftest::client::{Client, Config};
use types::*;
use wire::BackendMessage as B;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn chance(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
}

const KEYS: &[&str] = &[
    "a",
    "b",
    "c",
    "aa",
    "ab",
    "key",
    "",
    "ä",
    "日本",
    "x y",
    "\\\"q\\\"",
    "1",
    "-1",
    "0",
];

fn ws(r: &mut Rng) -> &'static str {
    match r.below(10) {
        0 => " ",
        1 => "\n",
        2 => "  \t",
        3 => "\r\n ",
        _ => "",
    }
}

fn number(r: &mut Rng) -> String {
    match r.below(14) {
        0 => "0".into(),
        1 => "-0".into(),
        2 => format!("{}", r.below(100)),
        3 => format!("-{}", r.below(100000)),
        4 => format!("{}.{}", r.below(1000), r.below(1000)),
        5 => format!("{}e{}", r.below(10), r.below(40) as i64 - 20),
        6 => format!("{}E+{}", r.below(10), r.below(30)),
        7 => format!("1.{}e-{}", r.below(100), r.below(400)),
        8 => "123456789012345678901234567890.123456789".into(),
        9 => format!("0.{:0>20}", r.below(1000)),
        10 => "1e1000".into(),
        11 => format!("{}", r.next() as i64),
        12 => "0.0000".into(),
        _ => format!("{}.0", r.below(10)),
    }
}

fn string(r: &mut Rng) -> String {
    let mut s = String::from("\"");
    for _ in 0..r.below(6) {
        s.push_str(match r.below(18) {
            0 => "\\n",
            1 => "\\\"",
            2 => "\\\\",
            3 => "\\/",
            4 => "\\u00e9",
            5 => "\\ud83d\\ude00",
            6 => "é",
            7 => "日",
            8 => "\\t",
            9 => "\\u001f",
            10 => "\\b\\f\\r",
            11 => " ",
            12 => "\\u0041",
            _ => ["a", "b", "z", "Q", "0", "-"][r.below(6) as usize],
        });
    }
    s.push('"');
    s
}

fn doc(r: &mut Rng, depth: u32) -> String {
    let k = if depth > 5 { r.below(4) } else { r.below(7) };
    match k {
        0 => number(r),
        1 => string(r),
        2 => r.pick(&["true", "false", "null"]).to_string(),
        3 if depth > 5 => r.pick(&["[]", "{}", "1"]).to_string(),
        3 | 4 => {
            // wide arrays cross JB_OFFSET_STRIDE (32)
            let n = if depth < 2 && r.chance(6) {
                30 + r.below(50)
            } else {
                r.below(5)
            };
            let items: Vec<String> = (0..n)
                .map(|_| format!("{}{}{}", ws(r), doc(r, depth + 1), ws(r)))
                .collect();
            format!("[{}]", items.join(","))
        }
        _ => {
            let wide = depth < 2 && r.chance(6);
            let n = if wide { 20 + r.below(30) } else { r.below(5) };
            let items: Vec<String> = (0..n)
                .map(|_| {
                    let key = if wide {
                        format!("\"k{}\"", r.below(60))
                    } else if r.chance(5) {
                        string(r)
                    } else {
                        format!("\"{}\"", r.pick(KEYS))
                    };
                    format!(
                        "{}{}{}:{}{}{}",
                        ws(r),
                        key,
                        ws(r),
                        ws(r),
                        doc(r, depth + 1),
                        ws(r)
                    )
                })
                .collect();
            format!("{{{}}}", items.join(","))
        }
    }
}

/// A document, sometimes broken.
fn maybe_broken(r: &mut Rng) -> String {
    let d = doc(r, 0);
    if !r.chance(4) {
        return d;
    }
    let mut b: Vec<char> = d.chars().collect();
    let i = r.below(b.len() as u64 + 1) as usize;
    match r.below(10) {
        0 if i < b.len() => {
            b.remove(i);
        }
        1 => b.insert(
            i,
            r.pick(&["{", "}", "[", "]", ",", ":", "\""])
                .chars()
                .next()
                .unwrap(),
        ),
        2 => b.insert(i, 'x'),
        3 => b.extend("\\ud83d\"".chars()),
        4 => {
            return format!(
                "\"\\u{}\"",
                r.pick(&["0000", "d800", "dc00x", "12", "zzzz", "d83d\\u0041"])
            );
        }
        5 => return format!("{d} {}", r.pick(&["x", "1", "[", "tru"])),
        6 => b.insert(i, '\u{1}'),
        7 => return format!("{}{d}", "[".repeat(r.below(3) as usize + 1)),
        8 => {
            return r
                .pick(&[
                    "",
                    " ",
                    "-",
                    "01",
                    "1.",
                    ".5",
                    "1e",
                    "+1",
                    "nul",
                    "truefalse",
                    "\"\\x\"",
                    "\"\\u00\"",
                    "\"abc",
                ])
                .to_string();
        }
        _ => b.insert(i, '\n'),
    }
    b.into_iter().collect()
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// A connection to database `ferro_json` of the stock server (created,
/// with pageinspect, if missing).
fn stock() -> Option<Client> {
    let dirs = ["../../../../../build/sock", "../../build/sock"];
    dirs.iter().find_map(|d| {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(d);
        let cfg = |db: &str| Config {
            host: std::fs::canonicalize(&dir)
                .ok()
                .and_then(|p| p.to_str().map(String::from))
                .unwrap_or_default(),
            port: 54320,
            user: "postgres".into(),
            dbname: db.into(),
            params: vec![],
            timeout: Some(std::time::Duration::from_secs(60)),
        };
        if let Ok(c) = Client::connect(&cfg("ferro_json")) {
            return Some(c);
        }
        let mut c = Client::connect(&cfg("postgres")).ok()?;
        query(&mut c, "create database ferro_json");
        Client::connect(&cfg("ferro_json")).ok()
    })
}

/// Rows as `a|b` lines, `NULL` for nulls; or `ERROR <code>: msg | detail
/// | hint | context`.
fn query(c: &mut Client, sql: &str) -> String {
    let o = c.run(sql, None, false, false);
    assert!(o.lost.is_none(), "lost connection on {sql}: {:?}", o.lost);
    let mut rows = vec![];
    for m in o.msgs {
        match m {
            B::DataRow(cols) => {
                let cols: Vec<String> = cols
                    .into_iter()
                    .map(|c| c.map_or("NULL".into(), |v| String::from_utf8(v).unwrap()))
                    .collect();
                rows.push(cols.join("|"));
            }
            B::ErrorResponse(f) => {
                let get = |k: u8| {
                    f.iter()
                        .find(|x| x.0 == k)
                        .map(|x| String::from_utf8_lossy(&x.1).into_owned())
                };
                return format!(
                    "ERROR {}: {} | {:?} | {:?} | {:?}",
                    get(b'C').unwrap(),
                    get(b'M').unwrap(),
                    get(b'D'),
                    get(b'H'),
                    get(b'W')
                );
            }
            _ => {}
        }
    }
    rows.join("\n")
}

fn ours_err(e: &PgError) -> String {
    format!(
        "ERROR {}: {} | {:?} | {:?} | {:?}",
        e.code.as_str(),
        e.message.render(),
        e.detail.as_ref().map(|m| m.render()),
        e.hint.as_ref().map(|m| m.render()),
        e.context.as_ref().map(|m| m.render())
    )
}

#[derive(Clone, Copy, PartialEq)]
enum T {
    Jsonb,
    Json,
    Text,
    Int4,
    Int8,
    Bool,
    TextArr,
}

impl T {
    fn sql(self) -> &'static str {
        match self {
            T::Jsonb => "jsonb",
            T::Json => "json",
            T::Text => "text",
            T::Int4 => "int4",
            T::Int8 => "int8",
            T::Bool => "bool",
            T::TextArr => "text[]",
        }
    }
}

fn input(t: T, s: &str) -> Result<Datum> {
    let typ = match t {
        T::Jsonb => typoid::JSONB,
        T::Json => typoid::JSON,
        T::Text => return Ok(Datum::from_bytes(s.as_bytes().to_vec())),
        T::Int4 => typoid::INT4,
        T::Int8 => typoid::INT8,
        T::Bool => typoid::BOOL,
        T::TextArr => {
            let e = types::array::Elem {
                typ: typoid::TEXT,
                len: -1,
                byval: false,
                align: b'i',
                delim: b',',
            };
            return types::array::array_in(s, &e, &mut |x| {
                Ok(Datum::from_bytes(x.as_bytes().to_vec()))
            });
        }
    };
    (type_io(typ).unwrap().input)(s, -1)
}

fn output(t: T, d: &Datum) -> String {
    match t {
        T::Jsonb => jsonb::jsonb_out(d.as_bytes()),
        T::Json | T::Text => String::from_utf8_lossy(d.as_bytes()).into_owned(),
        T::Int4 => d.as_i32().to_string(),
        T::Int8 => d.as_i64().to_string(),
        T::Bool => if d.as_bool() { "t" } else { "f" }.into(),
        T::TextArr => unreachable!(),
    }
}

/// (sql with {0}.., prosrc, argument types, result type)
type Op = (&'static str, &'static str, &'static [T], T);
const OPS: &[Op] = &[
    (
        "{0} -> {1}",
        "jsonb_object_field",
        &[T::Jsonb, T::Text],
        T::Jsonb,
    ),
    (
        "{0} ->> {1}",
        "jsonb_object_field_text",
        &[T::Jsonb, T::Text],
        T::Text,
    ),
    (
        "{0} -> {1}",
        "jsonb_array_element",
        &[T::Jsonb, T::Int4],
        T::Jsonb,
    ),
    (
        "{0} ->> {1}",
        "jsonb_array_element_text",
        &[T::Jsonb, T::Int4],
        T::Text,
    ),
    (
        "{0} #> {1}",
        "jsonb_extract_path",
        &[T::Jsonb, T::TextArr],
        T::Jsonb,
    ),
    (
        "{0} #>> {1}",
        "jsonb_extract_path_text",
        &[T::Jsonb, T::TextArr],
        T::Text,
    ),
    (
        "{0} -> {1}",
        "json_object_field",
        &[T::Json, T::Text],
        T::Json,
    ),
    (
        "{0} ->> {1}",
        "json_object_field_text",
        &[T::Json, T::Text],
        T::Text,
    ),
    (
        "{0} -> {1}",
        "json_array_element",
        &[T::Json, T::Int4],
        T::Json,
    ),
    (
        "{0} ->> {1}",
        "json_array_element_text",
        &[T::Json, T::Int4],
        T::Text,
    ),
    (
        "{0} #> {1}",
        "json_extract_path",
        &[T::Json, T::TextArr],
        T::Json,
    ),
    (
        "{0} #>> {1}",
        "json_extract_path_text",
        &[T::Json, T::TextArr],
        T::Text,
    ),
    (
        "{0} @> {1}",
        "jsonb_contains",
        &[T::Jsonb, T::Jsonb],
        T::Bool,
    ),
    (
        "{0} <@ {1}",
        "jsonb_contained",
        &[T::Jsonb, T::Jsonb],
        T::Bool,
    ),
    ("{0} ? {1}", "jsonb_exists", &[T::Jsonb, T::Text], T::Bool),
    (
        "{0} ?| {1}",
        "jsonb_exists_any",
        &[T::Jsonb, T::TextArr],
        T::Bool,
    ),
    (
        "{0} ?& {1}",
        "jsonb_exists_all",
        &[T::Jsonb, T::TextArr],
        T::Bool,
    ),
    (
        "{0} || {1}",
        "jsonb_concat",
        &[T::Jsonb, T::Jsonb],
        T::Jsonb,
    ),
    ("{0} - {1}", "jsonb_delete", &[T::Jsonb, T::Text], T::Jsonb),
    (
        "{0} - {1}",
        "jsonb_delete_idx",
        &[T::Jsonb, T::Int4],
        T::Jsonb,
    ),
    (
        "{0} - {1}",
        "jsonb_delete_array",
        &[T::Jsonb, T::TextArr],
        T::Jsonb,
    ),
    (
        "{0} #- {1}",
        "jsonb_delete_path",
        &[T::Jsonb, T::TextArr],
        T::Jsonb,
    ),
    (
        "jsonb_set({0}, {1}, {2}, {3})",
        "jsonb_set",
        &[T::Jsonb, T::TextArr, T::Jsonb, T::Bool],
        T::Jsonb,
    ),
    (
        "jsonb_insert({0}, {1}, {2}, {3})",
        "jsonb_insert",
        &[T::Jsonb, T::TextArr, T::Jsonb, T::Bool],
        T::Jsonb,
    ),
    (
        "jsonb_cmp({0}, {1})",
        "jsonb_cmp",
        &[T::Jsonb, T::Jsonb],
        T::Int4,
    ),
    ("{0} = {1}", "jsonb_eq", &[T::Jsonb, T::Jsonb], T::Bool),
    ("{0} < {1}", "jsonb_lt", &[T::Jsonb, T::Jsonb], T::Bool),
    ("jsonb_hash({0})", "jsonb_hash", &[T::Jsonb], T::Int4),
    (
        "jsonb_hash_extended({0}, {1})",
        "jsonb_hash_extended",
        &[T::Jsonb, T::Int8],
        T::Int8,
    ),
    ("jsonb_pretty({0})", "jsonb_pretty", &[T::Jsonb], T::Text),
    (
        "jsonb_strip_nulls({0}, {1})",
        "jsonb_strip_nulls",
        &[T::Jsonb, T::Bool],
        T::Jsonb,
    ),
    (
        "json_strip_nulls({0}, {1})",
        "json_strip_nulls",
        &[T::Json, T::Bool],
        T::Json,
    ),
    ("jsonb_typeof({0})", "jsonb_typeof", &[T::Jsonb], T::Text),
    ("json_typeof({0})", "json_typeof", &[T::Json], T::Text),
    (
        "jsonb_array_length({0})",
        "jsonb_array_length",
        &[T::Jsonb],
        T::Int4,
    ),
    (
        "json_array_length({0})",
        "json_array_length",
        &[T::Json],
        T::Int4,
    ),
];

fn arg(r: &mut Rng, t: T, docs: &[String]) -> String {
    match t {
        T::Jsonb | T::Json => docs[r.below(docs.len() as u64) as usize].clone(),
        T::Text => r.pick(KEYS).replace("\\\"", "\""),
        T::Int4 => format!("{}", r.below(9) as i64 - 4),
        T::Int8 => r.pick(&["0", "1", "-1", "12345678901"]).into(),
        T::Bool => r.pick(&["true", "false"]).into(),
        T::TextArr => {
            let n = r.below(4);
            let els: Vec<String> = (0..n)
                .map(|_| {
                    r.pick(&[
                        "a", "b", "c", "aa", "0", "1", "-1", "2", "x", "-5", "NULL", "\"\"", "ä",
                    ])
                    .to_string()
                })
                .collect();
            format!("{{{}}}", els.join(","))
        }
    }
}

#[test]
fn random_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("skipping: stock server (database ferro_json) not running on port 54320");
        return;
    };
    let n: usize = std::env::var("JSON_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let seed = std::env::var("JSON_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x150e_d1ff_u64);
    let show = std::env::var("SHOW_CASES").is_ok();
    eprintln!("json diff seed {seed} (override with JSON_DIFF_SEED)");
    let mut r = Rng(seed | 1);
    let mut fails: Vec<String> = vec![];
    let mut checked = 0usize;
    let mut check = |sql: &str, stock: String, ours: String, fails: &mut Vec<String>| {
        checked += 1;
        if show {
            eprintln!("{sql}\n  stock: {stock}\n  ours:  {ours}");
        }
        if stock != ours && fails.len() < 60 {
            fails.push(format!("{sql}\n  stock: {stock}\n  ours:  {ours}"));
        }
    };
    query(&mut c, "create extension if not exists pageinspect");
    for _round in 0..n {
        // input/output
        let docs: Vec<String> = (0..20).map(|_| maybe_broken(&mut r)).collect();
        let mut good: Vec<String> = vec![];
        for d in &docs {
            for t in [T::Jsonb, T::Json] {
                let sql = format!("select {}::{}", quote(d), t.sql());
                let ours = match input(t, d) {
                    Ok(v) => {
                        if t == T::Jsonb {
                            good.push(d.clone());
                        }
                        output(t, &v)
                    }
                    Err(e) => ours_err(&e),
                };
                let st = query(&mut c, &sql);
                check(&sql, st, ours, &mut fails);
            }
        }
        // send bytes and on-disk bytes
        query(
            &mut c,
            "drop table if exists pg_temp.t; create temp table t(i int, j jsonb storage plain)",
        );
        let mut want = vec![];
        for (i, d) in good.iter().enumerate() {
            let v = input(T::Jsonb, d).unwrap();
            let sql = format!("select jsonb_send({}::jsonb)", quote(d));
            let hex: String = jsonb::jsonb_send(v.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            check(&sql, query(&mut c, &sql), format!("\\x{hex}"), &mut fails);
            if v.as_bytes().len() < 3000 {
                query(
                    &mut c,
                    &format!("insert into t values ({i}, {}::jsonb)", quote(d)),
                );
                want.push((i, v));
            }
        }
        let rows = query(
            &mut c,
            "select lp, encode(t_data, 'hex') from generate_series(0, (pg_relation_size('t') / 8192)::int - 1) b, \
             heap_page_items(get_raw_page('t', b)) order by b, lp",
        );
        assert!(!rows.starts_with("ERROR"), "{rows}");
        for (line, (i, v)) in rows.lines().zip(&want) {
            let hex = line.split('|').nth(1).unwrap_or("");
            let bytes: Vec<u8> = (0..hex.len() / 2)
                .map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap())
                .collect();
            // skip the int column (4 bytes), then the varlena header
            // (aligned to 4 for a 4-byte header)
            let rest = &bytes[4..];
            let data = if rest[0] & 1 == 1 {
                &rest[1..(rest[0] >> 1) as usize]
            } else {
                let len = u32::from_le_bytes(rest[..4].try_into().unwrap()) as usize >> 2;
                &rest[4..len]
            };
            let ours: String = v.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
            let theirs: String = data.iter().map(|b| format!("{b:02x}")).collect();
            check(
                &format!("on-disk bytes of {}", good[*i]),
                theirs,
                ours,
                &mut fails,
            );
        }
        // functions and operators
        let pool: Vec<String> = good.iter().take(8).cloned().collect();
        if pool.is_empty() {
            continue;
        }
        for _ in 0..40 {
            let (tmpl, prosrc, ats, rt) = OPS[r.below(OPS.len() as u64) as usize];
            let args: Vec<String> = ats.iter().map(|&t| arg(&mut r, t, &pool)).collect();
            let mut sql = String::new();
            let mut rest = tmpl;
            while let Some(p) = rest.find('{') {
                sql.push_str(&rest[..p]);
                let i = (rest.as_bytes()[p + 1] - b'0') as usize;
                sql.push_str(&format!("{}::{}", quote(&args[i]), ats[i].sql()));
                rest = &rest[p + 3..];
            }
            sql.push_str(rest);
            let sql = format!("select {sql}");
            let vals: Vec<Option<Datum>> = args
                .iter()
                .zip(ats.iter())
                .map(|(a, &t)| input(t, a).ok())
                .collect();
            let f = builtin_full(prosrc).unwrap_or_else(|| panic!("no builtin {prosrc}"));
            let ours = match f(&vals, &DateTimeConfig::default()) {
                Ok(Some(d)) => output(rt, &d),
                Ok(None) => "NULL".into(),
                Err(e) => ours_err(&e),
            };
            check(&sql, query(&mut c, &sql), ours, &mut fails);
        }
    }
    eprintln!("json diff: {checked} cases, {} differ", fails.len());
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// Every jsonpath-looking literal of the upstream jsonpath test files:
/// text output or error, and on-disk bytes.
#[test]
fn jsonpath_io_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("skipping: stock server not running");
        return;
    };
    let mut lits: Vec<String> = vec![];
    for f in [
        "jsonpath",
        "jsonb_jsonpath",
        "jsonpath_encoding",
        "sqljson_queryfuncs",
    ] {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(format!("../../upstream/src/test/regress/sql/{f}.sql"));
        let b = std::fs::read(p).unwrap();
        let mut i = 0;
        while i < b.len() {
            if b[i] != b'\'' {
                i += 1;
                continue;
            }
            let mut j = i + 1;
            let mut s = vec![];
            while j < b.len() {
                if b[j] == b'\'' {
                    if b.get(j + 1) == Some(&b'\'') {
                        s.push(b'\'');
                        j += 2;
                        continue;
                    }
                    break;
                }
                s.push(b[j]);
                j += 1;
            }
            let s = String::from_utf8(s).unwrap_or_default();
            if s.contains('$') || s.contains('@') || s.starts_with("strict") || s.starts_with("lax")
            {
                lits.push(s);
            }
            i = j + 1;
        }
    }
    lits.sort();
    lits.dedup();
    query(
        &mut c,
        "drop table if exists pg_temp.tp; create temp table tp(p jsonpath storage plain)",
    );
    let mut fails = vec![];
    let mut good = vec![];
    for l in &lits {
        let sql = format!("select {}::jsonpath", quote(l));
        let ours = match (type_io(typoid::JSONPATH).unwrap().input)(l, -1) {
            Ok(d) => {
                good.push((l.clone(), d.clone()));
                jsonpath::jsonpath_out(d.as_bytes())
            }
            Err(e) => ours_err(&e),
        };
        let st = query(&mut c, &sql);
        if st != ours {
            fails.push(format!("{sql}\n  stock: {st}\n  ours:  {ours}"));
        }
    }
    for (l, _) in &good {
        query(
            &mut c,
            &format!("insert into tp values ({}::jsonpath)", quote(l)),
        );
    }
    let rows = query(
        &mut c,
        "select lp, encode(t_data, 'hex') from generate_series(0, (pg_relation_size('tp') / 8192)::int - 1) b, \
         heap_page_items(get_raw_page('tp', b)) order by b, lp",
    );
    for (line, (l, d)) in rows.lines().zip(&good) {
        let hex = line.split('|').nth(1).unwrap_or("");
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .map(|k| u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap())
            .collect();
        let data = if bytes[0] & 1 == 1 {
            &bytes[1..(bytes[0] >> 1) as usize]
        } else {
            let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize >> 2;
            &bytes[4..len]
        };
        if data != d.as_bytes() {
            fails.push(format!(
                "on-disk bytes of {l}\n  stock: {data:?}\n  ours:  {:?}",
                d.as_bytes()
            ));
        }
    }
    eprintln!(
        "jsonpath io: {} literals ({} valid), {} differ",
        lits.len(),
        good.len(),
        fails.len()
    );
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// A random jsonpath expression (valid most of the time).
fn path(r: &mut Rng, depth: u32) -> String {
    let key = |r: &mut Rng| -> String {
        match r.below(6) {
            0 => "*".into(),
            1 => "**".into(),
            2 => format!("**{{{} to {}}}", r.below(2), r.pick(&["1", "2", "last"])),
            3 => format!("\"{}\"", r.pick(KEYS).replace("\\\"", "\\\\\\\"")),
            _ => r.pick(&["a", "b", "c", "aa", "key", "x"]).to_string(),
        }
    };
    let mut p = match r.below(8) {
        0 => "@".to_string(),
        1 => r
            .pick(&["1", "-2.5", "\"s\"", "null", "true", "$v"])
            .to_string(),
        _ => "$".to_string(),
    };
    if depth > 0 && p == "@" {
        // fine inside filters only
    } else if p == "@" {
        p = "$".into();
    }
    for _ in 0..r.below(4) {
        match r.below(12) {
            0..=3 => p += &format!(".{}", key(r)),
            4 => p += "[*]",
            5 => {
                p += &format!(
                    "[{}]",
                    r.pick(&["0", "1", "-1", "last", "0 to 1", "1 to last", "0, 2", "$.a"])
                )
            }
            6 if depth < 2 => p += &format!(" ? ({})", pred(r, depth + 1)),
            7 => {
                p += &format!(
                    ".{}()",
                    r.pick(&[
                        "type", "size", "abs", "floor", "ceiling", "double", "keyvalue", "bigint",
                        "boolean", "integer", "number", "string", "lower", "upper", "initcap",
                        "datetime", "date", "decimal", "ltrim",
                    ])
                )
            }
            8 => {
                p += r.pick(&[
                    ".decimal(4,1)",
                    ".split_part(\"a\", 1)",
                    ".replace(\"a\",\"b\")",
                    ".datetime(\"yyyy-mm-dd\")",
                    ".time(2)",
                    ".timestamp_tz()",
                ])
            }
            _ => {}
        }
    }
    if depth == 0 && r.chance(4) {
        p = format!(
            "{} {} {}",
            p,
            r.pick(&["+", "-", "*", "/", "%"]),
            r.pick(&["1", "2", "$.a", "0"])
        );
    }
    if depth == 0 && r.chance(6) {
        p = format!("{} {}", r.pick(&["strict", "lax"]), p);
    }
    p
}

fn pred(r: &mut Rng, depth: u32) -> String {
    let e = |r: &mut Rng| -> String {
        let mut s = r
            .pick(&[
                "@", "@.a", "@.b", "@[*]", "@.size()", "@.type()", "$.a", "$v", "1", "\"x\"",
                "null", "true",
            ])
            .to_string();
        if r.chance(5) {
            s = format!("{s} + 1");
        }
        s
    };
    match r.below(8) {
        0 => format!("exists ({})", path(r, depth)),
        1 => format!(
            "{} && {}",
            pred(r, depth + 1).replace("&&", "||"),
            pred(r, depth + 2)
        ),
        2 => format!("!({})", pred(r, depth + 1)),
        3 => format!("{} starts with \"{}\"", e(r), r.pick(&["a", "", "x"])),
        4 => format!(
            "{} like_regex \"{}\"{}",
            e(r),
            r.pick(&["^a", "b+", "."]),
            r.pick(&["", " flag \"i\""])
        ),
        5 => format!("({}) is unknown", pred(r, depth + 1)),
        _ => format!(
            "{} {} {}",
            e(r),
            r.pick(&["==", "!=", "<", "<=", ">", ">="]),
            e(r)
        ),
    }
}

/// Random jsonpath queries over random documents: every `jsonb_path_*`
/// function, both silent modes, `_tz` forms, and `@?` / `@@`.
#[test]
fn jsonpath_exec_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("skipping: stock server not running");
        return;
    };
    let n: usize = std::env::var("JSON_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let seed = std::env::var("JSON_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x9a7b_c0de_u64);
    query(&mut c, "set timezone = 'GMT'; set datestyle = 'ISO, MDY'");
    let cfg = DateTimeConfig::default();
    let mut r = Rng(seed | 1);
    let show = std::env::var("SHOW_CASES").is_ok();
    let mut fails = vec![];
    let mut checked = 0;
    let extra = [
        "{\"a\": 1, \"b\": [1, 2, \"a\"], \"c\": {\"a\": \"2023-08-15\"}}",
        "[\"2017-03-10\", \"12:34:56\", \"2017-03-10 12:34:56+05\", \"x\", 3.7]",
        "{\"a\": [{\"a\": \"abc\"}, {\"b\": \" xyz \"}], \"key\": \"12:00\"}",
    ];
    for _ in 0..n {
        let mut docs: Vec<String> = (0..6).map(|_| doc(&mut r, 1)).collect();
        docs.extend(extra.iter().map(|s| s.to_string()));
        for _ in 0..40 {
            let d = docs[r.below(docs.len() as u64) as usize].clone();
            let p = path(&mut r, 0);
            let vars = if r.chance(20) {
                "[]"
            } else {
                r.pick(&[
                    "{}",
                    "{\"v\": 2}",
                    "{\"v\": \"a\"}",
                    "{\"v\": [1, {\"a\": 1}]}",
                ])
            };
            let silent = r.chance(2);
            let tz = r.chance(4);
            let (f, src) = match r.below(6) {
                0 => ("jsonb_path_query_array", "jsonb_path_query_array"),
                1 => ("jsonb_path_exists", "jsonb_path_exists"),
                2 => ("jsonb_path_match", "jsonb_path_match"),
                3 => ("jsonb_path_query_first", "jsonb_path_query_first"),
                4 => ("@?", "jsonb_path_exists_opr"),
                _ => ("@@", "jsonb_path_match_opr"),
            };
            let tzs = if tz && !f.starts_with('@') { "_tz" } else { "" };
            let sql = if f.starts_with('@') {
                format!("select {}::jsonb {f} {}::jsonpath", quote(&d), quote(&p))
            } else {
                format!(
                    "select {f}{tzs}({}::jsonb, {}::jsonpath, {}, {silent})",
                    quote(&d),
                    quote(&p),
                    quote(vars)
                )
            };
            let jp = match (type_io(typoid::JSONPATH).unwrap().input)(&p, -1) {
                Ok(v) => v,
                Err(e) => {
                    let st = query(&mut c, &sql);
                    let ours = ours_err(&e);
                    checked += 1;
                    if st != ours {
                        fails.push(format!("{sql}\n  stock: {st}\n  ours:  {ours}"));
                    }
                    continue;
                }
            };
            let jb = input(T::Jsonb, &d).unwrap();
            let mut args = vec![Some(jb), Some(jp)];
            if !f.starts_with('@') {
                args.push(Some(input(T::Jsonb, vars).unwrap()));
                args.push(Some(Datum::from_bool(silent)));
            }
            let name = format!("{src}{tzs}");
            let func = builtin_full(&name).unwrap_or_else(|| panic!("no {name}"));
            let rt = if f.contains("exists") || f.contains("match") || f.starts_with('@') {
                T::Bool
            } else {
                T::Jsonb
            };
            let ours = match func(&args, &cfg) {
                Ok(Some(d)) => output(rt, &d),
                Ok(None) => "NULL".into(),
                Err(e) => ours_err(&e),
            };
            let st = query(&mut c, &sql);
            checked += 1;
            if show {
                eprintln!("{sql}\n  stock: {st}\n  ours:  {ours}");
            }
            if st != ours && fails.len() < 50 {
                fails.push(format!("{sql}\n  stock: {st}\n  ours:  {ours}"));
            }
        }
    }
    eprintln!("jsonpath exec: {checked} cases, {} differ", fails.len());
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}

/// The set-returning json functions and the "any"-argument constructors
/// (`to_json[b]`, `json[b]_build_*`, `json[b]_object`) with random
/// arguments of built-in types.
#[test]
fn srfs_and_constructors_against_stock() {
    use types::json::{self, BuiltinHooks};
    use types::jsonb::funcs as jf;
    let Some(mut c) = stock() else {
        eprintln!("skipping: stock server not running");
        return;
    };
    query(
        &mut c,
        "set timezone = 'GMT'; set datestyle = 'ISO, MDY'; set extra_float_digits = 1",
    );
    let n: usize = std::env::var("JSON_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let mut r = Rng(0x5eed_5eed | 1);
    let cfg = DateTimeConfig::default();
    let h = BuiltinHooks {
        cfg: &cfg,
        out: OutputConfig::default(),
    };
    let mut fails = vec![];
    let mut checked = 0;
    let mut check = |sql: String, ours: String, c: &mut Client, fails: &mut Vec<String>| {
        checked += 1;
        let st = query(c, &sql);
        if st != ours && fails.len() < 50 {
            fails.push(format!("{sql}\n  stock: {st}\n  ours:  {ours}"));
        }
    };
    let rows = |v: Result<Vec<String>>| match v {
        Ok(v) => v.join("\n"),
        Err(e) => ours_err(&e),
    };
    let nul = |s: &Option<String>| s.clone().unwrap_or_else(|| "NULL".into());
    // (sql type, oid, literal generator)
    let scalar = |r: &mut Rng| -> (&'static str, Oid, String) {
        match r.below(11) {
            0 => (
                "int4",
                typoid::INT4,
                format!("{}", r.below(2000) as i64 - 1000),
            ),
            1 => (
                "text",
                typoid::TEXT,
                r.pick(&["a", "", "x\"y", "é\n", "\\t"]).into(),
            ),
            2 => (
                "numeric",
                typoid::NUMERIC,
                r.pick(&["1.50", "-0", "NaN", "1e20", "Infinity"]).into(),
            ),
            3 => ("bool", typoid::BOOL, r.pick(&["true", "false"]).into()),
            4 => (
                "float8",
                typoid::FLOAT8,
                r.pick(&["1.5", "-0", "1e300", "NaN", "-Infinity", "0.1"])
                    .into(),
            ),
            5 => (
                "date",
                typoid::DATE,
                r.pick(&["2020-02-29", "infinity", "0001-01-01 BC"]).into(),
            ),
            6 => (
                "timestamp",
                typoid::TIMESTAMP,
                r.pick(&["2020-02-29 12:34:56.5", "-infinity"]).into(),
            ),
            7 => (
                "timestamptz",
                typoid::TIMESTAMPTZ,
                r.pick(&["2020-02-29 12:34:56+05:30", "1999-12-31 23:59:59.999999-08"])
                    .into(),
            ),
            8 => (
                "jsonb",
                typoid::JSONB,
                r.pick(&["{\"a\": [1, 2]}", "\"s\"", "null", "[]"]).into(),
            ),
            9 => (
                "json",
                typoid::JSON,
                r.pick(&["{ \"a\" : 1 }", " [1,2] ", "\"s\""]).into(),
            ),
            _ => (
                "int4[]",
                1007,
                r.pick(&["{1,2,3}", "{{1,2},{3,4}}", "{}", "{NULL,1}"])
                    .into(),
            ),
        }
    };
    let val = |t: Oid, lit: &str| -> Datum {
        if t == 1007 {
            let e = types::json::builtin_elem(typoid::INT4).unwrap();
            return types::array::array_in(lit, &e, &mut |x| {
                (type_io(typoid::INT4).unwrap().input)(x, -1)
            })
            .unwrap();
        }
        type_io(t).unwrap().input_with(lit, -1, &cfg).unwrap()
    };
    for _ in 0..n {
        let d = doc(&mut r, 1);
        let jb = input(T::Jsonb, &d).unwrap();
        let jv = types::jsonb::from_datum(&jb).unwrap();
        let q = quote(&d);
        // SRFs
        check(
            format!("select key, value from jsonb_each({q}::jsonb)"),
            rows(jf::each(&jv, "jsonb_each").map(|v| {
                v.iter()
                    .map(|(k, v)| format!("{k}|{}", types::jsonb::to_string(v)))
                    .collect()
            })),
            &mut c,
            &mut fails,
        );
        check(
            format!("select * from jsonb_each_text({q}::jsonb)"),
            rows(
                jf::each_text(&jv)
                    .map(|v| v.iter().map(|(k, v)| format!("{k}|{}", nul(v))).collect()),
            ),
            &mut c,
            &mut fails,
        );
        check(
            format!("select * from jsonb_array_elements_text({q}::jsonb)"),
            rows(jf::array_elements_text(&jv).map(|v| v.iter().map(nul).collect())),
            &mut c,
            &mut fails,
        );
        check(
            format!("select * from jsonb_object_keys({q}::jsonb)"),
            rows(jf::object_keys(&jv)),
            &mut c,
            &mut fails,
        );
        check(
            format!("select key, value from json_each({q}::json)"),
            rows(
                json::funcs::each(&d, false)
                    .map(|v| v.iter().map(|(k, v)| format!("{k}|{}", nul(v))).collect()),
            ),
            &mut c,
            &mut fails,
        );
        check(
            format!("select * from json_each_text({q}::json)"),
            rows(
                json::funcs::each(&d, true)
                    .map(|v| v.iter().map(|(k, v)| format!("{k}|{}", nul(v))).collect()),
            ),
            &mut c,
            &mut fails,
        );
        check(
            format!("select * from json_array_elements({q}::json)"),
            rows(json::funcs::array_elements(&d, false).map(|v| v.iter().map(nul).collect())),
            &mut c,
            &mut fails,
        );
        check(
            format!("select * from json_array_elements_text({q}::json)"),
            rows(json::funcs::array_elements(&d, true).map(|v| v.iter().map(nul).collect())),
            &mut c,
            &mut fails,
        );
        check(
            format!("select * from json_object_keys({q}::json)"),
            rows(json::funcs::object_keys(&d)),
            &mut c,
            &mut fails,
        );
        // constructors
        let k = r.below(5) as usize;
        let args: Vec<(&str, Oid, String, bool)> = (0..k)
            .map(|_| {
                let (t, o, l) = scalar(&mut r);
                (t, o, l, r.chance(8))
            })
            .collect();
        let sqlargs: Vec<String> = args
            .iter()
            .map(|(t, _, l, null)| {
                if *null {
                    format!("null::{t}")
                } else {
                    format!("{}::{t}", quote(l))
                }
            })
            .collect();
        let any: Vec<json::AnyArg> = args
            .iter()
            .map(|(_, o, l, null)| (*o, (!*null).then(|| val(*o, l))))
            .collect();
        let j = |r: Result<String>| r.unwrap_or_else(|e| ours_err(&e));
        let jb2 = |r: Result<types::jsonb::Jv>| match r {
            Ok(v) => types::jsonb::to_string(&v),
            Err(e) => ours_err(&e),
        };
        if k == 0 {
            continue;
        }
        let one = &any[0];
        check(
            format!("select to_json({})", sqlargs[0]),
            match &one.1 {
                None => "NULL".into(),
                Some(d) => j(json::to_json(d, one.0, &h)),
            },
            &mut c,
            &mut fails,
        );
        check(
            format!("select to_jsonb({})", sqlargs[0]),
            match &one.1 {
                None => "NULL".into(),
                Some(d) => jb2(json::to_jsonb(d, one.0, &h)),
            },
            &mut c,
            &mut fails,
        );
        let list = sqlargs.join(", ");
        check(
            format!("select json_build_array({list})"),
            j(json::json_build_array(&any, false, &h)),
            &mut c,
            &mut fails,
        );
        check(
            format!("select jsonb_build_array({list})"),
            jb2(json::jsonb_build_array(&any, false, &h)),
            &mut c,
            &mut fails,
        );
        check(
            format!("select json_build_object({list})"),
            j(json::json_build_object(&any, false, false, &h)),
            &mut c,
            &mut fails,
        );
        check(
            format!("select jsonb_build_object({list})"),
            jb2(json::jsonb_build_object(&any, false, false, &h)),
            &mut c,
            &mut fails,
        );
    }
    eprintln!(
        "json srfs/constructors: {checked} cases, {} differ",
        fails.len()
    );
    assert!(fails.is_empty(), "{}", fails.join("\n"));
}
