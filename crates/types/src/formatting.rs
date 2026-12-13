//! `to_char`, `to_number`, `to_date`, `to_timestamp`: Oracle-style format
//! pictures. Matches src/backend/utils/adt/formatting.c.
//!
//! A picture is parsed into [`Node`]s (keywords plus literal text), then
//! either rendered from a value (`to_char`) or matched against input text.
//! Locale is C (`lc_numeric`, `lc_monetary`, `lc_time` = C, like
//! pg_regress): `D`/`G`/`L`/`S` print `.`/`,`/` `/`+-`, and `TM` names are
//! the English ones.
//!
//! ponytail: no format-picture cache; pictures are re-parsed per call (C
//! keeps 20 per backend). Add a caller-owned cache if profiling shows it.
//! Standard mode (`STD_FLAG`, jsonpath `.datetime()`) is not ported yet.

use errors::{args, error, sqlstate};

use crate::datetime::parse::{
    DAY, DTK_DATE_M, DtErr, MONTH, YEAR, date_time_parse_error, decode_timezone_abbrev,
    determine_timezone_abbrev_offset, determine_timezone_offset, dtk_m, strtol, validate_date,
};
use crate::datetime::timestamp::{
    adjust_timestamp_for_typmod, date2isoweek, date2isoyear, date2isoyearday, isoweek2date,
    isoweek2j, isoweekdate2date,
};
use crate::datetime::*;
use crate::locale::Locale;
use crate::{PgError, Result, is_space};

// ---------------------------------------------------------------- parser

/// Date mode a keyword belongs to (`FromCharDateMode`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    None,
    Gregorian,
    IsoWeek,
}

struct Kw<I: 'static> {
    name: &'static str,
    id: I,
    is_digit: bool,
    mode: Mode,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Char,
    Separator,
    Space,
}

enum Node<I: 'static> {
    Action(&'static Kw<I>, u8),
    Text(Kind, Vec<u8>),
}

// DCH_SUFFIX_*
const S_FM: u8 = 0x01;
const S_TH: u8 = 0x02;
const S_LTH: u8 = 0x04;
const S_SP: u8 = 0x08;
const S_TM: u8 = 0x10;
const PREFIXES: [(&str, u8); 4] = [("FM", S_FM), ("fm", S_FM), ("TM", S_TM), ("tm", S_TM)];
const POSTFIXES: [(&str, u8); 3] = [("TH", S_TH), ("th", S_LTH), ("SP", S_SP)];

fn fm(s: u8) -> bool {
    s & S_FM != 0
}
fn thth(s: u8) -> bool {
    s & (S_TH | S_LTH) != 0
}

/// UTF-8 sequence length from the lead byte (`pg_utf_mblen`), capped at
/// what remains.
fn mblen(s: &[u8], i: usize) -> usize {
    let c = s[i];
    let n = if c & 0x80 == 0 {
        1
    } else if c & 0xe0 == 0xc0 {
        2
    } else if c & 0xf0 == 0xe0 {
        3
    } else if c & 0xf8 == 0xf0 {
        4
    } else {
        1
    };
    n.min(s.len() - i)
}

/// ASCII printable but not a letter or digit.
fn is_separator_char(c: u8) -> bool {
    c > 0x20 && c < 0x7f && !c.is_ascii_alphanumeric()
}

/// `parse_format`. `dch` = date/time keywords (with FM/TM/TH/th/SP
/// suffixes and separator nodes); `on_kw` is `NUMDesc_prepare` for numbers.
fn parse_format<I>(
    s: &[u8],
    kws: &'static [Kw<I>],
    dch: bool,
    std: bool,
    mut on_kw: impl FnMut(&I) -> Result<()>,
) -> Result<Vec<Node<I>>> {
    let mut out = vec![];
    let mut i = 0;
    let starts = |i: usize, p: &str| s[i..].starts_with(p.as_bytes());
    while i < s.len() {
        let mut suffix = 0;
        if dch && let Some(&(p, id)) = PREFIXES.iter().find(|(p, _)| starts(i, p)) {
            suffix |= id;
            i += p.len();
        }
        let kw = (i < s.len())
            .then(|| {
                kws.iter()
                    .filter(|k| k.name.as_bytes()[0] == s[i])
                    .find(|k| starts(i, k.name))
            })
            .flatten();
        if let Some(kw) = kw {
            i += kw.name.len();
            on_kw(&kw.id)?;
            if dch
                && i < s.len()
                && let Some(&(p, id)) = POSTFIXES.iter().find(|(p, _)| starts(i, p))
            {
                suffix |= id;
                i += p.len();
            }
            out.push(Node::Action(kw, suffix));
        } else if i < s.len() {
            if std && s[i] != b'"' {
                // standard mode: only these separators
                if !b"-./,':; ".contains(&s[i]) {
                    let n = mblen(s, i);
                    return Err(error!(
                        fmt_err(),
                        "invalid datetime format separator: \"%s\"",
                        lossy(&s[i..i + n])
                    ));
                }
                let kind = if s[i] == b' ' {
                    Kind::Space
                } else {
                    Kind::Separator
                };
                out.push(Node::Text(kind, vec![s[i]]));
                i += 1;
            } else if s[i] == b'"' {
                i += 1;
                while i < s.len() {
                    if s[i] == b'"' {
                        i += 1;
                        break;
                    }
                    if s[i] == b'\\' && i + 1 < s.len() {
                        i += 1;
                    }
                    let n = mblen(s, i);
                    out.push(Node::Text(Kind::Char, s[i..i + n].to_vec()));
                    i += n;
                }
            } else {
                if s[i] == b'\\' && s.get(i + 1) == Some(&b'"') {
                    i += 1;
                }
                let n = mblen(s, i);
                let kind = if dch && is_separator_char(s[i]) {
                    Kind::Separator
                } else if is_space(s[i]) {
                    Kind::Space
                } else {
                    Kind::Char
                };
                out.push(Node::Text(kind, s[i..i + n].to_vec()));
                i += n;
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- date/time keywords

#[allow(non_camel_case_types, clippy::upper_case_acronyms)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dk {
    A_D,
    A_M,
    AD,
    AM,
    B_C,
    BC,
    CC,
    DAY,
    DDD,
    DD,
    DY,
    Day,
    Dy,
    D,
    FF1,
    FF2,
    FF3,
    FF4,
    FF5,
    FF6,
    FX,
    HH24,
    HH12,
    HH,
    IDDD,
    ID,
    IW,
    IYYY,
    IYY,
    IY,
    I,
    J,
    MI,
    MM,
    MONTH,
    MON,
    MS,
    Month,
    Mon,
    OF,
    P_M,
    PM,
    Q,
    RM,
    SSSS,
    SS,
    TZH,
    TZM,
    TZ,
    US,
    WW,
    W,
    Y_YYY,
    YYYY,
    YYY,
    YY,
    Y,
    a_d,
    a_m,
    ad,
    am,
    b_c,
    bc,
    day,
    dy,
    month,
    mon,
    p_m,
    pm,
    rm,
    tz,
}

macro_rules! dch_keywords {
    ($($name:literal $id:ident $digit:literal $mode:ident),* $(,)?) => {
        &[$(Kw { name: $name, id: Dk::$id, is_digit: $digit, mode: Mode::$mode }),*]
    };
}

/// `DCH_keywords`, in C's order (longer names before their prefixes).
static DCH: &[Kw<Dk>] = dch_keywords![
    "A.D." A_D false None, "A.M." A_M false None, "AD" AD false None, "AM" AM false None,
    "B.C." B_C false None, "BC" BC false None, "CC" CC true None,
    "DAY" DAY false None, "DDD" DDD true Gregorian, "DD" DD true Gregorian,
    "DY" DY false None, "Day" Day false None, "Dy" Dy false None, "D" D true Gregorian,
    "FF1" FF1 true None, "FF2" FF2 true None, "FF3" FF3 true None, "FF4" FF4 true None,
    "FF5" FF5 true None, "FF6" FF6 true None, "FX" FX false None,
    "HH24" HH24 true None, "HH12" HH12 true None, "HH" HH true None,
    "IDDD" IDDD true IsoWeek, "ID" ID true IsoWeek, "IW" IW true IsoWeek,
    "IYYY" IYYY true IsoWeek, "IYY" IYY true IsoWeek, "IY" IY true IsoWeek, "I" I true IsoWeek,
    "J" J true None, "MI" MI true None, "MM" MM true Gregorian,
    "MONTH" MONTH false Gregorian, "MON" MON false Gregorian, "MS" MS true None,
    "Month" Month false Gregorian, "Mon" Mon false Gregorian, "OF" OF false None,
    "P.M." P_M false None, "PM" PM false None, "Q" Q true None, "RM" RM false Gregorian,
    "SSSSS" SSSS true None, "SSSS" SSSS true None, "SS" SS true None,
    "TZH" TZH false None, "TZM" TZM true None, "TZ" TZ false None, "US" US true None,
    "WW" WW true Gregorian, "W" W true Gregorian,
    "Y,YYY" Y_YYY true Gregorian, "YYYY" YYYY true Gregorian, "YYY" YYY true Gregorian,
    "YY" YY true Gregorian, "Y" Y true Gregorian,
    "a.d." a_d false None, "a.m." a_m false None, "ad" ad false None, "am" am false None,
    "b.c." b_c false None, "bc" bc false None, "cc" CC true None,
    "day" day false None, "ddd" DDD true Gregorian, "dd" DD true Gregorian,
    "dy" dy false None, "d" D true Gregorian,
    "ff1" FF1 true None, "ff2" FF2 true None, "ff3" FF3 true None, "ff4" FF4 true None,
    "ff5" FF5 true None, "ff6" FF6 true None, "fx" FX false None,
    "hh24" HH24 true None, "hh12" HH12 true None, "hh" HH true None,
    "iddd" IDDD true IsoWeek, "id" ID true IsoWeek, "iw" IW true IsoWeek,
    "iyyy" IYYY true IsoWeek, "iyy" IYY true IsoWeek, "iy" IY true IsoWeek, "i" I true IsoWeek,
    "j" J true None, "mi" MI true None, "mm" MM true Gregorian,
    "month" month false Gregorian, "mon" mon false Gregorian, "ms" MS true None,
    "of" OF false None, "p.m." p_m false None, "pm" pm false None, "q" Q true None,
    "rm" rm false Gregorian, "sssss" SSSS true None, "ssss" SSSS true None, "ss" SS true None,
    "tzh" TZH false None, "tzm" TZM true None, "tz" tz false None, "us" US true None,
    "ww" WW true Gregorian, "w" W true Gregorian,
    "y,yyy" Y_YYY true Gregorian, "yyyy" YYYY true Gregorian, "yyy" YYY true Gregorian,
    "yy" YY true Gregorian, "y" Y true Gregorian,
];

fn dch_parse(fmt: &[u8]) -> Vec<Node<Dk>> {
    parse_format(fmt, DCH, true, false, |_| Ok(())).expect("date/time pictures always parse")
}

/// `DCH_datetime_type` flags.
const DCH_DATED: u32 = 0x01;
const DCH_TIMED: u32 = 0x02;
const DCH_ZONED: u32 = 0x04;

/// `DCH_datetime_type`: which kinds of fields a picture has.
fn dch_datetime_type(nodes: &[Node<Dk>]) -> u32 {
    use Dk::*;
    let mut flags = 0;
    for n in nodes {
        let Node::Action(k, _) = n else { continue };
        flags |= match k.id {
            A_M | P_M | a_m | p_m | AM | PM | am | pm | HH | HH12 | HH24 | MI | SS | MS | US
            | FF1 | FF2 | FF3 | FF4 | FF5 | FF6 | SSSS => DCH_TIMED,
            tz | TZ | OF | TZH | TZM => DCH_ZONED,
            A_D | B_C | a_d | b_c | AD | BC | ad | bc | MONTH | Month | month | MON | Mon | mon
            | MM | DAY | Day | day | DY | Dy | dy | DDD | IDDD | DD | D | ID | WW | Q | CC
            | Y_YYY | YYYY | IYYY | YYY | IYY | YY | IY | Y | I | RM | rm | W | J => DCH_DATED,
            _ => 0,
        };
    }
    flags
}

/// `datetime_format_has_tz`.
pub fn datetime_format_has_tz(fmt: &str) -> bool {
    dch_datetime_type(&dch_parse(fmt.as_bytes())) & DCH_ZONED != 0
}

const MONTHS_FULL: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const ADBC: [&str; 4] = ["ad", "bc", "AD", "BC"];
const ADBC_LONG: [&str; 4] = ["a.d.", "b.c.", "A.D.", "B.C."];
const AMPM: [&str; 4] = ["am", "pm", "AM", "PM"];
const AMPM_LONG: [&str; 4] = ["a.m.", "p.m.", "A.M.", "P.M."];
const RM_UPPER: [&str; 12] = [
    "XII", "XI", "X", "IX", "VIII", "VII", "VI", "V", "IV", "III", "II", "I",
];
const RM_LOWER: [&str; 12] = [
    "xii", "xi", "x", "ix", "viii", "vii", "vi", "v", "iv", "iii", "ii", "i",
];
const DCH_MAX_ITEM_SIZ: usize = 12;

/// `get_th`: ST/ND/RD/TH for the number's last digit.
fn get_th(num: &[u8], upper: bool) -> Result<&'static str> {
    let len = num.len();
    let mut last = num.last().copied().unwrap_or(0);
    if !last.is_ascii_digit() {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "\"%s\" is not a number",
            String::from_utf8_lossy(num).into_owned()
        ));
    }
    if len > 1 && num[len - 2] == b'1' {
        last = 0;
    }
    let i = match last {
        b'1' => 0,
        b'2' => 1,
        b'3' => 2,
        _ => 3,
    };
    Ok(if upper {
        ["ST", "ND", "RD", "TH"][i]
    } else {
        ["st", "nd", "rd", "th"][i]
    })
}

