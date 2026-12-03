//! `smallint`, `integer`, `bigint`, `oid`; matches
//! src/backend/utils/adt/{int.c,int8.c,oid.c,numutils.c}.

use crate::{Oid, PgError, Result, getarray, is_space};
use errors::{error, sqlstate};

fn invalid(typname: &str, s: &str) -> PgError {
    error!(
        sqlstate::INVALID_TEXT_REPRESENTATION,
        "invalid input syntax for type %s: \"%s\"", typname, s
    )
}

fn out_of_range(typname: &str, s: &str) -> PgError {
    error!(
        sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
        "value \"%s\" is out of range for type %s", s, typname
    )
}

/// `pg_strtoint{16,32,64}_safe`: optional whitespace, sign, `0x`/`0o`/`0b`
/// prefix, digits with single `_` separators between them. `min_abs` is the
/// magnitude of the type's minimum (2^(bits-1)).
fn strtoint(s: &str, min_abs: u64, typname: &str) -> Result<i64> {
    let b = s.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let mut i = 0;
    while is_space(at(i)) {
        i += 1;
    }
    let neg = at(i) == b'-';
    if matches!(at(i), b'-' | b'+') {
        i += 1;
    }
    let base: u64 = match (at(i), at(i + 1)) {
        (b'0', b'x' | b'X') => 16,
        (b'0', b'o' | b'O') => 8,
        (b'0', b'b' | b'B') => 2,
        _ => 10,
    };
    if base != 10 {
        i += 2;
    }
    let digit = |c: u8| (c as char).to_digit(base as u32).map(u64::from);
    let first = i;
    let mut tmp: u64 = 0;
    loop {
        let c = at(i);
        if let Some(d) = digit(c) {
            if tmp > min_abs / base {
                return Err(out_of_range(typname, s));
            }
            tmp = tmp * base + d;
            i += 1;
        } else if c == b'_' {
            // Only between digits (though "0x_1" is allowed, as upstream).
            if base == 10 && i == first {
                return Err(invalid(typname, s));
            }
            i += 1;
            if digit(at(i)).is_none() {
                return Err(invalid(typname, s));
            }
        } else {
            break;
        }
    }
    if i == first {
        return Err(invalid(typname, s));
    }
    while is_space(at(i)) {
        i += 1;
    }
    if i != b.len() {
        return Err(invalid(typname, s));
    }
    if neg {
        if tmp > min_abs {
            return Err(out_of_range(typname, s));
        }
        Ok((tmp as i64).wrapping_neg())
    } else if tmp >= min_abs {
        Err(out_of_range(typname, s))
    } else {
        Ok(tmp as i64)
    }
}

pub fn int2in(s: &str) -> Result<i16> {
    strtoint(s, 1 << 15, "smallint").map(|v| v as i16)
}
pub fn int4in(s: &str) -> Result<i32> {
    strtoint(s, 1 << 31, "integer").map(|v| v as i32)
}
pub fn int8in(s: &str) -> Result<i64> {
    strtoint(s, 1 << 63, "bigint")
}

pub fn oidin(s: &str) -> Result<Oid> {
    uint32in_subr(s, "oid")
}

/// `uint32in_subr` (strtoul with base 0, then the minus-sign compatibility
/// rule: "-1" is 4294967295).
pub fn uint32in_subr(s: &str, typname: &str) -> Result<u32> {
    uint32in_scan(s, typname, true).map(|(v, _)| v)
}

/// `uint32in_subr` with `endloc`: parses a leading number and returns it with
/// the byte offset where it ended (no trailing-garbage check).
pub fn uint32in_prefix(s: &str, typname: &str) -> Result<(u32, usize)> {
    uint32in_scan(s, typname, false)
}

fn uint32in_scan(s: &str, typname: &str, whole: bool) -> Result<(u32, usize)> {
    let (cvt, end) = uint64in_scan(s, typname, whole)?;
    let result = cvt as u32;
    if cvt != result as u64 && cvt != result as i32 as i64 as u64 {
        return Err(out_of_range(typname, s));
    }
    Ok((result, end))
}

/// `uint64in_subr`: strtoull with base 0 (a minus sign negates modulo
/// 2^64), then only whitespace.
pub fn uint64in_subr(s: &str, typname: &str) -> Result<u64> {
    uint64in_scan(s, typname, true).map(|(v, _)| v)
}

