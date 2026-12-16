//! Date/time types: date, time, timetz, timestamp, timestamptz, interval.
//!
//! On-disk/Datum formats match stock (`datatype/timestamp.h`, `utils/date.h`):
//! - `date`: `Datum::ByVal` int32 days since 2000-01-01 (`i32::MIN`/`MAX` =
//!   -infinity/infinity).
//! - `time`: by-value int64 microseconds since midnight.
//! - `timestamp`, `timestamptz`: by-value int64 microseconds since
//!   2000-01-01 00:00 (UTC for timestamptz); `i64::MIN`/`MAX` = ±infinity.
//! - `timetz`: by-reference 12 bytes, LE int64 time + int32 zone (seconds
//!   west of UTC).
//! - `interval`: by-reference 16 bytes, LE int64 time (µs), int32 day,
//!   int32 month.
//!
//! Session settings that change parsing/output (DateStyle, IntervalStyle,
//! TimeZone, timezone_abbreviations) and the transaction/statement start
//! times are in [`DateTimeConfig`]; functions that need them are in
//! [`builtin_cx`](crate::builtin_cx), I/O through `TypeIo::input_cx` /
//! `output_cx`.
//!
//! Layout: this file has the shared types and conversions (`timestamp.c`
//! `timestamp2tm`/`tm2timestamp`, `datetime.c` `date2j`/`j2date`);
//! `parse` = `datetime.c` input, `encode` = `datetime.c` output, `tz` =
//! `src/timezone` (tzfile reader, `pg_localtime`), `tznames` = the
//! `timezone_abbreviations` files; `date`, `timestamp` = `date.c`,
//! `timestamp.c` SQL functions.

use std::sync::Arc;

use crate::Datum;

pub mod date;
pub mod encode;
pub mod parse;
pub mod timestamp;
pub mod tz;
pub mod tznames;

pub use tz::{Tz, TzDb};
pub use tznames::AbbrevTable;

pub type Timestamp = i64;
pub type TimestampTz = i64;
pub type DateAdt = i32;
pub type TimeAdt = i64;
/// Fractional seconds in microseconds (`fsec_t`).
pub type Fsec = i32;

// datatype/timestamp.h
pub const MAX_TIMESTAMP_PRECISION: i32 = 6;
pub const MAX_INTERVAL_PRECISION: i32 = 6;
pub const DAYS_PER_YEAR: f64 = 365.25;
pub const MONTHS_PER_YEAR: i32 = 12;
pub const DAYS_PER_MONTH: i32 = 30;
pub const DAYS_PER_WEEK: i32 = 7;
pub const HOURS_PER_DAY: i32 = 24;
pub const SECS_PER_YEAR: i64 = 36525 * 864;
pub const SECS_PER_DAY: i64 = 86400;
pub const SECS_PER_HOUR: i64 = 3600;
pub const SECS_PER_MINUTE: i64 = 60;
pub const MINS_PER_HOUR: i64 = 60;
pub const USECS_PER_DAY: i64 = 86_400_000_000;
pub const USECS_PER_HOUR: i64 = 3_600_000_000;
pub const USECS_PER_MINUTE: i64 = 60_000_000;
pub const USECS_PER_SEC: i64 = 1_000_000;
pub const MAX_TZDISP_HOUR: i32 = 15;
pub const TZDISP_LIMIT: i32 = (MAX_TZDISP_HOUR + 1) * SECS_PER_HOUR as i32;
pub const DT_NOBEGIN: i64 = i64::MIN;
pub const DT_NOEND: i64 = i64::MAX;
pub const DATEVAL_NOBEGIN: i32 = i32::MIN;
pub const DATEVAL_NOEND: i32 = i32::MAX;
pub const JULIAN_MINYEAR: i32 = -4713;
pub const JULIAN_MINMONTH: i32 = 11;
pub const JULIAN_MINDAY: i32 = 24;
pub const JULIAN_MAXYEAR: i32 = 5874898;
pub const JULIAN_MAXMONTH: i32 = 6;
pub const JULIAN_MAXDAY: i32 = 3;
pub const UNIX_EPOCH_JDATE: i32 = 2440588;
pub const POSTGRES_EPOCH_JDATE: i32 = 2451545;
pub const DATETIME_MIN_JULIAN: i32 = 0;
pub const DATE_END_JULIAN: i32 = 2147483494;
pub const TIMESTAMP_END_JULIAN: i32 = 109203528;
pub const MIN_TIMESTAMP: i64 = -211813488000000000;
pub const END_TIMESTAMP: i64 = 9223371331200000000;

