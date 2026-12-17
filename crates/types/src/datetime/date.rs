//! `date`, `time`, `timetz`: matches src/backend/utils/adt/date.c.
//!
//! Functions are named after their C function; session-dependent ones take
//! `&DateTimeConfig` last. C functions that can return NULL for a non-NULL
//! input (`timestamp_time(infinity)`, `extract(day from 'infinity'::date)`)
//! return `Option` here.

use std::cmp::Ordering;

use errors::{PgError, error, sqlstate};

use super::encode::{encode_date_only, encode_interval, encode_special_date, encode_time_only};
use super::parse::*;
use super::*;
use crate::{Result, getarray, hashfn, int8_numeric, int64_div_fast_to_numeric, numeric_in};

/// `MAX_TIME_PRECISION`.
pub const MAX_TIME_PRECISION: i32 = 6;

macro_rules! dt_range {
    ($msg:literal) => {
        error!(sqlstate::DATETIME_VALUE_OUT_OF_RANGE, $msg)
    };
}

fn ts_out_of_range() -> PgError {
    dt_range!("timestamp out of range")
}

/// `downcase_truncate_identifier(units, false)`.
pub(crate) fn lowunits(units: &[u8]) -> String {
    let s = String::from_utf8_lossy(units).to_ascii_lowercase();
    let mut n = s.len().min(63);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s[..n].to_string()
}

/// `DecodeUnits`, falling back to `DecodeSpecial`, as the extract functions do.
fn decode_extract_units(low: &str) -> (i32, i32) {
    let (t, v) = decode_units(low);
    if t == UNKNOWN_FIELD {
        decode_special(low)
    } else {
        (t, v)
    }
}

fn unit_not_supported(low: &str, typ: &str) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "unit \"%s\" not supported for type %s", low, typ
    )
}
fn unit_not_recognized(low: &str, typ: &str) -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "unit \"%s\" not recognized for type %s", low, typ
    )
}

fn hash_uint32(v: u32) -> i32 {
    hashfn::hash_bytes(&v.to_le_bytes()) as i32
}
fn hash_uint32_extended(v: u32, seed: i64) -> i64 {
    hashfn::hash_bytes_extended(&v.to_le_bytes(), seed as u64) as i64
}
/// `hashint8`'s folding of an int64 to 32 bits.
fn int8fold(v: i64) -> u32 {
    let (lo, hi) = (v as u32, (v >> 32) as u32);
    lo ^ if v >= 0 { hi } else { !hi }
}

/// The parse errors of `ParseDateTime` + `Decode*` for `s`.
fn parse_err(e: &DtErr, s: &str, typ: &str) -> PgError {
    date_time_parse_error(e, s, typ)
}

// ---------------------------------------------------------------- typmods

/// `anytime_typmod_check`: the precision, plus the WARNING when reduced.
pub fn anytime_typmod_check(istz: bool, typmod: i32) -> Result<(i32, Option<PgError>)> {
    let tz = if istz { " WITH TIME ZONE" } else { "" };
    if typmod < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "TIME(%d)%s precision must not be negative", typmod, tz
        ));
    }
    if typmod > MAX_TIME_PRECISION {
        let w = errors::report!(
            Warning,
            sqlstate::INVALID_PARAMETER_VALUE,
            "TIME(%d)%s precision reduced to maximum allowed, %d",
            typmod,
            tz,
            MAX_TIME_PRECISION
        );
        return Ok((MAX_TIME_PRECISION, Some(w)));
    }
    Ok((typmod, None))
}

/// `anytime_typmodout`.
pub fn anytime_typmodout(istz: bool, typmod: i32) -> String {
    let tz = if istz {
        " with time zone"
    } else {
        " without time zone"
    };
    if typmod >= 0 {
        format!("({typmod}){tz}")
    } else {
        tz.to_string()
    }
}

/// `AdjustTimeForTypmod`.
pub fn adjust_time_for_typmod(time: i64, typmod: i32) -> i64 {
    const SCALES: [i64; 7] = [1000000, 100000, 10000, 1000, 100, 10, 1];
    const OFFSETS: [i64; 7] = [500000, 50000, 5000, 500, 50, 5, 0];
    if (0..=MAX_TIME_PRECISION).contains(&typmod) {
        let (s, o) = (SCALES[typmod as usize], OFFSETS[typmod as usize]);
        if time >= 0 {
            (time + o) / s * s
        } else {
            -(((-time) + o) / s * s)
        }
    } else {
        time
    }
}

// ---------------------------------------------------------------- date

/// `GetEpochTime`: 1970-01-01 00:00:00.
fn epoch_tm() -> Tm {
    Tm {
        year: 1970,
        mon: 1,
        mday: 1,
        ..Tm::default()
    }
}

