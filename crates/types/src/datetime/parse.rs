//! Date/time input: `datetime.c` `ParseDateTime`, `DecodeDateTime`,
//! `DecodeTimeOnly`, `DecodeInterval`, `DecodeISO8601Interval`, the token
//! tables, time zone name/abbreviation decoding and `DateTimeParseError`.

use errors::{PgError, error, sqlstate};

use super::*;

// Field types for token tables (datetime.h).
pub const RESERV: i32 = 0;
pub const MONTH: i32 = 1;
pub const YEAR: i32 = 2;
pub const DAY: i32 = 3;
pub const JULIAN: i32 = 4;
pub const TZ: i32 = 5;
pub const DTZ: i32 = 6;
pub const DYNTZ: i32 = 7;
pub const IGNORE_DTF: i32 = 8;
pub const AMPM: i32 = 9;
pub const HOUR: i32 = 10;
pub const MINUTE: i32 = 11;
pub const SECOND: i32 = 12;
pub const MILLISECOND: i32 = 13;
pub const MICROSECOND: i32 = 14;
pub const DOY: i32 = 15;
pub const DOW: i32 = 16;
pub const UNITS: i32 = 17;
pub const ADBC: i32 = 18;
pub const AGO: i32 = 19;
pub const ABS_BEFORE: i32 = 20;
pub const ABS_AFTER: i32 = 21;
pub const ISODATE: i32 = 22;
pub const ISOTIME: i32 = 23;
pub const WEEK: i32 = 24;
pub const DECADE: i32 = 25;
pub const CENTURY: i32 = 26;
pub const MILLENNIUM: i32 = 27;
pub const DTZMOD: i32 = 28;
pub const UNKNOWN_FIELD: i32 = 31;

// Token values / field kinds (DTK_*).
pub const DTK_NUMBER: i32 = 0;
pub const DTK_STRING: i32 = 1;
pub const DTK_DATE: i32 = 2;
pub const DTK_TIME: i32 = 3;
pub const DTK_TZ: i32 = 4;
pub const DTK_AGO: i32 = 5;
pub const DTK_SPECIAL: i32 = 6;
pub const DTK_EARLY: i32 = 9;
pub const DTK_LATE: i32 = 10;
pub const DTK_EPOCH: i32 = 11;
pub const DTK_NOW: i32 = 12;
pub const DTK_YESTERDAY: i32 = 13;
pub const DTK_TODAY: i32 = 14;
pub const DTK_TOMORROW: i32 = 15;
pub const DTK_ZULU: i32 = 16;
pub const DTK_DELTA: i32 = 17;
pub const DTK_SECOND: i32 = 18;
pub const DTK_MINUTE: i32 = 19;
pub const DTK_HOUR: i32 = 20;
pub const DTK_DAY: i32 = 21;
pub const DTK_WEEK: i32 = 22;
pub const DTK_MONTH: i32 = 23;
pub const DTK_QUARTER: i32 = 24;
pub const DTK_YEAR: i32 = 25;
pub const DTK_DECADE: i32 = 26;
pub const DTK_CENTURY: i32 = 27;
pub const DTK_MILLENNIUM: i32 = 28;
pub const DTK_MILLISEC: i32 = 29;
pub const DTK_MICROSEC: i32 = 30;
pub const DTK_JULIAN: i32 = 31;
pub const DTK_DOW: i32 = 32;
pub const DTK_DOY: i32 = 33;
pub const DTK_TZ_HOUR: i32 = 34;
pub const DTK_TZ_MINUTE: i32 = 35;
pub const DTK_ISOYEAR: i32 = 36;
pub const DTK_ISODOW: i32 = 37;

pub const fn dtk_m(t: i32) -> i32 {
    1 << t
}
pub const DTK_ALL_SECS_M: i32 = dtk_m(SECOND) | dtk_m(MILLISECOND) | dtk_m(MICROSECOND);
pub const DTK_DATE_M: i32 = dtk_m(YEAR) | dtk_m(MONTH) | dtk_m(DAY);
pub const DTK_TIME_M: i32 = dtk_m(HOUR) | dtk_m(MINUTE) | DTK_ALL_SECS_M;
/// `INTERVAL_FULL_RANGE` (utils/timestamp.h `INTERVAL_MASK` bits).
pub const INTERVAL_FULL_RANGE: i32 = 0x7FFF;
pub const MAXDATELEN: usize = 128;
pub const MAXDATEFIELDS: usize = 25;
pub const TOKMAXLEN: usize = 10;

/// A `DTERR_*` code plus its `DateTimeErrorExtra`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DtErr {
    BadFormat,
    FieldOverflow,
    /// Field overflow with the DateStyle hint.
    MdFieldOverflow,
    IntervalOverflow,
    TzdispOverflow,
    /// `time zone "%s" not recognized`.
    BadTimezone(String),
    /// A dynamic abbreviation's zone is unknown.
    BadZoneAbbrev {
        zone: String,
        abbrev: String,
    },
}

/// `DateTimeParseError`: the error for `str` as input of `datatype`.
pub fn date_time_parse_error(err: &DtErr, s: &str, datatype: &str) -> PgError {
    match err {
        DtErr::FieldOverflow => error!(
            sqlstate::DATETIME_FIELD_OVERFLOW,
            "date/time field value out of range: \"%s\"", s
        ),
        DtErr::MdFieldOverflow => error!(
            sqlstate::DATETIME_FIELD_OVERFLOW,
            "date/time field value out of range: \"%s\"", s
        )
        .hint("Perhaps you need a different \"DateStyle\" setting.", vec![]),
        DtErr::IntervalOverflow => error!(
            sqlstate::INTERVAL_FIELD_OVERFLOW,
            "interval field value out of range: \"%s\"", s
        ),
        DtErr::TzdispOverflow => error!(
            sqlstate::INVALID_TIME_ZONE_DISPLACEMENT_VALUE,
            "time zone displacement out of range: \"%s\"", s
        ),
        DtErr::BadTimezone(z) => error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "time zone \"%s\" not recognized", z
        ),
        DtErr::BadZoneAbbrev { zone, abbrev } => error!(
            sqlstate::CONFIG_FILE_ERROR,
            "time zone \"%s\" not recognized", zone
        )
        .detail(
            "This time zone name appears in the configuration file for time zone abbreviation \"%s\".",
            errors::args![abbrev],
        ),
        DtErr::BadFormat => error!(
            sqlstate::INVALID_DATETIME_FORMAT,
            "invalid input syntax for type %s: \"%s\"", datatype, s
        ),
    }
}

/// One `ParseDateTime` field: lower-cased text and its `DTK_*` kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub text: String,
    pub ftype: i32,
}

/// The result of `DecodeDateTime` / `DecodeTimeOnly`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Decoded {
    /// `DTK_DATE`, or `DTK_EPOCH`/`DTK_LATE`/`DTK_EARLY` (special values).
    pub dtype: i32,
    pub tm: Tm,
    pub fsec: Fsec,
    /// Zone offset in seconds west (`*tzp`): the input's zone, else the
    /// session zone's offset at that time; always `Some` on success (0 for
    /// the special values).
    pub tz: Option<i32>,
}

// ---- token tables (datetime.c datetktbl / deltatktbl) ----

const AM: i32 = 0;
const PM: i32 = 1;
const HR24: i32 = 2;
const AD: i32 = 0;
const BC: i32 = 1;

type Tkn = (&'static str, i32, i32);

/// `datetktbl`, sorted.
static DATETKTBL: &[Tkn] = &[
    ("+infinity", RESERV, DTK_LATE),
    ("-infinity", RESERV, DTK_EARLY),
    ("ad", ADBC, AD),
    ("allballs", RESERV, DTK_ZULU),
    ("am", AMPM, AM),
    ("apr", MONTH, 4),
    ("april", MONTH, 4),
    ("at", IGNORE_DTF, 0),
    ("aug", MONTH, 8),
    ("august", MONTH, 8),
    ("bc", ADBC, BC),
    ("d", UNITS, DTK_DAY),
    ("dec", MONTH, 12),
    ("december", MONTH, 12),
    ("dow", UNITS, DTK_DOW),
    ("doy", UNITS, DTK_DOY),
    ("dst", DTZMOD, SECS_PER_HOUR as i32),
    ("epoch", RESERV, DTK_EPOCH),
    ("feb", MONTH, 2),
    ("february", MONTH, 2),
    ("fri", DOW, 5),
    ("friday", DOW, 5),
    ("h", UNITS, DTK_HOUR),
    ("infinity", RESERV, DTK_LATE),
    ("isodow", UNITS, DTK_ISODOW),
    ("isoyear", UNITS, DTK_ISOYEAR),
    ("j", UNITS, DTK_JULIAN),
    ("jan", MONTH, 1),
    ("january", MONTH, 1),
    ("jd", UNITS, DTK_JULIAN),
    ("jul", MONTH, 7),
    ("julian", UNITS, DTK_JULIAN),
    ("july", MONTH, 7),
    ("jun", MONTH, 6),
    ("june", MONTH, 6),
    ("m", UNITS, DTK_MONTH),
    ("mar", MONTH, 3),
    ("march", MONTH, 3),
    ("may", MONTH, 5),
    ("mm", UNITS, DTK_MINUTE),
    ("mon", DOW, 1),
    ("monday", DOW, 1),
    ("nov", MONTH, 11),
    ("november", MONTH, 11),
    ("now", RESERV, DTK_NOW),
    ("oct", MONTH, 10),
    ("october", MONTH, 10),
    ("on", IGNORE_DTF, 0),
    ("pm", AMPM, PM),
    ("s", UNITS, DTK_SECOND),
    ("sat", DOW, 6),
    ("saturday", DOW, 6),
    ("sep", MONTH, 9),
    ("sept", MONTH, 9),
    ("september", MONTH, 9),
    ("sun", DOW, 0),
    ("sunday", DOW, 0),
    ("t", ISOTIME, DTK_TIME),
    ("thu", DOW, 4),
    ("thur", DOW, 4),
    ("thurs", DOW, 4),
    ("thursday", DOW, 4),
    ("today", RESERV, DTK_TODAY),
    ("tomorrow", RESERV, DTK_TOMORROW),
    ("tue", DOW, 2),
    ("tues", DOW, 2),
    ("tuesday", DOW, 2),
    ("wed", DOW, 3),
    ("wednesday", DOW, 3),
    ("weds", DOW, 3),
    ("y", UNITS, DTK_YEAR),
    ("yesterday", RESERV, DTK_YESTERDAY),
];

/// `deltatktbl`, sorted; tokens truncated to TOKMAXLEN like C.
static DELTATKTBL: &[Tkn] = &[
    ("@", IGNORE_DTF, 0),
    ("ago", AGO, 0),
    ("c", UNITS, DTK_CENTURY),
    ("cent", UNITS, DTK_CENTURY),
    ("centuries", UNITS, DTK_CENTURY),
    ("century", UNITS, DTK_CENTURY),
    ("d", UNITS, DTK_DAY),
    ("day", UNITS, DTK_DAY),
    ("days", UNITS, DTK_DAY),
    ("dec", UNITS, DTK_DECADE),
    ("decade", UNITS, DTK_DECADE),
    ("decades", UNITS, DTK_DECADE),
    ("decs", UNITS, DTK_DECADE),
    ("h", UNITS, DTK_HOUR),
    ("hour", UNITS, DTK_HOUR),
    ("hours", UNITS, DTK_HOUR),
    ("hr", UNITS, DTK_HOUR),
    ("hrs", UNITS, DTK_HOUR),
    ("m", UNITS, DTK_MINUTE),
    ("microsecon", UNITS, DTK_MICROSEC),
    ("mil", UNITS, DTK_MILLENNIUM),
    ("millennia", UNITS, DTK_MILLENNIUM),
    ("millennium", UNITS, DTK_MILLENNIUM),
    ("millisecon", UNITS, DTK_MILLISEC),
    ("mils", UNITS, DTK_MILLENNIUM),
    ("min", UNITS, DTK_MINUTE),
    ("mins", UNITS, DTK_MINUTE),
    ("minute", UNITS, DTK_MINUTE),
    ("minutes", UNITS, DTK_MINUTE),
    ("mon", UNITS, DTK_MONTH),
    ("mons", UNITS, DTK_MONTH),
    ("month", UNITS, DTK_MONTH),
    ("months", UNITS, DTK_MONTH),
    ("ms", UNITS, DTK_MILLISEC),
    ("msec", UNITS, DTK_MILLISEC),
    ("msecond", UNITS, DTK_MILLISEC),
    ("mseconds", UNITS, DTK_MILLISEC),
    ("msecs", UNITS, DTK_MILLISEC),
    ("qtr", UNITS, DTK_QUARTER),
    ("quarter", UNITS, DTK_QUARTER),
    ("s", UNITS, DTK_SECOND),
    ("sec", UNITS, DTK_SECOND),
    ("second", UNITS, DTK_SECOND),
    ("seconds", UNITS, DTK_SECOND),
    ("secs", UNITS, DTK_SECOND),
    ("timezone", UNITS, DTK_TZ),
    ("timezone_h", UNITS, DTK_TZ_HOUR),
    ("timezone_m", UNITS, DTK_TZ_MINUTE),
    ("us", UNITS, DTK_MICROSEC),
    ("usec", UNITS, DTK_MICROSEC),
    ("usecond", UNITS, DTK_MICROSEC),
    ("useconds", UNITS, DTK_MICROSEC),
    ("usecs", UNITS, DTK_MICROSEC),
    ("w", UNITS, DTK_WEEK),
    ("week", UNITS, DTK_WEEK),
    ("weeks", UNITS, DTK_WEEK),
    ("y", UNITS, DTK_YEAR),
    ("year", UNITS, DTK_YEAR),
    ("years", UNITS, DTK_YEAR),
    ("yr", UNITS, DTK_YEAR),
    ("yrs", UNITS, DTK_YEAR),
];

/// `strncmp(a, b, TOKMAXLEN)`.
pub(crate) fn tokcmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    a[..a.len().min(TOKMAXLEN)].cmp(&b[..b.len().min(TOKMAXLEN)])
}

