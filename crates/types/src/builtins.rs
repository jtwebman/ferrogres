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
    TABLE.get(prosrc).copied()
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
impl Ret for Vec<u8> {
    fn ret(self) -> Result<Datum> {
        Ok(Datum::from_bytes(self))
    }
}
impl Ret for &[u8] {
    fn ret(self) -> Result<Datum> {
        Ok(Datum::from_bytes(self))
    }
}
/// btree comparison support: -1, 0, 1.
impl Ret for Ordering {
    fn ret(self) -> Result<Datum> {
        Ok(Datum::from_i32(self as i32))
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

static TABLE: LazyLock<HashMap<&'static str, Builtin>> = LazyLock::new(|| {
    let mut m: HashMap<&'static str, Builtin> = HashMap::new();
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
    }

    // strings
    cmp!(&[u8], &[u8], text_cmp; "texteq" "textne" "text_lt" "text_le" "text_gt" "text_ge" "bttextcmp");
    cmp!(&[u8], &[u8], bpchar_cmp; "bpchareq" "bpcharne" "bpcharlt" "bpcharle" "bpchargt" "bpcharge" "bpcharcmp");
    cmp!(&[u8], &[u8], name_cmp; "nameeq" "namene" "namelt" "namele" "namegt" "namege" "btnamecmp");
    cmp!(&[u8], &[u8], |x, y| name_str(x).cmp(y);
        "nameeqtext" "namenetext" "namelttext" "nameletext" "namegttext" "namegetext" "btnametextcmp");
    cmp!(&[u8], &[u8], |x: &[u8], y| x.cmp(name_str(y));
        "texteqname" "textnename" "textltname" "textlename" "textgtname" "textgename" "bttextnamecmp");
    cmp!(u8, u8, |x: u8, y: u8| x.cmp(&y); "chareq" "charne" "charlt" "charle" "chargt" "charge" "btcharcmp");
    add! {
        "textcat" => f2!(textcat), "textlen" => f1!(textlen), "textoctetlen" => f1!(textoctetlen),
        "text_larger" => f2!(text_larger), "text_smaller" => f2!(text_smaller),
        "bpchar" => f3!(bpchar), "varchar" => f3!(varchar),
        "bpcharlen" => f1!(bpcharlen), "bpcharoctetlen" => f1!(textoctetlen),
        "bpchar_larger" => f2!(|x, y| if bpchar_cmp(x, y) != Ordering::Less { x } else { y }),
        "bpchar_smaller" => f2!(|x, y| if bpchar_cmp(x, y) != Ordering::Greater { x } else { y }),
        "rtrim1" => f1!(rtrim1),
        "text_name" => f1!(text_name), "name_text" => f1!(name_text),
        "bpchar_name" => f1!(bpchar_name), "name_bpchar" => f1!(name_text),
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
        "numeric_add" => f2!(numeric_add), "numeric_sub" => f2!(numeric_sub),
        "numeric_mul" => f2!(numeric_mul), "numeric_div" => f2!(numeric_div),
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
    m
});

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