fn uint64in_scan(s: &str, typname: &str, whole: bool) -> Result<(u64, usize)> {
    let b = s.as_bytes();
    let at = |i: usize| b.get(i).copied().unwrap_or(0);
    let mut i = 0;
    while is_space(at(i)) {
        i += 1;
    }
    let neg = at(i) == b'-';
    if matches!(at(i), b'-' | b'+') {
        i += 1;
    }
    let base = if at(i) == b'0' && matches!(at(i + 1), b'x' | b'X') && at(i + 2).is_ascii_hexdigit()
    {
        i += 2;
        16
    } else if at(i) == b'0' {
        8
    } else {
        10
    };
    let first = i;
    let mut cvt: u64 = 0;
    let mut erange = false;
    while let Some(d) = (at(i) as char).to_digit(base) {
        match cvt
            .checked_mul(base as u64)
            .and_then(|v| v.checked_add(d as u64))
        {
            Some(v) => cvt = v,
            None => erange = true,
        }
        i += 1;
    }
    if i == first {
        return Err(invalid(typname, s));
    }
    if erange {
        return Err(out_of_range(typname, s));
    }
    let end = i;
    if whole {
        while is_space(at(i)) {
            i += 1;
        }
        if i != b.len() {
            return Err(invalid(typname, s));
        }
    }
    if neg {
        cvt = cvt.wrapping_neg();
    }
    Ok((cvt, end))
}

pub fn int2out(v: i16) -> String {
    v.to_string()
}
pub fn int4out(v: i32) -> String {
    v.to_string()
}
pub fn int8out(v: i64) -> String {
    v.to_string()
}
pub fn oidout(v: Oid) -> String {
    v.to_string()
}

pub fn int2recv(buf: &mut &[u8]) -> Result<i16> {
    getarray(buf).map(i16::from_be_bytes)
}
pub fn int4recv(buf: &mut &[u8]) -> Result<i32> {
    getarray(buf).map(i32::from_be_bytes)
}
pub fn int8recv(buf: &mut &[u8]) -> Result<i64> {
    getarray(buf).map(i64::from_be_bytes)
}
pub fn oidrecv(buf: &mut &[u8]) -> Result<Oid> {
    getarray(buf).map(u32::from_be_bytes)
}

pub fn int2send(v: i16) -> Vec<u8> {
    v.to_be_bytes().into()
}
pub fn int4send(v: i32) -> Vec<u8> {
    v.to_be_bytes().into()
}
pub fn int8send(v: i64) -> Vec<u8> {
    v.to_be_bytes().into()
}
pub fn oidsend(v: Oid) -> Vec<u8> {
    v.to_be_bytes().into()
}

pub(crate) fn division_by_zero() -> PgError {
    error!(sqlstate::DIVISION_BY_ZERO, "division by zero")
}

/// Arithmetic for one integer type. `$wide` is the C promotion type for
/// shifts (int2 shifts as int).
macro_rules! int_ops {
    ($t:ty, $wide:ty, $oor:literal;
     $um:ident $pl:ident $mi:ident $mul:ident $div:ident $md:ident $abs:ident $shl:ident $shr:ident) => {
        pub fn $um(a: $t) -> Result<$t> {
            a.checked_neg()
                .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, $oor))
        }
        pub fn $pl(a: $t, b: $t) -> Result<$t> {
            a.checked_add(b)
                .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, $oor))
        }
        pub fn $mi(a: $t, b: $t) -> Result<$t> {
            a.checked_sub(b)
                .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, $oor))
        }
        pub fn $mul(a: $t, b: $t) -> Result<$t> {
            a.checked_mul(b)
                .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, $oor))
        }
        pub fn $div(a: $t, b: $t) -> Result<$t> {
            if b == 0 {
                return Err(division_by_zero());
            }
            a.checked_div(b)
                .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, $oor))
        }
        pub fn $md(a: $t, b: $t) -> Result<$t> {
            if b == 0 {
                return Err(division_by_zero());
            }
            // MIN % -1 is 0, not an overflow.
            Ok(a.checked_rem(b).unwrap_or(0))
        }
        pub fn $abs(a: $t) -> Result<$t> {
            a.checked_abs()
                .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, $oor))
        }
        /// Shift count is masked like the C shift on x86/ARM.
        pub fn $shl(a: $t, b: i32) -> $t {
            (a as $wide).wrapping_shl(b as u32) as $t
        }
        pub fn $shr(a: $t, b: i32) -> $t {
            (a as $wide).wrapping_shr(b as u32) as $t
        }
    };
}