/// `datebsearch`.
fn datebsearch(key: &str, tbl: &'static [Tkn]) -> Option<&'static Tkn> {
    tbl.binary_search_by(|t| tokcmp(t.0.as_bytes(), key.as_bytes()))
        .ok()
        .map(|i| &tbl[i])
}

/// `DecodeUnits`: (type, value) for a lower-cased unit (`deltatktbl`), or
/// `(UNKNOWN_FIELD, 0)`.
pub fn decode_units(lowtoken: &str) -> (i32, i32) {
    datebsearch(lowtoken, DELTATKTBL).map_or((UNKNOWN_FIELD, 0), |t| (t.1, t.2))
}

/// `DecodeSpecial`: (type, value) for a lower-cased token (`datetktbl`
/// only, no zone abbreviations), or `(UNKNOWN_FIELD, 0)`.
pub fn decode_special(lowtoken: &str) -> (i32, i32) {
    datebsearch(lowtoken, DATETKTBL).map_or((UNKNOWN_FIELD, 0), |t| (t.1, t.2))
}

// ---- C library number parsing ----

/// C `strtol`/`strtoll` (base 10): (value, bytes consumed, ERANGE).
/// No digits = (0, 0, false), like endptr == nptr.
pub(crate) fn strtol(s: &[u8]) -> (i64, usize, bool) {
    let mut i = 0;
    while i < s.len() && crate::is_space(s[i]) {
        i += 1;
    }
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let start = i;
    let mut v: i64 = 0;
    let mut over = false;
    while i < s.len() && s[i].is_ascii_digit() {
        let d = (s[i] - b'0') as i64;
        match v.checked_mul(10).and_then(|x| {
            if neg {
                x.checked_sub(d)
            } else {
                x.checked_add(d)
            }
        }) {
            Some(x) => v = x,
            None => over = true,
        }
        i += 1;
    }
    if i == start {
        return (0, 0, false);
    }
    if over {
        v = if neg { i64::MIN } else { i64::MAX };
    }
    (v, i, over)
}

/// PG `strtoint`: strtol, ERANGE also when the value doesn't fit in int.
pub(crate) fn strtoint(s: &[u8]) -> (i32, usize, bool) {
    let (v, n, e) = strtol(s);
    (v as i32, n, e || v != v as i32 as i64)
}

/// C `atoi` (on a digits-only string).
fn atoi(s: &[u8]) -> i32 {
    strtol(s).0 as i32
}

/// C `strtod` (decimal forms, inf, nan): (value, bytes consumed, ERANGE).
/// No number = consumed 0.
pub(crate) fn strtod(s: &[u8]) -> (f64, usize, bool) {
    let mut i = 0;
    while i < s.len() && crate::is_space(s[i]) {
        i += 1;
    }
    let st = i;
    let neg = s.get(i) == Some(&b'-');
    if matches!(s.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    let rest = s[i..].to_ascii_lowercase();
    let sign = if neg { -1.0 } else { 1.0 };
    if rest.starts_with(b"infinity") {
        return (sign * f64::INFINITY, i + 8, false);
    }
    if rest.starts_with(b"inf") {
        return (sign * f64::INFINITY, i + 3, false);
    }
    if rest.starts_with(b"nan") {
        return (f64::NAN, i + 3, false);
    }
    // ponytail: hex floats ("0x1p3") are not recognized; stock's strtod
    // takes them in ISO 8601 interval numbers only.
    let ds = i;
    while i < s.len() && s[i].is_ascii_digit() {
        i += 1;
    }
    let int_digits = i - ds;
    let mut frac_digits = 0;
    if s.get(i) == Some(&b'.') {
        let fs = i + 1;
        let mut j = fs;
        while j < s.len() && s[j].is_ascii_digit() {
            j += 1;
        }
        frac_digits = j - fs;
        if int_digits + frac_digits > 0 {
            i = j;
        }
    }
    if int_digits + frac_digits == 0 {
        return (0.0, 0, false);
    }
    let mant_end = i;
    if matches!(s.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(s.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if s.get(j).is_some_and(|c| c.is_ascii_digit()) {
            while j < s.len() && s[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    // Rust's parser wants digits on both sides of '.', so rebuild.
    let mant = std::str::from_utf8(&s[ds..mant_end]).unwrap();
    let (ip, fp) = mant.split_once('.').unwrap_or((mant, ""));
    let exp = std::str::from_utf8(&s[mant_end..i]).unwrap();
    let txt = format!(
        "{}{}.{}{}",
        if neg { "-" } else { "" },
        if ip.is_empty() { "0" } else { ip },
        if fp.is_empty() { "0" } else { fp },
        exp
    );
    let v: f64 = txt.parse().unwrap_or(0.0);
    let nonzero = mant.bytes().any(|c| (b'1'..=b'9').contains(&c));
    let erange = v.is_infinite() || (v == 0.0 && nonzero);
    let _ = st;
    (v, i, erange)
}

/// `ParseFraction`: `s` starts at the '.'.
fn parse_fraction(s: &[u8]) -> Result<f64, DtErr> {
    if s.len() == 1 {
        return Ok(0.0);
    }
    if !s[1..].iter().all(|c| c.is_ascii_digit()) {
        return Err(DtErr::BadFormat);
    }
    let (v, n, e) = strtod(s);
    if n != s.len() || e {
        return Err(DtErr::BadFormat);
    }
    Ok(v)
}

/// `ParseFractionalSecond`.
fn parse_fractional_second(s: &[u8]) -> Result<Fsec, DtErr> {
    Ok((parse_fraction(s)? * 1_000_000.0).round_ties_even() as Fsec)
}

/// `time_overflows` (date.c).
pub fn time_overflows(hour: i32, min: i32, sec: i32, fsec: Fsec) -> bool {
    if !(0..=HOURS_PER_DAY).contains(&hour)
        || !(0..MINS_PER_HOUR as i32).contains(&min)
        || !(0..=SECS_PER_MINUTE as i32).contains(&sec)
        || !(0..=USECS_PER_SEC as i32).contains(&fsec)
    {
        return true;
    }
    (((hour as i64 * MINS_PER_HOUR + min as i64) * SECS_PER_MINUTE + sec as i64) * USECS_PER_SEC
        + fsec as i64)
        > USECS_PER_DAY
}

// ---- ParseDateTime ----

/// `ParseDateTime` with a work buffer of `buflen` bytes (fields plus a NUL
/// each must fit): `MAXDATELEN + 1` for date/time/timetz,
/// `MAXDATELEN + MAXDATEFIELDS` for timestamp(tz), 256 for interval.
pub fn parse_date_time(s: &str, buflen: usize) -> Result<Vec<Field>, DtErr> {
    let b = s.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let mut fields: Vec<Field> = Vec::new();
    let mut used = 0usize; // workbuf bytes used by earlier fields
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if crate::is_space(c) {
            i += 1;
            continue;
        }
        if fields.len() >= MAXDATEFIELDS {
            return Err(DtErr::BadFormat);
        }
        let mut f: Vec<u8> = Vec::new();
        macro_rules! push {
            ($ch:expr) => {{
                if used + f.len() + 1 >= buflen {
                    return Err(DtErr::BadFormat);
                }
                f.push($ch);
            }};
        }
        let ftype;
        if c.is_ascii_digit() {
            push!(c);
            i += 1;
            while at(i).is_ascii_digit() {
                push!(b[i]);
                i += 1;
            }
            if at(i) == b':' {
                ftype = DTK_TIME;
                push!(b':');
                i += 1;
                while at(i).is_ascii_digit() || at(i) == b':' || at(i) == b'.' {
                    push!(b[i]);
                    i += 1;
                }
            } else if matches!(at(i), b'-' | b'/' | b'.') {
                let delim = at(i);
                push!(delim);
                i += 1;
                if at(i).is_ascii_digit() {
                    let mut t = if delim == b'.' { DTK_NUMBER } else { DTK_DATE };
                    while at(i).is_ascii_digit() {
                        push!(b[i]);
                        i += 1;
                    }
                    if at(i) == delim {
                        t = DTK_DATE;
                        push!(delim);
                        i += 1;
                        while at(i).is_ascii_digit() || at(i) == delim {
                            push!(b[i]);
                            i += 1;
                        }
                    }
                    ftype = t;
                } else {
                    ftype = DTK_DATE;
                    while at(i).is_ascii_alphanumeric() || at(i) == delim {
                        push!(b[i].to_ascii_lowercase());
                        i += 1;
                    }
                }
            } else {
                ftype = DTK_NUMBER;
            }
        } else if c == b'.' {
            push!(c);
            i += 1;
            while at(i).is_ascii_digit() {
                push!(b[i]);
                i += 1;
            }
            ftype = DTK_NUMBER;
        } else if c.is_ascii_alphabetic() {
            let mut t = DTK_STRING;
            push!(c.to_ascii_lowercase());
            i += 1;
            while at(i).is_ascii_alphabetic() {
                push!(b[i].to_ascii_lowercase());
                i += 1;
            }
            let mut is_date = false;
            if matches!(at(i), b'-' | b'/' | b'.') {
                is_date = true;
            } else if at(i) == b'+' || at(i).is_ascii_digit() {
                let so_far = std::str::from_utf8(&f).unwrap();
                if datebsearch(so_far, DATETKTBL).is_none() {
                    is_date = true;
                }
            }
            if is_date {
                t = DTK_DATE;
                loop {
                    push!(b[i].to_ascii_lowercase());
                    i += 1;
                    let n = at(i);
                    if !(matches!(n, b'+' | b'-' | b'/' | b'_' | b'.' | b':')
                        || n.is_ascii_alphanumeric())
                    {
                        break;
                    }
                }
            }
            ftype = t;
        } else if c == b'+' || c == b'-' {
            push!(c);
            i += 1;
            while i < b.len() && crate::is_space(b[i]) {
                i += 1;
            }
            if at(i).is_ascii_digit() {
                ftype = DTK_TZ;
                push!(b[i]);
                i += 1;
                while at(i).is_ascii_digit() || matches!(at(i), b':' | b'.' | b'-') {
                    push!(b[i]);
                    i += 1;
                }
            } else if at(i).is_ascii_alphabetic() {
                ftype = DTK_SPECIAL;
                push!(b[i].to_ascii_lowercase());
                i += 1;
                while at(i).is_ascii_alphabetic() {
                    push!(b[i].to_ascii_lowercase());
                    i += 1;
                }
            } else {
                return Err(DtErr::BadFormat);
            }
        } else if c.is_ascii_punctuation() {
            i += 1;
            continue;
        } else {
            return Err(DtErr::BadFormat);
        }
        used += f.len() + 1;
        fields.push(Field {
            text: String::from_utf8(f).unwrap(),
            ftype,
        });
    }
    Ok(fields)
}

// ---- field decoders ----

/// Decoding state shared by DecodeDateTime / DecodeTimeOnly helpers.
struct St {
    tm: Tm,
    fsec: Fsec,
    is2digits: bool,
}

impl St {
    fn new() -> St {
        St {
            tm: Tm {
                isdst: -1,
                ..Tm::default()
            },
            fsec: 0,
            is2digits: false,
        }
    }
}

/// `DecodeDate`: returns tmask.
fn decode_date(s: &[u8], mut fmask: i32, st: &mut St, order: DateOrder) -> Result<i32, DtErr> {
    let mut tmask = 0;
    let mut fields: Vec<&[u8]> = Vec::new();
    let mut i = 0;
    while i < s.len() && fields.len() < MAXDATEFIELDS {
        while i < s.len() && !s[i].is_ascii_alphanumeric() {
            i += 1;
        }
        if i >= s.len() {
            return Err(DtErr::BadFormat);
        }
        let st0 = i;
        if s[i].is_ascii_digit() {
            while i < s.len() && s[i].is_ascii_digit() {
                i += 1;
            }
        } else {
            while i < s.len() && s[i].is_ascii_alphabetic() {
                i += 1;
            }
        }
        fields.push(&s[st0..i]);
        if i < s.len() {
            i += 1; // C overwrites the separator with a NUL
        }
    }
    let mut have_text_month = false;
    let mut done = vec![false; fields.len()];
    for (k, f) in fields.iter().enumerate() {
        if f.first().is_some_and(|c| c.is_ascii_alphabetic()) {
            let (typ, val) = decode_special(std::str::from_utf8(f).unwrap());
            if typ == IGNORE_DTF {
                continue;
            }
            let dmask = dtk_m(typ);
            match typ {
                MONTH => {
                    st.tm.mon = val;
                    have_text_month = true;
                }
                _ => return Err(DtErr::BadFormat),
            }
            if fmask & dmask != 0 {
                return Err(DtErr::BadFormat);
            }
            fmask |= dmask;
            tmask |= dmask;
            done[k] = true;
        }
    }
    for (k, f) in fields.iter().enumerate() {
        if done[k] {
            continue;
        }
        if f.is_empty() {
            return Err(DtErr::BadFormat);
        }
        let dmask = decode_number(f, have_text_month, fmask, st, order)?;
        if fmask & dmask != 0 {
            return Err(DtErr::BadFormat);
        }
        fmask |= dmask;
        tmask |= dmask;
    }
    if (fmask & !(dtk_m(DOY) | dtk_m(TZ))) != DTK_DATE_M {
        return Err(DtErr::BadFormat);
    }
    Ok(tmask)
}

/// `ValidateDate`.
pub fn validate_date(
    fmask: i32,
    isjulian: bool,
    is2digits: bool,
    bc: bool,
    tm: &mut Tm,
) -> Result<(), DtErr> {
    if fmask & dtk_m(YEAR) != 0 {
        if isjulian {
            // tm.year is already right
        } else if bc {
            if tm.year <= 0 {
                return Err(DtErr::FieldOverflow);
            }
            tm.year = -(tm.year - 1);
        } else if is2digits {
            if tm.year < 0 {
                return Err(DtErr::FieldOverflow);
            }
            if tm.year < 70 {
                tm.year += 2000;
            } else if tm.year < 100 {
                tm.year += 1900;
            }
        } else if tm.year <= 0 {
            return Err(DtErr::FieldOverflow);
        }
    }
    if fmask & dtk_m(DOY) != 0 {
        (tm.year, tm.mon, tm.mday) = j2date(date2j(tm.year, 1, 1).wrapping_add(tm.yday) - 1);
    }
    if fmask & dtk_m(MONTH) != 0 && !(1..=MONTHS_PER_YEAR).contains(&tm.mon) {
        return Err(DtErr::MdFieldOverflow);
    }
    if fmask & dtk_m(DAY) != 0 && !(1..=31).contains(&tm.mday) {
        return Err(DtErr::MdFieldOverflow);
    }
    if (fmask & DTK_DATE_M) == DTK_DATE_M
        && tm.mday > DAY_TAB[isleap(tm.year) as usize][(tm.mon - 1) as usize]
    {
        return Err(DtErr::FieldOverflow);
    }
    Ok(())
}

/// `DecodeTimeCommon`: (hour, min, sec, usec).
fn decode_time_common(s: &[u8], range: i32) -> Result<(i64, i32, i32, i32), DtErr> {
    let (mut hour, n, e) = strtol(s);
    if e {
        return Err(DtErr::FieldOverflow);
    }
    let mut cp = &s[n..];
    if cp.first() != Some(&b':') {
        return Err(DtErr::BadFormat);
    }
    let (mut min, n, e) = strtoint(&cp[1..]);
    if e {
        return Err(DtErr::FieldOverflow);
    }
    cp = &cp[1 + n..];
    let mut sec = 0;
    let mut fsec = 0;
    let to_mmss = |hour: &mut i64, min: &mut i32, sec: &mut i32| {
        if *hour > i32::MAX as i64 || *hour < i32::MIN as i64 {
            return Err(DtErr::FieldOverflow);
        }
        *sec = *min;
        *min = *hour as i32;
        *hour = 0;
        Ok(())
    };
    match cp.first() {
        None => {
            if range == (INTERVAL_MASK_MINUTE | INTERVAL_MASK_SECOND) {
                to_mmss(&mut hour, &mut min, &mut sec)?;
            }
        }
        Some(b'.') => {
            fsec = parse_fractional_second(cp)?;
            to_mmss(&mut hour, &mut min, &mut sec)?;
        }
        Some(b':') => {
            let (v, n, e) = strtoint(&cp[1..]);
            if e {
                return Err(DtErr::FieldOverflow);
            }
            sec = v;
            cp = &cp[1 + n..];
            match cp.first() {
                Some(b'.') => fsec = parse_fractional_second(cp)?,
                None => {}
                _ => return Err(DtErr::BadFormat),
            }
        }
        _ => return Err(DtErr::BadFormat),
    }
    if hour < 0
        || !(0..MINS_PER_HOUR as i32).contains(&min)
        || !(0..=SECS_PER_MINUTE as i32).contains(&sec)
        || !(0..=USECS_PER_SEC as i32).contains(&fsec)
    {
        return Err(DtErr::FieldOverflow);
    }
    Ok((hour, min, sec, fsec))
}

/// `DecodeTime`: returns tmask.
fn decode_time(s: &[u8], range: i32, st: &mut St) -> Result<i32, DtErr> {
    let (h, m, sec, us) = decode_time_common(s, range)?;
    if h > i32::MAX as i64 {
        return Err(DtErr::FieldOverflow);
    }
    st.tm.hour = h as i32;
    st.tm.min = m;
    st.tm.sec = sec;
    st.fsec = us;
    Ok(DTK_TIME_M)
}

fn mul_add(acc: i64, v: i64, mul: i64) -> Option<i64> {
    v.checked_mul(mul).and_then(|p| acc.checked_add(p))
}

/// `DecodeTimeForInterval`: sets `itm.usec`; returns tmask.
fn decode_time_for_interval(s: &[u8], range: i32, itm: &mut ItmIn) -> Result<i32, DtErr> {
    let (h, m, sec, us) = decode_time_common(s, range)?;
    itm.usec = us as i64;
    itm.usec = mul_add(itm.usec, h, USECS_PER_HOUR)
        .and_then(|t| mul_add(t, m as i64, USECS_PER_MINUTE))
        .and_then(|t| mul_add(t, sec as i64, USECS_PER_SEC))
        .ok_or(DtErr::FieldOverflow)?;
    Ok(DTK_TIME_M)
}

/// `DecodeNumber`: returns tmask.
fn decode_number(
    s: &[u8],
    have_text_month: bool,
    fmask: i32,
    st: &mut St,
    order: DateOrder,
) -> Result<i32, DtErr> {
    let flen = s.len();
    let (val, n, e) = strtoint(s);
    if e {
        return Err(DtErr::FieldOverflow);
    }
    if n == 0 {
        return Err(DtErr::BadFormat);
    }
    let cp = &s[n..];
    if cp.first() == Some(&b'.') {
        if n > 2 {
            return Ok(decode_number_field(s, fmask | DTK_DATE_M, st)?.0);
        }
        st.fsec = parse_fractional_second(cp)?;
    } else if !cp.is_empty() {
        return Err(DtErr::BadFormat);
    }
    if flen == 3 && (fmask & DTK_DATE_M) == dtk_m(YEAR) && (1..=366).contains(&val) {
        st.tm.yday = val;
        return Ok(dtk_m(DOY) | dtk_m(MONTH) | dtk_m(DAY));
    }
    let y = dtk_m(YEAR);
    let mo = dtk_m(MONTH);
    let d = dtk_m(DAY);
    let tmask;
    match fmask & DTK_DATE_M {
        0 => {
            if flen >= 3 || order == DateOrder::Ymd {
                tmask = y;
                st.tm.year = val;
            } else if order == DateOrder::Dmy {
                tmask = d;
                st.tm.mday = val;
            } else {
                tmask = mo;
                st.tm.mon = val;
            }
        }
        m if m == y => {
            tmask = mo;
            st.tm.mon = val;
        }
        m if m == mo => {
            if have_text_month && (flen >= 3 || order == DateOrder::Ymd) {
                tmask = y;
                st.tm.year = val;
            } else {
                tmask = d;
                st.tm.mday = val;
            }
        }
        m if m == y | mo => {
            tmask = d;
            if have_text_month && flen >= 3 && st.is2digits {
                st.tm.mday = st.tm.year;
                st.tm.year = val;
                st.is2digits = false;
            } else {
                st.tm.mday = val;
            }
        }
        m if m == d => {
            tmask = mo;
            st.tm.mon = val;
        }
        m if m == mo | d => {
            tmask = y;
            st.tm.year = val;
        }
        DTK_DATE_M => return Ok(decode_number_field(s, fmask, st)?.0),
        _ => return Err(DtErr::BadFormat),
    }
    if tmask == y {
        st.is2digits = flen <= 2;
    }
    Ok(tmask)
}

/// `DecodeNumberField`: (tmask, DTK_DATE or DTK_TIME).
fn decode_number_field(s: &[u8], fmask: i32, st: &mut St) -> Result<(i32, i32), DtErr> {
    if !s.iter().all(|c| c.is_ascii_digit() || *c == b'.') {
        return Err(DtErr::BadFormat);
    }
    let mut s = s;
    if let Some(p) = s.iter().position(|&c| c == b'.') {
        st.fsec = parse_fractional_second(&s[p..])?;
        s = &s[..p];
    } else if (fmask & DTK_DATE_M) != DTK_DATE_M && s.len() >= 6 {
        let len = s.len();
        st.tm.mday = atoi(&s[len - 2..]);
        st.tm.mon = atoi(&s[len - 4..len - 2]);
        st.tm.year = atoi(&s[..len - 4]);
        if len - 4 == 2 {
            st.is2digits = true;
        }
        return Ok((DTK_DATE_M, DTK_DATE));
    }
    if (fmask & DTK_TIME_M) != DTK_TIME_M {
        if s.len() == 6 {
            st.tm.sec = atoi(&s[4..]);
            st.tm.min = atoi(&s[2..4]);
            st.tm.hour = atoi(&s[..2]);
            return Ok((DTK_TIME_M, DTK_TIME));
        } else if s.len() == 4 {
            st.tm.sec = 0;
            st.tm.min = atoi(&s[2..]);
            st.tm.hour = atoi(&s[..2]);
            return Ok((DTK_TIME_M, DTK_TIME));
        }
    }
    Err(DtErr::BadFormat)
}

/// `DecodeTimezone`: a numeric zone (`+05`, `-08:30`) → seconds west.
pub fn decode_timezone(s: &str) -> Result<i32, DtErr> {
    decode_timezone_b(s.as_bytes())
}

fn decode_timezone_b(s: &[u8]) -> Result<i32, DtErr> {
    let Some(&sign) = s.first().filter(|c| matches!(c, b'+' | b'-')) else {
        return Err(DtErr::BadFormat);
    };
    let (mut hr, n, e) = strtoint(&s[1..]);
    if e {
        return Err(DtErr::TzdispOverflow);
    }
    let mut cp = &s[1 + n..];
    let mut sec = 0;
    let min;
    if cp.first() == Some(&b':') {
        let (m, n, e) = strtoint(&cp[1..]);
        if e {
            return Err(DtErr::TzdispOverflow);
        }
        min = m;
        cp = &cp[1 + n..];
        if cp.first() == Some(&b':') {
            let (sv, n, e) = strtoint(&cp[1..]);
            if e {
                return Err(DtErr::TzdispOverflow);
            }
            sec = sv;
            cp = &cp[1 + n..];
        }
    } else if cp.is_empty() && s.len() > 3 {
        min = hr % 100;
        hr /= 100;
    } else {
        min = 0;
    }
    if !(0..=MAX_TZDISP_HOUR).contains(&hr)
        || !(0..MINS_PER_HOUR as i32).contains(&min)
        || !(0..SECS_PER_MINUTE as i32).contains(&sec)
    {
        return Err(DtErr::TzdispOverflow);
    }
    let mut tz = (hr * MINS_PER_HOUR as i32 + min) * SECS_PER_MINUTE as i32 + sec;
    if sign == b'-' {
        tz = -tz;
    }
    if !cp.is_empty() {
        return Err(DtErr::BadFormat);
    }
    Ok(-tz)
}

/// `DecodeTimezoneAbbrev`: (ftype, offset seconds east, zone for DYNTZ);
/// ftype `UNKNOWN_FIELD` if it isn't an abbreviation. Abbreviations the
/// session zone uses take precedence over the `timezone_abbreviations` set.
pub fn decode_timezone_abbrev(
    lowtoken: &str,
    cfg: &DateTimeConfig,
) -> Result<(i32, i32, Option<Arc<Tz>>), DtErr> {
    let up = lowtoken.to_ascii_uppercase();
    if let Some((isfixed, gmtoff, isdst)) = cfg.timezone.abbrev_is_known(&up) {
        let typ = match (isfixed, isdst) {
            (false, _) => DYNTZ,
            (true, true) => DTZ,
            (true, false) => TZ,
        };
        let tz = (!isfixed).then(|| cfg.timezone.clone());
        return Ok((typ, gmtoff as i32, tz));
    }
    match cfg.abbrevs.lookup(lowtoken) {
        None => Ok((UNKNOWN_FIELD, 0, None)),
        Some(a) => match &a.kind {
            tznames::AbbrevKind::Fixed { offset, is_dst } => {
                Ok((if *is_dst { DTZ } else { TZ }, *offset, None))
            }
            tznames::AbbrevKind::Dynamic(zone) => match cfg.tzdb.tzset(zone) {
                Some(z) => Ok((DYNTZ, 0, Some(z))),
                None => Err(DtErr::BadZoneAbbrev {
                    zone: zone.clone(),
                    abbrev: a.name.clone(),
                }),
            },
        },
    }
}

/// Mutable state of a DecodeDateTime / DecodeTimeOnly run.
struct Dec<'a> {
    st: St,
    fmask: i32,
    ptype: i32,
    mer: i32,
    isjulian: bool,
    bc: bool,
    named_tz: Option<Arc<Tz>>,
    abbrev_tz: Option<Arc<Tz>>,
    abbrev: &'a str,
    dtype: i32,
    tz: i32,
}

impl<'a> Dec<'a> {
    fn new(dtype: i32) -> Dec<'a> {
        Dec {
            st: St::new(),
            fmask: 0,
            ptype: 0,
            mer: HR24,
            isjulian: false,
            bc: false,
            named_tz: None,
            abbrev_tz: None,
            abbrev: "",
            dtype,
            tz: 0,
        }
    }

    /// The prefix-labelled number case (`julian`/`t` before a number).
    fn labelled_number(&mut self, fb: &[u8]) -> Result<i32, DtErr> {
        let (value, n, e) = strtoint(fb);
        if e {
            return Err(DtErr::FieldOverflow);
        }
        let cp = &fb[n..];
        if !cp.is_empty() && cp[0] != b'.' {
            return Err(DtErr::BadFormat);
        }
        let tmask = match self.ptype {
            DTK_JULIAN => {
                if value < 0 {
                    return Err(DtErr::FieldOverflow);
                }
                let mut tmask = DTK_DATE_M;
                let tm = &mut self.st.tm;
                (tm.year, tm.mon, tm.mday) = j2date(value);
                self.isjulian = true;
                if !cp.is_empty() {
                    let time = parse_fraction(cp)? * USECS_PER_DAY as f64;
                    (tm.hour, tm.min, tm.sec, self.st.fsec) = dt2time(time as i64);
                    tmask |= DTK_TIME_M;
                }
                tmask
            }
            DTK_TIME => {
                let (tmask, _) = decode_number_field(fb, self.fmask | DTK_DATE_M, &mut self.st)?;
                if tmask != DTK_TIME_M {
                    return Err(DtErr::BadFormat);
                }
                tmask
            }
            _ => return Err(DtErr::BadFormat),
        };
        self.ptype = 0;
        Ok(tmask)
    }

    /// AM/PM, then (for DecodeDateTime) the final checks shared by both.
    fn apply_meridian(&self, tm: &mut Tm) -> Result<(), DtErr> {
        if self.mer != HR24 && tm.hour > HOURS_PER_DAY / 2 {
            return Err(DtErr::FieldOverflow);
        }
        if self.mer == AM && tm.hour == HOURS_PER_DAY / 2 {
            tm.hour = 0;
        } else if self.mer == PM && tm.hour != HOURS_PER_DAY / 2 {
            tm.hour += HOURS_PER_DAY / 2;
        }
        Ok(())
    }
}

/// `GetCurrentTimeUsec` for the decoders.
fn current_time_usec(cfg: &DateTimeConfig) -> Result<(Tm, Fsec, i32), DtErr> {
    // ponytail: C raises "timestamp out of range" here; the transaction
    // start is always in range, so the impossible failure maps to
    // FieldOverflow.
    get_current_time_usec(cfg).map_err(|_| DtErr::FieldOverflow)
}

/// `DecodeDateTime` (date, timestamp, timestamptz input).
pub fn decode_date_time(fields: &[Field], cfg: &DateTimeConfig) -> Result<Decoded, DtErr> {
    let order = cfg.date_order;
    let mut d = Dec::new(DTK_DATE);
    let mut have_text_month = false;
    for f in fields {
        let fb = f.text.as_bytes();
        let mut tmask;
        match f.ftype {
            DTK_DATE => {
                if d.ptype == DTK_JULIAN {
                    let (jday, n, e) = strtoint(fb);
                    if e || jday < 0 {
                        return Err(DtErr::FieldOverflow);
                    }
                    let tm = &mut d.st.tm;
                    (tm.year, tm.mon, tm.mday) = j2date(jday);
                    d.isjulian = true;
                    d.tz = decode_timezone_b(&fb[n..])?;
                    tmask = DTK_DATE_M | DTK_TIME_M | dtk_m(TZ);
                    d.ptype = 0;
                } else if d.ptype != 0
                    || (d.fmask & (dtk_m(MONTH) | dtk_m(DAY))) == (dtk_m(MONTH) | dtk_m(DAY))
                {
                    if fb[0].is_ascii_digit() || d.ptype != 0 {
                        if d.ptype != 0 {
                            if d.ptype != DTK_TIME {
                                return Err(DtErr::BadFormat);
                            }
                            d.ptype = 0;
                        }
                        if (d.fmask & DTK_TIME_M) == DTK_TIME_M {
                            return Err(DtErr::BadFormat);
                        }
                        let Some(p) = fb.iter().position(|&c| c == b'-') else {
                            return Err(DtErr::BadFormat);
                        };
                        d.tz = decode_timezone_b(&fb[p..])?;
                        tmask = decode_number_field(&fb[..p], d.fmask, &mut d.st)?.0 | dtk_m(TZ);
                    } else {
                        match cfg.tzdb.tzset(&f.text) {
                            Some(z) => d.named_tz = Some(z),
                            None => return Err(DtErr::BadTimezone(f.text.clone())),
                        }
                        tmask = dtk_m(TZ);
                    }
                } else {
                    tmask = decode_date(fb, d.fmask, &mut d.st, order)?;
                }
            }
            DTK_TIME => {
                if d.ptype != 0 {
                    if d.ptype != DTK_TIME {
                        return Err(DtErr::BadFormat);
                    }
                    d.ptype = 0;
                }
                tmask = decode_time(fb, INTERVAL_FULL_RANGE, &mut d.st)?;
                let tm = &d.st.tm;
                if time_overflows(tm.hour, tm.min, tm.sec, d.st.fsec) {
                    return Err(DtErr::FieldOverflow);
                }
            }
            DTK_TZ => {
                d.tz = decode_timezone_b(fb)?;
                tmask = dtk_m(TZ);
            }
            DTK_NUMBER => {
                if d.ptype != 0 {
                    tmask = d.labelled_number(fb)?;
                    d.dtype = DTK_DATE;
                } else {
                    let flen = fb.len();
                    let dot = fb.iter().position(|&c| c == b'.');
                    if dot.is_some() && d.fmask & DTK_DATE_M == 0 {
                        tmask = decode_date(fb, d.fmask, &mut d.st, order)?;
                    } else if dot.is_some_and(|p| p > 2)
                        || (flen >= 6 && (d.fmask & DTK_DATE_M == 0 || d.fmask & DTK_TIME_M == 0))
                    {
                        // run-together date or time (20011223, 040506.789)
                        tmask = decode_number_field(fb, d.fmask, &mut d.st)?.0;
                    } else {
                        tmask = decode_number(fb, have_text_month, d.fmask, &mut d.st, order)?;
                    }
                }
            }
            DTK_STRING | DTK_SPECIAL => {
                let (mut typ, mut val, valtz) = decode_timezone_abbrev(&f.text, cfg)?;
                if typ == UNKNOWN_FIELD {
                    (typ, val) = decode_special(&f.text);
                }
                if typ == IGNORE_DTF {
                    continue;
                }
                tmask = dtk_m(typ);
                match typ {
                    RESERV => match val {
                        DTK_NOW => {
                            tmask = DTK_DATE_M | DTK_TIME_M | dtk_m(TZ);
                            d.dtype = DTK_DATE;
                            let (tm, fsec, z) = current_time_usec(cfg)?;
                            d.st.tm = tm;
                            d.st.fsec = fsec;
                            d.tz = z;
                        }
                        DTK_YESTERDAY | DTK_TODAY | DTK_TOMORROW => {
                            tmask = DTK_DATE_M;
                            d.dtype = DTK_DATE;
                            let (cur, _, _) = current_time_usec(cfg)?;
                            let delta = match val {
                                DTK_YESTERDAY => -1,
                                DTK_TODAY => 0,
                                _ => 1,
                            };
                            let tm = &mut d.st.tm;
                            (tm.year, tm.mon, tm.mday) =
                                j2date(date2j(cur.year, cur.mon, cur.mday) + delta);
                        }
                        DTK_ZULU => {
                            tmask = DTK_TIME_M | dtk_m(TZ);
                            d.dtype = DTK_DATE;
                            d.st.tm.hour = 0;
                            d.st.tm.min = 0;
                            d.st.tm.sec = 0;
                            d.tz = 0;
                        }
                        DTK_EPOCH | DTK_LATE | DTK_EARLY => {
                            tmask = DTK_DATE_M | DTK_TIME_M | dtk_m(TZ);
                            d.dtype = val;
                        }
                        _ => return Err(DtErr::BadFormat),
                    },
                    MONTH => {
                        if (d.fmask & dtk_m(MONTH)) != 0
                            && !have_text_month
                            && (d.fmask & dtk_m(DAY)) == 0
                            && (1..=31).contains(&d.st.tm.mon)
                        {
                            d.st.tm.mday = d.st.tm.mon;
                            tmask = dtk_m(DAY);
                        }
                        have_text_month = true;
                        d.st.tm.mon = val;
                    }
                    DTZMOD => {
                        tmask |= dtk_m(DTZ);
                        d.st.tm.isdst = 1;
                        d.tz -= val;
                    }
                    DTZ => {
                        tmask |= dtk_m(TZ);
                        d.st.tm.isdst = 1;
                        d.tz = -val;
                    }
                    TZ => {
                        d.st.tm.isdst = 0;
                        d.tz = -val;
                    }
                    DYNTZ => {
                        tmask |= dtk_m(TZ);
                        d.abbrev_tz = valtz;
                        d.abbrev = &f.text;
                    }
                    AMPM => d.mer = val,
                    ADBC => d.bc = val == BC,
                    DOW => d.st.tm.wday = val,
                    UNITS => {
                        tmask = 0;
                        if d.ptype != 0 {
                            return Err(DtErr::BadFormat);
                        }
                        d.ptype = val;
                    }
                    ISOTIME => {
                        tmask = 0;
                        if (d.fmask & DTK_DATE_M) != DTK_DATE_M || d.ptype != 0 {
                            return Err(DtErr::BadFormat);
                        }
                        d.ptype = val;
                    }
                    UNKNOWN_FIELD => {
                        match cfg.tzdb.tzset(&f.text) {
                            Some(z) => d.named_tz = Some(z),
                            None => return Err(DtErr::BadFormat),
                        }
                        tmask = dtk_m(TZ);
                    }
                    _ => return Err(DtErr::BadFormat),
                }
            }
            _ => return Err(DtErr::BadFormat),
        }
        if tmask & d.fmask != 0 {
            return Err(DtErr::BadFormat);
        }
        d.fmask |= tmask;
    }
    if d.ptype != 0 {
        return Err(DtErr::BadFormat);
    }
    let mut tm = std::mem::take(&mut d.st.tm);
    let fmask = d.fmask;
    if d.dtype == DTK_DATE {
        validate_date(fmask, d.isjulian, d.st.is2digits, d.bc, &mut tm)?;
        d.apply_meridian(&mut tm)?;
        if (fmask & DTK_DATE_M) != DTK_DATE_M {
            // C returns 1 ("time only"), which every caller rejects.
            return Err(DtErr::BadFormat);
        }
        if let Some(z) = &d.named_tz {
            if fmask & dtk_m(DTZMOD) != 0 {
                return Err(DtErr::BadFormat);
            }
            d.tz = determine_timezone_offset(&mut tm, z);
        }
        if let Some(z) = &d.abbrev_tz {
            if fmask & dtk_m(DTZMOD) != 0 {
                return Err(DtErr::BadFormat);
            }
            d.tz = determine_timezone_abbrev_offset(&mut tm, d.abbrev, z);
        }
        if fmask & dtk_m(TZ) == 0 {
            if fmask & dtk_m(DTZMOD) != 0 {
                return Err(DtErr::BadFormat);
            }
            d.tz = determine_timezone_offset(&mut tm, &cfg.timezone);
        }
    }
    Ok(Decoded {
        dtype: d.dtype,
        tm,
        fsec: d.st.fsec,
        tz: Some(d.tz),
    })
}

/// `DecodeTimeOnly` (time, timetz input).
pub fn decode_time_only(fields: &[Field], cfg: &DateTimeConfig) -> Result<Decoded, DtErr> {
    let order = cfg.date_order;
    let mut d = Dec::new(DTK_TIME);
    let nf = fields.len();
    for (i, f) in fields.iter().enumerate() {
        let fb = f.text.as_bytes();
        let mut tmask;
        match f.ftype {
            DTK_DATE => {
                if i == 0
                    && nf >= 2
                    && (fields[nf - 1].ftype == DTK_DATE || fields[1].ftype == DTK_TIME)
                {
                    tmask = decode_date(fb, d.fmask, &mut d.st, order)?;
                } else if fb[0].is_ascii_digit() {
                    if (d.fmask & DTK_TIME_M) == DTK_TIME_M {
                        return Err(DtErr::BadFormat);
                    }
                    let Some(p) = fb.iter().position(|&c| c == b'-') else {
                        return Err(DtErr::BadFormat);
                    };
                    d.tz = decode_timezone_b(&fb[p..])?;
                    tmask = decode_number_field(&fb[..p], d.fmask | DTK_DATE_M, &mut d.st)?.0
                        | dtk_m(TZ);
                } else {
                    match cfg.tzdb.tzset(&f.text) {
                        Some(z) => d.named_tz = Some(z),
                        None => return Err(DtErr::BadTimezone(f.text.clone())),
                    }
                    tmask = dtk_m(TZ);
                }
            }
            DTK_TIME => {
                if d.ptype != 0 {
                    if d.ptype != DTK_TIME {
                        return Err(DtErr::BadFormat);
                    }
                    d.ptype = 0;
                }
                tmask = decode_time(fb, INTERVAL_FULL_RANGE, &mut d.st)?;
            }
            DTK_TZ => {
                d.tz = decode_timezone_b(fb)?;
                tmask = dtk_m(TZ);
            }
            DTK_NUMBER => {
                if d.ptype != 0 {
                    tmask = d.labelled_number(fb)?;
                } else {
                    let flen = fb.len();
                    if let Some(p) = fb.iter().position(|&c| c == b'.') {
                        if i == 0 && nf >= 2 && fields[nf - 1].ftype == DTK_DATE {
                            tmask = decode_date(fb, d.fmask, &mut d.st, order)?;
                        } else if p > 2 {
                            tmask = decode_number_field(fb, d.fmask | DTK_DATE_M, &mut d.st)?.0;
                        } else {
                            return Err(DtErr::BadFormat);
                        }
                    } else if flen > 4 {
                        tmask = decode_number_field(fb, d.fmask | DTK_DATE_M, &mut d.st)?.0;
                    } else {
                        tmask = decode_number(fb, false, d.fmask | DTK_DATE_M, &mut d.st, order)?;
                    }
                }
            }
            DTK_STRING | DTK_SPECIAL => {
                let (mut typ, mut val, valtz) = decode_timezone_abbrev(&f.text, cfg)?;
                if typ == UNKNOWN_FIELD {
                    (typ, val) = decode_special(&f.text);
                }
                if typ == IGNORE_DTF {
                    continue;
                }
                tmask = dtk_m(typ);
                match typ {
                    RESERV => match val {
                        DTK_NOW => {
                            tmask = DTK_TIME_M;
                            d.dtype = DTK_TIME;
                            let (tm, fsec, _) = current_time_usec(cfg)?;
                            d.st.tm = tm;
                            d.st.fsec = fsec;
                        }
                        DTK_ZULU => {
                            tmask = DTK_TIME_M | dtk_m(TZ);
                            d.dtype = DTK_TIME;
                            d.st.tm.hour = 0;
                            d.st.tm.min = 0;
                            d.st.tm.sec = 0;
                            d.st.tm.isdst = 0;
                        }
                        _ => return Err(DtErr::BadFormat),
                    },
                    DTZMOD => {
                        tmask |= dtk_m(DTZ);
                        d.st.tm.isdst = 1;
                        d.tz -= val;
                    }
                    DTZ => {
                        tmask |= dtk_m(TZ);
                        d.st.tm.isdst = 1;
                        d.tz = -val;
                    }
                    TZ => {
                        d.st.tm.isdst = 0;
                        d.tz = -val;
                    }
                    DYNTZ => {
                        tmask |= dtk_m(TZ);
                        d.abbrev_tz = valtz;
                        d.abbrev = &f.text;
                    }
                    AMPM => d.mer = val,
                    ADBC => d.bc = val == BC,
                    UNITS | ISOTIME => {
                        tmask = 0;
                        if d.ptype != 0 {
                            return Err(DtErr::BadFormat);
                        }
                        d.ptype = val;
                    }
                    UNKNOWN_FIELD => {
                        match cfg.tzdb.tzset(&f.text) {
                            Some(z) => d.named_tz = Some(z),
                            None => return Err(DtErr::BadFormat),
                        }
                        tmask = dtk_m(TZ);
                    }
                    _ => return Err(DtErr::BadFormat),
                }
            }
            _ => return Err(DtErr::BadFormat),
        }
        if tmask & d.fmask != 0 {
            return Err(DtErr::BadFormat);
        }
        d.fmask |= tmask;
    }
    if d.ptype != 0 {
        return Err(DtErr::BadFormat);
    }
    let fmask = d.fmask;
    let mut tm = std::mem::take(&mut d.st.tm);
    validate_date(fmask, d.isjulian, d.st.is2digits, d.bc, &mut tm)?;
    d.apply_meridian(&mut tm)?;
    if time_overflows(tm.hour, tm.min, tm.sec, d.st.fsec) {
        return Err(DtErr::FieldOverflow);
    }
    if (fmask & DTK_TIME_M) != DTK_TIME_M {
        return Err(DtErr::BadFormat);
    }
    if let Some(z) = &d.named_tz {
        if fmask & dtk_m(DTZMOD) != 0 {
            return Err(DtErr::BadFormat);
        }
        if let Some(gmtoff) = z.fixed_offset() {
            d.tz = -(gmtoff as i32);
        } else {
            if (fmask & DTK_DATE_M) != DTK_DATE_M {
                return Err(DtErr::BadFormat);
            }
            d.tz = determine_timezone_offset(&mut tm, z);
        }
    }
    // The date to resolve a zone's offset at: the input's, else today.
    let probe = |tm: &Tm| -> Result<Tm, DtErr> {
        let mut tmp = if (fmask & DTK_DATE_M) == 0 {
            current_time_usec(cfg)?.0
        } else if (fmask & DTK_DATE_M) != DTK_DATE_M {
            return Err(DtErr::BadFormat);
        } else {
            Tm {
                year: tm.year,
                mon: tm.mon,
                mday: tm.mday,
                ..Tm::default()
            }
        };
        tmp.hour = tm.hour;
        tmp.min = tm.min;
        tmp.sec = tm.sec;
        Ok(tmp)
    };
    if let Some(z) = &d.abbrev_tz {
        if fmask & dtk_m(DTZMOD) != 0 {
            return Err(DtErr::BadFormat);
        }
        let mut tmp = probe(&tm)?;
        d.tz = determine_timezone_abbrev_offset(&mut tmp, d.abbrev, z);
        tm.isdst = tmp.isdst;
    }
    if fmask & dtk_m(TZ) == 0 {
        if fmask & dtk_m(DTZMOD) != 0 {
            return Err(DtErr::BadFormat);
        }
        let mut tmp = probe(&tm)?;
        d.tz = determine_timezone_offset(&mut tmp, &cfg.timezone);
        tm.isdst = tmp.isdst;
    }
    Ok(Decoded {
        dtype: d.dtype,
        tm,
        fsec: d.st.fsec,
        tz: Some(d.tz),
    })
}

/// `INTERVAL_MASK(b)` (utils/timestamp.h): typmod range bits use the
/// field type codes (`YEAR`, `MONTH`, ...).
pub const fn interval_mask(b: i32) -> i32 {
    1 << b
}
const INTERVAL_MASK_MINUTE: i32 = interval_mask(MINUTE);
const INTERVAL_MASK_SECOND: i32 = interval_mask(SECOND);

// ---- time zone offsets ----

/// `DetermineTimeZoneOffsetInternal`: (offset seconds west, imputed UTC
/// Unix time); sets `tm.isdst`.
fn determine_timezone_offset_internal(tm: &mut Tm, tz: &Tz) -> (i32, i64) {
    let overflow = |tm: &mut Tm| {
        tm.isdst = 0;
        (0, 0)
    };
    if !is_valid_julian(tm.year, tm.mon, tm.mday) {
        return overflow(tm);
    }
    let date = date2j(tm.year, tm.mon, tm.mday) - UNIX_EPOCH_JDATE;
    let day = date as i64 * SECS_PER_DAY;
    let sec = tm.sec as i64 + (tm.min as i64 + tm.hour as i64 * MINS_PER_HOUR) * SECS_PER_MINUTE;
    let mytime = day + sec;
    let prevtime = mytime - SECS_PER_DAY;
    match tz.next_dst_boundary(prevtime) {
        tz::DstBoundary::None { gmtoff, isdst } => {
            tm.isdst = isdst as i32;
            (-(gmtoff as i32), mytime - gmtoff)
        }
        tz::DstBoundary::Next {
            before_gmtoff,
            before_isdst,
            boundary,
            after_gmtoff,
            after_isdst,
        } => {
            let beforetime = mytime - before_gmtoff;
            let aftertime = mytime - after_gmtoff;
            let before = |tm: &mut Tm| {
                tm.isdst = before_isdst as i32;
                (-(before_gmtoff as i32), beforetime)
            };
            let after = |tm: &mut Tm| {
                tm.isdst = after_isdst as i32;
                (-(after_gmtoff as i32), aftertime)
            };
            if beforetime < boundary && aftertime < boundary {
                return before(tm);
            }
            if beforetime > boundary && aftertime >= boundary {
                return after(tm);
            }
            // Ambiguous or invalid local time: prefer "before" on a
            // spring-forward gap, "after" on a fall-back overlap.
            if beforetime > aftertime {
                before(tm)
            } else {
                after(tm)
            }
        }
    }
}

/// `DetermineTimeZoneOffset`: the offset (seconds west) of local time `tm`
/// in `tz`; sets `tm.isdst`. Out-of-range dates get 0 (UTC).
pub fn determine_timezone_offset(tm: &mut Tm, tz: &Tz) -> i32 {
    determine_timezone_offset_internal(tm, tz).0
}

/// `DetermineTimeZoneAbbrevOffset`: the offset of dynamic abbreviation
/// `abbr` (any case) at local time `tm` in `tz`; sets `tm.isdst`.
pub fn determine_timezone_abbrev_offset(tm: &mut Tm, abbr: &str, tz: &Tz) -> i32 {
    let (zone_offset, t) = determine_timezone_offset_internal(tm, tz);
    match tz.interpret_abbrev(&abbr.to_ascii_uppercase(), t) {
        Some((gmtoff, isdst)) => {
            tm.isdst = isdst as i32;
            -(gmtoff as i32)
        }
        None => zone_offset,
    }
}

/// `timestamptz_to_time_t`.
pub fn timestamptz_to_time_t(t: TimestampTz) -> i64 {
    t / USECS_PER_SEC + (POSTGRES_EPOCH_JDATE - UNIX_EPOCH_JDATE) as i64 * SECS_PER_DAY
}

/// `DetermineTimeZoneAbbrevOffsetTS`: (offset seconds west, isdst) of
/// dynamic abbreviation `abbr` at UTC time `ts`.
pub fn determine_timezone_abbrev_offset_ts(
    ts: TimestampTz,
    abbr: &str,
    tz: &Tz,
) -> errors::Result<(i32, bool)> {
    let t = timestamptz_to_time_t(ts);
    if let Some((gmtoff, isdst)) = tz.interpret_abbrev(&abbr.to_ascii_uppercase(), t) {
        return Ok((-(gmtoff as i32), isdst));
    }
    let (mut tm, _, _) = timestamp2tm(ts, Some(tz)).map_err(|_| {
        error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "timestamp out of range"
        )
    })?;
    let off = determine_timezone_offset(&mut tm, tz);
    Ok((off, tm.isdst > 0))
}

/// `GetCurrentTimeUsec`: the transaction start in the session zone:
/// (tm, fsec, tz seconds west).
pub fn get_current_time_usec(cfg: &DateTimeConfig) -> errors::Result<(Tm, Fsec, i32)> {
    timestamp2tm(cfg.xact_start, Some(&cfg.timezone)).map_err(|_| {
        error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "timestamp out of range"
        )
    })
}

/// What `DecodeTimezoneName` found.
#[derive(Clone, Debug)]
pub enum TzName {
    /// `TZNAME_FIXED_OFFSET`: seconds **east** (ISO sign), like C's
    /// `*offset`.
    Fixed(i32),
    /// `TZNAME_DYNTZ`: an abbreviation whose meaning comes from this zone
    /// (resolve with `determine_timezone_abbrev_offset*` and the name).
    Dynamic(Arc<Tz>),
    /// `TZNAME_ZONE`: a full zone name.
    Zone(Arc<Tz>),
}

/// `downcase_truncate_identifier` (no warning): ASCII lower-case, cut to
/// NAMEDATALEN-1 bytes on a character boundary.
fn downcase_truncate(s: &str) -> String {
    let mut out = s.to_ascii_lowercase();
    if out.len() > 63 {
        let mut n = 63;
        while !out.is_char_boundary(n) {
            n -= 1;
        }
        out.truncate(n);
    }
    out
}

/// `DecodeTimezoneName` (`timezone(text, ...)`, `AT TIME ZONE`): an
/// abbreviation or a zone name. Errors are the SQL errors stock raises.
pub fn decode_timezone_name(name: &str, cfg: &DateTimeConfig) -> errors::Result<TzName> {
    let low = downcase_truncate(name);
    let (typ, offset, tz) =
        decode_timezone_abbrev(&low, cfg).map_err(|e| date_time_parse_error(&e, "", ""))?;
    match typ {
        TZ | DTZ => Ok(TzName::Fixed(offset)),
        DYNTZ => Ok(TzName::Dynamic(tz.expect("DYNTZ has a zone"))),
        _ => match cfg.tzdb.tzset(name) {
            Some(z) => Ok(TzName::Zone(z)),
            None => Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "time zone \"%s\" not recognized", name
            )),
        },
    }
}

