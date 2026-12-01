//! Date/time output: `datetime.c` `EncodeDateOnly`, `EncodeTimeOnly`,
//! `EncodeDateTime`, `EncodeInterval`, and the special-value spellings.

use std::fmt::Write;

use super::*;

/// `MAXTZLEN` (miscadmin.h): zone abbreviations print at most this long.
const MAXTZLEN: usize = 10;
/// `MAX_TIME_PRECISION` (date.h).
const MAX_TIME_PRECISION: i32 = 6;

/// `EncodeSpecialTimestamp`: "-infinity" / "infinity".
pub fn encode_special_timestamp(dt: Timestamp) -> &'static str {
    if dt == DT_NOBEGIN {
        "-infinity"
    } else {
        "infinity"
    }
}

/// `EncodeSpecialDate`.
pub fn encode_special_date(d: DateAdt) -> &'static str {
    if d == DATEVAL_NOBEGIN {
        "-infinity"
    } else {
        "infinity"
    }
}

/// `pg_ultostr_zeropad`.
fn zpad(out: &mut String, v: i64, width: usize) {
    let _ = write!(out, "{:0width$}", v as u32, width = width);
}

/// The year as printed: BC years count from 1.
fn year_out(y: i32) -> i64 {
    if y > 0 { y as i64 } else { -(y as i64 - 1) }
}

/// `AppendSeconds`: seconds and up to `precision` fraction digits, no
/// trailing zeros; signs are stripped.
fn append_seconds(out: &mut String, sec: i32, fsec: Fsec, precision: i32, fillzeros: bool) {
    if fillzeros {
        zpad(out, sec.unsigned_abs() as i64, 2);
    } else {
        let _ = write!(out, "{}", sec.unsigned_abs());
    }
    if fsec != 0 {
        let mut value = fsec.unsigned_abs();
        let mut digits = vec![b'0'; precision as usize];
        let mut end = precision as usize;
        let mut gotnonzero = false;
        for p in (0..precision as usize).rev() {
            let rem = value % 10;
            value /= 10;
            if rem != 0 {
                gotnonzero = true;
            }
            if gotnonzero {
                digits[p] = b'0' + rem as u8;
            } else {
                end = p;
            }
        }
        out.push('.');
        if value != 0 {
            // precision too small: C falls back to printing all of fsec
            let _ = write!(out, "{}", fsec.unsigned_abs());
            return;
        }
        out.push_str(std::str::from_utf8(&digits[..end]).unwrap());
    }
}

/// `EncodeTimezone`: `tz` is seconds west.
fn encode_timezone(out: &mut String, tz: i32, style: DateStyle) {
    let mut sec = tz.unsigned_abs() as i64;
    let mut min = sec / SECS_PER_MINUTE;
    sec -= min * SECS_PER_MINUTE;
    let hour = min / MINS_PER_HOUR;
    min -= hour * MINS_PER_HOUR;
    out.push(if tz <= 0 { '+' } else { '-' });
    zpad(out, hour, 2);
    if sec != 0 {
        out.push(':');
        zpad(out, min, 2);
        out.push(':');
        zpad(out, sec, 2);
    } else if min != 0 || style == DateStyle::Xsd {
        out.push(':');
        zpad(out, min, 2);
    }
}

/// Day and month in DateOrder order, joined by `sep`.
fn day_month(out: &mut String, tm: &Tm, order: DateOrder, sep: char) {
    let (a, b) = if order == DateOrder::Dmy {
        (tm.mday, tm.mon)
    } else {
        (tm.mon, tm.mday)
    };
    zpad(out, a as i64, 2);
    out.push(sep);
    zpad(out, b as i64, 2);
}

/// `EncodeDateOnly` (`tm.year` full year, `tm.mon` 1-based).
pub fn encode_date_only(tm: &Tm, style: DateStyle, order: DateOrder) -> String {
    let mut s = String::with_capacity(16);
    match style {
        DateStyle::Iso | DateStyle::Xsd => {
            zpad(&mut s, year_out(tm.year), 4);
            s.push('-');
            zpad(&mut s, tm.mon as i64, 2);
            s.push('-');
            zpad(&mut s, tm.mday as i64, 2);
        }
        DateStyle::Sql => {
            day_month(&mut s, tm, order, '/');
            s.push('/');
            zpad(&mut s, year_out(tm.year), 4);
        }
        DateStyle::German => {
            zpad(&mut s, tm.mday as i64, 2);
            s.push('.');
            zpad(&mut s, tm.mon as i64, 2);
            s.push('.');
            zpad(&mut s, year_out(tm.year), 4);
        }
        DateStyle::Postgres => {
            day_month(&mut s, tm, order, '-');
            s.push('-');
            zpad(&mut s, year_out(tm.year), 4);
        }
    }
    if tm.year <= 0 {
        s.push_str(" BC");
    }
    s
}

