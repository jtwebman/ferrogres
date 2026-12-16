//! timestamp, timestamptz and interval SQL functions; matches
//! `src/backend/utils/adt/timestamp.c`.
//!
//! Timestamps are `i64` µs since 2000-01-01, intervals [`Interval`]. Functions
//! that read the session (TimeZone, DateStyle, IntervalStyle, start times)
//! take `&DateTimeConfig` last.

use errors::{PgError, error, sqlstate};

use super::encode::{encode_date_time, encode_interval, encode_special_timestamp};
use super::parse::*;
use super::*;
use crate::{Result, getarray, hashfn};

// ---------------------------------------------------------------- errors

fn ts_range() -> PgError {
    error!(
        sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
        "timestamp out of range"
    )
}
fn iv_range() -> PgError {
    error!(
        sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
        "interval out of range"
    )
}

const TIMESTAMP_NAME: &str = "timestamp without time zone";
const TIMESTAMPTZ_NAME: &str = "timestamp with time zone";
const INTERVAL_NAME: &str = "interval";

fn unit_not_supported(lowunits: &str, typ: &str) -> PgError {
    error!(
        sqlstate::FEATURE_NOT_SUPPORTED,
        "unit \"%s\" not supported for type %s", lowunits, typ
    )
}
fn unit_not_recognized(lowunits: &str, typ: &str) -> PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "unit \"%s\" not recognized for type %s", lowunits, typ
    )
}

/// scansup.c `downcase_truncate_identifier` (UTF8: ASCII-only folding,
/// truncated to NAMEDATALEN-1 bytes on a character boundary).
pub fn downcase_truncate_identifier(s: &[u8]) -> String {
    let s = String::from_utf8_lossy(s).to_ascii_lowercase();
    if s.len() < 64 {
        return s;
    }
    let mut n = 63;
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    s[..n].to_string()
}

/// `SetEpochTimestamp`: 1970-01-01 00:00 as a timestamp.
pub const EPOCH_TIMESTAMP: Timestamp =
    (UNIX_EPOCH_JDATE - POSTGRES_EPOCH_JDATE) as i64 * USECS_PER_DAY;

// ---------------------------------------------------------------- typmods

pub const INTERVAL_FULL_PRECISION: i32 = 0xFFFF;
pub const fn interval_typmod(p: i32, r: i32) -> i32 {
    ((r & 0x7FFF) << 16) | (p & 0xFFFF)
}
pub const fn interval_precision(t: i32) -> i32 {
    t & 0xFFFF
}
pub const fn interval_range(t: i32) -> i32 {
    (t >> 16) & 0x7FFF
}

/// `anytimestamp_typmod_check`: the precision, plus the WARNING when reduced.
pub fn anytimestamp_typmod_check(istz: bool, typmod: i32) -> Result<(i32, Option<PgError>)> {
    let tz = if istz { " WITH TIME ZONE" } else { "" };
    if typmod < 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "TIMESTAMP(%d)%s precision must not be negative", typmod, tz
        ));
    }
    if typmod > MAX_TIMESTAMP_PRECISION {
        let w = errors::report!(
            Warning,
            sqlstate::INVALID_PARAMETER_VALUE,
            "TIMESTAMP(%d)%s precision reduced to maximum allowed, %d",
            typmod,
            tz,
            MAX_TIMESTAMP_PRECISION
        );
        return Ok((MAX_TIMESTAMP_PRECISION, Some(w)));
    }
    Ok((typmod, None))
}

/// `timestamptypmodin` / `timestamptztypmodin` given the integer typmods.
pub fn anytimestamp_typmodin(istz: bool, tl: &[i32]) -> Result<(i32, Option<PgError>)> {
    if tl.len() != 1 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid type modifier"
        ));
    }
    anytimestamp_typmod_check(istz, tl[0])
}

/// `timestamptypmodout` / `timestamptztypmodout`.
pub fn anytimestamp_typmodout(istz: bool, typmod: i32) -> String {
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

const RANGE_NAMES: [(i32, &str); 14] = [
    (interval_mask(YEAR), " year"),
    (interval_mask(MONTH), " month"),
    (interval_mask(DAY), " day"),
    (interval_mask(HOUR), " hour"),
    (interval_mask(MINUTE), " minute"),
    (interval_mask(SECOND), " second"),
    (interval_mask(YEAR) | interval_mask(MONTH), " year to month"),
    (interval_mask(DAY) | interval_mask(HOUR), " day to hour"),
    (
        interval_mask(DAY) | interval_mask(HOUR) | interval_mask(MINUTE),
        " day to minute",
    ),
    (
        interval_mask(DAY) | interval_mask(HOUR) | interval_mask(MINUTE) | interval_mask(SECOND),
        " day to second",
    ),
    (
        interval_mask(HOUR) | interval_mask(MINUTE),
        " hour to minute",
    ),
    (
        interval_mask(HOUR) | interval_mask(MINUTE) | interval_mask(SECOND),
        " hour to second",
    ),
    (
        interval_mask(MINUTE) | interval_mask(SECOND),
        " minute to second",
    ),
    (INTERVAL_FULL_RANGE, ""),
];

/// `intervaltypmodin` given the integer typmods.
// ponytail: precision-reduced WARNING not reported (see above).
pub fn intervaltypmodin(tl: &[i32]) -> Result<i32> {
    let bad = || {
        error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid INTERVAL type modifier"
        )
    };
    if !tl.is_empty() && !RANGE_NAMES.iter().any(|r| r.0 == tl[0]) {
        return Err(bad());
    }
    match tl.len() {
        1 if tl[0] != INTERVAL_FULL_RANGE => Ok(interval_typmod(INTERVAL_FULL_PRECISION, tl[0])),
        1 => Ok(-1),
        2 => {
            if tl[1] < 0 {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "INTERVAL(%d) precision must not be negative", tl[1]
                ));
            }
            Ok(interval_typmod(tl[1].min(MAX_INTERVAL_PRECISION), tl[0]))
        }
        _ => Err(bad()),
    }
}

/// `intervaltypmodout`.
pub fn intervaltypmodout(typmod: i32) -> String {
    if typmod < 0 {
        return String::new();
    }
    let fields = interval_range(typmod);
    let precision = interval_precision(typmod);
    let f = RANGE_NAMES
        .iter()
        .find(|r| r.0 == fields)
        .map_or("", |r| r.1);
    if precision != INTERVAL_FULL_PRECISION {
        format!("{f}({precision})")
    } else {
        f.to_string()
    }
}

/// `intervaltypmodout`, which fails for a field mask that names no range.
pub fn intervaltypmodout_checked(typmod: i32) -> Result<String> {
    if typmod >= 0 && !RANGE_NAMES.iter().any(|r| r.0 == interval_range(typmod)) {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "invalid INTERVAL typmod: 0x%x", typmod
        ));
    }
    Ok(intervaltypmodout(typmod))
}

const SCALES: [i64; 7] = [1000000, 100000, 10000, 1000, 100, 10, 1];
const OFFSETS: [i64; 7] = [500000, 50000, 5000, 500, 50, 5, 0];

/// `AdjustTimestampForTypmod` (timestamp and timestamptz).
pub fn adjust_timestamp_for_typmod(time: &mut Timestamp, typmod: i32) -> Result<()> {
    if !timestamp_not_finite(*time) && typmod != -1 && typmod != MAX_TIMESTAMP_PRECISION {
        if !(0..=MAX_TIMESTAMP_PRECISION).contains(&typmod) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "timestamp(%d) precision must be between %d and %d",
                typmod,
                0,
                MAX_TIMESTAMP_PRECISION
            ));
        }
        let (s, o) = (SCALES[typmod as usize], OFFSETS[typmod as usize]);
        *time = if *time >= 0 {
            ((*time + o) / s) * s
        } else {
            -(((-*time + o) / s) * s)
        };
    }
    Ok(())
}

/// `AdjustIntervalForTypmod`.
pub fn adjust_interval_for_typmod(iv: &mut Interval, typmod: i32) -> Result<()> {
    if iv.not_finite() || typmod < 0 {
        return Ok(());
    }
    let range = interval_range(typmod);
    let precision = interval_precision(typmod);
    let m = interval_mask;
    let trunc = |t: i64, u: i64| (t / u) * u;
    if range == INTERVAL_FULL_RANGE || range == m(SECOND) {
    } else if range == m(YEAR) {
        iv.month = (iv.month / MONTHS_PER_YEAR) * MONTHS_PER_YEAR;
        iv.day = 0;
        iv.time = 0;
    } else if range == m(MONTH) || range == (m(YEAR) | m(MONTH)) {
        iv.day = 0;
        iv.time = 0;
    } else if range == m(DAY) {
        iv.time = 0;
    } else if range == m(HOUR) || range == (m(DAY) | m(HOUR)) {
        iv.time = trunc(iv.time, USECS_PER_HOUR);
    } else if range == m(MINUTE)
        || range == (m(DAY) | m(HOUR) | m(MINUTE))
        || range == (m(HOUR) | m(MINUTE))
    {
        iv.time = trunc(iv.time, USECS_PER_MINUTE);
    } else if range == (m(DAY) | m(HOUR) | m(MINUTE) | m(SECOND))
        || range == (m(HOUR) | m(MINUTE) | m(SECOND))
        || range == (m(MINUTE) | m(SECOND))
    {
    } else {
        return Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unrecognized interval typmod: %d", typmod
        ));
    }
    if precision != INTERVAL_FULL_PRECISION {
        if !(0..=MAX_INTERVAL_PRECISION).contains(&precision) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "interval(%d) precision must be between %d and %d",
                precision,
                0,
                MAX_INTERVAL_PRECISION
            ));
        }
        let (s, o) = (SCALES[precision as usize], OFFSETS[precision as usize]);
        iv.time = if iv.time >= 0 {
            iv.time.checked_add(o)
        } else {
            iv.time.checked_sub(o)
        }
        .ok_or_else(iv_range)?;
        iv.time -= iv.time % s;
    }
    Ok(())
}

/// `timestamp_scale` (the `timestamp(timestamp, int4)` length coercion).
pub fn timestamp_scale(mut ts: Timestamp, typmod: i32) -> Result<Timestamp> {
    adjust_timestamp_for_typmod(&mut ts, typmod)?;
    Ok(ts)
}
/// `interval_scale`.
pub fn interval_scale(mut iv: Interval, typmod: i32) -> Result<Interval> {
    adjust_interval_for_typmod(&mut iv, typmod)?;
    Ok(iv)
}

// ---------------------------------------------------------------- I/O

fn decode_dt(s: &str, cfg: &DateTimeConfig, typ: &str) -> Result<Decoded> {
    parse_date_time(s, MAXDATELEN + MAXDATEFIELDS)
        .and_then(|f| decode_date_time(&f, cfg))
        .map_err(|e| date_time_parse_error(&e, s, typ))
}

fn special_dtype(dtype: i32, what: &str, s: &str) -> Result<Timestamp> {
    match dtype {
        DTK_EPOCH => Ok(EPOCH_TIMESTAMP),
        DTK_LATE => Ok(DT_NOEND),
        DTK_EARLY => Ok(DT_NOBEGIN),
        _ => Err(error!(
            sqlstate::INTERNAL_ERROR,
            "unexpected dtype %d while parsing %s \"%s\"", dtype, what, s
        )),
    }
}

