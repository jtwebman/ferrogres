//! Time zones: the compiled IANA tzfiles stock reads from
//! `share/postgresql/timezone`, POSIX TZ strings, and `pg_localtime` /
//! `pg_next_dst_boundary` / abbreviation lookups. Matches
//! `src/timezone/localtime.c` and `src/timezone/pgtz.c`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::Tm;

// private.h / tzfile.h
const TZ_MAX_TIMES: usize = 2000;
const TZ_MAX_TYPES: usize = 256;
const TZ_MAX_CHARS: usize = 50;
const TZ_MAX_LEAPS: usize = 50;
const TZ_STRLEN_MAX: usize = 255;
const SECSPERMIN: i64 = 60;
const MINSPERHOUR: i64 = 60;
const HOURSPERDAY: i64 = 24;
const DAYSPERWEEK: i64 = 7;
const DAYSPERNYEAR: i64 = 365;
const DAYSPERLYEAR: i64 = 366;
const SECSPERHOUR: i64 = SECSPERMIN * MINSPERHOUR;
const SECSPERDAY: i64 = SECSPERHOUR * HOURSPERDAY;
const MONSPERYEAR: i64 = 12;
const TM_YEAR_BASE: i32 = 1900;
const EPOCH_YEAR: i32 = 1970;
const EPOCH_WDAY: i32 = 4; // Thursday
const YEARSPERREPEAT: i64 = 400;
const AVGSECSPERYEAR: i64 = 31556952;
const SECSPERREPEAT: i64 = YEARSPERREPEAT * AVGSECSPERYEAR;
/// Default DST rules for a POSIX spec without rules (US rules).
const TZDEFRULESTRING: &[u8] = b",M3.2.0,M11.1.0";

const MON_LENGTHS: [[i64; 12]; 2] = [
    [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31],
    [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31],
];
const YEAR_LENGTHS: [i64; 2] = [DAYSPERNYEAR, DAYSPERLYEAR];

fn isleap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

/// `struct ttinfo`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TtInfo {
    utoff: i64,
    isdst: bool,
    desigidx: usize,
    ttisstd: bool,
    ttisut: bool,
}

impl TtInfo {
    fn new(utoff: i64, isdst: bool, desigidx: usize) -> TtInfo {
        TtInfo {
            utoff,
            isdst,
            desigidx,
            ..TtInfo::default()
        }
    }
}

/// `struct lsinfo`.
#[derive(Clone, Copy, Debug)]
struct LsInfo {
    trans: i64,
    corr: i64,
}

/// `struct state`.
#[derive(Clone, Debug, Default)]
struct State {
    goback: bool,
    goahead: bool,
    ats: Vec<i64>,
    types: Vec<u8>,
    ttis: Vec<TtInfo>,
    /// NUL-separated abbreviations (`chars[0..charcnt]`).
    chars: Vec<u8>,
    lsis: Vec<LsInfo>,
    defaulttype: usize,
}

impl State {
    /// The NUL-terminated string at `chars[i..]`.
    fn cstr(&self, i: usize) -> &[u8] {
        let s = self.chars.get(i..).unwrap_or(&[]);
        &s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())]
    }

    fn abbr(&self, tt: &TtInfo) -> String {
        String::from_utf8_lossy(self.cstr(tt.desigidx)).into_owned()
    }

    /// `typesequiv`.
    fn typesequiv(&self, a: usize, b: usize) -> bool {
        let (Some(ap), Some(bp)) = (self.ttis.get(a), self.ttis.get(b)) else {
            return false;
        };
        ap.utoff == bp.utoff
            && ap.isdst == bp.isdst
            && ap.ttisstd == bp.ttisstd
            && ap.ttisut == bp.ttisut
            && self.cstr(ap.desigidx) == self.cstr(bp.desigidx)
    }

    /// `leapcorr`.
    fn leapcorr(&self, t: i64) -> i64 {
        self.lsis
            .iter()
            .rev()
            .find(|l| t >= l.trans)
            .map_or(0, |l| l.corr)
    }

    /// The index in `chars` where `abbrev` starts as a whole string, scanning
    /// string by string like `pg_interpret_timezone_abbrev`.
    fn abbrind(&self, abbrev: &[u8]) -> Option<usize> {
        let mut i = 0;
        while i < self.chars.len() {
            let s = self.cstr(i);
            if s == abbrev {
                return Some(i);
            }
            i += s.len() + 1;
        }
        None
    }
}

fn detzcode(p: &[u8]) -> i64 {
    i32::from_be_bytes(p[..4].try_into().unwrap()) as i64
}
fn detzcode64(p: &[u8]) -> i64 {
    i64::from_be_bytes(p[..8].try_into().unwrap())
}

fn differ_by_repeat(t1: i64, t0: i64) -> bool {
    t1.wrapping_sub(t0) == SECSPERREPEAT
}

