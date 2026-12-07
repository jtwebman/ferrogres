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
    /// libc ctype of a single-byte encoding (pg_locale_libc.c strlower_libc_sb,
    /// strtitle_libc_sb, strupper_libc_sb): `tolower`/`toupper` per character from the
    /// 256-entry tables of en_US.ISO8859-1, cs_CZ.ISO8859-2, en_US.ISO8859-15.
    /// Text is UTF-8 internally (the server never stores the database encoding's
    /// bytes), so a character is looked up by its Unicode code point.
    Latin1 = 4,
    Latin2 = 5,
    Latin9 = 6,
}

impl CaseMode {
    pub fn from_u8(m: u8) -> CaseMode {
        match m {
            1 => CaseMode::Libc,
            2 => CaseMode::Simple,
            3 => CaseMode::Full,
            4 => CaseMode::Latin1,
            5 => CaseMode::Latin2,
            6 => CaseMode::Latin9,
            _ => CaseMode::C,
        }
    }

    /// The mode of a libc ctype name (`C`/`POSIX` are `ctype_is_c`). A single-byte
    /// encoding's ctype (the locale name's `.ISO8859-N` suffix; PostgreSQL rejects
    /// any other ctype for it) gets the byte tables.
    // ponytail: only ISO8859-1/-2/-15 have tables; other ISO8859-N ctypes take the UTF-8 path.
    pub fn libc(ctype: &str) -> CaseMode {
        if matches!(ctype, "C" | "POSIX") {
            CaseMode::C
        } else if ctype.ends_with(".ISO8859-1") {
            CaseMode::Latin1
        } else if ctype.ends_with(".ISO8859-2") {
            CaseMode::Latin2
        } else if ctype.ends_with(".ISO8859-15") {
            CaseMode::Latin9
        } else {
            CaseMode::Libc
        }
    }

    /// The byte table of a single-byte mode.
    fn sb(self) -> Option<&'static [(u8, u8, u16, u16); 256]> {
        match self {
            CaseMode::Latin1 => Some(&crate::libc_sb_tables::SB[0]),
            CaseMode::Latin2 => Some(&crate::libc_sb_tables::SB[1]),
            CaseMode::Latin9 => Some(&crate::libc_sb_tables::SB[2]),
            _ => None,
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
            _ => sb_convert(self.sb().unwrap(), s, kind),
        }
    }

    /// `t_isalnum`: the ctype's alphanumeric test (pg_locale `isw*`).
    pub fn isalnum(self, c: u32) -> bool {
        match self {
            CaseMode::C => c < 128 && (c as u8).is_ascii_alphanumeric(),
            CaseMode::Libc => libc::iswalnum(c),
            CaseMode::Simple => u::isalnum(c, true),
            CaseMode::Full => u::isalnum(c, false),
            _ => {
                let t = self.sb().unwrap();
                sb_byte(t, c).is_some_and(|b| t[b].2 & 1 != 0)
            }
        }
    }

    pub fn lower(self, s: &[u8]) -> Vec<u8> {
        self.convert(s, Kind::Lower)
    }
}

/// The `isw*` class `cls` of code point `c` in single-byte table `T` (`wc_is*_libc_sb`).
pub fn sb_is<const T: usize>(cls: usize, c: u32) -> bool {
    const BIT: [i8; 14] = [0, 1, -1, -1, -1, 2, 3, 4, 5, 6, 7, 8, -1, 0];
    let t = &crate::libc_sb_tables::SB[T];
    let Some(b) = sb_byte(t, c) else {
        return false;
    };
    match BIT.get(cls) {
        Some(&bit) if bit >= 0 => t[b].2 >> bit & 1 != 0 || (cls == 13 && c == b'_' as u32),
        _ => false,
    }
}
pub fn sb_towlower<const T: usize>(c: u32) -> u32 {
    let t = &crate::libc_sb_tables::SB[T];
    sb_byte(t, c).map_or(c, |b| t[t[b].0 as usize].3 as u32)
}
pub fn sb_towupper<const T: usize>(c: u32) -> u32 {
    let t = &crate::libc_sb_tables::SB[T];
    sb_byte(t, c).map_or(c, |b| t[t[b].1 as usize].3 as u32)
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

/// The byte of the encoding whose character is code point `c`.
fn sb_byte(t: &[(u8, u8, u16, u16); 256], c: u32) -> Option<usize> {
    if c < 128 {
        return Some(c as usize);
    }
    t.iter().position(|e| e.3 as u32 == c)
}

/// strlower_libc_sb, strupper_libc_sb, strtitle_libc_sb (default collation branch).
fn sb_convert(t: &[(u8, u8, u16, u16); 256], s: &[u8], kind: Kind) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let (mut i, mut wasalnum) = (0, false);
    while i < s.len() {
        let Some((c, l)) = u::next(s, i) else {
            out.push(s[i]);
            i += 1;
            continue;
        };
        i += l;
        let Some(b) = sb_byte(t, c) else {
            u::push(&mut out, c);
            wasalnum = false;
            continue;
        };
        let e = t[b];
        let m = match kind {
            Kind::Upper => e.1,
            Kind::Title if !wasalnum => e.1,
            _ => e.0,
        };
        wasalnum = t[m as usize].2 & 1 != 0;
        u::push(&mut out, t[m as usize].3 as u32);
    }
    out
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
        let l1 = |m: &str, x: &str, k| s(CaseMode::libc(m), x, k);
        assert_eq!(
            l1("en_US.ISO8859-1", "Äb\u{df}\u{178}", Kind::Lower),
            "äbß\u{178}"
        );
        assert_eq!(l1("en_US.ISO8859-1", "äbé", Kind::Upper), "ÄBÉ");
        assert_eq!(l1("en_US.ISO8859-1", "élan é", Kind::Title), "Élan É");
        assert_eq!(l1("cs_CZ.ISO8859-2", "Řěš", Kind::Upper), "ŘĚŠ");
        assert_eq!(l1("en_US.ISO8859-15", "Š€œ", Kind::Lower), "š€œ");
        assert!(CaseMode::Latin1.isalnum(0xe9) && !CaseMode::Latin1.isalnum(0xd7));
    }
}