/// `timestamp_in`.
pub fn timestamp_in(s: &str, typmod: i32, cfg: &DateTimeConfig) -> Result<Timestamp> {
    let d = decode_dt(s, cfg, "timestamp")?;
    let mut r = if d.dtype == DTK_DATE {
        tm2timestamp(&d.tm, d.fsec, None).map_err(|_| {
            error!(
                sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                "timestamp out of range: \"%s\"", s
            )
        })?
    } else {
        special_dtype(d.dtype, "timestamp", s)?
    };
    adjust_timestamp_for_typmod(&mut r, typmod)?;
    Ok(r)
}

/// `timestamp_out`.
pub fn timestamp_out(ts: Timestamp, cfg: &DateTimeConfig) -> Result<String> {
    if timestamp_not_finite(ts) {
        return Ok(encode_special_timestamp(ts).to_string());
    }
    let (tm, fsec, _) = timestamp2tm(ts, None).map_err(|_| ts_range())?;
    Ok(encode_date_time(
        &tm,
        fsec,
        false,
        0,
        None,
        cfg.date_style,
        cfg.date_order,
    ))
}

/// `timestamptz_in`.
pub fn timestamptz_in(s: &str, typmod: i32, cfg: &DateTimeConfig) -> Result<TimestampTz> {
    let mut d = decode_dt(s, cfg, "timestamp with time zone")?;
    let mut r = if d.dtype == DTK_DATE {
        let tz = match d.tz {
            Some(t) => t,
            None => determine_timezone_offset(&mut d.tm, &cfg.timezone),
        };
        tm2timestamp(&d.tm, d.fsec, Some(tz)).map_err(|_| {
            error!(
                sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                "timestamp out of range: \"%s\"", s
            )
        })?
    } else {
        special_dtype(d.dtype, "timestamptz", s)?
    };
    adjust_timestamp_for_typmod(&mut r, typmod)?;
    Ok(r)
}

/// `timestamptz_out`.
pub fn timestamptz_out(ts: TimestampTz, cfg: &DateTimeConfig) -> Result<String> {
    if timestamp_not_finite(ts) {
        return Ok(encode_special_timestamp(ts).to_string());
    }
    let (tm, fsec, tz) = timestamp2tm(ts, Some(&cfg.timezone)).map_err(|_| ts_range())?;
    Ok(encode_date_time(
        &tm,
        fsec,
        true,
        tz,
        tm.zone.as_deref(),
        cfg.date_style,
        cfg.date_order,
    ))
}

/// `timestamp_recv` / `timestamptz_recv` (same range checks).
pub fn timestamp_recv(buf: &mut &[u8], typmod: i32) -> Result<Timestamp> {
    let mut ts = i64::from_be_bytes(getarray(buf)?);
    if !timestamp_not_finite(ts) && (timestamp2tm(ts, None).is_err() || !is_valid_timestamp(ts)) {
        return Err(ts_range());
    }
    adjust_timestamp_for_typmod(&mut ts, typmod)?;
    Ok(ts)
}

/// `timestamp_send` / `timestamptz_send`.
pub fn timestamp_send(ts: Timestamp) -> Vec<u8> {
    ts.to_be_bytes().into()
}

/// `interval_in`.
pub fn interval_in(s: &str, typmod: i32, cfg: &DateTimeConfig) -> Result<Interval> {
    let range = if typmod >= 0 {
        interval_range(typmod)
    } else {
        INTERVAL_FULL_RANGE
    };
    let mut r = parse_date_time(s, 256).and_then(|f| decode_interval(&f, range, cfg));
    if r == Err(DtErr::BadFormat) {
        r = decode_iso8601_interval(s);
    }
    let (dtype, itm) = r.map_err(|e| {
        let e = if e == DtErr::FieldOverflow {
            DtErr::IntervalOverflow
        } else {
            e
        };
        date_time_parse_error(&e, s, "interval")
    })?;
    let mut iv = match dtype {
        DTK_DELTA => itmin2interval(&itm).map_err(|_| iv_range())?,
        DTK_LATE => Interval::NOEND,
        DTK_EARLY => Interval::NOBEGIN,
        _ => {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "unexpected dtype %d while parsing interval \"%s\"", dtype, s
            ));
        }
    };
    adjust_interval_for_typmod(&mut iv, typmod)?;
    Ok(iv)
}

/// `interval_out` (incl. `EncodeSpecialInterval`).
pub fn interval_out(iv: &Interval, cfg: &DateTimeConfig) -> String {
    if iv.is_nobegin() {
        "-infinity".into()
    } else if iv.is_noend() {
        "infinity".into()
    } else {
        encode_interval(&interval2itm(*iv), cfg.interval_style)
    }
}

/// `interval_recv`.
pub fn interval_recv(buf: &mut &[u8], typmod: i32) -> Result<Interval> {
    let mut iv = Interval {
        time: i64::from_be_bytes(getarray(buf)?),
        day: i32::from_be_bytes(getarray(buf)?),
        month: i32::from_be_bytes(getarray(buf)?),
    };
    adjust_interval_for_typmod(&mut iv, typmod)?;
    Ok(iv)
}

/// `interval_send`.
pub fn interval_send(iv: &Interval) -> Vec<u8> {
    let mut b = Vec::with_capacity(16);
    b.extend_from_slice(&iv.time.to_be_bytes());
    b.extend_from_slice(&iv.day.to_be_bytes());
    b.extend_from_slice(&iv.month.to_be_bytes());
    b
}

// ---------------------------------------------------------------- constructors

/// date.c `float_time_overflows`.
pub fn float_time_overflows(hour: i32, min: i32, sec: f64) -> bool {
    if !(0..=HOURS_PER_DAY).contains(&hour) || !(0..MINS_PER_HOUR as i32).contains(&min) {
        return true;
    }
    if sec.is_nan() {
        return true;
    }
    let sec = (sec * USECS_PER_SEC as f64).round_ties_even();
    if sec < 0.0 || sec > (SECS_PER_MINUTE * USECS_PER_SEC) as f64 {
        return true;
    }
    (((hour * MINS_PER_HOUR as i32 + min) as i64 * SECS_PER_MINUTE) * USECS_PER_SEC + sec as i64)
        > USECS_PER_DAY
}

fn make_timestamp_internal(
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    min: i32,
    sec: f64,
) -> Result<Timestamp> {
    let mut tm = Tm {
        year,
        mon: month,
        mday: day,
        ..Tm::default()
    };
    let bc = tm.year < 0;
    if bc {
        tm.year = -tm.year;
    }
    if validate_date(DTK_DATE_M, false, false, bc, &mut tm).is_err() {
        return Err(error!(
            sqlstate::DATETIME_FIELD_OVERFLOW,
            "date field value out of range: %d-%02d-%02d", year, month, day
        ));
    }
    if !is_valid_julian(tm.year, tm.mon, tm.mday) {
        return Err(error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "date out of range: %d-%02d-%02d", year, month, day
        ));
    }
    let date = (date2j(tm.year, tm.mon, tm.mday) - POSTGRES_EPOCH_JDATE) as i64;
    if float_time_overflows(hour, min, sec) {
        return Err(error!(
            sqlstate::DATETIME_FIELD_OVERFLOW,
            "time field value out of range: %d:%02d:%02g", hour, min, sec
        ));
    }
    let time = ((hour as i64 * MINS_PER_HOUR + min as i64) * SECS_PER_MINUTE) * USECS_PER_SEC
        + (sec * USECS_PER_SEC as f64).round_ties_even() as i64;
    let oor = || {
        error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "timestamp out of range: %d-%02d-%02d %d:%02d:%02g", year, month, day, hour, min, sec
        )
    };
    let r = date
        .checked_mul(USECS_PER_DAY)
        .and_then(|r| r.checked_add(time))
        .ok_or_else(oor)?;
    if !is_valid_timestamp(r) {
        return Err(oor());
    }
    Ok(r)
}

/// `make_timestamp`.
pub fn make_timestamp(y: i32, m: i32, d: i32, h: i32, mi: i32, s: f64) -> Result<Timestamp> {
    make_timestamp_internal(y, m, d, h, mi, s)
}

/// `make_timestamptz`.
#[allow(clippy::too_many_arguments)]
pub fn make_timestamptz(
    y: i32,
    m: i32,
    d: i32,
    h: i32,
    mi: i32,
    s: f64,
    cfg: &DateTimeConfig,
) -> Result<TimestampTz> {
    timestamp2timestamptz(make_timestamp_internal(y, m, d, h, mi, s)?, cfg)
}

/// `parse_sane_timezone`: offset (seconds west) of `zone` at local time `tm`.
fn parse_sane_timezone(tm: &mut Tm, zone: &str, cfg: &DateTimeConfig) -> Result<i32> {
    if zone.as_bytes().first().is_some_and(|c| c.is_ascii_digit()) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid input syntax for type %s: \"%s\"", "numeric time zone", zone
        )
        .hint(
            "Numeric time zones must have \"-\" or \"+\" as first character.",
            vec![],
        ));
    }
    match decode_timezone(zone) {
        Ok(tz) => Ok(tz),
        Err(DtErr::TzdispOverflow) => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "numeric time zone \"%s\" out of range", zone
        )),
        Err(DtErr::BadFormat) => Ok(match decode_timezone_name(zone, cfg)? {
            TzName::Fixed(east) => -east,
            TzName::Dynamic(tzp) => determine_timezone_abbrev_offset(tm, zone, &tzp),
            TzName::Zone(tzp) => determine_timezone_offset(tm, &tzp),
        }),
        Err(_) => Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "time zone \"%s\" not recognized", zone
        )),
    }
}

/// `lookup_timezone` (`DecodeTimezoneNameToTz`).
pub fn lookup_timezone(zone: &str, cfg: &DateTimeConfig) -> Result<Arc<Tz>> {
    decode_timezone_name_to_tz(zone, cfg)
}

/// `make_timestamptz_at_timezone`.
#[allow(clippy::too_many_arguments)]
pub fn make_timestamptz_at_timezone(
    y: i32,
    m: i32,
    d: i32,
    h: i32,
    mi: i32,
    s: f64,
    zone: &str,
    cfg: &DateTimeConfig,
) -> Result<TimestampTz> {
    let ts = make_timestamp_internal(y, m, d, h, mi, s)?;
    let (mut tm, _, _) = timestamp2tm(ts, None).map_err(|_| ts_range())?;
    let tz = parse_sane_timezone(&mut tm, zone, cfg)?;
    let r = dt2local(ts, -tz);
    if !is_valid_timestamp(r) {
        return Err(ts_range());
    }
    Ok(r)
}

/// `float8_timestamptz` (`to_timestamp(double precision)`).
pub fn float8_timestamptz(seconds: f64) -> Result<TimestampTz> {
    if seconds.is_nan() {
        return Err(error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "timestamp cannot be NaN"
        ));
    }
    if seconds.is_infinite() {
        return Ok(if seconds < 0.0 { DT_NOBEGIN } else { DT_NOEND });
    }
    let oor = || {
        error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "timestamp out of range: \"%g\"", seconds
        )
    };
    let day = SECS_PER_DAY as f64;
    if seconds < day * (DATETIME_MIN_JULIAN - UNIX_EPOCH_JDATE) as f64
        || seconds >= day * (TIMESTAMP_END_JULIAN - UNIX_EPOCH_JDATE) as f64
    {
        return Err(oor());
    }
    let s = seconds - ((POSTGRES_EPOCH_JDATE - UNIX_EPOCH_JDATE) as i64 * SECS_PER_DAY) as f64;
    let r = (s * USECS_PER_SEC as f64).round_ties_even() as i64;
    if !is_valid_timestamp(r) {
        return Err(oor());
    }
    Ok(r)
}

