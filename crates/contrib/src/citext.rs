//! contrib/citext/citext.c. All the functions are STRICT and compare the
//! lower-cased text (`str_tolower` with the default collation). A built-in
//! can't see the database, so every function is instantiated per
//! [`CaseMode`] (const generic `M`: case mode in bits 0-2, bit 3 libc `strcoll`) and `register` picks the database's.

use ext::util::{hash_bytes, hash_bytes_extended, libc_strcoll, text_cmp};
use ext::{CaseMode, Datum, Function, Library, Registry, Result, StrictFn};
use std::cmp::Ordering;

pub const LIBRARY: Library = Library {
    name: "citext",
    register,
};

fn lc<const M: u8>(d: &Datum) -> Vec<u8> {
    CaseMode::from_u8(M & 7).lower(d.as_bytes())
}

/// `citextcmp`
fn cmp<const M: u8>(a: &Datum, b: &Datum) -> Ordering {
    let (x, y) = (lc::<M>(a), lc::<M>(b));
    if M & 8 != 0 {
        libc_strcoll(&x, &y)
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
    Ok(Datum::from_i32(hash_bytes(&lc::<M>(&a[0])) as i32))
}
fn hash_extended<const M: u8>(a: &[Datum]) -> Result<Datum> {
    let h = hash_bytes_extended(&lc::<M>(&a[0]), a[1].as_i64() as u64);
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

fn reg<const M: u8>(r: &mut Registry) {
    let fns: [(&str, StrictFn); 16] = [
        ("citext_eq", eq::<M>),
        ("citext_ne", ne::<M>),
        ("citext_lt", lt::<M>),
        ("citext_le", le::<M>),
        ("citext_gt", gt::<M>),
        ("citext_ge", ge::<M>),
        ("citext_cmp", citext_cmp::<M>),
        ("citext_hash", hash::<M>),
        ("citext_hash_extended", hash_extended::<M>),
        ("citext_pattern_cmp", citext_pattern_cmp::<M>),
        ("citext_pattern_lt", plt::<M>),
        ("citext_pattern_le", ple::<M>),
        ("citext_pattern_gt", pgt::<M>),
        ("citext_pattern_ge", pge::<M>),
        ("citext_smaller", smaller::<M>),
        ("citext_larger", larger::<M>),
    ];
    for (s, f) in fns {
        r.add(s, Function::Strict(f));
    }
}

fn register(r: &mut Registry) {
    let db = r.database();
    // ponytail: single-byte modes compare bytewise (libc_collate tables are UTF-8 only)
    match (db.case_mode, db.libc_collate) {
        (CaseMode::C, false) => reg::<0>(r),
        (CaseMode::Libc, false) => reg::<1>(r),
        (CaseMode::Simple, false) => reg::<2>(r),
        (CaseMode::Full, false) => reg::<3>(r),
        (CaseMode::C, true) => reg::<8>(r),
        (CaseMode::Libc, true) => reg::<9>(r),
        (CaseMode::Simple, true) => reg::<10>(r),
        (CaseMode::Full, true) => reg::<11>(r),
        (CaseMode::Latin1, _) => reg::<4>(r),
        (CaseMode::Latin2, _) => reg::<5>(r),
        (CaseMode::Latin9, _) => reg::<6>(r),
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