/// `EncodeTimeOnly`: `tz` = seconds west, printed when `print_tz`.
pub fn encode_time_only(tm: &Tm, fsec: Fsec, print_tz: bool, tz: i32, style: DateStyle) -> String {
    let mut s = String::with_capacity(24);
    zpad(&mut s, tm.hour as i64, 2);
    s.push(':');
    zpad(&mut s, tm.min as i64, 2);
    s.push(':');
    append_seconds(&mut s, tm.sec, fsec, MAX_TIME_PRECISION, true);
    if print_tz {
        encode_timezone(&mut s, tz, style);
    }
    s
}

/// `EncodeDateTime`: `tzn` = zone abbreviation (Postgres/SQL/German
/// styles print it instead of the numeric offset). `tm.isdst < 0` means
/// no zone is known, so none is printed.
pub fn encode_date_time(
    tm: &Tm,
    fsec: Fsec,
    print_tz: bool,
    tz: i32,
    tzn: Option<&str>,
    style: DateStyle,
    order: DateOrder,
) -> String {
    let print_tz = print_tz && tm.isdst >= 0;
    let mut s = String::with_capacity(40);
    let hms = |s: &mut String| {
        zpad(s, tm.hour as i64, 2);
        s.push(':');
        zpad(s, tm.min as i64, 2);
        s.push(':');
        append_seconds(s, tm.sec, fsec, MAX_TIMESTAMP_PRECISION, true);
    };
    let zone = |s: &mut String, space_numeric: bool| {
        if !print_tz {
            return;
        }
        match tzn {
            Some(n) => {
                s.push(' ');
                s.push_str(&n[..n.len().min(MAXTZLEN)]);
            }
            None => {
                if space_numeric {
                    s.push(' ');
                }
                encode_timezone(s, tz, style);
            }
        }
    };
    match style {
        DateStyle::Iso | DateStyle::Xsd => {
            zpad(&mut s, year_out(tm.year), 4);
            s.push('-');
            zpad(&mut s, tm.mon as i64, 2);
            s.push('-');
            zpad(&mut s, tm.mday as i64, 2);
            s.push(if style == DateStyle::Iso { ' ' } else { 'T' });
            hms(&mut s);
            if print_tz {
                encode_timezone(&mut s, tz, style);
            }
        }
        DateStyle::Sql => {
            day_month(&mut s, tm, order, '/');
            s.push('/');
            zpad(&mut s, year_out(tm.year), 4);
            s.push(' ');
            hms(&mut s);
            zone(&mut s, false);
        }
        DateStyle::German => {
            zpad(&mut s, tm.mday as i64, 2);
            s.push('.');
            zpad(&mut s, tm.mon as i64, 2);
            s.push('.');
            zpad(&mut s, year_out(tm.year), 4);
            s.push(' ');
            hms(&mut s);
            zone(&mut s, false);
        }
        DateStyle::Postgres => {
            let wday = j2day(date2j(tm.year, tm.mon, tm.mday));
            s.push_str(&DAYS[wday as usize][..3]);
            s.push(' ');
            let mon = MONTHS[(tm.mon - 1) as usize];
            if order == DateOrder::Dmy {
                zpad(&mut s, tm.mday as i64, 2);
                s.push(' ');
                s.push_str(mon);
            } else {
                s.push_str(mon);
                s.push(' ');
                zpad(&mut s, tm.mday as i64, 2);
            }
            s.push(' ');
            hms(&mut s);
            s.push(' ');
            zpad(&mut s, year_out(tm.year), 4);
            zone(&mut s, true);
        }
    }
    if tm.year <= 0 {
        s.push_str(" BC");
    }
    s
}

/// `AddPostgresIntPart`.
fn add_postgres_int_part(
    s: &mut String,
    value: i64,
    units: &str,
    is_zero: &mut bool,
    is_before: &mut bool,
) {
    if value == 0 {
        return;
    }
    let _ = write!(
        s,
        "{}{}{} {}{}",
        if !*is_zero { " " } else { "" },
        if *is_before && value > 0 { "+" } else { "" },
        value,
        units,
        if value != 1 { "s" } else { "" }
    );
    *is_before = value < 0;
    *is_zero = false;
}

/// `AddVerboseIntPart`.
fn add_verbose_int_part(
    s: &mut String,
    mut value: i64,
    units: &str,
    is_zero: &mut bool,
    is_before: &mut bool,
) {
    if value == 0 {
        return;
    }
    if *is_zero {
        *is_before = value < 0;
        value = value.wrapping_abs();
    } else if *is_before {
        value = -value;
    }
    let _ = write!(
        s,
        " {} {}{}",
        value,
        units,
        if value == 1 { "" } else { "s" }
    );
    *is_zero = false;
}