pub fn is_valid_julian(y: i32, m: i32, _d: i32) -> bool {
    (y > JULIAN_MINYEAR || (y == JULIAN_MINYEAR && m >= JULIAN_MINMONTH))
        && (y < JULIAN_MAXYEAR || (y == JULIAN_MAXYEAR && m < JULIAN_MAXMONTH))
}
pub fn is_valid_date(d: i64) -> bool {
    ((DATETIME_MIN_JULIAN - POSTGRES_EPOCH_JDATE) as i64) <= d
        && d < (DATE_END_JULIAN - POSTGRES_EPOCH_JDATE) as i64
}
pub fn is_valid_timestamp(t: i64) -> bool {
    (MIN_TIMESTAMP..END_TIMESTAMP).contains(&t)
}
pub fn timestamp_not_finite(t: i64) -> bool {
    t == DT_NOBEGIN || t == DT_NOEND
}
pub fn date_not_finite(d: i32) -> bool {
    d == DATEVAL_NOBEGIN || d == DATEVAL_NOEND
}
pub fn isleap(y: i32) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// Days per month, `[isleap][month 0..=11]` (12 = 0 sentinel as in C).
pub const DAY_TAB: [[i32; 13]; 2] = [
    [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31, 0],
    [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31, 0],
];
pub const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
pub const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// `Interval`. ±infinity = all fields MIN / all MAX.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interval {
    pub time: i64,
    pub day: i32,
    pub month: i32,
}

impl Interval {
    pub const NOBEGIN: Interval = Interval {
        time: i64::MIN,
        day: i32::MIN,
        month: i32::MIN,
    };
    pub const NOEND: Interval = Interval {
        time: i64::MAX,
        day: i32::MAX,
        month: i32::MAX,
    };
    pub fn is_nobegin(&self) -> bool {
        *self == Self::NOBEGIN
    }
    pub fn is_noend(&self) -> bool {
        *self == Self::NOEND
    }
    pub fn not_finite(&self) -> bool {
        self.is_nobegin() || self.is_noend()
    }
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&self.time.to_le_bytes());
        b[8..12].copy_from_slice(&self.day.to_le_bytes());
        b[12..].copy_from_slice(&self.month.to_le_bytes());
        b
    }
    pub fn from_bytes(b: &[u8]) -> Interval {
        Interval {
            time: i64::from_le_bytes(b[..8].try_into().unwrap()),
            day: i32::from_le_bytes(b[8..12].try_into().unwrap()),
            month: i32::from_le_bytes(b[12..16].try_into().unwrap()),
        }
    }
    pub fn datum(&self) -> Datum {
        Datum::from_bytes(self.to_bytes().to_vec())
    }
}

/// `TimeTzADT`: time of day (µs) plus zone (seconds west of UTC).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TimeTz {
    pub time: i64,
    pub zone: i32,
}

impl TimeTz {
    pub fn to_bytes(&self) -> [u8; 12] {
        let mut b = [0u8; 12];
        b[..8].copy_from_slice(&self.time.to_le_bytes());
        b[8..].copy_from_slice(&self.zone.to_le_bytes());
        b
    }
    pub fn from_bytes(b: &[u8]) -> TimeTz {
        TimeTz {
            time: i64::from_le_bytes(b[..8].try_into().unwrap()),
            zone: i32::from_le_bytes(b[8..12].try_into().unwrap()),
        }
    }
    pub fn datum(&self) -> Datum {
        Datum::from_bytes(self.to_bytes().to_vec())
    }
}