/// `DecodeTimezoneNameToTz`: always a zone (fixed abbreviations become a
/// fixed-offset zone).
pub fn decode_timezone_name_to_tz(name: &str, cfg: &DateTimeConfig) -> errors::Result<Arc<Tz>> {
    match decode_timezone_name(name, cfg)? {
        TzName::Fixed(off) => cfg.tzdb.tzset_offset(-(off as i64)).ok_or_else(|| {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "time zone \"%s\" not recognized", name
            )
        }),
        TzName::Dynamic(z) | TzName::Zone(z) => Ok(z),
    }
}

// ---- intervals ----

fn adjust_fract_microseconds(frac: f64, scale: i64, itm: &mut ItmIn) -> bool {
    if frac == 0.0 {
        return true;
    }
    let frac = frac * scale as f64;
    let mut usec = frac as i64;
    let rem = frac - usec as f64;
    if rem > 0.5 {
        usec += 1;
    } else if rem < -0.5 {
        usec -= 1;
    }
    match itm.usec.checked_add(usec) {
        Some(v) => {
            itm.usec = v;
            true
        }
        None => false,
    }
}

fn adjust_fract_days(frac: f64, scale: i32, itm: &mut ItmIn) -> bool {
    if frac == 0.0 {
        return true;
    }
    let frac = frac * scale as f64;
    let extra_days = frac as i32;
    match itm.mday.checked_add(extra_days) {
        Some(v) => itm.mday = v,
        None => return false,
    }
    adjust_fract_microseconds(frac - extra_days as f64, USECS_PER_DAY, itm)
}

