//! Randomized differential test of date/time **input parsing and output**
//! (datetime/parse.rs, encode.rs) against the shared stock 19.0 server:
//! random strings built from date/time tokens (numbers of every width,
//! separators, month/day names, AM/PM, BC, zone names, abbreviations and
//! offsets, julian, ISO 8601, interval units ...) cast to date, time, timetz,
//! timestamp, timestamptz and interval under random DateStyle /
//! IntervalStyle / TimeZone settings. Compares the output text, or SQLSTATE
//! + message + hint.
//!
//! Skips quietly when the stock server (`scripts/stock-server.sh start`) or
//! the stock tzdata is missing. `DT_INPUT_DIFF_N` sets the number of strings
//! per setting (default 300), `DT_INPUT_DIFF_SEED` the seed.

use std::sync::Arc;

use difftest::client::{Client, Config};
use types::datetime::*;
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
    fn digits(&mut self, n: u64) -> String {
        (0..n)
            .map(|_| (b'0' + self.below(10) as u8) as char)
            .collect()
    }
    fn rdigits(&mut self, max: u64) -> String {
        let n = 1 + self.below(max);
        self.digits(n)
    }
    fn num(&mut self) -> String {
        match self.below(10) {
            0 => self.rdigits(12),
            1 => format!("{}", self.below(13)),
            2 => format!("{:02}", self.below(32)),
            3 => format!("{}", 1900 + self.below(200)),
            4 => format!("{}", self.below(61)),
            5 => format!("{}.{}", self.below(100), self.rdigits(8)),
            6 => format!("{}", self.below(100)),
            7 => self.digits(8),
            8 => self.digits(6),
            _ => format!("{}", self.below(300000)),
        }
    }

    fn date(&mut self) -> String {
        let sep = self.pick(&["-", "/", ".", " ", "-"]);
        let y = match self.below(6) {
            0 => format!("{}", self.below(100)),
            1 => format!("{}", 1 + self.below(9999)),
            2 => format!("{}", 1900 + self.below(200)),
            3 => format!("{}", self.below(6000000)),
            _ => format!("{}", 1950 + self.below(100)),
        };
        let m = match self.below(5) {
            0 => self
                .pick(&[
                    "Jan", "february", "MAR", "Apr", "May", "jun", "July", "Sept", "oct", "Nov",
                    "Dec", "Foo",
                ])
                .to_string(),
            _ => format!("{}", self.below(14)),
        };
        let d = format!("{}", self.below(33));
        match self.below(5) {
            0 => format!("{y}{sep}{m}{sep}{d}"),
            1 => format!("{m}{sep}{d}{sep}{y}"),
            2 => format!("{d}{sep}{m}{sep}{y}"),
            3 => format!("{m} {d}, {y}"),
            _ => format!("{y}{sep}{m}{sep}{d}"),
        }
    }

    fn time(&mut self) -> String {
        let h = self.below(26);
        let m = self.below(61);
        let s = self.below(62);
        match self.below(7) {
            0 => format!("{h}:{m:02}"),
            1 => format!("{h:02}:{m:02}:{s:02}.{}", self.rdigits(8)),
            2 => format!("{h}:{m}:{s} {}", self.pick(&["am", "PM", "a.m."])),
            3 => format!("{h:02}{m:02}{s:02}"),
            4 => format!("{m}:{s}.{}", self.digits(3)),
            5 => format!("T{h:02}{m:02}"),
            _ => format!("{h:02}:{m:02}:{s:02}"),
        }
    }

    fn zone(&mut self) -> String {
        match self.below(4) {
            0 => format!(
                "{}{:02}{}",
                self.pick(&["+", "-"]),
                self.below(17),
                self.pick(&["", ":30", ":45", "00", ":00:30", ":61"])
            ),
            _ => self
                .pick(&[
                    "PST",
                    "pdt",
                    "EST",
                    "EDT",
                    "UTC",
                    "GMT",
                    "Z",
                    "zulu",
                    "MSK",
                    "LMT",
                    "CET",
                    "CEST",
                    "IST",
                    "AEST",
                    "America/New_York",
                    "Europe/Paris",
                    "Asia/Tokyo",
                    "Australia/Lord_Howe",
                    "GMT+8",
                    "PST8PDT",
                    "EST5EDT",
                    "Mars/Olympus",
                    "MET DST",
                    "UTC+3",
                    "xyz",
                ])
                .to_string(),
        }
    }

    fn date_time_string(&mut self) -> String {
        let mut parts: Vec<String> = vec![];
        match self.below(14) {
            0 => parts.push(
                self.pick(&[
                    "epoch",
                    "infinity",
                    "-infinity",
                    "+infinity",
                    "allballs",
                    "invalid",
                ])
                .to_string(),
            ),
            1 => parts.push(format!("J{}", self.below(5000000))),
            2 => parts.push(format!("julian {}", self.num())),
            3 => parts.push(format!(
                "{}-{:02}-{:02}T{:02}:{:02}:{:02}{}",
                1900 + self.below(200),
                self.below(14),
                self.below(33),
                self.below(25),
                self.below(60),
                self.below(60),
                self.pick(&["", "Z", "+05:30", "-08", ".5"])
            )),
            4 => parts.push(self.num()),
            5 => {
                parts.push(self.pick(&["Mon", "Tuesday", "thu", "Sat"]).to_string());
                parts.push(self.date());
                parts.push(self.time());
            }
            6 => {
                parts.push(self.num());
                parts.push(self.num());
            }
            _ => {
                parts.push(self.date());
                if self.below(4) != 0 {
                    parts.push(self.time());
                }
            }
        }
        if self.below(3) == 0 {
            parts.push(self.zone());
        }
        if self.below(8) == 0 {
            parts.push(self.pick(&["BC", "AD", "ad"]).to_string());
        }
        if self.below(10) == 0 {
            let i = self.below(parts.len() as u64 + 1) as usize;
            let junk = self
                .pick(&[
                    "at", "on", "t", "dow", "x", "+", "-", ".", "1", "2001", "pm",
                ])
                .to_string();
            parts.insert(i, junk);
        }
        parts.join(if self.below(10) == 0 { "  " } else { " " })
    }

    fn interval_string(&mut self) -> String {
        if self.below(6) == 0 {
            // ISO 8601
            let mut s = String::from("P");
            for u in ["Y", "M", "W", "D"] {
                if self.below(3) == 0 {
                    s += &format!("{}{u}", self.num());
                }
            }
            if self.below(2) == 0 {
                s += "T";
                for u in ["H", "M", "S"] {
                    if self.below(2) == 0 {
                        s += &format!("{}{u}", self.num());
                    }
                }
            }
            if self.below(5) == 0 {
                s = format!(
                    "P{}-{:02}-{:02}T{:02}:{:02}:{:02}",
                    self.below(100),
                    self.below(13),
                    self.below(32),
                    self.below(25),
                    self.below(61),
                    self.below(61)
                );
            }
            return s;
        }
        let mut parts: Vec<String> = vec![];
        if self.below(6) == 0 {
            parts.push("@".into());
        }
        for _ in 0..1 + self.below(4) {
            match self.below(8) {
                0 => parts.push(format!(
                    "{}{}:{:02}:{:02}",
                    self.pick(&["", "-", "+"]),
                    self.below(100),
                    self.below(61),
                    self.below(61)
                )),
                1 => parts.push(format!("{}-{}", self.below(100), self.below(13))),
                2 => parts.push(format!(
                    "{}{}:{:02}",
                    self.pick(&["", "-", "+"]),
                    self.below(100),
                    self.below(61)
                )),
                _ => {
                    let sign = self.pick(&["", "-", "+", ""]);
                    let n = match self.below(4) {
                        0 => format!("{}.{}", self.below(100), self.rdigits(6)),
                        1 => self.rdigits(12),
                        _ => format!("{}", self.below(1000)),
                    };
                    let unit = self.pick(&[
                        "year",
                        "years",
                        "mon",
                        "months",
                        "week",
                        "w",
                        "day",
                        "d",
                        "hour",
                        "h",
                        "hrs",
                        "minute",
                        "m",
                        "min",
                        "second",
                        "s",
                        "secs",
                        "millisecond",
                        "ms",
                        "microseconds",
                        "us",
                        "decade",
                        "century",
                        "millennium",
                        "mil",
                        "c",
                        "qtr",
                        "",
                    ]);
                    parts.push(format!("{sign}{n} {unit}").trim().to_string());
                }
            }
        }
        if self.below(6) == 0 {
            parts.push("ago".into());
        }
        if self.below(15) == 0 {
            parts.push(self.pick(&["infinity", "-infinity", "foo", "epoch"]).into());
        }
        parts.join(" ")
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

/// A value, or `ERROR <sqlstate>: <message> [HINT: <hint>]`, from stock.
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
                let mut s = format!("ERROR {}: {}", get(b'C').unwrap(), get(b'M').unwrap());
                if let Some(d) = get(b'D') {
                    s += &format!(" DETAIL: {d}");
                }
                if let Some(h) = get(b'H') {
                    s += &format!(" HINT: {h}");
                }
                return s;
            }
            _ => {}
        }
    }
    out.unwrap_or_default()
}

