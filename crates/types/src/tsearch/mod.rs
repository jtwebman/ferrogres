//! Full text search: the `tsvector` and `tsquery` types, the default text
//! search parser, dictionaries (simple, snowball stemmers, synonym,
//! thesaurus, ispell), configurations, ranking and headlines. Matches
//! `src/backend/tsearch/*` and `src/backend/utils/adt/ts*.c`.
//!
//! On-disk formats are stock's byte for byte (`ts_type.h`): a tsvector datum
//! is `int32 size`, `size` `WordEntry` words, then the lexeme/position area;
//! a tsquery datum is `int32 size`, `size` 12-byte `QueryItem`s in prefix
//! order, then the NUL-terminated operand strings.
//!
//! Catalog-dependent pieces take plain data: a [`config::TsConfig`] is a
//! resolved configuration (its parser's token map with initialized
//! [`dict::Dictionary`] values), built by the caller from
//! pg_ts_config/pg_ts_config_map/pg_ts_dict/pg_ts_template.
//!
//! Locale: the database is assumed to use the C locale (the only one we
//! support): character classes are ASCII-only, lower-casing is ASCII-only,
//! and the default parser treats any non-ASCII character as a letter.

use std::cmp::Ordering;

pub mod config;
pub mod dict;
pub mod exec;
pub mod rank;
pub mod registry;
pub mod snowball;
pub mod spell;
pub mod tsquery;
pub mod tsvector;
pub mod wparser;

pub use tsquery::TsQuery;
pub use tsvector::{Lexeme, TsVectorRef};

/// `MAXSTRLEN`: longest lexeme.
pub const MAXSTRLEN: usize = (1 << 11) - 1;
/// `MAXSTRPOS`: largest lexeme area.
pub const MAXSTRPOS: usize = (1 << 20) - 1;
/// `MAXNUMPOS`: most positions per lexeme.
pub const MAXNUMPOS: usize = 256;
/// `MAXENTRYPOS`: positions are below this.
pub const MAXENTRYPOS: i32 = 1 << 14;

pub fn wep_getweight(x: u16) -> u16 {
    x >> 14
}
pub fn wep_getpos(x: u16) -> u16 {
    x & 0x3fff
}
pub fn wep_setweight(x: &mut u16, v: u16) {
    *x = (v << 14) | (*x & 0x3fff);
}
pub fn wep_setpos(x: &mut u16, v: u16) {
    *x = (*x & 0xc000) | (v & 0x3fff);
}
/// `LIMITPOS`.
pub fn limitpos(x: i32) -> i32 {
    if x >= MAXENTRYPOS { MAXENTRYPOS - 1 } else { x }
}

/// `tsCompareString`: memcmp order, shorter first; with `prefix`, 0 when
/// `a` is a prefix of `b`. Matches tsvector_op.c.
pub fn ts_compare_string(a: &[u8], b: &[u8], prefix: bool) -> i32 {
    if a.is_empty() {
        if prefix || b.is_empty() { 0 } else { -1 }
    } else if b.is_empty() {
        1
    } else {
        let n = a.len().min(b.len());
        let cmp = match a[..n].cmp(&b[..n]) {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        };
        if prefix {
            if cmp == 0 && a.len() > b.len() {
                1
            } else {
                cmp
            }
        } else if cmp == 0 && a.len() != b.len() {
            if a.len() < b.len() { -1 } else { 1 }
        } else {
            cmp
        }
    }
}

/// `pg_qsort` (src/include/lib/sort_template.h): Bentley-McIlroy quicksort
/// with the presorted check. Not stable; callers that sort elements which
/// compare equal but differ get stock's order.
pub fn pg_qsort<T>(v: &mut [T], cmp: &mut dyn FnMut(&T, &T) -> i32) {
    let mut a = 0usize;
    let mut n = v.len();
    loop {
        if n < 7 {
            if n < 2 {
                return;
            }
            for pm in a + 1..a + n {
                let mut pl = pm;
                while pl > a && cmp(&v[pl - 1], &v[pl]) > 0 {
                    v.swap(pl, pl - 1);
                    pl -= 1;
                }
            }
            return;
        }
        let mut presorted = true;
        for pm in a + 1..a + n {
            if cmp(&v[pm - 1], &v[pm]) > 0 {
                presorted = false;
                break;
            }
        }
        if presorted {
            return;
        }
        let med3 = |v: &[T], x: usize, y: usize, z: usize, cmp: &mut dyn FnMut(&T, &T) -> i32| {
            if cmp(&v[x], &v[y]) < 0 {
                if cmp(&v[y], &v[z]) < 0 {
                    y
                } else if cmp(&v[x], &v[z]) < 0 {
                    z
                } else {
                    x
                }
            } else if cmp(&v[y], &v[z]) > 0 {
                y
            } else if cmp(&v[x], &v[z]) < 0 {
                x
            } else {
                z
            }
        };
        let mut pm = a + n / 2;
        if n > 7 {
            let mut pl = a;
            let mut pn = a + n - 1;
            if n > 40 {
                let d = n / 8;
                pl = med3(v, pl, pl + d, pl + 2 * d, cmp);
                pm = med3(v, pm - d, pm, pm + d, cmp);
                pn = med3(v, pn - 2 * d, pn - d, pn, cmp);
            }
            pm = med3(v, pl, pm, pn, cmp);
        }
        v.swap(a, pm);
        let (mut pa, mut pb) = (a + 1, a + 1);
        let (mut pc, mut pd) = (a + n - 1, a + n - 1);
        loop {
            while pb <= pc {
                let r = cmp(&v[pb], &v[a]);
                if r > 0 {
                    break;
                }
                if r == 0 {
                    v.swap(pa, pb);
                    pa += 1;
                }
                pb += 1;
            }
            while pb <= pc {
                let r = cmp(&v[pc], &v[a]);
                if r < 0 {
                    break;
                }
                if r == 0 {
                    v.swap(pc, pd);
                    pd -= 1;
                }
                pc -= 1;
            }
            if pb > pc {
                break;
            }
            v.swap(pb, pc);
            pb += 1;
            pc -= 1;
        }
        let pn = a + n;
        let d1 = (pa - a).min(pb - pa);
        for i in 0..d1 {
            v.swap(a + i, pb - d1 + i);
        }
        let d1 = (pd - pc).min(pn - pd - 1);
        for i in 0..d1 {
            v.swap(pb + i, pn - d1 + i);
        }
        let d1 = pb - pa;
        let d2 = pd - pc;
        if d1 <= d2 {
            pg_qsort(&mut v[a..a + d1], cmp);
            if d2 > 1 {
                a = pn - d2;
                n = d2;
                continue;
            }
        } else {
            pg_qsort(&mut v[pn - d2..pn], cmp);
            if d1 > 1 {
                n = d1;
                continue;
            }
        }
        return;
    }
}

