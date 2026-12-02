//! `inet` and `cidr`; matches src/backend/utils/adt/{network.c,
//! inet_net_pton.c,inet_cidr_ntop.c} and src/port/inet_net_ntop.c.
//!
//! A datum is the varlena body of `inet_struct`: family (2 = IPv4, 3 =
//! IPv6), mask bits, then the 4 or 16 address bytes.

use crate::{Result, getbyte};
use errors::{args, error, sqlstate};

pub const PGSQL_AF_INET: u8 = 2;
pub const PGSQL_AF_INET6: u8 = 3;

/// An inet/cidr value; `addr` is zero past the family's size.
#[derive(Clone, Copy, Debug)]
pub struct Inet {
    pub family: u8,
    pub bits: u8,
    pub addr: [u8; 16],
}

impl Inet {
    pub fn from_bytes(b: &[u8]) -> Inet {
        let mut addr = [0u8; 16];
        addr[..b.len() - 2].copy_from_slice(&b[2..]);
        Inet {
            family: b[0],
            bits: b[1],
            addr,
        }
    }
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = vec![self.family, self.bits];
        v.extend_from_slice(&self.addr[..self.size()]);
        v
    }
    fn size(&self) -> usize {
        if self.family == PGSQL_AF_INET { 4 } else { 16 }
    }
    fn maxbits(&self) -> i32 {
        if self.family == PGSQL_AF_INET {
            32
        } else {
            128
        }
    }
}

// ---------- inet_net_pton.c ----------

/// `inet_cidr_pton_ipv4`: classful defaults, hex `0x...` form, pads to the
/// mask. `None` = ENOENT/EMSGSIZE.
fn cidr_pton_ipv4(src: &[u8], dst: &mut [u8]) -> Option<i32> {
    let at = |i: usize| src.get(i).copied().unwrap_or(0);
    let size = 4usize;
    let mut n = 0usize; // bytes written
    let mut p = 1; // index after `ch`
    let mut ch = at(0);
    if ch == b'0' && matches!(at(1), b'x' | b'X') && at(2).is_ascii_hexdigit() {
        p = 2;
        let (mut dirty, mut tmp) = (0, 0u32);
        loop {
            ch = at(p);
            p += 1;
            if ch == 0 || !ch.is_ascii_hexdigit() {
                break;
            }
            let d = (ch as char).to_digit(16).unwrap();
            tmp = if dirty == 0 { d } else { tmp << 4 | d };
            dirty += 1;
            if dirty == 2 {
                if n >= size {
                    return None;
                }
                dst[n] = tmp as u8;
                n += 1;
                dirty = 0;
            }
        }
        if dirty != 0 {
            if n >= size {
                return None;
            }
            dst[n] = (tmp << 4) as u8;
            n += 1;
        }
    } else if ch.is_ascii_digit() {
        loop {
            let mut tmp = 0u32;
            loop {
                tmp = tmp * 10 + (ch - b'0') as u32;
                if tmp > 255 {
                    return None;
                }
                ch = at(p);
                p += 1;
                if ch == 0 || !ch.is_ascii_digit() {
                    break;
                }
            }
            if n >= size {
                return None;
            }
            dst[n] = tmp as u8;
            n += 1;
            if ch == 0 || ch == b'/' {
                break;
            }
            if ch != b'.' {
                return None;
            }
            ch = at(p);
            p += 1;
            if !ch.is_ascii_digit() {
                return None;
            }
        }
    } else {
        return None;
    }
    let mut bits = -1;
    if ch == b'/' && at(p).is_ascii_digit() && n > 0 {
        ch = at(p);
        p += 1;
        bits = 0;
        loop {
            bits = bits * 10 + (ch - b'0') as i32;
            ch = at(p);
            p += 1;
            if ch == 0 || !ch.is_ascii_digit() {
                break;
            }
            if bits > 1000 {
                // stays > 32 (an error below) without overflowing
                bits = 1000;
            }
        }
        if ch != 0 {
            return None;
        }
        if bits > 32 {
            return None;
        }
    }
    if ch != 0 || n == 0 {
        return None;
    }
    if bits == -1 {
        bits = match dst[0] {
            240.. => 32,
            224.. => 8,
            192.. => 24,
            128.. => 16,
            _ => 8,
        };
        bits = bits.max(n as i32 * 8);
        if bits == 8 && dst[0] == 224 {
            bits = 4;
        }
    }
    while bits > n as i32 * 8 {
        if n >= size {
            return None;
        }
        dst[n] = 0;
        n += 1;
    }
    Some(bits)
}