/// `make_interval`.
pub fn make_interval(
    years: i32,
    months: i32,
    weeks: i32,
    days: i32,
    hours: i32,
    mins: i32,
    secs: f64,
) -> Result<Interval> {
    if !secs.is_finite() {
        return Err(iv_range());
    }
    let month = years
        .checked_mul(MONTHS_PER_YEAR)
        .and_then(|m| m.checked_add(months))
        .ok_or_else(iv_range)?;
    let day = weeks
        .checked_mul(DAYS_PER_WEEK)
        .and_then(|d| d.checked_add(days))
        .ok_or_else(iv_range)?;
    let time = hours as i64 * USECS_PER_HOUR + mins as i64 * USECS_PER_MINUTE;
    let us = secs * USECS_PER_SEC as f64;
    if us.is_infinite() {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "value out of range: overflow"
        ));
    }
    let us = us.round_ties_even();
    if !float8_fits_in_int64(us) {
        return Err(iv_range());
    }
    let time = time.checked_add(us as i64).ok_or_else(iv_range)?;
    let r = Interval { time, day, month };
    if r.not_finite() {
        return Err(iv_range());
    }
    Ok(r)
}

fn float8_fits_in_int32(x: f64) -> bool {
    x >= i32::MIN as f64 && x < -(i32::MIN as f64)
}
fn float8_fits_in_int64(x: f64) -> bool {
    x >= i64::MIN as f64 && x < -(i64::MIN as f64)
}

// ---------------------------------------------------------------- current time

/// `now()` / `transaction_timestamp()`.
pub fn now(cfg: &DateTimeConfig) -> TimestampTz {
    cfg.xact_start.get()
}
/// `statement_timestamp()`.
pub fn statement_timestamp(cfg: &DateTimeConfig) -> TimestampTz {
    cfg.stmt_start
}
/// `clock_timestamp()`.
pub fn clock_timestamp() -> TimestampTz {
    current_timestamp()
}

/// `GetSQLCurrentTimestamp` (CURRENT_TIMESTAMP[(p)]; `typmod` -1 = none).
pub fn get_sql_current_timestamp(typmod: i32, cfg: &DateTimeConfig) -> Result<TimestampTz> {
    let mut ts = cfg.xact_start.get();
    if typmod >= 0 {
        adjust_timestamp_for_typmod(&mut ts, typmod)?;
    }
    Ok(ts)
}

/// `GetSQLLocalTimestamp` (LOCALTIMESTAMP[(p)]).
pub fn get_sql_local_timestamp(typmod: i32, cfg: &DateTimeConfig) -> Result<Timestamp> {
    let mut ts = timestamptz2timestamp(cfg.xact_start.get(), cfg)?;
    if typmod >= 0 {
        adjust_timestamp_for_typmod(&mut ts, typmod)?;
    }
    Ok(ts)
}

/// `timeofday()`: `Mon Nov 30 18:37:21.778140 2026 PST`.
pub fn timeofday(cfg: &DateTimeConfig) -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let tm = cfg
        .timezone
        .localtime(d.as_secs() as i64)
        .unwrap_or_default();
    format!(
        "{} {} {:02} {:02}:{:02}:{:02}.{:06} {} {}",
        &DAYS[tm.wday.rem_euclid(7) as usize][..3],
        MONTHS[tm.mon.rem_euclid(12) as usize],
        tm.mday,
        tm.hour,
        tm.min,
        tm.sec,
        d.subsec_micros(),
        tm.year + 1900,
        tm.zone.as_deref().unwrap_or("")
    )
}

// ---------------------------------------------------------------- comparison

/// `timestamp_finite` / `isfinite(timestamp[tz])`.
pub fn timestamp_finite(ts: Timestamp) -> bool {
    !timestamp_not_finite(ts)
}
/// `interval_finite`.
pub fn interval_finite(iv: Interval) -> bool {
    !iv.not_finite()
}

fn hash_fold(v: i64) -> [u8; 4] {
    let (lo, hi) = (v as u32, (v >> 32) as u32);
    (lo ^ if v >= 0 { hi } else { !hi }).to_le_bytes()
}
/// `hashint8` (`timestamp_hash`, `timestamptz_hash`).
pub fn timestamp_hash(v: i64) -> i32 {
    hashfn::hash_bytes(&hash_fold(v)) as i32
}
/// `hashint8extended`.
pub fn timestamp_hash_extended(v: i64, seed: i64) -> i64 {
    hashfn::hash_bytes_extended(&hash_fold(v), seed as u64) as i64
}

/// `timestamp2timestamptz_safe`: `Err(saturated)` when out of range.
pub fn timestamp2timestamptz_opt(
    ts: Timestamp,
    tz: &Tz,
) -> std::result::Result<TimestampTz, TimestampTz> {
    if timestamp_not_finite(ts) {
        return Ok(ts);
    }
    if let Ok((mut tm, _, _)) = timestamp2tm(ts, None) {
        let off = determine_timezone_offset(&mut tm, tz);
        let r = dt2local(ts, -off);
        if is_valid_timestamp(r) {
            return Ok(r);
        }
    }
    Err(if ts < 0 { DT_NOBEGIN } else { DT_NOEND })
}

/// `timestamp_timestamptz` / `timestamp2timestamptz`.
pub fn timestamp2timestamptz(ts: Timestamp, cfg: &DateTimeConfig) -> Result<TimestampTz> {
    timestamp2timestamptz_opt(ts, &cfg.timezone).map_err(|_| ts_range())
}

/// `timestamptz2timestamp_safe` in zone `tz`: `Err(saturated)` if out of range.
pub fn timestamptz2timestamp_opt(
    ts: TimestampTz,
    tz: &Tz,
) -> std::result::Result<Timestamp, Timestamp> {
    if timestamp_not_finite(ts) {
        return Ok(ts);
    }
    let sat = if ts < 0 { DT_NOBEGIN } else { DT_NOEND };
    let (tm, fsec, _) = timestamp2tm(ts, Some(tz)).map_err(|_| sat)?;
    tm2timestamp(&tm, fsec, None).map_err(|_| sat)
}

/// `timestamptz_timestamp` / `timestamptz2timestamp`.
pub fn timestamptz2timestamp(ts: TimestampTz, cfg: &DateTimeConfig) -> Result<Timestamp> {
    timestamptz2timestamp_opt(ts, &cfg.timezone).map_err(|_| ts_range())
}

/// `timestamp_cmp_timestamptz_internal`.
pub fn timestamp_cmp_timestamptz_internal(
    ts: Timestamp,
    dt2: TimestampTz,
    cfg: &DateTimeConfig,
) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    match timestamp2timestamptz_opt(ts, &cfg.timezone) {
        Ok(dt1) => dt1.cmp(&dt2),
        Err(DT_NOEND) => {
            if dt2 == DT_NOEND {
                Less
            } else {
                Greater
            }
        }
        Err(_) => {
            if dt2 == DT_NOBEGIN {
                Greater
            } else {
                Less
            }
        }
    }
}

/// `interval_cmp_value`: the interval as µs with 30-day months.
pub fn interval_cmp_value(iv: &Interval) -> i128 {
    let days = iv.month as i64 * 30 + iv.day as i64;
    iv.time as i128 + days as i128 * USECS_PER_DAY as i128
}
/// `interval_cmp_internal`.
pub fn interval_cmp(a: Interval, b: Interval) -> std::cmp::Ordering {
    interval_cmp_value(&a).cmp(&interval_cmp_value(&b))
}
fn interval_sign(iv: &Interval) -> i32 {
    interval_cmp_value(iv).signum() as i32
}
/// `interval_hash`.
pub fn interval_hash(iv: Interval) -> i32 {
    timestamp_hash(interval_cmp_value(&iv) as i64)
}
/// `interval_hash_extended`.
pub fn interval_hash_extended(iv: Interval, seed: i64) -> i64 {
    timestamp_hash_extended(interval_cmp_value(&iv) as i64, seed)
}
pub fn interval_smaller(a: Interval, b: Interval) -> Interval {
    if interval_cmp(a, b).is_lt() { a } else { b }
}
pub fn interval_larger(a: Interval, b: Interval) -> Interval {
    if interval_cmp(a, b).is_gt() { a } else { b }
}

/// `overlaps_timestamp` (SQL OVERLAPS); non-strict, `None` = NULL.
pub fn overlaps_timestamp(
    ts1: Option<Timestamp>,
    te1: Option<Timestamp>,
    ts2: Option<Timestamp>,
    te2: Option<Timestamp>,
) -> Option<bool> {
    overlaps_opt(ts1, te1, ts2, te2, |a, b| a < b)
}

/// The OVERLAPS logic shared by timestamp, time and timetz (`lt` = the
/// type's `<`); `None` = NULL.
pub fn overlaps_opt<T: Copy>(
    ts1: Option<T>,
    te1: Option<T>,
    ts2: Option<T>,
    te2: Option<T>,
    lt: impl Fn(T, T) -> bool,
) -> Option<bool> {
    let order = |s: Option<T>, e: Option<T>| -> Option<(T, Option<T>)> {
        match (s, e) {
            (None, None) => None,
            (None, Some(e)) | (Some(e), None) => Some((e, None)),
            (Some(s), Some(e)) => Some(if lt(e, s) { (e, Some(s)) } else { (s, Some(e)) }),
        }
    };
    let (ts1, te1) = order(ts1, te1)?;
    let (ts2, te2) = order(ts2, te2)?;
    if lt(ts2, ts1) {
        if lt(ts1, te2?) {
            return Some(true);
        }
        te1?;
        Some(false)
    } else if lt(ts1, ts2) {
        if lt(ts2, te1?) {
            return Some(true);
        }
        te2?;
        Some(false)
    } else {
        te1?;
        te2?;
        Some(true)
    }
}

// ---------------------------------------------------------------- arithmetic

/// `timestamp_mi` (also timestamptz − timestamptz).
pub fn timestamp_mi(dt1: Timestamp, dt2: Timestamp) -> Result<Interval> {
    if timestamp_not_finite(dt1) || timestamp_not_finite(dt2) {
        return Ok(if dt1 == DT_NOBEGIN {
            if dt2 == DT_NOBEGIN {
                return Err(iv_range());
            }
            Interval::NOBEGIN
        } else if dt1 == DT_NOEND {
            if dt2 == DT_NOEND {
                return Err(iv_range());
            }
            Interval::NOEND
        } else if dt2 == DT_NOBEGIN {
            Interval::NOEND
        } else {
            Interval::NOBEGIN
        });
    }
    let time = dt1.checked_sub(dt2).ok_or_else(iv_range)?;
    interval_justify_hours(Interval {
        time,
        day: 0,
        month: 0,
    })
}