/// `struct pg_tm`. In datetime code `year` is the full year and `mon` is
/// 1-based; [`Tz::localtime`] returns C `localtime` conventions (years since
/// 1900, 0-based month) like `pg_localtime`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tm {
    pub sec: i32,
    pub min: i32,
    pub hour: i32,
    pub mday: i32,
    pub mon: i32,
    pub year: i32,
    pub wday: i32,
    pub yday: i32,
    /// 1 = DST, 0 = standard, -1 = unknown.
    pub isdst: i32,
    /// Seconds east of UTC.
    pub gmtoff: i64,
    /// Zone abbreviation (`tm_zone`).
    pub zone: Option<String>,
}

/// `struct pg_itm`: an interval broken down for output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Itm {
    pub usec: i32,
    pub sec: i32,
    pub min: i32,
    pub hour: i64,
    pub mday: i32,
    pub mon: i32,
    pub year: i32,
}

/// `struct pg_itm_in`: an interval being parsed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItmIn {
    pub usec: i64,
    pub mday: i32,
    pub mon: i32,
    pub year: i32,
}

/// DateStyle's output format (`USE_*_DATES`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateStyle {
    #[default]
    Iso,
    Sql,
    Postgres,
    German,
    /// Only for interval output's internal use (`USE_XSD_DATES`).
    Xsd,
}

/// DateStyle's field order (`DATEORDER_*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateOrder {
    Ymd,
    Dmy,
    #[default]
    Mdy,
}

/// IntervalStyle (`INTSTYLE_*`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IntervalStyle {
    #[default]
    Postgres,
    PostgresVerbose,
    SqlStandard,
    Iso8601,
}

/// [`DateTimeConfig::xact_start`]: a timestamptz the statement's code may
/// move on (a COMMIT inside a procedure) through a shared reference.
#[derive(Debug, Default)]
pub struct XactStart(std::sync::atomic::AtomicI64);