/// `tzloadbody` on a file's bytes (`doextend` = true, as pg_tzset uses).
fn tzload_bytes(buf: &[u8]) -> Option<State> {
    const HEAD: usize = 44;
    let mut sp = State::default();
    let mut buf = buf;
    let mut stored = 4;
    while stored <= 8 {
        if buf.len() < HEAD {
            return None;
        }
        let h = |o: usize| detzcode(&buf[20 + o * 4..]);
        let (ttisutcnt, ttisstdcnt, leapcnt, timecnt, typecnt, charcnt) =
            (h(0), h(1), h(2), h(3), h(4), h(5));
        if !((0..TZ_MAX_LEAPS as i64).contains(&leapcnt)
            && (0..TZ_MAX_TYPES as i64).contains(&typecnt)
            && (0..TZ_MAX_TIMES as i64).contains(&timecnt)
            && (0..TZ_MAX_CHARS as i64).contains(&charcnt)
            && (ttisstdcnt == typecnt || ttisstdcnt == 0)
            && (ttisutcnt == typecnt || ttisutcnt == 0))
        {
            return None;
        }
        let (leapcnt, timecnt, typecnt, charcnt) = (
            leapcnt as usize,
            timecnt as usize,
            typecnt as usize,
            charcnt as usize,
        );
        let need = HEAD
            + timecnt * stored
            + timecnt
            + typecnt * 6
            + charcnt
            + leapcnt * (stored + 4)
            + ttisstdcnt as usize
            + ttisutcnt as usize;
        if buf.len() < need {
            return None;
        }
        let mut p = &buf[HEAD..];
        let code = |p: &[u8]| {
            if stored == 4 {
                detzcode(p)
            } else {
                detzcode64(p)
            }
        };

        // Transitions (all fit in an i64 pg_time_t); equal times keep the
        // later one.
        let mut keep = vec![true; timecnt];
        sp.ats.clear();
        for i in 0..timecnt {
            let at = code(p);
            if let Some(&last) = sp.ats.last()
                && at <= last
            {
                if at < last {
                    return None;
                }
                keep[i - 1] = false;
                sp.ats.pop();
            }
            sp.ats.push(at);
            p = &p[stored..];
        }
        sp.types.clear();
        for &k in &keep {
            let typ = p[0];
            p = &p[1..];
            if typecnt <= typ as usize {
                return None;
            }
            if k {
                sp.types.push(typ);
            }
        }
        sp.ttis.clear();
        for _ in 0..typecnt {
            let utoff = detzcode(p);
            let (isdst, desigidx) = (p[4], p[5]);
            p = &p[6..];
            if isdst >= 2 || desigidx as usize >= charcnt {
                return None;
            }
            sp.ttis
                .push(TtInfo::new(utoff, isdst != 0, desigidx as usize));
        }
        sp.chars = p[..charcnt].to_vec();
        p = &p[charcnt..];

        sp.lsis.clear();
        let (mut prevtr, mut prevcorr) = (0i64, 0i64);
        for _ in 0..leapcnt {
            let tr = code(p);
            let corr = detzcode(&p[stored..]);
            p = &p[stored + 4..];
            if tr < 0 {
                return None;
            }
            if tr - prevtr < 28 * SECSPERDAY - 1 || (corr != prevcorr - 1 && corr != prevcorr + 1) {
                return None;
            }
            prevtr = tr;
            prevcorr = corr;
            sp.lsis.push(LsInfo { trans: tr, corr });
        }
        for (cnt, std) in [(ttisstdcnt, true), (ttisutcnt, false)] {
            for i in 0..typecnt {
                let v = if cnt == 0 {
                    false
                } else {
                    if p[0] > 1 {
                        return None;
                    }
                    let v = p[0] == 1;
                    p = &p[1..];
                    v
                };
                if std {
                    sp.ttis[i].ttisstd = v;
                } else {
                    sp.ttis[i].ttisut = v;
                }
            }
        }
        if buf[4] == 0 {
            // version 1 file: done (and no footer)
            buf = &[];
            break;
        }
        buf = p;
        stored *= 2;
    }

    // The footer TZ string extends the transitions past the table.
    if buf.len() > 2
        && buf[0] == b'\n'
        && buf[buf.len() - 1] == b'\n'
        && sp.ttis.len() + 2 <= TZ_MAX_TYPES
        && let Some(mut ts) = tzparse(&buf[1..buf.len() - 1], false)
    {
        let mut gotabbr = 0;
        let mut charcnt = sp.chars.len();
        let mut chars = sp.chars.clone();
        for i in 0..ts.ttis.len() {
            let tsabbr = ts.cstr(ts.ttis[i].desigidx).to_vec();
            let cstr_at = |chars: &[u8], j: usize| {
                let s = &chars[j..];
                s[..s.iter().position(|&c| c == 0).unwrap_or(s.len())].to_vec()
            };
            let found = (0..charcnt).find(|&j| cstr_at(&chars, j) == tsabbr);
            match found {
                Some(j) => {
                    ts.ttis[i].desigidx = j;
                    gotabbr += 1;
                }
                None => {
                    let j = charcnt;
                    if j + tsabbr.len() < TZ_MAX_CHARS {
                        chars.truncate(j);
                        chars.extend_from_slice(&tsabbr);
                        chars.push(0);
                        charcnt = j + tsabbr.len() + 1;
                        ts.ttis[i].desigidx = j;
                        gotabbr += 1;
                    }
                }
            }
        }
        if gotabbr == ts.ttis.len() {
            chars.truncate(charcnt);
            sp.chars = chars;
            while sp.types.len() > 1 && sp.types[sp.types.len() - 1] == sp.types[sp.types.len() - 2]
            {
                sp.types.pop();
                sp.ats.pop();
            }
            let mut i = 0;
            while i < ts.ats.len() {
                if sp.ats.is_empty() || *sp.ats.last().unwrap() < ts.ats[i] + sp.leapcorr(ts.ats[i])
                {
                    break;
                }
                i += 1;
            }
            let base = sp.ttis.len() as u8;
            while i < ts.ats.len() && sp.ats.len() < TZ_MAX_TIMES {
                sp.ats.push(ts.ats[i] + sp.leapcorr(ts.ats[i]));
                sp.types.push(base + ts.types[i]);
                i += 1;
            }
            sp.ttis.extend_from_slice(&ts.ttis);
        }
    }
    if sp.ttis.is_empty() {
        return None;
    }
    let n = sp.ats.len();
    if n > 1 {
        sp.goback = (1..n).any(|i| {
            sp.typesequiv(sp.types[i] as usize, sp.types[0] as usize)
                && differ_by_repeat(sp.ats[i], sp.ats[0])
        });
        sp.goahead = (0..n - 1).rev().any(|i| {
            sp.typesequiv(sp.types[n - 1] as usize, sp.types[i] as usize)
                && differ_by_repeat(sp.ats[n - 1], sp.ats[i])
        });
    }

    // defaulttype heuristics
    let mut i: isize = if sp.types.contains(&0) { -1 } else { 0 };
    if i < 0 && n > 0 && sp.ttis[sp.types[0] as usize].isdst {
        i = sp.types[0] as isize;
        loop {
            i -= 1;
            if i < 0 || !sp.ttis[i as usize].isdst {
                break;
            }
        }
    }
    if i < 0 {
        i = 0;
        while sp.ttis[i as usize].isdst {
            i += 1;
            if i as usize >= sp.ttis.len() {
                i = 0;
                break;
            }
        }
    }
    sp.defaulttype = i as usize;
    Some(sp)
}