// ---------------------------------------------------------------- to_char (date/time)

/// `struct fmt_tm` plus `TmToChar`: `hour` is 64-bit for intervals.
#[derive(Default)]
struct TmToChar {
    sec: i32,
    min: i32,
    hour: i64,
    mday: i32,
    mon: i32,
    year: i32,
    wday: i32,
    yday: i32,
    gmtoff: i64,
    fsec: i32,
    tzn: Option<String>,
}

fn adjust_year(year: i32, is_interval: bool) -> i32 {
    if is_interval || year > 0 {
        year
    } else {
        (year - 1).wrapping_neg()
    }
}

fn invalid_for_interval() -> PgError {
    error!(
        sqlstate::INVALID_DATETIME_FORMAT,
        "invalid format specification for an interval value"
    )
    .hint("Intervals are not tied to specific calendar dates.", vec![])
}

/// `%0*d`-style padding: zero-pad to `w` (sign-aware), `w` = 0 for none.
fn zpad(v: i64, w: usize) -> String {
    format!("{v:0w$}")
}

/// `DCH_to_char`.
fn dch_to_char(
    nodes: &[Node<Dk>],
    is_interval: bool,
    t: &TmToChar,
    cfg: &DateTimeConfig,
) -> Result<Vec<u8>> {
    let loc = &*cfg.locale;
    let mut out: Vec<u8> = vec![];
    for n in nodes {
        let (kw, sfx) = match n {
            Node::Text(_, ch) => {
                out.extend_from_slice(ch);
                continue;
            }
            Node::Action(kw, s) => (kw, *s),
        };
        let fmw = |w: usize| if fm(sfx) { 0 } else { w };
        // width: FM → 0, else `w` (one more when negative)
        let sw = |v: i64, w: usize| {
            if fm(sfx) {
                0
            } else if v >= 0 {
                w
            } else {
                w + 1
            }
        };
        let is_pm = t.hour % 24 >= 12;
        let mut num: Option<String> = None;
        let mut text = |s: &str| out.extend_from_slice(s.as_bytes());
        use Dk::*;
        match kw.id {
            A_M | P_M => text(if is_pm { "P.M." } else { "A.M." }),
            AM | PM => text(if is_pm { "PM" } else { "AM" }),
            a_m | p_m => text(if is_pm { "p.m." } else { "a.m." }),
            am | pm => text(if is_pm { "pm" } else { "am" }),
            HH | HH12 => {
                let h = if t.hour % 12 == 0 { 12 } else { t.hour % 12 };
                num = Some(zpad(h, sw(t.hour, 2)));
            }
            HH24 => num = Some(zpad(t.hour, sw(t.hour, 2))),
            MI => num = Some(zpad(t.min as i64, sw(t.min as i64, 2))),
            SS => num = Some(zpad(t.sec as i64, sw(t.sec as i64, 2))),
            FF1 => num = Some(zpad((t.fsec / 100000) as i64, 1)),
            FF2 => num = Some(zpad((t.fsec / 10000) as i64, 2)),
            FF3 | MS => num = Some(zpad((t.fsec / 1000) as i64, 3)),
            FF4 => num = Some(zpad((t.fsec / 100) as i64, 4)),
            FF5 => num = Some(zpad((t.fsec / 10) as i64, 5)),
            FF6 | US => num = Some(zpad(t.fsec as i64, 6)),
            SSSS => {
                num = Some((t.hour * SECS_PER_HOUR + t.min as i64 * 60 + t.sec as i64).to_string())
            }
            tz | TZ => {
                if is_interval {
                    return Err(invalid_for_interval());
                }
                if let Some(z) = &t.tzn {
                    let p = if kw.id == tz {
                        z.to_ascii_lowercase()
                    } else {
                        z.clone()
                    };
                    if p.len() > kw.name.len() * DCH_MAX_ITEM_SIZ {
                        return Err(error!(
                            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                            "time zone format value too long"
                        ));
                    }
                    text(&p);
                }
            }
            TZH | TZM | OF => {
                if is_interval {
                    return Err(invalid_for_interval());
                }
                let a = (t.gmtoff as i32).wrapping_abs();
                let sign = if t.gmtoff >= 0 { '+' } else { '-' };
                match kw.id {
                    TZH => text(&format!("{sign}{:02}", a / 3600)),
                    TZM => text(&format!("{:02}", (a % 3600) / 60)),
                    _ => {
                        text(&format!("{sign}{}", zpad((a / 3600) as i64, fmw(2))));
                        if a % 3600 != 0 {
                            text(&format!(":{:02}", (a % 3600) / 60));
                        }
                    }
                }
            }
            A_D | B_C | AD | BC | a_d | b_c | ad | bc => {
                if is_interval {
                    return Err(invalid_for_interval());
                }
                let bce = t.year <= 0;
                text(match kw.id {
                    A_D | B_C => ["A.D.", "B.C."][bce as usize],
                    AD | BC => ["AD", "BC"][bce as usize],
                    a_d | b_c => ["a.d.", "b.c."][bce as usize],
                    _ => ["ad", "bc"][bce as usize],
                });
            }
            MONTH | Month | month | MON | Mon | mon => {
                if is_interval {
                    return Err(invalid_for_interval());
                }
                if t.mon == 0 {
                    continue;
                }
                let full = matches!(kw.id, MONTH | Month | month);
                let name = if full {
                    MONTHS_FULL[(t.mon - 1) as usize]
                } else {
                    MONTHS[(t.mon - 1) as usize]
                };
                let tm = sfx & S_TM != 0;
                let s = if tm {
                    loc_case(
                        &loc.names[2 + full as usize][(t.mon - 1) as usize],
                        kw.id,
                        cfg,
                    )
                } else {
                    case_like(name, kw.id)
                };
                if full && !tm {
                    text(&format!("{s:<w$}", w = fmw(9)));
                } else {
                    text(&s);
                }
            }
            MM => num = Some(zpad(t.mon as i64, sw(t.mon as i64, 2))),
            DAY | Day | day | DY | Dy | dy => {
                if is_interval {
                    return Err(invalid_for_interval());
                }
                let full = matches!(kw.id, DAY | Day | day);
                let name = if full {
                    DAYS[t.wday as usize]
                } else {
                    DAYS_SHORT[t.wday as usize]
                };
                let tm = sfx & S_TM != 0;
                let s = if tm {
                    loc_case(&loc.names[full as usize][t.wday as usize], kw.id, cfg)
                } else {
                    case_like(name, kw.id)
                };
                if full && !tm {
                    text(&format!("{s:<w$}", w = fmw(9)));
                } else {
                    text(&s);
                }
            }
            DDD => num = Some(zpad(t.yday as i64, fmw(3))),
            IDDD => num = Some(zpad(date2isoyearday(t.year, t.mon, t.mday) as i64, fmw(3))),
            DD => num = Some(zpad(t.mday as i64, fmw(2))),
            Dk::D | ID => {
                if is_interval {
                    return Err(invalid_for_interval());
                }
                let v = if kw.id == ID && t.wday == 0 {
                    7
                } else if kw.id == ID {
                    t.wday
                } else {
                    t.wday + 1
                };
                num = Some(v.to_string());
            }
            WW => num = Some(zpad((t.yday.wrapping_sub(1) / 7 + 1) as i64, fmw(2))),
            IW => num = Some(zpad(date2isoweek(t.year, t.mon, t.mday) as i64, fmw(2))),
            Q => {
                if t.mon == 0 {
                    continue;
                }
                num = Some(((t.mon - 1) / 3 + 1).to_string());
            }
            CC => {
                let i = if is_interval {
                    t.year / 100
                } else if t.year > 0 {
                    (t.year - 1) / 100 + 1
                } else {
                    t.year / 100 - 1
                };
                num = Some(if (-99..=99).contains(&i) {
                    zpad(i as i64, sw(i as i64, 2))
                } else {
                    i.to_string()
                });
            }
            Y_YYY => {
                let y = adjust_year(t.year, is_interval);
                let i = y / 1000;
                num = Some(format!("{i},{:03}", y - i * 1000));
            }
            YYYY | IYYY | YYY | IYY | YY | IY | Y | I => {
                let iso = matches!(kw.id, IYYY | IYY | IY | I);
                let y = adjust_year(t.year, is_interval);
                let v = if iso {
                    adjust_year(date2isoyear(t.year, t.mon, t.mday), is_interval)
                } else {
                    y
                };
                let (w, m) = match kw.id {
                    YYYY | IYYY => (4, None),
                    YYY | IYY => (3, Some(1000)),
                    YY | IY => (2, Some(100)),
                    _ => (1, Some(10)),
                };
                let v = m.map_or(v, |m| v % m) as i64;
                num = Some(if w == 1 {
                    v.to_string()
                } else {
                    zpad(v, sw(y as i64, w))
                });
            }
            RM | rm => {
                if t.mon == 0 && t.year == 0 {
                    continue;
                }
                let months = if kw.id == RM { &RM_UPPER } else { &RM_LOWER };
                let i = if t.mon == 0 {
                    if t.year >= 0 { 0 } else { 11 }
                } else if t.mon < 0 {
                    -(t.mon + 1)
                } else {
                    12 - t.mon
                };
                text(&format!("{:<w$}", months[i as usize], w = fmw(4)));
            }
            W => num = Some((t.mday.wrapping_sub(1) / 7 + 1).to_string()),
            J => num = Some(date2j(t.year, t.mon, t.mday).to_string()),
            FX => {}
        }
        if let Some(s) = num {
            out.extend_from_slice(s.as_bytes());
            if thth(sfx) {
                out.extend_from_slice(get_th(s.as_bytes(), sfx & S_TH != 0)?.as_bytes());
            }
        }
    }
    Ok(out)
}

/// A month/day name cased like the keyword (`MONTH`, `Month`, `month`).
fn case_like(name: &str, id: Dk) -> String {
    use Dk::*;
    match id {
        MONTH | MON | DAY | DY => name.to_ascii_uppercase(),
        month | mon | day | dy => name.to_ascii_lowercase(),
        _ => name.to_string(),
    }
}

/// A localized name in the case the keyword asks for (`str_toupper_z`,
/// `str_initcap_z`, `str_tolower_z`), by the default collation's rules.
fn loc_case(name: &[u8], id: Dk, cfg: &DateTimeConfig) -> String {
    use Dk::*;
    let kind = match id {
        MONTH | MON | DAY | DY => crate::unicode_case::Kind::Upper,
        month | mon | day | dy => crate::unicode_case::Kind::Lower,
        _ => crate::unicode_case::Kind::Title,
    };
    String::from_utf8_lossy(&cfg.case_mode.convert(name, kind)).into_owned()
}

fn ts_range() -> PgError {
    error!(
        sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
        "timestamp out of range"
    )
}

/// The tm of a timestamp with `wday`/`yday` filled in.
fn ts_tmtc(dt: Timestamp, attz: Option<&Tz>) -> Result<TmToChar> {
    let (tm, fsec, _) = timestamp2tm(dt, attz).map_err(|_| ts_range())?;
    let thisdate = date2j(tm.year, tm.mon, tm.mday);
    Ok(TmToChar {
        sec: tm.sec,
        min: tm.min,
        hour: tm.hour as i64,
        mday: tm.mday,
        mon: tm.mon,
        year: tm.year,
        wday: (thisdate + 1) % 7,
        yday: thisdate - date2j(tm.year, 1, 1) + 1,
        gmtoff: tm.gmtoff,
        fsec,
        tzn: tm.zone,
    })
}

/// `timestamp_to_char`: NULL for an empty picture or an infinite value.
pub fn timestamp_to_char(
    dt: Timestamp,
    fmt: &[u8],
    cfg: &DateTimeConfig,
) -> Result<Option<Vec<u8>>> {
    if fmt.is_empty() || timestamp_not_finite(dt) {
        return Ok(None);
    }
    dch_to_char(&dch_parse(fmt), false, &ts_tmtc(dt, None)?, cfg).map(Some)
}

