//! Differential test of `datetime::tz` against the shared stock 19.0
//! server: for every zone in stock's tzdata (plus POSIX specs), the local
//! time, UTC offset and abbreviation of many Unix times (random, far
//! past/future, and either side of each `next_dst_boundary` result) must
//! match `to_timestamp(t)` in that `TimeZone`.
//!
//! Skips quietly when the stock server or its tzdata isn't there.
//! `TZ_DIFF_N` = random times per zone (default 30), `TZ_DIFF_SEED`.

use difftest::client::{Client, Config};
use types::datetime::tz::DstBoundary;
use types::datetime::{TzDb, date2j};
use wire::BackendMessage as B;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo) as u64) as i64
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

/// All rows of the last result, or the error message.
fn rows(c: &mut Client, sql: &str) -> Result<Vec<Vec<String>>, String> {
    let o = c.run(sql, None, false, false);
    assert!(o.lost.is_none(), "lost connection on {sql}");
    let mut out = vec![];
    for m in o.msgs {
        match m {
            B::DataRow(cols) => out.push(
                cols.into_iter()
                    .map(|c| c.map_or("NULL".into(), |v| String::from_utf8(v).unwrap()))
                    .collect(),
            ),
            B::ErrorResponse(f) => {
                let m = f.iter().find(|x| x.0 == b'M').unwrap();
                return Err(String::from_utf8_lossy(&m.1).into_owned());
            }
            _ => {}
        }
    }
    Ok(out)
}

fn zones(dir: &std::path::Path, prefix: &str, out: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let n = e.file_name().into_string().unwrap();
        let name = format!("{prefix}{n}");
        if e.file_type().unwrap().is_dir() {
            zones(&e.path(), &format!("{name}/"), out);
        } else {
            out.push(name);
        }
    }
}

#[test]
fn tz_against_stock() {
    let (Some(mut c), Some(dir)) = (stock(), TzDb::find_dir()) else {
        eprintln!("stock server or tzdata not available; skipping");
        return;
    };
    let n: usize = std::env::var("TZ_DIFF_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let seed = std::env::var("TZ_DIFF_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0x5eed_1234_u64);
    let mut rng = Rng(seed);
    let db = TzDb::new(&dir);
    let mut names = vec![];
    zones(&dir, "", &mut names);
    names.sort();
    names.extend(
        [
            "GMT",
            "EST5EDT,M3.2.0,M11.1.0",
            "<+03>-3",
            "<-0330>+0330",
            "XYZ5ABC,M4.1.0/1,J300/26",
            "FOO-2BAR,J60/0,200",
            "AAA-14:30",
        ]
        .map(String::from),
    );
    let fixed = [
        -200_000_000_000i64,
        -10_000_000_000,
        -5_000_000_000,
        -2_208_988_800,
        -1_000_000_000,
        -1,
        0,
        1_000_000_000,
        1_500_000_000,
        2_000_000_000,
        2_147_483_648,
        4_000_000_000,
        10_000_000_000,
        100_000_000_000,
        9_000_000_000_000,
    ];
    let (mut checked, mut bad, mut zones_n) = (0, 0, 0);
    for name in &names {
        let Some(tz) = db.tzset(name) else {
            let r = rows(&mut c, &format!("set timezone = '{name}'"));
            assert!(r.is_err(), "we reject zone {name}, stock accepts it");
            continue;
        };
        zones_n += 1;
        // canonical spelling from a lower-cased lookup, like SHOW TimeZone
        let lower = name.to_lowercase();
        let canon = rows(&mut c, &format!("set timezone = '{lower}'; show timezone")).unwrap();
        assert_eq!(db.tzset(&lower).unwrap().name(), canon[0][0], "{name}");
        let mut ts: Vec<i64> = fixed.to_vec();
        for i in 0..n {
            let t = if i % 5 == 0 {
                rng.range(-200_000_000_000, 9_000_000_000_000)
            } else {
                rng.range(-5_000_000_000, 5_000_000_000)
            };
            ts.push(t);
            // next_dst_boundary must agree with localtime at both sides.
            let lt = tz.localtime(t).unwrap();
            match tz.next_dst_boundary(t) {
                DstBoundary::None { gmtoff, isdst } => {
                    assert_eq!((lt.gmtoff, lt.isdst), (gmtoff, isdst as i32), "{name} {t}")
                }
                DstBoundary::Next {
                    before_gmtoff,
                    before_isdst,
                    boundary,
                    after_gmtoff,
                    after_isdst,
                } => {
                    assert!(boundary > t, "{name} {t}");
                    assert_eq!(
                        (lt.gmtoff, lt.isdst),
                        (before_gmtoff, before_isdst as i32),
                        "{name} {t}"
                    );
                    let a = tz.localtime(boundary).unwrap();
                    assert_eq!(
                        (a.gmtoff, a.isdst),
                        (after_gmtoff, after_isdst as i32),
                        "{name} {boundary}"
                    );
                    if boundary < 9_000_000_000_000 {
                        ts.extend([boundary - 1, boundary, boundary + 1]);
                    }
                }
            }
        }
        ts.retain(|&t| (-210_000_000_000..9_200_000_000_000).contains(&t));
        ts.sort();
        ts.dedup();
        let list: Vec<String> = ts.iter().map(|t| t.to_string()).collect();
        let sql = format!(
            "set timezone = '{name}'; select t, extract(epoch from x::timestamp)::bigint, \
             extract(timezone from x)::int, to_char(x, 'TZ') \
             from (select t, 'epoch'::timestamptz + make_interval(hours => (t / 3600 / 2)::int) \
             + make_interval(hours => (t / 3600 - t / 3600 / 2)::int) + make_interval(secs => t % 3600) x \
             from unnest('{{{}}}'::bigint[]) t) s order by 1",
            list.join(",")
        );
        let got = rows(&mut c, &sql).unwrap_or_else(|e| panic!("{name}: {e}"));
        for (row, &t) in got.iter().zip(&ts) {
            let tm = tz.localtime(t).unwrap();
            let local = (date2j(tm.year + 1900, tm.mon + 1, tm.mday) as i64 - 2440588) * 86400
                + tm.hour as i64 * 3600
                + tm.min as i64 * 60
                + tm.sec as i64;
            let ours = vec![
                t.to_string(),
                local.to_string(),
                tm.gmtoff.to_string(),
                tm.zone.clone().unwrap_or_default(),
            ];
            checked += 1;
            if &ours != row {
                bad += 1;
                if bad <= 20 {
                    eprintln!("{name}: ours {ours:?} stock {row:?}");
                }
            }
        }
    }
    eprintln!("tz_diff: {zones_n} zones, {checked} times, {bad} differ");
    assert_eq!(bad, 0);
}