/// `date_in`.
pub fn date_in(s: &str, cfg: &DateTimeConfig) -> Result<DateAdt> {
    // A valid ISO "YYYY-MM-DD" (what COPY loads by the million) is y-m-d
    // under every DateStyle: skip the general parser; anything else,
    // including every error, takes it.
    if let &[y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1] = s.as_bytes()
        && [y0, y1, y2, y3, m0, m1, d0, d1]
            .iter()
            .all(u8::is_ascii_digit)
    {
        let n = |a: &[u8]| a.iter().fold(0, |v, &c| v * 10 + (c - b'0') as i32);
        let (y, m, d) = (n(&[y0, y1, y2, y3]), n(&[m0, m1]), n(&[d0, d1]));
        if y >= 1
            && (1..=12).contains(&m)
            && d >= 1
            && d <= DAY_TAB[isleap(y) as usize][(m - 1) as usize]
        {
            return Ok(date2j(y, m, d) - POSTGRES_EPOCH_JDATE);
        }
    }
    let d = parse_date_time(s, MAXDATELEN + 1)
        .and_then(|f| decode_date_time(&f, cfg))
        .map_err(|e| parse_err(&e, s, "date"))?;
    let tm = match d.dtype {
        DTK_DATE => d.tm,
        DTK_EPOCH => epoch_tm(),
        DTK_LATE => return Ok(DATEVAL_NOEND),
        DTK_EARLY => return Ok(DATEVAL_NOBEGIN),
        _ => return Err(parse_err(&DtErr::BadFormat, s, "date")),
    };
    let range = || {
        error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "date out of range: \"%s\"", s
        )
    };
    if !is_valid_julian(tm.year, tm.mon, tm.mday) {
        return Err(range());
    }
    let date = date2j(tm.year, tm.mon, tm.mday) - POSTGRES_EPOCH_JDATE;
    if !is_valid_date(date as i64) {
        return Err(range());
    }
    Ok(date)
}

/// `date_out`.
pub fn date_out(date: DateAdt, cfg: &DateTimeConfig) -> String {
    if date_not_finite(date) {
        return encode_special_date(date).to_string();
    }
    let mut tm = Tm::default();
    (tm.year, tm.mon, tm.mday) = j2date(date + POSTGRES_EPOCH_JDATE);
    encode_date_only(&tm, cfg.date_style, cfg.date_order)
}

/// `date_recv`.
pub fn date_recv(buf: &mut &[u8]) -> Result<DateAdt> {
    let d = getarray(buf).map(i32::from_be_bytes)?;
    if !date_not_finite(d) && !is_valid_date(d as i64) {
        return Err(dt_range!("date out of range"));
    }
    Ok(d)
}

/// `date_send`.
pub fn date_send(date: DateAdt) -> Vec<u8> {
    date.to_be_bytes().into()
}

/// `make_date`.
pub fn make_date(year: i32, mon: i32, mday: i32) -> Result<DateAdt> {
    let mut y = year;
    let bad = |code, y: i32, msg: &'static str| match msg {
        "f" => error!(
            code,
            "date field value out of range: %d-%02d-%02d", y, mon, mday
        ),
        _ => error!(code, "date out of range: %d-%02d-%02d", y, mon, mday),
    };
    let bc = y < 0;
    if bc {
        y = y
            .checked_neg()
            .ok_or_else(|| bad(sqlstate::DATETIME_FIELD_OVERFLOW, year, "f"))?;
    }
    let mut tm = Tm {
        year: y,
        mon,
        mday,
        ..Tm::default()
    };
    let ok = validate_date(DTK_DATE_M, false, false, bc, &mut tm);
    let y = tm.year;
    if ok.is_err() {
        return Err(bad(sqlstate::DATETIME_FIELD_OVERFLOW, y, "f"));
    }
    if !is_valid_julian(y, mon, mday) {
        return Err(bad(sqlstate::DATETIME_VALUE_OUT_OF_RANGE, y, "r"));
    }
    let date = date2j(y, mon, mday) - POSTGRES_EPOCH_JDATE;
    if !is_valid_date(date as i64) {
        return Err(bad(sqlstate::DATETIME_VALUE_OUT_OF_RANGE, y, "r"));
    }
    Ok(date)
}

/// `GetSQLCurrentDate` (CURRENT_DATE).
pub fn current_date(cfg: &DateTimeConfig) -> Result<DateAdt> {
    let (tm, _, _) = get_current_time_usec(cfg)?;
    Ok(date2j(tm.year, tm.mon, tm.mday) - POSTGRES_EPOCH_JDATE)
}

/// `GetSQLCurrentTime` (CURRENT_TIME[(n)]); `typmod` -1 = none.
pub fn current_time(typmod: i32, cfg: &DateTimeConfig) -> Result<TimeTz> {
    let (tm, fsec, tz) = get_current_time_usec(cfg)?;
    let mut r = tm2timetz(&tm, fsec, tz);
    r.time = adjust_time_for_typmod(r.time, typmod);
    Ok(r)
}

/// `GetSQLLocalTime` (LOCALTIME[(n)]).
pub fn local_time(typmod: i32, cfg: &DateTimeConfig) -> Result<TimeAdt> {
    let (tm, fsec, _) = get_current_time_usec(cfg)?;
    Ok(adjust_time_for_typmod(tm2time(&tm, fsec), typmod))
}

pub fn date_cmp(a: DateAdt, b: DateAdt) -> Ordering {
    a.cmp(&b)
}

pub fn hashdate(d: DateAdt) -> i32 {
    hash_uint32(d as u32)
}
pub fn hashdateextended(d: DateAdt, seed: i64) -> i64 {
    hash_uint32_extended(d as u32, seed)
}

pub fn date_finite(d: DateAdt) -> bool {
    !date_not_finite(d)
}

/// `date_mi`.
pub fn date_mi(a: DateAdt, b: DateAdt) -> Result<i32> {
    if date_not_finite(a) || date_not_finite(b) {
        return Err(dt_range!("cannot subtract infinite dates"));
    }
    Ok(a.wrapping_sub(b))
}

/// `date_pli`.
pub fn date_pli(d: DateAdt, days: i32) -> Result<DateAdt> {
    if date_not_finite(d) {
        return Ok(d);
    }
    match d.checked_add(days) {
        Some(r) if is_valid_date(r as i64) => Ok(r),
        _ => Err(dt_range!("date out of range")),
    }
}