/// `inet_net_pton_ipv4`: dotted quad with optional `/bits`.
fn net_pton_ipv4(src: &[u8], dst: &mut [u8]) -> Option<i32> {
    let at = |i: usize| src.get(i).copied().unwrap_or(0);
    let mut n = 0usize;
    let mut p = 0;
    let mut ch;
    loop {
        ch = at(p);
        p += 1;
        if !ch.is_ascii_digit() {
            break;
        }
        let mut tmp = 0u32;
        loop {
            tmp = tmp * 10 + (ch - b'0') as u32;
            if tmp > 255 {
                return None;
            }
            ch = at(p);
            p += 1;
            if ch == 0 || !ch.is_ascii_digit() {
                break;
            }
        }
        if n == 4 {
            return None;
        }
        dst[n] = tmp as u8;
        n += 1;
        if ch == 0 || ch == b'/' {
            break;
        }
        if ch != b'.' {
            return None;
        }
    }
    let mut bits = -1;
    if ch == b'/' && at(p).is_ascii_digit() && n > 0 {
        ch = at(p);
        p += 1;
        bits = 0;
        loop {
            bits = (bits * 10 + (ch - b'0') as i32).min(1000);
            ch = at(p);
            p += 1;
            if ch == 0 || !ch.is_ascii_digit() {
                break;
            }
        }
        if ch != 0 || bits > 32 {
            return None;
        }
    }
    if ch != 0 {
        return None;
    }
    if bits == -1 {
        if n == 4 {
            bits = 32;
        } else {
            return None;
        }
    }
    if n == 0 || bits / 8 > n as i32 {
        return None;
    }
    Some(bits)
}

/// `getbits`: decimal 0..=128, no leading zeros.
fn getbits(src: &[u8]) -> Option<i32> {
    let mut val = 0;
    let mut n = 0;
    for &ch in src {
        if !ch.is_ascii_digit() {
            return None;
        }
        if n != 0 && val == 0 {
            return None;
        }
        n += 1;
        val = val * 10 + (ch - b'0') as i32;
        if val > 128 {
            return None;
        }
    }
    (n > 0).then_some(val)
}

/// `getv4`: an embedded dotted quad (then maybe `/bits`) into `dst`.
fn getv4(src: &[u8], dst: &mut [u8], bits: &mut i32) -> bool {
    let mut n = 0usize;
    let (mut val, mut nd) = (0u32, 0);
    for (i, &ch) in src.iter().enumerate() {
        if ch.is_ascii_digit() {
            if nd != 0 && val == 0 {
                return false;
            }
            nd += 1;
            val = val * 10 + (ch - b'0') as u32;
            if val > 255 {
                return false;
            }
            continue;
        }
        if ch == b'.' || ch == b'/' {
            if n > 3 {
                return false;
            }
            dst[n] = val as u8;
            n += 1;
            if ch == b'/' {
                return match getbits(&src[i + 1..]) {
                    Some(b) => {
                        *bits = b;
                        true
                    }
                    None => false,
                };
            }
            val = 0;
            nd = 0;
            continue;
        }
        return false;
    }
    if nd == 0 || n > 3 {
        return false;
    }
    dst[n] = val as u8;
    true
}