/// `interval_justify_interval`.
pub fn interval_justify_interval(span: Interval) -> Result<Interval> {
    let mut r = span;
    if r.not_finite() {
        return Ok(r);
    }
    if (r.day > 0 && r.time > 0) || (r.day < 0 && r.time < 0) {
        let wholemonth = r.day / DAYS_PER_MONTH;
        r.day -= wholemonth * DAYS_PER_MONTH;
        r.month = r.month.checked_add(wholemonth).ok_or_else(iv_range)?;
    }
    let wholeday = r.time / USECS_PER_DAY;
    r.time -= wholeday * USECS_PER_DAY;
    r.day += wholeday as i32;
    let wholemonth = r.day / DAYS_PER_MONTH;
    r.day -= wholemonth * DAYS_PER_MONTH;
    r.month = r.month.checked_add(wholemonth).ok_or_else(iv_range)?;
    if r.month > 0 && (r.day < 0 || (r.day == 0 && r.time < 0)) {
        r.day += DAYS_PER_MONTH;
        r.month -= 1;
    } else if r.month < 0 && (r.day > 0 || (r.day == 0 && r.time > 0)) {
        r.day -= DAYS_PER_MONTH;
        r.month += 1;
    }
    if r.day > 0 && r.time < 0 {
        r.time += USECS_PER_DAY;
        r.day -= 1;
    } else if r.day < 0 && r.time > 0 {
        r.time -= USECS_PER_DAY;
        r.day += 1;
    }
    Ok(r)
}

/// `interval_justify_hours`.
pub fn interval_justify_hours(span: Interval) -> Result<Interval> {
    let mut r = span;
    if r.not_finite() {
        return Ok(r);
    }
    let wholeday = r.time / USECS_PER_DAY;
    r.time -= wholeday * USECS_PER_DAY;
    r.day = i32::try_from(r.day as i64 + wholeday).map_err(|_| iv_range())?;
    if r.day > 0 && r.time < 0 {
        r.time += USECS_PER_DAY;
        r.day -= 1;
    } else if r.day < 0 && r.time > 0 {
        r.time -= USECS_PER_DAY;
        r.day += 1;
    }
    Ok(r)
}

/// `interval_justify_days`.
pub fn interval_justify_days(span: Interval) -> Result<Interval> {
    let mut r = span;
    if r.not_finite() {
        return Ok(r);
    }
    let wholemonth = r.day / DAYS_PER_MONTH;
    r.day -= wholemonth * DAYS_PER_MONTH;
    r.month = r.month.checked_add(wholemonth).ok_or_else(iv_range)?;
    if r.month > 0 && r.day < 0 {
        r.day += DAYS_PER_MONTH;
        r.month -= 1;
    } else if r.month < 0 && r.day > 0 {
        r.day -= DAYS_PER_MONTH;
        r.month += 1;
    }
    Ok(r)
}

/// Infinite-interval cases shared by the timestamp ± interval functions.
fn pl_interval_special(ts: Timestamp, span: &Interval) -> Option<Result<Timestamp>> {
    if span.is_nobegin() {
        Some(if ts == DT_NOEND {
            Err(ts_range())
        } else {
            Ok(DT_NOBEGIN)
        })
    } else if span.is_noend() {
        Some(if ts == DT_NOBEGIN {
            Err(ts_range())
        } else {
            Ok(DT_NOEND)
        })
    } else if timestamp_not_finite(ts) {
        Some(Ok(ts))
    } else {
        None
    }
}

/// Add months to a broken-down date, clamping the day (timestamp.c).
fn tm_add_months(tm: &mut Tm, months: i32) -> Result<()> {
    tm.mon = tm.mon.checked_add(months).ok_or_else(ts_range)?;
    if tm.mon > MONTHS_PER_YEAR {
        tm.year += (tm.mon - 1) / MONTHS_PER_YEAR;
        tm.mon = ((tm.mon - 1) % MONTHS_PER_YEAR) + 1;
    } else if tm.mon < 1 {
        tm.year += tm.mon / MONTHS_PER_YEAR - 1;
        tm.mon = tm.mon % MONTHS_PER_YEAR + MONTHS_PER_YEAR;
    }
    let mdays = DAY_TAB[isleap(tm.year) as usize][tm.mon as usize - 1];
    if tm.mday > mdays {
        tm.mday = mdays;
    }
    Ok(())
}

/// `timestamp_pl_interval`.
pub fn timestamp_pl_interval(timestamp: Timestamp, span: Interval) -> Result<Timestamp> {
    if let Some(r) = pl_interval_special(timestamp, &span) {
        return r;
    }
    let mut ts = timestamp;
    if span.month != 0 {
        let (mut tm, fsec, _) = timestamp2tm(ts, None).map_err(|_| ts_range())?;
        tm_add_months(&mut tm, span.month)?;
        ts = tm2timestamp(&tm, fsec, None).map_err(|_| ts_range())?;
    }
    if span.day != 0 {
        let (mut tm, fsec, _) = timestamp2tm(ts, None).map_err(|_| ts_range())?;
        let julian = date2j(tm.year, tm.mon, tm.mday)
            .checked_add(span.day)
            .filter(|&j| j >= 0)
            .ok_or_else(ts_range)?;
        (tm.year, tm.mon, tm.mday) = j2date(julian);
        ts = tm2timestamp(&tm, fsec, None).map_err(|_| ts_range())?;
    }
    let ts = ts.checked_add(span.time).ok_or_else(ts_range)?;
    if !is_valid_timestamp(ts) {
        return Err(ts_range());
    }
    Ok(ts)
}

/// `timestamp_mi_interval`.
pub fn timestamp_mi_interval(ts: Timestamp, span: Interval) -> Result<Timestamp> {
    timestamp_pl_interval(ts, interval_um(span)?)
}

/// `timestamptz_pl_interval_internal`: in zone `tz`.
pub fn timestamptz_pl_interval_internal(
    timestamp: TimestampTz,
    span: &Interval,
    tz: &Tz,
) -> Result<TimestampTz> {
    if let Some(r) = pl_interval_special(timestamp, span) {
        return r;
    }
    let mut ts = timestamp;
    if span.month != 0 {
        let (mut tm, fsec, _) = timestamp2tm(ts, Some(tz)).map_err(|_| ts_range())?;
        tm_add_months(&mut tm, span.month)?;
        let off = determine_timezone_offset(&mut tm, tz);
        ts = tm2timestamp(&tm, fsec, Some(off)).map_err(|_| ts_range())?;
    }
    if span.day != 0 {
        let (mut tm, fsec, _) = timestamp2tm(ts, Some(tz)).map_err(|_| ts_range())?;
        let julian = date2j(tm.year, tm.mon, tm.mday)
            .checked_add(span.day)
            .filter(|&j| j >= -1)
            .ok_or_else(ts_range)?;
        (tm.year, tm.mon, tm.mday) = j2date(julian);
        let off = determine_timezone_offset(&mut tm, tz);
        ts = tm2timestamp(&tm, fsec, Some(off)).map_err(|_| ts_range())?;
    }
    let ts = ts.checked_add(span.time).ok_or_else(ts_range)?;
    if !is_valid_timestamp(ts) {
        return Err(ts_range());
    }
    Ok(ts)
}

/// `timestamptz_pl_interval`.
pub fn timestamptz_pl_interval(
    ts: TimestampTz,
    span: Interval,
    cfg: &DateTimeConfig,
) -> Result<TimestampTz> {
    timestamptz_pl_interval_internal(ts, &span, &cfg.timezone)
}
/// `timestamptz_mi_interval`.
pub fn timestamptz_mi_interval(
    ts: TimestampTz,
    span: Interval,
    cfg: &DateTimeConfig,
) -> Result<TimestampTz> {
    timestamptz_pl_interval_internal(ts, &interval_um(span)?, &cfg.timezone)
}
/// `timestamptz_pl_interval_at_zone` (`date_add(tstz, interval, zone)`).
pub fn timestamptz_pl_interval_at_zone(
    ts: TimestampTz,
    span: Interval,
    zone: &str,
    cfg: &DateTimeConfig,
) -> Result<TimestampTz> {
    let tz = lookup_timezone(zone, cfg)?;
    timestamptz_pl_interval_internal(ts, &span, &tz)
}
/// `timestamptz_mi_interval_at_zone`.
pub fn timestamptz_mi_interval_at_zone(
    ts: TimestampTz,
    span: Interval,
    zone: &str,
    cfg: &DateTimeConfig,
) -> Result<TimestampTz> {
    let tz = lookup_timezone(zone, cfg)?;
    timestamptz_pl_interval_internal(ts, &interval_um(span)?, &tz)
}

/// `interval_um`.
pub fn interval_um(iv: Interval) -> Result<Interval> {
    if iv.is_nobegin() {
        return Ok(Interval::NOEND);
    }
    if iv.is_noend() {
        return Ok(Interval::NOBEGIN);
    }
    let r = Interval {
        time: 0i64.checked_sub(iv.time).ok_or_else(iv_range)?,
        day: 0i32.checked_sub(iv.day).ok_or_else(iv_range)?,
        month: 0i32.checked_sub(iv.month).ok_or_else(iv_range)?,
    };
    if r.not_finite() {
        return Err(iv_range());
    }
    Ok(r)
}

fn finite_interval_pl(a: &Interval, b: &Interval) -> Result<Interval> {
    let r = Interval {
        month: a.month.checked_add(b.month).ok_or_else(iv_range)?,
        day: a.day.checked_add(b.day).ok_or_else(iv_range)?,
        time: a.time.checked_add(b.time).ok_or_else(iv_range)?,
    };
    if r.not_finite() {
        return Err(iv_range());
    }
    Ok(r)
}
fn finite_interval_mi(a: &Interval, b: &Interval) -> Result<Interval> {
    let r = Interval {
        month: a.month.checked_sub(b.month).ok_or_else(iv_range)?,
        day: a.day.checked_sub(b.day).ok_or_else(iv_range)?,
        time: a.time.checked_sub(b.time).ok_or_else(iv_range)?,
    };
    if r.not_finite() {
        return Err(iv_range());
    }
    Ok(r)
}

/// `interval_pl`.
pub fn interval_pl(a: Interval, b: Interval) -> Result<Interval> {
    if a.is_nobegin() {
        if b.is_noend() {
            return Err(iv_range());
        }
        Ok(Interval::NOBEGIN)
    } else if a.is_noend() {
        if b.is_nobegin() {
            return Err(iv_range());
        }
        Ok(Interval::NOEND)
    } else if b.not_finite() {
        Ok(b)
    } else {
        finite_interval_pl(&a, &b)
    }
}

/// `interval_mi`.
pub fn interval_mi(a: Interval, b: Interval) -> Result<Interval> {
    if a.is_nobegin() {
        if b.is_nobegin() {
            return Err(iv_range());
        }
        Ok(Interval::NOBEGIN)
    } else if a.is_noend() {
        if b.is_noend() {
            return Err(iv_range());
        }
        Ok(Interval::NOEND)
    } else if b.is_nobegin() {
        Ok(Interval::NOEND)
    } else if b.is_noend() {
        Ok(Interval::NOBEGIN)
    } else {
        finite_interval_mi(&a, &b)
    }
}