// ---- POSIX TZ strings (tzparse) ----

fn getzname(s: &[u8]) -> usize {
    s.iter()
        .position(|&c| c.is_ascii_digit() || c == b',' || c == b'-' || c == b'+')
        .unwrap_or(s.len())
}

fn getqzname(s: &[u8], delim: u8) -> usize {
    s.iter().position(|&c| c == delim).unwrap_or(s.len())
}

fn getnum(s: &[u8], min: i64, max: i64) -> Option<(i64, &[u8])> {
    let n = s.iter().take_while(|c| c.is_ascii_digit()).count();
    if n == 0 {
        return None;
    }
    let mut num = 0i64;
    for &c in &s[..n] {
        num = num * 10 + (c - b'0') as i64;
        if num > max {
            return None;
        }
    }
    if num < min {
        return None;
    }
    Some((num, &s[n..]))
}

fn getsecs(s: &[u8]) -> Option<(i64, &[u8])> {
    let (h, mut s) = getnum(s, 0, HOURSPERDAY * DAYSPERWEEK - 1)?;
    let mut secs = h * SECSPERHOUR;
    if s.first() == Some(&b':') {
        let (m, r) = getnum(&s[1..], 0, MINSPERHOUR - 1)?;
        secs += m * SECSPERMIN;
        s = r;
        if s.first() == Some(&b':') {
            let (sec, r) = getnum(&s[1..], 0, SECSPERMIN)?;
            secs += sec;
            s = r;
        }
    }
    Some((secs, s))
}

fn getoffset(s: &[u8]) -> Option<(i64, &[u8])> {
    let (neg, s) = match s.first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (v, s) = getsecs(s)?;
    Some((if neg { -v } else { v }, s))
}

#[derive(Clone, Copy)]
enum RuleType {
    JulianDay,
    DayOfYear,
    MonthNthDayOfWeek,
}

#[derive(Clone, Copy)]
struct Rule {
    typ: RuleType,
    day: i64,
    week: i64,
    mon: i64,
    time: i64,
}

fn getrule(s: &[u8]) -> Option<(Rule, &[u8])> {
    let mut r = Rule {
        typ: RuleType::DayOfYear,
        day: 0,
        week: 0,
        mon: 0,
        time: 0,
    };
    let mut s = match s.first() {
        Some(b'J') => {
            r.typ = RuleType::JulianDay;
            let (d, s) = getnum(&s[1..], 1, DAYSPERNYEAR)?;
            r.day = d;
            s
        }
        Some(b'M') => {
            r.typ = RuleType::MonthNthDayOfWeek;
            let (m, s) = getnum(&s[1..], 1, MONSPERYEAR)?;
            r.mon = m;
            let s = s.strip_prefix(b".")?;
            let (w, s) = getnum(s, 1, 5)?;
            r.week = w;
            let s = s.strip_prefix(b".")?;
            let (d, s) = getnum(s, 0, DAYSPERWEEK - 1)?;
            r.day = d;
            s
        }
        Some(c) if c.is_ascii_digit() => {
            let (d, s) = getnum(s, 0, DAYSPERLYEAR - 1)?;
            r.day = d;
            s
        }
        _ => return None,
    };
    if s.first() == Some(&b'/') {
        let (t, rest) = getoffset(&s[1..])?;
        r.time = t;
        s = rest;
    } else {
        r.time = 2 * SECSPERHOUR;
    }
    Some((r, s))
}