/// `inet_cidr_pton_ipv6` (also the inet form).
fn cidr_pton_ipv6(src: &[u8], dst: &mut [u8]) -> Option<i32> {
    let mut tmp = [0u8; 16];
    let mut tp = 0usize;
    let mut colonp: Option<usize> = None;
    let mut s = src;
    if s.first() == Some(&b':') {
        if s.get(1) != Some(&b':') {
            return None;
        }
        s = &s[1..];
    }
    let mut curtok = 0usize;
    let (mut saw_xdigit, mut val, mut digits) = (false, 0u32, 0);
    let mut bits = -1;
    let mut i = 0;
    while i < s.len() {
        let ch = s[i];
        i += 1;
        if let Some(d) = (ch as char).to_digit(16).filter(|_| ch.is_ascii()) {
            val = val << 4 | d;
            digits += 1;
            if digits > 4 {
                return None;
            }
            saw_xdigit = true;
            continue;
        }
        if ch == b':' {
            curtok = i;
            if !saw_xdigit {
                if colonp.is_some() {
                    return None;
                }
                colonp = Some(tp);
                continue;
            } else if i == s.len() {
                return None;
            }
            if tp + 2 > 16 {
                return None;
            }
            tmp[tp] = (val >> 8) as u8;
            tmp[tp + 1] = val as u8;
            tp += 2;
            saw_xdigit = false;
            digits = 0;
            val = 0;
            continue;
        }
        if ch == b'.' && tp + 4 <= 16 {
            let mut b = bits;
            if getv4(&s[curtok..], &mut tmp[tp..], &mut b) {
                bits = b;
                tp += 4;
                saw_xdigit = false;
                break;
            }
        }
        if ch == b'/'
            && let Some(b) = getbits(&s[i..])
        {
            bits = b;
            break;
        }
        return None;
    }
    if saw_xdigit {
        if tp + 2 > 16 {
            return None;
        }
        tmp[tp] = (val >> 8) as u8;
        tmp[tp + 1] = val as u8;
        tp += 2;
    }
    if bits == -1 {
        bits = 128;
    }
    if let Some(c) = colonp {
        let n = tp - c;
        if tp == 16 {
            return None;
        }
        for k in 1..=n {
            tmp[16 - k] = tmp[c + n - k];
            tmp[c + n - k] = 0;
        }
        tp = 16;
    }
    if tp != 16 {
        return None;
    }
    dst.copy_from_slice(&tmp);
    Some(bits)
}

// ---------- inet_net_ntop.c / inet_cidr_ntop.c ----------

/// `inet_net_ntop` (`bits = -1` for IPv6 means "no /bits").
fn net_ntop(family: u8, src: &[u8], bits: i32) -> String {
    if family == PGSQL_AF_INET {
        let mut s = format!("{}.{}.{}.{}", src[0], src[1], src[2], src[3]);
        if bits != 32 {
            s += &format!("/{bits}");
        }
        return s;
    }
    let words: Vec<u32> = (0..8)
        .map(|i| (src[2 * i] as u32) << 8 | src[2 * i + 1] as u32)
        .collect();
    let (mut best, mut cur) = ((-1i32, 0i32), (-1i32, 0i32));
    for (i, &w) in words.iter().enumerate() {
        if w == 0 {
            if cur.0 == -1 {
                cur = (i as i32, 1);
            } else {
                cur.1 += 1;
            }
        } else if cur.0 != -1 {
            if best.0 == -1 || cur.1 > best.1 {
                best = cur;
            }
            cur.0 = -1;
        }
    }
    if cur.0 != -1 && (best.0 == -1 || cur.1 > best.1) {
        best = cur;
    }
    if best.0 != -1 && best.1 < 2 {
        best.0 = -1;
    }
    let mut s = String::new();
    for i in 0..8i32 {
        if best.0 != -1 && i >= best.0 && i < best.0 + best.1 {
            if i == best.0 {
                s.push(':');
            }
            continue;
        }
        if i != 0 {
            s.push(':');
        }
        if i == 6
            && best.0 == 0
            && (best.1 == 6
                || (best.1 == 7 && words[7] != 1)
                || (best.1 == 5 && words[5] == 0xffff))
        {
            s += &format!("{}.{}.{}.{}", src[12], src[13], src[14], src[15]);
            break;
        }
        s += &format!("{:x}", words[i as usize]);
    }
    if best.0 != -1 && best.0 + best.1 == 8 {
        s.push(':');
    }
    if bits != -1 && bits != 128 {
        s += &format!("/{bits}");
    }
    s
}