impl XactStart {
    pub fn new(ts: TimestampTz) -> XactStart {
        XactStart(std::sync::atomic::AtomicI64::new(ts))
    }
    pub fn get(&self) -> TimestampTz {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn set(&self, ts: TimestampTz) {
        self.0.store(ts, std::sync::atomic::Ordering::Relaxed)
    }
}

impl Clone for XactStart {
    fn clone(&self) -> XactStart {
        XactStart::new(self.get())
    }
}

/// The session state date/time functions read: the DateStyle,
/// IntervalStyle, TimeZone and timezone_abbreviations GUCs, plus the
/// transaction and statement start times (`now()`, `statement_timestamp()`,
/// and the `now`/`today` input keywords).
#[derive(Clone, Debug)]
pub struct DateTimeConfig {
    pub date_style: DateStyle,
    pub date_order: DateOrder,
    pub interval_style: IntervalStyle,
    /// `session_timezone`.
    pub timezone: Arc<Tz>,
    /// Where zone names (`America/New_York`) are looked up.
    pub tzdb: Arc<TzDb>,
    /// The `timezone_abbreviations` set.
    pub abbrevs: Arc<AbbrevTable>,
    /// `GetCurrentTransactionStartTimestamp()` (set again when a procedure
    /// ends the transaction mid-statement).
    pub xact_start: XactStart,
    /// `GetCurrentStatementStartTimestamp()`.
    pub stmt_start: TimestampTz,
    /// The `max_stack_depth` GUC in kB: how deep json/jsonpath input may
    /// nest (not a date/time setting; this is the session struct the
    /// session-aware built-ins get).
    pub max_stack_depth_kb: i32,
    /// The session's custom (`prefix.name`) GUCs, for extension functions
    /// called while a statement is analyzed (no session yet): `ext::Cx::guc`.
    pub custom_gucs: Vec<(String, String)>,
    /// The default collation's case mapping (jsonpath `.lower()`/`.upper()`/`.initcap()`).
    pub case_mode: crate::CaseMode,
    /// WARNINGs raised by functions that only see this config (jsonpath
    /// datetime precision); the executor moves them to the session's notices.
    pub warnings: Arc<std::sync::Mutex<Vec<errors::PgError>>>,
    /// The `xmloption` GUC is DOCUMENT (else CONTENT), for xml input.
    pub xmloption_document: bool,
    /// The `xmlbinary` GUC is hex (else base64).
    pub xmlbinary_hex: bool,
    /// The database encoding (`GetDatabaseEncoding`, as named by
    /// `pg_encoding_to_char`): names are clipped at 63 stored bytes and jsonb
    /// keys ordered by their stored bytes (P1-350e); SQL_ASCII counts text by
    /// bytes (P1-350f).
    pub encoding: &'static str,
    /// `lc_monetary`, `lc_numeric` and `lc_time` data (money, to_char/to_number).
    pub locale: Arc<crate::locale::Locale>,
}

impl Default for DateTimeConfig {
    /// ISO, MDY; IntervalStyle postgres; TimeZone GMT; Default abbreviations;
    /// no tz database (only GMT and POSIX-style zone specs resolve); start
    /// times = the epoch 2000-01-01.
    fn default() -> Self {
        let tzdb = Arc::new(TzDb::builtin_only());
        DateTimeConfig {
            date_style: DateStyle::Iso,
            date_order: DateOrder::Mdy,
            interval_style: IntervalStyle::Postgres,
            timezone: tzdb.gmt(),
            tzdb,
            abbrevs: AbbrevTable::default_set(),
            xact_start: XactStart::default(),
            stmt_start: 0,
            max_stack_depth_kb: 2048,
            custom_gucs: Vec::new(),
            case_mode: crate::CaseMode::C,
            warnings: Default::default(),
            xmloption_document: false,
            xmlbinary_hex: false,
            encoding: "UTF8",
            locale: crate::locale::c_locale(),
        }
    }
}

// ---- GUC values (commands/variable.c check hooks) ----

/// `check_datestyle`: parse a DateStyle value starting from the current
/// setting (`SET datestyle = 'DMY'` keeps the output style). `default` is
/// the reset value, for the `DEFAULT` keyword. Ok = (style, order,
/// canonical string like `"ISO, MDY"`); Err = the GUC_check_errdetail text.
pub fn check_datestyle(
    value: &str,
    current: (DateStyle, DateOrder),
    default: &str,
) -> Result<(DateStyle, DateOrder, String), String> {
    let (mut style, mut order) = current;
    let (mut have_style, mut have_order, mut ok) = (false, false, true);
    for raw in value.split(',') {
        let tok = raw.trim().trim_matches('"');
        let t = tok.to_ascii_lowercase();
        let mut set_style = |s: DateStyle, have_style: &mut bool| {
            if *have_style && style != s {
                ok = false;
            }
            style = s;
            *have_style = true;
        };
        if t == "iso" {
            set_style(DateStyle::Iso, &mut have_style);
        } else if t == "sql" {
            set_style(DateStyle::Sql, &mut have_style);
        } else if t.starts_with("postgres") {
            set_style(DateStyle::Postgres, &mut have_style);
        } else if t == "german" {
            set_style(DateStyle::German, &mut have_style);
            if !have_order {
                order = DateOrder::Dmy;
            }
        } else if t == "ymd"
            || t == "dmy"
            || t.starts_with("euro")
            || t == "mdy"
            || t == "us"
            || t.starts_with("noneuro")
        {
            let o = match t.as_str() {
                "ymd" => DateOrder::Ymd,
                "mdy" | "us" => DateOrder::Mdy,
                _ if t.starts_with("noneuro") => DateOrder::Mdy,
                _ => DateOrder::Dmy,
            };
            if have_order && order != o {
                ok = false;
            }
            order = o;
            have_order = true;
        } else if t == "default" {
            let (s, o, _) = check_datestyle(default, current, "ISO, MDY")?;
            if !have_style {
                style = s;
            }
            if !have_order {
                order = o;
            }
        } else {
            return Err(errors::printf(
                "Unrecognized key word: \"%s\".",
                &[errors::Arg::from(tok)],
            ));
        }
    }
    if !ok {
        return Err("Conflicting \"DateStyle\" specifications.".into());
    }
    let s = match style {
        DateStyle::Iso => "ISO",
        DateStyle::Sql => "SQL",
        DateStyle::German => "German",
        _ => "Postgres",
    };
    let o = match order {
        DateOrder::Ymd => "YMD",
        DateOrder::Dmy => "DMY",
        DateOrder::Mdy => "MDY",
    };
    Ok((style, order, format!("{s}, {o}")))
}

/// IntervalStyle by name.
pub fn interval_style(value: &str) -> Option<IntervalStyle> {
    Some(match value.to_ascii_lowercase().as_str() {
        "postgres" => IntervalStyle::Postgres,
        "postgres_verbose" => IntervalStyle::PostgresVerbose,
        "sql_standard" => IntervalStyle::SqlStandard,
        "iso_8601" => IntervalStyle::Iso8601,
        _ => return None,
    })
}

/// `check_timezone`: a TimeZone value (zone name, POSIX spec, hours offset
/// like `-8`, or `INTERVAL '...'`). Err = (errmsg override, errdetail),
/// both optional, like the GUC_check_err* calls.
pub fn check_timezone(
    value: &str,
    tzdb: &TzDb,
) -> Result<Arc<Tz>, (Option<String>, Option<String>)> {
    let new_tz;
    if value.len() >= 8 && value[..8].eq_ignore_ascii_case("interval") {
        let rest =
            value[8..].trim_start_matches(|c: char| c.is_ascii() && crate::is_space(c as u8));
        let Some(body) = rest.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) else {
            return Err((None, None));
        };
        if body.contains('\'') {
            return Err((None, None));
        }
        let cfg = DateTimeConfig::default();
        let iv = parse::parse_date_time(body, 256)
            .and_then(|f| parse::decode_interval(&f, parse::INTERVAL_FULL_RANGE, &cfg))
            .ok()
            .and_then(|(_, itm)| itmin2interval(&itm).ok());
        // ponytail: C raises interval_in's error here; we report a plain
        // invalid value.
        let Some(iv) = iv else {
            return Err((None, None));
        };
        if iv.month != 0 {
            return Err((
                None,
                Some("Cannot specify months in time zone interval.".into()),
            ));
        }
        if iv.day != 0 {
            return Err((
                None,
                Some("Cannot specify days in time zone interval.".into()),
            ));
        }
        new_tz = tzdb.tzset_offset(-(iv.time / USECS_PER_SEC));
    } else {
        let (hours, n, _) = parse::strtod(value.as_bytes());
        if n != 0 && n == value.len() {
            new_tz = tzdb.tzset_offset((-hours * SECS_PER_HOUR as f64) as i64);
        } else {
            let Some(z) = tzdb.tzset(value) else {
                return Err((None, None));
            };
            if !z.acceptable() {
                return Err((
                    Some(errors::printf(
                        "time zone \"%s\" appears to use leap seconds",
                        &[errors::Arg::from(value)],
                    )),
                    Some("PostgreSQL does not support leap seconds.".into()),
                ));
            }
            new_tz = Some(z);
        }
    }
    new_tz.ok_or((None, Some("UTC timezone offset is out of range.".into())))
}