/// `transtime`.
fn transtime(year: i64, r: &Rule, offset: i64) -> i64 {
    let leapyear = isleap(year) as usize;
    let value = match r.typ {
        RuleType::JulianDay => {
            let mut v = (r.day - 1) * SECSPERDAY;
            if leapyear == 1 && r.day >= 60 {
                v += SECSPERDAY;
            }
            v
        }
        RuleType::DayOfYear => r.day * SECSPERDAY,
        RuleType::MonthNthDayOfWeek => {
            let m1 = (r.mon + 9) % 12 + 1;
            let yy0 = if r.mon <= 2 { year - 1 } else { year };
            let yy1 = yy0 / 100;
            let yy2 = yy0 % 100;
            let mut dow = ((26 * m1 - 2) / 10 + 1 + yy2 + yy2 / 4 + yy1 / 4 - 2 * yy1) % 7;
            if dow < 0 {
                dow += DAYSPERWEEK;
            }
            let mut d = r.day - dow;
            if d < 0 {
                d += DAYSPERWEEK;
            }
            for _ in 1..r.week {
                if d + DAYSPERWEEK >= MON_LENGTHS[leapyear][(r.mon - 1) as usize] {
                    break;
                }
                d += DAYSPERWEEK;
            }
            d * SECSPERDAY
                + MON_LENGTHS[leapyear][..(r.mon - 1) as usize]
                    .iter()
                    .sum::<i64>()
                    * SECSPERDAY
        }
    };
    value + r.time + offset
}

/// `increment_overflow_time`: `*tp += j` unless it overflows.
fn inc_time(tp: &mut i64, j: i64) -> bool {
    match tp.checked_add(j) {
        Some(v) => {
            *tp = v;
            false
        }
        None => true,
    }
}

/// `tzparse`: a POSIX TZ spec (`EST5EDT,M3.2.0,M11.1.0`, `<+03>-3`).
fn tzparse(name: &[u8], lastditch: bool) -> Option<State> {
    let mut sp = State::default();
    let stdname: &[u8];
    let stdoffset: i64;
    let mut name = name;
    if lastditch {
        stdname = name;
        name = &[];
        stdoffset = 0;
    } else {
        if name.first() == Some(&b'<') {
            let rest = &name[1..];
            let n = getqzname(rest, b'>');
            if rest.get(n) != Some(&b'>') {
                return None;
            }
            stdname = &rest[..n];
            name = &rest[n + 1..];
        } else {
            let n = getzname(name);
            stdname = &name[..n];
            name = &name[n..];
        }
        if name.is_empty() {
            return None;
        }
        let (off, rest) = getoffset(name)?;
        stdoffset = off;
        name = rest;
    }
    let mut dstname: &[u8] = &[];
    if !name.is_empty() {
        if name[0] == b'<' {
            let rest = &name[1..];
            let n = getqzname(rest, b'>');
            if rest.get(n) != Some(&b'>') {
                return None;
            }
            dstname = &rest[..n];
            name = &rest[n + 1..];
        } else {
            let n = getzname(name);
            dstname = &name[..n];
            name = &name[n..];
        }
        if dstname.is_empty() {
            return None;
        }
        let dstoffset;
        if !name.is_empty() && name[0] != b',' && name[0] != b';' {
            let (off, rest) = getoffset(name)?;
            dstoffset = off;
            name = rest;
        } else {
            dstoffset = stdoffset - SECSPERHOUR;
        }
        if name.is_empty() {
            name = TZDEFRULESTRING;
        }
        // name is now ',' or ';' plus rules; anything else fails (the C
        // "juggle existing transitions" branch needs a loaded TZDEFRULES).
        if name[0] != b',' && name[0] != b';' {
            return None;
        }
        let (start, rest) = getrule(&name[1..])?;
        let rest = rest.strip_prefix(b",")?;
        let (end, rest) = getrule(rest)?;
        if !rest.is_empty() {
            return None;
        }
        let stdlen = stdname.len();
        sp.ttis = vec![
            TtInfo::new(-stdoffset, false, 0),
            TtInfo::new(-dstoffset, true, stdlen + 1),
        ];
        sp.defaulttype = 0;
        let mut janfirst: i64 = 0;
        let mut janoffset: i64 = 0;
        let mut yearbeg = EPOCH_YEAR as i64;
        loop {
            let yearsecs = YEAR_LENGTHS[isleap(yearbeg - 1) as usize] * SECSPERDAY;
            yearbeg -= 1;
            if inc_time(&mut janfirst, -yearsecs) {
                janoffset = -yearsecs;
                break;
            }
            if EPOCH_YEAR as i64 - YEARSPERREPEAT / 2 >= yearbeg {
                break;
            }
        }
        let mut yearlim = yearbeg + YEARSPERREPEAT + 1;
        let mut year = yearbeg;
        while year < yearlim {
            let mut starttime = transtime(year, &start, stdoffset);
            let mut endtime = transtime(year, &end, dstoffset);
            let yearsecs = YEAR_LENGTHS[isleap(year) as usize] * SECSPERDAY;
            let reversed = endtime < starttime;
            if reversed {
                std::mem::swap(&mut starttime, &mut endtime);
            }
            if reversed
                || (starttime < endtime && endtime - starttime < yearsecs + (stdoffset - dstoffset))
            {
                if TZ_MAX_TIMES - 2 < sp.ats.len() {
                    break;
                }
                let mut at = janfirst;
                if !inc_time(&mut at, janoffset + starttime) {
                    sp.ats.push(at);
                    sp.types.push(!reversed as u8);
                }
                let mut at = janfirst;
                if !inc_time(&mut at, janoffset + endtime) {
                    sp.ats.push(at);
                    sp.types.push(reversed as u8);
                    yearlim = year + YEARSPERREPEAT + 1;
                }
            }
            if inc_time(&mut janfirst, janoffset + yearsecs) {
                break;
            }
            janoffset = 0;
            year += 1;
        }
        if sp.ats.is_empty() {
            sp.ttis = vec![sp.ttis[1]]; // perpetual DST
        } else if YEARSPERREPEAT < year - yearbeg {
            sp.goback = true;
            sp.goahead = true;
        }
    } else {
        sp.ttis = vec![TtInfo::new(-stdoffset, false, 0)];
        sp.defaulttype = 0;
    }
    sp.chars = stdname.to_vec();
    sp.chars.push(0);
    if !dstname.is_empty() {
        sp.chars.extend_from_slice(dstname);
        sp.chars.push(0);
    }
    // C's chars buffer holds 2 * (TZ_STRLEN_MAX + 1) bytes.
    if sp.chars.len() > 2 * (TZ_STRLEN_MAX + 1) {
        return None;
    }
    Some(sp)
}

