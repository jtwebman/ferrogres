//! Lookup of built-in functions by `pg_proc.prosrc`, with one uniform
//! signature, for the catalog's function registry.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::LazyLock;

use crate::*;

/// A strict built-in function: arguments are non-NULL (the caller handles
/// NULLs), and the slice has exactly the function's arity.
pub type Builtin = fn(&[Datum]) -> Result<Datum>;

/// The built-in for a `prosrc` name, e.g. `builtin("int4pl")`. I/O
/// functions are not here; use [`type_io`].
pub fn builtin(prosrc: &str) -> Option<Builtin> {
    TABLE
        .get(prosrc)
        .copied()
        .or_else(|| crate::brin::distance_builtin(prosrc))
}

/// A strict built-in that reads session date/time state (TimeZone,
/// DateStyle, transaction start time): `now()`, timestamptz casts, ...
pub type BuiltinCx = fn(&[Datum], &DateTimeConfig) -> Result<Datum>;

/// The session-aware built-in for a `prosrc` name; a name is in at most one
/// of [`builtin`] and `builtin_cx`.
pub fn builtin_cx(prosrc: &str) -> Option<BuiltinCx> {
    TABLE_CX.get(prosrc).copied()
}

trait Arg<'a> {
    fn get(d: &'a Datum) -> Self;
}
macro_rules! arg {
    ($($t:ty => $as:ident),*) => {$(
        impl Arg<'_> for $t {
            fn get(d: &Datum) -> $t { d.$as() }
        }
    )*};
}
arg!(bool => as_bool, u8 => as_char, i16 => as_i16, i32 => as_i32, i64 => as_i64, u32 => as_oid, f32 => as_f32, f64 => as_f64);
impl<'a> Arg<'a> for &'a [u8] {
    fn get(d: &'a Datum) -> &'a [u8] {
        d.as_bytes()
    }
}

trait Ret {
    fn ret(self) -> Result<Datum>;
}
macro_rules! ret {
    ($($t:ty => $from:ident),*) => {$(
        impl Ret for $t {
            fn ret(self) -> Result<Datum> { Ok(Datum::$from(self)) }
        }
    )*};
}
ret!(bool => from_bool, u8 => from_char, i16 => from_i16, i32 => from_i32, i64 => from_i64, u32 => from_oid, f32 => from_f32, f64 => from_f64);
impl Arg<'_> for u64 {
    fn get(d: &Datum) -> u64 {
        d.word()
    }
}
impl Ret for u64 {
    fn ret(self) -> Result<Datum> {
        Ok(Datum::ByVal(self))
    }
}
/// palloc's size check on a varlena result (`len` + the 4-byte header).
fn varlena_ret(v: Vec<u8>) -> Result<Datum> {
    array::palloc_check(v.len() + 4)?;
    // (a Vec becomes an Arc by copying anyway: short ones go inline)
    Ok(Datum::from_slice(&v))
}
impl Ret for String {
    fn ret(self) -> Result<Datum> {
        varlena_ret(self.into_bytes())
    }
}
impl<const N: usize> Ret for [u8; N] {
    fn ret(self) -> Result<Datum> {
        Ok(Datum::from_slice(&self))
    }
}
impl Ret for Vec<u8> {
    fn ret(self) -> Result<Datum> {
        varlena_ret(self)
    }
}
impl Ret for std::sync::Arc<[u8]> {
    fn ret(self) -> Result<Datum> {
        Ok(Datum::ByRef(self))
    }
}
/// A by-reference result built straight into a datum (inline if short,
/// [`Datum::from_slice`]), for functions generic over their output
/// buffer (`numeric_add_to`).
struct Short(Datum);
impl From<&[u8]> for Short {
    fn from(b: &[u8]) -> Short {
        Short(Datum::from_slice(b))
    }
}
impl From<Vec<u8>> for Short {
    fn from(v: Vec<u8>) -> Short {
        Short(Datum::from_slice(&v))
    }
}
impl Ret for Short {
    fn ret(self) -> Result<Datum> {
        Ok(self.0)
    }
}
impl Ret for &[u8] {
    fn ret(self) -> Result<Datum> {
        Ok(Datum::from_slice(self))
    }
}
/// btree comparison support: -1, 0, 1.
impl Ret for Ordering {
    fn ret(self) -> Result<Datum> {
        Ok(Datum::from_i32(self as i32))
    }
}
impl Arg<'_> for datetime::Interval {
    fn get(d: &Datum) -> Self {
        datetime::Interval::from_bytes(d.as_bytes())
    }
}
impl Ret for datetime::Interval {
    fn ret(self) -> Result<Datum> {
        Ok(self.datum())
    }
}
impl Arg<'_> for datetime::TimeTz {
    fn get(d: &Datum) -> Self {
        datetime::TimeTz::from_bytes(d.as_bytes())
    }
}
impl Ret for datetime::TimeTz {
    fn ret(self) -> Result<Datum> {
        Ok(self.datum())
    }
}
/// A NULL result through [`builtin`]/[`builtin_cx`], which can't return
/// NULL: the few strict functions that do (`timestamp_time('infinity')`,
/// `extract(hour from 'infinity'::timestamp)`) raise this there. The same
/// names are in [`builtin_full`], which returns the NULL.
impl<T: Ret> Ret for Option<T> {
    fn ret(self) -> Result<Datum> {
        match self {
            Some(v) => v.ret(),
            None => Err(errors::error!(
                errors::sqlstate::FEATURE_NOT_SUPPORTED,
                "NULL results from built-in functions are not supported yet"
            )),
        }
    }
}
macro_rules! geo_types {
    ($($t:ident),*) => {$(
        impl Arg<'_> for geo::$t {
            fn get(d: &Datum) -> Self { geo::$t::from_bytes(d.as_bytes()) }
        }
        impl Ret for geo::$t {
            fn ret(self) -> Result<Datum> { Ok(self.datum()) }
        }
    )*};
}
geo_types!(Point, Lseg, Line, GeoBox, Path, Polygon, Circle);
impl Ret for Datum {
    fn ret(self) -> Result<Datum> {
        Ok(self)
    }
}
impl<T: Ret> Ret for Result<T> {
    fn ret(self) -> Result<Datum> {
        self?.ret()
    }
}

macro_rules! f1 {
    ($f:expr) => {
        (|a: &[Datum]| Ret::ret(($f)(Arg::get(&a[0])))) as Builtin
    };
}
macro_rules! f2 {
    ($f:expr) => {
        (|a: &[Datum]| Ret::ret(($f)(Arg::get(&a[0]), Arg::get(&a[1])))) as Builtin
    };
}
macro_rules! f3 {
    ($f:expr) => {
        (|a: &[Datum]| Ret::ret(($f)(Arg::get(&a[0]), Arg::get(&a[1]), Arg::get(&a[2])))) as Builtin
    };
}

// Session-aware variants for `TABLE_CX`: the closure gets `&DateTimeConfig`
// as its last argument.
#[allow(unused_macros)]
macro_rules! c0 {
    ($f:expr) => {
        (|_: &[Datum], c: &DateTimeConfig| Ret::ret(($f)(c))) as BuiltinCx
    };
}
#[allow(unused_macros)]
macro_rules! c1 {
    ($f:expr) => {
        (|a: &[Datum], c: &DateTimeConfig| Ret::ret(($f)(Arg::get(&a[0]), c))) as BuiltinCx
    };
}
#[allow(unused_macros)]
macro_rules! c2 {
    ($f:expr) => {
        (|a: &[Datum], c: &DateTimeConfig| Ret::ret(($f)(Arg::get(&a[0]), Arg::get(&a[1]), c)))
            as BuiltinCx
    };
}
#[allow(unused_macros)]
macro_rules! c3 {
    ($f:expr) => {
        (|a: &[Datum], c: &DateTimeConfig| {
            Ret::ret(($f)(Arg::get(&a[0]), Arg::get(&a[1]), Arg::get(&a[2]), c))
        }) as BuiltinCx
    };
}

/// The string comparisons of `prosrc` as they run under an ICU collation
/// (varlena.c varstr_cmp / texteq, pg_locale_icu.c strncoll_icu; bpchar and
/// name compare their unpadded parts the same way). A deterministic collation
/// breaks ties bytewise and keeps equality bytewise; a nondeterministic one
/// compares with the collator alone, equality included. `None` for any other
/// function, which doesn't depend on the collation.
pub fn icu_builtin(
    prosrc: &str,
    coll: std::sync::Arc<uca::Collator>,
    deterministic: bool,
) -> Option<Support> {
    use crate::text::bpchartruelen;
    type Part = fn(&[u8]) -> &[u8];
    fn tx(a: &[u8]) -> &[u8] {
        a
    }
    fn bp(a: &[u8]) -> &[u8] {
        &a[..bpchartruelen(a)]
    }
    // hashtext/hashbpchar under a nondeterministic collation hash the sort key
    let hash: Option<Part> = match prosrc {
        "hashtext" | "hashtextextended" => Some(tx),
        "hashbpchar" | "hashbpcharextended" => Some(bp),
        _ => None,
    };
    if let Some(part) = hash.filter(|_| !deterministic) {
        let ext = prosrc.ends_with("extended");
        return Some(Support::new(move |d: &[Datum]| {
            let k = coll.sort_key(&String::from_utf8_lossy(part(Arg::get(&d[0]))));
            if ext {
                let seed: i64 = Arg::get(&d[1]);
                (hashfn::hash_bytes_extended(&k, seed as u64) as i64).ret()
            } else {
                (hashfn::hash_bytes(&k) as i32).ret()
            }
        }));
    }
    // matches src/backend/utils/adt/arrayfuncs.c hash_array / hash_array_extended: each
    // element hashed by the element type's hash function under the array's collation
    // (hashtext's sort key); what hash partitioning of text arrays calls.
    // ponytail: string elements only (the collatable array types), others error.
    if !deterministic && matches!(prosrc, "hash_array" | "hash_array_extended") {
        let ext = prosrc.ends_with("extended");
        let (eh_text, eh_bp) = (
            icu_builtin(
                if ext { "hashtextextended" } else { "hashtext" },
                coll.clone(),
                false,
            ),
            icu_builtin(
                if ext {
                    "hashbpcharextended"
                } else {
                    "hashbpchar"
                },
                coll,
                false,
            ),
        );
        return Some(Support::new(move |d: &[Datum]| {
            let t = crate::array::elemtype(d[0].as_bytes());
            let h = match t {
                typoid::TEXT | typoid::VARCHAR => &eh_text,
                typoid::BPCHAR => &eh_bp,
                _ => {
                    return Err(errors::error!(
                        errors::sqlstate::UNDEFINED_FUNCTION,
                        "could not identify a hash function for type %s",
                        "collated array element"
                    ));
                }
            };
            let h = h.as_ref().unwrap();
            let ops = crate::array::elem_ops(t).unwrap();
            let x = crate::array::Array::decode(d[0].as_bytes(), &ops.elem)?;
            let mut r: u64 = 1;
            for it in &x.items {
                let eh = match it {
                    None => 0,
                    Some(v) if ext => h.call(&[v.clone(), d[1].clone()])?.as_i64() as u64,
                    Some(v) => h.call(std::slice::from_ref(v))?.as_i32() as u32 as u64,
                };
                r = (r << 5).wrapping_sub(r).wrapping_add(eh);
            }
            if ext {
                (r as i64).ret()
            } else {
                (r as u32 as i32).ret()
            }
        }));
    }
    // like_match.c MatchText for a nondeterministic collation
    if !deterministic
        && matches!(
            prosrc,
            "textlike" | "textnlike" | "bpcharlike" | "bpcharnlike"
        )
    {
        let neg = prosrc.contains("nlike");
        return Some(Support::new(move |d: &[Datum]| {
            let eq = |a: &[u8], b: &[u8]| {
                coll.compare(&String::from_utf8_lossy(a), &String::from_utf8_lossy(b))
                    .is_eq()
            };
            let m = crate::like::textlike_nd(Arg::get(&d[0]), Arg::get(&d[1]), &eq)?;
            (m != neg).ret()
        }));
    }
    // varlena.c substring searches under a nondeterministic collation
    if !deterministic
        && matches!(
            prosrc,
            "textpos" | "replace_text" | "split_part" | "text_starts_with"
        )
    {
        let name = prosrc.to_string();
        return Some(Support::new(move |d: &[Datum]| {
            let eq = |a: &[u8], b: &[u8]| {
                coll.compare(&String::from_utf8_lossy(a), &String::from_utf8_lossy(b))
                    .is_eq()
            };
            let (s, x): (&[u8], &[u8]) = (Arg::get(&d[0]), Arg::get(&d[1]));
            match name.as_str() {
                "textpos" => crate::strfuncs::textpos_coll(s, x, Some(&eq)).ret(),
                "replace_text" => {
                    crate::strfuncs::replace_text_coll(s, x, Arg::get(&d[2]), Some(&eq)).ret()
                }
                "split_part" => {
                    crate::strfuncs::split_part_coll(s, x, Arg::get(&d[2]), Some(&eq)).ret()
                }
                _ => Err(errors::error!(
                    errors::sqlstate::FEATURE_NOT_SUPPORTED,
                    "nondeterministic collations are not supported for substring searches"
                )),
            }
        }));
    }
    cmp_support(prosrc, deterministic, move |a, b| {
        if deterministic {
            coll.compare_bytes(a, b)
        } else {
            coll.compare(&String::from_utf8_lossy(a), &String::from_utf8_lossy(b))
        }
    })
}

/// The string comparisons of `prosrc` under a libc collation with a non-C
/// LC_COLLATE (varstr_cmp: `strcoll`, ties bytewise; the collation is
/// deterministic, so equality stays bytewise). `None` for other functions.
pub fn libc_builtin(prosrc: &str) -> Option<Support> {
    cmp_support(prosrc, true, crate::libc_collate::compare_bytes)
}

/// hashtext, hashbpchar, hashname (and their extended forms) in a database
/// that stores text in encoding `enc` (not UTF8): stock hashes the stored
/// bytes, so hash indexes and hash partitions of text need those, not our
/// in-memory UTF8 (P1-350a). `None` for other functions.
pub fn encoded_hash(prosrc: &str, enc: &'static str) -> Option<Support> {
    use crate::text::{bpchartruelen, name_str};
    type Part = fn(&[u8]) -> &[u8];
    fn tx(a: &[u8]) -> &[u8] {
        a
    }
    fn bp(a: &[u8]) -> &[u8] {
        &a[..bpchartruelen(a)]
    }
    if let Some(s) = encoded_jsonb(prosrc, enc) {
        return Some(s);
    }
    let part: Part = match prosrc.trim_end_matches("extended") {
        "hashtext" => tx,
        "hashbpchar" => bp,
        "hashname" => name_str,
        _ => return None,
    };
    let ext = prosrc.ends_with("extended");
    Some(Support::new(move |d: &[Datum]| {
        let b = crate::mb::to_server(enc, part(Arg::get(&d[0])))?;
        if ext {
            let seed: i64 = Arg::get(&d[1]);
            (hashfn::hash_bytes_extended(&b, seed as u64) as i64).ret()
        } else {
            (hashfn::hash_bytes(&b) as i32).ret()
        }
    }))
}