/// `timestamptz_to_char`, in the session time zone.
pub fn timestamptz_to_char(
    dt: TimestampTz,
    fmt: &[u8],
    cfg: &DateTimeConfig,
) -> Result<Option<Vec<u8>>> {
    if fmt.is_empty() || timestamp_not_finite(dt) {
        return Ok(None);
    }
    dch_to_char(
        &dch_parse(fmt),
        false,
        &ts_tmtc(dt, Some(&cfg.timezone))?,
        cfg,
    )
    .map(Some)
}

/// `interval_to_char`.
pub fn interval_to_char(it: Interval, fmt: &[u8], cfg: &DateTimeConfig) -> Result<Option<Vec<u8>>> {
    if fmt.is_empty() || it.not_finite() {
        return Ok(None);
    }
    let itm = interval2itm(it);
    let t = TmToChar {
        fsec: itm.usec,
        sec: itm.sec,
        min: itm.min,
        hour: itm.hour,
        mday: itm.mday,
        mon: itm.mon,
        year: itm.year,
        // wday is meaningless, yday approximates the total span in days
        yday: itm
            .year
            .wrapping_mul(12)
            .wrapping_add(itm.mon)
            .wrapping_mul(DAYS_PER_MONTH)
            .wrapping_add(itm.mday),
        ..Default::default()
    };
    dch_to_char(&dch_parse(fmt), true, &t, cfg).map(Some)
}

// ---------------------------------------------------------------- to_timestamp / to_date

/// `TmFromChar`.
#[derive(Default)]
struct TmFromChar {
    mode: Option<Mode>,
    hh: i32,
    pm: i32,
    mi: i32,
    ss: i32,
    ssss: i32,
    /// 1-7, Sunday = 1, 0 = missing.
    d: i32,
    dd: i32,
    ddd: i32,
    mm: i32,
    ms: i32,
    year: i32,
    bc: i32,
    ww: i32,
    w: i32,
    cc: i32,
    j: i32,
    us: i32,
    yysz: i32,
    clock_12_hour: bool,
    tzsign: i32,
    tzh: i32,
    tzm: i32,
    ff: i32,
    has_tz: bool,
    gmtoffset: i32,
    tzp: Option<std::sync::Arc<Tz>>,
    abbrev: String,
}

fn fmt_err() -> errors::SqlState {
    sqlstate::INVALID_DATETIME_FORMAT
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// `from_char_set_int`.
fn set_int(dest: &mut i32, value: i32, kw: &Kw<Dk>) -> Result<()> {
    if *dest != 0 && *dest != value {
        return Err(error!(
            fmt_err(),
            "conflicting values for \"%s\" field in formatting string", kw.name
        )
        .detail(
            "This value contradicts a previous setting for the same field type.",
            vec![],
        ));
    }
    *dest = value;
    Ok(())
}

/// `seq_search_ascii`: (index, match length) of the first entry that is a
/// case-insensitive prefix of `name`.
fn seq_search(name: &[u8], array: &[&str]) -> Option<(usize, usize)> {
    array.iter().enumerate().find_map(|(i, a)| {
        let a = a.as_bytes();
        (name.len() >= a.len() && name[..a.len()].eq_ignore_ascii_case(a)).then_some((i, a.len()))
    })
}

/// `seq_search_localized`: like [`seq_search`] over names in the locale's
/// language, comparing case-folded text.
///
/// ponytail: the shortest prefix of `name` that folds to the element, not
/// C's three-step length search; same result unless case mapping changes
/// the character count in odd ways.
fn seq_search_localized(name: &[u8], array: &[Vec<u8>]) -> Option<(usize, usize)> {
    if name.is_empty() {
        return None;
    }
    // quick pass: an exact match
    if let Some(i) = array.iter().position(|a| name.starts_with(a)) {
        return Some((i, array[i].len()));
    }
    let fold = |b: &[u8]| String::from_utf8_lossy(b).to_uppercase().to_lowercase();
    let text = String::from_utf8_lossy(name);
    for (i, a) in array.iter().enumerate() {
        let want = fold(a);
        // every prefix of `name` that ends on a character boundary
        let mut end = 0;
        for c in text.chars() {
            end += c.len_utf8();
            if fold(&name[..end.min(name.len())]) == want {
                return Some((i, end));
            }
        }
    }
    None
}

struct FromChar<'a> {
    inp: &'a [u8],
    s: usize,
    nodes: &'a [Node<Dk>],
}

impl FromChar<'_> {
    fn at(&self, i: usize) -> u8 {
        self.inp.get(i).copied().unwrap_or(0)
    }
    fn space_len(&self, from: usize) -> usize {
        self.inp[from.min(self.inp.len())..]
            .iter()
            .take_while(|&&c| is_space(c))
            .count()
    }

    /// `is_next_separator`: the node after `n` can't be digits.
    fn is_next_separator(&self, n: usize) -> bool {
        if let Node::Action(_, s) = &self.nodes[n]
            && thth(*s)
        {
            return true;
        }
        match self.nodes.get(n + 1) {
            None => true,
            Some(Node::Action(k, _)) => !k.is_digit,
            Some(Node::Text(_, ch)) => !(ch.len() == 1 && ch[0].is_ascii_digit()),
        }
    }

    /// `from_char_parse_int_len`: an integer of `len` characters (any
    /// number with FM or before a separator). Returns characters consumed.
    fn parse_int_len(&mut self, dest: Option<&mut i32>, len: usize, n: usize) -> Result<usize> {
        let Node::Action(kw, sfx) = &self.nodes[n] else {
            unreachable!()
        };
        let init = self.s;
        self.s += self.space_len(self.s);
        let rest = &self.inp[self.s..];
        let used = rest.len();
        let copy = &rest[..len.min(rest.len())];
        let (result, erange);
        if fm(*sfx) || self.is_next_separator(n) {
            let (v, k, e) = strtol(&self.inp[init..]);
            result = v;
            erange = e;
            self.s = init + k;
        } else {
            if used < len {
                return Err(error!(
                    fmt_err(),
                    "source string too short for \"%s\" formatting field", kw.name
                )
                .detail(
                    "Field requires %zu characters, but only %zu remain.",
                    args![len, used],
                )
                .hint(
                    "If your source string is not fixed-width, try using the \"FM\" modifier.",
                    vec![],
                ));
            }
            let (v, k, e) = strtol(copy);
            if k > 0 && k < len {
                return Err(error!(
                    fmt_err(),
                    "invalid value \"%s\" for \"%s\"",
                    lossy(copy),
                    kw.name
                )
                .detail(
                    "Field requires %zu characters, but only %zu could be parsed.",
                    args![len, k],
                )
                .hint(
                    "If your source string is not fixed-width, try using the \"FM\" modifier.",
                    vec![],
                ));
            }
            result = v;
            erange = e;
            self.s += k;
        }
        if self.s == init {
            return Err(error!(
                fmt_err(),
                "invalid value \"%s\" for \"%s\"",
                lossy(copy),
                kw.name
            )
            .detail("Value must be an integer.", vec![]));
        }
        if erange || result < i32::MIN as i64 || result > i32::MAX as i64 {
            return Err(error!(
                sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                "value for \"%s\" in source string is out of range", kw.name
            )
            .detail(
                "Value must be in the range %d to %d.",
                args![i32::MIN, i32::MAX],
            ));
        }
        if let Some(d) = dest {
            set_int(d, result as i32, kw)?;
        }
        Ok(self.s - init)
    }

    fn parse_int(&mut self, dest: Option<&mut i32>, n: usize) -> Result<usize> {
        let Node::Action(kw, _) = &self.nodes[n] else {
            unreachable!()
        };
        self.parse_int_len(dest, kw.name.len(), n)
    }

    /// `from_char_seq_search` with the localized names (`TM`).
    fn seq_l(&mut self, array: &[Vec<u8>], kw: &Kw<Dk>) -> Result<i32> {
        let r = seq_search_localized(&self.inp[self.s..], array);
        self.seq_done(r, kw)
    }

    /// `from_char_seq_search`.
    fn seq(&mut self, array: &[&str], kw: &Kw<Dk>) -> Result<i32> {
        let r = seq_search(&self.inp[self.s..], array);
        self.seq_done(r, kw)
    }

    fn seq_done(&mut self, r: Option<(usize, usize)>, kw: &Kw<Dk>) -> Result<i32> {
        let rest = &self.inp[self.s..];
        match r {
            Some((i, len)) => {
                self.s += len;
                Ok(i as i32)
            }
            None => {
                let end = rest.iter().position(|&c| is_space(c)).unwrap_or(rest.len());
                Err(error!(
                    fmt_err(),
                    "invalid value \"%s\" for \"%s\"",
                    lossy(&rest[..end]),
                    kw.name
                )
                .detail(
                    "The given value did not match any of the allowed values for this field.",
                    vec![],
                ))
            }
        }
    }

    /// `SKIP_THth`.
    fn skip_th(&mut self, sfx: u8) {
        if thth(sfx) {
            for _ in 0..2 {
                if self.s < self.inp.len() {
                    self.s += mblen(self.inp, self.s);
                }
            }
        }
    }

    /// TZH/OF sign: an explicit `+`/`-`/` `, else a `-` skipped as a
    /// separator just before.
    fn tz_sign(&mut self, out: &mut TmFromChar, extra_skip: i32) {
        let c = self.at(self.s);
        if c == b'+' || c == b'-' || c == b' ' {
            out.tzsign = if c == b'-' { -1 } else { 1 };
            self.s += 1;
        } else if extra_skip > 0 && self.at(self.s - 1) == b'-' {
            out.tzsign = -1;
        } else {
            out.tzsign = 1;
        }
    }
}

/// `DecodeTimezoneAbbrevPrefix`: the longest zone abbreviation at the start
/// of `s`: (length, offset seconds east, zone for a dynamic abbreviation).
fn decode_timezone_abbrev_prefix(
    s: &[u8],
    cfg: &DateTimeConfig,
) -> Option<(usize, i32, Option<std::sync::Arc<Tz>>)> {
    let n = s
        .iter()
        .take(parse::TOKMAXLEN)
        .take_while(|c| c.is_ascii_alphabetic())
        .count();
    let low = String::from_utf8_lossy(&s[..n]).to_ascii_lowercase();
    (1..=n).rev().find_map(|len| {
        use parse::{DYNTZ, UNKNOWN_FIELD};
        match decode_timezone_abbrev(&low[..len], cfg) {
            Ok((UNKNOWN_FIELD, _, _)) | Err(_) => None,
            Ok((DYNTZ, _, tz)) => Some((len, 0, tz)),
            Ok((_, off, _)) => Some((len, off, None)),
        }
    })
}