impl DateTimeConfig {
    /// A config from GUC values as SHOW prints them (`DateStyle` "ISO, MDY",
    /// `IntervalStyle` "postgres", `TimeZone` "America/Los_Angeles").
    /// Unparseable values fall back to the defaults (the GUC layer
    /// validates on SET).
    pub fn from_gucs(
        tzdb: Arc<TzDb>,
        abbrevs: Arc<AbbrevTable>,
        datestyle: &str,
        intervalstyle: &str,
        timezone: &str,
    ) -> DateTimeConfig {
        let (date_style, date_order, _) = check_datestyle(
            datestyle,
            (DateStyle::Iso, DateOrder::Mdy),
            "ISO, MDY",
        )
        .unwrap_or((DateStyle::Iso, DateOrder::Mdy, String::new()));
        let timezone = check_timezone(timezone, &tzdb).unwrap_or_else(|_| tzdb.gmt());
        DateTimeConfig {
            date_style,
            date_order,
            interval_style: interval_style(intervalstyle).unwrap_or_default(),
            timezone,
            tzdb,
            abbrevs,
            xact_start: XactStart::default(),
            stmt_start: 0,
            max_stack_depth_kb: 2048,
            custom_gucs: Vec::new(),
            case_mode: crate::CaseMode::C,
            warnings: Default::default(),
            xmloption_document: false,
            xmlbinary_hex: false,
            encoding: "UTF8",
            locale: crate::locale::c_locale(),
        }
    }
}