/// `date_mii`.
pub fn date_mii(d: DateAdt, days: i32) -> Result<DateAdt> {
    if date_not_finite(d) {
        return Ok(d);
    }
    match d.checked_sub(days) {
        Some(r) if is_valid_date(r as i64) => Ok(r),
        _ => Err(dt_range!("date out of range")),
    }
}

/// `date2timestamp_safe`: `Err(clamped)` is the soft-error case.
pub fn date2timestamp_safe(d: DateAdt) -> std::result::Result<Timestamp, Timestamp> {
    if d == DATEVAL_NOBEGIN {
        Ok(DT_NOBEGIN)
    } else if d == DATEVAL_NOEND {
        Ok(DT_NOEND)
    } else if d >= TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE {
        Err(DT_NOEND)
    } else {
        Ok(d as i64 * USECS_PER_DAY)
    }
}

fn date_range_for_ts() -> PgError {
    dt_range!("date out of range for timestamp")
}

/// `date2timestamp` (`date_timestamp`).
pub fn date2timestamp(d: DateAdt) -> Result<Timestamp> {
    date2timestamp_safe(d).map_err(|_| date_range_for_ts())
}

/// `date2timestamptz_safe`.
pub fn date2timestamptz_safe(
    d: DateAdt,
    cfg: &DateTimeConfig,
) -> std::result::Result<TimestampTz, TimestampTz> {
    if d == DATEVAL_NOBEGIN {
        return Ok(DT_NOBEGIN);
    }
    if d == DATEVAL_NOEND {
        return Ok(DT_NOEND);
    }
    if d >= TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE {
        return Err(DT_NOEND);
    }
    let mut tm = Tm::default();
    (tm.year, tm.mon, tm.mday) = j2date(d + POSTGRES_EPOCH_JDATE);
    let tz = determine_timezone_offset(&mut tm, &cfg.timezone);
    let r = d as i64 * USECS_PER_DAY + tz as i64 * USECS_PER_SEC;
    if !is_valid_timestamp(r) {
        return Err(if r < MIN_TIMESTAMP {
            DT_NOBEGIN
        } else {
            DT_NOEND
        });
    }
    Ok(r)
}

/// `date2timestamptz` (`date_timestamptz`).
pub fn date_timestamptz(d: DateAdt, cfg: &DateTimeConfig) -> Result<TimestampTz> {
    date2timestamptz_safe(d, cfg).map_err(|_| date_range_for_ts())
}

/// `date2timestamp_no_overflow`.
pub fn date2timestamp_no_overflow(d: DateAdt) -> f64 {
    match d {
        DATEVAL_NOBEGIN => -f64::MAX,
        DATEVAL_NOEND => f64::MAX,
        _ => d as f64 * USECS_PER_DAY as f64,
    }
}