/// jsonb's ordering comparisons and hashes in a database storing text in
/// encoding `enc` (not UTF8): of the stored bytes, keys in their stored order
/// ([`jsonb::stored_image`], P1-350b). `None` for other functions.
fn encoded_jsonb(prosrc: &str, enc: &'static str) -> Option<Support> {
    use crate::jsonb::{self, Jv};
    fn cmp(v: &[Jv]) -> i32 {
        jsonb::compare_int_image(&v[0], &v[1])
    }
    let f: fn(&[Jv], &[Datum]) -> Result<Datum> = match prosrc {
        "jsonb_lt" => |v, _| (cmp(v) < 0).ret(),
        "jsonb_le" => |v, _| (cmp(v) <= 0).ret(),
        "jsonb_gt" => |v, _| (cmp(v) > 0).ret(),
        "jsonb_ge" => |v, _| (cmp(v) >= 0).ret(),
        "jsonb_cmp" => |v, _| cmp(v).ret(),
        "jsonb_hash" => |v, _| jsonb::jsonb_hash_image(&v[0]).ret(),
        "jsonb_hash_extended" => {
            |v, d| jsonb::jsonb_hash_extended_image(&v[0], Arg::get(&d[1])).ret()
        }
        _ => return None,
    };
    let n = if prosrc.starts_with("jsonb_hash") {
        1
    } else {
        2
    };
    Some(Support::new(move |d: &[Datum]| {
        let deep = d[..n].iter().any(|x| jsonb::deep_bytes(x.as_bytes().len()));
        crate::json::lex::maybe_deep(deep, || {
            let to = |s: &str| crate::mb::to_server(enc, s.as_bytes());
            let v = (d[..n].iter())
                .map(|x| jsonb::stored_image(&jsonb::from_datum(x)?, &to))
                .collect::<Result<Vec<_>>>()?;
            f(&v, d)
        })
    }))
}

/// The array orderings (`btarraycmp`, `array_lt`, ...) in a database storing
/// text in encoding `enc` (not UTF8): string and jsonb elements compare by
/// their stored bytes ([`encoded_builtin`], [`encoded_jsonb`], P1-350b),
/// other element types as built in. `None` for other functions.
pub fn encoded_array(prosrc: &str, enc: &'static str) -> Option<Support> {
    use crate::array::{self, Array};
    let f: fn(Ordering) -> Datum = match prosrc {
        "array_lt" => |o| Datum::from_bool(o.is_lt()),
        "array_le" => |o| Datum::from_bool(o.is_le()),
        "array_gt" => |o| Datum::from_bool(o.is_gt()),
        "array_ge" => |o| Datum::from_bool(o.is_ge()),
        "btarraycmp" => |o| Datum::from_i32(o as i32),
        _ => return None,
    };
    let plain = crate::builtin(prosrc)?;
    Some(Support::new(move |d: &[Datum]| {
        let t = array::elemtype(d[0].as_bytes());
        let name = match t {
            typoid::TEXT | typoid::VARCHAR => "bttextcmp",
            typoid::BPCHAR => "bpcharcmp",
            typoid::NAME => "btnamecmp",
            typoid::JSONB => "jsonb_cmp",
            _ => return plain(d),
        };
        let cmp = encoded_builtin(name, enc).or_else(|| encoded_jsonb(name, enc));
        let (Some(cmp), Some(ops)) = (cmp, array::elem_ops(t)) else {
            return plain(d);
        };
        if array::elemtype(d[1].as_bytes()) != t {
            return plain(d);
        }
        let (x, y) = (
            Array::decode(d[0].as_bytes(), &ops.elem)?,
            Array::decode(d[1].as_bytes(), &ops.elem)?,
        );
        Ok(f(array::cmp_items(&x, &y, &|p, q| cmp.compare(p, q))?))
    }))
}

/// The GIN compare procs (support 1) of jsonb_ops and tsvector_ops on the
/// bytes stored in encoding `enc` (P1-350d). `None` for other functions.
pub fn encoded_gin(prosrc: &str, enc: &'static str) -> Option<Support> {
    let f: fn(&[u8], &[u8]) -> i32 = match prosrc {
        "gin_compare_jsonb" => |x, y| x.cmp(y) as i32,
        "gin_cmp_tslexeme" => |x, y| crate::tsearch::ts_compare_string(x, y, false),
        _ => return None,
    };
    Some(Support::cmp(move |a, b| {
        let (x, y) = (a.as_bytes(), b.as_bytes());
        Ok(
            match (crate::mb::to_server(enc, x), crate::mb::to_server(enc, y)) {
                (Ok(x), Ok(y)) => f(&x, &y),
                _ => f(x, y),
            },
        )
    }))
}

/// The string comparisons of `prosrc` under the C collation in a database
/// whose encoding `enc` orders bytes unlike UTF8 (memcmp of the stored
/// bytes, P1-346b). `None` for other functions.
// ponytail: converts both strings per comparison; cache or sort keys if slow
pub fn encoded_builtin(prosrc: &str, enc: &'static str) -> Option<Support> {
    cmp_support(prosrc, true, move |a: &[u8], b: &[u8]| {
        if a.is_ascii() && b.is_ascii() {
            return a.cmp(b);
        }
        match (crate::mb::to_server(enc, a), crate::mb::to_server(enc, b)) {
            (Ok(x), Ok(y)) => x.cmp(&y),
            _ => a.cmp(b),
        }
    })
}

/// The comparison operators and support functions of the string types, given
/// `raw`, the collation's comparison of two (unpadded) values.
fn cmp_support(
    prosrc: &str,
    deterministic: bool,
    raw: impl Fn(&[u8], &[u8]) -> Ordering + Send + Sync + 'static,
) -> Option<Support> {
    use crate::text::{bpchartruelen, name_str};
    type Part = fn(&[u8]) -> &[u8];
    fn tx(a: &[u8]) -> &[u8] {
        a
    }
    fn bp(a: &[u8]) -> &[u8] {
        &a[..bpchartruelen(a)]
    }
    let nm: Part = name_str;
    #[derive(Clone, Copy)]
    enum Op {
        Lt,
        Le,
        Gt,
        Ge,
        Cmp,
        Eq,
        Ne,
        Larger,
        Smaller,
    }
    use Op::*;
    let ops = |names: [&str; 5], l: Part, r: Part| {
        names
            .iter()
            .zip([Lt, Le, Gt, Ge, Cmp])
            .find(|e| *e.0 == prosrc)
            .map(|e| (l, r, e.1))
    };
    let (l, r, op) = ops(
        ["text_lt", "text_le", "text_gt", "text_ge", "bttextcmp"],
        tx,
        tx,
    )
    .or_else(|| {
        ops(
            ["bpcharlt", "bpcharle", "bpchargt", "bpcharge", "bpcharcmp"],
            bp,
            bp,
        )
    })
    .or_else(|| {
        ops(
            ["namelt", "namele", "namegt", "namege", "btnamecmp"],
            nm,
            nm,
        )
    })
    .or_else(|| {
        let n = [
            "namelttext",
            "nameletext",
            "namegttext",
            "namegetext",
            "btnametextcmp",
        ];
        ops(n, nm, tx)
    })
    .or_else(|| {
        let n = [
            "textltname",
            "textlename",
            "textgtname",
            "textgename",
            "bttextnamecmp",
        ];
        ops(n, tx, nm)
    })
    .or(match prosrc {
        "text_larger" => Some((tx, tx, Larger)),
        "text_smaller" => Some((tx, tx, Smaller)),
        "bpchar_larger" => Some((bp, bp, Larger)),
        "bpchar_smaller" => Some((bp, bp, Smaller)),
        "texteq" if !deterministic => Some((tx, tx, Eq)),
        "textne" if !deterministic => Some((tx, tx, Ne)),
        "bpchareq" if !deterministic => Some((bp, bp, Eq)),
        "bpcharne" if !deterministic => Some((bp, bp, Ne)),
        "nameeqtext" if !deterministic => Some((nm, tx, Eq)),
        "namenetext" if !deterministic => Some((nm, tx, Ne)),
        "texteqname" if !deterministic => Some((tx, nm, Eq)),
        "textnename" if !deterministic => Some((tx, nm, Ne)),
        _ => None,
    })?;
    let tie_first = prosrc.starts_with("bpchar");
    let cmp = move |a: &[u8], b: &[u8]| raw(l(a), r(b));
    Some(Support::new(move |d: &[Datum]| {
        let (x, y): (&[u8], &[u8]) = (Arg::get(&d[0]), Arg::get(&d[1]));
        let o = cmp(x, y);
        match op {
            Lt => o.is_lt().ret(),
            Le => o.is_le().ret(),
            Gt => o.is_gt().ret(),
            Ge => o.is_ge().ret(),
            Eq => o.is_eq().ret(),
            Ne => o.is_ne().ret(),
            Cmp => o.ret(),
            // text_larger keeps the second on ties, bpchar_larger the first
            Larger => (if o.is_gt() || (o.is_eq() && tie_first) {
                x
            } else {
                y
            })
            .ret(),
            Smaller => (if o.is_lt() || (o.is_eq() && tie_first) {
                x
            } else {
                y
            })
            .ret(),
        }
    }))
}

static TABLE_CX: LazyLock<HashMap<&'static str, BuiltinCx>> = LazyLock::new(|| {
    let mut m: HashMap<&'static str, BuiltinCx> = HashMap::new();
    json::registry::cx(&mut m);
    #[allow(unused_macros)]
    macro_rules! add {
        ($($name:literal => $f:expr),* $(,)?) => { $( m.insert($name, $f); )* };
    }

    // datetime: timestamp.c (datetime/timestamp.rs)

    // datetime: date.c (datetime/date.rs)
    {
        use datetime::TimeTz;
        use datetime::date::*;
        type C<'a> = &'a DateTimeConfig;
        macro_rules! cmp_cx {
            ($a:ty, $b:ty, $cmp:expr; $eq:literal $ne:literal $lt:literal $le:literal $gt:literal $ge:literal $bt:literal) => {
                add! {
                    $eq => c2!(|x: $a, y: $b, c: C| ($cmp)(x, y, c) == Ordering::Equal),
                    $ne => c2!(|x: $a, y: $b, c: C| ($cmp)(x, y, c) != Ordering::Equal),
                    $lt => c2!(|x: $a, y: $b, c: C| ($cmp)(x, y, c) == Ordering::Less),
                    $le => c2!(|x: $a, y: $b, c: C| ($cmp)(x, y, c) != Ordering::Greater),
                    $gt => c2!(|x: $a, y: $b, c: C| ($cmp)(x, y, c) == Ordering::Greater),
                    $ge => c2!(|x: $a, y: $b, c: C| ($cmp)(x, y, c) != Ordering::Less),
                    $bt => c2!(|x: $a, y: $b, c: C| ($cmp)(x, y, c)),
                }
            };
        }
        cmp_cx!(i32, i64, date_cmp_timestamptz; "date_eq_timestamptz" "date_ne_timestamptz" "date_lt_timestamptz" "date_le_timestamptz" "date_gt_timestamptz" "date_ge_timestamptz" "date_cmp_timestamptz");
        cmp_cx!(i64, i32, |t, d, c| date_cmp_timestamptz(d, t, c).reverse(); "timestamptz_eq_date" "timestamptz_ne_date" "timestamptz_lt_date" "timestamptz_le_date" "timestamptz_gt_date" "timestamptz_ge_date" "timestamptz_cmp_date");
        add! {
            "date_timestamptz" => c1!(date_timestamptz), "timestamptz_date" => c1!(timestamptz_date),
            "timestamptz_time" => c1!(timestamptz_time), "timestamptz_timetz" => c1!(timestamptz_timetz),
            "time_timetz" => c1!(time_timetz), "timetz_zone" => c2!(|z: &[u8], t: TimeTz, c: C| timetz_zone(z, t, c)),
            "timetz_izone" => c2!(timetz_izone), "timetz_at_local" => c1!(timetz_at_local),
        }
    }

    {
        use datetime::timestamp::*;
        use datetime::{DateTimeConfig as C, Interval as I};
        fn z(t: &[u8]) -> std::borrow::Cow<'_, str> {
            String::from_utf8_lossy(t)
        }
        fn tc(x: i64, y: i64, c: &C) -> Ordering {
            timestamp_cmp_timestamptz_internal(x, y, c)
        }
        fn ct(x: i64, y: i64, c: &C) -> Ordering {
            timestamp_cmp_timestamptz_internal(y, x, c).reverse()
        }
        add! {
            "timestamp_eq_timestamptz" => c2!(|x, y, c| tc(x, y, c).is_eq()),
            "timestamp_ne_timestamptz" => c2!(|x, y, c| tc(x, y, c).is_ne()),
            "timestamp_lt_timestamptz" => c2!(|x, y, c| tc(x, y, c).is_lt()),
            "timestamp_le_timestamptz" => c2!(|x, y, c| tc(x, y, c).is_le()),
            "timestamp_gt_timestamptz" => c2!(|x, y, c| tc(x, y, c).is_gt()),
            "timestamp_ge_timestamptz" => c2!(|x, y, c| tc(x, y, c).is_ge()),
            "timestamp_cmp_timestamptz" => c2!(tc),
            "timestamptz_eq_timestamp" => c2!(|x, y, c| ct(x, y, c).is_eq()),
            "timestamptz_ne_timestamp" => c2!(|x, y, c| ct(x, y, c).is_ne()),
            "timestamptz_lt_timestamp" => c2!(|x, y, c| ct(x, y, c).is_lt()),
            "timestamptz_le_timestamp" => c2!(|x, y, c| ct(x, y, c).is_le()),
            "timestamptz_gt_timestamp" => c2!(|x, y, c| ct(x, y, c).is_gt()),
            "timestamptz_ge_timestamp" => c2!(|x, y, c| ct(x, y, c).is_ge()),
            "timestamptz_cmp_timestamp" => c2!(ct),
            "now" => c0!(now), "statement_timestamp" => c0!(statement_timestamp),
            "clock_timestamp" => c0!(|_: &C| clock_timestamp()),
            "timeofday" => c0!(|c| timeofday(c).into_bytes()),
            "timestamptz_pl_interval" => c2!(timestamptz_pl_interval),
            "timestamptz_mi_interval" => c2!(timestamptz_mi_interval),
            "timestamptz_pl_interval_at_zone" => c3!(|t, i, zn: &[u8], c| timestamptz_pl_interval_at_zone(t, i, &z(zn), c)),
            "timestamptz_mi_interval_at_zone" => c3!(|t, i, zn: &[u8], c| timestamptz_mi_interval_at_zone(t, i, &z(zn), c)),
            "in_range_timestamptz_interval" => (|a: &[Datum], c: &C| {
                in_range_timestamptz_interval(a[0].as_i64(), a[1].as_i64(), Arg::get(&a[2]), a[3].as_bool(), a[4].as_bool(), c)
                    .map(Datum::from_bool)
            }) as BuiltinCx,
            "timestamptz_age" => c2!(timestamptz_age),
            "timestamptz_trunc" => c2!(timestamptz_trunc),
            "timestamptz_trunc_zone" => c3!(|u, t, zn: &[u8], c| timestamptz_trunc_zone(u, t, &z(zn), c)),
            "timestamptz_part" => c2!(timestamptz_part),
            "extract_timestamptz" => c2!(extract_timestamptz),
            "timestamp_zone" => c2!(|zn: &[u8], t, c| timestamp_zone(&z(zn), t, c)),
            "timestamptz_zone" => c2!(|zn: &[u8], t, c| timestamptz_zone(&z(zn), t, c)),
            "timestamp_izone" => c2!(|i: I, t, c| timestamp_izone(i, t, c)),
            "timestamptz_izone" => c2!(|i: I, t, c| timestamptz_izone(i, t, c)),
            "timestamp_timestamptz" => c1!(timestamp2timestamptz), "timestamp_at_local" => c1!(timestamp2timestamptz),
            "timestamptz_timestamp" => c1!(timestamptz2timestamp), "timestamptz_at_local" => c1!(timestamptz2timestamp),
            "make_timestamptz" => (|a: &[Datum], c: &C| {
                make_timestamptz(a[0].as_i32(), a[1].as_i32(), a[2].as_i32(), a[3].as_i32(), a[4].as_i32(), a[5].as_f64(), c)
                    .map(Datum::from_i64)
            }) as BuiltinCx,
            "make_timestamptz_at_timezone" => (|a: &[Datum], c: &C| {
                let zone = z(a[6].as_bytes());
                make_timestamptz_at_timezone(a[0].as_i32(), a[1].as_i32(), a[2].as_i32(), a[3].as_i32(), a[4].as_i32(), a[5].as_f64(), &zone, c)
                    .map(Datum::from_i64)
            }) as BuiltinCx,
        }
    }

    // names clipped at 63 bytes of the database encoding (P1-350e)
    add! {
        "text_name" => c1!(|t, c: &DateTimeConfig| text::text_name(t, c.encoding)),
        "bpchar_name" => c1!(|t, c: &DateTimeConfig| text::bpchar_name(t, c.encoding)),
    }

    // formatting.c (formatting.rs); the NULL-returning ones are also in TABLE_FULL
    {
        use formatting::*;
        add! {
            "to_timestamp" => c2!(to_timestamp), "to_date" => c2!(to_date),
            "timestamptz_to_char" => c2!(timestamptz_to_char),
            // the lc_numeric / lc_monetary / lc_time symbols
            "numeric_to_char" => c2!(|v: &[u8], f: &[u8], c: &DateTimeConfig| numeric_to_char(v, f, &c.locale)),
            "int4_to_char" => c2!(|v: i32, f: &[u8], c: &DateTimeConfig| int4_to_char(v, f, &c.locale)),
            "int8_to_char" => c2!(|v: i64, f: &[u8], c: &DateTimeConfig| int8_to_char(v, f, &c.locale)),
            "float4_to_char" => c2!(|v: f32, f: &[u8], c: &DateTimeConfig| float4_to_char(v, f, &c.locale)),
            "float8_to_char" => c2!(|v: f64, f: &[u8], c: &DateTimeConfig| float8_to_char(v, f, &c.locale)),
            "numeric_to_number" => c2!(|v: &[u8], f: &[u8], c: &DateTimeConfig| numeric_to_number(v, f, &c.locale)),
            "timestamp_to_char" => c2!(|v: i64, f: &[u8], c: &DateTimeConfig| timestamp_to_char(v, f, c)),
            "interval_to_char" => c2!(|v: datetime::Interval, f: &[u8], c: &DateTimeConfig| interval_to_char(v, f, c)),
        }
    }
    // cash.c: the lc_monetary scale (frac_digits)
    {
        use cash::*;
        add! {
            "int4_cash" => c1!(|i: i32, c: &DateTimeConfig| int8_cash(i as i64, &c.locale)),
            "int8_cash" => c1!(|i: i64, c: &DateTimeConfig| int8_cash(i, &c.locale)),
            "numeric_cash" => c1!(|n: &[u8], c: &DateTimeConfig| numeric_cash(n, &c.locale)),
            "cash_numeric" => c1!(|m: i64, c: &DateTimeConfig| cash_numeric(m, &c.locale)),
        }
    }

    m
});