/// `DCH_from_char`.
fn dch_from_char(
    nodes: &[Node<Dk>],
    inp: &[u8],
    out: &mut TmFromChar,
    cfg: &DateTimeConfig,
    std: bool,
) -> Result<()> {
    let mut fx_mode = std;
    let mut extra_skip: i32 = 0;
    let mut f = FromChar { inp, s: 0, nodes };
    let mut n = 0;
    while n < nodes.len() && f.s < inp.len() {
        let is_fx = matches!(&nodes[n], Node::Action(k, _) if k.id == Dk::FX);
        if !fx_mode && !is_fx && (matches!(nodes[n], Node::Action(..)) || n == 0) {
            while f.s < inp.len() && is_space(inp[f.s]) {
                f.s += 1;
                extra_skip += 1;
            }
        }
        let (kw, sfx) = match &nodes[n] {
            Node::Text(Kind::Space | Kind::Separator, ch) => {
                if std {
                    // standard mode: separators must match exactly
                    if f.at(f.s) == ch[0] {
                        f.s += 1;
                    } else {
                        return Err(error!(
                            fmt_err(),
                            "unmatched format separator \"%c\"", ch[0] as char
                        ));
                    }
                } else if !fx_mode {
                    extra_skip -= 1;
                    let c = f.at(f.s);
                    if is_space(c) || is_separator_char(c) {
                        f.s += 1;
                        extra_skip += 1;
                    }
                } else if f.s < inp.len() {
                    f.s += mblen(inp, f.s);
                }
                n += 1;
                continue;
            }
            Node::Text(Kind::Char, ch) => {
                if !fx_mode && extra_skip > 0 {
                    extra_skip -= 1;
                } else if f.s < inp.len() {
                    let len = mblen(inp, f.s);
                    // strncmp(s, n->character, chlen)
                    let a = &inp[f.s..(f.s + len).min(inp.len())];
                    let b = &ch[..len.min(ch.len())];
                    if std && (a != b || (ch.len() < len && a.len() > ch.len())) {
                        return Err(error!(
                            fmt_err(),
                            "unmatched format character \"%s\"",
                            lossy(ch)
                        ));
                    }
                    f.s += len;
                }
                n += 1;
                continue;
            }
            Node::Action(kw, sfx) => (*kw, *sfx),
        };
        if kw.mode != Mode::None {
            match out.mode {
                None => out.mode = Some(kw.mode),
                Some(m) if m != kw.mode => {
                    return Err(error!(fmt_err(), "invalid combination of date conventions")
                        .hint(
                            "Do not mix Gregorian and ISO week date conventions in a formatting template.",
                            vec![],
                        ));
                }
                _ => {}
            }
        }
        use Dk::*;
        match kw.id {
            FX => fx_mode = true,
            A_M | P_M | a_m | p_m | AM | PM | am | pm => {
                let arr: &[&str] = if matches!(kw.id, A_M | P_M | a_m | p_m) {
                    &AMPM_LONG
                } else {
                    &AMPM
                };
                let v = f.seq(arr, kw)?;
                set_int(&mut out.pm, v % 2, kw)?;
                out.clock_12_hour = true;
            }
            HH | HH12 | HH24 => {
                f.parse_int_len(Some(&mut out.hh), 2, n)?;
                if kw.id != HH24 {
                    out.clock_12_hour = true;
                }
                f.skip_th(sfx);
            }
            MI => {
                f.parse_int(Some(&mut out.mi), n)?;
                f.skip_th(sfx);
            }
            SS => {
                f.parse_int(Some(&mut out.ss), n)?;
                f.skip_th(sfx);
            }
            MS => {
                let len = f.parse_int_len(Some(&mut out.ms), 3, n)?;
                out.ms = out.ms.wrapping_mul(match len {
                    1 => 100,
                    2 => 10,
                    _ => 1,
                });
                f.skip_th(sfx);
            }
            FF1 | FF2 | FF3 | FF4 | FF5 | FF6 | US => {
                let len = if kw.id == US {
                    6
                } else {
                    out.ff = kw.id as i32 - FF1 as i32 + 1;
                    out.ff as usize
                };
                let len = f.parse_int_len(Some(&mut out.us), len, n)?;
                out.us = out.us.wrapping_mul(match len {
                    1 => 100000,
                    2 => 10000,
                    3 => 1000,
                    4 => 100,
                    5 => 10,
                    _ => 1,
                });
                f.skip_th(sfx);
            }
            SSSS => {
                f.parse_int(Some(&mut out.ssss), n)?;
                f.skip_th(sfx);
            }
            tz | TZ | OF => {
                let mut zoned = false;
                if kw.id != OF {
                    if let Some((len, off, tzp)) = decode_timezone_abbrev_prefix(&inp[f.s..], cfg) {
                        out.has_tz = true;
                        out.gmtoffset = off;
                        if tzp.is_some() {
                            out.abbrev = lossy(&inp[f.s..f.s + len]);
                        }
                        out.tzp = tzp;
                        out.tzsign = 0;
                        f.s += len;
                        zoned = true;
                    } else if f.at(f.s).is_ascii_alphabetic() {
                        return Err(error!(
                            fmt_err(),
                            "invalid value \"%s\" for \"%s\"",
                            lossy(&inp[f.s..]),
                            kw.name
                        )
                        .detail("Time zone abbreviation is not recognized.", vec![]));
                    }
                }
                if !zoned {
                    f.tz_sign(out, extra_skip);
                    f.parse_int_len(Some(&mut out.tzh), 2, n)?;
                    if f.at(f.s) == b':' {
                        f.s += 1;
                        f.parse_int_len(Some(&mut out.tzm), 2, n)?;
                    }
                }
            }
            TZH => {
                f.tz_sign(out, extra_skip);
                f.parse_int_len(Some(&mut out.tzh), 2, n)?;
            }
            TZM => {
                if out.tzsign == 0 {
                    out.tzsign = 1;
                }
                f.parse_int_len(Some(&mut out.tzm), 2, n)?;
            }
            A_D | B_C | a_d | b_c | AD | BC | ad | bc => {
                let arr: &[&str] = if matches!(kw.id, A_D | B_C | a_d | b_c) {
                    &ADBC_LONG
                } else {
                    &ADBC
                };
                let v = f.seq(arr, kw)?;
                set_int(&mut out.bc, v % 2, kw)?;
            }
            MONTH | Month | month => {
                let v = if sfx & S_TM != 0 {
                    f.seq_l(&cfg.locale.names[3], kw)?
                } else {
                    f.seq(&MONTHS_FULL, kw)?
                };
                set_int(&mut out.mm, v + 1, kw)?;
            }
            MON | Mon | mon => {
                let v = if sfx & S_TM != 0 {
                    f.seq_l(&cfg.locale.names[2], kw)?
                } else {
                    f.seq(&MONTHS, kw)?
                };
                set_int(&mut out.mm, v + 1, kw)?;
            }
            MM => {
                f.parse_int(Some(&mut out.mm), n)?;
                f.skip_th(sfx);
            }
            DAY | Day | day | DY | Dy | dy => {
                let full = matches!(kw.id, DAY | Day | day);
                let arr: &[&str] = if full { &DAYS } else { &DAYS_SHORT };
                let v = if sfx & S_TM != 0 {
                    f.seq_l(&cfg.locale.names[full as usize], kw)?
                } else {
                    f.seq(arr, kw)?
                };
                set_int(&mut out.d, v, kw)?;
                out.d = out.d.wrapping_add(1);
            }
            DDD => {
                f.parse_int(Some(&mut out.ddd), n)?;
                f.skip_th(sfx);
            }
            IDDD => {
                f.parse_int_len(Some(&mut out.ddd), 3, n)?;
                f.skip_th(sfx);
            }
            DD => {
                f.parse_int(Some(&mut out.dd), n)?;
                f.skip_th(sfx);
            }
            Dk::D => {
                f.parse_int(Some(&mut out.d), n)?;
                f.skip_th(sfx);
            }
            ID => {
                f.parse_int_len(Some(&mut out.d), 1, n)?;
                out.d = out.d.wrapping_add(1);
                if out.d > 7 {
                    out.d = 1;
                }
                f.skip_th(sfx);
            }
            WW | IW => {
                f.parse_int(Some(&mut out.ww), n)?;
                f.skip_th(sfx);
            }
            Q => {
                // Parsed but ignored: which date in the quarter is unclear.
                f.parse_int(None, n)?;
                f.skip_th(sfx);
            }
            CC => {
                f.parse_int(Some(&mut out.cc), n)?;
                f.skip_th(sfx);
            }
            Y_YYY => {
                let rest = &inp[f.s..];
                let Some((millennia, years, nch)) = scan_y_yyy(rest) else {
                    return Err(error!(
                        fmt_err(),
                        "invalid value \"%s\" for \"%s\"",
                        lossy(rest),
                        "Y,YYY"
                    ));
                };
                let Some(years) = millennia
                    .checked_mul(1000)
                    .and_then(|m| years.checked_add(m))
                else {
                    return Err(error!(
                        sqlstate::DATETIME_FIELD_OVERFLOW,
                        "value for \"%s\" in source string is out of range", "Y,YYY"
                    ));
                };
                set_int(&mut out.year, years, kw)?;
                out.yysz = 4;
                f.s += nch;
                f.skip_th(sfx);
            }
            YYYY | IYYY => {
                f.parse_int(Some(&mut out.year), n)?;
                out.yysz = 4;
                f.skip_th(sfx);
            }
            YYY | IYY | YY | IY | Y | I => {
                let len = f.parse_int(Some(&mut out.year), n)?;
                if len < 4 {
                    out.year = adjust_partial_year_to_2020(out.year);
                }
                out.yysz = match kw.id {
                    YYY | IYY => 3,
                    YY | IY => 2,
                    _ => 1,
                };
                f.skip_th(sfx);
            }
            RM | rm => {
                let v = f.seq(&RM_LOWER, kw)?;
                set_int(&mut out.mm, 12 - v, kw)?;
            }
            W => {
                f.parse_int(Some(&mut out.w), n)?;
                f.skip_th(sfx);
            }
            J => {
                f.parse_int(Some(&mut out.j), n)?;
                f.skip_th(sfx);
            }
        }
        // Ignore all spaces after fields
        if !fx_mode {
            extra_skip = 0;
            while f.s < inp.len() && is_space(inp[f.s]) {
                f.s += 1;
                extra_skip += 1;
            }
        }
        n += 1;
    }
    // standard mode: no unmatched pattern, no trailing characters
    if std {
        if n < nodes.len() {
            return Err(error!(
                fmt_err(),
                "input string is too short for datetime format"
            ));
        }
        while f.s < inp.len() && is_space(inp[f.s]) {
            f.s += 1;
        }
        if f.s < inp.len() {
            return Err(error!(
                fmt_err(),
                "trailing characters remain in input string after datetime format"
            ));
        }
    }
    Ok(())
}

/// `sscanf(s, "%d,%03d%n")`: (millennia, years, bytes consumed).
fn scan_y_yyy(s: &[u8]) -> Option<(i32, i32, usize)> {
    let (m, k, _) = strtol(s);
    if k == 0 || s.get(k) != Some(&b',') {
        return None;
    }
    let mut i = k + 1;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    // %03d: at most 3 characters, sign included
    let field = &s[i..(i + 3).min(s.len())];
    let (y, k2, _) = strtol(field);
    if k2 == 0 {
        return None;
    }
    Some((m as i32, y as i32, i + k2))
}

fn adjust_partial_year_to_2020(year: i32) -> i32 {
    if year < 70 {
        year + 2000
    } else if year < 100 {
        year + 1900
    } else if year < 520 {
        year + 2000
    } else if year < 1000 {
        year + 1000
    } else {
        year
    }
}

/// `do_to_timestamp`: (tm, fsec, zone offset seconds west if given,
/// fractional precision).
fn do_to_timestamp(
    date_txt: &[u8],
    fmt: &[u8],
    cfg: &DateTimeConfig,
) -> Result<(Tm, Fsec, Option<i32>, i32)> {
    do_to_timestamp_std(date_txt, fmt, cfg, false).map(|r| (r.0, r.1, r.2, r.3))
}

