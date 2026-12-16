//! Randomized differential test of timestamp, timestamptz and interval
//! (datetime/timestamp.rs) against the shared stock 19.0 server: random
//! values through I/O, arithmetic, date_trunc, extract/date_part, age,
//! date_bin, AT TIME ZONE ... under several DateStyle / IntervalStyle /
//! TimeZone settings, comparing output text or SQLSTATE + message.
//!
//! Skips quietly when the stock server (`scripts/stock-server.sh start`) or
//! the stock tzdata is missing. `TIMESTAMP_DIFF_N` sets the cases per
//! setting (default 150), `TIMESTAMP_DIFF_SEED` the seed.

use std::sync::Arc;

use difftest::client::{Client, Config};
use types::datetime::timestamp::*;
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
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + self.below((hi - lo + 1) as u64) as i64
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }

    /// A timestamp literal, ISO style.
    fn ts(&mut self) -> String {
        match self.below(30) {
            0 => return "infinity".into(),
            1 => return "-infinity".into(),
            _ => {}
        }
        let year = match self.below(10) {
            0 => self.range(1, 4713),
            1 => self.range(294270, 294280),
            9 => self.range(4700, 4720),
            2 => self.range(1, 1900),
            _ => self.range(1900, 2100),
        };
        let bc = self.below(10) == 0;
        let frac = match self.below(3) {
            0 => String::new(),
            1 => format!(".{:03}", self.below(1000)),
            _ => format!(".{:06}", self.below(1_000_000)),
        };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}{}{}",
            year,
            self.range(1, 12),
            if self.below(4) == 0 {
                self.range(28, 31)
            } else {
                self.range(1, 28)
            },
            self.below(24),
            self.below(60),
            self.below(60),
            frac,
            if bc { " BC" } else { "" }
        )
    }

    /// An interval literal (postgres input style).
    fn iv(&mut self) -> String {
        match self.below(30) {
            0 => return "infinity".into(),
            1 => return "-infinity".into(),
            _ => {}
        }
        let mut s = String::new();
        let sign = |r: &mut Rng| if r.below(3) == 0 { "-" } else { "" };
        if self.below(2) == 0 {
            s += &format!("{}{} years ", sign(self), self.below(50));
        }
        if self.below(2) == 0 {
            s += &format!("{}{} mons ", sign(self), self.below(30));
        }
        if self.below(2) == 0 {
            let d = if self.below(8) == 0 {
                2147483000 + self.below(700)
            } else {
                self.below(100)
            };
            s += &format!("{}{} days ", sign(self), d);
        }
        s += &format!(
            "{}{}:{:02}:{:02}.{:06}",
            sign(self),
            self.below(100),
            self.below(60),
            self.below(60),
            self.below(1_000_000)
        );
        s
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

/// One value, `NULL`, or `ERROR <sqlstate>: <message>`, from stock.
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
fn show(r: Result<String>) -> String {
    r.unwrap_or_else(err)
}

const UNITS: &[&str] = &[
    "microseconds",
    "milliseconds",
    "second",
    "minute",
    "hour",
    "day",
    "week",
    "month",
    "quarter",
    "year",
    "decade",
    "century",
    "millennium",
    "julian",
    "isoyear",
    "dow",
    "isodow",
    "doy",
    "epoch",
    "timezone",
    "timezone_hour",
    "timezone_minute",
    "fortnight",
    "Hours",
];
const ZONES: &[&str] = &[
    "UTC",
    "America/New_York",
    "Europe/London",
    "Asia/Kolkata",
    "Australia/Lord_Howe",
    "EST",
    "PST",
    "MSK",
    "+05",
    "-03:30",
    "Mars/Olympus",
];

#[test]
fn random_against_stock() {
    let Some(mut c) = stock() else {
        difftest::skip("stock server not running");
        return;
    };
    let Some(dir) = TzDb::find_dir() else {
        difftest::skip("no tzdata");
        return;
    };
    let tzdb = Arc::new(TzDb::new(dir));
    let n: usize = std::env::var("TIMESTAMP_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let seed = std::env::var("TIMESTAMP_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x5eed_1234_u64);
    let mut rng = Rng(seed | 1);
    let settings = [
        (
            "ISO, MDY",
            DateStyle::Iso,
            DateOrder::Mdy,
            "postgres",
            IntervalStyle::Postgres,
            "UTC",
        ),
        (
            "SQL, DMY",
            DateStyle::Sql,
            DateOrder::Dmy,
            "postgres_verbose",
            IntervalStyle::PostgresVerbose,
            "PST8PDT",
        ),
        (
            "Postgres, MDY",
            DateStyle::Postgres,
            DateOrder::Mdy,
            "sql_standard",
            IntervalStyle::SqlStandard,
            "America/New_York",
        ),
        (
            "German, DMY",
            DateStyle::German,
            DateOrder::Dmy,
            "iso_8601",
            IntervalStyle::Iso8601,
            "Europe/Berlin",
        ),
        (
            "Postgres, DMY",
            DateStyle::Postgres,
            DateOrder::Dmy,
            "postgres",
            IntervalStyle::Postgres,
            "Asia/Kolkata",
        ),
        (
            "ISO, YMD",
            DateStyle::Iso,
            DateOrder::Ymd,
            "postgres",
            IntervalStyle::Postgres,
            "Australia/Lord_Howe",
        ),
    ];
    let (mut total, mut diffs) = (0, 0);
    for (ds, style, order, is, istyle, tzname) in settings {
        query(
            &mut c,
            &format!(
                "SET DateStyle = '{ds}'; SET IntervalStyle = '{is}'; SET TimeZone = '{tzname}'"
            ),
        );
        let cfg = DateTimeConfig {
            date_style: style,
            date_order: order,
            interval_style: istyle,
            timezone: tzdb.tzset(tzname).unwrap(),
            tzdb: tzdb.clone(),
            abbrevs: AbbrevTable::default_set(),
            xact_start: Default::default(),
            stmt_start: 0,
            max_stack_depth_kb: 2048,
            custom_gucs: Vec::new(),
            case_mode: types::CaseMode::C,
            ..DateTimeConfig::default()
        };
        for _ in 0..n {
            let (t1, t2, i1, i2) = (rng.ts(), rng.ts(), rng.iv(), rng.iv());
            let unit = rng.pick(UNITS);
            let zone = rng.pick(ZONES);
            let f = match rng.below(8) {
                6 | 7 => {
                    (rng.next() as f64 / u64::MAX as f64 - 0.5)
                        * 10f64.powi(rng.below(8) as i32 - 3)
                }
                k => [0.5, 2.0, -3.0, 1.0 / 3.0, 1e-3, 1e10][k as usize],
            };
            let p = rng.below(8) as i32 - 1;
            let (y, mo, d) = (
                rng.range(-4800, 300000) as i32,
                rng.range(0, 13) as i32,
                rng.range(0, 32) as i32,
            );
            let (h, mi) = (rng.range(-1, 25) as i32, rng.range(-1, 60) as i32);
            let s = rng.range(0, 60_500_000) as f64 / 1e6;
            let ts = |s: &str| timestamp_in(s, -1, &cfg);
            let tz = |s: &str| timestamptz_in(s, -1, &cfg);
            let iv = |s: &str| interval_in(s, -1, &cfg);
            let ts_out = |r: Result<i64>| show(r.and_then(|v| timestamp_out(v, &cfg)));
            let tz_out = |r: Result<i64>| show(r.and_then(|v| timestamptz_out(v, &cfg)));
            let iv_out = |r: Result<Interval>| show(r.map(|v| interval_out(&v, &cfg)));
            let fl = |r: Result<Option<f64>>| {
                show(r.map(|v| v.map_or("NULL".into(), |f| float8out(f, 1))))
            };
            let nu = |r: Result<Option<Vec<u8>>>| {
                show(r.map(|v| v.map_or("NULL".into(), |n| numeric_out(&n))))
            };
            let u = unit.as_bytes();
            let cases: Vec<(String, String)> = vec![
                (format!("select '{t1}'::timestamp"), ts_out(ts(&t1))),
                (format!("select '{t1}'::timestamptz"), tz_out(tz(&t1))),
                (format!("select '{i1}'::interval"), iv_out(iv(&i1))),
                (
                    format!("select '{t1}'::timestamp({p})"),
                    ts_out(timestamp_in(&t1, p, &cfg)),
                ),
                (
                    format!("select '{t1}'::timestamp + '{i1}'"),
                    ts_out(ts(&t1).and_then(|a| timestamp_pl_interval(a, iv(&i1)?))),
                ),
                (
                    format!("select '{t1}'::timestamptz - '{i1}'::interval"),
                    tz_out(tz(&t1).and_then(|a| timestamptz_mi_interval(a, iv(&i1)?, &cfg))),
                ),
                (
                    format!("select '{t1}'::timestamp - '{t2}'::timestamp"),
                    iv_out(ts(&t1).and_then(|a| timestamp_mi(a, ts(&t2)?))),
                ),
                (
                    format!("select age('{t1}'::timestamp, '{t2}'::timestamp)"),
                    iv_out(ts(&t1).and_then(|a| timestamp_age(a, ts(&t2)?))),
                ),
                (
                    format!("select age('{t1}'::timestamptz, '{t2}'::timestamptz)"),
                    iv_out(tz(&t1).and_then(|a| timestamptz_age(a, tz(&t2)?, &cfg))),
                ),
                (
                    format!("select date_trunc('{unit}', '{t1}'::timestamp)"),
                    ts_out(ts(&t1).and_then(|a| timestamp_trunc(u, a))),
                ),
                (
                    format!("select date_trunc('{unit}', '{t1}'::timestamptz)"),
                    tz_out(tz(&t1).and_then(|a| timestamptz_trunc(u, a, &cfg))),
                ),
                (
                    format!("select date_trunc('{unit}', '{t1}'::timestamptz, '{zone}')"),
                    tz_out(tz(&t1).and_then(|a| timestamptz_trunc_zone(u, a, zone, &cfg))),
                ),
                (
                    format!("select date_trunc('{unit}', '{i1}'::interval)"),
                    iv_out(iv(&i1).and_then(|a| interval_trunc(u, a))),
                ),
                (
                    format!("select date_part('{unit}', '{t1}'::timestamp)"),
                    fl(ts(&t1).and_then(|a| timestamp_part(u, a))),
                ),
                (
                    format!("select extract('{unit}' from '{t1}'::timestamp)"),
                    nu(ts(&t1).and_then(|a| extract_timestamp(u, a))),
                ),
                (
                    format!("select date_part('{unit}', '{t1}'::timestamptz)"),
                    fl(tz(&t1).and_then(|a| timestamptz_part(u, a, &cfg))),
                ),
                (
                    format!("select extract('{unit}' from '{t1}'::timestamptz)"),
                    nu(tz(&t1).and_then(|a| extract_timestamptz(u, a, &cfg))),
                ),
                (
                    format!("select date_part('{unit}', '{i1}'::interval)"),
                    fl(iv(&i1).and_then(|a| interval_part(u, a))),
                ),
                (
                    format!("select extract('{unit}' from '{i1}'::interval)"),
                    nu(iv(&i1).and_then(|a| extract_interval(u, a))),
                ),
                (
                    format!("select '{t1}'::timestamp at time zone '{zone}'"),
                    tz_out(ts(&t1).and_then(|a| timestamp_zone(zone, a, &cfg))),
                ),
                (
                    format!("select '{t1}'::timestamptz at time zone '{zone}'"),
                    ts_out(tz(&t1).and_then(|a| timestamptz_zone(zone, a, &cfg))),
                ),
                (
                    format!("select '{t1}'::timestamp at time zone '{i1}'::interval"),
                    tz_out(iv(&i1).and_then(|z| timestamp_izone(z, ts(&t1)?, &cfg))),
                ),
                (
                    format!("select '{t1}'::timestamp::timestamptz"),
                    tz_out(ts(&t1).and_then(|a| timestamp2timestamptz(a, &cfg))),
                ),
                (
                    format!("select '{t1}'::timestamptz::timestamp"),
                    ts_out(tz(&t1).and_then(|a| timestamptz2timestamp(a, &cfg))),
                ),
                (
                    format!("select '{t1}'::timestamp < '{t2}'::timestamptz"),
                    show(ts(&t1).and_then(|a| {
                        Ok(timestamp_cmp_timestamptz_internal(a, tz(&t2)?, &cfg)
                            .is_lt()
                            .to_string()[..1]
                            .to_string())
                    })),
                ),
                (
                    format!("select '{i1}'::interval + '{i2}'"),
                    iv_out(iv(&i1).and_then(|a| interval_pl(a, iv(&i2)?))),
                ),
                (
                    format!("select '{i1}'::interval - '{i2}'"),
                    iv_out(iv(&i1).and_then(|a| interval_mi(a, iv(&i2)?))),
                ),
                (
                    format!("select '{i1}'::interval * {f:?}::float8"),
                    iv_out(iv(&i1).and_then(|a| interval_mul(a, f))),
                ),
                (
                    format!("select '{i1}'::interval / {f:?}::float8"),
                    iv_out(iv(&i1).and_then(|a| interval_div(a, f))),
                ),
                (
                    format!("select justify_interval('{i1}')"),
                    iv_out(iv(&i1).and_then(interval_justify_interval)),
                ),
                (
                    format!("select justify_hours('{i1}')"),
                    iv_out(iv(&i1).and_then(interval_justify_hours)),
                ),
                (
                    format!("select justify_days('{i1}')"),
                    iv_out(iv(&i1).and_then(interval_justify_days)),
                ),
                (
                    format!("select interval_hash('{i1}')"),
                    show(iv(&i1).map(|a| interval_hash(a).to_string())),
                ),
                (
                    format!("select timestamp_hash('{t1}')"),
                    show(ts(&t1).map(|a| timestamp_hash(a).to_string())),
                ),
                (
                    format!("select '{i1}'::interval < '{i2}'"),
                    show(iv(&i1).and_then(|a| {
                        Ok(interval_cmp(a, iv(&i2)?).is_lt().to_string()[..1].to_string())
                    })),
                ),
                (
                    format!("select date_bin('{i1}', '{t1}'::timestamp, '{t2}'::timestamp)"),
                    ts_out(ts(&t1).and_then(|a| {
                        let b = ts(&t2)?;
                        timestamp_bin(iv(&i1)?, a, b)
                    })),
                ),
                (
                    format!("select '{i1}'::interval({p})"),
                    iv_out(iv(&i1).and_then(|a| {
                        interval_scale(
                            a,
                            interval_typmod(p, types::datetime::parse::INTERVAL_FULL_RANGE),
                        )
                    })),
                ),
                (
                    format!("select to_timestamp({:?}::float8)", f * 1e8),
                    tz_out(float8_timestamptz(f * 1e8)),
                ),
                (
                    format!("select make_interval(1, 2, 3, 4, 5, 6, {f:?})"),
                    iv_out(make_interval(1, 2, 3, 4, 5, 6, f)),
                ),
                (
                    format!("select make_timestamp({y}, {mo}, {d}, {h}, {mi}, {f:?})"),
                    ts_out(make_timestamp(y, mo, d, h, mi, f)),
                ),
                (
                    format!("select make_timestamptz({y}, {mo}, {d}, {h}, {mi}, {s:?})"),
                    tz_out(make_timestamptz(y, mo, d, h, mi, s, &cfg)),
                ),
                (
                    format!("select make_timestamptz({y}, {mo}, {d}, {h}, {mi}, {s:?}, '{zone}')"),
                    tz_out(make_timestamptz_at_timezone(y, mo, d, h, mi, s, zone, &cfg)),
                ),
                (
                    format!(
                        "select in_range('{t1}'::timestamptz, '{t2}'::timestamptz, '{i1}'::interval, true, false)"
                    ),
                    show(tz(&t1).and_then(|a| {
                        Ok(
                            in_range_timestamptz_interval(
                                a,
                                tz(&t2)?,
                                iv(&i1)?,
                                true,
                                false,
                                &cfg,
                            )?
                            .to_string()[..1]
                                .to_string(),
                        )
                    })),
                ),
            ];
            for (sql, ours) in cases {
                // `interval(p)` with p = -1 is a syntax error on stock: skip.
                if sql.contains("(-1)") {
                    continue;
                }
                total += 1;
                let theirs = query(&mut c, &sql);
                if std::env::var("TSD_SHOW").is_ok() && total % 97 == 0 {
                    eprintln!("{sql} => {theirs} | {ours}");
                }
                if theirs != ours {
                    diffs += 1;
                    if diffs <= 60 {
                        eprintln!(
                            "[{ds} / {is} / {tzname}] {sql}\n  stock: {theirs}\n  ours:  {ours}"
                        );
                    }
                }
            }
        }
    }
    eprintln!("timestamp_diff: {total} cases, {diffs} differ");
    assert_eq!(diffs, 0);
}
