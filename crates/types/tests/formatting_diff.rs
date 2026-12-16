//! Randomized differential test of formatting.c (`to_char`, `to_number`,
//! `to_date`, `to_timestamp`) against the shared stock 19.0 server: random
//! pictures and values, comparing the output text or the full error
//! (SQLSTATE, message, detail, hint).
//!
//! Needs the stock server (`scripts/stock-server.sh start`) and its tzdata,
//! so it is ignored by default:
//! `cargo test -p types --test formatting_diff -- --ignored`.
//! `FORMATTING_DIFF_N` sets the cases per kind (default 3000),
//! `FORMATTING_DIFF_SEED` the seed.

use std::sync::Arc;

use difftest::client::{Client, Config};
use types::datetime::timestamp::*;
use types::datetime::*;
use types::formatting::*;
use types::locale::Locale;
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
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo + 1) as u64) as i64
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
    fn digits(&mut self, max: u64) -> String {
        let n = 1 + self.below(max);
        (0..n)
            .map(|_| (b'0' + self.below(10) as u8) as char)
            .collect()
    }
    /// A picture of 1..=n tokens.
    fn picture(&mut self, tokens: &[&str], n: u64) -> String {
        (0..1 + self.below(n)).map(|_| self.pick(tokens)).collect()
    }
    fn numeric(&mut self) -> String {
        match self.below(30) {
            0 => return "NaN".into(),
            1 => return "Infinity".into(),
            2 => return "-Infinity".into(),
            3 => return "0".into(),
            _ => {}
        }
        let sign = if self.below(2) == 0 { "-" } else { "" };
        let int = match self.below(4) {
            0 => "0".to_string(),
            1 => self.digits(3),
            2 => self.digits(8),
            _ => self.digits(25),
        };
        match self.below(3) {
            0 => format!("{sign}{int}"),
            1 => format!("{sign}{int}.{}", self.digits(4)),
            _ => format!("{sign}{int}.{}", self.digits(20)),
        }
    }
    fn ts(&mut self) -> String {
        match self.below(40) {
            0 => return "infinity".into(),
            1 => return "-infinity".into(),
            _ => {}
        }
        let year = match self.below(8) {
            0 => self.range(1, 4713),
            1 => self.range(200000, 294276),
            2 => self.range(1, 999),
            _ => self.range(1900, 2100),
        };
        let bc = self.below(8) == 0;
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:06}{}",
            year,
            self.range(1, 12),
            self.range(1, 28),
            self.below(24),
            self.below(60),
            self.below(60),
            self.below(1_000_000),
            if bc { " BC" } else { "" }
        )
    }
    fn iv(&mut self) -> String {
        if self.below(40) == 0 {
            return "infinity".into();
        }
        let sign = |r: &mut Rng| if r.below(3) == 0 { "-" } else { "" };
        format!(
            "{}{} years {}{} mons {}{} days {}{}:{:02}:{:02}.{:06}",
            sign(self),
            self.below(3000),
            sign(self),
            self.below(30),
            sign(self),
            self.below(100),
            sign(self),
            self.below(100),
            self.below(60),
            self.below(60),
            self.below(1_000_000)
        )
    }
    /// A mostly-valid number picture (random tokens 1 in 5).
    fn num_picture(&mut self) -> String {
        match self.below(10) {
            0 => return self.picture(NUM_TOKENS, 10),
            1 => return self.pick(&["RN", "rn", "FMRN", "fmrn", "RNth"]).into(),
            _ => {}
        }
        let mut s = String::new();
        s += self.pick(&[
            "", "", "", "FM", "S", "MI", "PL", "SG", "L", "FMS", "fm", "B",
        ]);
        for _ in 0..self.below(12) {
            s += self.pick(&["9", "9", "9", "0", "G", ",", "9", "0", " "]);
        }
        if self.below(2) == 0 {
            s += self.pick(&[".", "D", "V"]);
            for _ in 0..self.below(10) {
                s += self.pick(&["9", "9", "0"]);
            }
        }
        s += self.pick(&[
            "", "", "", "S", "MI", "PL", "PR", "TH", "th", "EEEE", "SG", "\"lit\"",
        ]);
        s
    }
    /// A mostly-coherent date/time picture.
    fn dch_picture(&mut self) -> String {
        if self.below(4) == 0 {
            return self.picture(DCH_TOKENS, 8);
        }
        let mut s = String::new();
        for _ in 0..1 + self.below(6) {
            s += self.pick(&["", "", "", "FM", "TM", "FX "]);
            s += self.pick(&[
                "YYYY",
                "YY",
                "Y,YYY",
                "MM",
                "Mon",
                "Month",
                "DD",
                "DDD",
                "Dy",
                "HH24",
                "HH12",
                "MI",
                "SS",
                "MS",
                "US",
                "FF3",
                "AM",
                "BC",
                "TZ",
                "TZH:TZM",
                "OF",
                "J",
                "CC",
                "IYYY-IW-ID",
                "WW",
                "RM",
                "SSSS",
                "Q",
            ]);
            s += self.pick(&["", "", "TH", "th"]);
            s += self.pick(&["-", " ", ":", "/", "", ".", "  "]);
        }
        s
    }
    /// Mutate a string: drop, duplicate or insert a character.
    fn mutate(&mut self, s: &str) -> String {
        let mut c: Vec<char> = s.chars().collect();
        for _ in 0..self.below(3) {
            let i = self.below(c.len() as u64 + 1) as usize;
            match self.below(3) {
                0 if i < c.len() => {
                    c.remove(i);
                }
                1 if i < c.len() => c.insert(i, c[i]),
                _ => c.insert(
                    i,
                    self.pick(&["-", " ", "0", "9", "x", ":", "+"])
                        .chars()
                        .next()
                        .unwrap(),
                ),
            }
        }
        c.into_iter().collect()
    }
}