/// The built-ins that count characters, registered with `B` = a SQL_ASCII
/// database, where a byte is a character (P1-350f).
fn byte_fns<const B: bool>(m: &mut HashMap<&'static str, Builtin>) {
    use crate::like::*;
    use crate::strfuncs::*;
    use crate::text::*;
    macro_rules! add {
        ($($name:literal => $f:expr),* $(,)?) => { $( m.insert($name, $f); )* };
    }
    add! {
        "bpchar" => f3!(|s, t, e| bpchar(s, t, e, B)), "varchar" => f3!(|s, t, e| varchar(s, t, e, B)),
        "textlike" => f2!(|s, p| textlike(s, p, B)), "textnlike" => f2!(|s, p| textlike(s, p, B).map(|b| !b)),
        "namelike" => f2!(|n, p| textlike(name_str(n), p, B)),
        "namenlike" => f2!(|n, p| textlike(name_str(n), p, B).map(|b| !b)),
        "texticlike" => f2!(|s, p| texticlike(s, p, B)),
        "texticnlike" => f2!(|s, p| texticlike(s, p, B).map(|b| !b)),
        "nameiclike" => f2!(|n, p| texticlike(name_str(n), p, B)),
        "nameicnlike" => f2!(|n, p| texticlike(name_str(n), p, B).map(|b| !b)),
        "like_escape" => f2!(|p, e| like_escape(p, e, B)),
        "lpad" => f3!(|s, l, f| lpad(s, l, f, B)), "rpad" => f3!(|s, l, f| rpad(s, l, f, B)),
        "btrim" => f2!(|s, t| btrim(s, t, B)), "ltrim" => f2!(|s, t| ltrim(s, t, B)),
        "rtrim" => f2!(|s, t| rtrim(s, t, B)),
        "translate" => f3!(|s, f, t| translate(s, f, t, B)),
        "text_substr" => f3!(|s, f, l| text_substr(s, f, l, B)),
        "text_substr_no_len" => f2!(|s, f| text_substr_no_len(s, f, B)),
        "textoverlay" => (|a: &[Datum]| {
            textoverlay(a[0].as_bytes(), a[1].as_bytes(), a[2].as_i32(), a[3].as_i32(), B).ret()
        }) as Builtin,
        "textoverlay_no_len" => f3!(|s, r, p| textoverlay_no_len(s, r, p, B)),
        "text_left" => f2!(|s, n| text_left(s, n, B)), "text_right" => f2!(|s, n| text_right(s, n, B)),
        "text_reverse" => f1!(|s| text_reverse(s, B)),
    }
}

/// The built-ins that differ in a SQL_ASCII database ([`byte_fns`]), for the
/// catalog to use there instead of [`builtin`]'s.
pub fn builtin_sql_ascii(prosrc: &str) -> Option<Builtin> {
    static T: LazyLock<HashMap<&'static str, Builtin>> = LazyLock::new(|| {
        let mut m = HashMap::new();
        byte_fns::<true>(&mut m);
        m
    });
    T.get(prosrc).copied()
}