// ---- conversions shared by everything (datetime.c, timestamp.c) ----

/// `date2j`: calendar date to Julian day. Wraps like C on absurd years.
pub fn date2j(year: i32, month: i32, day: i32) -> i32 {
    let (mut y, mut m) = (year, month);
    if m > 2 {
        m += 1;
        y = y.wrapping_add(4800);
    } else {
        m += 13;
        y = y.wrapping_add(4799);
    }
    let century = y / 100;
    let mut julian = y.wrapping_mul(365).wrapping_sub(32167);
    julian = julian
        .wrapping_add(y / 4)
        .wrapping_sub(century)
        .wrapping_add(century / 4);
    julian.wrapping_add(7834 * m / 256).wrapping_add(day)
}

/// `j2date`: Julian day to (year, month, day).
pub fn j2date(jd: i32) -> (i32, i32, i32) {
    let mut julian = jd as u32;
    julian = julian.wrapping_add(32044);
    let mut quad = julian / 146097;
    let extra = (julian.wrapping_sub(quad.wrapping_mul(146097)))
        .wrapping_mul(4)
        .wrapping_add(3);
    julian = julian
        .wrapping_add(60)
        .wrapping_add(quad.wrapping_mul(3))
        .wrapping_add(extra / 146097);
    quad = julian / 1461;
    julian = julian.wrapping_sub(quad.wrapping_mul(1461));
    let mut y = (julian.wrapping_mul(4) / 1461) as i32;
    julian = if y != 0 {
        (julian + 305) % 365
    } else {
        (julian + 306) % 366
    } + 123;
    y = y.wrapping_add(quad.wrapping_mul(4) as i32);
    let year = y.wrapping_sub(4800);
    let quad = julian * 2141 / 65536;
    let day = (julian - 7834 * quad / 256) as i32;
    let month = ((quad + 10) % MONTHS_PER_YEAR as u32 + 1) as i32;
    (year, month, day)
}

/// `j2day`: day of week, 0..6 = Sun..Sat.
pub fn j2day(date: i32) -> i32 {
    let d = (date as i64 + 1) % 7;
    (if d < 0 { d + 7 } else { d }) as i32
}

/// `dt2time`: µs since midnight to (hour, min, sec, fsec).
pub fn dt2time(jd: i64) -> (i32, i32, i32, Fsec) {
    let mut time = jd;
    let hour = time / USECS_PER_HOUR;
    time -= hour * USECS_PER_HOUR;
    let min = time / USECS_PER_MINUTE;
    time -= min * USECS_PER_MINUTE;
    let sec = time / USECS_PER_SEC;
    let fsec = time - sec * USECS_PER_SEC;
    (hour as i32, min as i32, sec as i32, fsec as i32)
}

/// `time2t`.
pub fn time2t(hour: i32, min: i32, sec: i32, fsec: Fsec) -> i64 {
    (((hour * MINS_PER_HOUR as i32 + min) * SECS_PER_MINUTE as i32 + sec) as i64) * USECS_PER_SEC
        + fsec as i64
}

/// `dt2local`.
pub fn dt2local(dt: i64, timezone: i32) -> i64 {
    dt - timezone as i64 * USECS_PER_SEC
}

