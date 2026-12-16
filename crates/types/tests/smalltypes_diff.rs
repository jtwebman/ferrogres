//! Randomized differential test of the small scalar types (uuid, money,
//! bit/varbit, inet/cidr, macaddr/macaddr8, pg_lsn, xid/xid8/cid/oid8,
//! pg_snapshot) and hex float input against the shared stock 19.0 server:
//! every pg_proc function over these types that has a Rust implementation,
//! with random arguments; text input of random and mangled literals (with
//! typmods for bit/varbit); binary receive of stock's send bytes. Compares
//! output text, or SQLSTATE, message, detail and hint on error.
//!
//! uuidv4/uuidv7 are random: their structure (version and variant bits,
//! ordering, embedded timestamp) is checked instead.
//!
//! Skips quietly when the stock server (`scripts/stock-server.sh start`) is
//! not running. `SMALL_DIFF_N` sets the rounds (default 40),
//! `SMALL_DIFF_SEED` the seed.

use std::collections::HashMap;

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
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
    fn chance(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

const MINE: [&str; 15] = [
    "uuid",
    "money",
    "bit",
    "varbit",
    "inet",
    "cidr",
    "macaddr",
    "macaddr8",
    "pg_lsn",
    "xid",
    "xid8",
    "cid",
    "oid8",
    "pg_snapshot",
    "txid_snapshot",
];
const HELPERS: [&str; 11] = [
    "int2",
    "int4",
    "int8",
    "float4",
    "float8",
    "bool",
    "text",
    "bytea",
    "numeric",
    "oid",
    "timestamptz",
];

fn oid(t: &str) -> Oid {
    match t {
        "uuid" => 2950,
        "money" => 790,
        "bit" => 1560,
        "varbit" => 1562,
        "inet" => 869,
        "cidr" => 650,
        "macaddr" => 829,
        "macaddr8" => 774,
        "pg_lsn" => 3220,
        "xid" => 28,
        "xid8" => 5069,
        "cid" => 29,
        "oid8" => 6437,
        "pg_snapshot" => 5038,
        "txid_snapshot" => 2970,
        "int2" => 21,
        "int4" => 23,
        "int8" => 20,
        "float4" => 700,
        "float8" => 701,
        "bool" => 16,
        "text" => 25,
        "bytea" => 17,
        "numeric" => 1700,
        "oid" => 26,
        "timestamptz" => 1184,
        _ => unreachable!("{t}"),
    }
}

fn hex(r: &mut Rng, n: usize, upper: bool) -> String {
    (0..n)
        .map(|_| {
            let c = b"0123456789abcdef"[r.below(16) as usize] as char;
            if upper { c.to_ascii_uppercase() } else { c }
        })
        .collect()
}

fn bits(r: &mut Rng, n: usize) -> String {
    (0..n)
        .map(|_| if r.chance(2) { '1' } else { '0' })
        .collect()
}

fn int_lit(r: &mut Rng, max: u64) -> u64 {
    match r.below(6) {
        0 => r.below(10),
        1 => max - r.below(3),
        2 => r.below(1000),
        _ => r.next() % max.max(1),
    }
}

/// An IPv4 or IPv6 address, as 4 or 16 bytes (biased to zeros/0xff).
fn addr(r: &mut Rng, v6: bool) -> Vec<u8> {
    let n = if v6 { 16 } else { 4 };
    let mut a: Vec<u8> = (0..n)
        .map(|_| match r.below(5) {
            0 | 1 => 0,
            2 => 0xff,
            _ => r.below(256) as u8,
        })
        .collect();
    if v6 && r.chance(4) {
        // ::ffff:a.b.c.d or ::a.b.c.d
        a[..10].fill(0);
        let ff = if r.chance(2) { 0xff } else { 0 };
        a[10] = ff;
        a[11] = ff;
    }
    a
}

fn fmt_addr(r: &mut Rng, a: &[u8]) -> String {
    if a.len() == 4 {
        return format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3]);
    }
    let words: Vec<u16> = (0..8)
        .map(|i| (a[2 * i] as u16) << 8 | a[2 * i + 1] as u16)
        .collect();
    let upper = r.chance(4);
    let w = |x: u16| {
        if upper {
            format!("{x:X}")
        } else {
            format!("{x:x}")
        }
    };
    if r.chance(4) {
        // embedded IPv4 tail
        let head: Vec<String> = words[..6].iter().map(|&x| w(x)).collect();
        return format!("{}:{}.{}.{}.{}", head.join(":"), a[12], a[13], a[14], a[15]);
    }
    let strs: Vec<String> = words.iter().map(|&x| w(x)).collect();
    // compress the first run of zero words (maybe not the longest)
    if r.chance(3) {
        return strs.join(":");
    }
    let start = words.iter().position(|&x| x == 0);
    match start {
        Some(s) => {
            let len = words[s..].iter().take_while(|&&x| x == 0).count();
            format!("{}::{}", strs[..s].join(":"), strs[s + len..].join(":"))
        }
        None => strs.join(":"),
    }
}