/// `inet_cidr_ntop`: only the bytes the mask covers.
fn cidr_ntop(family: u8, src: &[u8], bits: i32) -> String {
    if family == PGSQL_AF_INET {
        let mut s = String::new();
        if bits == 0 {
            s.push('0');
        }
        let full = bits as usize / 8;
        let parts: Vec<String> = src[..full].iter().map(u8::to_string).collect();
        s += &parts.join(".");
        let b = bits % 8;
        if b > 0 {
            if !s.is_empty() {
                s.push('.');
            }
            let m = ((1u32 << b) - 1) << (8 - b);
            s += &(src[full] as u32 & m).to_string();
        }
        return format!("{s}/{bits}");
    }
    let mut s = String::new();
    if bits == 0 {
        s += "::";
    } else {
        let p = (bits as usize).div_ceil(8);
        let mut inbuf = [0u8; 16];
        inbuf[..p].copy_from_slice(&src[..p]);
        let b = bits % 8;
        if b != 0 {
            inbuf[p - 1] &= (!0u32 << (8 - b)) as u8;
        }
        let mut words = (bits as usize).div_ceil(16);
        if words == 1 {
            words = 2;
        }
        let (mut zero_s, mut zero_l, mut tmp_s, mut tmp_l) = (0, 0, 0, 0);
        for i in (0..words * 2).step_by(2) {
            if inbuf[i] | inbuf[i + 1] == 0 {
                if tmp_l == 0 {
                    tmp_s = i / 2;
                }
                tmp_l += 1;
            } else if tmp_l != 0 && zero_l < tmp_l {
                zero_s = tmp_s;
                zero_l = tmp_l;
                tmp_l = 0;
            }
        }
        if tmp_l != 0 && zero_l < tmp_l {
            zero_s = tmp_s;
            zero_l = tmp_l;
        }
        let is_ipv4 = zero_l != words
            && zero_s == 0
            && (zero_l == 6
                || (zero_l == 5 && inbuf[10] == 0xff && inbuf[11] == 0xff)
                || (zero_l == 7 && inbuf[14] != 0 && inbuf[15] != 1));
        let mut k = 0usize; // index into inbuf
        for p in 0..words {
            if zero_l != 0 && p >= zero_s && p < zero_s + zero_l {
                if p == zero_s {
                    s.push(':');
                }
                if p == words - 1 {
                    s.push(':');
                }
                k += 2;
                continue;
            }
            if is_ipv4 && p > 5 {
                s.push(if p == 6 { ':' } else { '.' });
                s += &inbuf[k].to_string();
                k += 1;
                if p != 7 || bits > 120 {
                    s.push('.');
                    s += &inbuf[k].to_string();
                    k += 1;
                }
            } else {
                if !s.is_empty() {
                    s.push(':');
                }
                s += &format!("{:x}", (inbuf[k] as u32) * 256 + inbuf[k + 1] as u32);
                k += 2;
            }
        }
    }
    format!("{s}/{bits}")
}

// ---------- network.c ----------

