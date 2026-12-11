//! Randomized differential test of full text search against the shared
//! stock 19.0 server: tsvector/tsquery literals (output text, errors,
//! send bytes, on-disk bytes through pageinspect), random documents
//! through to_tsvector('english'/'simple'/...), random query strings
//! through to_tsquery/plainto/phraseto/websearch_to_tsquery, `@@`,
//! ts_rank/ts_rank_cd with every normalization, ts_headline with options,
//! the tsvector/tsquery operators and functions, ts_rewrite, and every
//! snowball stemmer through ts_lexize.
//!
//! Skips quietly when the stock server (`scripts/stock-server.sh start`) is
//! not running. `TS_DIFF_N` sets the rounds (default 30), `TS_DIFF_SEED`
//! the seed, `SHOW_CASES` prints every case.

use difftest::client::{Client, Config};
use types::tsearch::config::{TsCache, TsCatalogData, TsConfig};
use types::tsearch::dict::DictEnv;
use types::tsearch::{exec, rank, tsquery as q, tsvector as v};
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

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// A connection to database `ferro_ts` of the stock server (created if
/// missing, with pageinspect).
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
        if let Ok(c) = Client::connect(&cfg("ferro_ts")) {
            return Some(c);
        }
        let mut c = Client::connect(&cfg("postgres")).ok()?;
        query(&mut c, "create database ferro_ts");
        Client::connect(&cfg("ferro_ts")).ok()
    })
}

