//! Randomized differential test of `datetime::date` (date.c) against the
//! shared stock 19.0 server: random inputs and arguments under random
//! DateStyle/TimeZone settings, comparing output text or the error message
//! (+ hint).
//!
//! Skips quietly when the stock server or tzdata isn't available.
//! `DATE_DIFF_N` = cases per function (default 150), `DATE_DIFF_SEED`.

use std::sync::Arc;

use difftest::client::{Client, Config};
use types::datetime::date::*;
use types::datetime::encode::{encode_date_time, encode_special_timestamp};
use types::datetime::{DateOrder, DateStyle, DateTimeConfig, Interval, TimeTz, TzDb, timestamp2tm};
use types::{PgError, numeric_out};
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
        lo + (self.next() % (hi - lo + 1) as u64) as i64
    }
    fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
        xs[self.below(xs.len() as u64) as usize]
    }
}

fn stock() -> Option<Client> {
    let dir = std::fs::canonicalize("/Users/jturner/projects/ferrogres/build/sock").ok()?;
    Client::connect(&Config {
        host: dir.to_str()?.to_string(),
        port: 54320,
        user: "postgres".into(),
        dbname: "postgres".into(),
        params: vec![],
        timeout: Some(std::time::Duration::from_secs(60)),
    })
    .ok()
}

/// First value of the last row, or "ERROR: msg [HINT: h]".
fn query(c: &mut Client, sql: &str) -> String {
    let o = c.run(sql, None, false, false);
    assert!(o.lost.is_none(), "lost connection on {sql}");
    let mut v = None;
    for m in o.msgs {
        match m {
            B::DataRow(cols) => {
                v = Some(
                    cols[0]
                        .clone()
                        .map_or("NULL".into(), |b| String::from_utf8(b).unwrap()),
                )
            }
            B::ErrorResponse(f) => {
                let get = |k| {
                    f.iter()
                        .find(|x| x.0 == k)
                        .map(|x| String::from_utf8_lossy(&x.1).into_owned())
                };
                let mut s = format!("ERROR: {}", get(b'M').unwrap());
                if let Some(h) = get(b'H') {
                    s += &format!(" HINT: {h}");
                }
                return s;
            }
            _ => {}
        }
    }
    v.unwrap_or_default()
}

fn err(e: &PgError) -> String {
    let mut s = format!("ERROR: {}", e.message.render());
    if let Some(h) = &e.hint {
        s += &format!(" HINT: {}", h.render());
    }
    s
}

fn show<T>(r: Result<T, PgError>, f: impl Fn(T) -> String) -> String {
    match r {
        Ok(v) => f(v),
        Err(e) => err(&e),
    }
}

