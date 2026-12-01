//! Randomized differential test of range and multirange types
//! (rangetypes.c, multirangetypes.c) against the shared stock 19.0 server,
//! for int4range, int8range and daterange (canonicalized) and tsrange (not):
//! text input of random and mangled literals, every operator and function on
//! random pairs (with `pg_column_size`, which checks the stored size), and
//! multiranges built from random members. Compares output text, or SQLSTATE
//! and message on error.
//!
//! Skips quietly when the stock server (`scripts/stock-server.sh start`) is
//! not running. `RANGE_DIFF_N` sets the rounds (default 60),
//! `RANGE_DIFF_SEED` the seed.

use difftest::client::{Client, Config};
use types::array::elem_ops;
use types::multirange as mr;
use types::range::{self as rg, Canonical, Range, RangeInfo};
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

/// One value, `NULL`, or `ERROR <sqlstate>: <message>`.
fn query(c: &mut Client, sql: &str) -> String {
    let o = c.run(sql, None, false, false);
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
                return format!("ERROR {}: {}", get(b'C').unwrap(), get(b'M').unwrap());
            }
            _ => {}
        }
    }
    out.unwrap_or_default()
}

fn err(e: PgError) -> String {
    format!("ERROR {}: {}", e.code.as_str(), e.message.render())
}

/// A built-in range type under test.
struct Kind {
    name: &'static str,
    multi: &'static str,
    typid: Oid,
    multiid: Oid,
    sub: Oid,
    canonical: Canonical,
}

const KINDS: [Kind; 4] = [
    Kind {
        name: "int4range",
        multi: "int4multirange",
        typid: 3904,
        multiid: 4451,
        sub: 23,
        canonical: Canonical::Int4,
    },
    Kind {
        name: "int8range",
        multi: "int8multirange",
        typid: 3926,
        multiid: 4536,
        sub: 20,
        canonical: Canonical::Int8,
    },
    Kind {
        name: "daterange",
        multi: "datemultirange",
        typid: 3912,
        multiid: 4535,
        sub: 1082,
        canonical: Canonical::Date,
    },
    Kind {
        name: "tsrange",
        multi: "tsmultirange",
        typid: 3908,
        multiid: 4533,
        sub: 1114,
        canonical: Canonical::None,
    },
];

fn bound(r: &mut Rng, k: &Kind) -> String {
    let v = r.below(12) as i64 - 2;
    match k.sub {
        23 | 20 => v.to_string(),
        1082 => format!("2020-01-{:02}", 1 + v.rem_euclid(12)),
        _ => format!("2020-01-01 {:02}:00:00", v.rem_euclid(12)),
    }
}

fn literal(r: &mut Rng, k: &Kind) -> String {
    match r.below(14) {
        0 => return "empty".into(),
        1 => return "(,)".into(),
        _ => {}
    }
    let l = if r.below(7) == 0 {
        String::new()
    } else {
        bound(r, k)
    };
    let u = if r.below(7) == 0 {
        String::new()
    } else {
        bound(r, k)
    };
    let lb = if r.below(2) == 0 { '[' } else { '(' };
    let ub = if r.below(2) == 0 { ']' } else { ')' };
    format!("{lb}{l},{u}{ub}")
}

fn mangle(r: &mut Rng, s: &str) -> String {
    let mut b: Vec<char> = s.chars().collect();
    match r.below(5) {
        0 if !b.is_empty() => {
            b.remove(r.below(b.len() as u64) as usize);
        }
        1 => b.insert(r.below(b.len() as u64 + 1) as usize, ','),
        2 => b.insert(r.below(b.len() as u64 + 1) as usize, ' '),
        3 => b.push('x'),
        _ => b.insert(
            r.below(b.len() as u64 + 1) as usize,
            ")]\"\\"[r.below(4) as usize..][..1].chars().next().unwrap(),
        ),
    }
    b.into_iter().collect()
}

fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

type CmpFn = Box<dyn Fn(&Datum, &Datum) -> Result<i32>>;
type HashBox = Box<dyn Fn(&Datum) -> Result<u32>>;

/// Our side: a range value from text, as bytes with its decoded form.
struct Ctx<'a> {
    k: &'a Kind,
    cmp: CmpFn,
    hash: HashBox,
}

impl<'a> Ctx<'a> {
    fn new(k: &'a Kind) -> Ctx<'a> {
        let ops = elem_ops(k.sub).unwrap();
        let (c, h) = (ops.cmp, ops.hash.unwrap());
        Ctx {
            k,
            cmp: Box::new(move |a, b| c(&[a.clone(), b.clone()]).map(|d| d.as_i32())),
            hash: Box::new(move |a| h(std::slice::from_ref(a)).map(|d| d.as_i32() as u32)),
        }
    }
    fn info(&self) -> RangeInfo<'_> {
        RangeInfo {
            typid: self.k.typid,
            elem: elem_ops(self.k.sub).unwrap().elem,
            storage: b'p',
            cmp: &*self.cmp,
            canonical: self.k.canonical,
            hash: Some(&*self.hash),
        }
    }
    fn io(&self) -> TypeIo {
        type_io(self.k.sub).unwrap()
    }
}

