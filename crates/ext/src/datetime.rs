//! Date/time values (btree_gin, btree_gist): their limits and the
//! cross-type conversions the btree opclasses need, upstream's
//! (`utils/adt/date.c`, `timestamp.c`). `date` is days since 2000-01-01
//! (i32), `time`/`timestamp`/`timestamptz` microseconds (i64).

use crate::{Result, host};
use std::cmp::Ordering;
use types::datetime as dt;
use types::datetime::timestamp as ts;

/// The session's date/time settings (TimeZone, DateStyle, ...).
#[derive(Clone, Debug, Default)]
pub struct Config(pub(crate) types::DateTimeConfig);

pub const USECS_PER_HOUR: i64 = dt::USECS_PER_HOUR;
/// `-infinity` timestamp.
pub const DT_NOBEGIN: i64 = dt::DT_NOBEGIN;
/// `-infinity` date.
pub const DATEVAL_NOBEGIN: i32 = dt::DATEVAL_NOBEGIN;
/// The first timestamp past the valid range.
pub const END_TIMESTAMP: i64 = dt::END_TIMESTAMP;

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
    pub fn to_bytes(&self) -> [u8; 16] {
        host_iv(*self).to_bytes()
    }
    pub fn from_bytes(b: &[u8]) -> Interval {
        iv(dt::Interval::from_bytes(b))
    }
}

fn iv(i: dt::Interval) -> Interval {
    Interval {
        time: i.time,
        day: i.day,
        month: i.month,
    }
}

fn host_iv(i: Interval) -> dt::Interval {
    dt::Interval {
        time: i.time,
        day: i.day,
        month: i.month,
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
        let t = dt::TimeTz {
            time: self.time,
            zone: self.zone,
        };
        t.to_bytes()
    }
    pub fn from_bytes(b: &[u8]) -> TimeTz {
        let t = dt::TimeTz::from_bytes(b);
        TimeTz {
            time: t.time,
            zone: t.zone,
        }
    }
}

/// `TIMESTAMP_NOT_FINITE`.
pub fn timestamp_not_finite(t: i64) -> bool {
    dt::timestamp_not_finite(t)
}
/// `interval_cmp_internal`.
pub fn interval_cmp(a: Interval, b: Interval) -> Ordering {
    ts::interval_cmp(host_iv(a), host_iv(b))
}
/// `interval_mi`.
pub fn interval_mi(a: Interval, b: Interval) -> Result<Interval> {
    host::result(ts::interval_mi(host_iv(a), host_iv(b))).map(iv)
}
/// `interval_um`.
pub fn interval_um(a: Interval) -> Result<Interval> {
    host::result(ts::interval_um(host_iv(a))).map(iv)
}
/// `timestamp_mi`.
pub fn timestamp_mi(a: i64, b: i64) -> Result<Interval> {
    host::result(ts::timestamp_mi(a, b)).map(iv)
}
/// `time_mi_time`.
pub fn time_mi_time(a: i64, b: i64) -> Interval {
    iv(dt::date::time_mi_time(a, b))
}
/// `date_mi`: days between.
pub fn date_mi(a: i32, b: i32) -> Result<i32> {
    host::result(dt::date::date_mi(a, b))
}

// The `_safe` conversions: `Err(saturated)` when out of range.

/// `date2timestamp_safe`.
pub fn date2timestamp_safe(d: i32) -> Result<i64, i64> {
    dt::date::date2timestamp_safe(d)
}
/// `date2timestamptz_safe` in the session's zone.
pub fn date2timestamptz_safe(d: i32, c: &Config) -> Result<i64, i64> {
    dt::date::date2timestamptz_safe(d, &c.0)
}
/// `timestamp2timestamptz_safe` in the session's zone.
pub fn timestamp2timestamptz_safe(t: i64, c: &Config) -> Result<i64, i64> {
    ts::timestamp2timestamptz_opt(t, &c.0.timezone)
}
/// `timestamptz2timestamp_safe` in the session's zone.
pub fn timestamptz2timestamp_safe(t: i64, c: &Config) -> Result<i64, i64> {
    ts::timestamptz2timestamp_opt(t, &c.0.timezone)
}
/// `timestamp_date`.
pub fn timestamp_date(t: i64) -> Result<i32> {
    host::result(dt::date::timestamp_date(t))
}
/// `timestamptz_date` in the session's zone.
pub fn timestamptz_date(t: i64, c: &Config) -> Result<i32> {
    host::result(dt::date::timestamptz_date(t, &c.0))
}
/// `timestamp_cmp_timestamptz_internal` in the session's zone.
pub fn timestamp_cmp_timestamptz(t: i64, tz: i64, c: &Config) -> Ordering {
    ts::timestamp_cmp_timestamptz_internal(t, tz, &c.0)
}