/// [`do_to_timestamp`] with standard mode, also returning the picture's
/// `DCH_datetime_type` flags.
fn do_to_timestamp_std(
    date_txt: &[u8],
    fmt: &[u8],
    cfg: &DateTimeConfig,
    std: bool,
) -> Result<(Tm, Fsec, Option<i32>, i32, u32)> {
    let mut flags = 0;
    let date_str = lossy(date_txt);
    let mut tm = Tm {
        mday: 1,
        mon: 1,
        ..Default::default()
    };
    let mut fsec: Fsec = 0;
    let mut fmask = 0;
    let mut tmfc = TmFromChar::default();
    if !fmt.is_empty() {
        let nodes = if std {
            parse_format(fmt, DCH, true, true, |_| Ok(()))?
        } else {
            dch_parse(fmt)
        };
        dch_from_char(&nodes, date_txt, &mut tmfc, cfg, std)?;
        flags = dch_datetime_type(&nodes);
    }
    let overflow = || date_time_parse_error(&DtErr::FieldOverflow, &date_str, "timestamp");

    if tmfc.ssss != 0 {
        let mut x = tmfc.ssss;
        tm.hour = x / 3600;
        x %= 3600;
        tm.min = x / 60;
        x %= 60;
        tm.sec = x;
    }
    if tmfc.ss != 0 {
        tm.sec = tmfc.ss;
    }
    if tmfc.mi != 0 {
        tm.min = tmfc.mi;
    }
    if tmfc.hh != 0 {
        tm.hour = tmfc.hh;
    }
    if tmfc.clock_12_hour {
        if tm.hour < 1 || tm.hour > 12 {
            return Err(error!(
                fmt_err(),
                "hour \"%d\" is invalid for the 12-hour clock", tm.hour
            )
            .hint(
                "Use the 24-hour clock, or give an hour between 1 and 12.",
                vec![],
            ));
        }
        if tmfc.pm != 0 && tm.hour < 12 {
            tm.hour += 12;
        } else if tmfc.pm == 0 && tm.hour == 12 {
            tm.hour = 0;
        }
    }

    if tmfc.year != 0 {
        // CC with YY (or Y): YY are the low-order digits in that century.
        if tmfc.cc != 0 && tmfc.yysz <= 2 {
            if tmfc.bc != 0 {
                tmfc.cc = tmfc.cc.wrapping_neg();
            }
            tm.year = tmfc.year % 100;
            if tm.year != 0 {
                let y = if tmfc.cc >= 0 {
                    (tmfc.cc - 1)
                        .checked_mul(100)
                        .and_then(|t| tm.year.checked_add(t))
                } else {
                    (tmfc.cc + 1)
                        .checked_mul(100)
                        .and_then(|t| t.checked_sub(tm.year))
                        .and_then(|t| t.checked_add(1))
                };
                tm.year = y.ok_or_else(|| {
                    date_time_parse_error(&DtErr::FieldOverflow, &date_str, "timestamp")
                })?;
            } else {
                tm.year = tmfc
                    .cc
                    .wrapping_mul(100)
                    .wrapping_add(if tmfc.cc >= 0 { 0 } else { 1 });
            }
        } else {
            tm.year = tmfc.year;
            if tmfc.bc != 0 {
                tm.year = tm.year.wrapping_neg();
            }
            if tm.year < 0 {
                tm.year += 1;
            }
        }
        fmask |= dtk_m(YEAR);
    } else if tmfc.cc != 0 {
        if tmfc.bc != 0 {
            tmfc.cc = tmfc.cc.wrapping_neg();
        }
        let y = if tmfc.cc >= 0 {
            (tmfc.cc - 1)
                .checked_mul(100)
                .and_then(|t| t.checked_add(1))
        } else {
            tmfc.cc.checked_mul(100).and_then(|t| t.checked_add(1))
        };
        tm.year = y.ok_or_else(overflow)?;
        fmask |= dtk_m(YEAR);
    }

    if tmfc.j != 0 {
        (tm.year, tm.mon, tm.mday) = j2date(tmfc.j);
        fmask |= DTK_DATE_M;
    }

    if tmfc.ww != 0 {
        if tmfc.mode == Some(Mode::IsoWeek) {
            // without D, the date is the Monday of that ISO week
            if tmfc.d != 0 {
                (tm.year, tm.mon, tm.mday) = isoweekdate2date(tmfc.ww, tmfc.d, tm.year);
            } else {
                (tm.mon, tm.mday) = isoweek2date(tmfc.ww, &mut tm.year);
            }
            fmask |= DTK_DATE_M;
        } else {
            tmfc.ddd = (tmfc.ww.checked_sub(1))
                .and_then(|t| t.checked_mul(7))
                .and_then(|t| t.checked_add(1))
                .ok_or_else(overflow)?;
        }
    }
    if tmfc.w != 0 {
        tmfc.dd = (tmfc.w.checked_sub(1))
            .and_then(|t| t.checked_mul(7))
            .and_then(|t| t.checked_add(1))
            .ok_or_else(overflow)?;
    }
    if tmfc.dd != 0 {
        tm.mday = tmfc.dd;
        fmask |= dtk_m(DAY);
    }
    if tmfc.mm != 0 {
        tm.mon = tmfc.mm;
        fmask |= dtk_m(MONTH);
    }

    if tmfc.ddd != 0 && (tm.mon <= 1 || tm.mday <= 1) {
        // Month and day not set: derive them from the day of year.
        if tm.year == 0 && tmfc.bc == 0 {
            return Err(error!(
                fmt_err(),
                "cannot calculate day of year without year information"
            ));
        }
        if tmfc.mode == Some(Mode::IsoWeek) {
            let j0 = isoweek2j(tm.year, 1).wrapping_sub(1);
            (tm.year, tm.mon, tm.mday) = j2date(j0.wrapping_add(tmfc.ddd));
            fmask |= DTK_DATE_M;
        } else {
            const YSUM: [[i32; 13]; 2] = [
                [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334, 365],
                [0, 31, 60, 91, 121, 152, 182, 213, 244, 274, 305, 335, 366],
            ];
            let y = &YSUM[isleap(tm.year) as usize];
            let i = (1..=12).find(|&i| tmfc.ddd <= y[i]).unwrap_or(13);
            if tm.mon <= 1 {
                tm.mon = i as i32;
            }
            if tm.mday <= 1 {
                tm.mday = tmfc.ddd.wrapping_sub(y[i - 1]);
            }
            fmask |= dtk_m(MONTH) | dtk_m(DAY);
        }
    }

    if tmfc.ms != 0 {
        fsec = tmfc
            .ms
            .checked_mul(1000)
            .and_then(|t| fsec.checked_add(t))
            .ok_or_else(overflow)?;
    }
    if tmfc.us != 0 {
        fsec = fsec.wrapping_add(tmfc.us);
    }

    if fmask != 0 && validate_date(fmask, true, false, false, &mut tm).is_err() {
        // always FIELD_OVERFLOW: the DateStyle hint would be irrelevant
        return Err(overflow());
    }
    if !(0..24).contains(&tm.hour)
        || !(0..60).contains(&tm.min)
        || !(0..60).contains(&tm.sec)
        || !(0..USECS_PER_SEC as i32).contains(&fsec)
    {
        return Err(overflow());
    }

    let mut tz = None;
    if tmfc.tzsign != 0 {
        if tmfc.tzh < 0 || tmfc.tzh > MAX_TZDISP_HOUR || tmfc.tzm < 0 || tmfc.tzm >= 60 {
            return Err(date_time_parse_error(
                &DtErr::TzdispOverflow,
                &date_str,
                "timestamp",
            ));
        }
        let off = (tmfc.tzh * 60 + tmfc.tzm) * 60;
        tz = Some(if tmfc.tzsign > 0 { -off } else { off });
    } else if tmfc.has_tz {
        tz = Some(match &tmfc.tzp {
            None => -tmfc.gmtoffset,
            Some(z) => determine_timezone_abbrev_offset(&mut tm, &tmfc.abbrev, z),
        });
    }
    Ok((tm, fsec, tz, tmfc.ff, flags))
}

/// `to_timestamp(text, text)`.
pub fn to_timestamp(date_txt: &[u8], fmt: &[u8], cfg: &DateTimeConfig) -> Result<TimestampTz> {
    let (mut tm, fsec, tz, fprec) = do_to_timestamp(date_txt, fmt, cfg)?;
    let tz = tz.unwrap_or_else(|| determine_timezone_offset(&mut tm, &cfg.timezone));
    let mut result = tm2timestamp(&tm, fsec, Some(tz)).map_err(|_| ts_range())?;
    if fprec != 0 {
        adjust_timestamp_for_typmod(&mut result, fprec)?;
    }
    Ok(result)
}

/// `to_date(text, text)`.
pub fn to_date(date_txt: &[u8], fmt: &[u8], cfg: &DateTimeConfig) -> Result<DateAdt> {
    let (tm, _, _, _) = do_to_timestamp(date_txt, fmt, cfg)?;
    let range = || {
        error!(
            sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
            "date out of range: \"%s\"",
            lossy(date_txt)
        )
    };
    if !is_valid_julian(tm.year, tm.mon, tm.mday) {
        return Err(range());
    }
    let result = date2j(tm.year, tm.mon, tm.mday) - POSTGRES_EPOCH_JDATE;
    if !is_valid_date(result as i64) {
        return Err(range());
    }
    Ok(result)
}

// ---------------------------------------------------------------- number keywords

#[allow(non_camel_case_types, clippy::upper_case_acronyms)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Nk {
    COMMA,
    DEC,
    N0,
    N9,
    B,
    C,
    D,
    E,
    FM,
    G,
    L,
    MI,
    PL,
    PR,
    RN,
    SG,
    SP,
    S,
    TH,
    V,
    rn,
    th,
}

macro_rules! num_keywords {
    ($($name:literal $id:ident),* $(,)?) => {
        &[$(Kw { name: $name, id: Nk::$id, is_digit: false, mode: Mode::None }),*]
    };
}

/// `NUM_keywords`.
static NUM: &[Kw<Nk>] = num_keywords![
    "," COMMA, "." DEC, "0" N0, "9" N9, "B" B, "C" C, "D" D, "EEEE" E, "FM" FM, "G" G,
    "L" L, "MI" MI, "PL" PL, "PR" PR, "RN" RN, "SG" SG, "SP" SP, "S" S, "TH" TH, "V" V,
    "b" B, "c" C, "d" D, "eeee" E, "fm" FM, "g" G, "l" L, "mi" MI, "pl" PL, "pr" PR,
    "rn" rn, "sg" SG, "sp" SP, "s" S, "th" th, "v" V,
];

// NUM_F_*
const F_DECIMAL: u32 = 1 << 1;
const F_LDECIMAL: u32 = 1 << 2;
const F_ZERO: u32 = 1 << 3;
const F_BLANK: u32 = 1 << 4;
const F_FILLMODE: u32 = 1 << 5;
const F_LSIGN: u32 = 1 << 6;
const F_BRACKET: u32 = 1 << 7;
const F_MINUS: u32 = 1 << 8;
const F_PLUS: u32 = 1 << 9;
const F_ROMAN: u32 = 1 << 10;
const F_MULTI: u32 = 1 << 11;
const F_PLUS_POST: u32 = 1 << 12;
const F_MINUS_POST: u32 = 1 << 13;
const F_EEEE: u32 = 1 << 14;

/// `NUM_LSIGN_*`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum LSign {
    Pre,
    Post,
    #[default]
    None,
}

/// `NUMDesc`.
#[derive(Clone, Default, Debug)]
struct NumDesc {
    pre: i32,
    post: i32,
    lsign: LSign,
    flag: u32,
    pre_lsign_num: i32,
    multi: i32,
    zero_start: i32,
    zero_end: i32,
    /// `need_locale`: D, S (locale sign), L or G is in the picture.
    need_locale: bool,
}

/// `NUM_prepare_locale`: the symbols a picture writes and reads.
struct NumSyms {
    neg: Vec<u8>,
    pos: Vec<u8>,
    decimal: Vec<u8>,
    thousands: Vec<u8>,
    currency: Vec<u8>,
}

fn num_syms(num: &NumDesc, loc: &Locale) -> NumSyms {
    let or = |s: &[u8], d: &[u8]| if s.is_empty() { d.to_vec() } else { s.to_vec() };
    if !num.need_locale {
        return NumSyms {
            neg: b"-".to_vec(),
            pos: b"+".to_vec(),
            decimal: b".".to_vec(),
            thousands: b",".to_vec(),
            currency: b" ".to_vec(),
        };
    }
    // signs and the currency symbol are monetary, the rest numeric
    let decimal = if num.is(F_LDECIMAL) {
        or(&loc.num.decimal_point, b".")
    } else {
        b".".to_vec()
    };
    // thousands separator must not match the decimal point symbol
    let thousands = or(
        &loc.num.thousands_sep,
        if decimal != b"," { b"," } else { b"." },
    );
    NumSyms {
        neg: or(&loc.mon.negative_sign, b"-"),
        pos: or(&loc.mon.positive_sign, b"+"),
        decimal,
        thousands,
        currency: or(&loc.mon.currency_symbol, b" "),
    }
}

/// `NUM_add_locale_symbol`'s clip: at most `NUM_MAX_ITEM_SIZ` (8) bytes,
/// not splitting a character.
fn clip8(s: &[u8]) -> &[u8] {
    let mut n = s.len().min(8);
    while n < s.len() && n > 0 && s[n] & 0xc0 == 0x80 {
        n -= 1;
    }
    &s[..n]
}

impl NumDesc {
    fn is(&self, f: u32) -> bool {
        self.flag & f != 0
    }
}

fn syntax(msg: &'static str) -> PgError {
    PgError::new(errors::Severity::Error, sqlstate::SYNTAX_ERROR, msg, vec![])
}