fn input(io: &TypeIo, s: &str) -> Result<Datum> {
    io.input_with(s, -1, &DateTimeConfig::default())
}

fn output(io: &TypeIo, d: &Datum) -> String {
    io.output_with(d, &OutputConfig::default(), &DateTimeConfig::default())
}

fn show_range(cx: &Ctx, d: &Datum) -> String {
    let io = cx.io();
    rg::range_out(d.as_bytes(), &cx.info(), &mut |v| Ok(output(&io, v))).unwrap()
}

fn show_multi(cx: &Ctx, ranges: &[Range]) -> String {
    let i = cx.info();
    let d = mr::encode(cx.k.multiid, &i, ranges);
    let io = cx.io();
    mr::multirange_out(d.as_bytes(), &i, &mut |v| {
        rg::range_out(v.as_bytes(), &i, &mut |e| Ok(output(&io, e)))
    })
    .unwrap()
}

fn tf(b: bool) -> String {
    if b { "t" } else { "f" }.into()
}

fn run(cx: &Ctx, a: &str, b: &str, op: &str) -> String {
    let i = cx.info();
    let io = cx.io();
    let rd = |s: &str| -> Result<Range> {
        let d = rg::range_in(s, &i, &mut |t| input(&io, t))?;
        Range::decode(d.as_bytes(), &i)
    };
    let (x, y) = match (rd(a), rd(b)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(e), _) | (_, Err(e)) => return err(e),
    };
    let r: Result<String> = (|| {
        Ok(match op {
            "=" => tf(rg::range_eq(&i, &x, &y)?),
            "<>" => tf(!rg::range_eq(&i, &x, &y)?),
            "<" => tf(rg::range_cmp(&i, &x, &y)? < 0),
            "<=" => tf(rg::range_cmp(&i, &x, &y)? <= 0),
            ">" => tf(rg::range_cmp(&i, &x, &y)? > 0),
            ">=" => tf(rg::range_cmp(&i, &x, &y)? >= 0),
            "&&" => tf(rg::range_overlaps(&i, &x, &y)?),
            "@>" => tf(rg::range_contains(&i, &x, &y)?),
            "<@" => tf(rg::range_contains(&i, &y, &x)?),
            "<<" => tf(rg::range_before(&i, &x, &y)?),
            ">>" => tf(rg::range_after(&i, &x, &y)?),
            "&<" => tf(rg::range_overleft(&i, &x, &y)?),
            "&>" => tf(rg::range_overright(&i, &x, &y)?),
            "-|-" => tf(rg::range_adjacent(&i, &x, &y)?),
            "+" => show_range(cx, &rg::range_union(&i, &x, &y, true)?.encode(&i)),
            "*" => show_range(cx, &rg::range_intersect(&i, &x, &y)?.encode(&i)),
            "-" => show_range(cx, &rg::range_minus(&i, &x, &y)?.encode(&i)),
            "merge" => show_range(cx, &rg::range_union(&i, &x, &y, false)?.encode(&i)),
            _ => unreachable!(),
        })
    })();
    r.unwrap_or_else(err)
}

fn run_multi(cx: &Ctx, a: &[String], b: &[String], op: &str) -> String {
    let i = cx.info();
    let io = cx.io();
    let build = |v: &[String]| -> Result<Vec<Range>> {
        let mut all = Vec::new();
        for s in v {
            let d = rg::range_in(s, &i, &mut |t| input(&io, t))?;
            all.push(Range::decode(d.as_bytes(), &i)?);
        }
        let d = mr::make_multirange(cx.k.multiid, &i, all)?;
        mr::decode(d.as_bytes(), &i)
    };
    let (x, y) = match (build(a), build(b)) {
        (Ok(x), Ok(y)) => (x, y),
        (Err(e), _) | (_, Err(e)) => return err(e),
    };
    let r: Result<String> = (|| {
        Ok(match op {
            "=" => tf(mr::multirange_eq(&i, &x, &y)?),
            "<" => tf(mr::multirange_cmp(&i, &x, &y)? < 0),
            "&&" => tf(mr::overlaps_mr(&i, &x, &y)?),
            "@>" => tf(mr::contains_mr(&i, &x, &y)?),
            "<<" => tf(mr::mr_before(&i, &x, &y)?),
            ">>" => tf(mr::mr_after(&i, &x, &y)?),
            "&<" => tf(mr::mr_overleft(&i, &x, &y)?),
            "&>" => tf(mr::mr_overright(&i, &x, &y)?),
            "-|-" => tf(mr::mr_adjacent(&i, &x, &y)?),
            "+" => {
                let all = [x.clone(), y.clone()].concat();
                show_multi(cx, &mr::canonicalize(&i, all)?)
            }
            "*" => show_multi(cx, &mr::canonicalize(&i, mr::mr_intersect(&i, &x, &y)?)?),
            "-" => {
                let r = if x.is_empty() || y.is_empty() {
                    x.clone()
                } else {
                    mr::mr_minus(&i, &x, &y)?
                };
                show_multi(cx, &mr::canonicalize(&i, r)?)
            }
            _ => unreachable!(),
        })
    })();
    r.unwrap_or_else(err)
}