// ---- localtime ----

fn leaps_thru_end_of_nonneg(y: i64) -> i64 {
    y / 4 - y / 100 + y / 400
}
fn leaps_thru_end_of(y: i64) -> i64 {
    if y < 0 {
        -1 - leaps_thru_end_of_nonneg(-1 - y)
    } else {
        leaps_thru_end_of_nonneg(y)
    }
}

/// `timesub`: `sp` supplies leap seconds (`None` = none).
fn timesub(t: i64, offset: i64, sp: Option<&State>) -> Option<Tm> {
    let mut corr = 0;
    let mut hit = false;
    if let Some(sp) = sp {
        for i in (0..sp.lsis.len()).rev() {
            let lp = sp.lsis[i];
            if t >= lp.trans {
                corr = lp.corr;
                hit = t == lp.trans && (if i == 0 { 0 } else { sp.lsis[i - 1].corr }) < corr;
                break;
            }
        }
    }
    let mut y = EPOCH_YEAR as i64;
    let mut tdays = t / SECSPERDAY;
    let mut rem = t % SECSPERDAY;
    while tdays < 0 || tdays >= YEAR_LENGTHS[isleap(y) as usize] {
        let tdelta = tdays / DAYSPERLYEAR;
        if !(i32::MIN as i64..=i32::MAX as i64).contains(&tdelta) {
            return None;
        }
        let idelta = if tdelta == 0 {
            if tdays < 0 { -1 } else { 1 }
        } else {
            tdelta
        };
        let newy = y + idelta;
        if !(i32::MIN as i64..=i32::MAX as i64).contains(&newy) {
            return None;
        }
        let leapdays = leaps_thru_end_of(newy - 1) - leaps_thru_end_of(y - 1);
        tdays -= (newy - y) * DAYSPERNYEAR;
        tdays -= leapdays;
        y = newy;
    }
    let mut idays = tdays;
    rem += offset - corr;
    while rem < 0 {
        rem += SECSPERDAY;
        idays -= 1;
    }
    while rem >= SECSPERDAY {
        rem -= SECSPERDAY;
        idays += 1;
    }
    while idays < 0 {
        y -= 1;
        if y < i32::MIN as i64 {
            return None;
        }
        idays += YEAR_LENGTHS[isleap(y) as usize];
    }
    while idays >= YEAR_LENGTHS[isleap(y) as usize] {
        idays -= YEAR_LENGTHS[isleap(y) as usize];
        y += 1;
        if y > i32::MAX as i64 {
            return None;
        }
    }
    let year = (y as i32).checked_sub(TM_YEAR_BASE)?;
    let mut wday = EPOCH_WDAY as i64
        + ((y - EPOCH_YEAR as i64) % DAYSPERWEEK) * (DAYSPERNYEAR % DAYSPERWEEK)
        + leaps_thru_end_of(y - 1)
        - leaps_thru_end_of(EPOCH_YEAR as i64 - 1)
        + idays;
    wday %= DAYSPERWEEK;
    if wday < 0 {
        wday += DAYSPERWEEK;
    }
    let yday = idays;
    let hour = rem / SECSPERHOUR;
    rem %= SECSPERHOUR;
    let min = rem / SECSPERMIN;
    let sec = rem % SECSPERMIN + hit as i64;
    let ip = &MON_LENGTHS[isleap(y) as usize];
    let mut mon = 0;
    while idays >= ip[mon] {
        idays -= ip[mon];
        mon += 1;
    }
    Some(Tm {
        sec: sec as i32,
        min: min as i32,
        hour: hour as i32,
        mday: (idays + 1) as i32,
        mon: mon as i32,
        year,
        wday: wday as i32,
        yday: yday as i32,
        isdst: 0,
        gmtoff: offset,
        zone: None,
    })
}

