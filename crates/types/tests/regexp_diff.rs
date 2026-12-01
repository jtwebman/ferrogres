//! Randomized differential test of the regexp functions against the shared
//! stock 19.0 server: random AREs (mostly well-formed, some garbage) and
//! random subject strings through `~`, `~*`, `regexp_replace`,
//! `substring(.. from ..)`, `regexp_match/matches/split/count/instr/substr`
//! and `SIMILAR TO`, comparing output text, or SQLSTATE plus message.
//!
//! Skips quietly when the stock server (`scripts/stock-server.sh start`) is
//! not running. `REGEXP_DIFF_N` sets the number of cases (default 300),
//! `REGEXP_DIFF_SEED` the seed.

use difftest::client::{Client, Config};
use types::regexp::*;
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
}

const ATOMS: &[&str] = &[
    "a",
    "b",
    "c",
    "A",
    "é",
    ".",
    "\\.",
    " ",
    "x",
    "ab",
    "[ab]",
    "[^a]",
    "[a-c]",
    "[[:alpha:]]",
    "[\\d]",
    "[^\\s]",
    "[a-]",
    "[é日]",
    "\\d",
    "\\w",
    "\\s",
    "\\D",
    "\\W",
    "\\S",
    "\\n",
    "[.a.]",
    "\\x61",
    "\\u00e9",
    "a",
    "b",
];
/// Constraints: no quantifier allowed after these.
const CONSTRAINTS: &[&str] = &[
    "^", "$", "\\y", "\\Y", "\\m", "\\M", "\\A", "\\Z", "[[:<:]]", "[[:>:]]",
];
const QUANT: &[&str] = &[
    "", "", "", "*", "+", "?", "*?", "+?", "??", "{2}", "{1,2}", "{0,}", "{1,3}?", "{0}",
];
const GARBAGE: &[&str] = &[
    "(",
    ")",
    "[",
    "]",
    "*",
    "+",
    "?",
    "{",
    "}",
    "\\",
    "|",
    "(?",
    "(?:",
    "\\1",
    "\\9",
    "[[:foo:]]",
    "a{2,1}",
    "\\q",
    "(?x)",
    "***=",
    "***:",
    "(?i)",
    "[b-a]",
    "\\c",
    "{1",
    "a",
];

/// A random ARE: atoms, groups, quantifiers, alternation, backrefs and
/// constraints. Backrefs only outside lookarounds, to defined groups.
fn random_re(r: &mut Rng, depth: u32, ngroups: &mut u32, in_lacon: bool) -> String {
    let n = 1 + r.below(4);
    let mut s = String::new();
    for _ in 0..n {
        let k = r.below(if depth > 2 { 7 } else { 12 });
        let (atom, quantifiable) = match k {
            0..=5 => (r.pick(ATOMS).to_string(), true),
            6 => (r.pick(CONSTRAINTS).to_string(), false),
            7 | 8 => {
                let inner = random_re(r, depth + 1, ngroups, in_lacon);
                if in_lacon || r.below(3) == 0 {
                    (format!("(?:{inner})"), true)
                } else {
                    *ngroups += 1;
                    (format!("({inner})"), true)
                }
            }
            9 => {
                let open = r.pick(&["(?=", "(?!", "(?<=", "(?<!"]);
                (
                    format!("{open}{})", random_re(r, depth + 1, ngroups, true)),
                    false,
                )
            }
            10 if *ngroups > 0 && !in_lacon => {
                (format!("\\{}", 1 + r.below(*ngroups as u64)), true)
            }
            _ => (format!("{}|{}", r.pick(ATOMS), r.pick(ATOMS)), false),
        };
        s += &atom;
        if quantifiable {
            s += r.pick(QUANT);
        }
    }
    if r.below(6) == 0 {
        s = format!("{s}|{}", random_re(r, depth + 1, ngroups, in_lacon));
    }
    s
}

fn pattern(r: &mut Rng) -> String {
    if r.below(8) == 0 {
        (0..1 + r.below(4)).map(|_| r.pick(GARBAGE)).collect()
    } else {
        let mut g = 0;
        let p = random_re(r, 0, &mut g, false);
        match r.below(12) {
            0 => format!("(?i){p}"),
            1 => format!("(?x){p}"),
            2 => format!("***={p}"),
            _ => p,
        }
    }
}