/// `date_cmp_timestamp_internal`.
pub fn date_cmp_timestamp(d: DateAdt, ts: Timestamp) -> Ordering {
    match date2timestamp_safe(d) {
        Err(_) => {
            if ts == DT_NOEND {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        Ok(t) => t.cmp(&ts),
    }
}

/// `date_cmp_timestamptz_internal`.
pub fn date_cmp_timestamptz(d: DateAdt, ts: TimestampTz, cfg: &DateTimeConfig) -> Ordering {
    match date2timestamptz_safe(d, cfg) {
        Err(DT_NOEND) => {
            if ts == DT_NOEND {
                Ordering::Less
            } else {
                Ordering::Greater
            }
        }
        Err(_) => {
            if ts == DT_NOBEGIN {
                Ordering::Greater
            } else {
                Ordering::Less
            }
        }
        Ok(t) => t.cmp(&ts),
    }
}

/// `in_range_date_interval`.
pub fn in_range_date_interval(
    val: DateAdt,
    base: DateAdt,
    offset: Interval,
    sub: bool,
    less: bool,
) -> Result<bool> {
    let v = date2timestamp(val)?;
    let b = date2timestamp(base)?;
    super::timestamp::in_range_timestamp_interval(v, b, offset, sub, less)
}

/// `extract_date`: `None` = NULL (oscillating units of an infinite date).
pub fn extract_date(units: &[u8], date: DateAdt) -> Result<Option<Vec<u8>>> {
    let low = lowunits(units);
    let (typ, val) = decode_extract_units(&low);
    if date_not_finite(date) && (typ == UNITS || typ == RESERV) {
        return match val {
            DTK_DAY | DTK_MONTH | DTK_QUARTER | DTK_WEEK | DTK_DOW | DTK_ISODOW | DTK_DOY => {
                Ok(None)
            }
            DTK_YEAR | DTK_DECADE | DTK_CENTURY | DTK_MILLENNIUM | DTK_JULIAN | DTK_ISOYEAR
            | DTK_EPOCH => {
                let s = if date == DATEVAL_NOBEGIN {
                    "-Infinity"
                } else {
                    "Infinity"
                };
                numeric_in(s, -1).map(Some)
            }
            _ => Err(unit_not_supported(&low, "date")),
        };
    }
    let r: i64 = if typ == UNITS {
        let (year, mon, mday) = j2date(date + POSTGRES_EPOCH_JDATE);
        match val {
            DTK_DAY => mday as i64,
            DTK_MONTH => mon as i64,
            DTK_QUARTER => ((mon - 1) / 3 + 1) as i64,
            DTK_WEEK => super::timestamp::date2isoweek(year, mon, mday) as i64,
            DTK_YEAR => {
                if year > 0 {
                    year as i64
                } else {
                    year as i64 - 1
                }
            }
            DTK_DECADE => {
                if year >= 0 {
                    (year / 10) as i64
                } else {
                    -((8 - (year as i64 - 1)) / 10)
                }
            }
            DTK_CENTURY => {
                if year > 0 {
                    ((year + 99) / 100) as i64
                } else {
                    -((99 - (year as i64 - 1)) / 100)
                }
            }
            DTK_MILLENNIUM => {
                if year > 0 {
                    ((year + 999) / 1000) as i64
                } else {
                    -((999 - (year as i64 - 1)) / 1000)
                }
            }
            DTK_JULIAN => date as i64 + POSTGRES_EPOCH_JDATE as i64,
            DTK_ISOYEAR => {
                let y = super::timestamp::date2isoyear(year, mon, mday) as i64;
                if y <= 0 { y - 1 } else { y }
            }
            DTK_DOW | DTK_ISODOW => {
                let d = j2day(date + POSTGRES_EPOCH_JDATE) as i64;
                if val == DTK_ISODOW && d == 0 { 7 } else { d }
            }
            DTK_DOY => (date2j(year, mon, mday) - date2j(year, 1, 1) + 1) as i64,
            _ => return Err(unit_not_supported(&low, "date")),
        }
    } else if typ == RESERV {
        match val {
            DTK_EPOCH => {
                (date as i64 + POSTGRES_EPOCH_JDATE as i64 - UNIX_EPOCH_JDATE as i64) * SECS_PER_DAY
            }
            _ => return Err(unit_not_supported(&low, "date")),
        }
    } else {
        return Err(unit_not_recognized(&low, "date"));
    };
    Ok(Some(int8_numeric(r)))
}

/// `date_pl_interval`.
pub fn date_pl_interval(d: DateAdt, span: Interval) -> Result<Timestamp> {
    super::timestamp::timestamp_pl_interval(date2timestamp(d)?, span)
}

/// `date_mi_interval`.
pub fn date_mi_interval(d: DateAdt, span: Interval) -> Result<Timestamp> {
    super::timestamp::timestamp_mi_interval(date2timestamp(d)?, span)
}

/// `timestamp2date_safe` (`timestamp_date`).
pub fn timestamp_date(ts: Timestamp) -> Result<DateAdt> {
    match ts {
        DT_NOBEGIN => Ok(DATEVAL_NOBEGIN),
        DT_NOEND => Ok(DATEVAL_NOEND),
        _ => {
            let (tm, _, _) = timestamp2tm(ts, None).map_err(|_| ts_out_of_range())?;
            Ok(date2j(tm.year, tm.mon, tm.mday) - POSTGRES_EPOCH_JDATE)
        }
    }
}

/// `timestamptz2date_safe` (`timestamptz_date`).
pub fn timestamptz_date(ts: TimestampTz, cfg: &DateTimeConfig) -> Result<DateAdt> {
    match ts {
        DT_NOBEGIN => Ok(DATEVAL_NOBEGIN),
        DT_NOEND => Ok(DATEVAL_NOEND),
        _ => {
            let (tm, _, _) =
                timestamp2tm(ts, Some(&cfg.timezone)).map_err(|_| ts_out_of_range())?;
            Ok(date2j(tm.year, tm.mon, tm.mday) - POSTGRES_EPOCH_JDATE)
        }
    }
}

// ---------------------------------------------------------------- time

/// `tm2time`.
pub fn tm2time(tm: &Tm, fsec: Fsec) -> TimeAdt {
    ((tm.hour as i64 * MINS_PER_HOUR + tm.min as i64) * SECS_PER_MINUTE + tm.sec as i64)
        * USECS_PER_SEC
        + fsec as i64
}

/// `time2tm`: (tm with hour/min/sec, fsec).
pub fn time2tm(time: TimeAdt) -> (Tm, Fsec) {
    let (hour, min, sec, fsec) = dt2time(time);
    (
        Tm {
            hour,
            min,
            sec,
            ..Tm::default()
        },
        fsec,
    )
}

/// `float_time_overflows`.
pub fn float_time_overflows(hour: i32, min: i32, sec: f64) -> bool {
    if !(0..=HOURS_PER_DAY).contains(&hour) || min < 0 || min as i64 >= MINS_PER_HOUR {
        return true;
    }
    if sec.is_nan() {
        return true;
    }
    let sec = (sec * USECS_PER_SEC as f64).round_ties_even();
    if sec < 0.0 || sec > (SECS_PER_MINUTE * USECS_PER_SEC) as f64 {
        return true;
    }
    (hour as i64 * MINS_PER_HOUR + min as i64) * SECS_PER_MINUTE * USECS_PER_SEC + sec as i64
        > USECS_PER_DAY
}

/// `time_in`.
pub fn time_in(s: &str, typmod: i32, cfg: &DateTimeConfig) -> Result<TimeAdt> {
    let d = parse_date_time(s, MAXDATELEN + 1)
        .and_then(|f| decode_time_only(&f, cfg))
        .map_err(|e| parse_err(&e, s, "time"))?;
    Ok(adjust_time_for_typmod(tm2time(&d.tm, d.fsec), typmod))
}

/// `time_out`.
pub fn time_out(time: TimeAdt, cfg: &DateTimeConfig) -> String {
    let (tm, fsec) = time2tm(time);
    encode_time_only(&tm, fsec, false, 0, cfg.date_style)
}

/// `time_recv`.
pub fn time_recv(buf: &mut &[u8], typmod: i32) -> Result<TimeAdt> {
    let t = getarray(buf).map(i64::from_be_bytes)?;
    if !(0..=USECS_PER_DAY).contains(&t) {
        return Err(dt_range!("time out of range"));
    }
    Ok(adjust_time_for_typmod(t, typmod))
}

/// `time_send`.
pub fn time_send(t: TimeAdt) -> Vec<u8> {
    t.to_be_bytes().into()
}

/// `make_time`.
pub fn make_time(hour: i32, min: i32, sec: f64) -> Result<TimeAdt> {
    if float_time_overflows(hour, min, sec) {
        return Err(error!(
            sqlstate::DATETIME_FIELD_OVERFLOW,
            "time field value out of range: %d:%02d:%02g", hour, min, sec
        ));
    }
    Ok(
        (hour as i64 * MINS_PER_HOUR + min as i64) * SECS_PER_MINUTE * USECS_PER_SEC
            + (sec * USECS_PER_SEC as f64).round_ties_even() as i64,
    )
}

/// `time_scale`.
pub fn time_scale(t: TimeAdt, typmod: i32) -> TimeAdt {
    adjust_time_for_typmod(t, typmod)
}

pub fn time_cmp(a: TimeAdt, b: TimeAdt) -> Ordering {
    a.cmp(&b)
}

pub fn time_hash(t: TimeAdt) -> i32 {
    hash_uint32(int8fold(t))
}
pub fn time_hash_extended(t: TimeAdt, seed: i64) -> i64 {
    hash_uint32_extended(int8fold(t), seed)
}

/// The `overlaps` logic of date.c / timestamp.c for non-NULL endpoints.
pub fn overlaps<T: Copy>(ts1: T, te1: T, ts2: T, te2: T, gt: impl Fn(T, T) -> bool) -> bool {
    let (ts1, te1) = if gt(ts1, te1) { (te1, ts1) } else { (ts1, te1) };
    let (ts2, te2) = if gt(ts2, te2) { (te2, ts2) } else { (ts2, te2) };
    if gt(ts1, ts2) {
        gt(te2, ts1)
    } else if gt(ts2, ts1) {
        gt(te1, ts2)
    } else {
        true
    }
}

/// `overlaps_time` (all arguments non-NULL).
pub fn overlaps_time(ts1: TimeAdt, te1: TimeAdt, ts2: TimeAdt, te2: TimeAdt) -> bool {
    overlaps(ts1, te1, ts2, te2, |a, b| a > b)
}

/// `timestamp_time`: `None` for infinite input.
pub fn timestamp_time(ts: Timestamp) -> Result<Option<TimeAdt>> {
    if timestamp_not_finite(ts) {
        return Ok(None);
    }
    let (tm, fsec, _) = timestamp2tm(ts, None).map_err(|_| ts_out_of_range())?;
    Ok(Some(tm2time(&tm, fsec)))
}

/// `timestamptz_time`: `None` for infinite input.
pub fn timestamptz_time(ts: TimestampTz, cfg: &DateTimeConfig) -> Result<Option<TimeAdt>> {
    if timestamp_not_finite(ts) {
        return Ok(None);
    }
    let (tm, fsec, _) = timestamp2tm(ts, Some(&cfg.timezone)).map_err(|_| ts_out_of_range())?;
    Ok(Some(tm2time(&tm, fsec)))
}

/// `datetime_timestamp` (date + time).
pub fn datetime_timestamp(d: DateAdt, t: TimeAdt) -> Result<Timestamp> {
    let mut r = date2timestamp(d)?;
    if !timestamp_not_finite(r) {
        r += t;
        if !is_valid_timestamp(r) {
            return Err(ts_out_of_range());
        }
    }
    Ok(r)
}

/// `time_interval`.
pub fn time_interval(t: TimeAdt) -> Interval {
    Interval {
        time: t,
        day: 0,
        month: 0,
    }
}

/// `interval_time`.
pub fn interval_time(span: Interval) -> Result<TimeAdt> {
    if span.not_finite() {
        return Err(dt_range!("cannot convert infinite interval to time"));
    }
    let r = span.time % USECS_PER_DAY;
    Ok(if r < 0 { r + USECS_PER_DAY } else { r })
}

/// `time_mi_time`.
pub fn time_mi_time(a: TimeAdt, b: TimeAdt) -> Interval {
    time_interval(a - b)
}

fn wrap_day(t: i64) -> i64 {
    let r = t - t / USECS_PER_DAY * USECS_PER_DAY;
    if r < 0 { r + USECS_PER_DAY } else { r }
}

/// `time_pl_interval`.
pub fn time_pl_interval(t: TimeAdt, span: Interval) -> Result<TimeAdt> {
    if span.not_finite() {
        return Err(dt_range!("cannot add infinite interval to time"));
    }
    Ok(wrap_day(t.wrapping_add(span.time)))
}

/// `time_mi_interval`.
pub fn time_mi_interval(t: TimeAdt, span: Interval) -> Result<TimeAdt> {
    if span.not_finite() {
        return Err(dt_range!("cannot subtract infinite interval from time"));
    }
    Ok(wrap_day(t.wrapping_sub(span.time)))
}

fn invalid_preceding() -> PgError {
    error!(
        sqlstate::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
        "invalid preceding or following size in window function"
    )
}

/// `in_range_time_interval`.
pub fn in_range_time_interval(
    val: TimeAdt,
    base: TimeAdt,
    offset: Interval,
    sub: bool,
    less: bool,
) -> Result<bool> {
    if offset.time < 0 {
        return Err(invalid_preceding());
    }
    let sum = if sub {
        base - offset.time
    } else {
        match base.checked_add(offset.time) {
            Some(s) => s,
            None => return Ok(less),
        }
    };
    Ok(if less { val <= sum } else { val >= sum })
}

/// An `extract`/`date_part` result: numeric bytes or float8.
pub enum Part {
    Numeric(Vec<u8>),
    Float(f64),
}

/// Integer, or µs-scaled (`scale` = log10 divisor) results of `*_part_common`.
fn part(retnumeric: bool, v: i64, scale: i32) -> Result<Part> {
    Ok(if retnumeric {
        Part::Numeric(if scale == 0 {
            int8_numeric(v)
        } else {
            int64_div_fast_to_numeric(v, scale)?
        })
    } else {
        Part::Float(match scale {
            0 => v as f64,
            _ => v as f64 / 10f64.powi(scale),
        })
    })
}

/// `time_part_common`.
fn time_part_common(units: &[u8], time: TimeAdt, retnumeric: bool) -> Result<Part> {
    let low = lowunits(units);
    let (typ, val) = decode_extract_units(&low);
    if typ == UNITS {
        let (tm, fsec) = time2tm(time);
        let usec = tm.sec as i64 * 1_000_000 + fsec as i64;
        match val {
            DTK_MICROSEC => part(retnumeric, usec, 0),
            DTK_MILLISEC => {
                if retnumeric {
                    part(true, usec, 3)
                } else {
                    Ok(Part::Float(tm.sec as f64 * 1000.0 + fsec as f64 / 1000.0))
                }
            }
            DTK_SECOND => {
                if retnumeric {
                    part(true, usec, 6)
                } else {
                    Ok(Part::Float(tm.sec as f64 + fsec as f64 / 1000000.0))
                }
            }
            DTK_MINUTE => part(retnumeric, tm.min as i64, 0),
            DTK_HOUR => part(retnumeric, tm.hour as i64, 0),
            _ => Err(unit_not_supported(&low, "time without time zone")),
        }
    } else if typ == RESERV && val == DTK_EPOCH {
        if retnumeric {
            part(true, time, 6)
        } else {
            Ok(Part::Float(time as f64 / 1000000.0))
        }
    } else {
        Err(unit_not_recognized(&low, "time without time zone"))
    }
}

/// `time_part` (date_part).
pub fn time_part(units: &[u8], t: TimeAdt) -> Result<f64> {
    match time_part_common(units, t, false)? {
        Part::Float(f) => Ok(f),
        Part::Numeric(_) => unreachable!(),
    }
}

/// `extract_time`.
pub fn extract_time(units: &[u8], t: TimeAdt) -> Result<Vec<u8>> {
    match time_part_common(units, t, true)? {
        Part::Numeric(n) => Ok(n),
        Part::Float(_) => unreachable!(),
    }
}

// ---------------------------------------------------------------- timetz

/// `tm2timetz`.
pub fn tm2timetz(tm: &Tm, fsec: Fsec, tz: i32) -> TimeTz {
    TimeTz {
        time: tm2time(tm, fsec),
        zone: tz,
    }
}

/// `timetz2tm`: (tm, fsec, zone).
pub fn timetz2tm(t: &TimeTz) -> (Tm, Fsec, i32) {
    let (tm, fsec) = time2tm(t.time);
    (tm, fsec, t.zone)
}

/// `timetz_in`. Relies on `decode_time_only` filling the zone like C does
/// when given a `tzp` (the session zone if the input has none).
pub fn timetz_in(s: &str, typmod: i32, cfg: &DateTimeConfig) -> Result<TimeTz> {
    let d = parse_date_time(s, MAXDATELEN + 1)
        .and_then(|f| decode_time_only(&f, cfg))
        .map_err(|e| parse_err(&e, s, "time with time zone"))?;
    let mut r = tm2timetz(&d.tm, d.fsec, d.tz.unwrap_or(0));
    r.time = adjust_time_for_typmod(r.time, typmod);
    Ok(r)
}

/// `timetz_out`.
pub fn timetz_out(t: &TimeTz, cfg: &DateTimeConfig) -> String {
    let (tm, fsec, tz) = timetz2tm(t);
    encode_time_only(&tm, fsec, true, tz, cfg.date_style)
}

/// `timetz_recv`.
pub fn timetz_recv(buf: &mut &[u8], typmod: i32) -> Result<TimeTz> {
    let time = getarray(buf).map(i64::from_be_bytes)?;
    if !(0..=USECS_PER_DAY).contains(&time) {
        return Err(dt_range!("time out of range"));
    }
    let zone = getarray(buf).map(i32::from_be_bytes)?;
    if zone <= -TZDISP_LIMIT || zone >= TZDISP_LIMIT {
        return Err(error!(
            sqlstate::INVALID_TIME_ZONE_DISPLACEMENT_VALUE,
            "time zone displacement out of range"
        ));
    }
    Ok(TimeTz {
        time: adjust_time_for_typmod(time, typmod),
        zone,
    })
}

/// `timetz_send`.
pub fn timetz_send(t: TimeTz) -> Vec<u8> {
    let mut v = t.time.to_be_bytes().to_vec();
    v.extend_from_slice(&t.zone.to_be_bytes());
    v
}

/// `timetz_scale`.
pub fn timetz_scale(t: TimeTz, typmod: i32) -> TimeTz {
    TimeTz {
        time: adjust_time_for_typmod(t.time, typmod),
        zone: t.zone,
    }
}

/// `timetz_cmp_internal`: by UTC-equivalent time, then zone.
pub fn timetz_cmp(a: TimeTz, b: TimeTz) -> Ordering {
    let t1 = a.time + a.zone as i64 * USECS_PER_SEC;
    let t2 = b.time + b.zone as i64 * USECS_PER_SEC;
    t1.cmp(&t2).then(a.zone.cmp(&b.zone))
}

pub fn timetz_hash(t: TimeTz) -> i32 {
    hash_uint32(int8fold(t.time)) ^ hash_uint32(t.zone as u32)
}
pub fn timetz_hash_extended(t: TimeTz, seed: i64) -> i64 {
    hash_uint32_extended(int8fold(t.time), seed) ^ hash_uint32_extended(t.zone as u32, seed)
}

pub fn timetz_larger(a: TimeTz, b: TimeTz) -> TimeTz {
    if timetz_cmp(a, b) == Ordering::Greater {
        a
    } else {
        b
    }
}
pub fn timetz_smaller(a: TimeTz, b: TimeTz) -> TimeTz {
    if timetz_cmp(a, b) == Ordering::Less {
        a
    } else {
        b
    }
}

/// `timetz_pl_interval`.
pub fn timetz_pl_interval(t: TimeTz, span: Interval) -> Result<TimeTz> {
    Ok(TimeTz {
        time: time_pl_interval(t.time, span)?,
        zone: t.zone,
    })
}

/// `timetz_mi_interval`.
pub fn timetz_mi_interval(t: TimeTz, span: Interval) -> Result<TimeTz> {
    Ok(TimeTz {
        time: time_mi_interval(t.time, span)?,
        zone: t.zone,
    })
}

/// `in_range_timetz_interval`.
pub fn in_range_timetz_interval(
    val: TimeTz,
    base: TimeTz,
    offset: Interval,
    sub: bool,
    less: bool,
) -> Result<bool> {
    if offset.time < 0 {
        return Err(invalid_preceding());
    }
    let time = if sub {
        base.time - offset.time
    } else {
        match base.time.checked_add(offset.time) {
            Some(s) => s,
            None => return Ok(less),
        }
    };
    let sum = TimeTz {
        time,
        zone: base.zone,
    };
    let c = timetz_cmp(val, sum);
    Ok(if less {
        c != Ordering::Greater
    } else {
        c != Ordering::Less
    })
}

/// `overlaps_timetz` (all arguments non-NULL).
pub fn overlaps_timetz(ts1: TimeTz, te1: TimeTz, ts2: TimeTz, te2: TimeTz) -> bool {
    overlaps(ts1, te1, ts2, te2, |a, b| {
        timetz_cmp(a, b) == Ordering::Greater
    })
}

/// `timetz_time`.
pub fn timetz_time(t: TimeTz) -> TimeAdt {
    t.time
}

/// `time_timetz`: the session zone's offset today.
pub fn time_timetz(t: TimeAdt, cfg: &DateTimeConfig) -> Result<TimeTz> {
    let (mut tm, _, _) = get_current_time_usec(cfg)?;
    let (h, m, s, _) = dt2time(t);
    (tm.hour, tm.min, tm.sec) = (h, m, s);
    let tz = determine_timezone_offset(&mut tm, &cfg.timezone);
    Ok(TimeTz { time: t, zone: tz })
}

/// `timestamptz_timetz`: `None` for infinite input.
pub fn timestamptz_timetz(ts: TimestampTz, cfg: &DateTimeConfig) -> Result<Option<TimeTz>> {
    if timestamp_not_finite(ts) {
        return Ok(None);
    }
    let (tm, fsec, tz) = timestamp2tm(ts, Some(&cfg.timezone)).map_err(|_| ts_out_of_range())?;
    Ok(Some(tm2timetz(&tm, fsec, tz)))
}

/// `datetimetz_timestamptz` (date + timetz).
pub fn datetimetz_timestamptz(d: DateAdt, t: TimeTz) -> Result<TimestampTz> {
    match d {
        DATEVAL_NOBEGIN => Ok(DT_NOBEGIN),
        DATEVAL_NOEND => Ok(DT_NOEND),
        _ => {
            if d >= TIMESTAMP_END_JULIAN - POSTGRES_EPOCH_JDATE {
                return Err(date_range_for_ts());
            }
            let r = d as i64 * USECS_PER_DAY + t.time + t.zone as i64 * USECS_PER_SEC;
            if !is_valid_timestamp(r) {
                return Err(date_range_for_ts());
            }
            Ok(r)
        }
    }
}

/// `timetz_part_common`.
fn timetz_part_common(units: &[u8], t: TimeTz, retnumeric: bool) -> Result<Part> {
    let low = lowunits(units);
    let (typ, val) = decode_extract_units(&low);
    if typ == UNITS {
        let (tm, fsec, tz) = timetz2tm(&t);
        let usec = tm.sec as i64 * 1_000_000 + fsec as i64;
        let tz = tz as i64;
        match val {
            DTK_TZ => part(retnumeric, -tz, 0),
            DTK_TZ_MINUTE => part(retnumeric, (-tz / SECS_PER_MINUTE) % MINS_PER_HOUR, 0),
            DTK_TZ_HOUR => part(retnumeric, -tz / SECS_PER_HOUR, 0),
            DTK_MICROSEC => part(retnumeric, usec, 0),
            DTK_MILLISEC => {
                if retnumeric {
                    part(true, usec, 3)
                } else {
                    Ok(Part::Float(tm.sec as f64 * 1000.0 + fsec as f64 / 1000.0))
                }
            }
            DTK_SECOND => {
                if retnumeric {
                    part(true, usec, 6)
                } else {
                    Ok(Part::Float(tm.sec as f64 + fsec as f64 / 1000000.0))
                }
            }
            DTK_MINUTE => part(retnumeric, tm.min as i64, 0),
            DTK_HOUR => part(retnumeric, tm.hour as i64, 0),
            _ => Err(unit_not_supported(&low, "time with time zone")),
        }
    } else if typ == RESERV && val == DTK_EPOCH {
        if retnumeric {
            part(true, t.time + t.zone as i64 * 1_000_000, 6)
        } else {
            Ok(Part::Float(t.time as f64 / 1000000.0 + t.zone as f64))
        }
    } else {
        Err(unit_not_recognized(&low, "time with time zone"))
    }
}

/// `timetz_part` (date_part).
pub fn timetz_part(units: &[u8], t: TimeTz) -> Result<f64> {
    match timetz_part_common(units, t, false)? {
        Part::Float(f) => Ok(f),
        Part::Numeric(_) => unreachable!(),
    }
}

/// `extract_timetz`.
pub fn extract_timetz(units: &[u8], t: TimeTz) -> Result<Vec<u8>> {
    match timetz_part_common(units, t, true)? {
        Part::Numeric(n) => Ok(n),
        Part::Float(_) => unreachable!(),
    }
}

fn rotate_timetz(t: TimeTz, tz: i32) -> TimeTz {
    let mut time = t.time + (t.zone as i64 - tz as i64) * USECS_PER_SEC;
    while time < 0 {
        time += USECS_PER_DAY;
    }
    if time >= USECS_PER_DAY {
        time %= USECS_PER_DAY;
    }
    TimeTz { time, zone: tz }
}

/// `timetz_zone` (`timezone(text, timetz)`, `AT TIME ZONE`).
pub fn timetz_zone(zone: &[u8], t: TimeTz, cfg: &DateTimeConfig) -> Result<TimeTz> {
    let tzname = String::from_utf8_lossy(zone);
    let tz = match decode_timezone_name(&tzname, cfg)? {
        TzName::Fixed(east) => -east,
        TzName::Dynamic(z) => {
            determine_timezone_abbrev_offset_ts(cfg.xact_start.get(), &tzname, &z)?.0
        }
        TzName::Zone(z) => {
            timestamp2tm(cfg.xact_start.get(), Some(&z))
                .map_err(|_| ts_out_of_range())?
                .2
        }
    };
    Ok(rotate_timetz(t, tz))
}

/// `timetz_izone` (`timezone(interval, timetz)`).
pub fn timetz_izone(zone: Interval, t: TimeTz, cfg: &DateTimeConfig) -> Result<TimeTz> {
    let shown = || {
        if zone.is_nobegin() {
            "-infinity".to_string()
        } else if zone.is_noend() {
            "infinity".to_string()
        } else {
            encode_interval(&interval2itm(zone), cfg.interval_style)
        }
    };
    if zone.not_finite() {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "interval time zone \"%s\" must be finite",
            shown()
        ));
    }
    if zone.month != 0 || zone.day != 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "interval time zone \"%s\" must not include months or days",
            shown()
        ));
    }
    Ok(rotate_timetz(t, -(zone.time / USECS_PER_SEC) as i32))
}