fn adjust_fract_years(frac: f64, scale: i32, itm: &mut ItmIn) -> bool {
    let extra_months = (frac * scale as f64 * MONTHS_PER_YEAR as f64).round_ties_even() as i32;
    match itm.mon.checked_add(extra_months) {
        Some(v) => {
            itm.mon = v;
            true
        }
        None => false,
    }
}

fn adjust_microseconds(val: i64, fval: f64, scale: i64, itm: &mut ItmIn) -> bool {
    match mul_add(itm.usec, val, scale) {
        Some(v) => itm.usec = v,
        None => return false,
    }
    adjust_fract_microseconds(fval, scale, itm)
}

fn adjust_days(val: i64, scale: i32, itm: &mut ItmIn) -> bool {
    let Ok(v) = i32::try_from(val) else {
        return false;
    };
    match v.checked_mul(scale).and_then(|d| itm.mday.checked_add(d)) {
        Some(d) => {
            itm.mday = d;
            true
        }
        None => false,
    }
}

fn adjust_months(val: i64, itm: &mut ItmIn) -> bool {
    let Ok(v) = i32::try_from(val) else {
        return false;
    };
    match itm.mon.checked_add(v) {
        Some(m) => {
            itm.mon = m;
            true
        }
        None => false,
    }
}