const NUM_TOKENS: &[&str] = &[
    "9", "9", "9", "9", "0", "0", ".", ",", "D", "G", "S", "PR", "MI", "PL", "SG", "L", "FM", "TH",
    "th", "V", "EEEE", "eeee", "RN", "rn", "B", " ", "x", "\"q\"", "\\\"", "fm", "s", "é",
];
const DCH_TOKENS: &[&str] = &[
    "YYYY", "YYY", "YY", "Y", "Y,YYY", "IYYY", "IYY", "IY", "I", "MM", "MON", "Mon", "mon",
    "MONTH", "Month", "month", "DD", "DDD", "D", "DAY", "Day", "day", "DY", "Dy", "dy", "IDDD",
    "ID", "IW", "WW", "W", "Q", "CC", "J", "RM", "rm", "HH", "HH12", "HH24", "MI", "SS", "MS",
    "US", "FF1", "FF2", "FF3", "FF4", "FF5", "FF6", "SSSS", "SSSSS", "AM", "PM", "A.M.", "p.m.",
    "am", "AD", "BC", "B.C.", "a.d.", "TZ", "tz", "TZH", "TZM", "OF", "FM", "TM", "TH", "th", "FX",
    "SP", "-", "-", "/", ":", " ", " ", ".", ",", "\"lit\"", "x", "日", "\\\"", "9",
];
const ZONES: &[&str] = &[
    "UTC",
    "America/New_York",
    "Europe/London",
    "Asia/Kolkata",
    "Australia/Lord_Howe",
    "America/Caracas",
    "Europe/Moscow",
];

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