fn q(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn ts_text(ts: i64, cfg: &DateTimeConfig) -> String {
    if types::datetime::timestamp_not_finite(ts) {
        return encode_special_timestamp(ts).into();
    }
    let (tm, fsec, _) = timestamp2tm(ts, None).unwrap();
    encode_date_time(&tm, fsec, false, 0, None, cfg.date_style, cfg.date_order)
}

fn tstz_epoch_us(ts: i64) -> String {
    match ts {
        i64::MIN => "-Infinity".into(),
        i64::MAX => "Infinity".into(),
        _ => (ts + 946_684_800_000_000).to_string(),
    }
}

fn interval_sql(i: &Interval) -> String {
    format!(
        "make_interval(months => {}, days => {}, secs => {}::numeric / 1000000)",
        i.month, i.day, i.time
    )
}

fn hex(b: &[u8]) -> String {
    let mut s = String::from("\\x");
    for c in b {
        s += &format!("{c:02x}");
    }
    s
}

fn date_str(r: &mut Rng) -> String {
    let y = match r.below(6) {
        0 => r.range(1, 99),
        1 => r.range(-5000, 5000),
        2 => r.range(5874890, 5874899),
        _ => r.range(1900, 2100),
    };
    let m = r.range(0, 13);
    let d = r.range(0, 32);
    let mon = [
        "Jan", "february", "MAR", "Apr", "May", "June", "jul", "Aug", "Sept", "Oct", "Nov", "Dec",
    ][r.below(12) as usize];
    let bc = if r.below(8) == 0 { " BC" } else { "" };
    match r.below(14) {
        0 => format!("{y:04}-{m:02}-{d:02}{bc}"),
        1 => format!("{m}/{d}/{y}{bc}"),
        2 => format!("{d}.{m}.{y}"),
        3 => format!("{mon} {d}, {y}{bc}"),
        4 => format!("{d}-{mon}-{y}"),
        5 => format!("{y:04}{m:02}{d:02}"),
        6 => format!("{:02}{m:02}{d:02}", y.rem_euclid(100)),
        7 => format!("J{}", r.range(-10, 2_500_000)),
        8 => r
            .pick(&[
                "epoch",
                "infinity",
                "-infinity",
                "+infinity",
                "today",
                "now",
                "yesterday",
                "tomorrow",
                "allballs",
                "garbage",
                "",
            ])
            .into(),
        9 => format!("{y}-{mon}-{d}"),
        10 => format!("{m} {d} {y}"),
        11 => format!("{y:04}.{:03}", r.range(0, 367)),
        12 => format!("{y:04}-{m:02}-{d:02} 12:34:56{bc}"),
        _ => format!("{d}/{m}/{y:02}"),
    }
}

fn time_str(r: &mut Rng) -> String {
    let h = r.range(0, 25);
    let m = r.range(0, 61);
    let s = r.range(0, 61);
    let f = r.range(0, 9_999_999);
    let zone = r.pick(&[
        "",
        "",
        " PST",
        " pdt",
        "+05",
        "-08:30",
        " +14:59",
        "-15:59:59",
        " Z",
        " UTC",
        " America/New_York",
        " MSK",
        "+16",
        " xyz",
    ]);
    match r.below(9) {
        0 => format!("{h}:{m:02}{zone}"),
        1 => format!("{h:02}:{m:02}:{s:02}{zone}"),
        2 => format!("{h:02}:{m:02}:{s:02}.{f}{zone}"),
        3 => format!("{}:{m:02} {}{zone}", r.range(0, 13), r.pick(&["am", "PM"])),
        4 => format!("2003-0{}-07 {h:02}:{m:02}:{s:02}{zone}", r.range(1, 9)),
        5 => format!("{h:02}{m:02}{s:02}{zone}"),
        6 => r
            .pick(&[
                "allballs",
                "garbage",
                "24:00",
                "24:00:00.000001",
                "23:59:60",
                "T12:00",
            ])
            .into(),
        7 => format!("{h}:{m}:{s}.{f}"),
        _ => format!("04:05:06{zone}"),
    }
}

fn setup(r: &mut Rng, c: &mut Client, cfg: &mut DateTimeConfig, db: &Arc<TzDb>) {
    let style = r.pick(&["ISO", "SQL", "Postgres", "German"]);
    let order = r.pick(&["MDY", "DMY", "YMD"]);
    let zone = r.pick(&[
        "PST8PDT",
        "UTC",
        "America/New_York",
        "Europe/London",
        "Asia/Kolkata",
        "Australia/Lord_Howe",
        "Pacific/Chatham",
        "America/Sao_Paulo",
        "Africa/Casablanca",
        "<+03>-3",
        "Europe/Moscow",
    ]);
    query(
        c,
        &format!("set datestyle = '{style}, {order}'; set timezone = '{zone}'"),
    );
    cfg.date_style = match style {
        "ISO" => DateStyle::Iso,
        "SQL" => DateStyle::Sql,
        "Postgres" => DateStyle::Postgres,
        _ => DateStyle::German,
    };
    cfg.date_order = match order {
        "MDY" => DateOrder::Mdy,
        "DMY" => DateOrder::Dmy,
        _ => DateOrder::Ymd,
    };
    cfg.timezone = db.tzset(zone).unwrap();
    // the session's transaction start time drives now/today and timetz zones
    let now: i64 = query(c, "select (extract(epoch from now()) * 1000000)::bigint")
        .parse()
        .unwrap();
    cfg.xact_start.set(now - 946_684_800_000_000);
    cfg.stmt_start = cfg.xact_start.get();
}

#[test]
fn date_against_stock() {
    let (Some(mut c), Some(dir)) = (stock(), TzDb::find_dir()) else {
        difftest::skip("stock server or tzdata not available");
        return;
    };
    let n: usize = std::env::var("DATE_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let seed = std::env::var("DATE_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0xda7e_u64);
    let mut r = Rng(seed);
    let db = Arc::new(TzDb::new(dir));
    let mut cfg = DateTimeConfig {
        tzdb: db.clone(),
        ..DateTimeConfig::default()
    };
    let (mut total, mut bad) = (0, 0);
    let mut check = |_name: &str, sql: String, ours: String| {
        total += 1;
        (sql, ours)
    };
    let mut cases: Vec<(String, String)> = vec![];
    for i in 0..n {
        if i % 10 == 0 {
            // flush pending cases under the current settings first
            for (sql, ours) in cases.drain(..) {
                let theirs = query(&mut c, &sql);
                if theirs != ours {
                    bad += 1;
                    if bad <= 40 {
                        eprintln!("{sql}\n  stock {theirs}\n  ours  {ours}");
                    }
                }
            }
            setup(&mut r, &mut c, &mut cfg, &db);
        }
        let units = [
            "day",
            "month",
            "quarter",
            "week",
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
            "hour",
            "minute",
            "second",
            "millisecond",
            "microsecond",
            "timezone",
            "timezone_h",
            "timezone_m",
            "DAY",
            "Years",
            "msec",
            "foo",
        ];

        // date in/out
        let s = date_str(&mut r);
        let d = date_in(&s, &cfg);
        cases.push(check(
            "date_in",
            format!("select {}::date", q(&s)),
            show(d.clone(), |d| date_out(d, &cfg)),
        ));
        let Ok(d) = d else { continue };
        // literals in ISO so they read back under any DateStyle
        let iso = DateTimeConfig {
            date_style: DateStyle::Iso,
            ..cfg.clone()
        };
        let dl = format!("{}::date", q(&date_out(d, &iso)));
        let k = r.range(-3_000_000, 3_000_000) as i32;
        cases.push(check(
            "date_pli",
            format!("select {dl} + {k}"),
            show(date_pli(d, k), |d| date_out(d, &cfg)),
        ));
        cases.push(check(
            "date_mii",
            format!("select {dl} - {k}"),
            show(date_mii(d, k), |d| date_out(d, &cfg)),
        ));
        let d2 = r.range(-2_451_545, 2_000_000) as i32;
        let d2l = format!("{}::date", q(&date_out(d2, &iso)));
        cases.push(check(
            "date_mi",
            format!("select {dl} - {d2l}"),
            show(date_mi(d, d2), |v| v.to_string()),
        ));
        cases.push(check(
            "date_cmp",
            format!("select date_cmp({dl}, {d2l})"),
            (date_cmp(d, d2) as i32).to_string(),
        ));
        let u = r.pick(&units);
        cases.push(check(
            "extract_date",
            format!("select extract({u} from {dl})"),
            show(extract_date(u.as_bytes(), d), |v| {
                v.map_or("NULL".into(), |n| numeric_out(&n))
            }),
        ));
        cases.push(check(
            "hashdate",
            format!("select hashdate({dl})"),
            hashdate(d).to_string(),
        ));
        let seed = r.range(-1000, 1000);
        cases.push(check(
            "hashdateextended",
            format!("select hashdateextended({dl}, {seed})"),
            hashdateextended(d, seed).to_string(),
        ));
        cases.push(check(
            "date_send",
            format!("select date_send({dl})"),
            hex(&date_send(d)),
        ));
        let (y, m, dd) = (
            r.range(-6000, 6000) as i32,
            r.range(-1, 13) as i32,
            r.range(-1, 32) as i32,
        );
        cases.push(check(
            "make_date",
            format!("select make_date({y}, {m}, {dd})"),
            show(make_date(y, m, dd), |d| date_out(d, &cfg)),
        ));
        let iv = Interval {
            month: r.range(-2000, 2000) as i32,
            day: r.range(-100_000, 100_000) as i32,
            time: r.range(-100_000_000_000, 100_000_000_000),
        };
        cases.push(check(
            "date_pl_interval",
            format!("select {dl} + {}", interval_sql(&iv)),
            show(date_pl_interval(d, iv), |t| ts_text(t, &cfg)),
        ));
        cases.push(check(
            "date_mi_interval",
            format!("select {dl} - {}", interval_sql(&iv)),
            show(date_mi_interval(d, iv), |t| ts_text(t, &cfg)),
        ));
        cases.push(check(
            "date_timestamp",
            format!("select {dl}::timestamp"),
            show(date2timestamp(d), |t| ts_text(t, &cfg)),
        ));
        cases.push(check(
            "date_timestamptz",
            format!("select trunc(extract(epoch from {dl}::timestamptz) * 1000000)"),
            show(date_timestamptz(d, &cfg), tstz_epoch_us),
        ));
        let ts = r.range(-200_000_000_000_000, 200_000_000_000_000);
        let tsl =
            format!("('epoch'::timestamptz + make_interval(secs => {ts}::numeric / 1000000))");
        let ts = ts - 946_684_800_000_000;
        cases.push(check(
            "date_cmp_timestamptz",
            format!("select date_cmp_timestamptz({dl}, {tsl})"),
            (date_cmp_timestamptz(d, ts, &cfg) as i32).to_string(),
        ));
        cases.push(check(
            "timestamptz_date",
            format!("select {tsl}::date"),
            show(timestamptz_date(ts, &cfg), |d| date_out(d, &cfg)),
        ));
        cases.push(check(
            "timestamptz_time",
            format!("select {tsl}::time"),
            show(timestamptz_time(ts, &cfg), |t| time_out(t.unwrap(), &cfg)),
        ));
        cases.push(check(
            "timestamptz_timetz",
            format!("select {tsl}::timetz"),
            show(timestamptz_timetz(ts, &cfg), |t| {
                timetz_out(&t.unwrap(), &cfg)
            }),
        ));
        let tsp = format!("{tsl}::timestamp");
        let tsn = ts
            + cfg
                .timezone
                .localtime((ts + 946_684_800_000_000).div_euclid(1_000_000))
                .unwrap()
                .gmtoff
                * 1_000_000;
        cases.push(check(
            "date_cmp_timestamp",
            format!("select date_cmp_timestamp({dl}, {tsp})"),
            (date_cmp_timestamp(d, tsn) as i32).to_string(),
        ));
        cases.push(check(
            "timestamp_date",
            format!("select {tsp}::date"),
            show(timestamp_date(tsn), |d| date_out(d, &cfg)),
        ));

        // time / timetz
        let s = time_str(&mut r);
        let prec = r.range(-1, 6) as i32;
        let pt = if prec < 0 {
            String::new()
        } else {
            format!("({prec})")
        };
        let t = time_in(&s, prec, &cfg);
        cases.push(check(
            "time_in",
            format!("select {}::time{pt}", q(&s)),
            show(t.clone(), |t| time_out(t, &cfg)),
        ));
        let tz = timetz_in(&s, prec, &cfg);
        cases.push(check(
            "timetz_in",
            format!("select {}::time{pt} with time zone", q(&s)),
            show(tz.clone(), |t| timetz_out(&t, &cfg)),
        ));
        if let Ok(t) = t {
            let tl = format!("{}::time", q(&time_out(t, &cfg)));
            let u = r.pick(&units);
            cases.push(check(
                "extract_time",
                format!("select extract({u} from {tl})"),
                show(extract_time(u.as_bytes(), t), |n| numeric_out(&n)),
            ));
            cases.push(check(
                "time_part",
                format!("select date_part('{u}', {tl})"),
                show(time_part(u.as_bytes(), t), |f| types::float8out(f, 1)),
            ));
            cases.push(check(
                "time_pl_interval",
                format!("select {tl} + {}", interval_sql(&iv)),
                show(time_pl_interval(t, iv), |t| time_out(t, &cfg)),
            ));
            cases.push(check(
                "time_mi_interval",
                format!("select {tl} - {}", interval_sql(&iv)),
                show(time_mi_interval(t, iv), |t| time_out(t, &cfg)),
            ));
            cases.push(check(
                "time_hash",
                format!("select time_hash({tl})"),
                time_hash(t).to_string(),
            ));
            cases.push(check(
                "time_timetz",
                format!("select {tl}::timetz"),
                show(time_timetz(t, &cfg), |t| timetz_out(&t, &cfg)),
            ));
            cases.push(check(
                "datetime_timestamp",
                format!("select {dl} + {tl}"),
                show(datetime_timestamp(d, t), |t| ts_text(t, &cfg)),
            ));
        }
        if let Ok(tz) = tz {
            let tl = format!("{}::timetz", q(&timetz_out(&tz, &cfg)));
            let u = r.pick(&units);
            cases.push(check(
                "extract_timetz",
                format!("select extract({u} from {tl})"),
                show(extract_timetz(u.as_bytes(), tz), |n| numeric_out(&n)),
            ));
            cases.push(check(
                "timetz_part",
                format!("select date_part('{u}', {tl})"),
                show(timetz_part(u.as_bytes(), tz), |f| types::float8out(f, 1)),
            ));
            let z = r.pick(&[
                "UTC",
                "PST",
                "pdt",
                "America/New_York",
                "Asia/Kathmandu",
                "MSK",
                "LKT",
                "+05",
                "-03:30",
                "foo/bar",
                "EST5EDT",
                "<-01>+01",
            ]);
            cases.push(check(
                "timetz_zone",
                format!("select timezone({}, {tl})", q(z)),
                show(timetz_zone(z.as_bytes(), tz, &cfg), |t| {
                    timetz_out(&t, &cfg)
                }),
            ));
            let zi = Interval {
                month: 0,
                day: if r.below(10) == 0 { 1 } else { 0 },
                time: r.range(-50_000, 50_000) * 1_000_000,
            };
            cases.push(check(
                "timetz_izone",
                format!("select timezone({}, {tl})", interval_sql(&zi)),
                show(timetz_izone(zi, tz, &cfg), |t| timetz_out(&t, &cfg)),
            ));
            cases.push(check(
                "timetz_hash",
                format!("select timetz_hash({tl})"),
                timetz_hash(tz).to_string(),
            ));
            cases.push(check(
                "timetz_hash_extended",
                format!("select timetz_hash_extended({tl}, {seed})"),
                timetz_hash_extended(tz, seed).to_string(),
            ));
            cases.push(check(
                "timetz_send",
                format!("select timetz_send({tl})"),
                hex(&timetz_send(tz)),
            ));
            let tz2 = TimeTz {
                time: r.range(0, 86_400_000_000),
                zone: r.range(-50_000, 50_000) as i32,
            };
            let tl2 = format!("{}::timetz", q(&timetz_out(&tz2, &cfg)));
            cases.push(check(
                "timetz_cmp",
                format!("select timetz_cmp({tl}, {tl2})"),
                (timetz_cmp(tz, tz2) as i32).to_string(),
            ));
            cases.push(check(
                "datetimetz_timestamptz",
                format!("select trunc(extract(epoch from {dl} + {tl}) * 1000000)"),
                show(datetimetz_timestamptz(d, tz), tstz_epoch_us),
            ));
        }
        let (h, mi) = (r.range(-1, 25) as i32, r.range(-1, 60) as i32);
        let sec = r.range(-1000, 61_000) as f64 / 1000.0;
        cases.push(check(
            "make_time",
            format!("select make_time({h}, {mi}, {sec})"),
            show(make_time(h, mi, sec), |t| time_out(t, &cfg)),
        ));
    }
    for (sql, ours) in cases.drain(..) {
        let theirs = query(&mut c, &sql);
        if theirs != ours {
            bad += 1;
            if bad <= 40 {
                eprintln!("{sql}\n  stock {theirs}\n  ours  {ours}");
            }
        }
    }
    eprintln!("date_diff: {total} cases, {bad} differ");
    assert_eq!(bad, 0);
}