fn adjust_years(val: i64, scale: i32, itm: &mut ItmIn) -> bool {
    let Ok(v) = i32::try_from(val) else {
        return false;
    };
    match v.checked_mul(scale).and_then(|y| itm.year.checked_add(y)) {
        Some(y) => {
            itm.year = y;
            true
        }
        None => false,
    }
}

/// `DecodeInterval`: `range` is the typmod's range mask (or
/// `INTERVAL_FULL_RANGE`). Returns (dtype, itm_in); dtype is `DTK_DELTA` or
/// `DTK_LATE`/`DTK_EARLY`.
pub fn decode_interval(
    fields: &[Field],
    range: i32,
    cfg: &DateTimeConfig,
) -> Result<(i32, ItmIn), DtErr> {
    let nf = fields.len();
    let mut itm = ItmIn::default();
    let mut dtype = DTK_DELTA;
    let mut typ = IGNORE_DTF;
    let mut fmask = 0;
    let mut is_before = false;
    let mut parsing_unit_val = false;
    let mut force_negative = false;
    if cfg.interval_style == IntervalStyle::SqlStandard && nf > 0 && fields[0].text.starts_with('-')
    {
        force_negative = !fields[1..].iter().any(|f| f.text.starts_with(['-', '+']));
    }
    let ovf = |ok: bool| {
        if ok {
            Ok(())
        } else {
            Err(DtErr::FieldOverflow)
        }
    };
    for i in (0..nf).rev() {
        let f = &fields[i];
        let fb = f.text.as_bytes();
        let mut tmask;
        let mut numeric = false;
        match f.ftype {
            DTK_TIME => {
                tmask = decode_time_for_interval(fb, range, &mut itm)?;
                if force_negative && itm.usec > 0 {
                    itm.usec = -itm.usec;
                }
                typ = DTK_DAY;
                parsing_unit_val = false;
            }
            DTK_TZ => {
                let mut handled = false;
                tmask = 0;
                if fb[1..].contains(&b':')
                    && let Ok(t) = decode_time_for_interval(&fb[1..], range, &mut itm)
                {
                    tmask = t;
                    if fb[0] == b'-' {
                        if itm.usec == i64::MIN {
                            return Err(DtErr::FieldOverflow);
                        }
                        itm.usec = -itm.usec;
                    }
                    if force_negative && itm.usec > 0 {
                        itm.usec = -itm.usec;
                    }
                    typ = DTK_DAY;
                    parsing_unit_val = false;
                    handled = true;
                }
                numeric = !handled;
            }
            DTK_DATE | DTK_NUMBER => {
                tmask = 0;
                numeric = true;
            }
            DTK_STRING | DTK_SPECIAL => {
                if parsing_unit_val {
                    return Err(DtErr::BadFormat);
                }
                let (mut t, mut uval) = decode_units(&f.text);
                if t == UNKNOWN_FIELD {
                    (t, uval) = decode_special(&f.text);
                }
                if t == IGNORE_DTF {
                    continue;
                }
                tmask = 0;
                match t {
                    UNITS => {
                        typ = uval;
                        parsing_unit_val = true;
                    }
                    AGO => {
                        if i != nf - 1 {
                            return Err(DtErr::BadFormat);
                        }
                        is_before = true;
                        typ = uval;
                    }
                    RESERV => {
                        tmask = DTK_DATE_M | DTK_TIME_M;
                        if uval != DTK_LATE && uval != DTK_EARLY {
                            return Err(DtErr::BadFormat);
                        }
                        if i != nf - 1 {
                            return Err(DtErr::BadFormat);
                        }
                        dtype = uval;
                    }
                    _ => return Err(DtErr::BadFormat),
                }
            }
            _ => return Err(DtErr::BadFormat),
        }
        if numeric {
            if typ == IGNORE_DTF {
                let m = interval_mask;
                typ = match range {
                    r if r == m(YEAR) => DTK_YEAR,
                    r if r == m(MONTH) || r == m(YEAR) | m(MONTH) => DTK_MONTH,
                    r if r == m(DAY) => DTK_DAY,
                    r if r == m(HOUR) || r == m(DAY) | m(HOUR) => DTK_HOUR,
                    r if r == m(MINUTE)
                        || r == m(HOUR) | m(MINUTE)
                        || r == m(DAY) | m(HOUR) | m(MINUTE) =>
                    {
                        DTK_MINUTE
                    }
                    _ => DTK_SECOND,
                };
            }
            let (mut val, n, e) = strtol(fb);
            if e {
                return Err(DtErr::FieldOverflow);
            }
            let cp = &fb[n..];
            let mut fval;
            match cp.first() {
                Some(b'-') => {
                    let (mut val2, n2, e2) = strtoint(&cp[1..]);
                    if e2 || !(0..MONTHS_PER_YEAR).contains(&val2) {
                        return Err(DtErr::FieldOverflow);
                    }
                    if 1 + n2 != cp.len() {
                        return Err(DtErr::BadFormat);
                    }
                    typ = DTK_MONTH;
                    if fb[0] == b'-' {
                        val2 = -val2;
                    }
                    val = val
                        .checked_mul(MONTHS_PER_YEAR as i64)
                        .and_then(|v| v.checked_add(val2 as i64))
                        .ok_or(DtErr::FieldOverflow)?;
                    fval = 0.0;
                }
                Some(b'.') => {
                    fval = parse_fraction(cp)?;
                    if fb[0] == b'-' {
                        fval = -fval;
                    }
                }
                None => fval = 0.0,
                _ => return Err(DtErr::BadFormat),
            }
            if force_negative {
                if val > 0 {
                    val = -val;
                }
                if fval > 0.0 {
                    fval = -fval;
                }
            }
            match typ {
                DTK_MICROSEC => {
                    ovf(adjust_microseconds(val, fval, 1, &mut itm))?;
                    tmask = dtk_m(MICROSECOND);
                }
                DTK_MILLISEC => {
                    ovf(adjust_microseconds(val, fval, 1000, &mut itm))?;
                    tmask = dtk_m(MILLISECOND);
                }
                DTK_SECOND => {
                    ovf(adjust_microseconds(val, fval, USECS_PER_SEC, &mut itm))?;
                    tmask = if fval == 0.0 {
                        dtk_m(SECOND)
                    } else {
                        DTK_ALL_SECS_M
                    };
                }
                DTK_MINUTE => {
                    ovf(adjust_microseconds(val, fval, USECS_PER_MINUTE, &mut itm))?;
                    tmask = dtk_m(MINUTE);
                }
                DTK_HOUR => {
                    ovf(adjust_microseconds(val, fval, USECS_PER_HOUR, &mut itm))?;
                    tmask = dtk_m(HOUR);
                    typ = DTK_DAY;
                }
                DTK_DAY => {
                    ovf(adjust_days(val, 1, &mut itm)
                        && adjust_fract_microseconds(fval, USECS_PER_DAY, &mut itm))?;
                    tmask = dtk_m(DAY);
                }
                DTK_WEEK => {
                    ovf(adjust_days(val, 7, &mut itm) && adjust_fract_days(fval, 7, &mut itm))?;
                    tmask = dtk_m(WEEK);
                }
                DTK_MONTH => {
                    ovf(adjust_months(val, &mut itm)
                        && adjust_fract_days(fval, DAYS_PER_MONTH, &mut itm))?;
                    tmask = dtk_m(MONTH);
                }
                DTK_YEAR => {
                    ovf(adjust_years(val, 1, &mut itm) && adjust_fract_years(fval, 1, &mut itm))?;
                    tmask = dtk_m(YEAR);
                }
                DTK_DECADE => {
                    ovf(adjust_years(val, 10, &mut itm) && adjust_fract_years(fval, 10, &mut itm))?;
                    tmask = dtk_m(DECADE);
                }
                DTK_CENTURY => {
                    ovf(
                        adjust_years(val, 100, &mut itm) && adjust_fract_years(fval, 100, &mut itm)
                    )?;
                    tmask = dtk_m(CENTURY);
                }
                DTK_MILLENNIUM => {
                    ovf(adjust_years(val, 1000, &mut itm)
                        && adjust_fract_years(fval, 1000, &mut itm))?;
                    tmask = dtk_m(MILLENNIUM);
                }
                _ => return Err(DtErr::BadFormat),
            }
            parsing_unit_val = false;
        }
        if tmask & fmask != 0 {
            return Err(DtErr::BadFormat);
        }
        fmask |= tmask;
    }
    if fmask == 0 || parsing_unit_val {
        return Err(DtErr::BadFormat);
    }
    if is_before {
        if itm.usec == i64::MIN
            || itm.mday == i32::MIN
            || itm.mon == i32::MIN
            || itm.year == i32::MIN
        {
            return Err(DtErr::FieldOverflow);
        }
        itm.usec = -itm.usec;
        itm.mday = -itm.mday;
        itm.mon = -itm.mon;
        itm.year = -itm.year;
    }
    Ok((dtype, itm))
}

