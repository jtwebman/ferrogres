//! `macaddr` (6 bytes) and `macaddr8` (8 bytes), by reference; matches
//! src/backend/utils/adt/{mac.c,mac8.c}. Both compare as unsigned bytes.

use crate::{Result, getbyte, is_space};
use errors::{error, sqlstate};

/// One macOS (FreeBSD) `sscanf` `%x` / `%2x` conversion at `b[*i..]`:
/// blanks, then at most `width` chars of sign, `0x` prefix and hex digits.
/// The value is strtoumax's (saturating, negated mod 2^64) cut to `int`.
fn scan_hex(b: &[u8], i: &mut usize, width: usize) -> Option<i32> {
    while *i < b.len() && is_space(b[*i]) {
        *i += 1;
    }
    let st = *i;
    let (mut neg, mut sign_ok, mut pfx_ok, mut nz_digits, mut no_digits) =
        (false, true, true, true, true);
    let mut n = 0;
    while n < width && *i < b.len() {
        let c = b[*i];
        match c {
            b'0' => {
                if nz_digits {
                    sign_ok = false;
                    nz_digits = false;
                } else {
                    sign_ok = false;
                    pfx_ok = false;
                }
                no_digits = false;
            }
            b'1'..=b'9' | b'a'..=b'f' | b'A'..=b'F' => {
                sign_ok = false;
                pfx_ok = false;
                no_digits = false;
            }
            b'+' | b'-' if sign_ok => {
                sign_ok = false;
                neg = c == b'-';
            }
            b'x' | b'X'
                if pfx_ok && *i == st + 1 + (*i > st && matches!(b[st], b'+' | b'-')) as usize =>
            {
                pfx_ok = false;
            }
            _ => break,
        }
        *i += 1;
        n += 1;
    }
    if no_digits {
        return None;
    }
    if matches!(b[*i - 1], b'x' | b'X') {
        *i -= 1;
    }
    let digits = b[st..*i].iter().skip_while(|c| matches!(c, b'+' | b'-'));
    let digits: Vec<u8> = digits.copied().collect();
    let digits = match digits.as_slice() {
        [b'0', b'x' | b'X', rest @ ..] => rest.to_vec(),
        d => d.to_vec(),
    };
    let v = digits.iter().try_fold(0u64, |v, &c| {
        let d = (c as char).to_digit(16).unwrap() as u64;
        v.checked_mul(16).and_then(|v| v.checked_add(d))
    });
    let v = match v {
        None => u64::MAX,
        Some(v) if neg => v.wrapping_neg(),
        Some(v) => v,
    };
    Some(v as u32 as i32)
}

/// `sscanf(str, fmt, &a..&f, junk) == 6` for one of macaddr_in's formats:
/// `seps[k]` is the literal after field k (`None` = none).
fn scan6(b: &[u8], width: usize, seps: [Option<u8>; 5]) -> Option<[i32; 6]> {
    let mut i = 0;
    let mut out = [0i32; 6];
    for (k, o) in out.iter_mut().enumerate() {
        *o = scan_hex(b, &mut i, width)?;
        if k < 5
            && let Some(sep) = seps[k]
        {
            if b.get(i) != Some(&sep) {
                return None;
            }
            i += 1;
        }
    }
    // `%1s`: any non-blank left is junk
    if b[i..].iter().any(|&c| !is_space(c)) {
        return None;
    }
    Some(out)
}

/// `macaddr_in`.
pub fn macaddr_in(str: &str) -> Result<[u8; 6]> {
    let b = str.as_bytes();
    let (c, d, p) = (Some(b':'), Some(b'-'), Some(b'.'));
    let n = None;
    let forms: [(usize, [Option<u8>; 5]); 7] = [
        // a plain %x reads at most 512 chars (vfscanf's buffer)
        (512, [c; 5]),
        (512, [d; 5]),
        (2, [n, n, c, n, n]),
        (2, [n, n, d, n, n]),
        (2, [n, p, n, p, n]),
        (2, [n, d, n, d, n]),
        (2, [n; 5]),
    ];
    let Some(v) = forms.iter().find_map(|(w, seps)| scan6(b, *w, *seps)) else {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "macaddr", str
        ));
    };
    if v.iter().any(|x| !(0..=255).contains(x)) {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "invalid octet value in \"macaddr\" value: \"%s\"", str
        ));
    }
    Ok(v.map(|x| x as u8))
}