/// `NUMDesc_prepare`.
fn num_prepare(num: &mut NumDesc, id: Nk) -> Result<()> {
    if num.is(F_EEEE) && id != Nk::E {
        return Err(syntax("\"EEEE\" must be the last pattern used"));
    }
    match id {
        Nk::N9 => {
            if num.is(F_BRACKET) {
                return Err(syntax("\"9\" must be ahead of \"PR\""));
            }
            if num.is(F_MULTI) {
                num.multi += 1;
            } else if num.is(F_DECIMAL) {
                num.post += 1;
            } else {
                num.pre += 1;
            }
        }
        Nk::N0 => {
            if num.is(F_BRACKET) {
                return Err(syntax("\"0\" must be ahead of \"PR\""));
            }
            if !num.is(F_ZERO) && !num.is(F_DECIMAL) {
                num.flag |= F_ZERO;
                num.zero_start = num.pre + 1;
            }
            if !num.is(F_DECIMAL) {
                num.pre += 1;
            } else {
                num.post += 1;
            }
            num.zero_end = num.pre + num.post;
        }
        Nk::B => {
            if num.pre == 0 && num.post == 0 && !num.is(F_ZERO) {
                num.flag |= F_BLANK;
            }
        }
        Nk::D | Nk::DEC => {
            if id == Nk::D {
                num.flag |= F_LDECIMAL;
                num.need_locale = true;
            }
            if num.is(F_DECIMAL) {
                return Err(syntax("multiple decimal points"));
            }
            if num.is(F_MULTI) {
                return Err(syntax("cannot use \"V\" and decimal point together"));
            }
            num.flag |= F_DECIMAL;
        }
        Nk::FM => num.flag |= F_FILLMODE,
        Nk::S => {
            if num.is(F_LSIGN) {
                return Err(syntax("cannot use \"S\" twice"));
            }
            if num.is(F_PLUS) || num.is(F_MINUS) || num.is(F_BRACKET) {
                return Err(syntax(
                    "cannot use \"S\" and \"PL\"/\"MI\"/\"SG\"/\"PR\" together",
                ));
            }
            if !num.is(F_DECIMAL) {
                num.lsign = LSign::Pre;
                num.pre_lsign_num = num.pre;
                num.need_locale = true;
                num.flag |= F_LSIGN;
            } else if num.lsign == LSign::None {
                num.lsign = LSign::Post;
                num.need_locale = true;
                num.flag |= F_LSIGN;
            }
        }
        Nk::MI => {
            if num.is(F_LSIGN) {
                return Err(syntax("cannot use \"S\" and \"MI\" together"));
            }
            num.flag |= F_MINUS;
            if num.is(F_DECIMAL) {
                num.flag |= F_MINUS_POST;
            }
        }
        Nk::PL => {
            if num.is(F_LSIGN) {
                return Err(syntax("cannot use \"S\" and \"PL\" together"));
            }
            num.flag |= F_PLUS;
            if num.is(F_DECIMAL) {
                num.flag |= F_PLUS_POST;
            }
        }
        Nk::SG => {
            if num.is(F_LSIGN) {
                return Err(syntax("cannot use \"S\" and \"SG\" together"));
            }
            num.flag |= F_MINUS | F_PLUS;
        }
        Nk::PR => {
            if num.is(F_LSIGN) || num.is(F_PLUS) || num.is(F_MINUS) {
                return Err(syntax(
                    "cannot use \"PR\" and \"S\"/\"PL\"/\"MI\"/\"SG\" together",
                ));
            }
            num.flag |= F_BRACKET;
        }
        Nk::L | Nk::G => num.need_locale = true,
        Nk::RN | Nk::rn => {
            if num.is(F_ROMAN) {
                return Err(syntax("cannot use \"RN\" twice"));
            }
            num.flag |= F_ROMAN;
        }
        Nk::V => {
            if num.is(F_DECIMAL) {
                return Err(syntax("cannot use \"V\" and decimal point together"));
            }
            num.flag |= F_MULTI;
        }
        Nk::E => {
            if num.is(F_EEEE) {
                return Err(syntax("cannot use \"EEEE\" twice"));
            }
            if num.is(F_BLANK
                | F_FILLMODE
                | F_LSIGN
                | F_BRACKET
                | F_MINUS
                | F_PLUS
                | F_ROMAN
                | F_MULTI)
            {
                return Err(
                    syntax("\"EEEE\" is incompatible with other formats").detail(
                        "\"EEEE\" may only be used together with digit and decimal point patterns.",
                        vec![],
                    ),
                );
            }
            num.flag |= F_EEEE;
        }
        _ => {}
    }
    if num.is(F_ROMAN) && num.flag & !(F_ROMAN | F_FILLMODE) != 0 {
        return Err(syntax("\"RN\" is incompatible with other formats")
            .detail("\"RN\" may only be used together with \"FM\".", vec![]));
    }
    Ok(())
}

/// `NUM_cache`: the parsed picture and its description.
fn num_parse(fmt: &[u8]) -> Result<(Vec<Node<Nk>>, NumDesc)> {
    let mut num = NumDesc::default();
    let nodes = parse_format(fmt, NUM, false, false, |id| num_prepare(&mut num, *id))?;
    Ok((nodes, num))
}

/// `int_to_roman`: 1..=3999, else 15 `#`s.
fn int_to_roman(number: i32) -> String {
    if !(1..=3999).contains(&number) {
        return "#".repeat(15);
    }
    const RM1: [&str; 9] = ["I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX"];
    const RM10: [&str; 9] = ["X", "XX", "XXX", "XL", "L", "LX", "LXX", "LXXX", "XC"];
    const RM100: [&str; 9] = ["C", "CC", "CCC", "CD", "D", "DC", "DCC", "DCCC", "CM"];
    let digits = number.to_string();
    let mut out = String::new();
    for (i, c) in digits.bytes().enumerate() {
        let len = digits.len() - i;
        if c == b'0' {
            continue;
        }
        let num = (c - b'1') as usize;
        match len {
            4 => out.push_str(&"M".repeat(num + 1)),
            3 => out.push_str(RM100[num]),
            2 => out.push_str(RM10[num]),
            _ => out.push_str(RM1[num]),
        }
    }
    out
}

fn roman_val(c: u8) -> i32 {
    match c {
        b'I' => 1,
        b'V' => 5,
        b'X' => 10,
        b'L' => 50,
        b'C' => 100,
        b'D' => 500,
        b'M' => 1000,
        _ => 0,
    }
}

/// `roman_to_int`: standard-form numerals at `*p` (advanced past what it
/// reads), or `None` if invalid.
fn roman_to_int(inp: &[u8], p: &mut usize) -> Option<i32> {
    while *p < inp.len() && is_space(inp[*p]) {
        *p += 1;
    }
    let mut chars = vec![];
    while chars.len() < 15 && *p < inp.len() {
        let c = inp[*p].to_ascii_uppercase();
        if roman_val(c) == 0 {
            break;
        }
        chars.push(c);
        *p += 1;
    }
    if chars.is_empty() {
        return None;
    }
    let valid_sub = |c: u8, n: u8| {
        matches!(
            (c, n),
            (b'I', b'V' | b'X') | (b'X', b'L' | b'C') | (b'C', b'D' | b'M')
        )
    };
    let (mut result, mut repeat) = (0, 1);
    let (mut v_count, mut l_count, mut d_count) = (0, 0, 0);
    let mut sub_seen = false;
    let mut last_sub = 0;
    let mut i = 0;
    while i < chars.len() {
        let (c, cv) = (chars[i], roman_val(chars[i]));
        if sub_seen && cv >= last_sub {
            return None;
        }
        let bad = |v: i32, vc: i32, lc: i32, dc: i32| {
            (vc != 0 && v >= 5) || (lc != 0 && v >= 50) || (dc != 0 && v >= 500)
        };
        if bad(cv, v_count, l_count, d_count) {
            return None;
        }
        match c {
            b'V' => v_count += 1,
            b'L' => l_count += 1,
            b'D' => d_count += 1,
            _ => {}
        }
        if i + 1 < chars.len() {
            let (nc, nv) = (chars[i + 1], roman_val(chars[i + 1]));
            if cv < nv {
                if !valid_sub(c, nc) || repeat > 1 || bad(nv, v_count, l_count, d_count) {
                    return None;
                }
                match nc {
                    b'V' => v_count += 1,
                    b'L' => l_count += 1,
                    b'D' => d_count += 1,
                    _ => {}
                }
                i += 1;
                repeat = 1;
                sub_seen = true;
                last_sub = cv;
                result += nv - cv;
            } else {
                if c == nc {
                    repeat += 1;
                    if repeat > 3 {
                        return None;
                    }
                } else {
                    repeat = 1;
                }
                result += cv;
            }
        } else {
            result += cv;
        }
        i += 1;
    }
    Some(result)
}

/// `NUMProc` for `to_char`: `number` is the digit string (NUL-terminated
/// like C, so `number_p` can sit on the terminator).
struct NumOut<'a> {
    num: &'a mut NumDesc,
    sign: u8,
    sign_wrote: bool,
    num_count: i32,
    num_in: bool,
    num_curr: i32,
    out_pre_spaces: i32,
    number: Vec<u8>,
    number_p: usize,
    last_relevant: Option<usize>,
    out: Vec<u8>,
    syms: NumSyms,
}

impl NumOut<'_> {
    fn predec_space(&self) -> bool {
        !self.num.is(F_ZERO) && self.number_p == 0 && self.number[0] == b'0' && self.num.post != 0
    }
    /// `NUM_add_locale_symbol` of the locale's sign.
    fn locale_sign(&mut self) {
        let s = if self.sign == b'-' {
            &self.syms.neg
        } else {
            &self.syms.pos
        };
        self.out.extend_from_slice(clip8(s));
    }
    fn last_relevant_is_dot(&self) -> bool {
        self.last_relevant.is_some_and(|l| self.number[l] == b'.')
    }

    /// `NUM_numpart_to_char`.
    fn numpart(&mut self, id: Nk) {
        if self.num.is(F_ROMAN) {
            return;
        }
        self.num_in = false;
        let fill = self.num.is(F_FILLMODE);
        // Write the sign if a real digit comes next ("9.9" → " .1").
        if !self.sign_wrote
            && (self.num_curr >= self.out_pre_spaces
                || (self.num.is(F_ZERO) && self.num.zero_start == self.num_curr))
            && (!self.predec_space() || self.last_relevant_is_dot())
        {
            if self.num.is(F_LSIGN) {
                if self.num.lsign == LSign::Pre {
                    self.locale_sign();
                    self.sign_wrote = true;
                }
            } else if self.num.is(F_BRACKET) {
                self.out.push(if self.sign == b'+' { b' ' } else { b'<' });
                self.sign_wrote = true;
            } else if self.sign == b'+' {
                if !fill {
                    self.out.push(b' ');
                }
                self.sign_wrote = true;
            } else if self.sign == b'-' {
                self.out.push(b'-');
                self.sign_wrote = true;
            }
        }

        if matches!(id, Nk::N9 | Nk::N0 | Nk::D | Nk::DEC) {
            let cur = self.number[self.number_p];
            if self.num_curr < self.out_pre_spaces
                && (self.num.zero_start > self.num_curr || !self.num.is(F_ZERO))
            {
                if !fill {
                    self.out.push(b' ');
                }
            } else if self.num.is(F_ZERO)
                && self.num_curr < self.out_pre_spaces
                && self.num.zero_start <= self.num_curr
            {
                self.out.push(b'0');
                self.num_in = true;
            } else {
                if cur == b'.' {
                    if !self.last_relevant_is_dot() || fill {
                        self.out.extend_from_slice(clip8(&self.syms.decimal));
                    }
                } else if self
                    .last_relevant
                    .is_some_and(|l| self.number_p > l && id != Nk::N0)
                {
                    // past the last relevant digit: FM drops it
                } else if self.predec_space() {
                    if !fill {
                        self.out.push(b' ');
                    } else if self.last_relevant_is_dot() {
                        self.out.push(b'0');
                    }
                } else if cur != 0 {
                    self.out.push(cur);
                    self.num_in = true;
                }
                if cur != 0 {
                    self.number_p += 1;
                }
            }

            let mut end =
                self.num_count + (self.out_pre_spaces != 0) as i32 + self.num.is(F_DECIMAL) as i32;
            if self.last_relevant == Some(self.number_p) {
                end = self.num_curr;
            }
            if self.num_curr + 1 == end {
                if self.sign_wrote && self.num.is(F_BRACKET) {
                    self.out.push(if self.sign == b'+' { b' ' } else { b'>' });
                } else if self.num.is(F_LSIGN) && self.num.lsign == LSign::Post {
                    self.locale_sign();
                }
            }
        }
        self.num_curr += 1;
    }
}

/// `get_last_relevant_decnum`: the last non-zero digit after the point
/// (or the point itself); `None` without a point.
fn last_relevant_decnum(num: &[u8]) -> Option<usize> {
    let p = num.iter().position(|&c| c == b'.')?;
    let mut result = p;
    for (i, &c) in num.iter().enumerate().skip(p + 1) {
        if c == 0 {
            break;
        }
        if c != b'0' {
            result = i;
        }
    }
    Some(result)
}

