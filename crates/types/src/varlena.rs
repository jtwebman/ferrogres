//! On-disk varlena headers, little-endian layout; matches src/include/varatt.h.
//!
//! - 1-byte header (`xxxxxxx1`, not `00000001`): size incl. header in the
//!   high 7 bits, up to 127 bytes. Never aligned.
//! - 1-byte `0x01` + tag byte: external TOAST pointer (`varattrib_1b_e`).
//! - 4-byte header (`xxxxxx00`): size incl. header in the high 30 bits.
//!   Always at an aligned offset (typalign).
//! - 4-byte `xxxxxx10`: compressed inline.
//!
//! A pad byte is always 0, and no 1-byte header is 0, so when deforming a
//! tuple: if the byte at the current offset is nonzero, read a varlena right
//! there; else align to the attribute's typalign first (upstream
//! `att_align_pointer`).

use crate::Result;
use errors::{error, sqlstate};

/// `VARATT_SHORT_MAX`: the largest total size with a 1-byte header.
pub const SHORT_MAX: usize = 0x7F;
/// The largest total size a 4-byte header can hold.
pub const MAX_SIZE: usize = 0x3FFF_FFFF;

const VARTAG_ONDISK: u8 = 18;

/// Total size in bytes (header included) of the varlena at the start of
/// `buf`, whatever its kind; for skipping over attributes. `None` if the
/// header is malformed or claims more bytes than `buf` has.
pub fn total_size(buf: &[u8]) -> Option<usize> {
    let &h = buf.first()?;
    let n = if h == 0x01 {
        // External TOAST pointer: header, tag, then the pointer struct.
        // Only VARTAG_ONDISK (varatt_external, 16 bytes) reaches disk; the
        // other tags are in-memory pointers.
        if *buf.get(1)? != VARTAG_ONDISK {
            return None;
        }
        2 + 16
    } else if h & 0x01 == 0x01 {
        (h >> 1) as usize
    } else {
        let n = (u32::from_le_bytes(buf.get(..4)?.try_into().unwrap()) >> 2) as usize;
        if n < 4 {
            return None;
        }
        n
    };
    (n >= 1 && n <= buf.len()).then_some(n)
}

/// The payload of the plain varlena at the start of `buf`, and its total
/// size. Compressed and external (TOASTed) values are errors for now.
pub fn decode(buf: &[u8]) -> Result<(&[u8], usize)> {
    let corrupt = || error!(sqlstate::DATA_CORRUPTED, "invalid varlena header");
    let n = total_size(buf).ok_or_else(corrupt)?;
    let h = buf[0];
    if h == 0x01 || h & 0x03 == 0x02 {
        // ponytail: no detoasting yet; add with the TOAST task (pglz/lz4 + toast table reads).
        return Err(error!(
            sqlstate::FEATURE_NOT_SUPPORTED,
            "compressed or out-of-line TOAST values are not supported yet"
        ));
    }
    let hdr = if h & 0x01 == 0x01 { 1 } else { 4 };
    Ok((&buf[hdr..n], n))
}

/// Whether a payload of `len` bytes fits a 1-byte header
/// (`VARATT_CAN_MAKE_SHORT`). Upstream uses it for every packable attribute
/// (`typlen = -1` and `attstorage != 'p'`).
pub fn can_make_short(len: usize) -> bool {
    len < SHORT_MAX
}

/// Append `payload` with a 1-byte header. Panics if it doesn't fit.
pub fn write_short(out: &mut Vec<u8>, payload: &[u8]) {
    assert!(can_make_short(payload.len()));
    out.push((((payload.len() + 1) as u8) << 1) | 0x01);
    out.extend_from_slice(payload);
}

/// Append `payload` with a 4-byte header; the caller aligns first.
/// Panics past 1 GB, which upstream can't allocate either.
pub fn write_4b(out: &mut Vec<u8>, payload: &[u8]) {
    let n = payload.len() + 4;
    assert!(n <= MAX_SIZE);
    out.extend_from_slice(&((n as u32) << 2).to_le_bytes());
    out.extend_from_slice(payload);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut v = Vec::new();
        write_short(&mut v, b"hello");
        assert_eq!(v[0], 0x0d); // (6 << 1) | 1
        assert_eq!(decode(&v).unwrap(), (&b"hello"[..], 6));
        let big = vec![b'x'; 300];
        let mut v = Vec::new();
        write_4b(&mut v, &big);
        assert_eq!(&v[..4], &(304u32 << 2).to_le_bytes());
        v.push(0xAA); // next attribute
        assert_eq!(decode(&v).unwrap(), (&big[..], 304));
        let mut v = Vec::new();
        write_short(&mut v, b"");
        assert_eq!(decode(&v).unwrap(), (&b""[..], 1));
    }

    #[test]
    fn toast_and_corruption() {
        let mut ext = vec![0x01, 18];
        ext.extend_from_slice(&[0; 16]);
        assert_eq!(total_size(&ext), Some(18));
        assert_eq!(
            decode(&ext).unwrap_err().code,
            sqlstate::FEATURE_NOT_SUPPORTED
        );
        let mut comp = ((12u32 << 2) | 0x02).to_le_bytes().to_vec();
        comp.extend_from_slice(&[0; 8]);
        assert_eq!(
            decode(&comp).unwrap_err().code,
            sqlstate::FEATURE_NOT_SUPPORTED
        );
        assert_eq!(
            decode(&[0x0d, b'h']).unwrap_err().code,
            sqlstate::DATA_CORRUPTED
        );
        assert!(total_size(&[0, 0, 0, 0]).is_none());
        assert!(total_size(&[0x01, 3, 0]).is_none());
    }
}