/// Shared tail of `interval_mul` (`mul` = true) / `interval_div`.
///
/// Stock is built by clang with `-ffp-contract=on`, which fuses `a * b - c`
/// and `a * b + c * d` into FMAs; the `mul_add` calls reproduce that so
/// results match bit for bit.
fn interval_scale_by(span: &Interval, factor: f64, mul: bool) -> Result<Interval> {
    let tsround = |j: f64| (j * 1e6).round_ties_even() / 1e6;
    let f = |x: f64| if mul { x * factor } else { x / factor };
    // `x * factor - c` (fused) or `x / factor - c`
    let f_minus = |x: f64, c: f64| {
        if mul {
            x.mul_add(factor, -c)
        } else {
            x / factor - c
        }
    };
    let rd = f(span.month as f64);
    if rd.is_nan() || !float8_fits_in_int32(rd) {
        return Err(iv_range());
    }
    let month = rd as i32;
    let rd = f(span.day as f64);
    if rd.is_nan() || !float8_fits_in_int32(rd) {
        return Err(iv_range());
    }
    let mut day = rd as i32;
    let month_remainder_days =
        tsround(f_minus(span.month as f64, month as f64) * DAYS_PER_MONTH as f64);
    let mut sec_remainder = tsround(
        (f_minus(span.day as f64, day as f64) + month_remainder_days
            - (month_remainder_days as i32) as f64)
            * SECS_PER_DAY as f64,
    );
    let spd = SECS_PER_DAY as f64;
    if sec_remainder.abs() >= spd {
        let whole = (sec_remainder / spd) as i32;
        day = day.checked_add(whole).ok_or_else(iv_range)?;
        sec_remainder -= (whole as i64 * SECS_PER_DAY) as f64;
    }
    day = day
        .checked_add(month_remainder_days as i32)
        .ok_or_else(iv_range)?;
    let rd = sec_remainder
        .mul_add(USECS_PER_SEC as f64, f(span.time as f64))
        .round_ties_even();
    if rd.is_nan() || !float8_fits_in_int64(rd) {
        return Err(iv_range());
    }
    let r = Interval {
        time: rd as i64,
        day,
        month,
    };
    if r.not_finite() {
        return Err(iv_range());
    }
    Ok(r)
}

/// `interval_mul` (`mul_d_interval` swaps the arguments).
pub fn interval_mul(span: Interval, factor: f64) -> Result<Interval> {
    if factor.is_nan() {
        return Err(iv_range());
    }
    if span.not_finite() {
        if factor == 0.0 {
            return Err(iv_range());
        }
        return if factor < 0.0 {
            interval_um(span)
        } else {
            Ok(span)
        };
    }
    if factor.is_infinite() {
        let isign = interval_sign(&span);
        if isign == 0 {
            return Err(iv_range());
        }
        return Ok(if factor * (isign as f64) < 0.0 {
            Interval::NOBEGIN
        } else {
            Interval::NOEND
        });
    }
    interval_scale_by(&span, factor, true)
}

/// `interval_div`.
pub fn interval_div(span: Interval, factor: f64) -> Result<Interval> {
    if factor == 0.0 {
        return Err(error!(sqlstate::DIVISION_BY_ZERO, "division by zero"));
    }
    if factor.is_nan() {
        return Err(iv_range());
    }
    if span.not_finite() {
        if factor.is_infinite() {
            return Err(iv_range());
        }
        return if factor < 0.0 {
            interval_um(span)
        } else {
            Ok(span)
        };
    }
    interval_scale_by(&span, factor, false)
}

fn bad_window_size() -> PgError {
    error!(
        sqlstate::INVALID_PRECEDING_OR_FOLLOWING_SIZE,
        "invalid preceding or following size in window function"
    )
}

/// `in_range_timestamp_interval`.
pub fn in_range_timestamp_interval(
    val: Timestamp,
    base: Timestamp,
    offset: Interval,
    sub: bool,
    less: bool,
) -> Result<bool> {
    if interval_sign(&offset) < 0 {
        return Err(bad_window_size());
    }
    if offset.is_noend()
        && (if sub {
            base == DT_NOEND
        } else {
            base == DT_NOBEGIN
        })
    {
        return Ok(true);
    }
    let sum = if sub {
        timestamp_mi_interval(base, offset)?
    } else {
        timestamp_pl_interval(base, offset)?
    };
    Ok(if less { val <= sum } else { val >= sum })
}

/// `in_range_timestamptz_interval`.
pub fn in_range_timestamptz_interval(
    val: TimestampTz,
    base: TimestampTz,
    offset: Interval,
    sub: bool,
    less: bool,
    cfg: &DateTimeConfig,
) -> Result<bool> {
    if interval_sign(&offset) < 0 {
        return Err(bad_window_size());
    }
    if offset.is_noend()
        && (if sub {
            base == DT_NOEND
        } else {
            base == DT_NOBEGIN
        })
    {
        return Ok(true);
    }
    let sum = if sub {
        timestamptz_mi_interval(base, offset, cfg)?
    } else {
        timestamptz_pl_interval(base, offset, cfg)?
    };
    Ok(if less { val <= sum } else { val >= sum })
}

/// `in_range_interval_interval`.
pub fn in_range_interval_interval(
    val: Interval,
    base: Interval,
    offset: Interval,
    sub: bool,
    less: bool,
) -> Result<bool> {
    if interval_sign(&offset) < 0 {
        return Err(bad_window_size());
    }
    if offset.is_noend()
        && (if sub {
            base.is_noend()
        } else {
            base.is_nobegin()
        })
    {
        return Ok(true);
    }
    let sum = if sub {
        interval_mi(base, offset)?
    } else {
        interval_pl(base, offset)?
    };
    let c = interval_cmp(val, sum);
    Ok(if less { c.is_le() } else { c.is_ge() })
}

/// `IntervalAggState`: transition state of `avg(interval)` / `sum(interval)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IntervalAggState {
    /// Count of finite intervals.
    pub n: i64,
    pub sum_x: Interval,
    pub p_inf_count: i64,
    pub n_inf_count: i64,
}

impl IntervalAggState {
    /// `do_interval_accum` (`interval_avg_accum`).
    pub fn accum(&mut self, v: &Interval) -> Result<()> {
        if v.is_nobegin() {
            self.n_inf_count += 1;
        } else if v.is_noend() {
            self.p_inf_count += 1;
        } else {
            self.sum_x = finite_interval_pl(&self.sum_x, v)?;
            self.n += 1;
        }
        Ok(())
    }
    /// `do_interval_discard` (`interval_avg_accum_inv`).
    pub fn discard(&mut self, v: &Interval) -> Result<()> {
        if v.is_nobegin() {
            self.n_inf_count -= 1;
        } else if v.is_noend() {
            self.p_inf_count -= 1;
        } else {
            self.n -= 1;
            self.sum_x = if self.n > 0 {
                finite_interval_mi(&self.sum_x, v)?
            } else {
                Interval::default()
            };
        }
        Ok(())
    }
    /// `interval_avg_combine`.
    pub fn combine(&mut self, o: &IntervalAggState) -> Result<()> {
        self.n += o.n;
        self.p_inf_count += o.p_inf_count;
        self.n_inf_count += o.n_inf_count;
        if o.n > 0 {
            self.sum_x = finite_interval_pl(&self.sum_x, &o.sum_x)?;
        }
        Ok(())
    }
    fn total(&self) -> i64 {
        self.n + self.p_inf_count + self.n_inf_count
    }
    /// `interval_avg`: `None` = NULL.
    pub fn avg(&self) -> Result<Option<Interval>> {
        if self.total() == 0 {
            return Ok(None);
        }
        if self.p_inf_count > 0 || self.n_inf_count > 0 {
            if self.p_inf_count > 0 && self.n_inf_count > 0 {
                return Err(iv_range());
            }
            return Ok(Some(if self.p_inf_count > 0 {
                Interval::NOEND
            } else {
                Interval::NOBEGIN
            }));
        }
        interval_div(self.sum_x, self.n as f64).map(Some)
    }
    /// `interval_sum`: `None` = NULL.
    pub fn sum(&self) -> Result<Option<Interval>> {
        if self.total() == 0 {
            return Ok(None);
        }
        if self.p_inf_count > 0 && self.n_inf_count > 0 {
            return Err(iv_range());
        }
        Ok(Some(if self.p_inf_count > 0 {
            Interval::NOEND
        } else if self.n_inf_count > 0 {
            Interval::NOBEGIN
        } else {
            self.sum_x
        }))
    }
    /// `interval_avg_serialize`.
    pub fn serialize(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(40);
        b.extend_from_slice(&self.n.to_be_bytes());
        b.extend_from_slice(&interval_send(&self.sum_x));
        b.extend_from_slice(&self.p_inf_count.to_be_bytes());
        b.extend_from_slice(&self.n_inf_count.to_be_bytes());
        b
    }
    /// `interval_avg_deserialize`.
    pub fn deserialize(mut b: &[u8]) -> Result<IntervalAggState> {
        let buf = &mut b;
        let n = i64::from_be_bytes(getarray(buf)?);
        let sum_x = interval_recv(buf, -1)?;
        Ok(IntervalAggState {
            n,
            sum_x,
            p_inf_count: i64::from_be_bytes(getarray(buf)?),
            n_inf_count: i64::from_be_bytes(getarray(buf)?),
        })
    }
}

fn age_common(dt1: i64, dt2: i64, tz: Option<&Tz>) -> Result<Interval> {
    if dt1 == DT_NOBEGIN {
        if dt2 == DT_NOBEGIN {
            return Err(iv_range());
        }
        return Ok(Interval::NOBEGIN);
    }
    if dt1 == DT_NOEND {
        if dt2 == DT_NOEND {
            return Err(iv_range());
        }
        return Ok(Interval::NOEND);
    }
    if dt2 == DT_NOBEGIN {
        return Ok(Interval::NOEND);
    }
    if dt2 == DT_NOEND {
        return Ok(Interval::NOBEGIN);
    }
    let (tm1, fsec1, _) = timestamp2tm(dt1, tz).map_err(|_| ts_range())?;
    let (tm2, fsec2, _) = timestamp2tm(dt2, tz).map_err(|_| ts_range())?;
    let mut tm = Itm {
        usec: fsec1 - fsec2,
        sec: tm1.sec - tm2.sec,
        min: tm1.min - tm2.min,
        hour: (tm1.hour - tm2.hour) as i64,
        mday: tm1.mday - tm2.mday,
        mon: tm1.mon - tm2.mon,
        year: tm1.year - tm2.year,
    };
    let flip = |tm: &mut Itm| {
        tm.usec = -tm.usec;
        tm.sec = -tm.sec;
        tm.min = -tm.min;
        tm.hour = -tm.hour;
        tm.mday = -tm.mday;
        tm.mon = -tm.mon;
        tm.year = -tm.year;
    };
    if dt1 < dt2 {
        flip(&mut tm);
    }
    while tm.usec < 0 {
        tm.usec += USECS_PER_SEC as i32;
        tm.sec -= 1;
    }
    while tm.sec < 0 {
        tm.sec += SECS_PER_MINUTE as i32;
        tm.min -= 1;
    }
    while tm.min < 0 {
        tm.min += MINS_PER_HOUR as i32;
        tm.hour -= 1;
    }
    while tm.hour < 0 {
        tm.hour += HOURS_PER_DAY as i64;
        tm.mday -= 1;
    }
    while tm.mday < 0 {
        let t = if dt1 < dt2 { &tm1 } else { &tm2 };
        tm.mday += DAY_TAB[isleap(t.year) as usize][t.mon as usize - 1];
        tm.mon -= 1;
    }
    while tm.mon < 0 {
        tm.mon += MONTHS_PER_YEAR;
        tm.year -= 1;
    }
    if dt1 < dt2 {
        flip(&mut tm);
    }
    itm2interval(&tm).map_err(|_| iv_range())
}