fn subject(r: &mut Rng) -> String {
    const S: &[&str] = &[
        "a", "b", "c", "A", "B", "é", "日", " ", "\n", "_", "1", "x", "ab", "ba", "aa",
    ];
    (0..r.below(12)).map(|_| r.pick(S)).collect()
}

fn similar_pat(r: &mut Rng) -> String {
    const S: &[&str] = &[
        "a", "b", "%", "_", "(a|b)", "[ab]", "*", "+", "a?", "{2}", "#\"", "#", ".", "\\", "é",
    ];
    (0..1 + r.below(6)).map(|_| r.pick(S)).collect()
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

/// One value, or `ERROR <sqlstate>: <message> [HINT: ..]`, from stock.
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
                let get = |k: u8| {
                    f.iter()
                        .find(|x| x.0 == k)
                        .map(|x| String::from_utf8_lossy(&x.1).into_owned())
                };
                let mut s = format!("ERROR {}: {}", get(b'C').unwrap(), get(b'M').unwrap());
                if let Some(h) = get(b'H') {
                    s += &format!(" HINT: {h}");
                }
                return s;
            }
            _ => {}
        }
    }
    String::new()
}

fn show(r: Result<String>) -> String {
    match r {
        Ok(s) => s,
        Err(e) => {
            let mut s = format!("ERROR {}: {}", e.code.as_str(), e.message.render());
            if let Some(h) = &e.hint {
                s += &format!(" HINT: {}", h.render());
            }
            s
        }
    }
}