/// `ParseISO8601Number`: (int part, fraction, bytes consumed).
fn parse_iso8601_number(s: &[u8]) -> Result<(i64, f64, usize), DtErr> {
    if !s
        .first()
        .is_some_and(|c| c.is_ascii_digit() || *c == b'-' || *c == b'.')
    {
        return Err(DtErr::BadFormat);
    }
    let (val, n, e) = strtod(s);
    if n == 0 || e {
        return Err(DtErr::BadFormat);
    }
    if val.is_nan() || !(-1.0e15..=1.0e15).contains(&val) {
        return Err(DtErr::FieldOverflow);
    }
    let ipart = if val >= 0.0 {
        val.floor() as i64
    } else {
        -((-val).floor() as i64)
    };
    Ok((ipart, val - ipart as f64, n))
}

/// `ISO8601IntegerWidth`.
fn iso8601_integer_width(s: &[u8]) -> usize {
    let s = s.strip_prefix(b"-").unwrap_or(s);
    s.iter().take_while(|c| c.is_ascii_digit()).count()
}

/// `DecodeISO8601Interval`.
pub fn decode_iso8601_interval(s: &str) -> Result<(i32, ItmIn), DtErr> {
    let b = s.as_bytes();
    let mut itm = ItmIn::default();
    if b.len() < 2 || b[0] != b'P' {
        return Err(DtErr::BadFormat);
    }
    let ovf = |ok: bool| {
        if ok {
            Ok(())
        } else {
            Err(DtErr::FieldOverflow)
        }
    };
    let done = |itm: ItmIn| Ok((DTK_DELTA, itm));
    let mut datepart = true;
    let mut havefield = false;
    let mut p = 1;
    let at = |p: usize| b.get(p).copied().unwrap_or(0);
    while p < b.len() {
        if b[p] == b'T' {
            datepart = false;
            havefield = false;
            p += 1;
            continue;
        }
        let fieldstart = p;
        let (mut val, mut fval, n) = parse_iso8601_number(&b[p..])?;
        p += n;
        let unit = at(p);
        p += 1;
        if datepart {
            match unit {
                b'Y' => {
                    ovf(adjust_years(val, 1, &mut itm) && adjust_fract_years(fval, 1, &mut itm))?
                }
                b'M' => ovf(adjust_months(val, &mut itm)
                    && adjust_fract_days(fval, DAYS_PER_MONTH, &mut itm))?,
                b'W' => ovf(adjust_days(val, 7, &mut itm) && adjust_fract_days(fval, 7, &mut itm))?,
                b'D' => ovf(adjust_days(val, 1, &mut itm)
                    && adjust_fract_microseconds(fval, USECS_PER_DAY, &mut itm))?,
                b'T' | 0 | b'-' => {
                    if unit != b'-' && iso8601_integer_width(&b[fieldstart..]) == 8 && !havefield {
                        ovf(adjust_years(val / 10000, 1, &mut itm)
                            && adjust_months((val / 100) % 100, &mut itm)
                            && adjust_days(val % 100, 1, &mut itm)
                            && adjust_fract_microseconds(fval, USECS_PER_DAY, &mut itm))?;
                        if unit == 0 {
                            return done(itm);
                        }
                        datepart = false;
                        havefield = false;
                        continue;
                    }
                    // extended alternative format
                    if havefield {
                        return Err(DtErr::BadFormat);
                    }
                    ovf(adjust_years(val, 1, &mut itm) && adjust_fract_years(fval, 1, &mut itm))?;
                    if unit == 0 {
                        return done(itm);
                    }
                    if unit == b'T' {
                        datepart = false;
                        havefield = false;
                        continue;
                    }
                    let n;
                    (val, fval, n) = parse_iso8601_number(&b[p..])?;
                    p += n;
                    ovf(adjust_months(val, &mut itm)
                        && adjust_fract_days(fval, DAYS_PER_MONTH, &mut itm))?;
                    if at(p) == 0 {
                        return done(itm);
                    }
                    if at(p) == b'T' {
                        datepart = false;
                        havefield = false;
                        continue;
                    }
                    if at(p) != b'-' {
                        return Err(DtErr::BadFormat);
                    }
                    p += 1;
                    let n;
                    (val, fval, n) = parse_iso8601_number(&b[p..])?;
                    p += n;
                    ovf(adjust_days(val, 1, &mut itm)
                        && adjust_fract_microseconds(fval, USECS_PER_DAY, &mut itm))?;
                    if at(p) == 0 {
                        return done(itm);
                    }
                    if at(p) == b'T' {
                        datepart = false;
                        havefield = false;
                        continue;
                    }
                    return Err(DtErr::BadFormat);
                }
                _ => return Err(DtErr::BadFormat),
            }
        } else {
            match unit {
                b'H' => ovf(adjust_microseconds(val, fval, USECS_PER_HOUR, &mut itm))?,
                b'M' => ovf(adjust_microseconds(val, fval, USECS_PER_MINUTE, &mut itm))?,
                b'S' => ovf(adjust_microseconds(val, fval, USECS_PER_SEC, &mut itm))?,
                0 | b':' => {
                    if unit == 0 && iso8601_integer_width(&b[fieldstart..]) == 6 && !havefield {
                        ovf(
                            adjust_microseconds(val / 10000, 0.0, USECS_PER_HOUR, &mut itm)
                                && adjust_microseconds(
                                    (val / 100) % 100,
                                    0.0,
                                    USECS_PER_MINUTE,
                                    &mut itm,
                                )
                                && adjust_microseconds(val % 100, 0.0, USECS_PER_SEC, &mut itm)
                                && adjust_fract_microseconds(fval, 1, &mut itm),
                        )?;
                        return done(itm);
                    }
                    if havefield {
                        return Err(DtErr::BadFormat);
                    }
                    ovf(adjust_microseconds(val, fval, USECS_PER_HOUR, &mut itm))?;
                    if unit == 0 {
                        return done(itm);
                    }
                    let n;
                    (val, fval, n) = parse_iso8601_number(&b[p..])?;
                    p += n;
                    ovf(adjust_microseconds(val, fval, USECS_PER_MINUTE, &mut itm))?;
                    if at(p) == 0 {
                        return done(itm);
                    }
                    if at(p) != b':' {
                        return Err(DtErr::BadFormat);
                    }
                    p += 1;
                    let n;
                    (val, fval, n) = parse_iso8601_number(&b[p..])?;
                    p += n;
                    ovf(adjust_microseconds(val, fval, USECS_PER_SEC, &mut itm))?;
                    if at(p) == 0 {
                        return done(itm);
                    }
                    return Err(DtErr::BadFormat);
                }
                _ => return Err(DtErr::BadFormat),
            }
        }
        havefield = true;
    }
    done(itm)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(s: &str) -> Vec<(String, i32)> {
        parse_date_time(s, MAXDATELEN + 1)
            .unwrap()
            .into_iter()
            .map(|f| (f.text, f.ftype))
            .collect()
    }

    #[test]
    fn tables_sorted() {
        for t in [DATETKTBL, DELTATKTBL] {
            for w in t.windows(2) {
                assert!(w[0].0 < w[1].0, "{} !< {}", w[0].0, w[1].0);
            }
        }
    }

    #[test]
    fn parse_fields() {
        assert_eq!(
            fields("1997-02-10 17:32:01-08"),
            vec![
                ("1997-02-10".into(), DTK_DATE),
                ("17:32:01".into(), DTK_TIME),
                ("-08".into(), DTK_TZ)
            ]
        );
        assert_eq!(
            fields("Feb 10 America/New_York"),
            vec![
                ("feb".into(), DTK_STRING),
                ("10".into(), DTK_NUMBER),
                ("america/new_york".into(), DTK_DATE)
            ]
        );
        assert_eq!(strtol(b"  -12x"), (-12, 5, false));
        assert_eq!(strtol(b"x"), (0, 0, false));
        assert!(strtoint(b"99999999999").2);
        assert_eq!(strtod(b"1.5e3x"), (1500.0, 5, false));
        assert_eq!(strtod(b".5"), (0.5, 2, false));
        assert_eq!(strtod(b"5."), (5.0, 2, false));
        assert_eq!(strtod(b"-.e"), (0.0, 0, false));
    }

    #[test]
    fn decode_basics() {
        let cfg = DateTimeConfig::default();
        let d = decode_date_time(
            &parse_date_time("1997-02-10 17:32:01.5", 153).unwrap(),
            &cfg,
        )
        .unwrap();
        assert_eq!(
            (
                d.tm.year, d.tm.mon, d.tm.mday, d.tm.hour, d.tm.min, d.tm.sec, d.fsec
            ),
            (1997, 2, 10, 17, 32, 1, 500000)
        );
        assert_eq!(d.tz, Some(0));
        let d = decode_date_time(
            &parse_date_time("Feb 10 1997 5:00 pm -08", 153).unwrap(),
            &cfg,
        )
        .unwrap();
        assert_eq!((d.tm.hour, d.tz), (17, Some(8 * 3600)));
        let e = decode_date_time(&parse_date_time("1997-13-01", 153).unwrap(), &cfg).unwrap_err();
        assert_eq!(e, DtErr::MdFieldOverflow);
        let (_, itm) = decode_interval(
            &parse_date_time("1 day 2 hours ago", 256).unwrap(),
            INTERVAL_FULL_RANGE,
            &cfg,
        )
        .unwrap();
        assert_eq!((itm.mday, itm.usec), (-1, -2 * USECS_PER_HOUR));
        let (_, itm) = decode_iso8601_interval("P1Y2M3DT4H5M6.5S").unwrap();
        assert_eq!((itm.year, itm.mon, itm.mday), (1, 2, 3));
        assert_eq!(itm.usec, ((4 * 60 + 5) * 60 + 6) * USECS_PER_SEC + 500000);
    }
}
