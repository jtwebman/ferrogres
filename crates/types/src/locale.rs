//! `lc_monetary`, `lc_numeric` and `lc_time` data: pg_locale.c's
//! `PGLC_localeconv` (number and money symbols) and `cache_locale_time`
//! (localized day and month names). Read from the OS (`locale_sys`), so
//! it matches what stock gives on the same machine; C/POSIX is built in.
//!
//! ponytail: text that is not valid UTF-8 (a Latin-1 locale) is read as
//! Latin-1, not converted from the codeset `nl_langinfo` names. Add the
//! codeset lookup if a non-UTF-8 locale matters. Without the OS calls
//! (non-unix, WASM) only C/POSIX exist.

pub use crate::locale_sys::{Names, RawConv};

/// Everything the three GUCs select, ready to use.
#[derive(Clone, Debug, PartialEq)]
pub struct Locale {
    /// `lc_numeric`'s `localeconv()` (decimal_point, thousands_sep).
    pub num: RawConv,
    /// `lc_monetary`'s `localeconv()`.
    pub mon: RawConv,
    /// `lc_time`'s names: abbreviated days, full days, abbreviated months,
    /// full months (days start at Sunday).
    pub names: Names,
}

/// The shared C locale (no allocation per statement).
pub fn c_locale() -> std::sync::Arc<Locale> {
    static C: std::sync::LazyLock<std::sync::Arc<Locale>> =
        std::sync::LazyLock::new(Default::default);
    C.clone()
}

const CHAR_MAX: i32 = 127;

fn is_c(name: &str) -> bool {
    name == "C" || name == "POSIX"
}

/// Does the OS accept `name` for a locale category (`check_locale`)?
pub fn exists(name: &str) -> bool {
    is_c(name) || os::exists(name)
}

fn c_conv() -> RawConv {
    RawConv {
        decimal_point: b".".to_vec(),
        frac_digits: CHAR_MAX,
        p_cs_precedes: CHAR_MAX,
        p_sep_by_space: CHAR_MAX,
        n_cs_precedes: CHAR_MAX,
        n_sep_by_space: CHAR_MAX,
        p_sign_posn: CHAR_MAX,
        n_sign_posn: CHAR_MAX,
        ..Default::default()
    }
}

fn c_names() -> Names {
    let s = |a: &[&str]| a.iter().map(|x| x.as_bytes().to_vec()).collect();
    [
        s(&["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]),
        s(&[
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
        ]),
        s(&[
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ]),
        s(&[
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
        ]),
    ]
}

/// Valid UTF-8 stays; anything else is taken as Latin-1.
fn utf8(b: Vec<u8>) -> Vec<u8> {
    match String::from_utf8(b) {
        Ok(s) => s.into_bytes(),
        Err(e) => e
            .into_bytes()
            .iter()
            .map(|&c| c as char)
            .collect::<String>()
            .into_bytes(),
    }
}

impl Default for Locale {
    /// The C locale.
    fn default() -> Self {
        Locale {
            num: c_conv(),
            mon: c_conv(),
            names: c_names(),
        }
    }
}

impl Locale {
    /// The data for the three GUC values (already vetted by [`exists`]; one
    /// the OS no longer knows falls back to C).
    pub fn load(monetary: &str, numeric: &str, time: &str) -> Locale {
        let conv = |name: &str| {
            let mut c = if is_c(name) {
                c_conv()
            } else {
                os::conv(name).unwrap_or_else(c_conv)
            };
            for f in [
                &mut c.decimal_point,
                &mut c.thousands_sep,
                &mut c.currency_symbol,
                &mut c.mon_decimal_point,
                &mut c.mon_thousands_sep,
                &mut c.positive_sign,
                &mut c.negative_sign,
            ] {
                *f = utf8(std::mem::take(f));
            }
            c
        };
        let names = if is_c(time) { None } else { os::names(time) };
        Locale {
            num: conv(numeric),
            mon: conv(monetary),
            names: names
                .map(|n| n.map(|v| v.into_iter().map(utf8).collect()))
                .unwrap_or_else(c_names),
        }
    }

    /// `frac_digits` as cash.c uses it: out of range means 2.
    pub fn frac_digits(&self) -> i32 {
        let f = self.mon.frac_digits;
        if (0..=10).contains(&f) { f } else { 2 }
    }
}

#[cfg(unix)]
mod os {
    pub use crate::locale_sys::{exists, localeconv_of as conv, time_names_of as names};
}
#[cfg(not(unix))]
mod os {
    use super::*;
    pub fn exists(_: &str) -> bool {
        false
    }
    pub fn conv(_: &str) -> Option<RawConv> {
        None
    }
    pub fn names(_: &str) -> Option<Names> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn c_locale_is_english() {
        let l = Locale::default();
        assert_eq!(l.names[3][0], b"January");
        assert_eq!(l.num.decimal_point, b".");
        assert_eq!(l.frac_digits(), 2);
        assert!(exists("C") && !exists("no_such_locale"));
    }

    #[cfg(unix)]
    #[test]
    fn os_locale_if_installed() {
        if exists("de_DE.UTF-8") {
            let l = Locale::load("de_DE.UTF-8", "de_DE.UTF-8", "de_DE.UTF-8");
            assert_eq!(l.num.decimal_point, b",");
            assert_eq!(l.names[3][2], "März".as_bytes());
        }
    }
}
