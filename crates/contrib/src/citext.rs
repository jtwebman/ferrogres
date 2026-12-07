//! contrib/citext/citext.c. All the functions are STRICT and compare the
//! lower-cased text (`str_tolower` with the default collation).

use std::cmp::Ordering;
use types::{Builtin, Datum, Result, hashfn, text_cmp};

// ponytail: a builtin can't see the database ctype, so valid UTF-8 gets
// Unicode simple lowercasing (what a UTF-8 locale's towlower does); a UTF-8
// database with C ctype would lower only ASCII in stock. Pass the ctype in
// if that ever matters.
fn lc(d: &Datum) -> Vec<u8> {
    match std::str::from_utf8(d.as_bytes()) {
        Ok(s) if !s.is_ascii() => s
            .chars()
            .map(|c| char::from_u32(types::unicode_case::lower_simple(c as u32)).unwrap_or(c))
            .collect::<String>()
            .into_bytes(),
        _ => types::lower(d.as_bytes()),
    }
}

/// `citextcmp`
fn cmp(a: &Datum, b: &Datum) -> Ordering {
    text_cmp(&lc(a), &lc(b))
}

/// `internal_citext_pattern_cmp`: memcmp, then length.
fn pattern_cmp(a: &Datum, b: &Datum) -> Ordering {
    lc(a).cmp(&lc(b))
}

fn ord(o: Ordering) -> Datum {
    Datum::from_i32(o as i32)
}

macro_rules! op {
    ($f:ident, $c:ident, |$o:ident| $e:expr) => {
        fn $f(a: &[Datum]) -> Result<Datum> {
            let $o = $c(&a[0], &a[1]);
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

fn citext_cmp(a: &[Datum]) -> Result<Datum> {
    Ok(ord(cmp(&a[0], &a[1])))
}
fn citext_pattern_cmp(a: &[Datum]) -> Result<Datum> {
    Ok(ord(pattern_cmp(&a[0], &a[1])))
}
fn hash(a: &[Datum]) -> Result<Datum> {
    Ok(Datum::from_i32(hashfn::hash_bytes(&lc(&a[0])) as i32))
}
fn hash_extended(a: &[Datum]) -> Result<Datum> {
    let h = hashfn::hash_bytes_extended(&lc(&a[0]), a[1].as_i64() as u64);
    Ok(Datum::from_i64(h as i64))
}
fn smaller(a: &[Datum]) -> Result<Datum> {
    Ok(if cmp(&a[0], &a[1]).is_lt() {
        &a[0]
    } else {
        &a[1]
    }
    .clone())
}
fn larger(a: &[Datum]) -> Result<Datum> {
    Ok(if cmp(&a[0], &a[1]).is_gt() {
        &a[0]
    } else {
        &a[1]
    }
    .clone())
}

pub fn lookup(symbol: &str) -> Option<Builtin> {
    Some(match symbol {
        "citext_eq" => eq,
        "citext_ne" => ne,
        "citext_lt" => lt,
        "citext_le" => le,
        "citext_gt" => gt,
        "citext_ge" => ge,
        "citext_cmp" => citext_cmp,
        "citext_hash" => hash,
        "citext_hash_extended" => hash_extended,
        "citext_pattern_cmp" => citext_pattern_cmp,
        "citext_pattern_lt" => plt,
        "citext_pattern_le" => ple,
        "citext_pattern_gt" => pgt,
        "citext_pattern_ge" => pge,
        "citext_smaller" => smaller,
        "citext_larger" => larger,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> Datum {
        Datum::from_bytes(s.as_bytes())
    }

    #[test]
    fn case_insensitive() {
        assert!(eq(&[t("ABC"), t("abc")]).unwrap().as_bool());
        assert!(lt(&[t("abc"), t("ABD")]).unwrap().as_bool());
        assert_eq!(
            hash(&[t("ABC")]).unwrap().as_i32(),
            hash(&[t("abc")]).unwrap().as_i32()
        );
        assert_eq!(larger(&[t("a"), t("B")]).unwrap().as_bytes(), b"B");
    }
}