/// `NUM_processor` for `to_char`.
fn num_to_char(
    nodes: &[Node<Nk>],
    num: &mut NumDesc,
    number: &[u8],
    out_pre_spaces: i32,
    sign: u8,
    loc: &Locale,
) -> Result<Vec<u8>> {
    if num.zero_start != 0 {
        num.zero_start -= 1;
    }
    if num.is(F_EEEE) {
        return Ok(number.to_vec());
    }
    let sign_wrote;
    if num.is(F_PLUS) || num.is(F_MINUS) {
        // MI/PL/SG write the sign themselves
        sign_wrote = !(num.is(F_PLUS) && !num.is(F_MINUS));
    } else {
        if sign != b'-' && num.is(F_FILLMODE) {
            num.flag &= !F_BRACKET;
        }
        sign_wrote = sign == b'+' && num.is(F_FILLMODE) && !num.is(F_LSIGN);
        if num.lsign == LSign::Pre && num.pre == num.pre_lsign_num {
            num.lsign = LSign::Post;
        }
    }
    let mut num_count = num.post + num.pre - 1;
    let mut number = number.to_vec();
    number.push(0);
    let mut last_relevant = None;
    if num.is(F_FILLMODE) && num.is(F_DECIMAL) {
        last_relevant = last_relevant_decnum(&number);
        // keep digits that '0' asks for, but not past the string's end
        if let Some(l) = last_relevant
            && num.zero_end > out_pre_spaces
        {
            let last_zero = (number.len() - 2).min((num.zero_end - out_pre_spaces) as usize);
            if l < last_zero {
                last_relevant = Some(last_zero);
            }
        }
    }
    if !sign_wrote && out_pre_spaces == 0 {
        num_count += 1;
    }
    let syms = num_syms(num, loc);
    let mut np = NumOut {
        num,
        sign,
        sign_wrote,
        num_count,
        num_in: false,
        num_curr: 0,
        out_pre_spaces,
        number,
        number_p: 0,
        last_relevant,
        out: vec![],
        syms,
    };
    for n in nodes {
        let id = match n {
            Node::Text(_, ch) => {
                np.out.extend_from_slice(ch);
                continue;
            }
            Node::Action(kw, _) => kw.id,
        };
        let fill = np.num.is(F_FILLMODE);
        match id {
            Nk::N9 | Nk::N0 | Nk::DEC | Nk::D => np.numpart(id),
            Nk::COMMA => {
                if np.num_in {
                    np.out.push(b',');
                } else if !fill {
                    np.out.push(b' ');
                }
            }
            Nk::G => {
                let pat = clip8(&np.syms.thousands);
                if np.num_in {
                    np.out.extend_from_slice(pat);
                } else if !fill {
                    // as many blanks as the symbol has characters
                    let n = String::from_utf8_lossy(pat).chars().count();
                    np.out.extend(std::iter::repeat_n(b' ', n));
                }
            }
            Nk::L => np.out.extend_from_slice(clip8(&np.syms.currency)),
            Nk::RN | Nk::rn => {
                let end = np.number[np.number_p..]
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(0);
                let mut r = String::from_utf8_lossy(&np.number[np.number_p..np.number_p + end])
                    .into_owned();
                if id == Nk::rn {
                    r = r.to_ascii_lowercase();
                }
                if !fill {
                    r = format!("{r:>15}");
                }
                np.out.extend_from_slice(r.as_bytes());
            }
            Nk::th | Nk::TH => {
                if np.num.is(F_ROMAN)
                    || np.number[0] == b'#'
                    || np.sign == b'-'
                    || np.num.is(F_DECIMAL)
                {
                    continue;
                }
                let th = get_th(&np.number[..np.number.len() - 1], id == Nk::TH)?;
                np.out.extend_from_slice(th.as_bytes());
            }
            Nk::MI => {
                if np.sign == b'-' {
                    np.out.push(b'-');
                } else if !fill {
                    np.out.push(b' ');
                }
            }
            Nk::PL => {
                if np.sign == b'+' {
                    np.out.push(b'+');
                } else if !fill {
                    np.out.push(b' ');
                }
            }
            Nk::SG => np.out.push(np.sign),
            _ => {}
        }
    }
    Ok(np.out)
}

/// `NUM_processor` for `to_number`: the number string (sign, digits,
/// point) read from `inp`. Updates `num.pre`/`num.post` to what was read.
fn num_from_char(
    nodes: &[Node<Nk>],
    num: &mut NumDesc,
    inp: &[u8],
    loc: &Locale,
) -> Result<String> {
    let syms = num_syms(num, loc);
    if num.zero_start != 0 {
        num.zero_start -= 1;
    }
    if num.is(F_EEEE) {
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "\"EEEE\" not supported for input"
        ));
    }
    let len = inp.len();
    let at = |i: usize| inp.get(i).copied().unwrap_or(0);
    let starts =
        |i: usize, pat: &[u8]| !pat.is_empty() && inp.get(i..).is_some_and(|r| r.starts_with(pat));
    let mut number: Vec<u8> = vec![b' '];
    let (mut read_dec, mut read_post, mut read_pre) = (false, 0, 0);
    let mut p = 0;
    // NUM_eat_non_data_chars
    let eat = |p: &mut usize, n: usize| {
        for _ in 0..n {
            if *p >= len || b"0123456789.,+-".contains(&inp[*p]) {
                break;
            }
            *p += mblen(inp, *p);
        }
    };
    for node in nodes {
        if p >= len {
            break;
        }
        let id = match node {
            Node::Text(..) => {
                p += mblen(inp, p);
                continue;
            }
            Node::Action(kw, _) => kw.id,
        };
        let fill = num.is(F_FILLMODE);
        match id {
            Nk::N9 | Nk::N0 | Nk::DEC | Nk::D => {
                // NUM_numpart_from_char
                'part: {
                    if at(p) == b' ' {
                        p += 1;
                    }
                    if p >= len {
                        break 'part;
                    }
                    if number[0] == b' '
                        && matches!(id, Nk::N0 | Nk::N9)
                        && read_pre + read_post == 0
                    {
                        let c = at(p);
                        if num.is(F_LSIGN) && num.lsign == LSign::Pre {
                            if starts(p, &syms.neg) {
                                p += syms.neg.len();
                                number[0] = b'-';
                            } else if starts(p, &syms.pos) {
                                p += syms.pos.len();
                                number[0] = b'+';
                            }
                        } else if c == b'-' || (num.is(F_BRACKET) && c == b'<') {
                            number[0] = b'-';
                            p += 1;
                        } else if c == b'+' {
                            number[0] = b'+';
                            p += 1;
                        }
                    }
                    if p >= len {
                        break 'part;
                    }
                    let mut isread = false;
                    if at(p).is_ascii_digit() {
                        if read_dec && read_post == num.post {
                            break 'part;
                        }
                        number.push(at(p));
                        if read_dec {
                            read_post += 1;
                        } else {
                            read_pre += 1;
                        }
                        isread = true;
                    } else if num.is(F_DECIMAL) && !read_dec && starts(p, &syms.decimal) {
                        p += syms.decimal.len() - 1;
                        number.push(b'.');
                        read_dec = true;
                        isread = true;
                    }
                    if p >= len {
                        break 'part;
                    }
                    // a sign after the last digit
                    if number[0] == b' ' && read_pre + read_post > 0 {
                        if num.is(F_LSIGN) && isread && p + 1 < len && !at(p + 1).is_ascii_digit() {
                            if starts(p + 1, &syms.neg) {
                                p += syms.neg.len();
                                number[0] = b'-';
                            } else if starts(p + 1, &syms.pos) {
                                p += syms.pos.len();
                                number[0] = b'+';
                            }
                        } else if !isread
                            && !num.is(F_LSIGN)
                            && (num.is(F_PLUS) || num.is(F_MINUS))
                            && (at(p) == b'-' || at(p) == b'+')
                        {
                            number[0] = at(p);
                        }
                    }
                }
            }
            Nk::COMMA => {
                if fill || at(p) != b',' {
                    continue;
                }
            }
            Nk::G => {
                // only an input that matches the separator is skipped
                if fill || !starts(p, &syms.thousands) {
                    continue;
                }
                p += syms.thousands.len() - 1;
            }
            Nk::L => {
                eat(
                    &mut p,
                    String::from_utf8_lossy(&syms.currency).chars().count(),
                );
                continue;
            }
            Nk::RN | Nk::rn => {
                let Some(r) = roman_to_int(inp, &mut p) else {
                    return Err(error!(
                        sqlstate::INVALID_TEXT_REPRESENTATION,
                        "invalid Roman numeral"
                    ));
                };
                let digits = r.to_string();
                number.extend_from_slice(digits.as_bytes());
                num.pre = digits.len() as i32;
                num.post = 0;
                continue;
            }
            Nk::th | Nk::TH => {
                if num.is(F_ROMAN) || number[0] == b'#' || num.is(F_DECIMAL) {
                    continue;
                }
                eat(&mut p, 2);
                continue;
            }
            Nk::MI | Nk::PL | Nk::SG => {
                let c = at(p);
                let hit = match id {
                    Nk::MI => c == b'-',
                    Nk::PL => c == b'+',
                    _ => c == b'-' || c == b'+',
                };
                if hit {
                    number[0] = c;
                } else {
                    eat(&mut p, 1);
                    continue;
                }
            }
            _ => continue,
        }
        p += 1;
    }
    if number.len() > 1 && number.last() == Some(&b'.') {
        number.pop();
    }
    num.post = read_post;
    Ok(lossy(&number))
}

// ---------------------------------------------------------------- to_number / numeric to_char

/// `numeric_to_number`: NULL for an empty picture.
pub fn numeric_to_number(value: &[u8], fmt: &[u8], loc: &Locale) -> Result<Option<Vec<u8>>> {
    if fmt.is_empty() {
        return Ok(None);
    }
    let (nodes, mut num) = num_parse(fmt)?;
    let numstr = num_from_char(&nodes, &mut num, value, loc)?;
    let scale = num.post;
    let precision = num.pre + num.multi + scale;
    let mut result = crate::numeric_in(&numstr, ((precision << 16) | scale) + 4)?;
    if num.is(F_MULTI) {
        let x = crate::numeric_power(
            &crate::int8_numeric(10),
            &crate::int8_numeric(-num.multi as i64),
        )?;
        result = crate::numeric_mul(&result, &x)?;
    }
    Ok(Some(result))
}

/// The "overflowed" picture: `pre` + `post` + 1 `#`s with `.` at `pre`.
fn hashes(num: &NumDesc) -> Vec<u8> {
    let mut v = vec![b'#'; (num.pre + num.post + 1) as usize];
    v[num.pre as usize] = b'.';
    v
}

/// `#`s for NaN/Infinity under EEEE: sign, point, `e`, exponent sign and
/// two digits around the digits.
fn eeee_hashes(num: &NumDesc) -> Vec<u8> {
    let mut v = vec![b'#'; (num.pre + num.post + 6) as usize];
    v[0] = b' ';
    v[num.pre as usize + 1] = b'.';
    v
}

/// The digit string, sign, and pre-padding of a plain (not RN/EEEE)
/// number already rounded to the picture: `orgnum` as printed.
fn plain(num: &NumDesc, orgnum: &[u8]) -> (Vec<u8>, u8, i32) {
    let (sign, numstr) = match orgnum.strip_prefix(b"-") {
        Some(r) => (b'-', r),
        None => (b'+', orgnum),
    };
    let pre_len = numstr
        .iter()
        .position(|&c| c == b'.')
        .unwrap_or(numstr.len()) as i32;
    if pre_len < num.pre {
        (numstr.to_vec(), sign, num.pre - pre_len)
    } else if pre_len > num.pre {
        (hashes(num), sign, 0)
    } else {
        (numstr.to_vec(), sign, 0)
    }
}

/// Integers: digits plus `post` zeros after a point.
fn plain_int(num: &NumDesc, orgnum: &str) -> (Vec<u8>, u8, i32) {
    let (sign, digits) = match orgnum.strip_prefix('-') {
        Some(r) => (b'-', r),
        None => (b'+', orgnum),
    };
    let mut numstr = digits.as_bytes().to_vec();
    if num.post != 0 {
        numstr.push(b'.');
        numstr.extend(std::iter::repeat_n(b'0', num.post as usize));
    }
    let pre_len = digits.len() as i32;
    if pre_len < num.pre {
        (numstr, sign, num.pre - pre_len)
    } else if pre_len > num.pre {
        (hashes(num), sign, 0)
    } else {
        (numstr, sign, 0)
    }
}

/// NUM_TOCHAR_prepare/finish around a value-specific `numstr` builder.
fn num_to_char_with(
    fmt: &[u8],
    loc: &Locale,
    build: impl FnOnce(&mut NumDesc) -> Result<(Vec<u8>, u8, i32)>,
) -> Result<Vec<u8>> {
    if fmt.is_empty() || fmt.len() >= (i32::MAX as usize - 4) / 8 {
        return Ok(vec![]);
    }
    let (nodes, mut num) = num_parse(fmt)?;
    let (numstr, sign, out_pre_spaces) = build(&mut num)?;
    num_to_char(&nodes, &mut num, &numstr, out_pre_spaces, sign, loc)
}

/// " " before a non-negative EEEE string so signs line up.
fn sign_space(s: String) -> Vec<u8> {
    if s.starts_with('-') {
        s.into_bytes()
    } else {
        format!(" {s}").into_bytes()
    }
}