fn mask(a: &mut [u8], bits: usize) {
    for (i, b) in a.iter_mut().enumerate() {
        let k = bits.saturating_sub(8 * i).min(8);
        *b &= (0xff00u16 >> k) as u8;
    }
}

fn literal(r: &mut Rng, t: &str, prev: Option<&str>) -> String {
    match t {
        "uuid" => {
            let mut b: Vec<u8> = (0..16).map(|_| r.below(256) as u8).collect();
            if r.chance(2) {
                b[6] = (b[6] & 0x0f) | [0x10, 0x40, 0x70, 0x50, 0x20][r.below(5) as usize];
                b[8] = (b[8] & 0x3f) | 0x80;
            }
            let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
            let h = if r.chance(4) {
                h.to_ascii_uppercase()
            } else {
                h
            };
            let s = match r.below(4) {
                0 => h,
                1 => {
                    // hyphen after random groups of 4
                    let mut s = String::new();
                    for (i, c) in h.chars().enumerate() {
                        if i > 0 && i % 4 == 0 && r.chance(2) {
                            s.push('-');
                        }
                        s.push(c);
                    }
                    s
                }
                _ => format!(
                    "{}-{}-{}-{}-{}",
                    &h[..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20],
                    &h[20..]
                ),
            };
            if r.chance(3) { format!("{{{s}}}") } else { s }
        }
        "money" => {
            let v: i64 = match r.below(5) {
                0 => r.below(1000) as i64 - 500,
                1 => (r.next() >> r.below(64)) as i64,
                2 => [i64::MAX, i64::MIN, i64::MIN + 1, i64::MAX - 1][r.below(4) as usize],
                _ => {
                    (r.below(100_000_000) as i64 - 50_000_000)
                        * [1, 100, 10_000][r.below(3) as usize]
                }
            };
            match r.below(6) {
                0 => cash::cash_out(v, &types::locale::Locale::default()),
                1 => format!("{}", v as f64 / 100.0),
                2 => format!(
                    "({})",
                    cash::cash_out(v.saturating_abs(), &types::locale::Locale::default())
                        .trim_start_matches('$')
                ),
                3 => format!("{}.{}", v / 100, r.below(100_000)),
                4 => format!("{}{}$", v / 100, r.pick(&["", "-", "+", " ", ")"])),
                _ => format!("{}{v}", r.pick(&["", "$", " $", "-", "+$", "$-"])),
            }
        }
        "bit" | "varbit" => {
            let n = match prev {
                Some(p) if r.below(3) != 0 => {
                    let d = types::varbit::bitlen(
                        &(type_io(oid(t)).unwrap().input)(p, -1)
                            .map(|d| d.as_bytes().to_vec())
                            .unwrap_or(vec![0; 4]),
                    );
                    d.max(0) as usize
                }
                _ => match r.below(4) {
                    0 => r.below(9) as usize,
                    1 => 8 * (1 + r.below(4)) as usize,
                    _ => r.below(70) as usize,
                },
            };
            if r.chance(5) && n % 4 == 0 {
                {
                    let (x, up) = (r.pick(&["x", "X"]), r.chance(2));
                    format!("{x}{}", hex(r, n / 4, up))
                }
            } else {
                format!("{}{}", r.pick(&["", "", "b", "B"]), bits(r, n))
            }
        }
        "inet" | "cidr" => {
            let v6 = r.chance(2);
            let mut a = addr(r, v6);
            let max = if v6 { 128 } else { 32 };
            let m = match r.below(6) {
                0 => max,
                1 => r.below(max as u64 + 2) as usize,
                _ => [0, 8, 16, 24, 25, 31, 64, 96, 120, 127][r.below(10) as usize].min(max),
            };
            if t == "cidr" && !r.chance(6) {
                mask(&mut a, m);
            }
            let s = fmt_addr(r, &a);
            if !v6 && t == "cidr" && r.chance(4) {
                // classful/short forms: "10", "192.168", "0x0a"
                let k = 1 + r.below(4) as usize;
                let short: Vec<String> = a[..k].iter().map(u8::to_string).collect();
                return if r.chance(3) {
                    {
                        let k = 1 + r.below(8) as usize;
                        format!("0x{}", hex(r, k, false))
                    }
                } else if r.chance(2) {
                    format!("{}/{}", short.join("."), r.below(33))
                } else {
                    short.join(".")
                };
            }
            if r.chance(4) && m == max {
                s
            } else {
                format!("{s}/{m}")
            }
        }
        "macaddr" | "macaddr8" => {
            let n = if t == "macaddr" || r.chance(3) { 6 } else { 8 };
            let b: Vec<String> = (0..n)
                .map(|_| {
                    let x = r.below(256);
                    if r.chance(4) {
                        format!("{x:02X}")
                    } else {
                        format!("{x:02x}")
                    }
                })
                .collect();
            let j = |sep: &str, every: usize| {
                b.chunks(every)
                    .map(|c| c.concat())
                    .collect::<Vec<_>>()
                    .join(sep)
            };
            let s = match r.below(7) {
                0 => j(":", 1),
                1 => j("-", 1),
                2 => j(":", 3),
                3 => j("-", 3),
                4 => j(".", 2),
                5 => j("-", 2),
                _ => j("", 1),
            };
            if r.chance(5) {
                format!(
                    "{}{s}{}",
                    r.pick(&[" ", "", "\t"]),
                    r.pick(&[" ", "", "  "])
                )
            } else {
                s
            }
        }
        "pg_lsn" => {
            let hi = int_lit(r, u32::MAX as u64);
            let lo = int_lit(r, u32::MAX as u64);
            if r.chance(3) {
                format!("{hi:x}/{lo:x}")
            } else {
                format!("{hi:X}/{lo:08X}")
            }
        }
        "xid" | "cid" | "xid8" | "oid8" => {
            let max = if t.ends_with('8') {
                u64::MAX
            } else {
                u32::MAX as u64
            };
            let v = int_lit(r, max);
            match r.below(8) {
                0 => format!("0x{v:x}"),
                1 => format!("0{v:o}"),
                2 => format!("-{}", v % 1000),
                3 => format!(" {v} "),
                4 => format!("{v}{}", r.below(10)),
                _ => v.to_string(),
            }
        }
        "pg_snapshot" | "txid_snapshot" => {
            let big = r.chance(3);
            let xmin = if big { r.next() >> 1 } else { 1 + r.below(50) };
            let xmax = xmin + r.below(30);
            let mut xip: Vec<u64> = (0..r.below(6))
                .map(|_| xmin + r.below(xmax - xmin + 2))
                .collect();
            if !r.chance(6) {
                xip.sort();
            }
            let xs: Vec<String> = xip.iter().map(u64::to_string).collect();
            format!("{xmin}:{xmax}:{}", xs.join(","))
        }
        "int2" => r
            .pick(&["0", "1", "-1", "2", "15", "-32768", "32767", "100"])
            .into(),
        "int4" => match r.below(4) {
            0 => r
                .pick(&[
                    "-2147483648",
                    "2147483647",
                    "-1",
                    "0",
                    "2147483646",
                    "-2147483647",
                ])
                .into(),
            _ => (r.below(80) as i64 - 20).to_string(),
        },
        "int8" => match r.below(4) {
            0 => r
                .pick(&[
                    "-9223372036854775808",
                    "9223372036854775807",
                    "-1",
                    "0",
                    "4294967296",
                    "-4294967296",
                    "281474976710656",
                ])
                .into(),
            1 => ((r.next() >> r.below(64)) as i64).to_string(),
            _ => (r.below(600) as i64 - 300).to_string(),
        },
        "float4" | "float8" => match r.below(8) {
            0 => r
                .pick(&[
                    "NaN",
                    "Infinity",
                    "-Infinity",
                    "0",
                    "-0",
                    "1e300",
                    "-1e-300",
                    "9.3e18",
                ])
                .into(),
            1 => format!("{}", r.below(1000) as f64 / 8.0 - 60.0),
            _ => format!(
                "{:e}",
                (r.next() >> 11) as f64 / (1u64 << 53) as f64
                    * 10f64.powi(r.below(30) as i32 - 10)
                    * if r.chance(2) { -1.0 } else { 1.0 }
            ),
        },
        "numeric" => match r.below(4) {
            0 => r
                .pick(&[
                    "NaN",
                    "Infinity",
                    "-Infinity",
                    "0",
                    "1",
                    "-1",
                    "16",
                    "0.5",
                    "-0.005",
                    "18446744073709551615",
                    "18446744073709551616",
                    "-18446744073709551615",
                    "92233720368547758.07",
                    "92233720368547758.08",
                    "-92233720368547758.08",
                    "123456789012345678901234567890",
                ])
                .into(),
            1 => (r.next() >> r.below(64)).to_string(),
            2 => format!("{}.{}", r.below(100_000) as i64 - 50_000, r.below(1000)),
            _ => (r.below(1000) as i64 - 500).to_string(),
        },
        "bytea" => {
            let n = if r.chance(4) { r.below(20) } else { 16 };
            format!("\\x{}", hex(r, 2 * n as usize, false))
        }
        "bool" => r.pick(&["t", "f"]).into(),
        "oid" => int_lit(r, u32::MAX as u64).to_string(),
        "text" => r.pick(&["", "a", "abc"]).into(),
        _ => unreachable!("{t}"),
    }
}