pub fn macaddr_out(a: &[u8]) -> String {
    let h: Vec<String> = a.iter().map(|b| format!("{b:02x}")).collect();
    h.join(":")
}

pub fn macaddr_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    (0..6).map(|_| getbyte(buf)).collect()
}

/// `macaddr8_in`: 6 or 8 two-digit hex bytes, one optional separator kind
/// (`:`, `-` or `.`); 6 bytes become EUI-64 with FF:FE in the middle.
pub fn macaddr8_in(str: &str) -> Result<[u8; 8]> {
    let fail = || {
        error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"", "macaddr8", str
        )
    };
    let s = str.as_bytes();
    let at = |i: usize| s.get(i).copied().unwrap_or(0);
    let mut p = 0;
    while at(p) != 0 && is_space(at(p)) {
        p += 1;
    }
    let mut v = [0u8; 8];
    let mut count = 0;
    let mut spacer = 0u8;
    while at(p) != 0 && at(p + 1) != 0 {
        count += 1;
        if count > 8 {
            return Err(fail());
        }
        let hex = |c: u8| (c as char).to_digit(16).filter(|_| c.is_ascii());
        let (Some(h), Some(l)) = (hex(at(p)), hex(at(p + 1))) else {
            return Err(fail());
        };
        v[count - 1] = (h << 4 | l) as u8;
        p += 2;
        if matches!(at(p), b':' | b'-' | b'.') {
            if spacer == 0 {
                spacer = at(p);
            } else if spacer != at(p) {
                return Err(fail());
            }
            p += 1;
        }
        if (count == 6 || count == 8) && is_space(at(p)) {
            p += 1;
            while at(p) != 0 && is_space(at(p)) {
                p += 1;
            }
            if at(p) != 0 {
                return Err(fail());
            }
        }
    }
    match count {
        6 => Ok([v[0], v[1], v[2], 0xff, 0xfe, v[3], v[4], v[5]]),
        8 => Ok(v),
        _ => Err(fail()),
    }
}

/// `macaddr8_recv`: 6 bytes are taken as EUI-48.
pub fn macaddr8_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    let six = buf.len() == 6;
    let mut v = vec![];
    for i in 0..8 {
        v.push(if six && i == 3 {
            0xff
        } else if six && i == 4 {
            0xfe
        } else {
            getbyte(buf)?
        });
    }
    Ok(v)
}

pub fn mac_not(a: &[u8]) -> Vec<u8> {
    a.iter().map(|b| !b).collect()
}
pub fn mac_and(a: &[u8], b: &[u8]) -> Vec<u8> {
    a.iter().zip(b).map(|(x, y)| x & y).collect()
}
pub fn mac_or(a: &[u8], b: &[u8]) -> Vec<u8> {
    a.iter().zip(b).map(|(x, y)| x | y).collect()
}
/// `macaddr_trunc` / `macaddr8_trunc`: keep the OUI (first 3 bytes).
pub fn mac_trunc(a: &[u8]) -> Vec<u8> {
    let mut v = a.to_vec();
    v[3..].fill(0);
    v
}
pub fn macaddr8_set7bit(a: &[u8]) -> Vec<u8> {
    let mut v = a.to_vec();
    v[0] |= 0x02;
    v
}
pub fn macaddrtomacaddr8(a: &[u8]) -> Vec<u8> {
    vec![a[0], a[1], a[2], 0xff, 0xfe, a[3], a[4], a[5]]
}
pub fn macaddr8tomacaddr(a: &[u8]) -> Result<Vec<u8>> {
    if a[3] != 0xff || a[4] != 0xfe {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "macaddr8 data out of range to convert to macaddr"
        )
        .hint(
            "Only addresses that have FF and FE as values in the 4th and 5th bytes from the left, for example xx:xx:xx:ff:fe:xx:xx:xx, are eligible to be converted from macaddr8 to macaddr.",
            vec![],
        ));
    }
    Ok(vec![a[0], a[1], a[2], a[5], a[6], a[7]])
}