int_ops!(i16, i32, "smallint out of range"; int2um int2pl int2mi int2mul int2div int2mod int2abs int2shl int2shr);
int_ops!(i32, i32, "integer out of range"; int4um int4pl int4mi int4mul int4div int4mod int4abs int4shl int4shr);
int_ops!(i64, i64, "bigint out of range"; int8um int8pl int8mi int8mul int8div int8mod int8abs int8shl int8shr);

/// Mixed-width arithmetic (`int24pl` etc.): widen, then use the result
/// type's operator, as upstream does.
macro_rules! cross_ops {
    ($a:ty, $b:ty => $w:ty; $pl:ident $mi:ident $mul:ident $div:ident = $wpl:ident $wmi:ident $wmul:ident $wdiv:ident) => {
        pub fn $pl(a: $a, b: $b) -> Result<$w> {
            $wpl(a as $w, b as $w)
        }
        pub fn $mi(a: $a, b: $b) -> Result<$w> {
            $wmi(a as $w, b as $w)
        }
        pub fn $mul(a: $a, b: $b) -> Result<$w> {
            $wmul(a as $w, b as $w)
        }
        pub fn $div(a: $a, b: $b) -> Result<$w> {
            $wdiv(a as $w, b as $w)
        }
    };
}

cross_ops!(i16, i32 => i32; int24pl int24mi int24mul int24div = int4pl int4mi int4mul int4div);
cross_ops!(i32, i16 => i32; int42pl int42mi int42mul int42div = int4pl int4mi int4mul int4div);
cross_ops!(i16, i64 => i64; int28pl int28mi int28mul int28div = int8pl int8mi int8mul int8div);
cross_ops!(i64, i16 => i64; int82pl int82mi int82mul int82div = int8pl int8mi int8mul int8div);
cross_ops!(i32, i64 => i64; int48pl int48mi int48mul int48div = int8pl int8mi int8mul int8div);
cross_ops!(i64, i32 => i64; int84pl int84mi int84mul int84div = int8pl int8mi int8mul int8div);

fn gcd_u64(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

pub fn int4gcd(a: i32, b: i32) -> Result<i32> {
    i32::try_from(gcd_u64(a.unsigned_abs() as u64, b.unsigned_abs() as u64))
        .map_err(|_| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))
}

pub fn int8gcd(a: i64, b: i64) -> Result<i64> {
    i64::try_from(gcd_u64(a.unsigned_abs(), b.unsigned_abs()))
        .map_err(|_| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
}

pub fn int4lcm(a: i32, b: i32) -> Result<i32> {
    if a == 0 || b == 0 {
        return Ok(0);
    }
    let g = int4gcd(a, b)? as i128;
    i32::try_from((a as i128 / g * b as i128).abs())
        .map_err(|_| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))
}