/// One value, `NULL`, or `ERROR <sqlstate>: <message> | <detail> | <hint>`.
fn query(c: &mut Client, sql: &str) -> String {
    let o = c.run(sql, None, false, false);
    assert!(o.lost.is_none(), "lost connection on {sql}: {:?}", o.lost);
    let mut out = None;
    for m in o.msgs {
        match m {
            B::DataRow(cols) if out.is_none() => {
                out = Some(
                    cols.into_iter()
                        .map(|c| c.map_or("NULL".into(), |v| String::from_utf8(v).unwrap()))
                        .collect::<Vec<_>>()
                        .join("|"),
                );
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
fn text(r: Result<Vec<u8>>) -> String {
    r.map(|b| String::from_utf8(b).unwrap()).unwrap_or_else(err)
}
fn opt_text(r: Result<Option<Vec<u8>>>) -> String {
    match r {
        Ok(None) => "NULL".into(),
        r => text(r.map(Option::unwrap)),
    }
}
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

#[test]
#[ignore]
fn random_against_stock() {
    let Some(mut c) = stock() else {
        panic!("stock server not running on port 54320");
    };
    let dir = TzDb::find_dir().expect("stock tzdata");
    let tzdb = Arc::new(TzDb::new(dir));
    let n: usize = std::env::var("FORMATTING_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3000);
    let seed = std::env::var("FORMATTING_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x7fc4_9e1d_u64);
    let mut rng = Rng(seed | 1);
    let mut checked = 0;
    let mut fails = vec![];
    let mut check = |what: String, ours: String, theirs: String| {
        checked += 1;
        if std::env::var("SHOW_CASES").is_ok() {
            eprintln!("{what} => {theirs}");
        }
        if ours != theirs {
            fails.push(format!("{what}\n  stock: {theirs}\n  ours:  {ours}"));
        }
    };
    query(&mut c, "set datestyle = 'ISO, MDY'");

    // numbers
    for _ in 0..n {
        let pic = rng.num_picture();
        let v = rng.numeric();
        let num = numeric_in(&v, -1).unwrap();
        let q = |e: String| format!("select to_char({e}, {})", lit(&pic));
        let p = pic.as_bytes();
        check(
            format!("to_char({v}::numeric, {pic:?})"),
            text(numeric_to_char(&num, p, &Locale::default())),
            query(&mut c, &q(format!("{}::numeric", lit(&v)))),
        );
        if let Ok(f) = float8in(&v) {
            check(
                format!("to_char({v}::float8, {pic:?})"),
                text(float8_to_char(f, p, &Locale::default())),
                query(&mut c, &q(format!("{}::float8", lit(&v)))),
            );
        }
        if let Ok(f) = float4in(&v) {
            check(
                format!("to_char({v}::float4, {pic:?})"),
                text(float4_to_char(f, p, &Locale::default())),
                query(&mut c, &q(format!("{}::float4", lit(&v)))),
            );
        }
        if let Ok(i) = numeric_int8(&num) {
            check(
                format!("to_char({i}::int8, {pic:?})"),
                text(int8_to_char(i, p, &Locale::default())),
                query(&mut c, &q(format!("{i}::int8"))),
            );
            if let Ok(i) = i32::try_from(i) {
                check(
                    format!("to_char({i}::int4, {pic:?})"),
                    text(int4_to_char(i, p, &Locale::default())),
                    query(&mut c, &q(format!("{i}::int4"))),
                );
            }
        }
        // to_number of what to_char printed (or of noise)
        let input = match rng.below(3) {
            0 => rng.mutate(&text(numeric_to_char(&num, p, &Locale::default()))),
            1 => rng.picture(
                &[
                    "1", "2", "9", "0", "-", "+", ".", ",", " ", "<", ">", "x", "MC", "XIV", "th",
                ],
                12,
            ),
            _ => text(numeric_to_char(&num, p, &Locale::default())),
        };
        let pic2 = if rng.below(2) == 0 {
            pic.clone()
        } else {
            rng.num_picture()
        };
        let ours = opt_text(
            numeric_to_number(input.as_bytes(), pic2.as_bytes(), &Locale::default())
                .map(|o| o.map(|b| numeric_out(&b).into_bytes())),
        );
        check(
            format!("to_number({input:?}, {pic2:?})"),
            ours,
            query(
                &mut c,
                &format!("select to_number({}, {})", lit(&input), lit(&pic2)),
            ),
        );
    }

    // edge cases: overflow paths (wrapping in C) and extreme values
    {
        let cfg = DateTimeConfig::from_gucs(
            tzdb.clone(),
            AbbrevTable::default_set(),
            "ISO, MDY",
            "postgres",
            "UTC",
        );
        query(&mut c, "set timezone = 'UTC'");
        let ivs = [
            "178000000 years",
            "-178000000 years -11 mons",
            "-2147483648 days",
            "2147483647 days -2562047788 hours",
        ];
        for i in ivs {
            let pic = "IYYY IW IDDD J WW W YYYY Y,YYY CC Q RM DDD DD MM HH HH24 SSSS FF6 THth";
            let iv = interval_in(i, -1, &cfg).unwrap();
            check(
                format!("to_char({i}::interval)"),
                opt_text(interval_to_char(
                    iv,
                    pic.as_bytes(),
                    &DateTimeConfig::default(),
                )),
                query(
                    &mut c,
                    &format!("select to_char({}::interval, {})", lit(i), lit(pic)),
                ),
            );
        }
        let parse = [
            ("99999999999", "FMYYYY"),
            ("2147483647", "FMJ"),
            ("2147483647", "FMIW"),
            ("-2147483648 1", "FMIW ID"),
            ("2000 2147483647", "YYYY FMDDD"),
            ("2147483647", "FMDDD"),
            ("2000 2147483647", "YYYY FMMS"),
            ("2000 999999999", "YYYY FMUS"),
            ("1,999999", "Y,YYY"),
            ("2147483,647", "Y,YYY"),
            ("99999999999999999999,000", "Y,YYY"),
            ("2147483647", "FMCC"),
            ("-2147483648", "FMCC"),
            ("2147483647 47", "FMCC YY"),
            ("-2147483647 47 BC", "FMCC YY BC"),
            ("2000 -2147483648", "YYYY FMWW"),
            ("2000 2147483647", "YYYY FMW"),
            ("2000 -5", "IYYY FMIDDD"),
            ("2147483647", "FMIYYY"),
            ("1 -2147483648", "IYYY FMIW"),
            ("13 PM", "HH PM"),
            ("2020 99999999999999999999", "YYYY FMDD"),
            ("12:00 +16", "HH24:MI TZH"),
            ("12:00 -15:59", "HH24:MI OF"),
            ("12:00 PST", "HH24:MI TZ"),
            ("12:00 xyz", "HH24:MI TZ"),
            ("2020-01-01 12:00 America/New_York", "YYYY-MM-DD HH24:MI TZ"),
        ];
        for (s, p) in parse {
            check(
                format!("to_timestamp({s:?}, {p:?})"),
                to_timestamp(s.as_bytes(), p.as_bytes(), &cfg)
                    .and_then(|v| timestamptz_out(v, &cfg))
                    .unwrap_or_else(err),
                query(
                    &mut c,
                    &format!("select to_timestamp({}, {})", lit(s), lit(p)),
                ),
            );
        }
        let nums: &[(&str, &str)] = &[
            ("1e300", "9.99EEEE"),
            ("1e300", "9999"),
            ("1e-300", "9.99999999999999999999999EEEE"),
            ("12", "9V99999999999999999999"),
            ("2147483647", "V9"),
            ("12", "9V9999999999"),
            ("-0", "9.99"),
            ("0.5", "9"),
            ("2.5", "9"),
            ("1e15", "9999999999999999.99"),
        ];
        for (v, p) in nums {
            let q = |t: &str| format!("select to_char({}::{t}, {})", lit(v), lit(p));
            let f = float8in(v).unwrap();
            check(
                format!("to_char({v}::float8, {p:?})"),
                text(float8_to_char(f, p.as_bytes(), &Locale::default())),
                query(&mut c, &q("float8")),
            );
            if let Ok(f) = float4in(v) {
                check(
                    format!("to_char({v}::float4, {p:?})"),
                    text(float4_to_char(f, p.as_bytes(), &Locale::default())),
                    query(&mut c, &q("float4")),
                );
            }
            let num = numeric_in(v, -1).unwrap();
            check(
                format!("to_char({v}::numeric, {p:?})"),
                text(numeric_to_char(&num, p.as_bytes(), &Locale::default())),
                query(&mut c, &q("numeric")),
            );
            if let Ok(i) = int8in(v) {
                check(
                    format!("to_char({v}::int8, {p:?})"),
                    text(int8_to_char(i, p.as_bytes(), &Locale::default())),
                    query(&mut c, &q("int8")),
                );
            }
            if let Ok(i) = int4in(v) {
                check(
                    format!("to_char({v}::int4, {p:?})"),
                    text(int4_to_char(i, p.as_bytes(), &Locale::default())),
                    query(&mut c, &q("int4")),
                );
            }
        }
        for (s, p) in [
            ("12345678901234567890123", "99999999999999999999999V99"),
            ("", "9"),
            (" ", "9"),
            ("1", "S"),
            ("MMMM", "RN"),
            ("1.2.3", "9.9.9"),
            ("<12>", "99PR"),
        ] {
            check(
                format!("to_number({s:?}, {p:?})"),
                opt_text(
                    numeric_to_number(s.as_bytes(), p.as_bytes(), &Locale::default())
                        .map(|o| o.map(|b| numeric_out(&b).into_bytes())),
                ),
                query(&mut c, &format!("select to_number({}, {})", lit(s), lit(p))),
            );
        }
    }

    // dates and times, per zone
    for zone in ZONES {
        query(&mut c, &format!("set timezone = {}", lit(zone)));
        let cfg = DateTimeConfig::from_gucs(
            tzdb.clone(),
            AbbrevTable::default_set(),
            "ISO, MDY",
            "postgres",
            zone,
        );
        for _ in 0..n / ZONES.len() + 1 {
            let pic = rng.dch_picture();
            let p = pic.as_bytes();
            let t = rng.ts();
            let q = |e: String| format!("select to_char({e}, {})", lit(&pic));
            if let Ok(ts) = timestamp_in(&t, -1, &cfg) {
                check(
                    format!("to_char({t}::timestamp, {pic:?})"),
                    opt_text(timestamp_to_char(ts, p, &DateTimeConfig::default())),
                    query(&mut c, &q(format!("{}::timestamp", lit(&t)))),
                );
            }
            let tz_out = timestamptz_in(&t, -1, &cfg).map(|ts| timestamptz_to_char(ts, p, &cfg));
            if let Ok(r) = tz_out {
                check(
                    format!("[{zone}] to_char({t}::timestamptz, {pic:?})"),
                    opt_text(r),
                    query(&mut c, &q(format!("{}::timestamptz", lit(&t)))),
                );
            }
            let i = rng.iv();
            if let Ok(iv) = interval_in(&i, -1, &cfg) {
                check(
                    format!("to_char({i}::interval, {pic:?})"),
                    opt_text(interval_to_char(iv, p, &DateTimeConfig::default())),
                    query(&mut c, &q(format!("{}::interval", lit(&i)))),
                );
            }
            // parse back what stock printed, maybe damaged, maybe with
            // another picture
            let printed = query(&mut c, &q(format!("{}::timestamptz", lit(&t))));
            let input = if printed.starts_with("ERROR") || printed == "NULL" {
                rng.mutate(&t)
            } else if rng.below(3) == 0 {
                rng.mutate(&printed)
            } else {
                printed
            };
            let pic2 = if rng.below(4) == 0 {
                rng.mutate(&pic)
            } else {
                pic.clone()
            };
            let (ib, pb) = (input.as_bytes(), pic2.as_bytes());
            check(
                format!("[{zone}] to_timestamp({input:?}, {pic2:?})"),
                to_timestamp(ib, pb, &cfg)
                    .and_then(|v| timestamptz_out(v, &cfg))
                    .unwrap_or_else(err),
                query(
                    &mut c,
                    &format!("select to_timestamp({}, {})", lit(&input), lit(&pic2)),
                ),
            );
            check(
                format!("[{zone}] to_date({input:?}, {pic2:?})"),
                to_date(ib, pb, &cfg)
                    .map(|d| {
                        (type_io(typoid::DATE).unwrap().output)(
                            &Datum::from_i32(d),
                            &OutputConfig::default(),
                        )
                    })
                    .unwrap_or_else(err),
                query(
                    &mut c,
                    &format!("select to_date({}, {})", lit(&input), lit(&pic2)),
                ),
            );
        }
    }
    eprintln!("checked {checked} cases, {} differ", fails.len());
    assert!(
        fails.is_empty(),
        "{} of {checked} differ:\n{}",
        fails.len(),
        fails[..fails.len().min(40)].join("\n")
    );
}