fn network_in(src: &str, is_cidr: bool) -> Result<Inet> {
    let family = if src.contains(':') {
        PGSQL_AF_INET6
    } else {
        PGSQL_AF_INET
    };
    let mut addr = [0u8; 16];
    let s = src.as_bytes();
    let bits = match (family, is_cidr) {
        (PGSQL_AF_INET, false) => net_pton_ipv4(s, &mut addr),
        (PGSQL_AF_INET, true) => cidr_pton_ipv4(s, &mut addr),
        _ => cidr_pton_ipv6(s, &mut addr),
    };
    let max = if family == PGSQL_AF_INET { 32 } else { 128 };
    let Some(bits) = bits.filter(|b| (0..=max).contains(b)) else {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid input syntax for type %s: \"%s\"",
            if is_cidr { "cidr" } else { "inet" },
            src
        ));
    };
    if is_cidr && !address_ok(&addr, bits, family) {
        return Err(error!(
            sqlstate::INVALID_TEXT_REPRESENTATION,
            "invalid cidr value: \"%s\"", src
        )
        .detail("Value has bits set to right of mask.", args![]));
    }
    Ok(Inet {
        family,
        bits: bits as u8,
        addr,
    })
}

pub fn inet_in(s: &str) -> Result<Vec<u8>> {
    network_in(s, false).map(|i| i.to_bytes())
}
pub fn cidr_in(s: &str) -> Result<Vec<u8>> {
    network_in(s, true).map(|i| i.to_bytes())
}

pub fn inet_out(b: &[u8]) -> String {
    let ip = Inet::from_bytes(b);
    net_ntop(ip.family, &ip.addr, ip.bits as i32)
}
pub fn cidr_out(b: &[u8]) -> String {
    let ip = Inet::from_bytes(b);
    let s = net_ntop(ip.family, &ip.addr, ip.bits as i32);
    if s.contains('/') {
        s
    } else {
        format!("{s}/{}", ip.bits)
    }
}

fn network_recv(buf: &mut &[u8], is_cidr: bool) -> Result<Vec<u8>> {
    let name = if is_cidr { "cidr" } else { "inet" };
    let family = getbyte(buf)?;
    if family != PGSQL_AF_INET && family != PGSQL_AF_INET6 {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid address family in external \"%s\" value", name
        ));
    }
    let mut ip = Inet {
        family,
        bits: 0,
        addr: [0; 16],
    };
    let bits = getbyte(buf)?;
    if bits as i32 > ip.maxbits() {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid bits in external \"%s\" value", name
        ));
    }
    ip.bits = bits;
    getbyte(buf)?; // is_cidr, ignored
    let nb = getbyte(buf)?;
    if nb as usize != ip.size() {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid length in external \"%s\" value", name
        ));
    }
    for i in 0..nb as usize {
        ip.addr[i] = getbyte(buf)?;
    }
    if is_cidr && !address_ok(&ip.addr, bits as i32, family) {
        return Err(error!(
            sqlstate::INVALID_BINARY_REPRESENTATION,
            "invalid external \"cidr\" value"
        )
        .detail("Value has bits set to right of mask.", args![]));
    }
    Ok(ip.to_bytes())
}
pub fn inet_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    network_recv(buf, false)
}
pub fn cidr_recv(buf: &mut &[u8]) -> Result<Vec<u8>> {
    network_recv(buf, true)
}

fn network_send(b: &[u8], is_cidr: bool) -> Vec<u8> {
    let ip = Inet::from_bytes(b);
    let mut v = vec![ip.family, ip.bits, is_cidr as u8, ip.size() as u8];
    v.extend_from_slice(&ip.addr[..ip.size()]);
    v
}
pub fn inet_send(b: &[u8]) -> Vec<u8> {
    network_send(b, false)
}
pub fn cidr_send(b: &[u8]) -> Vec<u8> {
    network_send(b, true)
}

/// `cidr_set_masklen_internal`: zero the bits past `bits`.
fn masklen_internal(src: &Inet, bits: i32) -> Inet {
    let mut dst = Inet {
        family: src.family,
        bits: bits as u8,
        addr: [0; 16],
    };
    if bits > 0 {
        let n = (bits as usize).div_ceil(8);
        dst.addr[..n].copy_from_slice(&src.addr[..n]);
        if bits % 8 != 0 {
            dst.addr[bits as usize / 8] &= !(0xffu8 >> (bits % 8));
        }
    }
    dst
}

