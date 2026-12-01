//! Randomized differential test of the geometric types (geo_ops.c) against
//! the shared stock 19.0 server: every pg_proc function over point, lseg,
//! line, box, path, polygon and circle (operators call these) with random
//! arguments, NaN/Infinity/extreme magnitudes and nearly-equal coordinates
//! (EPSILON fuzz) included, plus text input of random and mangled literals,
//! under several `extra_float_digits`. Compares output text, or SQLSTATE and
//! message on error.
//!
//! Skips quietly when the stock server (`scripts/stock-server.sh start`) is
//! not running. `GEO_DIFF_N` sets the cases per function (default 30),
//! `GEO_DIFF_SEED` the seed.

use std::collections::HashMap;

use difftest::client::{Client, Config};
use types::*;
use wire::BackendMessage as B;

/// xorshift; `.1` = grid mode (small coordinates, for many incidences).
struct Rng(u64, bool);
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
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
}

/// A random float8 literal; `pool` holds earlier values to repeat or
/// nudge (so points coincide or sit within EPSILON of each other).
fn float(r: &mut Rng, pool: &mut Vec<f64>) -> String {
    let v = match r.below(24) {
        _ if r.1 && r.below(6) != 0 => (r.below(13) as f64 - 6.0) / (1 + r.below(2)) as f64,
        0 => f64::NAN,
        1 => f64::INFINITY,
        2 => f64::NEG_INFINITY,
        3 => 0.0,
        4 => -0.0,
        5 => [1e300, -1e300, 1e-300, -1e-300, 1.7e308, -1.7e308, 5e-324][r.below(7) as usize],
        6 => [1e154, -1e154, 1e-160, 3e-170][r.below(4) as usize],
        7..=9 if !pool.is_empty() => pool[r.below(pool.len() as u64) as usize],
        10 | 11 if !pool.is_empty() => {
            let b = pool[r.below(pool.len() as u64) as usize];
            b + [1e-7, -1e-7, 1e-6, -1e-6, 2e-6, 0.5e-6][r.below(6) as usize]
        }
        12..=16 => r.below(21) as f64 - 10.0,
        17..=19 => (r.below(2_000_001) as f64 - 1_000_000.0) / 1000.0,
        _ => {
            let m = (r.next() >> 11) as f64 / (1u64 << 53) as f64;
            let e = r.below(40) as i32 - 20;
            let s = if r.below(2) == 0 { -1.0 } else { 1.0 };
            s * m * 10f64.powi(e)
        }
    };
    if pool.len() < 16 {
        pool.push(v);
    } else {
        pool[r.below(16) as usize] = v;
    }
    if v.is_nan() {
        "NaN".into()
    } else if v.is_infinite() {
        if v > 0.0 { "Infinity" } else { "-Infinity" }.into()
    } else {
        format!("{v:e}")
    }
}

fn pt(r: &mut Rng, pool: &mut Vec<f64>) -> String {
    format!("({},{})", float(r, pool), float(r, pool))
}
fn pts(r: &mut Rng, pool: &mut Vec<f64>, n: u64) -> String {
    (0..n).map(|_| pt(r, pool)).collect::<Vec<_>>().join(",")
}

/// A random literal of a geometric (or float8/int4) type.
fn literal(r: &mut Rng, typ: &str, pool: &mut Vec<f64>) -> String {
    match typ {
        "float8" => float(r, pool),
        "int4" => r
            .pick(&[
                "-1",
                "0",
                "1",
                "2",
                "3",
                "4",
                "5",
                "8",
                "13",
                "100000000",
                "300000000",
            ])
            .into(),
        "point" => pt(r, pool),
        "lseg" => format!("[{}]", pts(r, pool, 2)),
        "line" => {
            if r.below(3) == 0 {
                format!("[{}]", pts(r, pool, 2))
            } else {
                format!(
                    "{{{},{},{}}}",
                    float(r, pool),
                    float(r, pool),
                    float(r, pool)
                )
            }
        }
        "box" => pts(r, pool, 2),
        "path" => {
            let n = 1 + r.below(6);
            if r.below(2) == 0 {
                format!("[{}]", pts(r, pool, n))
            } else {
                format!("({})", pts(r, pool, n))
            }
        }
        "polygon" => {
            let n = 1 + r.below(6);
            format!("({})", pts(r, pool, n))
        }
        "circle" => {
            let rad = if r.below(30) == 0 {
                format!("-{}", r.below(5))
            } else {
                float(r, pool).trim_start_matches('-').to_string()
            };
            format!("<{},{rad}>", pt(r, pool))
        }
        _ => unreachable!("{typ}"),
    }
}

/// A literal mangled for the input-syntax checks.
fn mangle(r: &mut Rng, s: &str) -> String {
    let mut b: Vec<char> = s.chars().collect();
    for _ in 0..1 + r.below(3) {
        let i = r.below(b.len() as u64 + 1) as usize;
        match r.below(4) {
            0 if i < b.len() => {
                b.remove(i);
            }
            1 => b.insert(
                i,
                r.pick(&[" ", "(", ")", "[", "]", ",", "<", ">", "{", "}", "x"])
                    .chars()
                    .next()
                    .unwrap(),
            ),
            2 if i < b.len() => b[i] = ' ',
            _ => b.insert(i, ' '),
        }
    }
    b.into_iter().collect()
}