#[test]
fn random_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("skipping: stock server not running on port 54320");
        return;
    };
    let n: u64 = std::env::var("RANGE_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let seed = std::env::var("RANGE_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x72a9_e5ed_u64);
    let mut r = Rng(seed | 1);
    let mut fails = Vec::new();
    let mut checked = 0;
    for k in &KINDS {
        let cx = Ctx::new(k);
        for _ in 0..n {
            // text input, stored size, accessors
            let mut l = literal(&mut r, k);
            if r.below(4) == 0 {
                l = mangle(&mut r, &l);
            }
            let theirs = query(&mut c, &format!("select {}::{}", lit(&l), k.name));
            let io = cx.io();
            let i = cx.info();
            let mine = match rg::range_in(&l, &i, &mut |t| input(&io, t)) {
                Ok(d) => show_range(&cx, &d),
                Err(e) => err(e),
            };
            checked += 1;
            if mine != theirs {
                fails.push(format!(
                    "{} {l}\n  stock: {theirs}\n  ours:  {mine}",
                    k.name
                ));
            }
            if let Ok(d) = rg::range_in(&l, &i, &mut |t| input(&io, t)) {
                let theirs = query(
                    &mut c,
                    &format!("select pg_column_size({}::{})", lit(&l), k.name),
                );
                let mine = (d.as_bytes().len() + 4).to_string();
                checked += 1;
                if mine != theirs {
                    fails.push(format!(
                        "size {} {l}\n  stock: {theirs}\n  ours:  {mine}",
                        k.name
                    ));
                }
            }
            // binary operators on random pairs
            let a = literal(&mut r, k);
            let b = literal(&mut r, k);
            for op in [
                "=", "<>", "<", "<=", ">", ">=", "&&", "@>", "<@", "<<", ">>", "&<", "&>", "-|-",
                "+", "*", "-", "merge",
            ] {
                let sql = if op == "merge" {
                    format!(
                        "select range_merge({}::{t}, {}::{t})",
                        lit(&a),
                        lit(&b),
                        t = k.name
                    )
                } else {
                    format!("select {}::{t} {op} {}::{t}", lit(&a), lit(&b), t = k.name)
                };
                let theirs = query(&mut c, &sql);
                let mine = run(&cx, &a, &b, op);
                checked += 1;
                if mine != theirs {
                    fails.push(format!("{sql}\n  stock: {theirs}\n  ours:  {mine}"));
                }
            }
            // multiranges of 0-4 random members
            let mk =
                |r: &mut Rng| -> Vec<String> { (0..r.below(5)).map(|_| literal(r, k)).collect() };
            let (ma, mb) = (mk(&mut r), mk(&mut r));
            let mlit = |m: &[String]| -> String {
                format!(
                    "{}({})",
                    k.multi,
                    m.iter()
                        .map(|s| format!("{}::{}", lit(s), k.name))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            for op in [
                "=", "<", "&&", "@>", "<<", ">>", "&<", "&>", "-|-", "+", "*", "-",
            ] {
                let sql = format!("select {} {op} {}", mlit(&ma), mlit(&mb));
                let theirs = query(&mut c, &sql);
                let mine = run_multi(&cx, &ma, &mb, op);
                checked += 1;
                if mine != theirs {
                    fails.push(format!("{sql}\n  stock: {theirs}\n  ours:  {mine}"));
                }
            }
            let sql = format!("select pg_column_size({})", mlit(&ma));
            let theirs = query(&mut c, &sql);
            let mine = {
                let i = cx.info();
                let io = cx.io();
                let all: Result<Vec<Range>> = ma
                    .iter()
                    .map(|s| {
                        let d = rg::range_in(s, &i, &mut |t| input(&io, t))?;
                        Range::decode(d.as_bytes(), &i)
                    })
                    .collect();
                match all.and_then(|v| mr::make_multirange(k.multiid, &i, v)) {
                    Ok(d) => (d.as_bytes().len() + 4).to_string(),
                    Err(e) => err(e),
                }
            };
            checked += 1;
            if mine != theirs {
                fails.push(format!("{sql}\n  stock: {theirs}\n  ours:  {mine}"));
            }
        }
    }
    assert!(
        fails.is_empty(),
        "{} of {checked} differ:\n{}",
        fails.len(),
        fails
            .iter()
            .take(15)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