fn ours(typ: Oid, s: &str, cfg: &DateTimeConfig) -> String {
    let io = type_io(typ).unwrap();
    match io.input_with(s, -1, cfg) {
        Ok(d) => io.output_with(&d, &OutputConfig::default(), cfg),
        Err(e) => {
            let mut s = format!("ERROR {}: {}", e.code.as_str(), e.message.render());
            if let Some(d) = &e.detail {
                s += &format!(" DETAIL: {}", d.render());
            }
            if let Some(h) = &e.hint {
                s += &format!(" HINT: {}", h.render());
            }
            s
        }
    }
}

#[test]
fn random_input_against_stock() {
    let Some(mut c) = stock() else {
        eprintln!("stock server not running; skipped");
        return;
    };
    let Some(dir) = TzDb::find_dir() else {
        eprintln!("no tzdata; skipped");
        return;
    };
    let tzdb = Arc::new(TzDb::new(dir));
    let n: usize = std::env::var("DT_INPUT_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    let seed = std::env::var("DT_INPUT_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0xda7e_u64);
    let mut rng = Rng(seed | 1);
    let datestyles = [
        "ISO, MDY",
        "ISO, DMY",
        "ISO, YMD",
        "SQL, MDY",
        "SQL, DMY",
        "Postgres, MDY",
        "Postgres, DMY",
        "Postgres, YMD",
        "German, DMY",
        "German, MDY",
    ];
    let intervalstyles = ["postgres", "postgres_verbose", "sql_standard", "iso_8601"];
    let zones = [
        "UTC",
        "PST8PDT",
        "America/Los_Angeles",
        "Europe/Moscow",
        "Asia/Kolkata",
        "Australia/Lord_Howe",
        "America/Sao_Paulo",
        "Pacific/Chatham",
        "Europe/Dublin",
        "America/St_Johns",
        "Africa/Casablanca",
        "<+0330>-3:30",
    ];
    let types = [
        ("date", typoid::DATE),
        ("time", typoid::TIME),
        ("timetz", typoid::TIMETZ),
        ("timestamp", typoid::TIMESTAMP),
        ("timestamptz", typoid::TIMESTAMPTZ),
        ("interval", typoid::INTERVAL),
    ];
    let (mut total, mut diffs) = (0usize, vec![]);
    for round in 0..12 {
        let ds = rng.pick(&datestyles);
        let is = rng.pick(&intervalstyles);
        let tz = zones[round % zones.len()];
        query(
            &mut c,
            &format!("SET DateStyle = '{ds}'; SET IntervalStyle = '{is}'; SET TimeZone = '{tz}'"),
        );
        let mut cfg =
            DateTimeConfig::from_gucs(tzdb.clone(), AbbrevTable::default_set(), ds, is, tz);
        cfg.xact_start = current_timestamp();
        for _ in 0..n {
            let (tname, typ) = types[rng.below(types.len() as u64) as usize];
            let s = if typ == typoid::INTERVAL {
                rng.interval_string()
            } else {
                rng.date_time_string()
            };
            let want = query(&mut c, &format!("select '{s}'::{tname}"));
            let got = ours(typ, &s, &cfg);
            total += 1;
            if std::env::var("DT_SHOW").is_ok() {
                eprintln!("{s:?}::{tname} => {want}");
            }
            if got != want {
                diffs.push(format!(
                    "[{ds} / {is} / {tz}] '{s}'::{tname}\n  stock: {want}\n  ours:  {got}"
                ));
            }
        }
    }
    eprintln!("datetime input diff: {total} cases, {} differ", diffs.len());
    assert!(
        diffs.is_empty(),
        "{} of {total} differ:\n{}",
        diffs.len(),
        diffs
            .iter()
            .take(40)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}