/// `localsub`.
fn localsub(sp: &State, t: i64) -> Option<Tm> {
    let n = sp.ats.len();
    if (sp.goback && t < sp.ats[0]) || (sp.goahead && t > sp.ats[n - 1]) {
        let mut seconds = if t < sp.ats[0] {
            sp.ats[0] - t
        } else {
            t - sp.ats[n - 1]
        };
        seconds -= 1;
        let years = (seconds / SECSPERREPEAT + 1) * YEARSPERREPEAT;
        let seconds = years.checked_mul(AVGSECSPERYEAR)?;
        let newt = if t < sp.ats[0] {
            t.checked_add(seconds)?
        } else {
            t.checked_sub(seconds)?
        };
        if newt < sp.ats[0] || newt > sp.ats[n - 1] {
            return None;
        }
        let mut r = localsub(sp, newt)?;
        let newy = if t < sp.ats[0] {
            r.year as i64 - years
        } else {
            r.year as i64 + years
        };
        r.year = i32::try_from(newy).ok()?;
        return Some(r);
    }
    let i = if n == 0 || t < sp.ats[0] {
        sp.defaulttype
    } else {
        let (mut lo, mut hi) = (1, n);
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if t < sp.ats[mid] {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        sp.types[lo - 1] as usize
    };
    let tt = &sp.ttis[i];
    let mut r = timesub(t, tt.utoff, Some(sp))?;
    r.isdst = tt.isdst as i32;
    r.zone = Some(sp.abbr(tt));
    Some(r)
}

/// A loaded zone (`pg_tz`).
#[derive(Debug)]
pub struct Tz {
    /// Canonical name (`pg_get_timezone_name`): the file's case as found on
    /// disk, or the upper-cased spec for POSIX strings / GMT.
    name: String,
    state: State,
}

/// `pg_next_dst_boundary`'s result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DstBoundary {
    /// No transition after `t`; the offset (seconds east) and isdst at `t`.
    None { gmtoff: i64, isdst: bool },
    /// The next transition after `t`.
    Next {
        before_gmtoff: i64,
        before_isdst: bool,
        boundary: i64,
        after_gmtoff: i64,
        after_isdst: bool,
    },
}

impl Tz {
    /// `pg_get_timezone_name`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `pg_localtime(t)` for Unix time `t` (seconds): C conventions
    /// (`year` since 1900, `mon` 0..=11), `gmtoff` seconds east, `zone` =
    /// abbreviation. `None` where C returns NULL (overflow).
    pub fn localtime(&self, t: i64) -> Option<Tm> {
        localsub(&self.state, t)
    }

