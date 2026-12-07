//! Which case mapping a collation's ctype gets (`str_tolower`/`str_toupper`/
//! `str_initcap`, formatting.c, and the provider's strlower/strupper/strtitle).

use crate::unicode_case::{self as u, Kind};

/// `lower()` and friends under one ctype. `u8` values index the const
/// generic `M` of modal built-ins (contrib's citext).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseMode {
    /// C/POSIX ctype: ASCII only (`asc_tolower`).
    C = 0,
    /// libc provider with a UTF-8 ctype: `towlower`/`towupper` per character
    /// (pg_locale_libc.c strlower_libc_mb, strtitle_libc_mb, strupper_libc_mb).
    Libc = 1,
    /// builtin C.UTF-8: Unicode simple case mapping.
    Simple = 2,
    /// builtin PG_UNICODE_FAST and ICU: full case mapping.
    Full = 3,
}

impl CaseMode {
    pub fn from_u8(m: u8) -> CaseMode {
        match m {
            1 => CaseMode::Libc,
            2 => CaseMode::Simple,
            3 => CaseMode::Full,
            _ => CaseMode::C,
        }
    }

    /// The mode of a libc ctype name (`C`/`POSIX` are `ctype_is_c`).
    // ponytail: pg_database_encoding_max_length() == 1 (e.g. LATIN1 with en_US.ISO8859-1) should use
    // strlower_libc_sb (tolower/toupper per byte, pg_locale_libc.c); that needs a CaseMode that knows the
    // encoding and 256-entry tables per single-byte ctype, so those databases get the UTF-8 path.
    // Same for pg_trgm's is_word and jsonpath .lower().
    pub fn libc(ctype: &str) -> CaseMode {
        if matches!(ctype, "C" | "POSIX") {
            CaseMode::C
        } else {
            CaseMode::Libc
        }
    }

    /// The mode of a builtin-provider locale.
    pub fn builtin(locale: Option<&str>) -> CaseMode {
        match locale {
            Some("C.UTF-8") => CaseMode::Simple,
            Some("PG_UNICODE_FAST") => CaseMode::Full,
            _ => CaseMode::C,
        }
    }

    /// `kind` (Fold is Lower where the mode has no folding) of `s`.
    pub fn convert(self, s: &[u8], kind: Kind) -> Vec<u8> {
        match self {
            CaseMode::C => match kind {
                Kind::Upper => crate::upper(s),
                Kind::Title => crate::initcap(s),
                _ => crate::lower(s),
            },
            CaseMode::Libc => libc_convert(s, kind),
            CaseMode::Simple => u::convert(s, kind, false),
            CaseMode::Full => u::convert(s, kind, true),
        }
    }

    /// `t_isalnum`: the ctype's alphanumeric test (pg_locale `isw*`).
    pub fn isalnum(self, c: u32) -> bool {
        match self {
            CaseMode::C => c < 128 && (c as u8).is_ascii_alphanumeric(),
            CaseMode::Libc => libc::iswalnum(c),
            CaseMode::Simple => u::isalnum(c, true),
            CaseMode::Full => u::isalnum(c, false),
        }
    }

    pub fn lower(self, s: &[u8]) -> Vec<u8> {
        self.convert(s, Kind::Lower)
    }
}

/// libc ctype of the machine the tables were dumped on (macOS en_US.UTF-8,
/// see scripts/gen-unicode-tables.py); ASCII is the C library's.
pub mod libc {
    use crate::libc_ctype_tables as t;

    fn map(tab: &[(u32, u32)], c: u32) -> u32 {
        tab.binary_search_by_key(&c, |e| e.0)
            .map_or(c, |i| tab[i].1)
    }
    pub fn towlower(c: u32) -> u32 {
        if c < 128 {
            (c as u8).to_ascii_lowercase() as u32
        } else {
            map(t::LOWER, c)
        }
    }
    pub fn towupper(c: u32) -> u32 {
        if c < 128 {
            (c as u8).to_ascii_uppercase() as u32
        } else {
            map(t::UPPER, c)
        }
    }
    fn in_ranges(r: &[(u32, u32)], c: u32) -> bool {
        r.binary_search_by(|&(lo, hi)| {
            if c > hi {
                std::cmp::Ordering::Less
            } else if c < lo {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
    }
    pub fn iswalnum(c: u32) -> bool {
        is(0, c)
    }
    /// The `isw*` class `cls` (`regex::locale::CC_*` numbering).
    pub fn is(cls: usize, c: u32) -> bool {
        if c < 128 {
            let b = c as u8;
            return match cls {
                0 => b.is_ascii_alphanumeric(),
                1 => b.is_ascii_alphabetic(),
                5 => b.is_ascii_digit(),
                6 => b.is_ascii_graphic(),
                7 => b.is_ascii_lowercase(),
                8 => (0x20..=0x7e).contains(&b),
                9 => b.is_ascii_punctuation(),
                10 => b == b' ' || (9..=13).contains(&b),
                11 => b.is_ascii_uppercase(),
                13 => b == b'_' || b.is_ascii_alphanumeric(),
                _ => false,
            };
        }
        match cls {
            0 | 13 => in_ranges(t::ALNUM, c),
            1 => in_ranges(t::ALPHA, c),
            5 => in_ranges(t::DIGIT, c),
            6 => in_ranges(t::GRAPH, c),
            7 => in_ranges(t::LOWER_CLASS, c),
            8 => in_ranges(t::PRINT, c),
            9 => in_ranges(t::PUNCT, c),
            10 => in_ranges(t::SPACE, c),
            11 => in_ranges(t::UPPER_CLASS, c),
            _ => false,
        }
    }
}

fn libc_convert(s: &[u8], kind: Kind) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let (mut i, mut wasalnum) = (0, false);
    while i < s.len() {
        let Some((c, l)) = u::next(s, i) else {
            out.push(s[i]);
            i += 1;
            continue;
        };
        let m = match kind {
            Kind::Upper => libc::towupper(c),
            Kind::Title if !wasalnum => libc::towupper(c),
            _ => libc::towlower(c),
        };
        wasalnum = libc::iswalnum(m);
        u::push(&mut out, m);
        i += l;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        let s = |m: CaseMode, x: &str, k| String::from_utf8(m.convert(x.as_bytes(), k)).unwrap();
        assert_eq!(s(CaseMode::C, "ÄbC", Kind::Lower), "Äbc");
        assert_eq!(s(CaseMode::Libc, "ÄbC", Kind::Lower), "äbc");
        assert_eq!(s(CaseMode::Libc, "straße", Kind::Upper), "STRAßE");
        assert_eq!(s(CaseMode::Libc, "élan vital", Kind::Title), "Élan Vital");
        assert_eq!(s(CaseMode::Libc, "İ", Kind::Lower), "i");
    }
}