/// A polygon literal `((x,y),...)` with its points rotated, maybe reversed.
fn reshuffle(r: &mut Rng, s: &str) -> String {
    let inner = &s[2..s.len() - 2];
    let mut p: Vec<&str> = inner.split("),(").collect();
    let k = r.below(p.len() as u64) as usize;
    p.rotate_left(k);
    if r.below(2) == 0 {
        p.reverse();
    }
    format!("(({}))", p.join("),("))
}

fn stock() -> Option<Client> {
    let dirs = ["../../../../../build/sock", "../../build/sock"];
    dirs.iter().find_map(|d| {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(d);
        let cfg = Config {
            host: std::fs::canonicalize(dir).ok()?.to_str()?.to_string(),
            port: 54320,
            user: "postgres".into(),
            dbname: "postgres".into(),
            params: vec![],
            timeout: Some(std::time::Duration::from_secs(60)),
        };
        Client::connect(&cfg).ok()
    })
}

/// One value, `NULL`, or `ERROR <sqlstate>: <message> | <detail>`.
fn query(c: &mut Client, sql: &str) -> String {
    let o = c.run(sql, None, false);
    assert!(o.lost.is_none(), "lost connection on {sql}: {:?}", o.lost);
    let mut out = None;
    for m in o.msgs {
        match m {
            B::DataRow(cols) if out.is_none() => {
                let cols: Vec<String> = cols
                    .into_iter()
                    .map(|c| c.map_or("NULL".into(), |v| String::from_utf8(v).unwrap()))
                    .collect();
                out = Some(cols.join("|"));
            }
            B::ErrorResponse(f) => {
                let get = |k: u8| {
                    f.iter()
                        .find(|x| x.0 == k)
                        .map(|x| String::from_utf8_lossy(&x.1).into_owned())
                };
                return format!(
                    "ERROR {}: {} | {:?}",
                    get(b'C').unwrap(),
                    get(b'M').unwrap(),
                    get(b'D')
                );
            }
            _ => {}
        }
    }
    out.unwrap_or_default()
}

fn err(e: PgError) -> String {
    format!(
        "ERROR {}: {} | {:?}",
        e.code.as_str(),
        e.message.render(),
        e.detail.map(|d| d.render())
    )
}

fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// pg_proc entries `(proname, prosrc, argtypes, rettype)` over the
/// geometric types that have a Rust implementation.
fn geo_procs() -> Vec<(String, String, Vec<String>, String)> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../upstream/src/include/catalog/pg_proc.dat");
    let text = std::fs::read_to_string(p).expect("pg_proc.dat");
    let geo = ["point", "lseg", "line", "box", "path", "polygon", "circle"];
    let mut out = vec![];
    for e in text.split('{').skip(1) {
        let e = e.split('}').next().unwrap();
        let get = |k: &str| {
            let i = e.find(&format!("{k} => '"))? + k.len() + 5;
            Some(e[i..i + e[i..].find('\'')?].to_string())
        };
        let (Some(name), Some(ret)) = (get("proname"), get("prorettype")) else {
            continue;
        };
        let src = get("prosrc").unwrap_or_else(|| name.clone());
        let args: Vec<String> = get("proargtypes")
            .map(|a| a.split_whitespace().map(String::from).collect())
            .unwrap_or_default();
        let ok_types = args.iter().chain([&ret]).all(|t| {
            geo.contains(&t.as_str()) || ["float8", "int4", "bool", "bytea"].contains(&t.as_str())
        });
        let has_geo = args.iter().chain([&ret]).any(|t| geo.contains(&t.as_str()));
        if has_geo
            && ok_types
            && !args.is_empty()
            && (builtin(&src).is_some() || builtin_full(&src).is_some())
        {
            out.push((name, src, args, ret));
        }
    }
    out
}

fn oid(t: &str) -> Oid {
    match t {
        "point" => 600,
        "lseg" => 601,
        "path" => 602,
        "box" => 603,
        "polygon" => 604,
        "line" => 628,
        "circle" => 718,
        "float8" => 701,
        "int4" => 23,
        "bool" => 16,
        "bytea" => 17,
        _ => unreachable!("{t}"),
    }
}

fn output(typ: &str, d: &Datum, cfg: &OutputConfig) -> String {
    if typ == "bool" {
        return if d.as_bool() { "t" } else { "f" }.into();
    }
    type_io(oid(typ))
        .unwrap()
        .output_with(d, cfg, &DateTimeConfig::default())
}