    /// `pg_next_dst_boundary`. (C's -1 failure result, which "does not
    /// actually occur", is reported as `None` at `t`'s offset.)
    pub fn next_dst_boundary(&self, t: i64) -> DstBoundary {
        let sp = &self.state;
        let n = sp.ats.len();
        let none = |tt: &TtInfo| DstBoundary::None {
            gmtoff: tt.utoff,
            isdst: tt.isdst,
        };
        if n == 0 {
            return none(&sp.ttis[sp.defaulttype]);
        }
        if (sp.goback && t < sp.ats[0]) || (sp.goahead && t > sp.ats[n - 1]) {
            let mut seconds = if t < sp.ats[0] {
                sp.ats[0] - t
            } else {
                t - sp.ats[n - 1]
            };
            seconds -= 1;
            let tcycles = seconds / YEARSPERREPEAT / AVGSECSPERYEAR + 1;
            let seconds = tcycles * YEARSPERREPEAT * AVGSECSPERYEAR;
            let newt = if t < sp.ats[0] {
                t + seconds
            } else {
                t - seconds
            };
            let mut r = self.next_dst_boundary(newt);
            if let DstBoundary::Next { boundary, .. } = &mut r {
                if t < sp.ats[0] {
                    *boundary -= seconds;
                } else {
                    *boundary += seconds;
                }
            }
            return r;
        }
        if t >= sp.ats[n - 1] {
            return none(&sp.ttis[sp.types[n - 1] as usize]);
        }
        let next = |before: &TtInfo, boundary: i64, after: &TtInfo| DstBoundary::Next {
            before_gmtoff: before.utoff,
            before_isdst: before.isdst,
            boundary,
            after_gmtoff: after.utoff,
            after_isdst: after.isdst,
        };
        if t < sp.ats[0] {
            return next(
                &sp.ttis[sp.defaulttype],
                sp.ats[0],
                &sp.ttis[sp.types[0] as usize],
            );
        }
        let (mut lo, mut hi) = (1, n - 1);
        while lo < hi {
            let mid = (lo + hi) >> 1;
            if t < sp.ats[mid] {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        next(
            &sp.ttis[sp.types[lo - 1] as usize],
            sp.ats[lo],
            &sp.ttis[sp.types[lo] as usize],
        )
    }

    /// The abbreviations the zone defines (`pg_get_next_timezone_abbrev`).
    pub fn abbrevs(&self) -> Vec<String> {
        let sp = &self.state;
        let mut v = Vec::new();
        let mut i = 0;
        while i < sp.chars.len() {
            let s = sp.cstr(i);
            if !s.is_empty() {
                v.push(String::from_utf8_lossy(s).into_owned());
            }
            i += s.len() + 1;
        }
        v
    }

    /// `pg_interpret_timezone_abbrev`: the (gmtoff, isdst) the abbreviation
    /// meant in this zone at or near Unix time `t`, if the zone uses it.
    /// `abbrev` is upper-cased first (C callers do that before calling).
    pub fn interpret_abbrev(&self, abbrev: &str, t: i64) -> Option<(i64, bool)> {
        let sp = &self.state;
        let abbrind = sp.abbrind(abbrev.to_ascii_uppercase().as_bytes())?;
        let cutoff = sp.ats.partition_point(|&a| a <= t);
        let hit = |ty: usize| {
            let tt = &sp.ttis[ty];
            (tt.desigidx == abbrind).then_some((tt.utoff, tt.isdst))
        };
        (0..cutoff)
            .rev()
            .find_map(|i| hit(sp.types[i] as usize))
            .or_else(|| hit(sp.defaulttype))
            .or_else(|| (cutoff..sp.ats.len()).find_map(|i| hit(sp.types[i] as usize)))
    }

    /// `pg_timezone_abbrev_is_known`: `Some((isfixed, gmtoff, isdst))` if the
    /// zone ever uses `abbrev` (upper-cased first, as C callers do).
    pub fn abbrev_is_known(&self, abbrev: &str) -> Option<(bool, i64, bool)> {
        let sp = &self.state;
        let abbrind = sp.abbrind(abbrev.to_ascii_uppercase().as_bytes())?;
        let mut result: Option<(bool, i64, bool)> = None;
        for tt in sp.ttis.iter().filter(|tt| tt.desigidx == abbrind) {
            match &mut result {
                None => result = Some((true, tt.utoff, tt.isdst)),
                Some(r) => {
                    if r.1 != tt.utoff || r.2 != tt.isdst {
                        r.0 = false;
                        break;
                    }
                }
            }
        }
        result
    }

    /// `pg_get_timezone_offset`: the offset (seconds east) if every time
    /// type in the zone has the same offset, else `None`.
    pub fn fixed_offset(&self) -> Option<i64> {
        let t = &self.state.ttis;
        t.iter()
            .all(|x| x.utoff == t[0].utoff)
            .then_some(t[0].utoff)
    }

    /// `pg_tz_acceptable`: false for leap-second-aware zones.
    pub fn acceptable(&self) -> bool {
        let time2000 = (super::POSTGRES_EPOCH_JDATE - super::UNIX_EPOCH_JDATE) as i64 * SECSPERDAY;
        self.localtime(time2000).is_some_and(|tm| tm.sec == 0)
    }
}

/// `pg_gmtime`.
pub fn gmtime(t: i64) -> Option<Tm> {
    let mut r = timesub(t, 0, None)?;
    r.zone = Some("GMT".into());
    Some(r)
}

/// Zone lookup by name with a cache (`pg_tzset`'s hash table). Share one per
/// server behind an `Arc`.
#[derive(Debug)]
pub struct TzDb {
    /// The `timezone` directory, or `None` for [`TzDb::builtin_only`].
    dir: Option<PathBuf>,
    /// Upper-cased name → loaded zone.
    cache: Mutex<HashMap<String, Arc<Tz>>>,
}

impl TzDb {
    /// A database reading tzfiles from `dir` (stock's
    /// `share/postgresql/timezone`).
    pub fn new(dir: impl Into<PathBuf>) -> TzDb {
        TzDb {
            dir: Some(dir.into()),
            cache: Mutex::default(),
        }
    }

    /// No directory: only GMT and POSIX-style specs resolve.
    pub fn builtin_only() -> TzDb {
        TzDb {
            dir: None,
            cache: Mutex::default(),
        }
    }

    /// A stock install's `share/postgresql` directory (holding `timezone/`
    /// and `timezonesets/`): `<exe>/../share/postgresql`, or
    /// `build/pg-install/share/postgresql` under an ancestor of the
    /// executable or the current directory (tests, dev builds).
    pub fn find_share_dir() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok();
        let cwd = std::env::current_dir().ok();
        let starts = exe.iter().chain(cwd.iter());
        for start in starts {
            for a in start.ancestors() {
                for c in [
                    a.join("share/postgresql"),
                    a.join("build/pg-install/share/postgresql"),
                ] {
                    if c.join("timezone").is_dir() {
                        return Some(c);
                    }
                }
            }
        }
        None
    }

    /// The tzdata directory of a stock install, if one can be found (see
    /// [`TzDb::find_share_dir`]).
    pub fn find_dir() -> Option<PathBuf> {
        Self::find_share_dir().map(|d| d.join("timezone"))
    }

    /// `pg_tzenumerate_*`: the names of all usable zones in the zone directory.
    pub fn zone_names(&self) -> Vec<String> {
        fn walk(base: &std::path::Path, rel: &str, out: &mut Vec<String>) {
            let Ok(rd) = std::fs::read_dir(base.join(rel)) else {
                return;
            };
            let mut names: Vec<_> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for n in names.into_iter().filter(|n| !n.starts_with('.')) {
                let r = if rel.is_empty() {
                    n
                } else {
                    format!("{rel}/{n}")
                };
                if base.join(&r).is_dir() {
                    walk(base, &r, out);
                } else {
                    out.push(r);
                }
            }
        }
        let mut v = Vec::new();
        if let Some(d) = &self.dir {
            walk(d, "", &mut v);
        }
        v
    }

    /// `pg_tzset(name)`: case-insensitive; `None` if unknown.
    pub fn tzset(&self, name: &str) -> Option<Arc<Tz>> {
        if name.len() > TZ_STRLEN_MAX {
            return None;
        }
        let upper = name.to_ascii_uppercase();
        if let Some(tz) = self.cache.lock().unwrap().get(&upper) {
            return Some(tz.clone());
        }
        let (state, canon) = if upper == "GMT" {
            (tzparse(upper.as_bytes(), true)?, upper.clone())
        } else if let Some(r) = self.tzload(&upper) {
            r
        } else {
            if upper.starts_with(':') {
                return None;
            }
            (tzparse(upper.as_bytes(), false)?, upper.clone())
        };
        let tz = Arc::new(Tz { name: canon, state });
        self.cache
            .lock()
            .unwrap()
            .entry(upper)
            .or_insert(tz)
            .clone()
            .into()
    }

    /// `tzload` + `pg_open_tzfile`: find the file case-insensitively, one
    /// path component at a time, and return its state and canonical name.
    fn tzload(&self, name: &str) -> Option<(State, String)> {
        let dir = self.dir.as_ref()?;
        let name = name.strip_prefix(':').unwrap_or(name);
        let mut path = dir.clone();
        let mut canon = Vec::new();
        for part in name.split('/') {
            let found = scan_directory_ci(&path, part)?;
            path.push(&found);
            canon.push(found);
        }
        let bytes = std::fs::read(&path).ok()?;
        Some((tzload_bytes(&bytes)?, canon.join("/")))
    }

    /// `pg_tzset_offset(gmtoffset)`: a fixed zone, `gmtoffset` in seconds
    /// west (POSIX sign). `None` outside zic's range.
    pub fn tzset_offset(&self, gmtoffset: i64) -> Option<Arc<Tz>> {
        let mut abs = gmtoffset.abs();
        let mut s = format!("{:02}", abs / SECSPERHOUR);
        abs %= SECSPERHOUR;
        if abs != 0 {
            s += &format!(":{:02}", abs / SECSPERMIN);
            abs %= SECSPERMIN;
            if abs != 0 {
                s += &format!(":{abs:02}");
            }
        }
        let name = if gmtoffset > 0 {
            format!("<-{s}>+{s}")
        } else {
            format!("<+{s}>-{s}")
        };
        self.tzset(&name)
    }

    /// The GMT zone (always available).
    pub fn gmt(&self) -> Arc<Tz> {
        self.tzset("GMT").expect("GMT always parses")
    }
}

/// `scan_directory_ci`: the entry of `dir` matching `fname` ignoring ASCII
/// case, skipping hidden entries.
fn scan_directory_ci(dir: &Path, fname: &str) -> Option<String> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let n = e.file_name().into_string().ok()?;
        (!n.starts_with('.') && n.eq_ignore_ascii_case(fname)).then_some(n)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> TzDb {
        TzDb::new(TzDb::find_dir().expect("stock tzdata (build/pg-install) not found"))
    }