/// `timestamp_age` (`age(timestamp, timestamp)`).
pub fn timestamp_age(dt1: Timestamp, dt2: Timestamp) -> Result<Interval> {
    age_common(dt1, dt2, None)
}
/// `timestamptz_age`.
pub fn timestamptz_age(
    dt1: TimestampTz,
    dt2: TimestampTz,
    cfg: &DateTimeConfig,
) -> Result<Interval> {
    age_common(dt1, dt2, Some(&cfg.timezone))
}

/// `timestamp_bin` / `timestamptz_bin` (`date_bin`).
pub fn timestamp_bin(
    stride: Interval,
    timestamp: Timestamp,
    origin: Timestamp,
) -> Result<Timestamp> {
    if timestamp_not_finite(timestamp) {
        return Ok(timestamp);
    }
    if timestamp_not_finite(origin) {
        return Err(error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "origin out of range"
        ));
    }
    if stride.not_finite() {
        return Err(error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "timestamps cannot be binned into infinite intervals"
        ));
    }
    if stride.month != 0 {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "timestamps cannot be binned into intervals containing months or years"
        ));
    }
    let stride_usecs = (stride.day as i64)
        .checked_mul(USECS_PER_DAY)
        .and_then(|s| s.checked_add(stride.time))
        .ok_or_else(iv_range)?;
    if stride_usecs <= 0 {
        return Err(error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "stride must be greater than zero"
        ));
    }
    let tm_diff = timestamp.checked_sub(origin).ok_or_else(iv_range)?;
    let tm_modulo = tm_diff % stride_usecs;
    let mut result = origin + (tm_diff - tm_modulo);
    if tm_modulo < 0 {
        result = result
            .checked_sub(stride_usecs)
            .filter(|&r| is_valid_timestamp(r))
            .ok_or_else(ts_range)?;
    }
    Ok(result)
}

// ---------------------------------------------------------------- ISO weeks

/// `isoweek2j`.
pub fn isoweek2j(year: i32, week: i32) -> i32 {
    // wrapping: to_char/to_date pass unchecked interval and input values
    let day4 = date2j(year, 1, 4);
    let day0 = j2day(day4.wrapping_sub(1));
    (week.wrapping_sub(1))
        .wrapping_mul(7)
        .wrapping_add(day4.wrapping_sub(day0))
}
/// `isoweek2date`: `year` in = ISO year, out = Gregorian year.
pub fn isoweek2date(woy: i32, year: &mut i32) -> (i32, i32) {
    let (y, m, d) = j2date(isoweek2j(*year, woy));
    *year = y;
    (m, d)
}
/// `isoweekdate2date`: (year, mon, mday).
pub fn isoweekdate2date(isoweek: i32, wday: i32, year: i32) -> (i32, i32, i32) {
    let mut jday = isoweek2j(year, isoweek);
    jday = jday.wrapping_add(if wday > 1 { wday - 2 } else { 6 });
    j2date(jday)
}
/// `date2isoweek`. Arithmetic wraps like C (interval to_char passes
/// arbitrary fields).
pub fn date2isoweek(year: i32, mon: i32, mday: i32) -> i32 {
    let dayn = date2j(year, mon, mday);
    let start = |y: i32| {
        let day4 = date2j(y, 1, 4);
        day4.wrapping_sub(j2day(day4.wrapping_sub(1)))
    };
    let mut s = start(year);
    if dayn < s {
        s = start(year.wrapping_sub(1));
    }
    let mut week = dayn.wrapping_sub(s) / 7 + 1;
    if week >= 52 {
        let s = start(year.wrapping_add(1));
        if dayn >= s {
            week = dayn.wrapping_sub(s) / 7 + 1;
        }
    }
    week
}
/// `date2isoyear`.
pub fn date2isoyear(year: i32, mon: i32, mday: i32) -> i32 {
    let mut year = year;
    let dayn = date2j(year, mon, mday);
    let start = |y: i32| {
        let day4 = date2j(y, 1, 4);
        day4.wrapping_sub(j2day(day4.wrapping_sub(1)))
    };
    let mut s = start(year);
    if dayn < s {
        s = start(year.wrapping_sub(1));
        year = year.wrapping_sub(1);
    }
    let week = dayn.wrapping_sub(s) / 7 + 1;
    if week >= 52 && dayn >= start(year.wrapping_add(1)) {
        year = year.wrapping_add(1);
    }
    year
}
/// `date2isoyearday`.
pub fn date2isoyearday(year: i32, mon: i32, mday: i32) -> i32 {
    date2j(year, mon, mday)
        .wrapping_sub(isoweek2j(date2isoyear(year, mon, mday), 1))
        .wrapping_add(1)
}

// ---------------------------------------------------------------- date_trunc

fn decode_units_text(units: &[u8]) -> (String, i32, i32) {
    let low = downcase_truncate_identifier(units);
    let (t, v) = decode_units(&low);
    (low, t, v)
}

/// Units `date_trunc` accepts for timestamps.
fn trunc_unit_ok(val: i32) -> bool {
    matches!(
        val,
        DTK_WEEK
            | DTK_MILLENNIUM
            | DTK_CENTURY
            | DTK_DECADE
            | DTK_YEAR
            | DTK_QUARTER
            | DTK_MONTH
            | DTK_DAY
            | DTK_HOUR
            | DTK_MINUTE
            | DTK_SECOND
            | DTK_MILLISEC
            | DTK_MICROSEC
    )
}

/// The field truncation of `timestamp_trunc`/`timestamptz_trunc_internal`;
/// returns whether the zone offset must be recomputed (units >= day).
fn trunc_tm(val: i32, tm: &mut Tm, fsec: &mut Fsec) -> bool {
    if val == DTK_WEEK {
        let woy = date2isoweek(tm.year, tm.mon, tm.mday);
        if woy >= 52 && tm.mon == 1 {
            tm.year -= 1;
        }
        if woy <= 1 && tm.mon == MONTHS_PER_YEAR {
            tm.year += 1;
        }
        (tm.mon, tm.mday) = isoweek2date(woy, &mut tm.year);
        tm.hour = 0;
        tm.min = 0;
        tm.sec = 0;
        *fsec = 0;
        return true;
    }
    if val == DTK_MILLISEC {
        *fsec = (*fsec / 1000) * 1000;
        return false;
    }
    if val == DTK_MICROSEC {
        return false;
    }
    // The fall-through chain: each unit clears everything below it.
    let rank = |v| match v {
        DTK_MILLENNIUM => 9,
        DTK_CENTURY => 8,
        DTK_DECADE => 7,
        DTK_YEAR => 6,
        DTK_QUARTER => 5,
        DTK_MONTH => 4,
        DTK_DAY => 3,
        DTK_HOUR => 2,
        DTK_MINUTE => 1,
        _ => 0, // DTK_SECOND
    };
    let r = rank(val);
    if r >= 9 {
        tm.year = if tm.year > 0 {
            ((tm.year + 999) / 1000) * 1000 - 999
        } else {
            -((999 - (tm.year - 1)) / 1000) * 1000 + 1
        };
    }
    if r >= 8 {
        tm.year = if tm.year > 0 {
            ((tm.year + 99) / 100) * 100 - 99
        } else {
            -((99 - (tm.year - 1)) / 100) * 100 + 1
        };
    }
    if r == 7 {
        tm.year = if tm.year > 0 {
            (tm.year / 10) * 10
        } else {
            -((8 - (tm.year - 1)) / 10) * 10
        };
    }
    if r >= 6 {
        tm.mon = 1;
    }
    if r >= 5 {
        tm.mon = 3 * ((tm.mon - 1) / 3) + 1;
    }
    if r >= 4 {
        tm.mday = 1;
    }
    if r >= 3 {
        tm.hour = 0;
    }
    if r >= 2 {
        tm.min = 0;
    }
    if r >= 1 {
        tm.sec = 0;
    }
    *fsec = 0;
    r >= 3
}

/// `timestamp_trunc` (`date_trunc(text, timestamp)`).
pub fn timestamp_trunc(units: &[u8], ts: Timestamp) -> Result<Timestamp> {
    let (low, typ, val) = decode_units_text(units);
    if typ != UNITS {
        return Err(unit_not_recognized(&low, TIMESTAMP_NAME));
    }
    if !trunc_unit_ok(val) {
        return Err(unit_not_supported(&low, TIMESTAMP_NAME));
    }
    if timestamp_not_finite(ts) {
        return Ok(ts);
    }
    let (mut tm, mut fsec, _) = timestamp2tm(ts, None).map_err(|_| ts_range())?;
    trunc_tm(val, &mut tm, &mut fsec);
    tm2timestamp(&tm, fsec, None).map_err(|_| ts_range())
}

/// `timestamptz_trunc_internal`.
pub fn timestamptz_trunc_internal(units: &[u8], ts: TimestampTz, tzp: &Tz) -> Result<TimestampTz> {
    let (low, typ, val) = decode_units_text(units);
    if typ != UNITS {
        return Err(unit_not_recognized(&low, TIMESTAMPTZ_NAME));
    }
    if !trunc_unit_ok(val) {
        return Err(unit_not_supported(&low, TIMESTAMPTZ_NAME));
    }
    if timestamp_not_finite(ts) {
        return Ok(ts);
    }
    let (mut tm, mut fsec, mut tz) = timestamp2tm(ts, Some(tzp)).map_err(|_| ts_range())?;
    if trunc_tm(val, &mut tm, &mut fsec) {
        tz = determine_timezone_offset(&mut tm, tzp);
    }
    tm2timestamp(&tm, fsec, Some(tz)).map_err(|_| ts_range())
}

/// `timestamptz_trunc` (`date_trunc(text, timestamptz)`).
pub fn timestamptz_trunc(
    units: &[u8],
    ts: TimestampTz,
    cfg: &DateTimeConfig,
) -> Result<TimestampTz> {
    timestamptz_trunc_internal(units, ts, &cfg.timezone)
}
/// `timestamptz_trunc_zone` (`date_trunc(text, timestamptz, text)`).
pub fn timestamptz_trunc_zone(
    units: &[u8],
    ts: TimestampTz,
    zone: &str,
    cfg: &DateTimeConfig,
) -> Result<TimestampTz> {
    let tz = lookup_timezone(zone, cfg)?;
    timestamptz_trunc_internal(units, ts, &tz)
}

