//! `bit(n)` and `bit varying(n)`; matches src/backend/utils/adt/varbit.c.
//!
//! A datum is the varlena body: `bit_len: i32` (native little-endian) then
//! `ceil(bit_len / 8)` bytes, most significant bit first, pad bits zero.
//! The typmod is the declared length (no header offset), -1 if none.

use crate::{Result, getarray, getbytes};
use errors::{error, sqlstate};

/// `VARBITMAXLEN`.
pub const VARBITMAXLEN: i32 = i32::MAX - 7;

pub fn bitlen(v: &[u8]) -> i32 {
    i32::from_le_bytes(v[..4].try_into().unwrap())
}
fn bits(v: &[u8]) -> &[u8] {
    &v[4..]
}
fn nbytes(bitlen: i32) -> usize {
    (bitlen as usize).div_ceil(8)
}
/// A datum of `bitlen` bits from `data` (cut or zero-extended to size),
/// with the pad bits cleared (`VARBIT_PAD`).
fn make(bitlen: i32, data: &[u8]) -> Vec<u8> {
    let n = nbytes(bitlen);
    let mut v = bitlen.to_le_bytes().to_vec();
    v.extend_from_slice(&data[..n.min(data.len())]);
    v.resize(4 + n, 0);
    let pad = n * 8 - bitlen as usize;
    if pad > 0 {
        v[3 + n] &= 0xff << pad;
    }
    v
}

fn length_mismatch(len: i32, typmod: i32) -> errors::PgError {
    error!(
        sqlstate::STRING_DATA_LENGTH_MISMATCH,
        "bit string length %d does not match type bit(%d)", len, typmod
    )
}
fn too_long(typmod: i32) -> errors::PgError {
    error!(
        sqlstate::STRING_DATA_RIGHT_TRUNCATION,
        "bit string too long for type bit varying(%d)", typmod
    )
}

/// The bits of `bit_in`/`varbit_in` input: `B`/`X` prefix or plain binary.
/// `check` sees the length (from the byte count) before the digits are
/// validated, as upstream.
fn parse(s: &str, check: impl Fn(i32) -> Result<()>) -> Result<(i32, Vec<u8>)> {
    let (hex, sp) = match s.as_bytes().first() {
        Some(b'b' | b'B') => (false, &s[1..]),
        Some(b'x' | b'X') => (true, &s[1..]),
        _ => (false, s),
    };
    let bitlen = if hex {
        if sp.len() > (VARBITMAXLEN / 4) as usize {
            return Err(error!(
                sqlstate::PROGRAM_LIMIT_EXCEEDED,
                "bit string length exceeds the maximum allowed (%d)", VARBITMAXLEN
            ));
        }
        sp.len() * 4
    } else {
        sp.len()
    };
    check(bitlen as i32)?;
    let mut r = vec![0u8; bitlen.div_ceil(8)];
    // every char before the first bad one is ASCII: bit i is at byte i
    for (i, c) in sp.char_indices() {
        let bad = |what: &'static str| {
            let pos = i;
            let ch = &sp[pos..pos + c.len_utf8()];
            if what == "bin" {
                error!(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "\"%.*s\" is not a valid binary digit",
                    ch.len(),
                    ch
                )
            } else {
                error!(
                    sqlstate::INVALID_TEXT_REPRESENTATION,
                    "\"%.*s\" is not a valid hexadecimal digit",
                    ch.len(),
                    ch
                )
            }
        };
        if hex {
            let x = c
                .to_digit(16)
                .filter(|_| c.is_ascii())
                .ok_or_else(|| bad("hex"))? as u8;
            r[i / 2] |= if i % 2 == 0 { x << 4 } else { x };
        } else {
            match c {
                '1' => r[i / 8] |= 0x80 >> (i % 8),
                '0' => {}
                _ => return Err(bad("bin")),
            }
        }
    }
    Ok((bitlen as i32, r))
}

/// `bit_in`: the length must equal the typmod if there is one.
pub fn bit_in(s: &str, typmod: i32) -> Result<Vec<u8>> {
    let (bitlen, r) = parse(s, |len| {
        if typmod > 0 && len != typmod {
            return Err(length_mismatch(len, typmod));
        }
        Ok(())
    })?;
    Ok(make(bitlen, &r))
}

/// `varbit_in`: at most the typmod.
pub fn varbit_in(s: &str, typmod: i32) -> Result<Vec<u8>> {
    let (bitlen, r) = parse(s, |len| {
        if typmod > 0 && len > typmod {
            return Err(too_long(typmod));
        }
        Ok(())
    })?;
    Ok(make(bitlen, &r))
}