/// `timetz_at_local` (`AT LOCAL`).
pub fn timetz_at_local(t: TimeTz, cfg: &DateTimeConfig) -> Result<TimeTz> {
    timetz_zone(cfg.timezone.name().as_bytes(), t, cfg)
}

// ------------------------------------------------- type_io entry points

pub(crate) mod io {
    use super::*;
    use crate::Datum;

    pub fn date_input(s: &str, _typmod: i32, cfg: &DateTimeConfig) -> Result<Datum> {
        date_in(s, cfg).map(Datum::from_i32)
    }
    pub fn date_output(d: &Datum, cfg: &DateTimeConfig) -> String {
        date_out(d.as_i32(), cfg)
    }
    pub fn time_input(s: &str, typmod: i32, cfg: &DateTimeConfig) -> Result<Datum> {
        time_in(s, typmod, cfg).map(Datum::from_i64)
    }
    pub fn time_output(d: &Datum, cfg: &DateTimeConfig) -> String {
        time_out(d.as_i64(), cfg)
    }
    pub fn timetz_input(s: &str, typmod: i32, cfg: &DateTimeConfig) -> Result<Datum> {
        timetz_in(s, typmod, cfg).map(|t| t.datum())
    }
    pub fn timetz_output(d: &Datum, cfg: &DateTimeConfig) -> String {
        timetz_out(&TimeTz::from_bytes(d.as_bytes()), cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ISO fast path agrees with the general parser (a trailing space
    /// takes the latter), and leaves bad dates to it.
    #[test]
    fn iso_fast_path() {
        let cfg = DateTimeConfig::default();
        for s in [
            "1996-03-13",
            "2000-02-29",
            "0001-01-01",
            "9999-12-31",
            "1970-01-01",
        ] {
            assert_eq!(
                date_in(s, &cfg).unwrap(),
                date_in(&format!("{s} "), &cfg).unwrap(),
                "{s}"
            );
        }
        for s in [
            "2001-02-29",
            "1996-13-01",
            "1996-00-10",
            "1996-01-32",
            "0000-01-01",
        ] {
            assert_eq!(
                date_in(s, &cfg).ok(),
                date_in(&format!("{s} "), &cfg).ok(),
                "{s}"
            );
        }
    }
}