/// `interval_trunc` (`date_trunc(text, interval)`).
pub fn interval_trunc(units: &[u8], iv: Interval) -> Result<Interval> {
    let (low, typ, val) = decode_units_text(units);
    if typ != UNITS {
        return Err(unit_not_recognized(&low, INTERVAL_NAME));
    }
    let r = match val {
        DTK_MILLENNIUM => 9,
        DTK_CENTURY => 8,
        DTK_DECADE => 7,
        DTK_YEAR => 6,
        DTK_QUARTER => 5,
        DTK_MONTH => 4,
        DTK_DAY => 3,
        DTK_HOUR => 2,
        DTK_MINUTE => 1,
        DTK_SECOND => 0,
        DTK_MILLISEC => -1,
        DTK_MICROSEC => -2,
        _ => {
            let e = unit_not_supported(&low, INTERVAL_NAME);
            return Err(if val == DTK_WEEK {
                e.detail("Months usually have fractional weeks.", vec![])
            } else {
                e
            });
        }
    };
    if iv.not_finite() {
        return Ok(iv);
    }
    let mut tm = interval2itm(iv);
    if r >= 9 {
        tm.year = (tm.year / 1000) * 1000;
    }
    if r >= 8 {
        tm.year = (tm.year / 100) * 100;
    }
    if r >= 7 {
        tm.year = (tm.year / 10) * 10;
    }
    if r >= 6 {
        tm.mon = 0;
    }
    if r >= 5 {
        tm.mon = 3 * (tm.mon / 3);
    }
    if r >= 4 {
        tm.mday = 0;
    }
    if r >= 3 {
        tm.hour = 0;
    }
    if r >= 2 {
        tm.min = 0;
    }
    if r >= 1 {
        tm.sec = 0;
    }
    if r >= 0 {
        tm.usec = 0;
    } else if r == -1 {
        tm.usec = (tm.usec / 1000) * 1000;
    }
    itm2interval(&tm).map_err(|_| iv_range())
}

// ---------------------------------------------------------------- extract

/// A `date_part` / `extract` result before choosing float8 or numeric.
enum Part {
    Int(i64),
    /// float8 result, numeric result.
    Both(f64, Vec<u8>),
    Inf(bool),
}

impl Part {
    fn float(self) -> f64 {
        match self {
            Part::Int(i) => i as f64,
            Part::Both(f, _) => f,
            Part::Inf(neg) => {
                if neg {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                }
            }
        }
    }
    fn numeric(self) -> Result<Vec<u8>> {
        match self {
            Part::Int(i) => Ok(crate::int8_numeric(i)),
            Part::Both(_, n) => Ok(n),
            Part::Inf(neg) => crate::numeric_in(if neg { "-Infinity" } else { "Infinity" }, -1),
        }
    }
}

/// `NonFiniteTimestampTzPart`: `None` = NULL.
fn non_finite_timestamp_part(
    typ: i32,
    unit: i32,
    low: &str,
    neg: bool,
    is_tz: bool,
) -> Result<Option<Part>> {
    let name = if is_tz {
        TIMESTAMPTZ_NAME
    } else {
        TIMESTAMP_NAME
    };
    if typ != UNITS && typ != RESERV {
        return Err(unit_not_recognized(low, name));
    }
    match unit {
        DTK_MICROSEC | DTK_MILLISEC | DTK_SECOND | DTK_MINUTE | DTK_HOUR | DTK_DAY | DTK_MONTH
        | DTK_QUARTER | DTK_WEEK | DTK_DOW | DTK_ISODOW | DTK_DOY | DTK_TZ | DTK_TZ_MINUTE
        | DTK_TZ_HOUR => Ok(None),
        DTK_YEAR | DTK_DECADE | DTK_CENTURY | DTK_MILLENNIUM | DTK_JULIAN | DTK_ISOYEAR
        | DTK_EPOCH => Ok(Some(Part::Inf(neg))),
        _ => Err(unit_not_supported(low, name)),
    }
}

/// `int64_div_fast_to_numeric` plus the float8 twin.
fn secs_part(us: i64, log10: i32, f: f64) -> Result<Part> {
    Ok(Part::Both(f, crate::int64_div_fast_to_numeric(us, log10)?))
}

fn timestamp_part_common(units: &[u8], ts: i64, tz: Option<&Tz>) -> Result<Option<Part>> {
    let is_tz = tz.is_some();
    let name = if is_tz {
        TIMESTAMPTZ_NAME
    } else {
        TIMESTAMP_NAME
    };
    let low = downcase_truncate_identifier(units);
    let (mut typ, mut val) = decode_units(&low);
    if typ == UNKNOWN_FIELD {
        (typ, val) = decode_special(&low);
    }
    if timestamp_not_finite(ts) {
        return non_finite_timestamp_part(typ, val, &low, ts == DT_NOBEGIN, is_tz);
    }
    if typ == UNITS {
        let (tm, fsec, tzoff) = timestamp2tm(ts, tz).map_err(|_| ts_range())?;
        let y = tm.year;
        let us = tm.sec as i64 * 1_000_000 + fsec as i64;
        let int = |v: i64| Ok(Some(Part::Int(v)));
        return match val {
            DTK_TZ if is_tz => int(-tzoff as i64),
            DTK_TZ_MINUTE if is_tz => int(((-tzoff as i64) / SECS_PER_MINUTE) % MINS_PER_HOUR),
            DTK_TZ_HOUR if is_tz => int(-tzoff as i64 / SECS_PER_HOUR),
            DTK_MICROSEC => int(us),
            DTK_MILLISEC => {
                secs_part(us, 3, tm.sec as f64 * 1000.0 + fsec as f64 / 1000.0).map(Some)
            }
            DTK_SECOND => secs_part(us, 6, tm.sec as f64 + fsec as f64 / 1000000.0).map(Some),
            DTK_MINUTE => int(tm.min as i64),
            DTK_HOUR => int(tm.hour as i64),
            DTK_DAY => int(tm.mday as i64),
            DTK_MONTH => int(tm.mon as i64),
            DTK_QUARTER => int(((tm.mon - 1) / 3 + 1) as i64),
            DTK_WEEK => int(date2isoweek(y, tm.mon, tm.mday) as i64),
            DTK_YEAR => int(if y > 0 { y } else { y - 1 } as i64),
            DTK_DECADE => {
                // timestamp.c uses `>= 0` for timestamp and `> 0` for timestamptz.
                let pos = if is_tz { y > 0 } else { y >= 0 };
                int(if pos { y / 10 } else { -((8 - (y - 1)) / 10) } as i64)
            }
            DTK_CENTURY => int(if y > 0 {
                (y + 99) / 100
            } else {
                -((99 - (y - 1)) / 100)
            } as i64),
            DTK_MILLENNIUM => int(if y > 0 {
                (y + 999) / 1000
            } else {
                -((999 - (y - 1)) / 1000)
            } as i64),
            DTK_JULIAN => {
                let j = date2j(y, tm.mon, tm.mday);
                let secs = (tm.hour * MINS_PER_HOUR as i32 + tm.min) as i64 * SECS_PER_MINUTE
                    + tm.sec as i64;
                let f = j as f64 + (secs as f64 + fsec as f64 / 1000000.0) / SECS_PER_DAY as f64;
                let n = crate::numeric_add(
                    &crate::int8_numeric(j as i64),
                    &crate::numeric_div(
                        &crate::int8_numeric(secs * 1_000_000 + fsec as i64),
                        &crate::int8_numeric(SECS_PER_DAY * 1_000_000),
                    )?,
                )?;
                Ok(Some(Part::Both(f, n)))
            }
            DTK_ISOYEAR => {
                let r = date2isoyear(y, tm.mon, tm.mday);
                int(if r <= 0 { r - 1 } else { r } as i64)
            }
            DTK_DOW | DTK_ISODOW => {
                let r = j2day(date2j(y, tm.mon, tm.mday));
                int(if val == DTK_ISODOW && r == 0 { 7 } else { r } as i64)
            }
            DTK_DOY => int((date2j(y, tm.mon, tm.mday) - date2j(y, 1, 1) + 1) as i64),
            _ => Err(unit_not_supported(&low, name)),
        };
    }
    if typ == RESERV {
        if val != DTK_EPOCH {
            return Err(unit_not_supported(&low, name));
        }
        let epoch = EPOCH_TIMESTAMP;
        let fits = ts < i64::MAX + epoch;
        let f = if fits {
            (ts - epoch) as f64 / 1000000.0
        } else {
            (ts as f64 - epoch as f64) / 1000000.0
        };
        let n = if fits {
            crate::int64_div_fast_to_numeric(ts - epoch, 6)?
        } else {
            let d = crate::numeric_div(
                &crate::numeric_sub(&crate::int8_numeric(ts), &crate::int8_numeric(epoch))?,
                &crate::int8_numeric(1000000),
            )?;
            crate::numeric_round(&d, 6)?
        };
        return Ok(Some(Part::Both(f, n)));
    }
    Err(unit_not_recognized(&low, name))
}

/// `timestamp_part` (`date_part(text, timestamp)`); `None` = NULL.
pub fn timestamp_part(units: &[u8], ts: Timestamp) -> Result<Option<f64>> {
    Ok(timestamp_part_common(units, ts, None)?.map(Part::float))
}
/// `extract_timestamp` (`extract(field from timestamp)`, numeric).
pub fn extract_timestamp(units: &[u8], ts: Timestamp) -> Result<Option<Vec<u8>>> {
    timestamp_part_common(units, ts, None)?
        .map(Part::numeric)
        .transpose()
}
/// `timestamptz_part`.
pub fn timestamptz_part(
    units: &[u8],
    ts: TimestampTz,
    cfg: &DateTimeConfig,
) -> Result<Option<f64>> {
    Ok(timestamp_part_common(units, ts, Some(&cfg.timezone))?.map(Part::float))
}
/// `extract_timestamptz`.
pub fn extract_timestamptz(
    units: &[u8],
    ts: TimestampTz,
    cfg: &DateTimeConfig,
) -> Result<Option<Vec<u8>>> {
    timestamp_part_common(units, ts, Some(&cfg.timezone))?
        .map(Part::numeric)
        .transpose()
}