pub fn int8lcm(a: i64, b: i64) -> Result<i64> {
    if a == 0 || b == 0 {
        return Ok(0);
    }
    let g = int8gcd(a, b)? as i128;
    i64::try_from((a as i128 / g * b as i128).abs())
        .map_err(|_| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
}

// Narrowing casts.

pub fn i4toi2(v: i32) -> Result<i16> {
    i16::try_from(v).map_err(|_| {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "smallint out of range"
        )
    })
}
pub fn int82(v: i64) -> Result<i16> {
    i16::try_from(v).map_err(|_| {
        error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "smallint out of range"
        )
    })
}
pub fn int84(v: i64) -> Result<i32> {
    i32::try_from(v)
        .map_err(|_| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))
}
pub fn i8tooid(v: i64) -> Result<Oid> {
    Oid::try_from(v).map_err(|_| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "OID out of range"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(r: Result<impl std::fmt::Debug>) -> String {
        r.unwrap_err().message.render()
    }

    #[test]
    fn strtoint_forms() {
        assert_eq!(int4in(" 0x7FFF_FFFF ").unwrap(), i32::MAX);
        assert_eq!(int4in("-0x80000000").unwrap(), i32::MIN);
        assert_eq!(int4in("0o17").unwrap(), 15);
        assert_eq!(int4in("0b101").unwrap(), 5);
        assert_eq!(int4in("+1_000_000").unwrap(), 1_000_000);
        assert_eq!(int2in("0x_1").unwrap(), 1);
        assert_eq!(int8in("-9223372036854775808").unwrap(), i64::MIN);
        assert_eq!(
            msg(int4in("_100")),
            "invalid input syntax for type integer: \"_100\""
        );
        assert_eq!(
            msg(int4in("100_")),
            "invalid input syntax for type integer: \"100_\""
        );
        assert_eq!(
            msg(int4in("1__0")),
            "invalid input syntax for type integer: \"1__0\""
        );
        assert_eq!(
            msg(int4in("0x")),
            "invalid input syntax for type integer: \"0x\""
        );
        assert_eq!(
            msg(int2in("32768")),
            "value \"32768\" is out of range for type smallint"
        );
        assert_eq!(
            msg(int2in("99999abc")),
            "value \"99999abc\" is out of range for type smallint"
        );
        assert_eq!(int4in("\x0b5\x0b").unwrap(), 5);
    }

    #[test]
    fn oid_input() {
        assert_eq!(oidin("1234").unwrap(), 1234);
        assert_eq!(oidin(" 4294967295 ").unwrap(), u32::MAX);
        assert_eq!(oidin("-1").unwrap(), u32::MAX);
        assert_eq!(oidin("010").unwrap(), 8);
        assert_eq!(oidin("0x10").unwrap(), 16);
        assert_eq!(
            msg(oidin("4294967296")),
            "value \"4294967296\" is out of range for type oid"
        );
        assert_eq!(oidin("-1040").unwrap(), 4294966256);
        assert_eq!(
            msg(oidin("-4294967295")),
            "value \"-4294967295\" is out of range for type oid"
        );
        assert_eq!(msg(oidin("")), "invalid input syntax for type oid: \"\"");
        assert_eq!(
            msg(oidin("5    d")),
            "invalid input syntax for type oid: \"5    d\""
        );
        assert_eq!(
            msg(oidin("99999999999999999999")),
            "value \"99999999999999999999\" is out of range for type oid"
        );
    }

    #[test]
    fn arithmetic() {
        assert_eq!(msg(int2mul(-32768, -1)), "smallint out of range");
        assert_eq!(msg(int4div(i32::MIN, -1)), "integer out of range");
        assert_eq!(int4mod(i32::MIN, -1).unwrap(), 0);
        assert_eq!(msg(int8div(1, 0)), "division by zero");
        assert_eq!(int4div(-7, 2).unwrap(), -3);
        assert_eq!(int4mod(-7, 2).unwrap(), -1);
        assert_eq!(msg(int24pl(1, i32::MAX)), "integer out of range");
        assert_eq!(msg(int48mul(i32::MAX, i64::MAX)), "bigint out of range");
        assert_eq!(int2shl(1, 16), 0);
        assert_eq!(int4shl(1, 33), 2);
        assert_eq!(int8shr(-8, 1), -4);
        assert_eq!(msg(int8abs(i64::MIN)), "bigint out of range");
    }

    #[test]
    fn gcd_lcm() {
        // Cases from int4.sql / int8.sql.
        assert_eq!(int4gcd(61866666, 6410818).unwrap(), 1466);
        assert_eq!(int4gcd(i32::MIN, -1).unwrap(), 1);
        assert_eq!(int4gcd(0, 0).unwrap(), 0);
        assert_eq!(msg(int4gcd(i32::MIN, 0)), "integer out of range");
        assert_eq!(msg(int4gcd(i32::MIN, i32::MIN)), "integer out of range");
        assert_eq!(int4lcm(330, 462).unwrap(), 2310);
        assert_eq!(int4lcm(-330, 462).unwrap(), 2310);
        assert_eq!(msg(int4lcm(i32::MIN, 1)), "integer out of range");
        assert_eq!(msg(int4lcm(i32::MAX, i32::MAX - 1)), "integer out of range");
        assert_eq!(msg(int8gcd(i64::MIN, 0)), "bigint out of range");
        assert_eq!(int8lcm(i64::MAX, 1).unwrap(), i64::MAX);
    }
}