/// A short string of characters the input parsers care about.
fn soup(r: &mut Rng) -> String {
    const C: &[u8] = b"0123456789abcdefABCDEFxXbB:./-,{}()$+ \t";
    (0..r.below(24))
        .map(|_| C[r.below(C.len() as u64) as usize] as char)
        .collect()
}

/// A literal mangled for the input-syntax checks.
fn mangle(r: &mut Rng, s: &str) -> String {
    let mut b: Vec<char> = s.chars().collect();
    for _ in 0..1 + r.below(3) {
        let i = r.below(b.len() as u64 + 1) as usize;
        match r.below(5) {
            0 if i < b.len() => {
                b.remove(i);
            }
            1 => b.insert(
                i,
                r.pick(&[
                    " ", ":", "-", ".", "/", "x", "0", "1", "f", "g", "{", "}", ",", "$", "(", ")",
                    "é", "+",
                ])
                .chars()
                .next()
                .unwrap(),
            ),
            2 if i < b.len() => b[i] = ' ',
            3 if i < b.len() => b.insert(i, b[i]),
            _ => b.insert(i, ' '),
        }
    }
    b.into_iter().collect()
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

/// One row as `a|b`, `NULL`, or `ERROR <sqlstate>: <message> | <detail> | <hint>`.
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
                return format!(
                    "ERROR {}: {} | {:?} | {:?}",
                    get(b'C').unwrap(),
                    get(b'M').unwrap(),
                    get(b'D'),
                    get(b'H')
                );
            }
            _ => {}
        }
    }
    out.unwrap_or_default()
}

