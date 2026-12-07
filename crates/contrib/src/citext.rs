//! contrib/citext/citext.c. All the functions are STRICT and compare the
//! lower-cased text (`str_tolower` with the default collation). A built-in
//! can't see the database, so every function is instantiated per
//! [`CaseMode`] (const generic `M`: case mode in bits 0-2, bit 3 libc `strcoll`) and `lookup` picks the database's.

use std::cmp::Ordering;
use types::{Builtin, CaseMode, Datum, Result, hashfn, text_cmp};

fn lc<const M: u8>(d: &Datum) -> Vec<u8> {
    CaseMode::from_u8(M & 7).lower(d.as_bytes())
}

/// `citextcmp`
fn cmp<const M: u8>(a: &Datum, b: &Datum) -> Ordering {
    let (x, y) = (lc::<M>(a), lc::<M>(b));
    if M & 8 != 0 {
        types::libc_collate::compare_bytes(&x, &y)
    } else {
        text_cmp(&x, &y)
    }
}

/// `internal_citext_pattern_cmp`: memcmp, then length.
fn pattern_cmp<const M: u8>(a: &Datum, b: &Datum) -> Ordering {
    lc::<M>(a).cmp(&lc::<M>(b))
}

fn ord(o: Ordering) -> Datum {
    Datum::from_i32(o as i32)
}

macro_rules! op {
    ($f:ident, $c:ident, |$o:ident| $e:expr) => {
        fn $f<const M: u8>(a: &[Datum]) -> Result<Datum> {
            let $o = $c::<M>(&a[0], &a[1]);
            Ok(Datum::from_bool($e))
        }
    };
}

op!(eq, cmp, |o| o == Ordering::Equal);
op!(ne, cmp, |o| o != Ordering::Equal);
op!(lt, cmp, |o| o.is_lt());
op!(le, cmp, |o| o.is_le());
op!(gt, cmp, |o| o.is_gt());
op!(ge, cmp, |o| o.is_ge());
op!(plt, pattern_cmp, |o| o.is_lt());
op!(ple, pattern_cmp, |o| o.is_le());
op!(pgt, pattern_cmp, |o| o.is_gt());
op!(pge, pattern_cmp, |o| o.is_ge());

fn citext_cmp<const M: u8>(a: &[Datum]) -> Result<Datum> {
    Ok(ord(cmp::<M>(&a[0], &a[1])))
}
fn citext_pattern_cmp<const M: u8>(a: &[Datum]) -> Result<Datum> {
    Ok(ord(pattern_cmp::<M>(&a[0], &a[1])))
}
fn hash<const M: u8>(a: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_i32(hashfn::hash_bytes(&lc::<M>(&a[0])) as i32))
}
fn hash_extended<const M: u8>(a: &[Datum]) -> Result<Datum> {
    let h = hashfn::hash_bytes_extended(&lc::<M>(&a[0]), a[1].as_i64() as u64);
    Ok(Datum::from_i64(h as i64))
}
fn smaller<const M: u8>(a: &[Datum]) -> Result<Datum> {
    Ok(if cmp::<M>(&a[0], &a[1]).is_lt() {
        &a[0]
    } else {
        &a[1]
    }
    .clone())
}
fn larger<const M: u8>(a: &[Datum]) -> Result<Datum> {
    Ok(if cmp::<M>(&a[0], &a[1]).is_gt() {
        &a[0]
    } else {
        &a[1]
    }
    .clone())
}

/// Every symbol's `Builtin` for case mode `$m` (a literal `M`).
macro_rules! table {
    ($sym:expr, $m:literal) => {
        Some(match $sym {
            "citext_eq" => eq::<$m>,
            "citext_ne" => ne::<$m>,
            "citext_lt" => lt::<$m>,
            "citext_le" => le::<$m>,
            "citext_gt" => gt::<$m>,
            "citext_ge" => ge::<$m>,
            "citext_cmp" => citext_cmp::<$m>,
            "citext_hash" => hash::<$m>,
            "citext_hash_extended" => hash_extended::<$m>,
            "citext_pattern_cmp" => citext_pattern_cmp::<$m>,
            "citext_pattern_lt" => plt::<$m>,
            "citext_pattern_le" => ple::<$m>,
            "citext_pattern_gt" => pgt::<$m>,
            "citext_pattern_ge" => pge::<$m>,
            "citext_smaller" => smaller::<$m>,
            "citext_larger" => larger::<$m>,
            _ => return None,
        })
    };
}

/// `libc_coll`: the database's collation is a libc one with `strcoll` tables.
pub fn lookup(symbol: &str, mode: CaseMode, libc_coll: bool) -> Option<Builtin> {
    // ponytail: single-byte modes compare bytewise (libc_collate tables are UTF-8 only)
    match (mode, libc_coll) {
        (CaseMode::C, false) => table!(symbol, 0),
        (CaseMode::Libc, false) => table!(symbol, 1),
        (CaseMode::Simple, false) => table!(symbol, 2),
        (CaseMode::Full, false) => table!(symbol, 3),
        (CaseMode::C, true) => table!(symbol, 8),
        (CaseMode::Libc, true) => table!(symbol, 9),
        (CaseMode::Simple, true) => table!(symbol, 10),
        (CaseMode::Full, true) => table!(symbol, 11),
        (CaseMode::Latin1, _) => table!(symbol, 4),
        (CaseMode::Latin2, _) => table!(symbol, 5),
        (CaseMode::Latin9, _) => table!(symbol, 6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Datum {
        Datum::from_bytes(s.as_bytes())
    }

    #[test]
    fn case_insensitive() {
        assert!(eq::<0>(&[t("ABC"), t("abc")]).unwrap().as_bool());
        assert!(lt::<0>(&[t("abc"), t("ABD")]).unwrap().as_bool());
        assert_eq!(
            hash::<0>(&[t("ABC")]).unwrap().as_i32(),
            hash::<0>(&[t("abc")]).unwrap().as_i32()
        );
        assert_eq!(larger::<0>(&[t("a"), t("B")]).unwrap().as_bytes(), b"B");
        assert!(!eq::<0>(&[t("Ä"), t("ä")]).unwrap().as_bool());
        assert!(eq::<1>(&[t("Ä"), t("ä")]).unwrap().as_bool());
    }
}
