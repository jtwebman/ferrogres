//! The BER subset LDAPv3 uses (RFC 4511 section 5.1): one-byte tags,
//! definite lengths. Decoding never panics: everything from the network
//! is checked, `None` means malformed.

use std::io::{self, Read};

/// Universal tags.
pub const BOOLEAN: u8 = 0x01;
pub const INTEGER: u8 = 0x02;
pub const OCTET_STRING: u8 = 0x04;
pub const ENUMERATED: u8 = 0x0a;
pub const SEQUENCE: u8 = 0x30;

/// One element: `tag`, its length, `content`.
pub fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes = (n as u64).to_be_bytes();
        let skip = bytes.iter().take_while(|&&b| b == 0).count();
        out.push(0x80 | (8 - skip) as u8);
        out.extend_from_slice(&bytes[skip..]);
    }
    out.extend_from_slice(content);
    out
}

/// An INTEGER/ENUMERATED (minimal two's complement).
pub fn int(tag: u8, v: i64) -> Vec<u8> {
    let b = v.to_be_bytes();
    let mut i = 0;
    while i < 7 && ((b[i] == 0 && b[i + 1] & 0x80 == 0) || (b[i] == 0xff && b[i + 1] & 0x80 != 0)) {
        i += 1;
    }
    tlv(tag, &b[i..])
}

pub fn boolean(v: bool) -> Vec<u8> {
    tlv(BOOLEAN, &[if v { 0xff } else { 0 }])
}

/// A constructed element of the concatenated `parts`.
pub fn seq(tag: u8, parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(tag, &parts.concat())
}

/// Splits `buf` into its elements.
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    /// The next element: (tag, content).
    pub fn next(&mut self) -> Option<(u8, &'a [u8])> {
        let (&tag, rest) = self.0.split_first()?;
        let (len, rest) = length(rest)?;
        if len > rest.len() {
            return None;
        }
        let (content, rest) = rest.split_at(len);
        self.0 = rest;
        Some((tag, content))
    }

    /// The next element, which must have `tag`.
    pub fn expect(&mut self, tag: u8) -> Option<&'a [u8]> {
        match self.next()? {
            (t, c) if t == tag => Some(c),
            _ => None,
        }
    }
}

/// A length field: (length, rest).
fn length(b: &[u8]) -> Option<(usize, &[u8])> {
    let (&first, rest) = b.split_first()?;
    if first < 0x80 {
        return Some((first as usize, rest));
    }
    // 0x80 = indefinite (not in LDAP), more than 4 bytes = absurd
    let n = (first & 0x7f) as usize;
    if n == 0 || n > 4 || rest.len() < n {
        return None;
    }
    let len = rest[..n].iter().fold(0usize, |a, &b| (a << 8) | b as usize);
    Some((len, &rest[n..]))
}

/// An INTEGER/ENUMERATED's content.
pub fn to_int(c: &[u8]) -> Option<i64> {
    if c.is_empty() || c.len() > 8 {
        return None;
    }
    let neg = c[0] & 0x80 != 0;
    Some(
        c.iter()
            .fold(if neg { -1i64 } else { 0 }, |a, &b| (a << 8) | b as i64),
    )
}

/// Reads one element (tag, length and content) from a stream; `max`
/// bounds the content length.
pub fn read_element(r: &mut impl Read, max: usize) -> io::Result<Vec<u8>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed BER length");
    let mut head = [0u8; 2];
    r.read_exact(&mut head)?;
    let mut out = head.to_vec();
    let len = if head[1] < 0x80 {
        head[1] as usize
    } else {
        let n = (head[1] & 0x7f) as usize;
        if n == 0 || n > 4 {
            return Err(bad());
        }
        let mut lb = [0u8; 4];
        r.read_exact(&mut lb[..n])?;
        out.extend_from_slice(&lb[..n]);
        lb[..n].iter().fold(0usize, |a, &b| (a << 8) | b as usize)
    };
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "LDAP message too long",
        ));
    }
    let start = out.len();
    out.resize(start + len, 0);
    r.read_exact(&mut out[start..])?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for v in [
            0i64,
            1,
            127,
            128,
            255,
            256,
            -1,
            -128,
            -129,
            65535,
            i64::MAX,
            i64::MIN,
        ] {
            let e = int(INTEGER, v);
            let mut r = Reader(&e);
            assert_eq!(to_int(r.expect(INTEGER).unwrap()), Some(v), "{v}");
            assert!(r.0.is_empty());
        }
        assert_eq!(int(INTEGER, 0), [2, 1, 0]);
        assert_eq!(int(INTEGER, 128), [2, 2, 0, 128]);
        assert_eq!(int(INTEGER, -1), [2, 1, 0xff]);
        for n in [0usize, 127, 128, 255, 256, 70000] {
            let c = vec![7u8; n];
            let e = tlv(OCTET_STRING, &c);
            let mut r = Reader(&e);
            assert_eq!(r.next(), Some((OCTET_STRING, &c[..])));
            assert_eq!(read_element(&mut &e[..], 1 << 20).unwrap(), e);
        }
        assert!(read_element(&mut &tlv(4, &[0; 300])[..], 100).is_err());
    }

    #[test]
    fn malformed() {
        for b in [
            &[][..],
            &[4],
            &[4, 1],
            &[4, 0x80],
            &[4, 0x85, 1, 1, 1, 1, 1],
            &[4, 0x82, 1],
            &[4, 0x84, 0xff, 0xff, 0xff, 0xff],
        ] {
            assert_eq!(Reader(b).next(), None, "{b:?}");
        }
        assert_eq!(to_int(&[]), None);
        assert_eq!(to_int(&[0; 9]), None);
    }
}