pub fn inet_to_cidr(b: &[u8]) -> Vec<u8> {
    let ip = Inet::from_bytes(b);
    masklen_internal(&ip, ip.bits as i32).to_bytes()
}

fn check_masklen(ip: &Inet, bits: i32) -> Result<i32> {
    let bits = if bits == -1 { ip.maxbits() } else { bits };
    if !(0..=ip.maxbits()).contains(&bits) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "invalid mask length: %d", bits
        ));
    }
    Ok(bits)
}
pub fn inet_set_masklen(b: &[u8], bits: i32) -> Result<Vec<u8>> {
    let mut ip = Inet::from_bytes(b);
    ip.bits = check_masklen(&ip, bits)? as u8;
    Ok(ip.to_bytes())
}
pub fn cidr_set_masklen(b: &[u8], bits: i32) -> Result<Vec<u8>> {
    let ip = Inet::from_bytes(b);
    let bits = check_masklen(&ip, bits)?;
    Ok(masklen_internal(&ip, bits).to_bytes())
}

/// `bitncmp`: the first `n` bits, as memcmp's raw value then -1/1.
pub fn bitncmp(l: &[u8], r: &[u8], n: i32) -> i32 {
    let b = n as usize / 8;
    if let Some((&x, &y)) = l[..b].iter().zip(&r[..b]).find(|(x, y)| x != y) {
        return x as i32 - y as i32;
    }
    if n % 8 == 0 {
        return 0;
    }
    let (mut lb, mut rb) = (l[b], r[b]);
    for _ in 0..n % 8 {
        if (lb & 0x80) != (rb & 0x80) {
            return if lb & 0x80 != 0 { 1 } else { -1 };
        }
        lb <<= 1;
        rb <<= 1;
    }
    0
}

/// `bitncommon`: how many leading bits of the first `n` agree.
pub fn bitncommon(l: &[u8], r: &[u8], n: i32) -> i32 {
    let mut nbits = n % 8;
    let mut byte = 0;
    while byte < n as usize / 8 {
        if l[byte] != r[byte] {
            nbits = 7;
            break;
        }
        byte += 1;
    }
    if nbits != 0 {
        let diff = (l[byte] ^ r[byte]) as u32;
        while (diff >> (8 - nbits)) != 0 {
            nbits -= 1;
        }
    }
    8 * byte as i32 + nbits
}

/// `addressOK`: no bits set past the mask.
fn address_ok(a: &[u8], bits: i32, family: u8) -> bool {
    let (maxbits, maxbytes) = if family == PGSQL_AF_INET {
        (32, 4)
    } else {
        (128, 16)
    };
    if bits == maxbits {
        return true;
    }
    let mut byte = bits as usize / 8;
    let mut mask = if bits != 0 {
        0xffu8 >> (bits % 8)
    } else {
        0xff
    };
    while byte < maxbytes {
        if a[byte] & mask != 0 {
            return false;
        }
        mask = 0xff;
        byte += 1;
    }
    true
}

/// `network_cmp_internal`.
pub fn network_cmp(a: &[u8], b: &[u8]) -> i32 {
    let (x, y) = (Inet::from_bytes(a), Inet::from_bytes(b));
    if x.family == y.family {
        let o = bitncmp(&x.addr, &y.addr, x.bits.min(y.bits) as i32);
        if o != 0 {
            return o;
        }
        let o = x.bits as i32 - y.bits as i32;
        if o != 0 {
            return o;
        }
        return bitncmp(&x.addr, &y.addr, x.maxbits());
    }
    x.family as i32 - y.family as i32
}