/// `AddISO8601IntPart`.
fn add_iso8601_int_part(s: &mut String, value: i64, units: char) {
    if value != 0 {
        let _ = write!(s, "{value}{units}");
    }
}

/// `EncodeInterval` (finite intervals; see `EncodeSpecialInterval`).
pub fn encode_interval(itm: &Itm, style: IntervalStyle) -> String {
    let mut year = itm.year;
    let mut mon = itm.mon;
    let mut mday = itm.mday as i64;
    let mut hour = itm.hour;
    let mut min = itm.min;
    let mut sec = itm.sec;
    let mut fsec = itm.usec;
    let mut is_before = false;
    let mut is_zero = true;
    let mut s = String::with_capacity(48);
    match style {
        IntervalStyle::SqlStandard => {
            let has_negative =
                year < 0 || mon < 0 || mday < 0 || hour < 0 || min < 0 || sec < 0 || fsec < 0;
            let has_positive =
                year > 0 || mon > 0 || mday > 0 || hour > 0 || min > 0 || sec > 0 || fsec > 0;
            let has_year_month = year != 0 || mon != 0;
            let has_day_time = mday != 0 || hour != 0 || min != 0 || sec != 0 || fsec != 0;
            let has_day = mday != 0;
            let sql_standard_value =
                !(has_negative && has_positive) && !(has_year_month && has_day_time);
            if has_negative && sql_standard_value {
                s.push('-');
                year = -year;
                mon = -mon;
                mday = -mday;
                hour = -hour;
                min = -min;
                sec = -sec;
                fsec = -fsec;
            }
            if !has_negative && !has_positive {
                s.push('0');
            } else if !sql_standard_value {
                let year_sign = if year < 0 || mon < 0 { '-' } else { '+' };
                let day_sign = if mday < 0 { '-' } else { '+' };
                let sec_sign = if hour < 0 || min < 0 || sec < 0 || fsec < 0 {
                    '-'
                } else {
                    '+'
                };
                let _ = write!(
                    s,
                    "{}{}-{} {}{} {}{}:{:02}:",
                    year_sign,
                    year.unsigned_abs(),
                    mon.unsigned_abs(),
                    day_sign,
                    mday.unsigned_abs(),
                    sec_sign,
                    hour.unsigned_abs(),
                    min.unsigned_abs()
                );
                append_seconds(&mut s, sec, fsec, MAX_INTERVAL_PRECISION, true);
            } else if has_year_month {
                let _ = write!(s, "{year}-{mon}");
            } else if has_day {
                let _ = write!(s, "{mday} {hour}:{min:02}:");
                append_seconds(&mut s, sec, fsec, MAX_INTERVAL_PRECISION, true);
            } else {
                let _ = write!(s, "{hour}:{min:02}:");
                append_seconds(&mut s, sec, fsec, MAX_INTERVAL_PRECISION, true);
            }
        }
        IntervalStyle::Iso8601 => {
            if year == 0 && mon == 0 && mday == 0 && hour == 0 && min == 0 && sec == 0 && fsec == 0
            {
                return "PT0S".into();
            }
            s.push('P');
            add_iso8601_int_part(&mut s, year as i64, 'Y');
            add_iso8601_int_part(&mut s, mon as i64, 'M');
            add_iso8601_int_part(&mut s, mday, 'D');
            if hour != 0 || min != 0 || sec != 0 || fsec != 0 {
                s.push('T');
            }
            add_iso8601_int_part(&mut s, hour, 'H');
            add_iso8601_int_part(&mut s, min as i64, 'M');
            if sec != 0 || fsec != 0 {
                if sec < 0 || fsec < 0 {
                    s.push('-');
                }
                append_seconds(&mut s, sec, fsec, MAX_INTERVAL_PRECISION, false);
                s.push('S');
            }
        }
        IntervalStyle::Postgres => {
            add_postgres_int_part(&mut s, year as i64, "year", &mut is_zero, &mut is_before);
            add_postgres_int_part(&mut s, mon as i64, "mon", &mut is_zero, &mut is_before);
            add_postgres_int_part(&mut s, mday, "day", &mut is_zero, &mut is_before);
            if is_zero || hour != 0 || min != 0 || sec != 0 || fsec != 0 {
                let minus = hour < 0 || min < 0 || sec < 0 || fsec < 0;
                let _ = write!(
                    s,
                    "{}{}{:02}:{:02}:",
                    if is_zero { "" } else { " " },
                    if minus {
                        "-"
                    } else if is_before {
                        "+"
                    } else {
                        ""
                    },
                    hour.unsigned_abs(),
                    min.unsigned_abs()
                );
                append_seconds(&mut s, sec, fsec, MAX_INTERVAL_PRECISION, true);
            }
        }
        IntervalStyle::PostgresVerbose => {
            s.push('@');
            add_verbose_int_part(&mut s, year as i64, "year", &mut is_zero, &mut is_before);
            add_verbose_int_part(&mut s, mon as i64, "mon", &mut is_zero, &mut is_before);
            add_verbose_int_part(&mut s, mday, "day", &mut is_zero, &mut is_before);
            add_verbose_int_part(&mut s, hour, "hour", &mut is_zero, &mut is_before);
            add_verbose_int_part(&mut s, min as i64, "min", &mut is_zero, &mut is_before);
            if sec != 0 || fsec != 0 {
                s.push(' ');
                if sec < 0 || (sec == 0 && fsec < 0) {
                    if is_zero {
                        is_before = true;
                    } else if !is_before {
                        s.push('-');
                    }
                } else if is_before {
                    s.push('-');
                }
                append_seconds(&mut s, sec, fsec, MAX_INTERVAL_PRECISION, false);
                let _ = write!(
                    s,
                    " sec{}",
                    if sec.unsigned_abs() != 1 || fsec != 0 {
                        "s"
                    } else {
                        ""
                    }
                );
                is_zero = false;
            }
            if is_zero {
                s.push_str(" 0");
            }
            if is_before {
                s.push_str(" ago");
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tm(y: i32, mo: i32, d: i32, h: i32, mi: i32, s: i32) -> Tm {
        Tm {
            year: y,
            mon: mo,
            mday: d,
            hour: h,
            min: mi,
            sec: s,
            isdst: 0,
            ..Tm::default()
        }
    }

    #[test]
    fn dates_and_times() {
        let t = tm(1997, 2, 10, 17, 32, 1);
        let ymd = DateOrder::Mdy;
        assert_eq!(encode_date_only(&t, DateStyle::Iso, ymd), "1997-02-10");
        assert_eq!(encode_date_only(&t, DateStyle::Sql, ymd), "02/10/1997");
        assert_eq!(
            encode_date_only(&t, DateStyle::Sql, DateOrder::Dmy),
            "10/02/1997"
        );
        assert_eq!(encode_date_only(&t, DateStyle::German, ymd), "10.02.1997");
        assert_eq!(encode_date_only(&t, DateStyle::Postgres, ymd), "02-10-1997");
        assert_eq!(
            encode_date_time(&t, 0, true, 8 * 3600, Some("PST"), DateStyle::Postgres, ymd),
            "Mon Feb 10 17:32:01 1997 PST"
        );
        assert_eq!(
            encode_date_time(&t, 120000, true, 8 * 3600, Some("PST"), DateStyle::Iso, ymd),
            "1997-02-10 17:32:01.12-08"
        );
        assert_eq!(
            encode_date_time(&t, 0, true, -19800, None, DateStyle::Iso, ymd),
            "1997-02-10 17:32:01+05:30"
        );
        let bc = tm(0, 1, 1, 0, 0, 0);
        assert_eq!(encode_date_only(&bc, DateStyle::Iso, ymd), "0001-01-01 BC");
        assert_eq!(
            encode_time_only(&t, 5, true, -3600, DateStyle::Iso),
            "17:32:01.000005+01"
        );
    }

    #[test]
    fn intervals() {
        let itm = interval2itm(Interval {
            month: 14,
            day: -3,
            time: 4 * USECS_PER_HOUR + 5 * USECS_PER_MINUTE + 6 * USECS_PER_SEC + 500000,
        });
        assert_eq!(
            encode_interval(&itm, IntervalStyle::Postgres),
            "1 year 2 mons -3 days +04:05:06.5"
        );
        assert_eq!(
            encode_interval(&itm, IntervalStyle::PostgresVerbose),
            "@ 1 year 2 mons -3 days 4 hours 5 mins 6.5 secs"
        );
        assert_eq!(
            encode_interval(&itm, IntervalStyle::SqlStandard),
            "+1-2 -3 +4:05:06.5"
        );
        assert_eq!(
            encode_interval(&itm, IntervalStyle::Iso8601),
            "P1Y2M-3DT4H5M6.5S"
        );
        let zero = Itm::default();
        assert_eq!(encode_interval(&zero, IntervalStyle::Postgres), "00:00:00");
        assert_eq!(
            encode_interval(&zero, IntervalStyle::PostgresVerbose),
            "@ 0"
        );
        assert_eq!(encode_interval(&zero, IntervalStyle::SqlStandard), "0");
        assert_eq!(encode_interval(&zero, IntervalStyle::Iso8601), "PT0S");
        let neg = interval2itm(Interval {
            month: 0,
            day: -1,
            time: -USECS_PER_HOUR,
        });
        assert_eq!(
            encode_interval(&neg, IntervalStyle::PostgresVerbose),
            "@ 1 day 1 hour ago"
        );
        assert_eq!(
            encode_interval(&neg, IntervalStyle::SqlStandard),
            "-1 1:00:00"
        );
    }
}