static TABLE: LazyLock<HashMap<&'static str, Builtin>> = LazyLock::new(|| {
    let mut m: HashMap<&'static str, Builtin> = HashMap::new();
    byte_fns::<false>(&mut m);
    json::registry::strict(&mut m);
    json::registry::strict_of_full(&mut m);
    tsearch::registry::strict(&mut m);
    #[allow(unused_macros)]
    macro_rules! add {
        ($($name:literal => $f:expr),* $(,)?) => { $( m.insert($name, $f); )* };
    }
    // The six comparison operators plus the btree support function, from an
    // `Ordering` function. `$lt` etc. are the operator function names.
    macro_rules! cmp {
        ($a:ty, $b:ty, $cmp:expr; $eq:literal $ne:literal $lt:literal $le:literal $gt:literal $ge:literal $bt:literal) => {
            add! {
                $eq => f2!(|x: $a, y: $b| ($cmp)(x, y) == Ordering::Equal),
                $ne => f2!(|x: $a, y: $b| ($cmp)(x, y) != Ordering::Equal),
                $lt => f2!(|x: $a, y: $b| ($cmp)(x, y) == Ordering::Less),
                $le => f2!(|x: $a, y: $b| ($cmp)(x, y) != Ordering::Greater),
                $gt => f2!(|x: $a, y: $b| ($cmp)(x, y) == Ordering::Greater),
                $ge => f2!(|x: $a, y: $b| ($cmp)(x, y) != Ordering::Less),
                $bt => f2!(|x: $a, y: $b| ($cmp)(x, y)),
            }
        };
    }
    // Integer comparisons, widened to i64 (exact).
    macro_rules! int_cmp {
        ($a:ty, $b:ty; $($names:literal)*) => {
            cmp!($a, $b, |x: $a, y: $b| (x as i64).cmp(&(y as i64)); $($names)*)
        };
    }

    // bool
    cmp!(bool, bool, |x: bool, y: bool| x.cmp(&y); "booleq" "boolne" "boollt" "boolle" "boolgt" "boolge" "btboolcmp");
    add! {
        "booltext" => f1!(booltext),
        "int4_bool" => f1!(int4_bool),
        "bool_int4" => f1!(bool_int4),
    }

    // integers
    int_cmp!(i16, i16; "int2eq" "int2ne" "int2lt" "int2le" "int2gt" "int2ge" "btint2cmp");
    int_cmp!(i32, i32; "int4eq" "int4ne" "int4lt" "int4le" "int4gt" "int4ge" "btint4cmp");
    int_cmp!(i64, i64; "int8eq" "int8ne" "int8lt" "int8le" "int8gt" "int8ge" "btint8cmp");
    int_cmp!(i16, i32; "int24eq" "int24ne" "int24lt" "int24le" "int24gt" "int24ge" "btint24cmp");
    int_cmp!(i32, i16; "int42eq" "int42ne" "int42lt" "int42le" "int42gt" "int42ge" "btint42cmp");
    int_cmp!(i16, i64; "int28eq" "int28ne" "int28lt" "int28le" "int28gt" "int28ge" "btint28cmp");
    int_cmp!(i64, i16; "int82eq" "int82ne" "int82lt" "int82le" "int82gt" "int82ge" "btint82cmp");
    int_cmp!(i32, i64; "int48eq" "int48ne" "int48lt" "int48le" "int48gt" "int48ge" "btint48cmp");
    int_cmp!(i64, i32; "int84eq" "int84ne" "int84lt" "int84le" "int84gt" "int84ge" "btint84cmp");
    cmp!(u32, u32, |x: u32, y: u32| x.cmp(&y); "oideq" "oidne" "oidlt" "oidle" "oidgt" "oidge" "btoidcmp");
    add! {
        "int2um" => f1!(int2um), "int4um" => f1!(int4um), "int8um" => f1!(int8um),
        "int2up" => f1!(|x: i16| x), "int4up" => f1!(|x: i32| x), "int8up" => f1!(|x: i64| x),
        "int2abs" => f1!(int2abs), "int4abs" => f1!(int4abs), "int8abs" => f1!(int8abs),
        "int2pl" => f2!(int2pl), "int2mi" => f2!(int2mi), "int2mul" => f2!(int2mul), "int2div" => f2!(int2div),
        "int4pl" => f2!(int4pl), "int4mi" => f2!(int4mi), "int4mul" => f2!(int4mul), "int4div" => f2!(int4div),
        "int8pl" => f2!(int8pl), "int8mi" => f2!(int8mi), "int8mul" => f2!(int8mul), "int8div" => f2!(int8div),
        "int24pl" => f2!(int24pl), "int24mi" => f2!(int24mi), "int24mul" => f2!(int24mul), "int24div" => f2!(int24div),
        "int42pl" => f2!(int42pl), "int42mi" => f2!(int42mi), "int42mul" => f2!(int42mul), "int42div" => f2!(int42div),
        "int28pl" => f2!(int28pl), "int28mi" => f2!(int28mi), "int28mul" => f2!(int28mul), "int28div" => f2!(int28div),
        "int82pl" => f2!(int82pl), "int82mi" => f2!(int82mi), "int82mul" => f2!(int82mul), "int82div" => f2!(int82div),
        "int48pl" => f2!(int48pl), "int48mi" => f2!(int48mi), "int48mul" => f2!(int48mul), "int48div" => f2!(int48div),
        "int84pl" => f2!(int84pl), "int84mi" => f2!(int84mi), "int84mul" => f2!(int84mul), "int84div" => f2!(int84div),
        "int2mod" => f2!(int2mod), "int4mod" => f2!(int4mod), "int8mod" => f2!(int8mod),
        "int4gcd" => f2!(int4gcd), "int8gcd" => f2!(int8gcd), "int4lcm" => f2!(int4lcm), "int8lcm" => f2!(int8lcm),
        "int2larger" => f2!(|x: i16, y: i16| x.max(y)), "int2smaller" => f2!(|x: i16, y: i16| x.min(y)),
        "int4larger" => f2!(|x: i32, y: i32| x.max(y)), "int4smaller" => f2!(|x: i32, y: i32| x.min(y)),
        "int8larger" => f2!(|x: i64, y: i64| x.max(y)), "int8smaller" => f2!(|x: i64, y: i64| x.min(y)),
        "oidlarger" => f2!(|x: u32, y: u32| x.max(y)), "oidsmaller" => f2!(|x: u32, y: u32| x.min(y)),
        "int2and" => f2!(|x: i16, y: i16| x & y), "int2or" => f2!(|x: i16, y: i16| x | y),
        "int2xor" => f2!(|x: i16, y: i16| x ^ y), "int2not" => f1!(|x: i16| !x),
        "int4and" => f2!(|x: i32, y: i32| x & y), "int4or" => f2!(|x: i32, y: i32| x | y),
        "int4xor" => f2!(|x: i32, y: i32| x ^ y), "int4not" => f1!(|x: i32| !x),
        "int8and" => f2!(|x: i64, y: i64| x & y), "int8or" => f2!(|x: i64, y: i64| x | y),
        "int8xor" => f2!(|x: i64, y: i64| x ^ y), "int8not" => f1!(|x: i64| !x),
        "int2shl" => f2!(int2shl), "int2shr" => f2!(int2shr),
        "int4shl" => f2!(int4shl), "int4shr" => f2!(int4shr),
        "int8shl" => f2!(int8shl), "int8shr" => f2!(int8shr),
        // casts
        "i2toi4" => f1!(|x: i16| x as i32), "i4toi2" => f1!(i4toi2),
        "int28" => f1!(|x: i16| x as i64), "int82" => f1!(int82),
        "int48" => f1!(|x: i32| x as i64), "int84" => f1!(int84),
        "i8tooid" => f1!(i8tooid), "oidtoi8" => f1!(|x: u32| x as i64),
        "i2tod" => f1!(|x: i16| x as f64), "i4tod" => f1!(|x: i32| x as f64), "i8tod" => f1!(|x: i64| x as f64),
        "i2tof" => f1!(|x: i16| x as f32), "i4tof" => f1!(|x: i32| x as f32), "i8tof" => f1!(|x: i64| x as f32),
        "dtoi2" => f1!(dtoi2), "dtoi4" => f1!(dtoi4), "dtoi8" => f1!(dtoi8),
        "ftoi2" => f1!(ftoi2), "ftoi4" => f1!(ftoi4), "ftoi8" => f1!(ftoi8),
        "ftod" => f1!(|x: f32| x as f64), "dtof" => f1!(dtof),
    }

    // floats
    cmp!(f32, f32, float4_cmp; "float4eq" "float4ne" "float4lt" "float4le" "float4gt" "float4ge" "btfloat4cmp");
    cmp!(f64, f64, float8_cmp; "float8eq" "float8ne" "float8lt" "float8le" "float8gt" "float8ge" "btfloat8cmp");
    cmp!(f32, f64, |x: f32, y| float8_cmp(x as f64, y);
        "float48eq" "float48ne" "float48lt" "float48le" "float48gt" "float48ge" "btfloat48cmp");
    cmp!(f64, f32, |x, y: f32| float8_cmp(x, y as f64);
        "float84eq" "float84ne" "float84lt" "float84le" "float84gt" "float84ge" "btfloat84cmp");
    add! {
        "float4pl" => f2!(float4pl), "float4mi" => f2!(float4mi), "float4mul" => f2!(float4mul), "float4div" => f2!(float4div),
        "float8pl" => f2!(float8pl), "float8mi" => f2!(float8mi), "float8mul" => f2!(float8mul), "float8div" => f2!(float8div),
        "float48pl" => f2!(float48pl), "float48mi" => f2!(float48mi), "float48mul" => f2!(float48mul), "float48div" => f2!(float48div),
        "float84pl" => f2!(float84pl), "float84mi" => f2!(float84mi), "float84mul" => f2!(float84mul), "float84div" => f2!(float84div),
        "float4um" => f1!(|x: f32| -x), "float8um" => f1!(|x: f64| -x),
        "float4up" => f1!(|x: f32| x), "float8up" => f1!(|x: f64| x),
        "float4abs" => f1!(|x: f32| x.abs()), "float8abs" => f1!(|x: f64| x.abs()),
        "float4larger" => f2!(float4larger), "float4smaller" => f2!(float4smaller),
        "float8larger" => f2!(float8larger), "float8smaller" => f2!(float8smaller),
        "dround" => f1!(dround), "dtrunc" => f1!(dtrunc), "dsign" => f1!(dsign),
        "dceil" => f1!(|x: f64| x.ceil()), "dfloor" => f1!(|x: f64| x.floor()),
        "dsqrt" => f1!(dsqrt), "dcbrt" => f1!(dcbrt),
        "derf" => f1!(derf), "derfc" => f1!(derfc), "dgamma" => f1!(dgamma), "dlgamma" => f1!(dlgamma),
    }

    // strings
    cmp!(&[u8], &[u8], text_cmp; "texteq" "textne" "text_lt" "text_le" "text_gt" "text_ge" "bttextcmp");
    cmp!(&[u8], &[u8], bpchar_cmp; "bpchareq" "bpcharne" "bpcharlt" "bpcharle" "bpchargt" "bpcharge" "bpcharcmp");
    add! { "bpchareq" => f2!(bpchar_eq), "bpcharne" => f2!(|x, y| !bpchar_eq(x, y)) }
    cmp!(&[u8], &[u8], name_cmp; "nameeq" "namene" "namelt" "namele" "namegt" "namege" "btnamecmp");
    cmp!(&[u8], &[u8], |x, y| name_str(x).cmp(y);
        "nameeqtext" "namenetext" "namelttext" "nameletext" "namegttext" "namegetext" "btnametextcmp");
    cmp!(&[u8], &[u8], |x: &[u8], y| x.cmp(name_str(y));
        "texteqname" "textnename" "textltname" "textlename" "textgtname" "textgename" "bttextnamecmp");
    cmp!(u8, u8, |x: u8, y: u8| x.cmp(&y); "chareq" "charne" "charlt" "charle" "chargt" "charge" "btcharcmp");
    add! {
        "textcat" => f2!(textcat), "textlen" => f1!(textlen), "textoctetlen" => f1!(textoctetlen),
        "text_larger" => f2!(text_larger), "text_smaller" => f2!(text_smaller),
        "bpcharlen" => f1!(bpcharlen), "bpcharoctetlen" => f1!(textoctetlen),
        "bpchar_larger" => f2!(|x, y| if bpchar_cmp(x, y) != Ordering::Less { x } else { y }),
        "bpchar_smaller" => f2!(|x, y| if bpchar_cmp(x, y) != Ordering::Greater { x } else { y }),
        "rtrim1" => f1!(rtrim1),
        "name_text" => f1!(name_text), "name_bpchar" => f1!(name_text),
        "char_text" => f1!(char_text), "text_char" => f1!(text_char), "char_bpchar" => f1!(char_bpchar),
        "chartoi4" => f1!(chartoi4), "i4tochar" => f1!(i4tochar),
    }

    // numeric
    cmp!(&[u8], &[u8], numeric_cmp; "numeric_eq" "numeric_ne" "numeric_lt" "numeric_le" "numeric_gt" "numeric_ge" "numeric_cmp");
    add! {
        "numeric" => f2!(numeric), "numeric_abs" => f1!(numeric_abs),
        "numeric_uminus" => f1!(numeric_uminus), "numeric_uplus" => f1!(numeric_uplus),
        "numeric_sign" => f1!(numeric_sign), "numeric_round" => f2!(numeric_round),
        "numeric_trunc" => f2!(numeric_trunc), "numeric_ceil" => f1!(numeric_ceil),
        "numeric_floor" => f1!(numeric_floor), "numeric_inc" => f1!(numeric_inc),
        "numeric_add" => f2!(numeric_add_to::<Short>), "numeric_sub" => f2!(numeric_sub_to::<Short>),
        "numeric_mul" => f2!(numeric_mul_to::<Short>), "numeric_div" => f2!(numeric_div),
        "numeric_div_trunc" => f2!(numeric_div_trunc), "numeric_mod" => f2!(numeric_mod),
        "numeric_smaller" => f2!(numeric_smaller), "numeric_larger" => f2!(numeric_larger),
        "numeric_gcd" => f2!(numeric_gcd), "numeric_lcm" => f2!(numeric_lcm),
        "numeric_fac" => f1!(numeric_fac), "numeric_sqrt" => f1!(numeric_sqrt),
        "numeric_exp" => f1!(numeric_exp), "numeric_ln" => f1!(numeric_ln),
        "numeric_log" => f2!(numeric_log), "numeric_power" => f2!(numeric_power),
        "numeric_trim_scale" => f1!(numeric_trim_scale),
        "hash_numeric" => f1!(hash_numeric), "hash_numeric_extended" => f2!(hash_numeric_extended),
        "int2_numeric" => f1!(|x: i16| int8_numeric(x as i64)),
        "int4_numeric" => f1!(|x: i32| int8_numeric(x as i64)),
        "int8_numeric" => f1!(int8_numeric),
        "float4_numeric" => f1!(float4_numeric), "float8_numeric" => f1!(float8_numeric),
        "numeric_int2" => f1!(numeric_int2), "numeric_int4" => f1!(numeric_int4),
        "numeric_int8" => f1!(numeric_int8),
        "numeric_float4" => f1!(numeric_float4), "numeric_float8" => f1!(numeric_float8),
        "width_bucket_numeric" => (|a: &[Datum]| {
            width_bucket_numeric(a[0].as_bytes(), a[1].as_bytes(), a[2].as_bytes(), a[3].as_i32())
                .map(Datum::from_i32)
        }) as Builtin,
        "in_range_numeric_numeric" => (|a: &[Datum]| {
            in_range_numeric_numeric(a[0].as_bytes(), a[1].as_bytes(), a[2].as_bytes(), a[3].as_bool(), a[4].as_bool())
                .map(Datum::from_bool)
        }) as Builtin,
    }

    // LIKE / ILIKE / SIMILAR TO (like.rs)
    add! {
        "bytealike" => f2!(bytealike), "byteanlike" => f2!(|s, p| bytealike(s, p).map(|b| !b)),
        "like_escape_bytea" => f2!(like_escape_bytea),
        "similar_to_escape_1" => f1!(|p| similar_escape(p, None)),
        "similar_to_escape_2" => f2!(|p, e| similar_escape(p, Some(e))),
    }

    // regular expressions: regexp.c (regexp.rs)
    // ponytail: builtins get no session state yet, so each call compiles
    // with a fresh RegexCache; the executor should own one per session and
    // call regexp::* directly (upstream caches 32 patterns per backend).
    {
        use regexp::*;
        fn c() -> RegexCache {
            RegexCache::new()
        }
        let replace_ext: Builtin = |a| {
            let n = a.get(4).map(Datum::as_i32);
            let r = textregexreplace_extended(
                &mut c(),
                a[0].as_bytes(),
                a[1].as_bytes(),
                a[2].as_bytes(),
                a[3].as_i32(),
                n,
                re_text(a, 5),
            );
            r.map(Datum::from_bytes)
        };
        let count: Builtin = |a| {
            regexp_count(
                &mut c(),
                a[0].as_bytes(),
                a[1].as_bytes(),
                re_int(a, 2),
                re_text(a, 3),
            )
            .map(Datum::from_i32)
        };
        let instr: Builtin = |a| {
            let (s, p) = (a[0].as_bytes(), a[1].as_bytes());
            regexp_instr(
                &mut c(),
                s,
                p,
                re_int(a, 2),
                re_int(a, 3),
                re_int(a, 4),
                re_text(a, 5),
                re_int(a, 6),
            )
            .map(Datum::from_i32)
        };
        let like: Builtin = |a| {
            regexp_like(&mut c(), a[0].as_bytes(), a[1].as_bytes(), re_text(a, 2))
                .map(Datum::from_bool)
        };
        let substr: Builtin = |a| Ret::ret(regexp_substr_datums(a));
        let matchf: Builtin = |a| Ret::ret(regexp_match_datums(a));
        let split: Builtin = |a| {
            let pieces = regexp_split(
                &mut c(),
                a[0].as_bytes(),
                a[1].as_bytes(),
                re_text(a, 2),
                "regexp_split_to_array()",
            )?;
            text_array(pieces.into_iter().map(Some).collect())
        };
        add! {
            "textregexeq" => f2!(|s, p| textregexeq(&mut c(), s, p)),
            "textregexne" => f2!(|s, p| textregexeq(&mut c(), s, p).map(|b| !b)),
            "texticregexeq" => f2!(|s, p| texticregexeq(&mut c(), s, p)),
            "texticregexne" => f2!(|s, p| texticregexeq(&mut c(), s, p).map(|b| !b)),
            "nameregexeq" => f2!(|n, p| textregexeq(&mut c(), name_str(n), p)),
            "nameregexne" => f2!(|n, p| textregexeq(&mut c(), name_str(n), p).map(|b| !b)),
            "nameicregexeq" => f2!(|n, p| texticregexeq(&mut c(), name_str(n), p)),
            "nameicregexne" => f2!(|n, p| texticregexeq(&mut c(), name_str(n), p).map(|b| !b)),
            "textregexsubstr" => f2!(|s, p| textregexsubstr(&mut c(), s, p)),
            "textregexreplace_noopt" => f3!(|s, p, r| textregexreplace_noopt(&mut c(), s, p, r)),
            "textregexreplace" => (|a: &[Datum]| {
                textregexreplace(&mut c(), a[0].as_bytes(), a[1].as_bytes(), a[2].as_bytes(), a[3].as_bytes()).map(Datum::from_bytes)
            }) as Builtin,
            "textregexreplace_extended" => replace_ext, "textregexreplace_extended_no_flags" => replace_ext,
            "textregexreplace_extended_no_n" => replace_ext,
            "regexp_count" => count, "regexp_count_no_start" => count, "regexp_count_no_flags" => count,
            "regexp_instr" => instr, "regexp_instr_no_start" => instr, "regexp_instr_no_n" => instr,
            "regexp_instr_no_endoption" => instr, "regexp_instr_no_flags" => instr, "regexp_instr_no_subexpr" => instr,
            "regexp_like" => like, "regexp_like_no_flags" => like,
            "regexp_match" => matchf, "regexp_match_no_flags" => matchf,
            "regexp_split_to_array" => split, "regexp_split_to_array_no_flags" => split,
            "regexp_substr" => substr, "regexp_substr_no_start" => substr, "regexp_substr_no_n" => substr,
            "regexp_substr_no_flags" => substr, "regexp_substr_no_subexpr" => substr,
        }
    }

    // string functions (strfuncs.rs)
    // The pattern operators' `=`/`<>` are texteq/bpchareq, already above.
    macro_rules! pattern_cmp {
        ($cmp:expr; $lt:literal $le:literal $gt:literal $ge:literal $bt:literal) => {
            add! {
                $lt => f2!(|x, y| ($cmp)(x, y) == Ordering::Less),
                $le => f2!(|x, y| ($cmp)(x, y) != Ordering::Greater),
                $gt => f2!(|x, y| ($cmp)(x, y) == Ordering::Greater),
                $ge => f2!(|x, y| ($cmp)(x, y) != Ordering::Less),
                $bt => f2!(|x, y| ($cmp)(x, y)),
            }
        };
    }
    pattern_cmp!(text_pattern_cmp;
        "text_pattern_lt" "text_pattern_le" "text_pattern_gt" "text_pattern_ge" "bttext_pattern_cmp");
    pattern_cmp!(bpchar_pattern_cmp;
        "bpchar_pattern_lt" "bpchar_pattern_le" "bpchar_pattern_gt" "bpchar_pattern_ge" "btbpchar_pattern_cmp");
    add! {
        "lower" => f1!(lower), "upper" => f1!(upper), "casefold" => f1!(lower), "initcap" => f1!(initcap),
        "btrim1" => f1!(btrim1), "ltrim1" => f1!(ltrim1),
        "ascii" => f1!(ascii), "chr" => f1!(chr), "repeat" => f2!(repeat),
        "textpos" => f2!(textpos), "replace_text" => f3!(replace_text), "split_part" => f3!(split_part),
        "text_starts_with" => f2!(text_starts_with),
        "to_bin32" => f1!(to_bin32), "to_bin64" => f1!(to_bin64), "to_oct32" => f1!(to_oct32),
        "to_oct64" => f1!(to_oct64), "to_hex32" => f1!(to_hex32), "to_hex64" => f1!(to_hex64),
        "unicode_normalize_func" => f2!(unicode_normalize), "unicode_is_normalized" => f2!(unicode_is_normalized),
        "unicode_assigned" => f1!(unicode_assigned), "unicode_version" => (|_: &[Datum]| Ret::ret(unicode_version().to_string())) as Builtin,
        "parse_ident" => (|a: &[Datum]| crate::parseident::parse_ident(a[0].as_bytes(), a[1].as_bool())) as Builtin,
        "quote_ident" => f1!(quote_ident), "quote_literal" => f1!(quote_literal), "unistr" => f1!(unistr),
        "nameconcatoid" => f2!(nameconcatoid),
        "md5_text" => f1!(md5_hex), "md5_bytea" => f1!(md5_hex),
        "getdatabaseencoding" => (|_: &[Datum]| Ok(Datum::from_bytes(namein("UTF8")))) as Builtin,
    }

    // bytea (bytea.rs, digest.rs)
    cmp!(&[u8], &[u8], |x: &[u8], y| x.cmp(y);
        "byteaeq" "byteane" "bytealt" "byteale" "byteagt" "byteage" "byteacmp");
    add! {
        "byteacat" => f2!(textcat), "byteaoctetlen" => f1!(textoctetlen),
        "bytea_larger" => f2!(text_larger), "bytea_smaller" => f2!(text_smaller),
        "bytea_substr" => f3!(bytea_substr), "bytea_substr_no_len" => f2!(bytea_substr_no_len),
        "byteaoverlay" => (|a: &[Datum]| byteaoverlay(a[0].as_bytes(), a[1].as_bytes(), a[2].as_i32(), a[3].as_i32()).ret()) as Builtin,
        "byteaoverlay_no_len" => f3!(byteaoverlay_no_len),
        "byteapos" => f2!(byteapos), "bytea_bit_count" => f1!(bytea_bit_count),
        "byteaGetByte" => f2!(bytea_get_byte), "byteaGetBit" => f2!(bytea_get_bit),
        "byteaSetByte" => f3!(bytea_set_byte), "byteaSetBit" => f3!(bytea_set_bit),
        "bytea_reverse" => f1!(bytea_reverse),
        "byteatrim" => f2!(byteatrim), "bytealtrim" => f2!(bytealtrim), "byteartrim" => f2!(byteartrim),
        "bytea_int2" => f1!(bytea_int2), "bytea_int4" => f1!(bytea_int4), "bytea_int8" => f1!(bytea_int8),
        "int2_bytea" => f1!(int2send), "int4_bytea" => f1!(int4send), "int8_bytea" => f1!(int8send),
        "binary_encode" => f2!(binary_encode), "binary_decode" => f2!(binary_decode),
        "sha224_bytea" => f1!(digest::sha224), "sha256_bytea" => f1!(digest::sha256),
        "sha384_bytea" => f1!(digest::sha384), "sha512_bytea" => f1!(digest::sha512),
        "crc32_bytea" => f1!(digest::crc32), "crc32c_bytea" => f1!(digest::crc32c),
        // typsend functions, also callable from SQL
        "boolsend" => f1!(boolsend), "charsend" => f1!(charsend), "int2send" => f1!(int2send),
        "int4send" => f1!(int4send), "int8send" => f1!(int8send), "oidsend" => f1!(oidsend),
        "float4send" => f1!(float4send), "float8send" => f1!(float8send),
        "textsend" => f1!(textsend), "varcharsend" => f1!(textsend), "bpcharsend" => f1!(textsend),
        "unknownsend" => f1!(textsend), "namesend" => f1!(namesend), "byteasend" => f1!(byteasend),
        "numeric_send" => f1!(numeric_send),
    }

    // datetime: timestamp.c (datetime/timestamp.rs)
    {
        use datetime::Interval as I;
        use datetime::timestamp::*;
        cmp!(i64, i64, |x: i64, y: i64| x.cmp(&y); "timestamp_eq" "timestamp_ne" "timestamp_lt" "timestamp_le" "timestamp_gt" "timestamp_ge" "timestamp_cmp");
        cmp!(I, I, interval_cmp; "interval_eq" "interval_ne" "interval_lt" "interval_le" "interval_gt" "interval_ge" "interval_cmp");
        add! {
            "timestamp_hash" => f1!(timestamp_hash), "timestamptz_hash" => f1!(timestamp_hash),
            "timestamp_hash_extended" => f2!(timestamp_hash_extended), "timestamptz_hash_extended" => f2!(timestamp_hash_extended),
            "interval_hash" => f1!(interval_hash), "interval_hash_extended" => f2!(interval_hash_extended),
            "timestamp_smaller" => f2!(|x: i64, y: i64| x.min(y)), "timestamp_larger" => f2!(|x: i64, y: i64| x.max(y)),
            "interval_smaller" => f2!(interval_smaller), "interval_larger" => f2!(interval_larger),
            "timestamp_mi" => f2!(timestamp_mi), "timestamp_pl_interval" => f2!(timestamp_pl_interval),
            "timestamp_mi_interval" => f2!(timestamp_mi_interval),
            "interval_justify_interval" => f1!(interval_justify_interval),
            "interval_justify_hours" => f1!(interval_justify_hours), "interval_justify_days" => f1!(interval_justify_days),
            "interval_um" => f1!(interval_um), "interval_pl" => f2!(interval_pl), "interval_mi" => f2!(interval_mi),
            "interval_mul" => f2!(interval_mul), "mul_d_interval" => f2!(|f: f64, i: I| interval_mul(i, f)),
            "interval_div" => f2!(interval_div),
            "in_range_timestamp_interval" => (|a: &[Datum]| {
                in_range_timestamp_interval(a[0].as_i64(), a[1].as_i64(), Arg::get(&a[2]), a[3].as_bool(), a[4].as_bool())
                    .map(Datum::from_bool)
            }) as Builtin,
            "in_range_interval_interval" => (|a: &[Datum]| {
                in_range_interval_interval(Arg::get(&a[0]), Arg::get(&a[1]), Arg::get(&a[2]), a[3].as_bool(), a[4].as_bool())
                    .map(Datum::from_bool)
            }) as Builtin,
            "timestamp_age" => f2!(timestamp_age),
            "timestamp_bin" => f3!(timestamp_bin), "timestamptz_bin" => f3!(timestamp_bin),
            "timestamp_trunc" => f2!(timestamp_trunc), "interval_trunc" => f2!(interval_trunc),
            "timestamp_part" => f2!(timestamp_part),
            "extract_timestamp" => f2!(extract_timestamp),
            "interval_part" => f2!(interval_part),
            "extract_interval" => f2!(extract_interval),
            "timestamp_finite" => f1!(timestamp_finite), "interval_finite" => f1!(interval_finite),
            // ponytail: OVERLAPS is non-strict but registered strict: a NULL
            // argument gives NULL where stock may still answer.
            "overlaps_timestamp" => (|a: &[Datum]| {
                let s = |i: usize| Some(a[i].as_i64());
                Ok(Datum::from_bool(overlaps_timestamp(s(0), s(1), s(2), s(3)).unwrap_or(false)))
            }) as Builtin,
            "timestamp_scale" => f2!(timestamp_scale), "timestamptz_scale" => f2!(timestamp_scale),
            "interval_scale" => f2!(interval_scale),
            "float8_timestamptz" => f1!(float8_timestamptz),
            "timestamp_send" => f1!(timestamp_send), "timestamptz_send" => f1!(timestamp_send),
            "interval_send" => f1!(|i: I| interval_send(&i)),
            "make_timestamp" => (|a: &[Datum]| {
                make_timestamp(a[0].as_i32(), a[1].as_i32(), a[2].as_i32(), a[3].as_i32(), a[4].as_i32(), a[5].as_f64())
                    .map(Datum::from_i64)
            }) as Builtin,
            "make_interval" => (|a: &[Datum]| {
                make_interval(a[0].as_i32(), a[1].as_i32(), a[2].as_i32(), a[3].as_i32(), a[4].as_i32(), a[5].as_i32(), a[6].as_f64())
                    .map(|i| i.datum())
            }) as Builtin,
        }
    }

    // datetime: date.c (datetime/date.rs)
    {
        use datetime::date::*;
        use datetime::{Interval, TimeTz};
        cmp!(i32, i32, date_cmp; "date_eq" "date_ne" "date_lt" "date_le" "date_gt" "date_ge" "date_cmp");
        cmp!(i64, i64, time_cmp; "time_eq" "time_ne" "time_lt" "time_le" "time_gt" "time_ge" "time_cmp");
        cmp!(TimeTz, TimeTz, timetz_cmp; "timetz_eq" "timetz_ne" "timetz_lt" "timetz_le" "timetz_gt" "timetz_ge" "timetz_cmp");
        cmp!(i32, i64, date_cmp_timestamp; "date_eq_timestamp" "date_ne_timestamp" "date_lt_timestamp" "date_le_timestamp" "date_gt_timestamp" "date_ge_timestamp" "date_cmp_timestamp");
        cmp!(i64, i32, |t, d| date_cmp_timestamp(d, t).reverse(); "timestamp_eq_date" "timestamp_ne_date" "timestamp_lt_date" "timestamp_le_date" "timestamp_gt_date" "timestamp_ge_date" "timestamp_cmp_date");
        add! {
            "hashdate" => f1!(hashdate), "hashdateextended" => f2!(hashdateextended),
            "time_hash" => f1!(time_hash), "time_hash_extended" => f2!(time_hash_extended),
            "timetz_hash" => f1!(timetz_hash), "timetz_hash_extended" => f2!(timetz_hash_extended),
            "date_larger" => f2!(|x: i32, y: i32| x.max(y)), "date_smaller" => f2!(|x: i32, y: i32| x.min(y)),
            "time_larger" => f2!(|x: i64, y: i64| x.max(y)), "time_smaller" => f2!(|x: i64, y: i64| x.min(y)),
            "timetz_larger" => f2!(timetz_larger), "timetz_smaller" => f2!(timetz_smaller),
            "date_finite" => f1!(date_finite), "date_mi" => f2!(date_mi),
            "date_pli" => f2!(date_pli), "date_mii" => f2!(date_mii),
            "date_pl_interval" => f2!(date_pl_interval), "date_mi_interval" => f2!(date_mi_interval),
            "date_timestamp" => f1!(date2timestamp), "timestamp_date" => f1!(timestamp_date),
            "make_date" => f3!(make_date), "make_time" => f3!(make_time),
            "time_scale" => f2!(time_scale), "timetz_scale" => f2!(timetz_scale),
            "timestamp_time" => f1!(timestamp_time), "datetime_timestamp" => f2!(datetime_timestamp),
            "time_interval" => f1!(time_interval), "interval_time" => f1!(interval_time),
            "time_mi_time" => f2!(time_mi_time),
            "time_pl_interval" => f2!(time_pl_interval), "time_mi_interval" => f2!(time_mi_interval),
            "timetz_pl_interval" => f2!(timetz_pl_interval), "timetz_mi_interval" => f2!(timetz_mi_interval),
            "timetz_time" => f1!(timetz_time), "datetimetz_timestamptz" => f2!(datetimetz_timestamptz),
            "extract_date" => f2!(extract_date), "extract_time" => f2!(extract_time),
            "time_part" => f2!(time_part), "extract_timetz" => f2!(extract_timetz),
            "timetz_part" => f2!(timetz_part),
            "date_send" => f1!(date_send), "time_send" => f1!(time_send), "timetz_send" => f1!(timetz_send),
            // ponytail: overlaps is non-strict in pg_proc; this is the all-non-NULL case.
            "overlaps_time" => (|a: &[Datum]| Ok(Datum::from_bool(overlaps_time(a[0].as_i64(), a[1].as_i64(), a[2].as_i64(), a[3].as_i64())))) as Builtin,
            "overlaps_timetz" => (|a: &[Datum]| {
                let t = |i: usize| TimeTz::from_bytes(a[i].as_bytes());
                Ok(Datum::from_bool(overlaps_timetz(t(0), t(1), t(2), t(3))))
            }) as Builtin,
            "in_range_date_interval" => (|a: &[Datum]| {
                in_range_date_interval(a[0].as_i32(), a[1].as_i32(), Interval::from_bytes(a[2].as_bytes()), a[3].as_bool(), a[4].as_bool()).map(Datum::from_bool)
            }) as Builtin,
            "in_range_time_interval" => (|a: &[Datum]| {
                in_range_time_interval(a[0].as_i64(), a[1].as_i64(), Interval::from_bytes(a[2].as_bytes()), a[3].as_bool(), a[4].as_bool()).map(Datum::from_bool)
            }) as Builtin,
            "in_range_timetz_interval" => (|a: &[Datum]| {
                let t = |i: usize| TimeTz::from_bytes(a[i].as_bytes());
                in_range_timetz_interval(t(0), t(1), Interval::from_bytes(a[2].as_bytes()), a[3].as_bool(), a[4].as_bool()).map(Datum::from_bool)
            }) as Builtin,
        }
    }

    // float math and window in_range (floatmath.rs)
    add! {
        "dpow" => f2!(dpow), "dexp" => f1!(dexp), "dlog1" => f1!(dlog1), "dlog10" => f1!(dlog10),
        "dacos" => f1!(dacos), "dasin" => f1!(dasin), "datan" => f1!(datan), "datan2" => f2!(datan2),
        "dcos" => f1!(dcos), "dsin" => f1!(dsin), "dtan" => f1!(dtan), "dcot" => f1!(dcot),
        "dacosd" => f1!(dacosd), "dasind" => f1!(dasind), "datand" => f1!(datand), "datan2d" => f2!(datan2d),
        "dcosd" => f1!(dcosd), "dsind" => f1!(dsind), "dtand" => f1!(dtand), "dcotd" => f1!(dcotd),
        "degrees" => f1!(degrees), "radians" => f1!(radians),
        "dpi" => (|_: &[Datum]| Ok(Datum::from_f64(std::f64::consts::PI))) as Builtin,
        "dsinh" => f1!(dsinh), "dcosh" => f1!(dcosh), "dtanh" => f1!(dtanh),
        "dasinh" => f1!(dasinh), "dacosh" => f1!(dacosh), "datanh" => f1!(datanh),
        "width_bucket_float8" => (|a: &[Datum]| {
            width_bucket_float8(a[0].as_f64(), a[1].as_f64(), a[2].as_f64(), a[3].as_i32()).map(Datum::from_i32)
        }) as Builtin,
        "int4inc" => f1!(int4inc), "int8inc" => f1!(int8inc), "int8dec" => f1!(int8dec),
        // int8.c: regr_count's transition (the inputs only matter as non-NULLs)
        "int8inc_float8_float8" => f3!(|n: i64, _: f64, _: f64| int8inc(n)),
        // matches int8.c int8dec_any (the input only matters as non-NULL)
        "int8dec_any" => (|a: &[Datum]| int8dec(a[0].as_i64()).map(Datum::from_i64)) as Builtin,
        // misc.c: the state (the first non-NULL input) stays
        "any_value_transfn" => (|a: &[Datum]| Ok(a[0].clone())) as Builtin,
        // float.c aggregate support over float8[] states
        "float8_accum" => f2!(float8_accum),
        "float4_accum" => f2!(|t, x: f32| float8_accum(t, x as f64)),
        "float8_combine" => f2!(float8_combine),
        "float8_regr_accum" => f3!(float8_regr_accum),
        "float8_regr_combine" => f2!(float8_regr_combine),
        "pg_size_pretty" => f1!(pg_size_pretty), "pg_size_pretty_numeric" => f1!(pg_size_pretty_numeric),
        "pg_size_bytes" => f1!(pg_size_bytes),
        "int4range_subdiff" => f2!(|x: i32, y: i32| x as f64 - y as f64),
        "int8range_subdiff" => f2!(|x: i64, y: i64| x as f64 - y as f64),
        // rangetypes.c: date/timestamp range subtype differences
        // matches src/backend/utils/adt/rangetypes.c numrange_subdiff: saturates instead of failing
        "numrange_subdiff" => (|a: &[Datum]| {
            let (x, y) = (a[0].as_bytes(), a[1].as_bytes());
            Ok(Datum::from_f64(match numeric_sub(x, y) {
                Ok(d) => numeric_float8_no_overflow(&d),
                Err(_) if numeric_cmp(x, y).is_lt() => f64::NEG_INFINITY,
                Err(_) => f64::INFINITY,
            }))
        }) as Builtin,
        "daterange_subdiff" => f2!(|x: i32, y: i32| x as f64 - y as f64),
        "tsrange_subdiff" => f2!(|x: i64, y: i64| (x as f64 - y as f64) / 1e6),
        "tstzrange_subdiff" => f2!(|x: i64, y: i64| (x as f64 - y as f64) / 1e6),
        "booland_statefunc" => f2!(|x: bool, y: bool| x && y),
        "boolor_statefunc" => f2!(|x: bool, y: bool| x || y),
        "btequalimage" => f1!(|_: u32| true),
    }
    macro_rules! in_range {
        ($($name:literal => $as_v:ident, $as_o:ident, $f:ident);* $(;)?) => {$(
            m.insert($name, (|a: &[Datum]| {
                $f(a[0].$as_v().into(), a[1].$as_v().into(), a[2].$as_o().into(), a[3].as_bool(), a[4].as_bool())
                    .map(Datum::from_bool)
            }) as Builtin);
        )*};
    }
    in_range! {
        "in_range_int2_int2" => as_i16, as_i16, in_range_int; "in_range_int2_int4" => as_i16, as_i32, in_range_int;
        "in_range_int2_int8" => as_i16, as_i64, in_range_int; "in_range_int4_int2" => as_i32, as_i16, in_range_int;
        "in_range_int4_int4" => as_i32, as_i32, in_range_int; "in_range_int4_int8" => as_i32, as_i64, in_range_int;
        "in_range_int8_int8" => as_i64, as_i64, in_range_int;
        "in_range_float8_float8" => as_f64, as_f64, in_range_float8;
        "in_range_float4_float8" => as_f32, as_f64, in_range_float8;
    }

    // hash support (hashfunc.c): hash_uint32 is hash_bytes of the LE word.
    // matches src/backend/utils/adt/acl.c hash_aclitem: privs + grantee + grantor
    fn aclitem_sum(a: &[u8]) -> u32 {
        let w = |i: usize| u32::from_le_bytes(a[i..i + 4].try_into().unwrap());
        w(8).wrapping_add(w(0)).wrapping_add(w(4))
    }
    fn h32(v: u32) -> i32 {
        hashfn::hash_bytes(&v.to_le_bytes()) as i32
    }
    fn h32x(v: u32, seed: i64) -> i64 {
        hashfn::hash_bytes_extended(&v.to_le_bytes(), seed as u64) as i64
    }
    fn i8fold(v: i64) -> u32 {
        let (lo, hi) = (v as u32, (v >> 32) as u32);
        lo ^ if v >= 0 { hi } else { !hi }
    }
    /// float8 bytes to hash: -0 and 0 hash alike (caller), NaNs alike.
    fn fbits(v: f64) -> [u8; 8] {
        if v.is_nan() {
            f64::NAN.to_le_bytes()
        } else {
            v.to_le_bytes()
        }
    }
    add! {
        "hashbool" => f1!(|v: bool| h32(v as u32)), "hashboolextended" => f2!(|v: bool, s| h32x(v as u32, s)),
        "hashchar" => f1!(|v: u8| h32(v as i8 as i32 as u32)),
        "hashcharextended" => f2!(|v: u8, s| h32x(v as i8 as i32 as u32, s)),
        "hashint2" => f1!(|v: i16| h32(v as i32 as u32)), "hashint2extended" => f2!(|v: i16, s| h32x(v as i32 as u32, s)),
        "hashint4" => f1!(|v: i32| h32(v as u32)), "hashint4extended" => f2!(|v: i32, s| h32x(v as u32, s)),
        "hashint8" => f1!(|v: i64| h32(i8fold(v))), "hashint8extended" => f2!(|v: i64, s| h32x(i8fold(v), s)),
        "hashoid" => f1!(|v: u32| h32(v)), "hashoidextended" => f2!(|v: u32, s| h32x(v, s)),
        // acl.c: aclitem is (grantee, grantor, privs), see catalog::AclItem
        "aclitem_eq" => f2!(|a: &[u8], b: &[u8]| a == b),
        "hash_aclitem" => f1!(|a: &[u8]| aclitem_sum(a) as i32),
        "hash_aclitem_extended" => f2!(|a: &[u8], s: i64| {
            let sum = aclitem_sum(a);
            if s == 0 { sum as i64 } else { h32x(sum, s) }
        }),
        "hashfloat8" => f1!(|v: f64| if v == 0.0 { 0 } else { hashfn::hash_bytes(&fbits(v)) as i32 }),
        "hashfloat8extended" => f2!(|v: f64, s: i64| if v == 0.0 { s } else { hashfn::hash_bytes_extended(&fbits(v), s as u64) as i64 }),
        "hashfloat4" => f1!(|v: f32| if v == 0.0 { 0 } else { hashfn::hash_bytes(&fbits(v as f64)) as i32 }),
        "hashfloat4extended" => f2!(|v: f32, s: i64| if v == 0.0 { s } else { hashfn::hash_bytes_extended(&fbits(v as f64), s as u64) as i64 }),
        "hashtext" => f1!(|t: &[u8]| hashfn::hash_bytes(t) as i32),
        "hashtextextended" => f2!(|t: &[u8], s: i64| hashfn::hash_bytes_extended(t, s as u64) as i64),
        "hashbytea" => f1!(|t: &[u8]| hashfn::hash_bytes(t) as i32),
        "hashbyteaextended" => f2!(|t: &[u8], s: i64| hashfn::hash_bytes_extended(t, s as u64) as i64),
        "hashname" => f1!(|t: &[u8]| hashfn::hash_bytes(name_str(t)) as i32),
        "hashnameextended" => f2!(|t: &[u8], s: i64| hashfn::hash_bytes_extended(name_str(t), s as u64) as i64),
        "hashbpchar" => f1!(|t: &[u8]| hashfn::hash_bytes(&t[..bpchartruelen(t)]) as i32),
        "hashbpcharextended" => f2!(|t: &[u8], s: i64| hashfn::hash_bytes_extended(&t[..bpchartruelen(t)], s as u64) as i64),
    }

    // btree support for byte-ordered types returns memcmp's value (on the
    // reference platform, the first differing bytes' difference), like
    // varstr_cmp/namecmp/byteacmp under the C collation.
    add! {
        "bttextcmp" => f2!(memcmp), "bttext_pattern_cmp" => f2!(memcmp), "byteacmp" => f2!(memcmp),
        "bpcharcmp" => f2!(|x: &[u8], y: &[u8]| memcmp(&x[..bpchartruelen(x)], &y[..bpchartruelen(y)])),
        "btbpchar_pattern_cmp" => f2!(|x: &[u8], y: &[u8]| memcmp(&x[..bpchartruelen(x)], &y[..bpchartruelen(y)])),
        // strncmp of NUL-padded names (index keys are cstrings: name_ops' opckeytype)
        // strncmp(x, y, NAMEDATALEN): stops at the first NUL; returns the
        // differing bytes' difference like macOS libc (an index key may be a
        // short cstring, a heap value is NUL-padded)
        "btnamecmp" => f2!(|x: &[u8], y: &[u8]| {
            let mut r = 0;
            // (longer than 64 bytes in memory in a non-UTF8 database, P1-350e)
            for i in 0..x.len().max(y.len()).max(64) {
                let (a, b) = (*x.get(i).unwrap_or(&0), *y.get(i).unwrap_or(&0));
                if a != b {
                    r = i32::from(a) - i32::from(b);
                    break;
                }
                if a == 0 {
                    break;
                }
            }
            r
        }),
        // GIN compare procs (support 1) of jsonb_ops and tsvector_ops
        "gin_compare_jsonb" => f2!(memcmp),
        "gin_cmp_tslexeme" => f2!(|x: &[u8], y: &[u8]| crate::tsearch::ts_compare_string(x, y, false)),
    }

    // geometric types: geo_ops.c (geo.rs); prosrc = Rust name. The
    // NULL-returning ones are also in TABLE_FULL.
    {
        use geo::*;
        macro_rules! geo {
            ($f:ident; $($n:ident)*) => { $( m.insert(stringify!($n), $f!($n)); )* };
        }
        geo!(f1; box_area box_width box_height box_center box_diagonal line_vertical line_horizontal
            path_area path_isclosed path_isopen path_npoints path_close path_open path_length
            lseg_length lseg_vertical lseg_horizontal lseg_center poly_npoints poly_center poly_box
            box_poly poly_path point_box path_poly circle_area circle_diameter circle_radius
            circle_center circle_box box_circle circle_to_poly poly_circle);
        geo!(f2; box_same box_overlap box_left box_overleft box_right box_overright box_below
            box_overbelow box_above box_overabove box_contained box_contain box_below_eq box_above_eq
            box_lt box_gt box_eq box_le box_ge box_distance box_intersect line_construct_pp
            line_intersect line_parallel line_perp line_eq line_distance line_interpt path_n_lt
            path_n_gt path_n_eq path_n_le path_n_ge path_inter path_distance point_left point_right
            point_above point_below point_vert point_horiz point_eq point_ne point_distance
            point_slope lseg_construct lseg_intersect lseg_parallel lseg_perp lseg_eq lseg_ne lseg_lt
            lseg_le lseg_gt lseg_ge lseg_distance lseg_interpt dist_pl dist_lp dist_ps dist_sp
            dist_ppath dist_pathp dist_pb dist_bp dist_sl dist_ls dist_sb dist_bs dist_cpoly
            dist_polyc dist_ppoly dist_polyp close_pl close_ps close_lseg close_pb close_ls close_sb
            on_pl on_ps on_pb box_contain_pt on_ppath on_sl on_sb inter_sl inter_sb inter_lb
            poly_left poly_overleft poly_right poly_overright poly_below poly_overbelow poly_above
            poly_overabove poly_same poly_overlap poly_contain poly_contained poly_contain_pt
            pt_contained_poly poly_distance construct_point point_add point_sub point_mul point_div
            points_box box_add box_sub box_mul box_div boxes_bound_box path_add path_add_pt
            path_sub_pt path_mul_pt path_div_pt circle_same circle_overlap circle_overleft
            circle_left circle_right circle_overright circle_contained circle_contain circle_below
            circle_above circle_overbelow circle_overabove circle_eq circle_ne circle_lt circle_gt
            circle_le circle_ge circle_add_pt circle_sub_pt circle_mul_pt circle_div_pt
            circle_distance circle_contain_pt pt_contained_circle dist_pc dist_cpoint cr_circle
            circle_poly);
        // typsend functions, also callable from SQL
        add! {
            "point_send" => f1!(|v: Point| point_send(&v)), "lseg_send" => f1!(|v: Lseg| lseg_send(&v)),
            "line_send" => f1!(|v: Line| line_send(&v)), "box_send" => f1!(|v: GeoBox| box_send(&v)),
            "path_send" => f1!(|v: Path| path_send(&v)), "poly_send" => f1!(|v: Polygon| poly_send(&v)),
            "circle_send" => f1!(|v: Circle| circle_send(&v)),
        }
    }

    // small scalar types: xid.c oid8.c xid8funcs.c pg_lsn.c cash.c uuid.c
    // mac.c mac8.c network.c varbit.c; `reg!` names are prosrc = Rust name.
    {
        use {cash::*, mac::*, network::*, pg_lsn::*, uuid::*, varbit::*, xid::*};
        macro_rules! reg {
            ($f:ident; $($n:ident)*) => { $( m.insert(stringify!($n), $f!($n)); )* };
        }
        type B<'a> = &'a [u8];
        fn ord(c: i32) -> Ordering {
            c.cmp(&0)
        }
        // xid, cid (equality only), xid8, oid8
        add! {
            "xideq" => f2!(|x: u32, y: u32| x == y), "xidneq" => f2!(|x: u32, y: u32| x != y),
            "cideq" => f2!(|x: u32, y: u32| x == y),
            "hashxid" => f1!(h32), "hashxidextended" => f2!(h32x),
            "hashcid" => f1!(h32), "hashcidextended" => f2!(h32x),
            "xid8toxid" => f1!(|x: u64| x as u32), "oidtooid8" => f1!(|x: u32| x as u64),
            "xid8_larger" => f2!(|x: u64, y: u64| x.max(y)), "xid8_smaller" => f2!(|x: u64, y: u64| x.min(y)),
            "oid8larger" => f2!(|x: u64, y: u64| x.max(y)), "oid8smaller" => f2!(|x: u64, y: u64| x.min(y)),
            "hashxid8" => f1!(|x: u64| h32(i8fold(x as i64))), "hashxid8extended" => f2!(|x: u64, s| h32x(i8fold(x as i64), s)),
            "hashoid8" => f1!(|x: u64| h32(i8fold(x as i64))), "hashoid8extended" => f2!(|x: u64, s| h32x(i8fold(x as i64), s)),
            "xidsend" => f1!(|x: u32| x.to_be_bytes().to_vec()), "cidsend" => f1!(|x: u32| x.to_be_bytes().to_vec()),
            "xid8send" => f1!(|x: u64| x.to_be_bytes().to_vec()), "oid8send" => f1!(|x: u64| x.to_be_bytes().to_vec()),
            "pg_snapshot_send" => f1!(pg_snapshot_send),
        }
        cmp!(u64, u64, |x: u64, y: u64| x.cmp(&y); "xid8eq" "xid8ne" "xid8lt" "xid8le" "xid8gt" "xid8ge" "xid8cmp");
        cmp!(u64, u64, |x: u64, y: u64| x.cmp(&y); "oid8eq" "oid8ne" "oid8lt" "oid8le" "oid8gt" "oid8ge" "btoid8cmp");
        reg!(f1; pg_snapshot_xmin pg_snapshot_xmax);
        reg!(f2; pg_visible_in_snapshot);
        // tid
        cmp!(B, B, tid::tidcmp; "tideq" "tidne" "tidlt" "tidle" "tidgt" "tidge" "bttidcmp");
        add! {
            "tidlarger" => f2!(|x: B, y: B| if tid::tidcmp(x, y).is_ge() { x.to_vec() } else { y.to_vec() }),
            "tidsmaller" => f2!(|x: B, y: B| if tid::tidcmp(x, y).is_le() { x.to_vec() } else { y.to_vec() }),
            "hashtid" => f1!(|x: B| hashfn::hash_bytes(x) as i32),
            "hashtidextended" => f2!(|x: B, s: i64| hashfn::hash_bytes_extended(x, s as u64) as i64),
            "tidsend" => f1!(tid::tidsend),
            "tid_block" => f1!(|x: B| tid::tid_parts(x).0 as i64),
            "tid_offset" => f1!(|x: B| tid::tid_parts(x).1 as i32),
        }
        // pg_lsn
        cmp!(u64, u64, |x: u64, y: u64| x.cmp(&y); "pg_lsn_eq" "pg_lsn_ne" "pg_lsn_lt" "pg_lsn_le" "pg_lsn_gt" "pg_lsn_ge" "pg_lsn_cmp");
        add! {
            "pg_lsn_larger" => f2!(|x: u64, y: u64| x.max(y)), "pg_lsn_smaller" => f2!(|x: u64, y: u64| x.min(y)),
            "pg_lsn_hash" => f1!(|x: u64| h32(i8fold(x as i64))), "pg_lsn_hash_extended" => f2!(|x: u64, s| h32x(i8fold(x as i64), s)),
            "pg_wal_lsn_diff" => f2!(pg_lsn_mi), "numeric_pg_lsn" => f1!(|n: B| numeric_pg_lsn(n)),
            "pg_lsn_send" => f1!(|x: u64| x.to_be_bytes().to_vec()),
        }
        reg!(f2; pg_lsn_mi pg_lsn_pli pg_lsn_mii);
        // money
        cmp!(i64, i64, |x: i64, y: i64| x.cmp(&y); "cash_eq" "cash_ne" "cash_lt" "cash_le" "cash_gt" "cash_ge" "cash_cmp");
        add! {
            "flt8_mul_cash" => f2!(|f, c| cash_mul_flt8(c, f)),
            "cash_mul_flt4" => f2!(|c, f: f32| cash_mul_flt8(c, f as f64)),
            "flt4_mul_cash" => f2!(|f: f32, c| cash_mul_flt8(c, f as f64)),
            "cash_div_flt4" => f2!(|c, f: f32| cash_div_flt8(c, f as f64)),
            "int8_mul_cash" => f2!(|i, c| cash_mul_int8(c, i)),
            "cash_mul_int4" => f2!(|c, i: i32| cash_mul_int8(c, i as i64)),
            "int4_mul_cash" => f2!(|i: i32, c| cash_mul_int8(c, i as i64)),
            "cash_div_int4" => f2!(|c, i: i32| cash_div_int8(c, i as i64)),
            "cash_mul_int2" => f2!(|c, i: i16| cash_mul_int8(c, i as i64)),
            "int2_mul_cash" => f2!(|i: i16, c| cash_mul_int8(c, i as i64)),
            "cash_div_int2" => f2!(|c, i: i16| cash_div_int8(c, i as i64)),
            "cashlarger" => f2!(|x: i64, y: i64| x.max(y)), "cashsmaller" => f2!(|x: i64, y: i64| x.min(y)),
            "cash_send" => f1!(int8send),
        }
        reg!(f1; cash_words);
        reg!(f2; cash_pl cash_mi cash_mul_flt8 cash_div_flt8 cash_mul_int8 cash_div_int8 cash_div_cash);
        // uuid
        cmp!(B, B, |x: &[u8], y: &[u8]| x.cmp(y); "uuid_eq" "uuid_ne" "uuid_lt" "uuid_le" "uuid_gt" "uuid_ge" "uuid_cmp");
        add! {
            // uuid_cmp: memcmp of a constant 16 bytes, which the compiler
            // inlines to -1/0/1 (cmp! above)
            "uuid_hash" => f1!(|u: B| hashfn::hash_bytes(u) as i32),
            "uuid_hash_extended" => f2!(|u: B, s: i64| hashfn::hash_bytes_extended(u, s as u64) as i64),
            "uuid_send" => f1!(|u: B| u.to_vec()), "uuid_bytea" => f1!(|u: B| u.to_vec()),
            "gen_random_uuid" => (|_: &[Datum]| gen_random_uuid().ret()) as Builtin,
        }
        reg!(f1; bytea_uuid uuid_extract_timestamp uuid_extract_version);
        // macaddr, macaddr8 (both compare bytewise)
        for (eq, ne, lt, le, gt, ge, bt) in [
            (
                "macaddr_eq",
                "macaddr_ne",
                "macaddr_lt",
                "macaddr_le",
                "macaddr_gt",
                "macaddr_ge",
                "macaddr_cmp",
            ),
            (
                "macaddr8_eq",
                "macaddr8_ne",
                "macaddr8_lt",
                "macaddr8_le",
                "macaddr8_gt",
                "macaddr8_ge",
                "macaddr8_cmp",
            ),
        ] {
            m.insert(eq, f2!(|x: B, y: B| x == y));
            m.insert(ne, f2!(|x: B, y: B| x != y));
            m.insert(lt, f2!(|x: B, y: B| x < y));
            m.insert(le, f2!(|x: B, y: B| x <= y));
            m.insert(gt, f2!(|x: B, y: B| x > y));
            m.insert(ge, f2!(|x: B, y: B| x >= y));
            m.insert(bt, f2!(|x: B, y: B| x.cmp(y)));
        }
        add! {
            "hashmacaddr" => f1!(|u: B| hashfn::hash_bytes(u) as i32),
            "hashmacaddrextended" => f2!(|u: B, s: i64| hashfn::hash_bytes_extended(u, s as u64) as i64),
            "hashmacaddr8" => f1!(|u: B| hashfn::hash_bytes(u) as i32),
            "hashmacaddr8extended" => f2!(|u: B, s: i64| hashfn::hash_bytes_extended(u, s as u64) as i64),
            "macaddr_not" => f1!(mac_not), "macaddr8_not" => f1!(mac_not),
            "macaddr_and" => f2!(mac_and), "macaddr8_and" => f2!(mac_and),
            "macaddr_or" => f2!(mac_or), "macaddr8_or" => f2!(mac_or),
            "macaddr_trunc" => f1!(mac_trunc), "macaddr8_trunc" => f1!(mac_trunc),
            "macaddr_send" => f1!(|u: B| u.to_vec()), "macaddr8_send" => f1!(|u: B| u.to_vec()),
        }
        reg!(f1; macaddr8_set7bit macaddrtomacaddr8 macaddr8tomacaddr);
        // inet, cidr
        cmp!(B, B, |x, y| ord(network_cmp(x, y)); "network_eq" "network_ne" "network_lt" "network_le" "network_gt" "network_ge" "network_cmp");
        add! {
            "network_cmp" => f2!(network_cmp),
            "network_larger" => f2!(|x: B, y: B| if network_cmp(x, y) > 0 { x.to_vec() } else { y.to_vec() }),
            "network_smaller" => f2!(|x: B, y: B| if network_cmp(x, y) < 0 { x.to_vec() } else { y.to_vec() }),
        }
        reg!(f1; hashinet inet_abbrev cidr_abbrev network_family network_network network_netmask
            network_masklen network_broadcast network_host network_show network_hostmask inet_to_cidr
            inetnot inet_send cidr_send);
        reg!(f2; hashinetextended network_sub network_subeq network_sup network_supeq network_overlap
            inet_set_masklen cidr_set_masklen inetand inetor inetpl inetmi_int8 inetmi inet_same_family
            inet_merge);
        // bit, varbit
        cmp!(B, B, |x, y| ord(bitcmp(x, y)); "biteq" "bitne" "bitlt" "bitle" "bitgt" "bitge" "bitcmp");
        add! {
            "bitcmp" => f2!(bitcmp), "bitlength" => f1!(bitlen),
            "bit_send" => f1!(varbit_send), "varbit_send" => f1!(varbit_send),
        }
        reg!(f1; bit_bit_count bitoctetlength bitnot bittoint4 bittoint8);
        reg!(f2; bitcat bitsubstr_no_len bit_and bit_or bitxor bitshiftleft bitshiftright bitfromint4
            bitfromint8 bitposition bitgetbit);
        reg!(f3; bit varbit bitsubstr bitoverlay_no_len bitsetbit);
        m.insert(
            "bitoverlay",
            (|a: &[Datum]| {
                bitoverlay(
                    a[0].as_bytes(),
                    a[1].as_bytes(),
                    a[2].as_i32(),
                    a[3].as_i32(),
                )
                .ret()
            }) as Builtin,
        );
    }

    // arrays (arrayfuncs.c), over the built-in element types
    {
        use array::*;
        add! {
            "array_eq" => (|a: &[Datum]| Ok(Datum::from_bool(array_eq(&a[0], &a[1])?))) as Builtin,
            "array_ne" => (|a: &[Datum]| Ok(Datum::from_bool(!array_eq(&a[0], &a[1])?))) as Builtin,
            "array_lt" => (|a: &[Datum]| Ok(Datum::from_bool(array_cmp(&a[0], &a[1])?.is_lt()))) as Builtin,
            "array_le" => (|a: &[Datum]| Ok(Datum::from_bool(array_cmp(&a[0], &a[1])?.is_le()))) as Builtin,
            "array_gt" => (|a: &[Datum]| Ok(Datum::from_bool(array_cmp(&a[0], &a[1])?.is_gt()))) as Builtin,
            "array_ge" => (|a: &[Datum]| Ok(Datum::from_bool(array_cmp(&a[0], &a[1])?.is_ge()))) as Builtin,
            "btarraycmp" => (|a: &[Datum]| Ok(Datum::from_i32(array_cmp(&a[0], &a[1])? as i32))) as Builtin,
            // nbtcompare.c btoidvectorcmp: the length first (pg_proc's index on proargtypes).
            "btoidvectorcmp" => (|a: &[Datum]| Ok(Datum::from_i32(oidvector_cmp(&a[0], &a[1])? as i32))) as Builtin,
            // oid.c oidvectoreq..oidvectorgt: oidvectorcmp (length first), hashoidvector (hash_any over the OIDs)
            "oidvectoreq" => (|a: &[Datum]| Ok(Datum::from_bool(oidvector_cmp(&a[0], &a[1])?.is_eq()))) as Builtin,
            "oidvectorne" => (|a: &[Datum]| Ok(Datum::from_bool(oidvector_cmp(&a[0], &a[1])?.is_ne()))) as Builtin,
            "oidvectorlt" => (|a: &[Datum]| Ok(Datum::from_bool(oidvector_cmp(&a[0], &a[1])?.is_lt()))) as Builtin,
            "oidvectorle" => (|a: &[Datum]| Ok(Datum::from_bool(oidvector_cmp(&a[0], &a[1])?.is_le()))) as Builtin,
            "oidvectorgt" => (|a: &[Datum]| Ok(Datum::from_bool(oidvector_cmp(&a[0], &a[1])?.is_gt()))) as Builtin,
            "oidvectorge" => (|a: &[Datum]| Ok(Datum::from_bool(oidvector_cmp(&a[0], &a[1])?.is_ge()))) as Builtin,
            "hashoidvector" => (|a: &[Datum]| Ok(Datum::from_i32(hashfn::hash_bytes(&oidvector_bytes(&a[0])?) as i32))) as Builtin,
            "hashoidvectorextended" => (|a: &[Datum]| Ok(Datum::from_i64(hashfn::hash_bytes_extended(&oidvector_bytes(&a[0])?, a[1].as_i64() as u64) as i64))) as Builtin,
            "array_larger" => (|a: &[Datum]| Ok(if array_cmp(&a[0], &a[1])?.is_gt() { a[0].clone() } else { a[1].clone() })) as Builtin,
            "array_smaller" => (|a: &[Datum]| Ok(if array_cmp(&a[0], &a[1])?.is_lt() { a[0].clone() } else { a[1].clone() })) as Builtin,
            "hash_array" => (|a: &[Datum]| Ok(Datum::from_i32(hash_array(&a[0])? as i32))) as Builtin,
            "arrayoverlap" => (|a: &[Datum]| Ok(Datum::from_bool(array_contain_compare(&a[0], &a[1], false)?))) as Builtin,
            "arraycontains" => (|a: &[Datum]| Ok(Datum::from_bool(array_contain_compare(&a[1], &a[0], true)?))) as Builtin,
            "arraycontained" => (|a: &[Datum]| Ok(Datum::from_bool(array_contain_compare(&a[0], &a[1], true)?))) as Builtin,
        }
    }
    m
});