/// `qunique`: drop adjacent duplicates, keeping the first of each run.
pub fn qunique<T>(v: &mut Vec<T>, eq: impl Fn(&T, &T) -> bool) {
    v.dedup_by(|b, a| eq(a, b));
}

/// libc `bsearch` (BSD algorithm, as on macOS): `cmp(elem)` is
/// `compar(key, elem)`. With duplicate keys it finds the same one stock does.
pub fn c_bsearch<T>(v: &[T], cmp: impl Fn(&T) -> i32) -> Option<usize> {
    let mut base = 0usize;
    let mut lim = v.len();
    while lim != 0 {
        let p = base + (lim >> 1);
        let c = cmp(&v[p]);
        if c == 0 {
            return Some(p);
        }
        if c > 0 {
            base = p + 1;
            lim -= 1;
        }
        lim >>= 1;
    }
    None
}

/// pg_crc32_table: the "normal" CRC-32 table (src/backend/utils/hash/pg_crc.c).
static CRC_TABLE: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB88320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
};

/// The legacy CRC-32 of a tsquery operand (`INIT/COMP/FIN_LEGACY_CRC32`).
pub fn legacy_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        let idx = ((crc >> 24) as u8 ^ b) as usize;
        crc = CRC_TABLE[idx] ^ (crc << 8);
    }
    crc ^ 0xFFFF_FFFF
}

/// `pg_utf_mblen`.
pub(crate) fn mblen(c: u8) -> usize {
    if c & 0x80 == 0 {
        1
    } else if c & 0xe0 == 0xc0 {
        2
    } else if c & 0xf0 == 0xe0 {
        3
    } else if c & 0xf8 == 0xf0 {
        4
    } else {
        1
    }
}

/// Length of the character at `s[i..]`, clipped to the slice (0 at end).
pub(crate) fn mblen_at(s: &[u8], i: usize) -> usize {
    if i >= s.len() {
        0
    } else {
        mblen(s[i]).min(s.len() - i)
    }
}

/// The database's character classification for the default parser
/// (`pg_database_locale()` plus the encoding's `charmaxlen`, wparser_def.c p_iswhat).
#[derive(Clone, Copy, Debug)]
pub struct ParseCtx {
    pub mode: crate::CaseMode,
    pub multibyte: bool,
}
impl Default for ParseCtx {
    /// UTF-8 database, C ctype.
    fn default() -> ParseCtx {
        ParseCtx {
            mode: crate::CaseMode::C,
            multibyte: true,
        }
    }
}
impl ParseCtx {
    /// `enc` is the database encoding name.
    pub fn new(mode: crate::CaseMode, enc: &str) -> ParseCtx {
        let single = ["LATIN", "WIN", "ISO_8859", "KOI8", "SQL_ASCII"]
            .iter()
            .any(|p| enc.starts_with(p));
        ParseCtx {
            mode,
            multibyte: !single,
        }
    }
}

/// `t_isalpha` in the C locale: ASCII letters only.
pub(crate) fn t_isalpha(s: &[u8]) -> bool {
    s.first().is_some_and(|c| c.is_ascii_alphabetic())
}
/// `t_isalnum` in the C locale.
pub(crate) fn t_isalnum(s: &[u8]) -> bool {
    s.first().is_some_and(|c| c.is_ascii_alphanumeric())
}
/// `t_iseq`.
pub(crate) fn t_iseq(s: &[u8], c: u8) -> bool {
    s.first() == Some(&c)
}

/// `str_tolower` in the C locale.
pub fn str_tolower(s: &[u8]) -> Vec<u8> {
    s.to_ascii_lowercase()
}

/// Bytes as text for error messages.
pub(crate) fn lossy(s: &[u8]) -> String {
    String::from_utf8_lossy(s).into_owned()
}

/// `pg_strncasecmp(a, b, b.len()) == 0`.
pub(crate) fn starts_with_ci(a: &[u8], b: &str) -> bool {
    a.len() >= b.len() && a[..b.len()].eq_ignore_ascii_case(b.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qsort_sorts() {
        let mut seed = 12345u64;
        for n in 0..300 {
            let mut v: Vec<i32> = (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    (seed >> 33) as i32 % 17
                })
                .collect();
            let mut w = v.clone();
            pg_qsort(&mut v, &mut |a, b| a.cmp(b) as i32);
            w.sort();
            assert_eq!(v, w);
        }
    }

    #[test]
    fn crc() {
        // SELECT 'abc'::tsquery's valcrc as stock computes it
        assert_eq!(legacy_crc32(b""), 0);
        assert_ne!(legacy_crc32(b"a"), legacy_crc32(b"b"));
    }
}