/// `timestamp2tm`: split a timestamp. With `attz` (timestamptz), rotates
/// into that zone and returns the zone offset (seconds west, `*tzp`); the
/// zone abbreviation is `tm.zone`. `Err(())` = out of range.
#[allow(clippy::result_unit_err)] // Err = C's -1 (out of range)
pub fn timestamp2tm(dt: Timestamp, attz: Option<&Tz>) -> Result<(Tm, Fsec, i32), ()> {
    let mut time = dt;
    let mut date = time / USECS_PER_DAY;
    if date != 0 {
        time -= date * USECS_PER_DAY;
    }
    if time < 0 {
        time += USECS_PER_DAY;
        date -= 1;
    }
    date += POSTGRES_EPOCH_JDATE as i64;
    if date < 0 || date > i32::MAX as i64 {
        return Err(());
    }
    let mut tm = Tm::default();
    (tm.year, tm.mon, tm.mday) = j2date(date as i32);
    let fsec;
    (tm.hour, tm.min, tm.sec, fsec) = dt2time(time);
    tm.isdst = -1;
    let Some(tz) = attz else {
        return Ok((tm, fsec, 0));
    };
    let utime = (dt - fsec as i64) / USECS_PER_SEC
        + (POSTGRES_EPOCH_JDATE - UNIX_EPOCH_JDATE) as i64 * SECS_PER_DAY;
    match tz.localtime(utime) {
        Some(tx) => {
            tm.year = tx.year + 1900;
            tm.mon = tx.mon + 1;
            tm.mday = tx.mday;
            tm.hour = tx.hour;
            tm.min = tx.min;
            tm.sec = tx.sec;
            tm.isdst = tx.isdst;
            tm.gmtoff = tx.gmtoff;
            tm.zone = tx.zone;
            let tzp = -tm.gmtoff as i32;
            Ok((tm, fsec, tzp))
        }
        // ponytail: C only takes this branch when pg_time_t can't hold the
        // value (never with int64); pg_localtime failing is treated the same.
        None => Ok((tm, fsec, 0)),
    }
}

/// `tm2timestamp`: `tzp` = zone offset in seconds west (timestamptz), or
/// `None` for a plain timestamp. `Err(())` = out of range.
#[allow(clippy::result_unit_err)]
pub fn tm2timestamp(tm: &Tm, fsec: Fsec, tzp: Option<i32>) -> Result<Timestamp, ()> {
    if !is_valid_julian(tm.year, tm.mon, tm.mday) {
        return Err(());
    }
    let date = (date2j(tm.year, tm.mon, tm.mday) - POSTGRES_EPOCH_JDATE) as i64;
    let time = time2t(tm.hour, tm.min, tm.sec, fsec);
    let mut result = date
        .checked_mul(USECS_PER_DAY)
        .and_then(|r| r.checked_add(time))
        .ok_or(())?;
    if let Some(tz) = tzp {
        result = dt2local(result, -tz);
    }
    if !is_valid_timestamp(result) {
        return Err(());
    }
    Ok(result)
}

/// `interval2itm`.
pub fn interval2itm(span: Interval) -> Itm {
    let mut time = span.time;
    let hour = time / USECS_PER_HOUR;
    time -= hour * USECS_PER_HOUR;
    let min = time / USECS_PER_MINUTE;
    time -= min * USECS_PER_MINUTE;
    let sec = time / USECS_PER_SEC;
    time -= sec * USECS_PER_SEC;
    Itm {
        year: span.month / MONTHS_PER_YEAR,
        mon: span.month % MONTHS_PER_YEAR,
        mday: span.day,
        hour,
        min: min as i32,
        sec: sec as i32,
        usec: time as i32,
    }
}