/// `numeric_to_char`.
pub fn numeric_to_char(value: &[u8], fmt: &[u8], loc: &Locale) -> Result<Vec<u8>> {
    num_to_char_with(fmt, loc, |num| {
        if num.is(F_ROMAN) {
            let v = crate::numeric_int4(value).unwrap_or(i32::MAX);
            return Ok((int_to_roman(v).into_bytes(), 0, 0));
        }
        if num.is(F_EEEE) {
            let orgnum = crate::numeric_out_sci(value, num.post);
            if matches!(orgnum.as_str(), "NaN" | "Infinity" | "-Infinity") {
                return Ok((eeee_hashes(num), 0, 0));
            }
            return Ok((sign_space(orgnum), 0, 0));
        }
        let mut val = value.to_vec();
        if num.is(F_MULTI) {
            let x = crate::numeric_power(
                &crate::int8_numeric(10),
                &crate::int8_numeric(num.multi as i64),
            )?;
            val = crate::numeric_mul(value, &x)?;
            num.pre += num.multi;
        }
        let x = crate::numeric_round(&val, num.post)?;
        Ok(plain(num, crate::numeric_out(&x).as_bytes()))
    })
}

/// `pow(10, multi)` as an int4 multiplier (`dtoi4`).
fn multi_i32(num: &mut NumDesc) -> Result<i32> {
    let m = crate::dtoi4(10f64.powf(num.multi as f64))?;
    num.pre += num.multi;
    Ok(m)
}

/// `int4_to_char`.
pub fn int4_to_char(value: i32, fmt: &[u8], loc: &Locale) -> Result<Vec<u8>> {
    num_to_char_with(fmt, loc, |num| {
        if num.is(F_ROMAN) {
            return Ok((int_to_roman(value).into_bytes(), 0, 0));
        }
        if num.is(F_EEEE) {
            return Ok((pg_e(value as f64, num.post, true, true), 0, 0));
        }
        let mut v = value;
        if num.is(F_MULTI) {
            v = crate::int4mul(v, multi_i32(num)?)?;
        }
        Ok(plain_int(num, &v.to_string()))
    })
}

/// `int8_to_char`.
pub fn int8_to_char(value: i64, fmt: &[u8], loc: &Locale) -> Result<Vec<u8>> {
    num_to_char_with(fmt, loc, |num| {
        if num.is(F_ROMAN) {
            let v = i32::try_from(value).unwrap_or(i32::MAX);
            return Ok((int_to_roman(v).into_bytes(), 0, 0));
        }
        if num.is(F_EEEE) {
            let s = crate::numeric_out_sci(&crate::int8_numeric(value), num.post);
            return Ok((sign_space(s), 0, 0));
        }
        let mut v = value;
        if num.is(F_MULTI) {
            let m = crate::dtoi8(10f64.powf(num.multi as f64))?;
            v = crate::int8mul(v, m)?;
            num.pre += num.multi;
        }
        Ok(plain_int(num, &v.to_string()))
    })
}

/// PG `snprintf` `%.*f` / `%+.*f`: NaN, Infinity spelled out, `-0`
/// keeps its sign, precision capped at 350 then zero-padded.
fn pg_f(v: f64, prec: i32) -> String {
    let (sign, a) = pg_sign(v, false);
    if v.is_nan() {
        return "NaN".into();
    }
    if a.is_infinite() {
        return format!("{sign}Infinity");
    }
    let prec = prec.max(0) as usize;
    let p = prec.min(350);
    format!("{sign}{a:.p$}{}", "0".repeat(prec - p))
}

fn pg_sign(v: f64, force: bool) -> (&'static str, f64) {
    if v < 0.0 || (v == 0.0 && v.is_sign_negative()) {
        ("-", -v)
    } else if force {
        ("+", v)
    } else {
        ("", v)
    }
}

/// PG `snprintf` `%+.*e`, with the leading `+` swapped for a space when
/// `space` (to_char's EEEE output).
fn pg_e(v: f64, prec: i32, force: bool, space: bool) -> Vec<u8> {
    let (sign, a) = pg_sign(v, force);
    let s = if v.is_nan() {
        "NaN".to_string()
    } else if a.is_infinite() {
        format!("{sign}Infinity")
    } else {
        let prec = prec.max(0) as usize;
        let p = prec.min(350);
        let r = format!("{a:.p$e}");
        let (mant, exp) = r.split_once('e').unwrap();
        let exp: i32 = exp.parse().unwrap();
        let es = if exp < 0 { '-' } else { '+' };
        format!(
            "{sign}{mant}{}e{es}{:02}",
            "0".repeat(prec - p),
            exp.unsigned_abs()
        )
    };
    let mut b = s.into_bytes();
    if space && b.first() == Some(&b'+') {
        b[0] = b' ';
    }
    b
}

/// float4/float8 to_char: `dig` = FLT_DIG / DBL_DIG.
fn float_to_char(
    fmt: &[u8],
    loc: &Locale,
    value: f64,
    dig: i32,
    roman: impl FnOnce() -> i32,
    scaled: impl FnOnce(i32) -> f64,
) -> Result<Vec<u8>> {
    num_to_char_with(fmt, loc, |num| {
        if num.is(F_ROMAN) {
            return Ok((int_to_roman(roman()).into_bytes(), 0, 0));
        }
        if num.is(F_EEEE) {
            if value.is_nan() || value.is_infinite() {
                return Ok((eeee_hashes(num), 0, 0));
            }
            return Ok((pg_e(value, num.post, true, true), 0, 0));
        }
        let mut val = value;
        if num.is(F_MULTI) {
            val = scaled(num.multi);
            num.pre += num.multi;
        }
        let pre_len = pg_f(val.abs(), 0).len() as i32;
        // adjust post digits to fit max float digits
        if pre_len >= dig {
            num.post = 0;
        } else if pre_len + num.post > dig {
            num.post = dig - pre_len;
        }
        Ok(plain(num, pg_f(val, num.post).as_bytes()))
    })
}

/// `float4_to_char`.
pub fn float4_to_char(value: f32, fmt: &[u8], loc: &Locale) -> Result<Vec<u8>> {
    let roman = || {
        let v = value.round_ties_even();
        if !v.is_nan() && (-2147483648.0..2147483648.0).contains(&v) {
            v as i32
        } else {
            i32::MAX
        }
    };
    let scaled = |multi: i32| (value * 10f64.powf(multi as f64) as f32) as f64;
    float_to_char(fmt, loc, value as f64, 6, roman, scaled)
}

/// `float8_to_char`.
pub fn float8_to_char(value: f64, fmt: &[u8], loc: &Locale) -> Result<Vec<u8>> {
    let roman = || {
        let v = value.round_ties_even();
        if !v.is_nan() && (-2147483648.0..2147483648.0).contains(&v) {
            v as i32
        } else {
            i32::MAX
        }
    };
    let scaled = |multi: i32| value * 10f64.powf(multi as f64);
    float_to_char(fmt, loc, value, 15, roman, scaled)
}

/// `parse_datetime` (jsonpath `.datetime()`; `strict` = standard mode):
/// the value, its type, typmod and zone offset (seconds west).
pub fn parse_datetime(
    date_txt: &str,
    fmt: &str,
    strict: bool,
    cfg: &DateTimeConfig,
) -> Result<(crate::Datum, crate::Oid, i32, i32)> {
    use crate::Datum;
    use crate::datetime::date::{adjust_time_for_typmod, tm2time, tm2timetz};
    use crate::typoid;
    let (tm, fsec, ftz, fprec, flags) =
        do_to_timestamp_std(date_txt.as_bytes(), fmt.as_bytes(), cfg, strict)?;
    let typmod = if fprec != 0 { fprec } else { -1 };
    let mut tz = 0;
    let fmt_e = |m: &'static str| PgError::new(errors::Severity::Error, fmt_err(), m, vec![]);
    if flags & DCH_DATED != 0 {
        if flags & DCH_TIMED != 0 {
            if flags & DCH_ZONED != 0 {
                let Some(z) = ftz else {
                    return Err(fmt_e(
                        "missing time zone in input string for type timestamptz",
                    ));
                };
                tz = z;
                let mut r = tm2timestamp(&tm, fsec, Some(tz)).map_err(|_| {
                    error!(
                        sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                        "timestamptz out of range"
                    )
                })?;
                adjust_timestamp_for_typmod(&mut r, typmod)?;
                return Ok((Datum::from_i64(r), typoid::TIMESTAMPTZ, typmod, tz));
            }
            let mut r = tm2timestamp(&tm, fsec, None).map_err(|_| {
                error!(
                    sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                    "timestamp out of range"
                )
            })?;
            adjust_timestamp_for_typmod(&mut r, typmod)?;
            return Ok((Datum::from_i64(r), typoid::TIMESTAMP, typmod, tz));
        }
        if flags & DCH_ZONED != 0 {
            return Err(fmt_e("datetime format is zoned but not timed"));
        }
        let range = || {
            error!(
                sqlstate::DATETIME_VALUE_OUT_OF_RANGE,
                "date out of range: \"%s\"", date_txt
            )
        };
        if !is_valid_julian(tm.year, tm.mon, tm.mday) {
            return Err(range());
        }
        let result = date2j(tm.year, tm.mon, tm.mday) - POSTGRES_EPOCH_JDATE;
        if !is_valid_date(result as i64) {
            return Err(range());
        }
        return Ok((Datum::from_i32(result), typoid::DATE, typmod, tz));
    }
    if flags & DCH_TIMED != 0 {
        if flags & DCH_ZONED != 0 {
            let Some(z) = ftz else {
                return Err(fmt_e("missing time zone in input string for type timetz"));
            };
            tz = z;
            let mut r = tm2timetz(&tm, fsec, tz);
            r.time = adjust_time_for_typmod(r.time, typmod);
            return Ok((r.datum(), typoid::TIMETZ, typmod, tz));
        }
        let r = tm2time(&tm, fsec);
        return Ok((
            Datum::from_i64(adjust_time_for_typmod(r, typmod)),
            typoid::TIME,
            typmod,
            tz,
        ));
    }
    Err(fmt_e("datetime format is not dated and not timed"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(v: &str, f: &str) -> String {
        lossy(
            &numeric_to_char(
                &crate::numeric_in(v, -1).unwrap(),
                f.as_bytes(),
                &Locale::default(),
            )
            .unwrap(),
        )
    }

    /// numeric.sql's `bool_and(to_number(to_char(i, 'RN'), 'RN') = i)`.
    #[test]
    fn roman_round_trip() {
        for i in 1..=3999 {
            let r = int4_to_char(i, b"RN", &Locale::default()).unwrap();
            let back = numeric_to_number(&r, b"RN", &Locale::default())
                .unwrap()
                .unwrap();
            assert_eq!(crate::numeric_out(&back), i.to_string());
        }
    }

    #[test]
    fn numbers() {
        assert_eq!(
            n("-34338492.215397047", "9,999,999,999,999.999"),
            "       -34,338,492.215"
        );
        assert_eq!(n("4.31", "FM9999999999999999.999999999999999"), "4.31");
        assert_eq!(n("0", "99.99"), "   .00");
        assert_eq!(n("1234", "FMRN"), "MCCXXXIV");
        assert_eq!(
            lossy(&int4_to_char(1234, b"9.99EEEE", &Locale::default()).unwrap()),
            " 1.23e+03"
        );
        assert_eq!(
            lossy(&float8_to_char(-0.0, b"9.9", &Locale::default()).unwrap()),
            " -.0"
        );
        let r = numeric_to_number(b"-34,338,492", b"99G999G999", &Locale::default())
            .unwrap()
            .unwrap();
        assert_eq!(crate::numeric_out(&r), "-34338492");
        assert_eq!(int_to_roman(3888), "MMMDCCCLXXXVIII");
        assert_eq!(roman_to_int(b"MMMDCCCLXXXVIII", &mut 0), Some(3888));
        assert_eq!(roman_to_int(b"IIII", &mut 0), None);
    }

    #[test]
    fn dates() {
        let cfg = DateTimeConfig::default();
        let ts =
            crate::datetime::timestamp::timestamp_in("1997-02-10 17:32:01.123", -1, &cfg).unwrap();
        let f = |p: &str| {
            lossy(
                &timestamp_to_char(ts, p.as_bytes(), &DateTimeConfig::default())
                    .unwrap()
                    .unwrap(),
            )
        };
        assert_eq!(
            f("DAY Day day DDD DD D"),
            "MONDAY    Monday    monday    041 10 2"
        );
        assert_eq!(
            f("FMMonth Y,YYY IYYY-IW-ID CC Q RM J"),
            "February 1,997 1997-07-1 20 1 II   2450490"
        );
        assert_eq!(f("HH:MI:SS.MS AM ddth"), "05:32:01.123 PM 10th");
        let t = to_timestamp(b"2011-12-18 23:38:15", b"YYYY-MM-DD HH24:MI:SS", &cfg).unwrap();
        assert_eq!(
            lossy(
                &timestamp_to_char(t, b"YYYY-MM-DD HH24:MI:SS", &DateTimeConfig::default())
                    .unwrap()
                    .unwrap()
            ),
            "2011-12-18 23:38:15"
        );
        let e = to_date(b"2016-13-10", b"YYYY-MM-DD", &cfg).unwrap_err();
        assert_eq!(
            e.message.render(),
            "date/time field value out of range: \"2016-13-10\""
        );
    }
}