/// oid.c oidvectorcmp: the length first, then the OIDs.
fn oidvector_cmp(a: &Datum, b: &Datum) -> Result<std::cmp::Ordering> {
    let len = |d: &Datum| array::cardinality(d.as_bytes());
    Ok(len(a)?.cmp(&len(b)?).then(array::array_cmp(a, b)?))
}

/// The OIDs of an oidvector as native-endian bytes (what hashoidvector hashes).
fn oidvector_bytes(d: &Datum) -> Result<Vec<u8>> {
    let ops = array::elem_ops(typoid::OID).unwrap();
    let x = array::Array::decode(d.as_bytes(), &ops.elem)?;
    Ok(x.items
        .iter()
        .flatten()
        .flat_map(|v| v.as_oid().to_le_bytes())
        .collect())
}

/// A built-in with full call semantics: arguments may be NULL (non-strict
/// functions like `overlaps`) and the result may be NULL
/// (`extract(hour from 'infinity'::timestamp)`). Strict functions here
/// return NULL for a NULL argument themselves.
pub type BuiltinFull = fn(&[Option<Datum>], &DateTimeConfig) -> Result<Option<Datum>>;

/// The full-semantics built-in for a `prosrc` name. These names are also in
/// [`builtin`]/[`builtin_cx`] (where a NULL result is an error); callers
/// that can handle NULLs should look here first.
pub fn builtin_full(prosrc: &str) -> Option<BuiltinFull> {
    TABLE_FULL.get(prosrc).copied()
}