fn interval_part_common(units: &[u8], iv: &Interval) -> Result<Option<Part>> {
    let low = downcase_truncate_identifier(units);
    let (mut typ, mut val) = decode_units(&low);
    if typ == UNKNOWN_FIELD {
        (typ, val) = decode_special(&low);
    }
    if iv.not_finite() {
        if typ != UNITS && typ != RESERV {
            return Err(unit_not_recognized(&low, INTERVAL_NAME));
        }
        return match val {
            DTK_MICROSEC | DTK_MILLISEC | DTK_SECOND | DTK_MINUTE | DTK_WEEK | DTK_MONTH
            | DTK_QUARTER => Ok(None),
            DTK_HOUR | DTK_DAY | DTK_YEAR | DTK_DECADE | DTK_CENTURY | DTK_MILLENNIUM
            | DTK_EPOCH => Ok(Some(Part::Inf(iv.is_nobegin()))),
            _ => Err(unit_not_supported(&low, INTERVAL_NAME)),
        };
    }
    if typ == UNITS {
        let tm = interval2itm(*iv);
        let us = tm.sec as i64 * 1_000_000 + tm.usec as i64;
        let int = |v: i64| Ok(Some(Part::Int(v)));
        return match val {
            DTK_MICROSEC => int(us),
            DTK_MILLISEC => {
                secs_part(us, 3, tm.sec as f64 * 1000.0 + tm.usec as f64 / 1000.0).map(Some)
            }
            DTK_SECOND => secs_part(us, 6, tm.sec as f64 + tm.usec as f64 / 1000000.0).map(Some),
            DTK_MINUTE => int(tm.min as i64),
            DTK_HOUR => int(tm.hour),
            DTK_DAY => int(tm.mday as i64),
            DTK_WEEK => int((tm.mday / 7) as i64),
            DTK_MONTH => int(tm.mon as i64),
            DTK_QUARTER => int(if iv.month >= 0 {
                (tm.mon / 3 + 1) as i64
            } else {
                -(((-(iv.month as i64) % MONTHS_PER_YEAR as i64) / 3) + 1)
            }),
            DTK_YEAR => int(tm.year as i64),
            DTK_DECADE => int((tm.year / 10) as i64),
            DTK_CENTURY => int((tm.year / 100) as i64),
            DTK_MILLENNIUM => int((tm.year / 1000) as i64),
            _ => Err(unit_not_supported(&low, INTERVAL_NAME)),
        };
    }
    if typ == RESERV && val == DTK_EPOCH {
        let secs_from_day_month = (1461 * (iv.month / MONTHS_PER_YEAR) as i64
            + 120 * (iv.month % MONTHS_PER_YEAR) as i64
            + 4 * iv.day as i64)
            * (SECS_PER_DAY / 4);
        let n = match secs_from_day_month
            .checked_mul(1000000)
            .and_then(|v| v.checked_add(iv.time))
        {
            Some(v) => crate::int64_div_fast_to_numeric(v, 6)?,
            None => crate::numeric_add(
                &crate::int64_div_fast_to_numeric(iv.time, 6)?,
                &crate::int8_numeric(secs_from_day_month),
            )?,
        };
        let mut f = iv.time as f64 / 1000000.0;
        f += (DAYS_PER_YEAR * SECS_PER_DAY as f64) * (iv.month / MONTHS_PER_YEAR) as f64;
        f += (DAYS_PER_MONTH as f64 * SECS_PER_DAY as f64) * (iv.month % MONTHS_PER_YEAR) as f64;
        f += SECS_PER_DAY as f64 * iv.day as f64;
        return Ok(Some(Part::Both(f, n)));
    }
    Err(unit_not_recognized(&low, INTERVAL_NAME))
}

/// `interval_part` (`date_part(text, interval)`).
pub fn interval_part(units: &[u8], iv: Interval) -> Result<Option<f64>> {
    Ok(interval_part_common(units, &iv)?.map(Part::float))
}
/// `extract_interval`.
pub fn extract_interval(units: &[u8], iv: Interval) -> Result<Option<Vec<u8>>> {
    interval_part_common(units, &iv)?
        .map(Part::numeric)
        .transpose()
}

// ---------------------------------------------------------------- AT TIME ZONE

/// `timestamp_zone` (`timezone(text, timestamp)`: timestamp AT TIME ZONE).
pub fn timestamp_zone(zone: &str, ts: Timestamp, cfg: &DateTimeConfig) -> Result<TimestampTz> {
    if timestamp_not_finite(ts) {
        return Ok(ts);
    }
    let result = match decode_timezone_name(zone, cfg)? {
        TzName::Fixed(east) => dt2local(ts, east),
        TzName::Dynamic(tzp) => {
            let (mut tm, _, _) = timestamp2tm(ts, None).map_err(|_| ts_range())?;
            let tz = -determine_timezone_abbrev_offset(&mut tm, zone, &tzp);
            dt2local(ts, tz)
        }
        TzName::Zone(tzp) => {
            let (mut tm, fsec, _) = timestamp2tm(ts, None).map_err(|_| ts_range())?;
            let tz = determine_timezone_offset(&mut tm, &tzp);
            tm2timestamp(&tm, fsec, Some(tz)).map_err(|_| ts_range())?
        }
    };
    if !is_valid_timestamp(result) {
        return Err(ts_range());
    }
    Ok(result)
}

fn izone_seconds(zone: &Interval, cfg: &DateTimeConfig) -> Result<i64> {
    if zone.not_finite() {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "interval time zone \"%s\" must be finite",
            interval_out(zone, cfg)
        ));
    }
    if zone.month != 0 || zone.day != 0 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "interval time zone \"%s\" must not include months or days",
            interval_out(zone, cfg)
        ));
    }
    Ok(zone.time / USECS_PER_SEC)
}

/// `timestamp_izone` (`timezone(interval, timestamp)`).
pub fn timestamp_izone(zone: Interval, ts: Timestamp, cfg: &DateTimeConfig) -> Result<TimestampTz> {
    if timestamp_not_finite(ts) {
        return Ok(ts);
    }
    let tz = izone_seconds(&zone, cfg)?;
    let r = ts - tz * USECS_PER_SEC;
    if !is_valid_timestamp(r) {
        return Err(ts_range());
    }
    Ok(r)
}

/// `timestamptz_zone` (`timezone(text, timestamptz)`).
pub fn timestamptz_zone(zone: &str, ts: TimestampTz, cfg: &DateTimeConfig) -> Result<Timestamp> {
    if timestamp_not_finite(ts) {
        return Ok(ts);
    }
    let result = match decode_timezone_name(zone, cfg)? {
        TzName::Fixed(east) => dt2local(ts, -east),
        TzName::Dynamic(tzp) => {
            let (tz, _) = determine_timezone_abbrev_offset_ts(ts, zone, &tzp)?;
            dt2local(ts, tz)
        }
        TzName::Zone(tzp) => {
            let (tm, fsec, _) = timestamp2tm(ts, Some(&tzp)).map_err(|_| ts_range())?;
            tm2timestamp(&tm, fsec, None).map_err(|_| ts_range())?
        }
    };
    if !is_valid_timestamp(result) {
        return Err(ts_range());
    }
    Ok(result)
}

/// `timestamptz_izone` (`timezone(interval, timestamptz)`).
pub fn timestamptz_izone(
    zone: Interval,
    ts: TimestampTz,
    cfg: &DateTimeConfig,
) -> Result<Timestamp> {
    if timestamp_not_finite(ts) {
        return Ok(ts);
    }
    let tz = -izone_seconds(&zone, cfg)?;
    let r = ts - tz * USECS_PER_SEC;
    if !is_valid_timestamp(r) {
        return Err(ts_range());
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iv(month: i32, day: i32, time: i64) -> Interval {
        Interval { time, day, month }
    }
    /// 2000-01-01 + days, hours.
    fn ts(y: i32, m: i32, d: i32, h: i32) -> Timestamp {
        let tm = Tm {
            year: y,
            mon: m,
            mday: d,
            hour: h,
            ..Tm::default()
        };
        tm2timestamp(&tm, 0, None).unwrap()
    }

    #[test]
    fn interval_arith() {
        // justify_interval('1 mon -1 hour') = '29 days 23:00:00'
        assert_eq!(
            interval_justify_interval(iv(1, 0, -USECS_PER_HOUR)).unwrap(),
            iv(0, 29, 23 * USECS_PER_HOUR)
        );
        // justify_hours('7 days 26 hours') = 8 days 02:00
        assert_eq!(
            interval_justify_hours(iv(0, 7, 26 * USECS_PER_HOUR)).unwrap(),
            iv(0, 8, 2 * USECS_PER_HOUR)
        );
        // interval '1 month' * 0.5 = 15 days
        assert_eq!(interval_mul(iv(1, 0, 0), 0.5).unwrap(), iv(0, 15, 0));
        // interval '1 day' / 3 = 08:00:00
        assert_eq!(
            interval_div(iv(0, 1, 0), 3.0).unwrap(),
            iv(0, 0, 8 * USECS_PER_HOUR)
        );
        assert_eq!(
            interval_div(iv(0, 1, 0), 0.0).unwrap_err().message.render(),
            "division by zero"
        );
        assert!(interval_cmp(iv(1, 0, 0), iv(0, 30, 0)).is_eq());
        assert_eq!(interval_hash(iv(1, 0, 0)), interval_hash(iv(0, 30, 0)));
    }

    #[test]
    fn timestamp_arith() {
        // 2000-01-31 + 1 month = 2000-02-29
        let r = timestamp_pl_interval(ts(2000, 1, 31, 0), iv(1, 0, 0)).unwrap();
        assert_eq!(r, ts(2000, 2, 29, 0));
        assert_eq!(
            timestamp_mi(ts(2000, 1, 2, 1), ts(2000, 1, 1, 0)).unwrap(),
            iv(0, 1, USECS_PER_HOUR)
        );
        // age('2001-04-10', '1957-06-13') = 43 years 9 mons 27 days
        assert_eq!(
            timestamp_age(ts(2001, 4, 10, 0), ts(1957, 6, 13, 0)).unwrap(),
            iv(43 * 12 + 9, 27, 0)
        );
        assert_eq!(
            timestamp_trunc(b"WEEK", ts(2004, 2, 29, 15)).unwrap(),
            ts(2004, 2, 23, 0)
        );
        assert_eq!(
            timestamp_trunc(b"century", ts(1970, 3, 2, 1)).unwrap(),
            ts(1901, 1, 1, 0)
        );
        assert_eq!(
            timestamp_trunc(b"foo", 0).unwrap_err().message.render(),
            "unit \"foo\" not recognized for type timestamp without time zone"
        );
        assert_eq!(
            timestamp_part(b"epoch", EPOCH_TIMESTAMP).unwrap(),
            Some(0.0)
        );
        assert_eq!(timestamp_part(b"hour", DT_NOEND).unwrap(), None);
        assert_eq!(
            timestamp_part(b"year", DT_NOBEGIN).unwrap(),
            Some(f64::NEG_INFINITY)
        );
        assert_eq!(
            crate::numeric_out(
                &extract_timestamp(b"second", ts(2000, 1, 1, 0) + 1_500_000)
                    .unwrap()
                    .unwrap()
            ),
            "1.500000"
        );
        assert_eq!(
            crate::numeric_out(&extract_interval(b"epoch", iv(1, 0, 0)).unwrap().unwrap()),
            "2592000.000000"
        );
        assert_eq!(
            overlaps_timestamp(Some(1), Some(5), Some(3), None),
            Some(true)
        );
        assert_eq!(overlaps_timestamp(Some(1), Some(2), Some(3), None), None);
        assert_eq!(float8_timestamptz(0.0).unwrap(), EPOCH_TIMESTAMP);
        assert_eq!(
            intervaltypmodout(interval_typmod(3, interval_mask(DAY) | interval_mask(HOUR))),
            " day to hour(3)"
        );
        let mut t = 1_234_567i64;
        adjust_timestamp_for_typmod(&mut t, 2).unwrap();
        assert_eq!(t, 1_230_000);
        let mut i = iv(14, 3, 5 * USECS_PER_HOUR);
        adjust_interval_for_typmod(
            &mut i,
            interval_typmod(INTERVAL_FULL_PRECISION, interval_mask(YEAR)),
        )
        .unwrap();
        assert_eq!(i, iv(12, 0, 0));
    }

    #[test]
    fn agg_state() {
        let mut s = IntervalAggState::default();
        s.accum(&iv(0, 1, 0)).unwrap();
        s.accum(&iv(0, 2, 0)).unwrap();
        assert_eq!(s.avg().unwrap(), Some(iv(0, 1, 12 * USECS_PER_HOUR)));
        assert_eq!(IntervalAggState::deserialize(&s.serialize()).unwrap(), s);
    }
}