pub fn varbit_out(v: &[u8]) -> String {
    let b = bits(v);
    (0..bitlen(v) as usize)
        .map(|i| {
            if b[i / 8] & (0x80 >> (i % 8)) != 0 {
                '1'
            } else {
                '0'
            }
        })
        .collect()
}

fn recv(buf: &mut &[u8]) -> Result<(i32, Vec<u8>)> {
    let bitlen = i32::from_be_bytes(getarray(buf)?);
    if !(0..=VARBITMAXLEN).contains(&bitlen) {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid length in external bit string"
        ));
    }
    Ok((bitlen, getbytes(buf, nbytes(bitlen))?.to_vec()))
}
pub fn bit_recv(buf: &mut &[u8], typmod: i32) -> Result<Vec<u8>> {
    let (bitlen, data) = recv(buf)?;
    if typmod > 0 && bitlen != typmod {
        return Err(length_mismatch(bitlen, typmod));
    }
    Ok(make(bitlen, &data))
}
pub fn varbit_recv(buf: &mut &[u8], typmod: i32) -> Result<Vec<u8>> {
    let (bitlen, data) = recv(buf)?;
    if typmod > 0 && bitlen > typmod {
        return Err(too_long(typmod));
    }
    Ok(make(bitlen, &data))
}
pub fn varbit_send(v: &[u8]) -> Vec<u8> {
    let mut out = bitlen(v).to_be_bytes().to_vec();
    out.extend_from_slice(bits(v));
    out
}

/// `bit(bit, int4, bool)`: the length coercion (pads or cuts if explicit).
pub fn bit(arg: &[u8], len: i32, explicit: bool) -> Result<Vec<u8>> {
    if len <= 0 || len > VARBITMAXLEN || len == bitlen(arg) {
        return Ok(arg.to_vec());
    }
    if !explicit {
        return Err(length_mismatch(bitlen(arg), len));
    }
    Ok(make(len, bits(arg)))
}

/// `varbit(varbit, int4, bool)`.
pub fn varbit(arg: &[u8], len: i32, explicit: bool) -> Result<Vec<u8>> {
    if len <= 0 || len >= bitlen(arg) {
        return Ok(arg.to_vec());
    }
    if !explicit {
        return Err(too_long(len));
    }
    Ok(make(len, bits(arg)))
}

/// `anybit_typmodin` (for `bit(n)` / `varbit(n)`).
pub fn anybit_typmodin(mods: &[i32], typname: &str) -> Result<i32> {
    let [n] = mods else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid type modifier"
        ));
    };
    if *n < 1 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "length for type %s must be at least 1", typname
        ));
    }
    // MaxAttrSize * BITS_PER_BYTE
    if *n > 10 * 1024 * 1024 * 8 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "length for type %s cannot exceed %d",
            typname,
            10 * 1024 * 1024 * 8
        ));
    }
    Ok(*n)
}

/// `bit_cmp`: memcmp of the common bytes (its raw value, as on the
/// reference platform), then the shorter is less.
pub fn bitcmp(a: &[u8], b: &[u8]) -> i32 {
    let (x, y) = (bits(a), bits(b));
    let n = x.len().min(y.len());
    match x[..n].iter().zip(&y[..n]).find(|(p, q)| p != q) {
        // glibc's aarch64 memcmp returns just the sign
        Some((&p, &q)) if cfg!(all(target_os = "linux", target_arch = "aarch64")) => {
            (p as i32 - q as i32).signum()
        }
        Some((&p, &q)) => p as i32 - q as i32,
        None => (bitlen(a).cmp(&bitlen(b))) as i32,
    }
}
pub fn biteq(a: &[u8], b: &[u8]) -> bool {
    bitlen(a) == bitlen(b) && bitcmp(a, b) == 0
}

/// `bit_catenate`.
pub fn bitcat(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (l1, l2) = (bitlen(a), bitlen(b));
    if l1 > VARBITMAXLEN - l2 {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "bit string length exceeds the maximum allowed (%d)", VARBITMAXLEN
        ));
    }
    let mut data = bits(a).to_vec();
    let pad = data.len() * 8 - l1 as usize;
    if pad == 0 {
        data.extend_from_slice(bits(b));
    } else {
        for &c in bits(b) {
            *data.last_mut().unwrap() |= c >> (8 - pad);
            data.push(c << pad);
        }
    }
    Ok(make(l1 + l2, &data))
}