fn err(e: PgError) -> String {
    format!(
        "ERROR {}: {} | {:?} | {:?}",
        e.code.as_str(),
        e.message.render(),
        e.detail.clone().map(|d| d.render()),
        e.hint.clone().map(|d| d.render())
    )
}

fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// `'lit'::pg_catalog."t"` (quoted: `bit` alone would mean bit(1)).
fn typed(l: &str, t: &str) -> String {
    format!("{}::pg_catalog.\"{t}\"", lit(l))
}

fn output(typ: &str, d: &Datum) -> String {
    match typ {
        "bool" => if d.as_bool() { "t" } else { "f" }.into(),
        "text" => String::from_utf8(d.as_bytes().to_vec()).unwrap(),
        _ => type_io(oid(typ)).unwrap().output_with(
            d,
            &OutputConfig::default(),
            &DateTimeConfig::default(),
        ),
    }
}

fn input(typ: &str, l: &str, typmod: i32) -> Result<Datum> {
    match typ {
        "bool" => Ok(Datum::from_bool(l == "t")),
        "text" => Ok(Datum::from_bytes(l.as_bytes().to_vec())),
        _ => (type_io(oid(typ)).unwrap().input)(l, typmod),
    }
}

/// pg_proc entries `(proname, prosrc, argtypes, rettype)` over the small
/// types that have a Rust implementation.
fn procs() -> Vec<(String, String, Vec<String>, String)> {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../upstream/src/include/catalog/pg_proc.dat");
    let text = std::fs::read_to_string(p).expect("pg_proc.dat");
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
        let known = |t: &String| MINE.contains(&t.as_str()) || HELPERS.contains(&t.as_str());
        let mine = args
            .iter()
            .chain([&ret])
            .any(|t| MINE.contains(&t.as_str()));
        if mine
            && args.iter().chain([&ret]).all(known)
            && !args.is_empty()
            && get("proretset").is_none()
            && (builtin(&src).is_some() || builtin_full(&src).is_some())
        {
            out.push((name, src, args, ret));
        }
    }
    out
}