pub fn network_sub(a: &[u8], b: &[u8]) -> bool {
    let (x, y) = (Inet::from_bytes(a), Inet::from_bytes(b));
    x.family == y.family && x.bits > y.bits && bitncmp(&x.addr, &y.addr, y.bits as i32) == 0
}
pub fn network_subeq(a: &[u8], b: &[u8]) -> bool {
    let (x, y) = (Inet::from_bytes(a), Inet::from_bytes(b));
    x.family == y.family && x.bits >= y.bits && bitncmp(&x.addr, &y.addr, y.bits as i32) == 0
}
pub fn network_sup(a: &[u8], b: &[u8]) -> bool {
    network_sub(b, a)
}
pub fn network_supeq(a: &[u8], b: &[u8]) -> bool {
    network_subeq(b, a)
}
pub fn network_overlap(a: &[u8], b: &[u8]) -> bool {
    let (x, y) = (Inet::from_bytes(a), Inet::from_bytes(b));
    x.family == y.family && bitncmp(&x.addr, &y.addr, x.bits.min(y.bits) as i32) == 0
}

/// `hashinet`: the family, bits and address bytes.
pub fn hashinet(b: &[u8]) -> i32 {
    crate::hashfn::hash_bytes(b) as i32
}
pub fn hashinetextended(b: &[u8], seed: i64) -> i64 {
    crate::hashfn::hash_bytes_extended(b, seed as u64) as i64
}

/// `host()`: the address without a mask.
pub fn network_host(b: &[u8]) -> String {
    let ip = Inet::from_bytes(b);
    let s = net_ntop(ip.family, &ip.addr, ip.maxbits());
    s.split('/').next().unwrap().to_string()
}
/// `text(inet)`: always with `/bits`.
pub fn network_show(b: &[u8]) -> String {
    let ip = Inet::from_bytes(b);
    let s = net_ntop(ip.family, &ip.addr, ip.maxbits());
    if s.contains('/') {
        s
    } else {
        format!("{s}/{}", ip.bits)
    }
}
pub fn inet_abbrev(b: &[u8]) -> String {
    inet_out(b)
}
pub fn cidr_abbrev(b: &[u8]) -> String {
    let ip = Inet::from_bytes(b);
    cidr_ntop(ip.family, &ip.addr, ip.bits as i32)
}
pub fn network_masklen(b: &[u8]) -> i32 {
    b[1] as i32
}
pub fn network_family(b: &[u8]) -> i32 {
    match b[0] {
        PGSQL_AF_INET => 4,
        PGSQL_AF_INET6 => 6,
        _ => 0,
    }
}

pub fn network_broadcast(b: &[u8]) -> Vec<u8> {
    let ip = Inet::from_bytes(b);
    let mut dst = Inet {
        addr: [0; 16],
        ..ip
    };
    let mut bits = ip.bits as i32;
    for i in 0..ip.size() {
        let mask = if bits >= 8 {
            bits -= 8;
            0
        } else if bits == 0 {
            0xff
        } else {
            let m = 0xffu8 >> bits;
            bits = 0;
            m
        };
        dst.addr[i] = ip.addr[i] | mask;
    }
    dst.to_bytes()
}

/// The leading `bits` ones (network_network / netmask).
fn prefix_mask(bits: i32) -> [u8; 16] {
    let mut m = [0u8; 16];
    for (i, b) in m.iter_mut().enumerate() {
        let k = (bits - 8 * i as i32).clamp(0, 8);
        *b = (0xff00u16 >> k) as u8;
    }
    m
}