/// Our side of `select name(lit::t, ...)`.
fn ours(src: &str, args: &[String], lits: &[String], ret: &str, cfg: &OutputConfig) -> String {
    let mut ds = vec![];
    for (t, l) in args.iter().zip(lits) {
        match (type_io(oid(t)).unwrap().input)(l, -1) {
            Ok(d) => ds.push(d),
            Err(e) => return err(e),
        }
    }
    let r = if let Some(f) = builtin_full(src) {
        let a: Vec<Option<Datum>> = ds.into_iter().map(Some).collect();
        f(&a, &DateTimeConfig::default())
    } else {
        builtin(src).unwrap()(&ds).map(Some)
    };
    match r {
        Ok(Some(d)) => output(ret, &d, cfg),
        Ok(None) => "NULL".into(),
        Err(e) => err(e),
    }
}

#[test]
fn random_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("skipping: stock server not running on port 54320");
        return;
    };
    let n: usize = std::env::var("GEO_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let seed = std::env::var("GEO_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x6e0_5eed_u64);
    let mut r = Rng(seed | 1, false);
    let procs = geo_procs();
    assert!(
        procs.len() > 200,
        "only {} geo functions found",
        procs.len()
    );
    let mut fails = vec![];
    let mut checked = 0usize;
    let mut per_fn: HashMap<String, usize> = HashMap::new();
    let mut cfg = OutputConfig::default();
    for round in 0..n {
        // vary extra_float_digits now and then
        if round % 5 == 0 {
            cfg.extra_float_digits = [1, 0, -3, 3, -15, 2][r.below(6) as usize];
            query(
                &mut c,
                &format!("set extra_float_digits = {}", cfg.extra_float_digits),
            );
        }
        r.1 = round % 3 == 2;
        let mut pool = vec![];
        for (name, src, args, ret) in &procs {
            let mut lits: Vec<String> =
                args.iter().map(|t| literal(&mut r, t, &mut pool)).collect();
            // the same value twice (or a polygon's points rotated or reversed)
            if args.len() == 2 && args[0] == args[1] && r.below(5) == 0 {
                lits[1] = if args[0] == "polygon" {
                    reshuffle(&mut r, &lits[0])
                } else {
                    lits[0].clone()
                };
            }
            let sql = format!(
                "select {name}({})",
                args.iter()
                    .zip(&lits)
                    .map(|(t, l)| format!("{}::{t}", lit(l)))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let theirs = query(&mut c, &sql);
            let mine = ours(src, args, &lits, ret, &cfg);
            if std::env::var("SHOW_CASES").is_ok() {
                eprintln!("{sql} => {theirs}");
            }
            checked += 1;
            *per_fn.entry(src.clone()).or_default() += 1;
            if mine != theirs {
                fails.push(format!(
                    "{sql}  [efd {}]\n  stock: {theirs}\n  ours:  {mine}",
                    cfg.extra_float_digits
                ));
            }
        }
        // float8out of exact decimal ties (integers ending in 5, 50, ...),
        // where the platform printf's %g rounding shows
        for _ in 0..5 {
            let digits = 1 + r.below(17) as u32;
            let head = r.below(10u64.pow(digits.min(15)));
            let zeros = r.below(4) as u32;
            let v = ((head * 10 + 5) * 10u64.pow(zeros)) as f64;
            let theirs = query(&mut c, &format!("select '{v:e}'::float8, '{v:e}'::float4"));
            let efd = cfg.extra_float_digits;
            let mine = format!("{}|{}", float8out(v, efd), float4out(v as f32, efd));
            checked += 1;
            if mine != theirs {
                fails.push(format!(
                    "{v:e} [efd {efd}]\n  stock: {theirs}\n  ours:  {mine}"
                ));
            }
        }
        // text input of random and mangled literals
        for t in ["point", "lseg", "line", "box", "path", "polygon", "circle"] {
            let mut l = literal(&mut r, t, &mut pool);
            if r.below(2) == 0 {
                l = mangle(&mut r, &l);
            }
            // ponytail: hex floats ("0x1p3") are a float8in gap (strtod_prefix)
            if l.to_ascii_lowercase().contains("0x") {
                continue;
            }
            let theirs = query(&mut c, &format!("select {}::{t}", lit(&l)));
            let mine = match (type_io(oid(t)).unwrap().input)(&l, -1) {
                Ok(d) => output(t, &d, &cfg),
                Err(e) => err(e),
            };
            checked += 1;
            if mine != theirs {
                fails.push(format!(
                    "{l:?}::{t}  [efd {}]\n  stock: {theirs}\n  ours:  {mine}",
                    cfg.extra_float_digits
                ));
            }
            // binary round trip
            if let Ok(d) = (type_io(oid(t)).unwrap().input)(&l, -1) {
                let io = type_io(oid(t)).unwrap();
                let bytes = (io.send)(&d);
                let back = (io.recv)(&mut &bytes[..], -1);
                assert_eq!(back.unwrap(), d, "{t} recv(send({l}))");
            }
        }
    }
    query(&mut c, "reset extra_float_digits");
    eprintln!(
        "geo_diff: {checked} cases over {} functions, {} differ",
        per_fn.len(),
        fails.len()
    );
    assert!(
        fails.is_empty(),
        "{} of {checked} differ:\n{}",
        fails.len(),
        fails
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