static TABLE_FULL: LazyLock<HashMap<&'static str, BuiltinFull>> = LazyLock::new(|| {
    use datetime::date::*;
    use datetime::timestamp::*;
    let mut m: HashMap<&'static str, BuiltinFull> = HashMap::new();
    json::registry::full(&mut m);
    fn opt<T: Ret>(r: Result<Option<T>>) -> Result<Option<Datum>> {
        r?.map(Ret::ret).transpose()
    }
    // Strict, nullable result: `$f(args..., cfg) -> Result<Option<T>>`.
    macro_rules! s1 {
        ($f:expr) => {
            (|a: &[Option<Datum>], c: &DateTimeConfig| match &a[0] {
                Some(x) => opt(($f)(Arg::get(x), c)),
                None => Ok(None),
            }) as BuiltinFull
        };
    }
    macro_rules! s2 {
        ($f:expr) => {
            (|a: &[Option<Datum>], c: &DateTimeConfig| match (&a[0], &a[1]) {
                (Some(x), Some(y)) => opt(($f)(Arg::get(x), Arg::get(y), c)),
                _ => Ok(None),
            }) as BuiltinFull
        };
    }
    type C<'a> = &'a DateTimeConfig;
    m.insert("timestamp_part", s2!(|u, t, _: C| timestamp_part(u, t)));
    m.insert(
        "extract_timestamp",
        s2!(|u, t, _: C| extract_timestamp(u, t)),
    );
    m.insert("timestamptz_part", s2!(timestamptz_part));
    m.insert("extract_timestamptz", s2!(extract_timestamptz));
    m.insert("interval_part", s2!(|u, i, _: C| interval_part(u, i)));
    m.insert("extract_interval", s2!(|u, i, _: C| extract_interval(u, i)));
    m.insert("extract_date", s2!(|u, d, _: C| extract_date(u, d)));
    m.insert("timestamp_time", s1!(|t, _: C| timestamp_time(t)));
    // formatting.c: NULL for an empty picture or an infinite value
    m.insert(
        "timestamp_to_char",
        s2!(|t, f, c: C| formatting::timestamp_to_char(t, f, c)),
    );
    m.insert("timestamptz_to_char", s2!(formatting::timestamptz_to_char));
    m.insert(
        "interval_to_char",
        s2!(|i, f, c: C| formatting::interval_to_char(i, f, c)),
    );
    m.insert(
        "numeric_to_number",
        s2!(|v, f, c: C| formatting::numeric_to_number(v, f, &c.locale)),
    );
    // float.c aggregate finals over float8[] states: NULL for too few rows
    macro_rules! moment {
        ($($n:literal)*) => {$(
            m.insert($n, s1!(|t, _: C| float8_moment(t, $n)));
        )*};
    }
    moment!("float8_avg" "float8_var_pop" "float8_var_samp" "float8_stddev_pop" "float8_stddev_samp");
    macro_rules! regr {
        ($($n:literal)*) => {$(
            m.insert($n, s1!(|t, _: C| float8_regr_final(t, $n)));
        )*};
    }
    regr!("float8_regr_sxx" "float8_regr_syy" "float8_regr_sxy" "float8_regr_avgx"
        "float8_regr_avgy" "float8_covar_pop" "float8_covar_samp" "float8_corr"
        "float8_regr_r2" "float8_regr_slope" "float8_regr_intercept");
    m.insert("timestamptz_time", s1!(timestamptz_time));
    m.insert("timestamptz_timetz", s1!(timestamptz_timetz));
    // geo_ops.c: NULL for no intersection / closest point, open paths
    {
        use geo::*;
        fn ok<T>(v: Option<T>) -> Result<Option<T>> {
            Ok(v)
        }
        m.insert("path_area", s1!(|p, _: C| path_area(p)));
        m.insert("box_intersect", s2!(|a, b, _: C| ok(box_intersect(a, b))));
        m.insert("path_add", s2!(|a, b, _: C| ok(path_add(a, b))));
        macro_rules! geo_full {
            ($($n:ident)*) => { $( m.insert(stringify!($n), s2!(|a, b, _: C| $n(a, b))); )* };
        }
        geo_full!(line_interpt lseg_interpt path_distance close_pl close_ps close_lseg close_pb close_ls close_sb);
    }
    // uuid.c: NULL for non-RFC-9562 UUIDs / versions without a timestamp
    m.insert(
        "uuid_extract_timestamp",
        s1!(|u: &[u8], _: C| Ok(uuid::uuid_extract_timestamp(u))),
    );
    m.insert(
        "uuid_extract_version",
        s1!(|u: &[u8], _: C| Ok(uuid::uuid_extract_version(u))),
    );
    // regexp.c `similar_escape`: the pre-v13 SIMILAR TO expansion, non-strict
    // (a NULL escape means the default `\`).
    m.insert("similar_escape", |a, _| match &a[0] {
        None => Ok(None),
        Some(p) => similar_escape(p.as_bytes(), a[1].as_ref().map(Datum::as_bytes))
            .map(|r| Some(Datum::from_bytes(r))),
    });
    // regexp.c: substring(x from pat) and regexp_substr return NULL for
    // "no match".
    m.insert(
        "textregexsubstr",
        s2!(|s, p, _: C| regexp::textregexsubstr(&mut regexp::RegexCache::new(), s, p)),
    );
    fn substr_full(a: &[Option<Datum>], _: &DateTimeConfig) -> Result<Option<Datum>> {
        let a: Option<Vec<Datum>> = a.iter().cloned().collect();
        match a {
            Some(a) => opt(regexp_substr_datums(&a)),
            None => Ok(None),
        }
    }
    for name in [
        "regexp_substr",
        "regexp_substr_no_start",
        "regexp_substr_no_n",
        "regexp_substr_no_flags",
        "regexp_substr_no_subexpr",
    ] {
        m.insert(name, substr_full);
    }
    fn match_full(a: &[Option<Datum>], _: &DateTimeConfig) -> Result<Option<Datum>> {
        let a: Option<Vec<Datum>> = a.iter().cloned().collect();
        match a {
            Some(a) => regexp_match_datums(&a),
            None => Ok(None),
        }
    }
    m.insert("regexp_match", match_full);
    m.insert("regexp_match_no_flags", match_full);
    // OVERLAPS is non-strict.
    fn ov<T: Copy>(
        a: &[Option<Datum>],
        get: fn(&Datum) -> T,
        lt: fn(T, T) -> bool,
    ) -> Option<Datum> {
        let v = |i: usize| a[i].as_ref().map(get);
        overlaps_opt(v(0), v(1), v(2), v(3), lt).map(Datum::from_bool)
    }
    m.insert("overlaps_timestamp", |a, _| {
        Ok(ov(a, Datum::as_i64, |x, y| x < y))
    });
    m.insert("overlaps_time", |a, _| {
        Ok(ov(a, Datum::as_i64, |x, y| x < y))
    });
    m.insert("overlaps_timetz", |a, _| {
        Ok(ov(
            a,
            |d| datetime::TimeTz::from_bytes(d.as_bytes()),
            |x, y| timetz_cmp(x, y).is_lt(),
        ))
    });
    m
});