/// `bitsubstring`; `len` None = to the end.
fn substring(arg: &[u8], s: i32, len: Option<i32>) -> Result<Vec<u8>> {
    let bl = bitlen(arg);
    let s1 = s.max(1);
    let e1 = match len {
        None => bl + 1,
        Some(l) if l < 0 => {
            return Err(error!(
                sqlstate::SUBSTRING_ERROR,
                "negative substring length not allowed"
            ));
        }
        Some(l) => match s.checked_add(l) {
            None => bl + 1,
            Some(e) => e.min(bl + 1),
        },
    };
    if s1 > bl || e1 <= s1 {
        return Ok(make(0, &[]));
    }
    let rbitlen = e1 - s1;
    let src = bits(arg);
    let start = (s1 - 1) as usize / 8;
    let shift = (s1 - 1) as usize % 8;
    let data: Vec<u8> = (0..nbytes(rbitlen))
        .map(|i| {
            let hi = src[start + i] << shift;
            let lo = match (shift, src.get(start + i + 1)) {
                (0, _) | (_, None) => 0,
                (_, Some(&n)) => n >> (8 - shift),
            };
            hi | lo
        })
        .collect();
    Ok(make(rbitlen, &data))
}
pub fn bitsubstr(arg: &[u8], s: i32, l: i32) -> Result<Vec<u8>> {
    substring(arg, s, Some(l))
}
pub fn bitsubstr_no_len(arg: &[u8], s: i32) -> Result<Vec<u8>> {
    substring(arg, s, None)
}

/// `bit_overlay`.
pub fn bitoverlay(t1: &[u8], t2: &[u8], sp: i32, sl: i32) -> Result<Vec<u8>> {
    if sp <= 0 {
        return Err(error!(
            sqlstate::SUBSTRING_ERROR,
            "negative substring length not allowed"
        ));
    }
    let Some(sp_pl_sl) = sp.checked_add(sl) else {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "integer out of range"
        ));
    };
    let s1 = substring(t1, 1, Some(sp - 1))?;
    let s2 = substring(t1, sp_pl_sl, None)?;
    bitcat(&bitcat(&s1, t2)?, &s2)
}
pub fn bitoverlay_no_len(t1: &[u8], t2: &[u8], sp: i32) -> Result<Vec<u8>> {
    bitoverlay(t1, t2, sp, bitlen(t2))
}

pub fn bit_bit_count(v: &[u8]) -> i64 {
    bits(v).iter().map(|b| b.count_ones() as i64).sum()
}
pub fn bitoctetlength(v: &[u8]) -> i32 {
    bits(v).len() as i32
}

fn bitwise(a: &[u8], b: &[u8], op: fn(u8, u8) -> u8, what: &str) -> Result<Vec<u8>> {
    if bitlen(a) != bitlen(b) {
        return Err(match what {
            "AND" => error!(
                sqlstate::STRING_DATA_LENGTH_MISMATCH,
                "cannot AND bit strings of different sizes"
            ),
            "OR" => error!(
                sqlstate::STRING_DATA_LENGTH_MISMATCH,
                "cannot OR bit strings of different sizes"
            ),
            _ => error!(
                sqlstate::STRING_DATA_LENGTH_MISMATCH,
                "cannot XOR bit strings of different sizes"
            ),
        });
    }
    let data: Vec<u8> = bits(a)
        .iter()
        .zip(bits(b))
        .map(|(x, y)| op(*x, *y))
        .collect();
    Ok(make(bitlen(a), &data))
}
pub fn bit_and(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    bitwise(a, b, |x, y| x & y, "AND")
}
pub fn bit_or(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    bitwise(a, b, |x, y| x | y, "OR")
}
pub fn bitxor(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    bitwise(a, b, |x, y| x ^ y, "XOR")
}
pub fn bitnot(a: &[u8]) -> Vec<u8> {
    let data: Vec<u8> = bits(a).iter().map(|x| !x).collect();
    make(bitlen(a), &data)
}

/// `bitshiftleft` (a negative count shifts right).
pub fn bitshiftleft(arg: &[u8], shft: i32) -> Vec<u8> {
    if shft < 0 {
        return bitshiftright(arg, shft.max(-VARBITMAXLEN).wrapping_neg());
    }
    let src = bits(arg);
    let n = src.len();
    if shft >= bitlen(arg) {
        return make(bitlen(arg), &[]);
    }
    let (bs, is) = (shft as usize / 8, shft as usize % 8);
    let data: Vec<u8> = (0..n)
        .map(|i| {
            let hi = src.get(i + bs).map_or(0, |&c| c << is);
            let lo = match (is, src.get(i + bs + 1)) {
                (0, _) | (_, None) => 0,
                (_, Some(&c)) => c >> (8 - is),
            };
            hi | lo
        })
        .collect();
    make(bitlen(arg), &data)
}