/// Rows as `a|b` lines, `NULL` for nulls; or `ERROR <code>: msg | detail
/// | hint`.
fn query(c: &mut Client, sql: &str) -> String {
    let o = c.run(sql, None, false, false);
    assert!(o.lost.is_none(), "lost connection on {sql}: {:?}", o.lost);
    let mut rows = vec![];
    for m in o.msgs {
        match m {
            B::DataRow(cols) => {
                let cols: Vec<String> = cols
                    .into_iter()
                    .map(|c| c.map_or("NULL".into(), |v| String::from_utf8_lossy(&v).into_owned()))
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
    rows.join("\n")
}

fn err(e: &PgError) -> String {
    format!(
        "ERROR {}: {} | {:?} | {:?}",
        e.code.as_str(),
        e.message.render(),
        e.detail.as_ref().map(|m| m.render()),
        e.hint.as_ref().map(|m| m.render())
    )
}

fn hex(b: &[u8]) -> String {
    format!(
        "\\x{}",
        b.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

fn txt(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn f4(x: f32) -> String {
    float4out(x, 1)
}

struct Checker {
    show: bool,
    fails: Vec<String>,
    checked: usize,
}

impl Checker {
    fn new() -> Checker {
        Checker {
            show: std::env::var("SHOW_CASES").is_ok(),
            fails: vec![],
            checked: 0,
        }
    }
    fn check(&mut self, c: &mut Client, sql: &str, ours: String) {
        let st = query(c, sql);
        self.checked += 1;
        if self.show {
            eprintln!("{sql}\n  stock: {st}\n  ours:  {ours}");
        }
        if st != ours && self.fails.len() < 60 {
            self.fails
                .push(format!("{sql}\n  stock: {st}\n  ours:  {ours}"));
        }
    }
    fn finish(self, what: &str) {
        eprintln!(
            "{what}: {} cases, {} differ",
            self.checked,
            self.fails.len()
        );
        assert!(
            self.fails.is_empty(),
            "{} differences:\n{}",
            self.fails.len(),
            self.fails.join("\n")
        );
    }
}

fn rounds() -> usize {
    std::env::var("TS_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30)
}
fn rng(salt: u64) -> Rng {
    let seed: u64 = std::env::var("TS_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x7e5e_a2c4);
    Rng((seed ^ salt) | 1)
}

const WORDS: &[&str] = &[
    "the",
    "a",
    "and",
    "of",
    "running",
    "runs",
    "ran",
    "quickly",
    "jumped",
    "foxes",
    "fox",
    "skies",
    "sky",
    "generously",
    "consignment",
    "abilities",
    "national",
    "nationalities",
    "postgresql",
    "postgres",
    "database",
    "databases",
    "indexing",
    "indexes",
    "indices",
    "connection",
    "connected",
    "connecting",
    "happiness",
    "happy",
    "happily",
    "hopeful",
    "relational",
    "conditional",
    "rational",
    "valency",
    "hesitancy",
    "digitizer",
    "conformability",
    "radically",
    "differently",
    "vilely",
    "analogousli",
    "sensitiviti",
    "triplicate",
    "formative",
    "formalize",
    "electricity",
    "electrical",
    "hopefulness",
    "goodness",
    "revival",
    "allowance",
    "inference",
    "airliner",
    "gyroscopic",
    "adjustable",
    "defensible",
    "irritant",
    "replacement",
    "adjustment",
    "dependent",
    "adoption",
    "homologou",
    "communism",
    "activate",
    "angulariti",
    "homologous",
    "effective",
    "bowdlerize",
    "probate",
    "rate",
    "cease",
    "controll",
    "roll",
    "generalizations",
    "oscillators",
    "news",
    "dying",
    "lying",
    "tying",
    "skis",
    "bias",
    "atlas",
    "cosmos",
    "andes",
    "howe",
    "early",
    "only",
    "singly",
    "gently",
    "ugly",
    "idly",
    "proceed",
    "exceed",
    "succeed",
    "inning",
    "outing",
    "canning",
    "herring",
    "earring",
    "arsenal",
    "communal",
    "generate",
    "universal",
    "past",
    "it's",
    "dog's",
    "o'neil",
    "wow",
    "qwerty",
    "sea",
    "foo",
    "bar",
    "supernovae",
    "star",
    "booking",
    "tickets",
    "rebookings",
    "footballklubber",
    "Moscow",
    "Hotel",
    "York",
    "new",
    "YES",
    "No",
    "The",
    "Seahorse",
    "ocean",
    "water",
    "drink",
    "every",
    "where",
    "shrink",
];

const NONASCII: &[&str] = &[
    "café",
    "naïve",
    "über",
    "größe",
    "straße",
    "привет",
    "мир",
    "日本語",
    "χαίρετε",
    "élève",
    "ñandú",
    "fiancée",
    "résumé",
    "Ærø",
    "çà",
    "स्टार",
    "ﬁne",
    "z\u{301}",
];

fn token(r: &mut Rng) -> String {
    match r.below(30) {
        0..=13 => {
            let w = r.pick(WORDS).to_string();
            match r.below(6) {
                0 => w.to_uppercase(),
                1 => {
                    let mut c = w.chars();
                    c.next()
                        .map_or(w.clone(), |f| f.to_uppercase().chain(c).collect())
                }
                _ => w,
            }
        }
        14 | 15 => r.pick(NONASCII).to_string(),
        16 => format!("{}", r.below(100000)),
        17 => format!("{}.{}", r.below(1000), r.below(1000)),
        18 => format!("{}-{}", r.pick(WORDS), r.pick(WORDS)),
        19 => format!("{}@{}.com", r.pick(WORDS), r.pick(WORDS)),
        20 => format!(
            "http://www.{}.org/{}/{}.html",
            r.pick(WORDS),
            r.pick(WORDS),
            r.below(99)
        ),
        21 => format!(
            "<{} href=\"x\">",
            r.pick(&["a", "b", "i", "br/", "p", "/b", "script", "/script"])
        ),
        22 => r
            .pick(&["&amp;", "&nbsp;", "&#123;", "&#x4F;", "&foo;"])
            .to_string(),
        23 => format!("{}.{}.{}", r.below(10), r.below(10), r.below(10)),
        24 => format!("/usr/{}/{}.h", r.pick(WORDS), r.pick(WORDS)),
        25 => format!("-{}e{}", r.below(100), r.below(20)),
        26 => format!("{}{}", r.pick(WORDS), r.below(100)),
        27 => format!("{}-{}-{}", r.pick(WORDS), r.below(10), r.pick(NONASCII)),
        28 => r
            .pick(&[
                ",", ".", "!", "?", ";", " - ", "--", "(", ")", "'", "\"", ":", "/", "&", "|",
            ])
            .to_string(),
        _ => "x".repeat(r.below(5) as usize + 1),
    }
}

fn doc(r: &mut Rng) -> String {
    let n = r.below(25) + 1;
    let mut s = String::new();
    for i in 0..n {
        if i > 0 {
            s.push_str(r.pick(&[" ", " ", " ", "  ", "\n", ", ", ". ", "\t"]));
        }
        s.push_str(&token(r));
    }
    s
}

fn weight(r: &mut Rng) -> String {
    let mut s = String::new();
    for _ in 0..r.below(3) {
        let c = if r.chance(16) {
            "x"
        } else {
            r.pick(&["A", "B", "C", "D", "a", "b", "*"])
        };
        s.push_str(c);
    }
    s
}

/// A tsvector literal, sometimes mangled.
fn tsvector_lit(r: &mut Rng) -> String {
    let n = r.below(12);
    let mut s = String::new();
    for i in 0..n {
        if i > 0 {
            s.push_str(r.pick(&[" ", "  ", "\t", ""]));
        }
        let w = if r.chance(3) {
            r.pick(NONASCII).to_string()
        } else {
            r.pick(WORDS).to_lowercase()
        };
        match r.below(5) {
            0 => s.push_str(&format!("'{}'", w.replace('\'', "''"))),
            1 => s.push_str(&w.replace('\'', "\\'")),
            2 => s.push_str(&format!("'{w} {}'", r.pick(WORDS))),
            _ => s.push_str(&w.replace('\'', "")),
        }
        if r.chance(2) {
            s.push(':');
            for k in 0..r.below(4) + 1 {
                if k > 0 {
                    s.push(',');
                }
                let p = match r.below(8) {
                    0 => 0,
                    1 => 16383 + r.below(3),
                    2 => 100000,
                    _ => r.below(30) + 1,
                };
                s.push_str(&p.to_string());
                s.push_str(&weight(r));
            }
        }
    }
    if r.chance(8) {
        let cut = r.below(s.len() as u64 + 1) as usize;
        let mut b = s.into_bytes();
        b.truncate(cut);
        s = String::from_utf8_lossy(&b).into_owned();
        s.push_str(r.pick(&["\\", "'", ":", ":a", " :1", "x:", "''"]));
    }
    s
}

fn qword(r: &mut Rng) -> String {
    let w = if r.chance(4) {
        r.pick(NONASCII).to_string()
    } else {
        r.pick(WORDS).to_lowercase()
    };
    let w = w.replace('\'', "");
    let mut s = if r.chance(6) { format!("'{w}'") } else { w };
    if r.chance(3) {
        s.push(':');
        s.push_str(&weight(r));
    }
    s
}

/// A tsquery string (sometimes broken).
fn tsquery_lit(r: &mut Rng, depth: u32) -> String {
    if depth == 0 || r.chance(3) {
        return qword(r);
    }
    match r.below(7) {
        0 => format!("!{}", tsquery_lit(r, depth - 1)),
        1 => format!("( {} )", tsquery_lit(r, depth - 1)),
        2 => format!(
            "{} & {}",
            tsquery_lit(r, depth - 1),
            tsquery_lit(r, depth - 1)
        ),
        3 => format!(
            "{} | {}",
            tsquery_lit(r, depth - 1),
            tsquery_lit(r, depth - 1)
        ),
        4 => format!(
            "{} <-> {}",
            tsquery_lit(r, depth - 1),
            tsquery_lit(r, depth - 1)
        ),
        5 => format!(
            "{} <{}> {}",
            tsquery_lit(r, depth - 1),
            r.below(4),
            tsquery_lit(r, depth - 1)
        ),
        _ => format!(
            "{}&!{}",
            tsquery_lit(r, depth - 1),
            tsquery_lit(r, depth - 1)
        ),
    }
}

fn mangle(r: &mut Rng, s: &str) -> String {
    if !r.chance(5) {
        return s.to_string();
    }
    let mut b = s.as_bytes().to_vec();
    let at = r.below(b.len() as u64 + 1) as usize;
    let junk = r.pick(&[
        "(", ")", "&", "|", "!", "<", "<->", "<x>", ":", "''", "\\", "<99999>", "<-1>", "&&",
    ]);
    for (i, c) in junk.bytes().enumerate() {
        b.insert((at + i).min(b.len()), c);
    }
    String::from_utf8_lossy(&b).into_owned()
}

/// A websearch_to_tsquery string.
fn web_lit(r: &mut Rng) -> String {
    let mut s = String::new();
    for i in 0..r.below(8) + 1 {
        if i > 0 {
            s.push(' ');
        }
        match r.below(8) {
            0 => s.push_str(&format!("\"{} {}\"", r.pick(WORDS), r.pick(WORDS))),
            1 => s.push_str(&format!("-{}", r.pick(WORDS))),
            2 => s.push_str(r.pick(&["or", "OR", "and", "&", "|", "!", "-", "(", ")", "\""])),
            _ => s.push_str(&token(r)),
        }
    }
    s
}

struct Ts {
    cache: TsCache,
}

impl Ts {
    fn new() -> Option<Ts> {
        let dir = DictEnv::find_stock_dir()?;
        Some(Ts {
            cache: TsCache::new(TsCatalogData::stock(), dir),
        })
    }
    fn cfg(&self, name: &str) -> TsConfig {
        self.cache
            .config(self.cache.data.config_oid(name).unwrap())
            .unwrap()
    }
}

fn vout(r: Result<Vec<u8>>) -> String {
    match r {
        Ok(b) => v::tsvectorout(&b),
        Err(e) => err(&e),
    }
}
fn qout(r: Result<Vec<u8>>) -> String {
    match r {
        Ok(b) => q::tsqueryout(&b),
        Err(e) => err(&e),
    }
}

/// tsvector/tsquery literals: text round trip, errors, send bytes,
/// on-disk bytes.
#[test]
fn literals_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("skipping: stock server not running on port 54320");
        return;
    };
    let mut ck = Checker::new();
    let mut r = rng(1);
    query(&mut c, "create extension if not exists pageinspect");
    for _ in 0..rounds() {
        let mut good_v = vec![];
        let mut good_q = vec![];
        for _ in 0..30 {
            let lit = tsvector_lit(&mut r);
            let ours = v::tsvectorin(&lit);
            ck.check(
                &mut c,
                &format!("select {}::tsvector", quote(&lit)),
                vout(ours.clone()),
            );
            if let Ok(b) = ours {
                ck.check(
                    &mut c,
                    &format!("select tsvectorsend({}::tsvector)", quote(&lit)),
                    hex(&v::tsvectorsend(&b)),
                );
                ck.check(
                    &mut c,
                    &format!(
                        "select length({0}::tsvector), strip({0}::tsvector)",
                        quote(&lit)
                    ),
                    format!(
                        "{}|{}",
                        v::length(&b),
                        v::tsvectorout(&v::strip(&b).unwrap())
                    ),
                );
                good_v.push((lit, b));
            }
            let ql = tsquery_lit(&mut r, 4);
            let ql = mangle(&mut r, &ql);
            let ours = q::tsqueryin(&ql);
            ck.check(
                &mut c,
                &format!("select {}::tsquery", quote(&ql)),
                qout(ours.clone()),
            );
            if let Ok(b) = ours {
                ck.check(
                    &mut c,
                    &format!("select tsquerysend({0}::tsquery), numnode({0}::tsquery), querytree({0}::tsquery)", quote(&ql)),
                    format!("{}|{}|{}", hex(&q::tsquerysend(&b)), q::numnode(&b), txt(&q::querytree(&b))),
                );
                good_q.push((ql, b));
            }
        }
        // binary receive of stock's bytes is our recv; on-disk bytes
        query(
            &mut c,
            "drop table if exists pg_temp.tv; create temp table tv(i int, v tsvector storage plain, q tsquery storage plain)",
        );
        let mut want = vec![];
        for (i, ((vl, vb), (ql, qb))) in good_v.iter().zip(&good_q).enumerate() {
            if vb.len() + qb.len() > 3000 {
                continue;
            }
            query(
                &mut c,
                &format!(
                    "insert into tv values ({i}, {}::tsvector, {}::tsquery)",
                    quote(vl),
                    quote(ql)
                ),
            );
            want.push((vb.clone(), qb.clone()));
            let mut sb = &v::tsvectorsend(vb)[..];
            ck.check(
                &mut c,
                &format!("select {}::tsvector", quote(vl)),
                vout(v::tsvectorrecv(&mut sb)),
            );
        }
        let rows = query(
            &mut c,
            "select encode(t_data, 'hex') from generate_series(0, (pg_relation_size('tv') / 8192)::int - 1) b, \
             heap_page_items(get_raw_page('tv', b)) order by b, lp",
        );
        assert!(!rows.starts_with("ERROR"), "{rows}");
        for (line, (vb, qb)) in rows.lines().zip(&want) {
            let bytes: Vec<u8> = (0..line.len() / 2)
                .map(|k| u8::from_str_radix(&line[2 * k..2 * k + 2], 16).unwrap())
                .collect();
            let mut rest = &bytes[4..];
            let mut take = |align: bool| -> Vec<u8> {
                if rest[0] & 1 == 1 {
                    let n = (rest[0] >> 1) as usize;
                    let d = rest[1..n].to_vec();
                    rest = &rest[n..];
                    d
                } else {
                    let skip = if align {
                        (4 - (bytes.len() - rest.len()) % 4) % 4
                    } else {
                        0
                    };
                    let r2 = &rest[skip..];
                    let n = u32::from_le_bytes(r2[..4].try_into().unwrap()) as usize >> 2;
                    let d = r2[4..n].to_vec();
                    rest = &r2[n..];
                    d
                }
            };
            let dv = take(false);
            let dq = take(true);
            ck.checked += 1;
            if dv != *vb || dq != *qb {
                ck.fails.push(format!(
                    "on-disk bytes differ: tsvector {} vs ours {}; tsquery {} vs ours {}",
                    hex(&dv),
                    hex(vb),
                    hex(&dq),
                    hex(qb)
                ));
            }
        }
    }
    ck.finish("literals");
}

/// Documents and queries through configurations, matching, ranking,
/// headlines.
#[test]
fn configs_against_stock() {
    let (Some(mut c), Some(ts)) = (stock(), Ts::new()) else {
        eprintln!("skipping: stock server or tsearch_data not found");
        return;
    };
    let mut ck = Checker::new();
    let mut r = rng(2);
    let cfgs = [
        "english", "simple", "german", "russian", "french", "spanish",
    ];
    for _ in 0..rounds() {
        for _ in 0..20 {
            let cname = if r.chance(2) {
                "english"
            } else {
                r.pick(&cfgs)
            };
            let cfg = ts.cfg(cname);
            let d = doc(&mut r);
            let mut n = vec![];
            let vec = types::tsearch::config::to_tsvector(&cfg, d.as_bytes(), &mut n);
            ck.check(
                &mut c,
                &format!("select to_tsvector('{cname}', {})", quote(&d)),
                vout(vec.clone()),
            );
            let Ok(vec) = vec else { continue };
            // queries
            let q0 = tsquery_lit(&mut r, 3);
            let qs = [
                ("to_tsquery", mangle(&mut r, &q0)),
                ("plainto_tsquery", doc(&mut r)),
                ("phraseto_tsquery", doc(&mut r)),
                ("websearch_to_tsquery", web_lit(&mut r)),
            ];
            for (f, s) in qs {
                let ours = match f {
                    "to_tsquery" => types::tsearch::config::to_tsquery(&cfg, s.as_bytes(), &mut n),
                    "plainto_tsquery" => {
                        types::tsearch::config::plainto_tsquery(&cfg, s.as_bytes(), &mut n)
                    }
                    "phraseto_tsquery" => {
                        types::tsearch::config::phraseto_tsquery(&cfg, s.as_bytes(), &mut n)
                    }
                    _ => types::tsearch::config::websearch_to_tsquery(&cfg, s.as_bytes(), &mut n),
                };
                let call = format!("{f}('{cname}', {})", quote(&s));
                ck.check(&mut c, &format!("select {call}"), qout(ours.clone()));
                let Ok(qb) = ours else { continue };
                let tv = format!("to_tsvector('{cname}', {})", quote(&d));
                let m = exec::ts_match_vq(&vec, &qb);
                let method = r.below(64) as i32;
                let rk = rank::calc_rank(&rank::DEFAULT_WEIGHTS, &vec, &qb, method);
                let cd = rank::calc_rank_cd(&rank::DEFAULT_WEIGHTS, &vec, &qb, method).unwrap();
                ck.check(
                    &mut c,
                    &format!("select {tv} @@ {call}, ts_rank({tv}, {call}, {method}), ts_rank_cd({tv}, {call}, {method})"),
                    format!("{}|{}|{}", if m { "t" } else { "f" }, f4(rk), f4(cd)),
                );
                if r.chance(3) {
                    let opts = [
                        "",
                        "MaxWords=7, MinWords=3",
                        "MaxFragments=2, MaxWords=5, MinWords=2",
                        "HighlightAll=true",
                        "StartSel=<<, StopSel=>>, ShortWord=1",
                        "MaxFragments=1, FragmentDelimiter=' ... '",
                        "MinWords=10, MaxWords=5",
                    ];
                    let o = r.pick(&opts);
                    let ours = types::tsearch::config::ts_headline(
                        &cfg,
                        d.as_bytes(),
                        &qb,
                        (!o.is_empty()).then_some(o.as_bytes()),
                        &mut n,
                    );
                    let sql = if o.is_empty() {
                        format!("select ts_headline('{cname}', {}, {call})", quote(&d))
                    } else {
                        format!(
                            "select ts_headline('{cname}', {}, {call}, {})",
                            quote(&d),
                            quote(o)
                        )
                    };
                    ck.check(&mut c, &sql, ours.map_or_else(|e| err(&e), |b| txt(&b)));
                }
            }
            // a weighted, concatenated vector
            let w = r.pick(&["A", "B", "C", "D"]).as_bytes()[0];
            let d2 = doc(&mut r);
            let v2 = types::tsearch::config::to_tsvector(&cfg, d2.as_bytes(), &mut n).unwrap();
            let cat = v::concat(&v::setweight(&vec, w).unwrap(), &v2).unwrap();
            let ql = tsquery_lit(&mut r, 3);
            if let Ok(qb) = q::tsqueryin(&ql) {
                let tv = format!(
                    "(setweight(to_tsvector('{cname}', {}), '{}') || to_tsvector('{cname}', {}))",
                    quote(&d),
                    w as char,
                    quote(&d2)
                );
                let method = r.below(64) as i32;
                let ws = "'{0.1, 0.3, 0.6, 0.9}'";
                let wsv = [0.1f32, 0.3, 0.6, 0.9];
                ck.check(
                    &mut c,
                    &format!("select {tv}, {tv} @@ {0}::tsquery, ts_rank({ws}, {tv}, {0}::tsquery, {method}), ts_rank_cd({ws}, {tv}, {0}::tsquery, {method})", quote(&ql)),
                    format!(
                        "{}|{}|{}|{}",
                        v::tsvectorout(&cat),
                        if exec::ts_match_vq(&cat, &qb) { "t" } else { "f" },
                        f4(rank::calc_rank(&wsv, &cat, &qb, method)),
                        f4(rank::calc_rank_cd(&wsv, &cat, &qb, method).unwrap())
                    ),
                );
            }
        }
    }
    ck.finish("configs");
}

/// tsvector/tsquery operators and functions.
#[test]
fn ops_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("skipping: stock server not running on port 54320");
        return;
    };
    let mut ck = Checker::new();
    let mut r = rng(3);
    for _ in 0..rounds() * 4 {
        let good_v = |r: &mut Rng| loop {
            let l = tsvector_lit(r);
            if let Ok(b) = v::tsvectorin(&l) {
                return (l, b);
            }
        };
        let ((a, va), (b, vb)) = (good_v(&mut r), good_v(&mut r));
        let good_q = |r: &mut Rng| loop {
            let l = tsquery_lit(r, 3);
            if let Ok(b) = q::tsqueryin(&l) {
                return (l, b);
            }
        };
        let ((qa, xa), (qb, xb)) = (good_q(&mut r), good_q(&mut r));
        let (sa, sb) = (
            format!("{}::tsvector", quote(&a)),
            format!("{}::tsvector", quote(&b)),
        );
        let (sqa, sqb) = (
            format!("{}::tsquery", quote(&qa)),
            format!("{}::tsquery", quote(&qb)),
        );
        let bo = |x: bool| if x { "t" } else { "f" };
        ck.check(
            &mut c,
            &format!("select {sa} || {sb}, {sa} < {sb}, {sa} = {sb}, {sa} @@ {sqa}, {sqa} @@ {sa}"),
            format!(
                "{}|{}|{}|{}|{}",
                v::tsvectorout(&v::concat(&va, &vb).unwrap()),
                bo(v::tsvector_cmp(&va, &vb) < 0),
                bo(v::tsvector_cmp(&va, &vb) == 0),
                bo(exec::ts_match_vq(&va, &xa)),
                bo(exec::ts_match_vq(&va, &xa)),
            ),
        );
        let d = r.below(4) as i32;
        ck.check(
            &mut c,
            &format!("select {sqa} && {sqb}, {sqa} || {sqb}, !! {sqa}, {sqa} <-> {sqb}, tsquery_phrase({sqa}, {sqb}, {d}), {sqa} < {sqb}, {sqa} = {sqb}, {sqa} @> {sqb}, numnode({sqa} && {sqb})"),
            format!(
                "{}|{}|{}|{}|{}|{}|{}|{}|{}",
                q::tsqueryout(&q::tsquery_and(&xa, &xb).unwrap()),
                q::tsqueryout(&q::tsquery_or(&xa, &xb).unwrap()),
                q::tsqueryout(&q::tsquery_not(&xa).unwrap()),
                q::tsqueryout(&q::tsquery_phrase(&xa, &xb).unwrap()),
                q::tsqueryout(&q::tsquery_phrase_distance(&xa, &xb, d).unwrap()),
                bo(q::tsquery_cmp(&xa, &xb) < 0),
                bo(q::tsquery_cmp(&xa, &xb) == 0),
                bo(q::tsq_mcontains(&xa, &xb)),
                q::numnode(&q::tsquery_and(&xa, &xb).unwrap()),
            ),
        );
        ck.check(
            &mut c,
            &format!("select tsquerysend({sqa} && {sqb}), tsquerysend(!! {sqa})"),
            format!(
                "{}|{}",
                hex(&q::tsquerysend(&q::tsquery_and(&xa, &xb).unwrap())),
                hex(&q::tsquerysend(&q::tsquery_not(&xa).unwrap()))
            ),
        );
        // ts_rewrite with a sub-query of the other
        let sub = tsquery_lit(&mut r, 2);
        let tgt = tsquery_lit(&mut r, 1);
        if let (Ok(xs), Ok(xt)) = (q::tsqueryin(&sub), q::tsqueryin(&tgt)) {
            let ours = q::tsquery_rewrite(&q::tsquery_and(&xa, &xt).unwrap(), &xt, &xs);
            ck.check(
                &mut c,
                &format!(
                    "select ts_rewrite({sqa} && {0}::tsquery, {0}::tsquery, {1}::tsquery)",
                    quote(&tgt),
                    quote(&sub)
                ),
                qout(ours),
            );
        }
        let w = r.pick(&["A", "B", "C", "D", "a", "x"]).to_string();
        let lex: Vec<String> = a
            .split_whitespace()
            .take(3)
            .map(|s| s.trim_matches('\'').to_string())
            .collect();
        let arr = format!(
            "ARRAY[{}]::text[]",
            lex.iter().map(|x| quote(x)).collect::<Vec<_>>().join(",")
        );
        let arr_d = types::array::Array::from_items(
            25,
            lex.iter()
                .map(|x| Some(Datum::from_bytes(x.as_bytes().to_vec())))
                .collect(),
        )
        .encode(&types::json::builtin_elem(25).unwrap());
        let wd = w.as_bytes()[0];
        let filt = types::array::Array::from_items(
            18,
            vec![Some(Datum::from_char(b"ab"[r.below(2) as usize]))],
        )
        .encode(&types::array::Elem {
            typ: 18,
            len: 1,
            byval: true,
            align: b'c',
            delim: b',',
        });
        let fc = types::array::Array::decode(
            filt.as_bytes(),
            &types::array::Elem {
                typ: 18,
                len: 1,
                byval: true,
                align: b'c',
                delim: b',',
            },
        )
        .unwrap()
        .items[0]
            .clone()
            .unwrap()
            .as_char() as char;
        ck.check(
            &mut c,
            &format!("select setweight({sa}, {0}), setweight({sa}, {0}, {arr}), ts_delete({sa}, {arr}), ts_filter({sa}, '{{{fc}}}'), tsvector_to_array({sa}), array_to_tsvector(tsvector_to_array({sa}))", quote(&w)),
            match (v::setweight(&va, wd), v::setweight_by_filter(&va, wd, arr_d.as_bytes())) {
                (Ok(x), Ok(y)) => format!(
                    "{}|{}|{}|{}|{}|{}",
                    v::tsvectorout(&x),
                    v::tsvectorout(&y),
                    v::tsvectorout(&v::delete_arr(&va, arr_d.as_bytes()).unwrap()),
                    vout(v::filter(&va, filt.as_bytes())),
                    types::array::array_out(v::to_array(&va).as_bytes(), &types::json::builtin_elem(25).unwrap(), &mut |x| Ok(txt(x.as_bytes()))).unwrap(),
                    v::tsvectorout(&v::array_to_tsvector(v::to_array(&va).as_bytes()).unwrap()),
                ),
                (Err(e), _) | (_, Err(e)) => err(&e),
            },
        );
    }
    ck.finish("ops");
}

/// Every snowball stemmer through ts_lexize.
#[test]
fn stemmers_against_stock() {
    let (Some(mut c), Some(ts)) = (stock(), Ts::new()) else {
        eprintln!("skipping: stock server or tsearch_data not found");
        return;
    };
    let mut ck = Checker::new();
    let mut r = rng(4);
    let letters: &[&str] = &[
        "a", "e", "i", "o", "u", "y", "s", "t", "n", "r", "l", "d", "m", "k", "g", "h", "v", "j",
        "ä", "ö", "ü", "ß", "é", "è", "ê", "à", "ç", "ñ", "ı", "ş", "ğ", "å", "ø", "æ", "õ", "а",
        "е", "и", "о", "у", "я", "ь", "ы", "н", "т", "с", "в", "к", "л", "ов", "ами", "ά", "ο",
        "ς", "ι", "α", "ε", "ν", "ب", "ا", "ل", "ت", "ي", "ն", "ի", "ա", "ு", "க", "ि", "क", "ा",
        "ן", "ער", "ā", "ī", "ą", "ę", "ł", "ż", "ő", "ű", "č", "š", "ž", "ș", "ț",
    ];
    let suffixes: &[&str] = &[
        "ing",
        "ed",
        "ly",
        "ness",
        "ation",
        "ement",
        "ungen",
        "heit",
        "lich",
        "ment",
        "ait",
        "aient",
        "ción",
        "mente",
        "ovat",
        "ssa",
        "ista",
        "lar",
        "ler",
        "ları",
        "ости",
        "ами",
        "ость",
        "ями",
        "ения",
        "ών",
        "ية",
        "ات",
        "ում",
        "கள்",
        "ाओं",
        "ane",
        "ene",
        "het",
        "ende",
    ];
    for &(lang, _) in types::tsearch::config::SNOWBALL_CONFIGS {
        let oid = ts.cache.data.dict_oid(&format!("{lang}_stem")).unwrap();
        let dict = ts.cache.dictionary(oid).unwrap();
        for _ in 0..rounds() * 8 {
            let mut w = String::new();
            if r.chance(2) {
                w.push_str(&r.pick(WORDS).to_lowercase());
            } else {
                for _ in 0..r.below(8) + 1 {
                    w.push_str(r.pick(letters));
                }
            }
            if r.chance(2) {
                w.push_str(r.pick(suffixes));
            }
            let ours = match types::tsearch::dict::ts_lexize(&dict, w.as_bytes()) {
                Ok(None) => "NULL".to_string(),
                Ok(Some(l)) => {
                    let e = types::json::builtin_elem(25).unwrap();
                    let a = types::array::Array::from_items(
                        25,
                        l.into_iter().map(|x| Some(Datum::from_bytes(x))).collect(),
                    )
                    .encode(&e);
                    types::array::array_out(a.as_bytes(), &e, &mut |x| Ok(txt(x.as_bytes())))
                        .unwrap()
                }
                Err(e) => err(&e),
            };
            ck.check(
                &mut c,
                &format!("select ts_lexize('{lang}_stem', {})", quote(&w)),
                ours,
            );
        }
    }
    ck.finish("stemmers");
}

/// json/jsonb documents through to_tsvector, jsonb_to_tsvector with
/// flags, and ts_headline.
#[test]
fn json_against_stock() {
    let (Some(mut c), Some(ts)) = (stock(), Ts::new()) else {
        eprintln!("skipping: stock server or tsearch_data not found");
        return;
    };
    use types::tsearch::config as tc;
    let mut ck = Checker::new();
    let mut r = rng(5);
    fn jdoc(r: &mut Rng, depth: u32) -> String {
        let s = |r: &mut Rng| {
            let d = doc(r);
            let mut out = String::new();
            types::json::lex::escape_json(&mut out, &d);
            out
        };
        if depth == 0 || r.chance(3) {
            return match r.below(5) {
                0 => format!("{}", r.below(1000)),
                1 => r.pick(&["true", "false", "null", "1.5e3"]).to_string(),
                _ => s(r),
            };
        }
        if r.chance(2) {
            let n = r.below(4);
            let items: Vec<String> = (0..n).map(|_| jdoc(r, depth - 1)).collect();
            format!("[{}]", items.join(", "))
        } else {
            let n = r.below(4);
            let items: Vec<String> = (0..n)
                .map(|_| format!("{}: {}", s(r), jdoc(r, depth - 1)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
    let flagsets = [
        "\"all\"",
        "\"key\"",
        "\"string\"",
        "[\"numeric\", \"boolean\"]",
        "[\"string\", \"key\"]",
        "\"bogus\"",
        "[1]",
        "{}",
    ];
    for _ in 0..rounds() * 3 {
        let cname = r.pick(&["english", "simple"]);
        let cfg = ts.cfg(cname);
        let j = jdoc(&mut r, 3);
        let Ok(jb) = types::jsonb::jsonb_in(&j, 2048, "UTF8") else {
            continue;
        };
        let jv = |x: Result<Vec<Vec<u8>>>| {
            x.and_then(|v| tc::values_to_tsvector(&cfg, &v, &mut Vec::new()))
        };
        ck.check(
            &mut c,
            &format!(
                "select to_tsvector('{cname}', {0}::jsonb), to_tsvector('{cname}', {0}::json)",
                quote(&j)
            ),
            format!(
                "{}|{}",
                vout(jv(tc::jsonb_values(&jb, tc::JTI_STRING))),
                vout(jv(tc::json_values(j.as_bytes(), tc::JTI_STRING)))
            ),
        );
        let fl = r.pick(&flagsets);
        let flb = types::jsonb::jsonb_in(fl, 2048, "UTF8").unwrap();
        let ours = tc::jsonb_index_flags(&flb).and_then(|f| {
            Ok((
                v::tsvectorout(&jv(tc::jsonb_values(&jb, f))?),
                v::tsvectorout(&jv(tc::json_values(j.as_bytes(), f))?),
            ))
        });
        ck.check(
            &mut c,
            &format!("select jsonb_to_tsvector('{cname}', {0}::jsonb, {1}), json_to_tsvector('{cname}', {0}::json, {1})", quote(&j), quote(fl)),
            ours.map_or_else(|e| err(&e), |(a, b)| format!("{a}|{b}")),
        );
        let ql = tsquery_lit(&mut r, 2);
        if let Ok(qb) = q::tsqueryin(&ql) {
            let o = r.pick(&[
                "",
                "MaxWords=4, MinWords=2",
                "HighlightAll=1",
                "MaxFragments=1",
            ]);
            let ob = (!o.is_empty()).then_some(o.as_bytes());
            let hj = tc::jsonb_headline(&cfg, &jb, &qb, ob).map(|b| types::jsonb::jsonb_out(&b));
            let hjt = tc::json_headline(&cfg, j.as_bytes(), &qb, ob).map(|b| txt(&b));
            let tail = if o.is_empty() {
                String::new()
            } else {
                format!(", {}", quote(o))
            };
            ck.check(
                &mut c,
                &format!("select ts_headline('{cname}', {0}::jsonb, {1}::tsquery{tail}), ts_headline('{cname}', {0}::json, {1}::tsquery{tail})", quote(&j), quote(&ql)),
                match (hj, hjt) {
                    (Ok(a), Ok(b)) => format!("{a}|{b}"),
                    (Err(e), _) | (_, Err(e)) => err(&e),
                },
            );
        }
    }
    ck.finish("json");
}