fn ours(src: &str, args: &[String], lits: &[String], ret: &str) -> String {
    let mut ds = vec![];
    for (t, l) in args.iter().zip(lits) {
        match input(t, l, -1) {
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
        Ok(Some(d)) => output(ret, &d),
        Ok(None) => "NULL".into(),
        Err(e) => err(e),
    }
}

fn unhex(s: &str) -> Vec<u8> {
    let s = s.trim_start_matches("\\x");
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

/// A random hex float literal (`0x1.8p3`), biased to the float4/float8
/// rounding, subnormal and overflow edges.
fn hexfloat(r: &mut Rng) -> String {
    let sign = r.pick(&["", "", "-", "+"]);
    let x = r.pick(&["x", "X"]);
    let int = match r.below(4) {
        0 => "0".to_string(),
        1 => "1".to_string(),
        _ => {
            let (k, up) = (1 + r.below(4) as usize, r.chance(2));
            hex(r, k, up)
        }
    };
    let frac = match r.below(5) {
        0 => String::new(),
        1 => ".".into(),
        2 => format!(".{}", "f".repeat(r.below(20) as usize)),
        3 => {
            let (z, k) = (r.below(16) as usize, 1 + r.below(3) as usize);
            format!(".{}{}", "0".repeat(z), hex(r, k, false))
        }
        _ => {
            let (k, up) = (r.below(22) as usize, r.chance(2));
            format!(".{}", hex(r, k, up))
        }
    };
    let exp = match r.below(6) {
        0 => String::new(),
        1 => format!(
            "p{}",
            r.pick(&[
                "-1074", "-1075", "-1076", "-1022", "-1023", "1023", "1024", "-149", "-150",
                "-126", "127", "128", "-1080"
            ])
        ),
        _ => format!(
            "{}{}{}",
            r.pick(&["p", "P"]),
            r.pick(&["", "+", "-"]),
            r.below(1100)
        ),
    };
    format!("{sign}0{x}{int}{frac}{exp}")
}

#[test]
fn random_against_stock() {
    let Some(mut c) = stock() else {
        difftest::skip("stock server not running on port 54320");
        return;
    };
    query(
        &mut c,
        "set timezone = 'GMT'; set datestyle = 'ISO, MDY'; set intervalstyle = postgres",
    );
    let n: usize = std::env::var("SMALL_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    let seed = std::env::var("SMALL_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x5a11_7e57_u64);
    let mut r = Rng(seed | 1);
    let procs = procs();
    assert!(procs.len() > 200, "only {} functions found", procs.len());
    let mut fails = vec![];
    let mut checked = 0usize;
    let mut per_fn: HashMap<String, usize> = HashMap::new();
    let show = std::env::var("SHOW_CASES").is_ok();
    // edge cases the generators rarely hit
    const FIXED: &[(&str, &str)] = &[
        ("macaddr", "-1:0:0:0:0:0"),
        ("macaddr", "100000000:0:0:0:0:0"),
        ("macaddr", "0x1:2:3:4:5:6"),
        ("macaddr", "+0x1:2:3:4:5:6"),
        ("macaddr", "0x:1:2:3:4:5"),
        ("macaddr", " 1: 2:3:4:5:6 "),
        ("macaddr", "fffffffffffffffffffff:0:0:0:0:0"),
        ("macaddr", "-ffffffffffffffff:0:0:0:0:0"),
        ("macaddr", "0x0x:1:2:3:4:5"),
        ("macaddr", "08002b:010203x"),
        ("macaddr", "+8002b:010203"),
        ("macaddr", "0x02b:010203"),
        ("macaddr", "-08002b010203"),
        ("macaddr8", "08:00:2b:01:02:03:04:05x"),
        ("macaddr8", "08:00:2b:01:02:03 x"),
        ("macaddr8", "08-00-2b-01-02-03-04-05-06"),
        ("macaddr8", "0800.2b01.0203"),
        ("inet", "1.2.3.4."),
        ("inet", "1.2.3.4.5"),
        ("inet", "1.2.3/24"),
        ("inet", "1.2.3/25"),
        ("inet", "::ffff:1.2.3.4/100"),
        ("inet", "1::2::3"),
        ("inet", ":1::2"),
        ("inet", "1:2:3:4:5:6:7:8:9"),
        ("inet", "1:2:3:4:5:6:1.2.3.4"),
        ("inet", "1:2:3:4:5:6:7:1.2.3.4"),
        ("inet", "::1.2.3.04"),
        ("inet", "::/0128"),
        ("inet", "::/129"),
        ("cidr", "0x0a/8"),
        ("cidr", "0x0a0b0c0d0e"),
        ("cidr", "224"),
        ("cidr", "224.1"),
        ("cidr", "240.0.0.0"),
        ("cidr", "10/33"),
        ("cidr", "1.2.3.4/24"),
        ("uuid", "{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
        ("uuid", "a0eebc999c0b4ef8bb6d6bb9bd380a11}"),
        ("uuid", "a0ee-bc99-9c0b-4ef8-bb6d-6bb9-bd38-0a11"),
        ("uuid", "a0eebc99-9c0b4ef8-bb6d6bb9-bd380a11-"),
        ("money", "$-12.345"),
        ("money", "92233720368547758.07"),
        ("money", "-92233720368547758.08"),
        ("money", "92233720368547758.075"),
        ("money", "(1,2,3.4)"),
        ("money", "1..2"),
        ("pg_lsn", "0/00000000"),
        ("pg_lsn", "123456789/0"),
        ("xid", "0x"),
        ("xid", "-4294967296"),
        ("xid", "4294967296"),
        ("xid8", "-18446744073709551616"),
        ("pg_snapshot", " 1:2:"),
        ("pg_snapshot", "1: 2:1"),
        ("pg_snapshot", "4294967296:4294967297:"),
        ("pg_snapshot", "-1:2:"),
        ("varbit", "x1é"),
        ("varbit", "1é"),
        ("bit", "X"),
    ];
    // strtod's hex floats in ISO 8601 interval numbers
    for l in [
        "P0x1p3D",
        "PT0x1.8S",
        "P0x10Y",
        "P-0x.8M",
        "PT0x1p-1080S",
        "P0x1p1100D",
        "P0xD",
        "P0x1.fp2DT0x2H",
    ] {
        let theirs = query(&mut c, &format!("select {}::interval", lit(l)));
        let cfg = DateTimeConfig::default();
        let mine = match types::datetime::timestamp::interval_in(l, -1, &cfg) {
            Ok(i) => types::datetime::timestamp::interval_out(&i, &cfg),
            Err(e) => err(e),
        };
        checked += 1;
        if mine != theirs {
            fails.push(format!(
                "{l:?}::interval\n  stock: {theirs}\n  ours:  {mine}"
            ));
        }
    }
    for (t, l) in FIXED {
        let theirs = query(&mut c, &format!("select {}", typed(l, t)));
        let mine = match (type_io(oid(t)).unwrap().input)(l, -1) {
            Ok(d) => output(t, &d),
            Err(e) => err(e),
        };
        checked += 1;
        if mine != theirs {
            fails.push(format!("{l:?}::{t}\n  stock: {theirs}\n  ours:  {mine}"));
        }
    }
    for _ in 0..n {
        for (name, src, args, ret) in &procs {
            let mut lits: Vec<String> = vec![];
            for (i, t) in args.iter().enumerate() {
                let prev = (i > 0 && args[i - 1] == *t).then(|| lits[i - 1].as_str());
                let mut l = literal(&mut r, t, prev);
                // the same value twice
                if let Some(p) = prev
                    && r.chance(6)
                {
                    l = p.to_string();
                }
                lits.push(l);
            }
            let sql = format!(
                "select pg_catalog.\"{name}\"({})",
                args.iter()
                    .zip(&lits)
                    .map(|(t, l)| typed(l, t))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let theirs = query(&mut c, &sql);
            let mine = ours(src, args, &lits, ret);
            if show {
                eprintln!("{sql} => {theirs}");
            }
            checked += 1;
            *per_fn.entry(src.clone()).or_default() += 1;
            if mine != theirs {
                fails.push(format!("{sql}\n  stock: {theirs}\n  ours:  {mine}"));
            }
        }
        // text input of random and mangled literals; binary receive of
        // stock's send bytes
        for t in MINE {
            let mut l = literal(&mut r, t, None);
            if r.chance(2) {
                l = mangle(&mut r, &l);
            } else if r.chance(3) {
                l = soup(&mut r);
            }
            let typmod = if matches!(t, "bit" | "varbit") && r.chance(2) {
                1 + r.below(40) as i32
            } else {
                -1
            };
            let ty = if typmod > 0 {
                format!("pg_catalog.\"{t}\"({typmod})")
            } else {
                format!("pg_catalog.\"{t}\"")
            };
            let theirs = query(&mut c, &format!("select {}::{ty}", lit(&l)));
            let io = type_io(oid(t)).unwrap();
            // a cast: input with typmod -1, then the explicit length coercion
            let cast = (io.input)(&l, -1).and_then(|d| {
                if typmod < 0 {
                    return Ok(d);
                }
                let f = if t == "bit" {
                    varbit::bit
                } else {
                    varbit::varbit
                };
                f(d.as_bytes(), typmod, true).map(Datum::from_bytes)
            });
            let mine = match cast {
                Ok(d) => output(t, &d),
                Err(e) => err(e),
            };
            checked += 1;
            if mine != theirs {
                fails.push(format!("{l:?}::{ty}\n  stock: {theirs}\n  ours:  {mine}"));
            }
            if !theirs.starts_with("ERROR") {
                let send = match t {
                    "money" => "cash_send".to_string(),
                    "xid" | "cid" | "xid8" | "oid8" => format!("{t}send"),
                    _ => format!("{t}_send"),
                };
                let sent = query(&mut c, &format!("select {send}({})", typed(&theirs, t)));
                if sent.starts_with("\\x") {
                    let bytes = unhex(&sent);
                    let back = (io.recv)(&mut &bytes[..], typmod).map(|d| output(t, &d));
                    checked += 1;
                    if back.as_deref().ok() != Some(theirs.as_str()) {
                        fails.push(format!(
                            "recv({sent}) as {ty}\n  stock: {theirs}\n  ours:  {:?}",
                            back.map_err(err)
                        ));
                    }
                }
            }
        }
        // hex float input
        for _ in 0..10 {
            let l = hexfloat(&mut r);
            let theirs = query(
                &mut c,
                &format!("select {}::float8, {}::float4", lit(&l), lit(&l)),
            );
            let mine = match (float8in(&l), float4in(&l)) {
                (Ok(a), Ok(b)) => format!("{}|{}", float8out(a, 1), float4out(b, 1)),
                (Err(e), _) | (_, Err(e)) => err(e),
            };
            checked += 1;
            if mine != theirs {
                // the float4 error alone (float8 parsed): compare that part
                let f4 = query(&mut c, &format!("select {}::float4", lit(&l)));
                let f8 = query(&mut c, &format!("select {}::float8", lit(&l)));
                let ours4 = float4in(&l).map(|v| float4out(v, 1)).unwrap_or_else(err);
                let ours8 = float8in(&l).map(|v| float8out(v, 1)).unwrap_or_else(err);
                if f4 != ours4 || f8 != ours8 {
                    fails.push(format!(
                        "{l}\n  stock: {f8} / {f4}\n  ours:  {ours8} / {ours4}"
                    ));
                }
            }
        }
    }
    eprintln!(
        "smalltypes_diff: {checked} cases over {} functions, {} differ",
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

/// uuidv4 / uuidv7 output is random: check its structure, and stock's
/// errors for the shift interval.
#[test]
fn uuid_generation() {
    use types::uuid::*;
    for _ in 0..100 {
        let u = gen_random_uuid().unwrap();
        assert_eq!(uuid_extract_version(&u), Some(4));
        assert_eq!(u[8] & 0xc0, 0x80);
    }
    let mut clock = UuidV7Clock::default();
    let now = datetime::current_timestamp();
    let mut prev = [0u8; 16];
    for _ in 0..2000 {
        let u = uuidv7(&mut clock).unwrap();
        assert_eq!(uuid_extract_version(&u), Some(7));
        assert!(u > prev, "uuidv7 not ascending");
        let ts = uuid_extract_timestamp(&u).unwrap();
        assert!(
            (ts - now).abs() < 5_000_000,
            "uuidv7 timestamp {ts} vs {now}"
        );
        prev = u;
    }
    let cfg = DateTimeConfig::default();
    let day = datetime::Interval {
        time: 0,
        day: 1,
        month: 0,
    };
    let u = uuidv7_interval(&mut clock, &day, &cfg).unwrap();
    let ts = uuid_extract_timestamp(&u).unwrap();
    assert!((ts - now - 86_400_000_000).abs() < 5_000_000);
    assert!(u > prev);

    let Some(mut c) = stock() else {
        return;
    };
    for shift in [
        "infinity",
        "-infinity",
        "-1000 years",
        "9000 years",
        "-30 years",
    ] {
        let theirs = query(&mut c, &format!("select uuidv7({}::interval)", lit(shift)));
        let iv = types::datetime::timestamp::interval_in(shift, -1, &cfg).unwrap();
        let mine = match uuidv7_interval(&mut clock, &iv, &cfg) {
            Ok(_) => "ok".to_string(),
            Err(e) => err(e),
        };
        if theirs.starts_with("ERROR") || mine.starts_with("ERROR") {
            assert_eq!(mine, theirs, "uuidv7('{shift}')");
        }
        // stock's own v7 values have the same structure
        let s = query(&mut c, "select uuidv7(), uuid_extract_version(uuidv7())");
        let (u, v) = s.split_once('|').unwrap();
        assert_eq!(v, "7");
        let u = uuid_in(u).unwrap();
        assert_eq!(u[8] & 0xc0, 0x80);
    }
}
