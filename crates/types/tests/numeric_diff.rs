//! Randomized differential test of numeric against the shared stock 19.0
//! server: random values through every operation on both sides, comparing
//! text output (or the error message) and `numeric_send` bytes.
//!
//! Needs the stock server (`scripts/stock-server.sh start`), so it is
//! ignored by default: `cargo test -p types --test numeric_diff -- --ignored`.
//! `NUMERIC_DIFF_N` sets the number of random values (default 400),
//! `NUMERIC_DIFF_SEED` the seed.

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
    fn digits(&mut self, max: u64) -> String {
        let n = 1 + self.below(max);
        (0..n)
            .map(|_| (b'0' + self.below(10) as u8) as char)
            .collect()
    }
    /// A numeric literal of varied shape.
    fn numeric(&mut self) -> String {
        match self.below(40) {
            0 => return "NaN".into(),
            1 => return "Infinity".into(),
            2 => return "-Infinity".into(),
            3 => return "0".into(),
            _ => {}
        }
        let sign = if self.below(2) == 0 { "-" } else { "" };
        let int = match self.below(4) {
            0 => "0".to_string(),
            1 => self.digits(4),
            2 => self.digits(20),
            _ => self.digits(60),
        };
        let frac = match self.below(4) {
            0 => String::new(),
            1 => self.digits(4),
            2 => self.digits(20),
            _ => self.digits(50),
        };
        let exp = match self.below(6) {
            0 => format!("e{}", self.below(200) as i64 - 100),
            _ => String::new(),
        };
        let mut s = format!("{sign}{int}");
        if !frac.is_empty() {
            s += &format!(".{frac}");
        }
        s + &exp
    }
}