/// Optional text argument `i` (`PG_GETARG_TEXT_PP_IF_EXISTS`).
fn re_text(a: &[Datum], i: usize) -> Option<&[u8]> {
    a.get(i).map(Datum::as_bytes)
}

/// Optional int4 argument `i` (present when `PG_NARGS() > i`).
fn re_int(a: &[Datum], i: usize) -> Option<i32> {
    a.get(i).map(Datum::as_i32)
}

/// `regexp_match(s, p [, flags])` as a text[] datum, NULL for no match.
fn regexp_match_datums(a: &[Datum]) -> Result<Option<Datum>> {
    let m = regexp::regexp_match(
        &mut regexp::RegexCache::new(),
        a[0].as_bytes(),
        a[1].as_bytes(),
        re_text(a, 2),
    )?;
    m.map(regexp::text_array).transpose()
}

/// `regexp_substr` with however many arguments it was called with.
fn regexp_substr_datums(a: &[Datum]) -> Result<Option<Vec<u8>>> {
    regexp::regexp_substr(
        &mut regexp::RegexCache::new(),
        a[0].as_bytes(),
        a[1].as_bytes(),
        re_int(a, 2),
        re_int(a, 3),
        re_text(a, 4),
        re_int(a, 5),
    )
}

/// The regexp.c functions by `prosrc`, run against the caller's
/// per-session [`regexp::RegexCache`]. `a` holds only non-NULL arguments
/// (all of them are strict); `None` if `name` isn't one of these.
pub fn regexp_call(
    name: &str,
    c: &mut regexp::RegexCache,
    a: &[Datum],
) -> Option<Result<Option<Datum>>> {
    use regexp::*;
    let (s, p) = (
        a.first().map(Datum::as_bytes),
        a.get(1).map(Datum::as_bytes),
    );
    let (s, p) = (s.unwrap_or(b""), p.unwrap_or(b""));
    let r: Result<Option<Datum>> = match name {
        "textregexeq" => textregexeq(c, s, p).map(|b| Some(Datum::from_bool(b))),
        "textregexne" => textregexeq(c, s, p).map(|b| Some(Datum::from_bool(!b))),
        "texticregexeq" => texticregexeq(c, s, p).map(|b| Some(Datum::from_bool(b))),
        "texticregexne" => texticregexeq(c, s, p).map(|b| Some(Datum::from_bool(!b))),
        "nameregexeq" => textregexeq(c, name_str(s), p).map(|b| Some(Datum::from_bool(b))),
        "nameregexne" => textregexeq(c, name_str(s), p).map(|b| Some(Datum::from_bool(!b))),
        "nameicregexeq" => texticregexeq(c, name_str(s), p).map(|b| Some(Datum::from_bool(b))),
        "nameicregexne" => texticregexeq(c, name_str(s), p).map(|b| Some(Datum::from_bool(!b))),
        "textregexsubstr" => textregexsubstr(c, s, p).map(|r| r.map(Datum::from_bytes)),
        "textregexreplace_noopt" => {
            textregexreplace_noopt(c, s, p, a[2].as_bytes()).map(|r| Some(Datum::from_bytes(r)))
        }
        "textregexreplace" => textregexreplace(c, s, p, a[2].as_bytes(), a[3].as_bytes())
            .map(|r| Some(Datum::from_bytes(r))),
        "textregexreplace_extended"
        | "textregexreplace_extended_no_flags"
        | "textregexreplace_extended_no_n" => textregexreplace_extended(
            c,
            s,
            p,
            a[2].as_bytes(),
            a[3].as_i32(),
            a.get(4).map(Datum::as_i32),
            re_text(a, 5),
        )
        .map(|r| Some(Datum::from_bytes(r))),
        "regexp_count" | "regexp_count_no_start" | "regexp_count_no_flags" => {
            regexp_count(c, s, p, re_int(a, 2), re_text(a, 3)).map(|n| Some(Datum::from_i32(n)))
        }
        "regexp_instr"
        | "regexp_instr_no_start"
        | "regexp_instr_no_n"
        | "regexp_instr_no_endoption"
        | "regexp_instr_no_flags"
        | "regexp_instr_no_subexpr" => regexp_instr(
            c,
            s,
            p,
            re_int(a, 2),
            re_int(a, 3),
            re_int(a, 4),
            re_text(a, 5),
            re_int(a, 6),
        )
        .map(|n| Some(Datum::from_i32(n))),
        "regexp_like" | "regexp_like_no_flags" => {
            regexp_like(c, s, p, re_text(a, 2)).map(|b| Some(Datum::from_bool(b)))
        }
        "regexp_substr"
        | "regexp_substr_no_start"
        | "regexp_substr_no_n"
        | "regexp_substr_no_flags"
        | "regexp_substr_no_subexpr" => regexp_substr(
            c,
            s,
            p,
            re_int(a, 2),
            re_int(a, 3),
            re_text(a, 4),
            re_int(a, 5),
        )
        .map(|r| r.map(Datum::from_bytes)),
        "regexp_match" | "regexp_match_no_flags" => {
            regexp_match(c, s, p, re_text(a, 2)).and_then(|m| m.map(text_array).transpose())
        }
        "regexp_split_to_array" | "regexp_split_to_array_no_flags" => {
            regexp_split(c, s, p, re_text(a, 2), "regexp_split_to_array()")
                .and_then(|v| text_array(v.into_iter().map(Some).collect()))
                .map(Some)
        }
        _ => return None,
    };
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_and_call() {
        let pl = builtin("int4pl").unwrap();
        assert_eq!(
            pl(&[Datum::from_i32(2), Datum::from_i32(3)]).unwrap(),
            Datum::from_i32(5)
        );
        let e = pl(&[Datum::from_i32(i32::MAX), Datum::from_i32(1)]).unwrap_err();
        assert_eq!(e.message.render(), "integer out of range");
        let lt = builtin("int24lt").unwrap();
        assert_eq!(
            lt(&[Datum::from_i16(-1), Datum::from_i32(0)]).unwrap(),
            Datum::from_bool(true)
        );
        let cmp = builtin("btfloat8cmp").unwrap();
        assert_eq!(
            cmp(&[Datum::from_f64(f64::NAN), Datum::from_f64(1.0)]).unwrap(),
            Datum::from_i32(1)
        );
        let cat = builtin("textcat").unwrap();
        assert_eq!(
            cat(&[Datum::from_bytes(&b"ab"[..]), Datum::from_bytes(&b"cd"[..])])
                .unwrap()
                .as_bytes(),
            b"abcd"
        );
        let bp = builtin("bpchar").unwrap();
        let r = bp(&[
            Datum::from_bytes(&b"ab"[..]),
            Datum::from_i32(8),
            Datum::from_bool(false),
        ])
        .unwrap();
        assert_eq!(r.as_bytes(), b"ab  ");
        assert!(builtin("no_such_fn").is_none());
    }
}