fn lit(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

fn txt(b: Option<Vec<u8>>) -> String {
    b.map_or("NULL".into(), |b| String::from_utf8(b).unwrap())
}

fn array_out(e: &[Option<Vec<u8>>]) -> String {
    let parts: Vec<String> = e
        .iter()
        .map(|x| match x {
            None => "NULL".into(),
            Some(b) => {
                let s = String::from_utf8_lossy(b).into_owned();
                if s.is_empty()
                    || s.eq_ignore_ascii_case("null")
                    || s.chars().any(|c| "{}\",\\ \t\n\r\x0b\x0c".contains(c))
                {
                    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
                } else {
                    s
                }
            }
        })
        .collect();
    format!("{{{}}}", parts.join(","))
}

fn b(v: bool) -> String {
    (if v { "t" } else { "f" }).into()
}

#[test]
fn regexp_diff() {
    let Some(mut c) = stock() else {
        eprintln!("stock server not running; skipping");
        return;
    };
    let n: u64 = std::env::var("REGEXP_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let seed: u64 = std::env::var("REGEXP_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x5eed_1234);
    let mut r = Rng(seed | 1);
    let cache = &mut RegexCache::new();
    let mut ncases = 0;
    let (mut nerr, mut ntrue) = (0, 0);
    let mut diffs = Vec::new();
    for _ in 0..n {
        let p = pattern(&mut r);
        let s = subject(&mut r);
        let repl = r
            .pick(&["x", "\\1", "\\&", "<\\2>", "\\\\", "", "\\9", "[\\0]"])
            .to_string();
        let fl = r.pick(&[
            "", "", "i", "g", "gi", "x", "n", "p", "w", "q", "e", "b", "s", "t", "c", "m", "z",
            "ig",
        ]);
        let flng = fl.replace('g', "");
        let (start, nth, endo, sub) = (
            1 + r.below(3) as i32,
            1 + r.below(3) as i32,
            r.below(2) as i32,
            r.below(3) as i32,
        );
        let (ls, lp, lr, lf, lfn) = (lit(&s), lit(&p), lit(&repl), lit(fl), lit(&flng));
        let (sb, pb) = (s.as_bytes(), p.as_bytes());
        let sim = similar_pat(&mut r);
        let cases: Vec<(String, String)> = vec![
            (
                format!("select {ls} ~ {lp}"),
                show(textregexeq(cache, sb, pb).map(b)),
            ),
            (
                format!("select {ls} ~* {lp}"),
                show(texticregexeq(cache, sb, pb).map(b)),
            ),
            (
                format!("select regexp_replace({ls}, {lp}, {lr}, {lf})"),
                show(
                    textregexreplace(cache, sb, pb, repl.as_bytes(), fl.as_bytes())
                        .map(|x| txt(Some(x))),
                ),
            ),
            (
                format!(
                    "select regexp_replace({ls}, {lp}, {lr}, {start}, {}, {lf})",
                    nth - 1
                ),
                show(
                    textregexreplace_extended(
                        cache,
                        sb,
                        pb,
                        repl.as_bytes(),
                        start,
                        Some(nth - 1),
                        Some(fl.as_bytes()),
                    )
                    .map(|x| txt(Some(x))),
                ),
            ),
            (
                format!("select substring({ls} from {lp})"),
                show(textregexsubstr(cache, sb, pb).map(txt)),
            ),
            (
                format!("select regexp_match({ls}, {lp}, {lfn})::text"),
                show(
                    regexp_match(cache, sb, pb, Some(flng.as_bytes()))
                        .map(|m| m.map_or("NULL".into(), |m| array_out(&m))),
                ),
            ),
            (
                format!("select string_agg(m::text, ';') from regexp_matches({ls}, {lp}, {lf}) m"),
                show(
                    regexp_matches(cache, sb, pb, Some(fl.as_bytes())).map(|rows| {
                        if rows.is_empty() {
                            "NULL".into()
                        } else {
                            rows.iter()
                                .map(|r| array_out(r))
                                .collect::<Vec<_>>()
                                .join(";")
                        }
                    }),
                ),
            ),
            (
                format!("select regexp_split_to_array({ls}, {lp}, {lfn})::text"),
                show(
                    regexp_split(
                        cache,
                        sb,
                        pb,
                        Some(flng.as_bytes()),
                        "regexp_split_to_array()",
                    )
                    .map(|v| array_out(&v.into_iter().map(Some).collect::<Vec<_>>())),
                ),
            ),
            (
                format!("select regexp_count({ls}, {lp}, {start}, {lfn})"),
                show(
                    regexp_count(cache, sb, pb, Some(start), Some(flng.as_bytes()))
                        .map(|x| x.to_string()),
                ),
            ),
            (
                format!("select regexp_instr({ls}, {lp}, {start}, {nth}, {endo}, {lfn}, {sub})"),
                show(
                    regexp_instr(
                        cache,
                        sb,
                        pb,
                        Some(start),
                        Some(nth),
                        Some(endo),
                        Some(flng.as_bytes()),
                        Some(sub),
                    )
                    .map(|x| x.to_string()),
                ),
            ),
            (
                format!("select regexp_substr({ls}, {lp}, {start}, {nth}, {lfn}, {sub})"),
                show(
                    regexp_substr(
                        cache,
                        sb,
                        pb,
                        Some(start),
                        Some(nth),
                        Some(flng.as_bytes()),
                        Some(sub),
                    )
                    .map(txt),
                ),
            ),
            (
                format!("select {ls} similar to {} escape '#'", lit(&sim)),
                show(
                    similar_escape(sim.as_bytes(), Some(b"#"))
                        .and_then(|re| textregexeq(cache, sb, &re))
                        .map(b),
                ),
            ),
            (
                format!("select substring({ls} similar {} escape '#')", lit(&sim)),
                show(
                    similar_escape(sim.as_bytes(), Some(b"#"))
                        .and_then(|re| textregexsubstr(cache, sb, &re))
                        .map(txt),
                ),
            ),
        ];
        for (sql, ours) in cases {
            ncases += 1;
            let theirs = query(&mut c, &sql);
            nerr += usize::from(theirs.starts_with("ERROR"));
            if theirs.starts_with("ERROR") && std::env::var("REGEXP_DIFF_SHOW").is_ok() {
                eprintln!("{theirs}");
            }
            ntrue += usize::from(theirs == "t");
            // substring(.. similar ..) is an SQL function upstream: errors
            // there carry a CONTEXT we don't compare.
            if theirs != ours {
                diffs.push(format!("{sql}\n  stock: {theirs}\n  ours:  {ours}"));
            }
        }
    }
    eprintln!(
        "regexp_diff: {ncases} cases ({nerr} errors, {ntrue} true), {} differ",
        diffs.len()
    );
    for d in diffs.iter().take(30) {
        eprintln!("{d}");
    }
    assert!(diffs.is_empty());
}