fn stock() -> Option<Client> {
    // Unix socket paths must be short (macOS: ~104 bytes), so canonicalize.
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

/// One value or error text from stock.
fn query(c: &mut Client, sql: &str) -> String {
    let o = c.run(sql, None, false, false);
    assert!(o.lost.is_none(), "lost connection on {sql}: {:?}", o.lost);
    for m in o.msgs {
        match m {
            B::DataRow(cols) => {
                return cols
                    .into_iter()
                    .map(|c| c.map_or("NULL".into(), |v| String::from_utf8(v).unwrap()))
                    .collect::<Vec<_>>()
                    .join("|");
            }
            B::ErrorResponse(f) => {
                let m = f.iter().find(|x| x.0 == b'M').unwrap();
                return format!("ERROR: {}", String::from_utf8_lossy(&m.1));
            }
            _ => {}
        }
    }
    panic!("no result for {sql}")
}

fn n(s: &str) -> Vec<u8> {
    numeric_in(s, -1).unwrap()
}
fn show(r: Result<Vec<u8>>) -> String {
    match r {
        Ok(b) => numeric_out(&b),
        Err(e) => format!("ERROR: {}", e.message.render()),
    }
}
fn show_t<T: ToString>(r: Result<T>) -> String {
    match r {
        Ok(v) => v.to_string(),
        Err(e) => format!("ERROR: {}", e.message.render()),
    }
}
fn hex(b: &[u8]) -> String {
    let mut s = String::from("\\x");
    for c in b {
        s += &format!("{c:02x}");
    }
    s
}

type Bin = fn(&[u8], &[u8]) -> Result<Vec<u8>>;

#[test]
#[ignore]
fn random_against_stock() {
    let Some(mut c) = stock() else {
        panic!("stock server not running on port 54320");
    };
    let count: usize = std::env::var("NUMERIC_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400);
    let seed = std::env::var("NUMERIC_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x9e3779b97f4a7c15u64);
    let mut rng = Rng(seed);
    let cfg = OutputConfig::default();
    let mut checked = 0;
    let mut fails = vec![];
    let mut check = |what: String, ours: String, theirs: String| {
        checked += 1;
        if ours != theirs {
            fails.push(format!("{what}\n  stock: {theirs}\n  ours:  {ours}"));
        }
    };
    let bins: &[(&str, Bin)] = &[
        ("$1 + $2", numeric_add),
        ("$1 - $2", numeric_sub),
        ("$1 * $2", numeric_mul),
        ("$1 / $2", numeric_div),
        ("$1 % $2", numeric_mod),
        ("div($1, $2)", numeric_div_trunc),
        ("power(abs($1), $2 / 1e10)", |a, b| {
            let e = numeric_div(b, &n("1e10"))?;
            numeric_power(&numeric_abs(a), &e)
        }),
        ("log(abs($1), abs($2))", |a, b| {
            numeric_log(&numeric_abs(a), &numeric_abs(b))
        }),
        ("gcd(trunc($1), trunc($2))", |a, b| {
            numeric_gcd(&numeric_trunc(a, 0)?, &numeric_trunc(b, 0)?)
        }),
        ("lcm(trunc($1 / 1e20), trunc($2 / 1e20))", |a, b| {
            let e = n("1e20");
            numeric_lcm(
                &numeric_trunc(&numeric_div(a, &e)?, 0)?,
                &numeric_trunc(&numeric_div(b, &e)?, 0)?,
            )
        }),
    ];
    let vals: Vec<String> = (0..count).map(|_| rng.numeric()).collect();
    for (i, x) in vals.iter().enumerate() {
        let a = n(x);
        let lit = |s: &str| format!("'{s}'::numeric");
        // I/O, storage format, unary functions
        let q = |e: &str| format!("select {}", e.replace("$1", &lit(x)));
        check(
            format!("text {x}"),
            numeric_out(&a),
            query(&mut c, &q("$1::text")),
        );
        check(
            format!("send {x}"),
            hex(&numeric_send(&a)),
            query(&mut c, &q("numeric_send($1)")),
        );
        let recv = (type_io(typoid::NUMERIC).unwrap().recv)(&mut &numeric_send(&a)[..], -1);
        check(
            format!("recv {x}"),
            show(recv.map(|d| d.as_bytes().to_vec())),
            numeric_out(&a),
        );
        let unary: &[(&str, String)] = &[
            ("sqrt(abs($1))", show(numeric_sqrt(&numeric_abs(&a)))),
            ("ln(abs($1))", show(numeric_ln(&numeric_abs(&a)))),
            (
                "exp($1 / 1e60)",
                show(numeric_div(&a, &n("1e60")).and_then(|v| numeric_exp(&v))),
            ),
            (
                "exp(round(mod(trunc($1, -1) / 1e1, 1000), 3))",
                show(numeric_trunc(&a, 0).and_then(|v| {
                    let v = numeric_div(&numeric_trunc(&v, -1)?, &n("1e1"))?;
                    let v = numeric_round(&numeric_mod(&v, &n("1000"))?, 3)?;
                    numeric_exp(&v)
                })),
            ),
            ("round($1, 3)", show(numeric_round(&a, 3))),
            ("round($1, -2)", show(numeric_round(&a, -2))),
            ("trunc($1, 1)", show(numeric_trunc(&a, 1))),
            ("ceil($1)", show(numeric_ceil(&a))),
            ("floor($1)", show(numeric_floor(&a))),
            ("-$1", numeric_out(&numeric_uminus(&a))),
            ("sign($1)", numeric_out(&numeric_sign(&a))),
            ("trim_scale($1)", show(numeric_trim_scale(&a))),
            (
                "scale($1)",
                numeric_scale(&a).map_or("NULL".into(), |v| v.to_string()),
            ),
            (
                "min_scale($1)",
                numeric_min_scale(&a).map_or("NULL".into(), |v| v.to_string()),
            ),
            (
                "$1::float8",
                show_t(numeric_float8(&a).map(|v| float8out(v, 1))),
            ),
            (
                "$1::float4",
                show_t(numeric_float4(&a).map(|v| float4out(v, 1))),
            ),
            ("$1::int8", show_t(numeric_int8(&a))),
            ("$1::int4", show_t(numeric_int4(&a))),
            ("$1::int2", show_t(numeric_int2(&a))),
            (
                "$1::numeric(30,5)",
                show(numeric(&a, make_numeric_typmod(30, 5).unwrap())),
            ),
            (
                "$1::numeric(10,-3)",
                show(numeric(&a, make_numeric_typmod(10, -3).unwrap())),
            ),
            ("hash_numeric($1)", hash_numeric(&a).to_string()),
            (
                "hash_numeric_extended($1, 42)",
                hash_numeric_extended(&a, 42).to_string(),
            ),
            (
                "width_bucket($1, -1e10, 1e10, 7)",
                show_t(width_bucket_numeric(&a, &n("-1e10"), &n("1e10"), 7)),
            ),
            (
                "($1::float8)::numeric",
                show_t(numeric_float8(&a))
                    .parse::<f64>()
                    .map_or_else(|_| "skip".into(), |f| show(float8_numeric(f))),
            ),
            ("power($1, 3)", show(numeric_power(&a, &n("3")))),
            (
                "power(trunc($1, 2), -2)",
                show(numeric_trunc(&a, 2).and_then(|v| numeric_power(&v, &n("-2")))),
            ),
        ];
        for (e, ours) in unary {
            if ours == "skip" {
                continue;
            }
            check(format!("{e} with {x}"), ours.clone(), query(&mut c, &q(e)));
        }
        // binary operations with the next value
        let y = &vals[(i * 7 + 3) % vals.len()];
        let b = n(y);
        for (e, f) in bins {
            let sql = e.replace("$1", &lit(x)).replace("$2", &lit(y));
            check(
                sql.to_string(),
                show(f(&a, &b)),
                query(&mut c, &format!("select {sql}")),
            );
        }
        check(
            format!("cmp {x} {y}"),
            (numeric_cmp(&a, &b) as i32).to_string(),
            query(
                &mut c,
                &format!("select numeric_cmp({}, {})", lit(x), lit(y)),
            ),
        );
        // aggregates over a window of values
        if i % 10 == 0 {
            let w: Vec<&String> = vals[i..(i + 10).min(vals.len())].iter().collect();
            let list = w
                .iter()
                .map(|v| format!("({})", lit(v)))
                .collect::<Vec<_>>()
                .join(",");
            let mut st = NumericAggState::new(true);
            for v in &w {
                st.accum(&n(v));
            }
            let o = |r: Result<Option<Vec<u8>>>| match r {
                Ok(Some(b)) => numeric_out(&b),
                Ok(None) => "NULL".into(),
                Err(e) => format!("ERROR: {}", e.message.render()),
            };
            let ours = [
                o(st.sum()),
                o(st.avg()),
                o(st.variance(true)),
                o(st.stddev(false)),
            ]
            .join("|");
            check(
                format!("aggregates over {list}"),
                ours,
                query(
                    &mut c,
                    &format!(
                        "select sum(x), avg(x), var_samp(x), stddev_pop(x) from (values {list}) v(x)"
                    ),
                ),
            );
        }
        let _ = &cfg;
    }
    // float8 -> numeric with random doubles
    for _ in 0..count {
        let f = f64::from_bits(rng.next());
        if !f.is_finite() {
            continue;
        }
        let t = float8out(f, 1);
        check(
            format!("float8 {t}"),
            show(float8_numeric(f)),
            query(&mut c, &format!("select '{t}'::float8::numeric")),
        );
    }
    eprintln!("checked {checked} cases, {} differ", fails.len());
    assert!(
        fails.is_empty(),
        "{} of {checked} differ:\n{}",
        fails.len(),
        fails[..fails.len().min(40)].join("\n")
    );
}