/// `itm2interval`: `Err(())` on overflow or an infinite result.
#[allow(clippy::result_unit_err)]
pub fn itm2interval(itm: &Itm) -> Result<Interval, ()> {
    let total_months = itm.year as i64 * MONTHS_PER_YEAR as i64 + itm.mon as i64;
    let month = i32::try_from(total_months).map_err(|_| ())?;
    let time = itm
        .hour
        .checked_mul(USECS_PER_HOUR)
        .and_then(|t| t.checked_add(itm.min as i64 * USECS_PER_MINUTE))
        .and_then(|t| t.checked_add(itm.sec as i64 * USECS_PER_SEC))
        .and_then(|t| t.checked_add(itm.usec as i64))
        .ok_or(())?;
    let span = Interval {
        time,
        day: itm.mday,
        month,
    };
    if span.not_finite() {
        return Err(());
    }
    Ok(span)
}

/// `itmin2interval`.
#[allow(clippy::result_unit_err)]
pub fn itmin2interval(itm: &ItmIn) -> Result<Interval, ()> {
    let total_months = itm.year as i64 * MONTHS_PER_YEAR as i64 + itm.mon as i64;
    Ok(Interval {
        month: i32::try_from(total_months).map_err(|_| ())?,
        day: itm.mday,
        time: itm.usec,
    })
}

/// Unix seconds → timestamptz (`time_t_to_timestamptz`).
pub fn time_t_to_timestamptz(t: i64) -> TimestampTz {
    (t - (POSTGRES_EPOCH_JDATE - UNIX_EPOCH_JDATE) as i64 * SECS_PER_DAY) * USECS_PER_SEC
}

/// `ExecEvalSQLValueFunction` for the date/time keywords (CURRENT_DATE,
/// CURRENT_TIME[(p)], CURRENT_TIMESTAMP[(p)], LOCALTIME[(p)],
/// LOCALTIMESTAMP[(p)]): (result type OID, value). `None` for the other
/// ops (CURRENT_USER, ...). `typmod` is the node's (-1 = none).
pub fn sql_value_function(
    op: parser::ast::SqlValueFunctionOp,
    typmod: i32,
    cfg: &DateTimeConfig,
) -> Option<crate::Result<(crate::Oid, Datum)>> {
    use crate::typoid;
    use parser::ast::SqlValueFunctionOp::*;
    Some(match op {
        CurrentDate => date::current_date(cfg).map(|d| (typoid::DATE, Datum::from_i32(d))),
        CurrentTime | CurrentTimeN => {
            date::current_time(typmod, cfg).map(|t| (typoid::TIMETZ, t.datum()))
        }
        CurrentTimestamp | CurrentTimestampN => timestamp::get_sql_current_timestamp(typmod, cfg)
            .map(|t| (typoid::TIMESTAMPTZ, Datum::from_i64(t))),
        Localtime | LocaltimeN => {
            date::local_time(typmod, cfg).map(|t| (typoid::TIME, Datum::from_i64(t)))
        }
        Localtimestamp | LocaltimestampN => timestamp::get_sql_local_timestamp(typmod, cfg)
            .map(|t| (typoid::TIMESTAMP, Datum::from_i64(t))),
        _ => return None,
    })
}

/// The current wall-clock time as a timestamptz (`GetCurrentTimestamp`).
pub fn current_timestamp() -> TimestampTz {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    time_t_to_timestamptz(d.as_secs() as i64) + d.subsec_micros() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn julian() {
        assert_eq!(date2j(2000, 1, 1), POSTGRES_EPOCH_JDATE);
        assert_eq!(date2j(1970, 1, 1), UNIX_EPOCH_JDATE);
        assert_eq!(date2j(JULIAN_MAXYEAR, 1, 1), DATE_END_JULIAN);
        assert_eq!(date2j(294277, 1, 1), TIMESTAMP_END_JULIAN);
        for jd in [0, 1, 2451545, 2440588, 100000, 2147483494] {
            let (y, m, d) = j2date(jd);
            assert_eq!(date2j(y, m, d), jd);
        }
        assert_eq!(j2date(0), (-4713, 11, 24));
        assert_eq!(j2day(POSTGRES_EPOCH_JDATE), 6); // 2000-01-01 was a Saturday
    }
}