pub fn network_network(b: &[u8]) -> Vec<u8> {
    let ip = Inet::from_bytes(b);
    let m = prefix_mask(ip.bits as i32);
    let mut dst = ip;
    for (a, m) in dst.addr.iter_mut().zip(m) {
        *a &= m;
    }
    dst.to_bytes()
}
pub fn network_netmask(b: &[u8]) -> Vec<u8> {
    let ip = Inet::from_bytes(b);
    Inet {
        family: ip.family,
        bits: ip.maxbits() as u8,
        addr: prefix_mask(ip.bits as i32),
    }
    .to_bytes()
}
pub fn network_hostmask(b: &[u8]) -> Vec<u8> {
    let ip = Inet::from_bytes(b);
    let m = prefix_mask(ip.bits as i32);
    let mut addr = [0u8; 16];
    for i in 0..ip.size() {
        addr[i] = !m[i];
    }
    Inet {
        family: ip.family,
        bits: ip.maxbits() as u8,
        addr,
    }
    .to_bytes()
}

pub fn inet_same_family(a: &[u8], b: &[u8]) -> bool {
    a[0] == b[0]
}

pub fn inet_merge(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    let (x, y) = (Inet::from_bytes(a), Inet::from_bytes(b));
    if x.family != y.family {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot merge addresses from different families"
        ));
    }
    let common = bitncommon(&x.addr, &y.addr, x.bits.min(y.bits) as i32);
    Ok(masklen_internal(&x, common).to_bytes())
}

pub fn inetnot(b: &[u8]) -> Vec<u8> {
    let mut ip = Inet::from_bytes(b);
    for i in 0..ip.size() {
        ip.addr[i] = !ip.addr[i];
    }
    ip.to_bytes()
}

fn bitop(a: &[u8], b: &[u8], and: bool) -> Result<Vec<u8>> {
    let (mut x, y) = (Inet::from_bytes(a), Inet::from_bytes(b));
    if x.family != y.family {
        return Err(if and {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot AND inet values of different sizes"
            )
        } else {
            error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "cannot OR inet values of different sizes"
            )
        });
    }
    for i in 0..x.size() {
        x.addr[i] = if and {
            x.addr[i] & y.addr[i]
        } else {
            x.addr[i] | y.addr[i]
        };
    }
    x.bits = x.bits.max(y.bits);
    Ok(x.to_bytes())
}
pub fn inetand(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    bitop(a, b, true)
}
pub fn inetor(a: &[u8], b: &[u8]) -> Result<Vec<u8>> {
    bitop(a, b, false)
}

/// `internal_inetpl`.
pub fn inetpl(b: &[u8], mut addend: i64) -> Result<Vec<u8>> {
    let mut ip = Inet::from_bytes(b);
    let mut carry: i32 = 0;
    for i in (0..ip.size()).rev() {
        carry += ip.addr[i] as i32 + (addend & 0xff) as i32;
        ip.addr[i] = carry as u8;
        carry >>= 8;
        addend &= !0xff;
        addend /= 0x100;
    }
    if !((addend == 0 && carry == 0) || (addend == -1 && carry == 1)) {
        return Err(error!(
            sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
            "result is out of range"
        ));
    }
    Ok(ip.to_bytes())
}
pub fn inetmi_int8(b: &[u8], addend: i64) -> Result<Vec<u8>> {
    inetpl(b, addend.wrapping_neg())
}

/// `inetmi`: the difference as int8.
pub fn inetmi(a: &[u8], b: &[u8]) -> Result<i64> {
    let (x, y) = (Inet::from_bytes(a), Inet::from_bytes(b));
    if x.family != y.family {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "cannot subtract inet values of different sizes"
        ));
    }
    let mut res: i64 = 0;
    let mut carry: i32 = 1;
    for (byte, i) in (0..x.size()).rev().enumerate() {
        carry += x.addr[i] as i32 + (!y.addr[i]) as i32;
        let lobyte = carry & 0xff;
        if byte < 8 {
            res |= (lobyte as i64) << (byte * 8);
        } else if if res < 0 { lobyte != 0xff } else { lobyte != 0 } {
            return Err(error!(
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                "result is out of range"
            ));
        }
        carry >>= 8;
    }
    if carry == 0 && x.size() < 8 {
        res |= -1i64 << (x.size() * 8);
    }
    Ok(res)
}