/// `bitshiftright` (a negative count shifts left).
pub fn bitshiftright(arg: &[u8], shft: i32) -> Vec<u8> {
    if shft < 0 {
        return bitshiftleft(arg, shft.max(-VARBITMAXLEN).wrapping_neg());
    }
    let src = bits(arg);
    let n = src.len();
    if shft >= bitlen(arg) {
        return make(bitlen(arg), &[]);
    }
    let (bs, is) = (shft as usize / 8, shft as usize % 8);
    let data: Vec<u8> = (0..n)
        .map(|i| {
            if i < bs {
                return 0;
            }
            let hi = src[i - bs] >> is;
            let lo = if is > 0 && i > bs {
                src[i - bs - 1] << (8 - is)
            } else {
                0
            };
            hi | lo
        })
        .collect();
    make(bitlen(arg), &data)
}

/// `bitfromint4` / `bitfromint8`: the low `typmod` bits, sign-extended.
fn from_int(a: i64, srcbits: i32, typmod: i32) -> Vec<u8> {
    let typmod = if typmod <= 0 || typmod > VARBITMAXLEN {
        1
    } else {
        typmod
    };
    let mut r = Vec::with_capacity(nbytes(typmod));
    let mut dest = typmod;
    let src = srcbits.min(dest);
    while dest >= src + 8 {
        r.push(if a < 0 { 0xff } else { 0 });
        dest -= 8;
    }
    if dest > src {
        let mut val = (a >> (dest - 8)) as u32;
        if a < 0 {
            val |= u32::MAX << (src + 8 - dest);
        }
        r.push(val as u8);
        dest -= 8;
    }
    while dest >= 8 {
        r.push((a >> (dest - 8)) as u8);
        dest -= 8;
    }
    if dest > 0 {
        r.push((a << (8 - dest)) as u8);
    }
    make(typmod, &r)
}
pub fn bitfromint4(a: i32, typmod: i32) -> Vec<u8> {
    from_int(a as i64, 32, typmod)
}
pub fn bitfromint8(a: i64, typmod: i32) -> Vec<u8> {
    from_int(a, 64, typmod)
}

fn to_int(arg: &[u8], max: i32) -> Option<u64> {
    if bitlen(arg) > max {
        return None;
    }
    let mut r: u64 = 0;
    for &c in bits(arg) {
        r = r << 8 | c as u64;
    }
    Some(r >> (bits(arg).len() * 8 - bitlen(arg) as usize))
}
pub fn bittoint4(arg: &[u8]) -> Result<i32> {
    to_int(arg, 32)
        .map(|v| v as u32 as i32)
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "integer out of range"))
}
pub fn bittoint8(arg: &[u8]) -> Result<i64> {
    to_int(arg, 64)
        .map(|v| v as i64)
        .ok_or_else(|| error!(sqlstate::NUMERIC_VALUE_OUT_OF_RANGE, "bigint out of range"))
}

/// `bitposition`: 1-based position of `sub` in `s`, 0 if none.
pub fn bitposition(s: &[u8], sub: &[u8]) -> i32 {
    let (sl, l) = (bitlen(sub), bitlen(s));
    if l == 0 || sl > l {
        return 0;
    }
    if sl == 0 {
        return 1;
    }
    let bit = |v: &[u8], i: i32| bits(v)[i as usize / 8] & (0x80 >> (i % 8)) != 0;
    (0..=l - sl)
        .find(|&p| (0..sl).all(|k| bit(s, p + k) == bit(sub, k)))
        .map_or(0, |p| p + 1)
}

fn index_error(n: i32, bitlen: i32) -> errors::PgError {
    error!(
        sqlstate::ARRAY_SUBSCRIPT_ERROR,
        "bit index %d out of valid range (0..%d)",
        n,
        bitlen - 1
    )
}

pub fn bitsetbit(arg: &[u8], n: i32, new: i32) -> Result<Vec<u8>> {
    let bl = bitlen(arg);
    if n < 0 || n >= bl {
        return Err(index_error(n, bl));
    }
    if new != 0 && new != 1 {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "new bit must be 0 or 1"
        ));
    }
    let mut v = arg.to_vec();
    let (byte, mask) = (4 + n as usize / 8, 0x80u8 >> (n % 8));
    if new == 0 {
        v[byte] &= !mask;
    } else {
        v[byte] |= mask;
    }
    Ok(v)
}

pub fn bitgetbit(arg: &[u8], n: i32) -> Result<i32> {
    let bl = bitlen(arg);
    if n < 0 || n >= bl {
        return Err(index_error(n, bl));
    }
    Ok((bits(arg)[n as usize / 8] & (0x80 >> (n % 8)) != 0) as i32)
}