    #[test]
    fn posix_specs() {
        let d = TzDb::builtin_only();
        let gmt = d.gmt();
        assert_eq!(gmt.name(), "GMT");
        let tm = gmt.localtime(0).unwrap();
        assert_eq!(
            (tm.year, tm.mon, tm.mday, tm.wday, tm.zone.as_deref()),
            (70, 0, 1, 4, Some("GMT"))
        );
        let est = d.tzset("est5edt").unwrap();
        assert_eq!(est.name(), "EST5EDT");
        // 2020-07-01 12:00 UTC is EDT
        let tm = est.localtime(1593604800).unwrap();
        assert_eq!(
            (tm.hour, tm.isdst, tm.gmtoff, tm.zone.as_deref()),
            (8, 1, -4 * 3600, Some("EDT"))
        );
        let z = d.tzset_offset(-3 * 3600).unwrap();
        assert_eq!(z.name(), "<+03>-03");
        assert_eq!(z.localtime(0).unwrap().zone.as_deref(), Some("+03"));
        assert_eq!(z.fixed_offset(), Some(3 * 3600));
        assert!(d.tzset("America/New_York").is_none());
        assert!(d.tzset(":EST5EDT").is_none());
    }

    #[test]
    fn files() {
        let d = db();
        let la = d.tzset("america/los_angeles").unwrap();
        assert_eq!(la.name(), "America/Los_Angeles");
        let tm = la.localtime(1593604800).unwrap();
        assert_eq!((tm.hour, tm.zone.as_deref()), (5, Some("PDT")));
        // far future comes from the footer rule
        let tm = la.localtime(4102444800 + 200 * 86400).unwrap(); // 2100-07-20
        assert_eq!(tm.zone.as_deref(), Some("PDT"));
        assert_eq!(la.interpret_abbrev("pst", 0), Some((-8 * 3600, false)));
        assert_eq!(la.abbrev_is_known("PDT"), Some((true, -7 * 3600, true)));
        assert!(la.acceptable());
        match la.next_dst_boundary(1593604800) {
            DstBoundary::Next {
                boundary,
                after_isdst,
                ..
            } => {
                assert_eq!(boundary, 1604221200); // 2020-11-01 09:00 UTC
                assert!(!after_isdst);
            }
            b => panic!("{b:?}"),
        }
        let pst = d.tzset("PST8PDT").unwrap();
        assert_eq!(pst.localtime(0).unwrap().zone.as_deref(), Some("PST"));
        assert!(d.tzset("America").is_none());
        assert!(d.tzset("../timezone/UTC").is_none());
    }
}
