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
use std::borrow::Cow;

/// `VARATT_SHORT_MAX`: the largest total size with a 1-byte header.
pub const SHORT_MAX: usize = 0x7F;
/// The largest total size a 4-byte header can hold.
pub const MAX_SIZE: usize = 0x3FFF_FFFF;

const VARTAG_ONDISK: u8 = 18;

/// Total size in bytes (header included) of the varlena at the start of
/// `buf`, whatever its kind; for skipping over attributes. `None` if the
/// header is malformed or claims more bytes than `buf` has.
#[inline]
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

/// An on-disk TOAST pointer (`varatt_external`, after the 2-byte
/// `varattrib_1b_e` header): the value lives in chunks of a TOAST table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct External {
    /// `va_rawsize`: original size including its 4-byte header.
    pub rawsize: i32,
    /// `va_extinfo`: stored size (no header) in the low 30 bits, the
    /// compression method in the top 2.
    pub extinfo: u32,
    /// `va_valueid`: `chunk_id` in the TOAST table.
    pub valueid: u32,
    /// `va_toastrelid`: the TOAST table's `pg_class.oid`.
    pub toastrelid: u32,
}

impl External {
    /// `VARATT_EXTERNAL_GET_EXTSIZE`: bytes stored in the TOAST table.
    pub fn extsize(&self) -> usize {
        (self.extinfo & EXTSIZE_MASK) as usize
    }
    /// `VARATT_EXTERNAL_IS_COMPRESSED`: the stored bytes are a compressed
    /// varlena's `va_tcinfo` + data (stored size < raw payload size).
    pub fn is_compressed(&self) -> bool {
        // C compares as Size: a corrupt rawsize < 4 wraps to huge.
        (self.extsize() as u64) < (self.rawsize as i64 - 4) as u64
    }
}

/// Bits of `va_tcinfo`/`va_extinfo` holding the size (`VARLENA_EXTSIZE_BITS`).
pub const EXTSIZE_BITS: u32 = 30;
pub const EXTSIZE_MASK: u32 = (1 << EXTSIZE_BITS) - 1;
/// `ToastCompressionId`.
pub const TOAST_PGLZ_COMPRESSION_ID: u32 = 0;
pub const TOAST_LZ4_COMPRESSION_ID: u32 = 1;

/// A varlena as stored, header parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Varlena<'a> {
    /// 1-byte or 4-byte header: the payload.
    Plain(&'a [u8]),
    /// `4B_C`, compressed inline: `va_tcinfo`, then the compressed bytes.
    Compressed { tcinfo: u32, data: &'a [u8] },
    /// `1B_E` with `VARTAG_ONDISK`.
    External(External),
}

/// Parse the varlena at the start of `buf`; also returns its total size.
pub fn parse(buf: &[u8]) -> Result<(Varlena<'_>, usize)> {
    let corrupt = || error!(sqlstate::DATA_CORRUPTED, "invalid varlena header");
    let n = total_size(buf).ok_or_else(corrupt)?;
    let h = buf[0];
    let le = |i: usize| u32::from_le_bytes(buf[i..i + 4].try_into().unwrap());
    let v = if h == 0x01 {
        Varlena::External(External {
            rawsize: le(2) as i32,
            extinfo: le(6),
            valueid: le(10),
            toastrelid: le(14),
        })
    } else if h & 0x01 == 0x01 {
        Varlena::Plain(&buf[1..n])
    } else if h & 0x03 == 0x02 {
        if n < 8 {
            return Err(corrupt());
        }
        Varlena::Compressed {
            tcinfo: le(4),
            data: &buf[8..n],
        }
    } else {
        Varlena::Plain(&buf[4..n])
    };
    Ok((v, n))
}

fn corrupt_data(method: &str) -> errors::PgError {
    match method {
        "lz4" => error!(sqlstate::DATA_CORRUPTED, "compressed lz4 data is corrupt"),
        _ => error!(sqlstate::DATA_CORRUPTED, "compressed pglz data is corrupt"),
    }
}

fn bad_method(m: u32) -> errors::PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "invalid compression method id %d", m as i32
    )
}

/// `toast_decompress_datum` of a compressed varlena's `va_tcinfo` and data:
/// the raw payload (no header). Errors as upstream's
/// (src/backend/access/common/toast_compression.c). As there, lz4 may
/// decode to fewer bytes than `va_tcinfo` says; pglz may not.
pub fn decompress(tcinfo: u32, data: &[u8]) -> Result<Vec<u8>> {
    let rawsize = (tcinfo & EXTSIZE_MASK) as usize;
    match tcinfo >> EXTSIZE_BITS {
        TOAST_PGLZ_COMPRESSION_ID => {
            crate::pglz::decompress(data, rawsize, true).ok_or_else(|| corrupt_data("pglz"))
        }
        TOAST_LZ4_COMPRESSION_ID => {
            crate::lz4::decompress_safe(data, rawsize).ok_or_else(|| corrupt_data("lz4"))
        }
        m => Err(bad_method(m)),
    }
}

/// `toast_decompress_datum_slice`: the first `slicelength` bytes of the raw
/// payload (fewer if the value is shorter).
pub fn decompress_slice(tcinfo: u32, data: &[u8], slicelength: usize) -> Result<Vec<u8>> {
    if slicelength >= (tcinfo & EXTSIZE_MASK) as usize {
        return decompress(tcinfo, data);
    }
    match tcinfo >> EXTSIZE_BITS {
        TOAST_PGLZ_COMPRESSION_ID => {
            crate::pglz::decompress(data, slicelength, false).ok_or_else(|| corrupt_data("pglz"))
        }
        TOAST_LZ4_COMPRESSION_ID => {
            crate::lz4::decompress_safe_partial(data, slicelength, slicelength)
                .ok_or_else(|| corrupt_data("lz4"))
        }
        m => Err(bad_method(m)),
    }
}

/// The payload of the varlena at the start of `buf` (decompressed if it is
/// compressed inline), and its total size. External TOAST pointers need the
/// TOAST table, so they are an error here: heap tuples get them fetched by
/// `storage::HeapTuple::deform`, and nothing else stores them on disk.
pub fn decode(buf: &[u8]) -> Result<(Cow<'_, [u8]>, usize)> {
    let (v, n) = parse(buf)?;
    let p = match v {
        Varlena::Plain(p) => Cow::Borrowed(p),
        Varlena::Compressed { tcinfo, data } => Cow::Owned(decompress(tcinfo, data)?),
        Varlena::External(_) => {
            return Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "out-of-line TOAST values are not supported here"
            ));
        }
    };
    Ok((p, n))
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
        assert_eq!(decode(&v).unwrap(), (b"hello"[..].into(), 6));
        let big = vec![b'x'; 300];
        let mut v = Vec::new();
        write_4b(&mut v, &big);
        assert_eq!(&v[..4], &(304u32 << 2).to_le_bytes());
        v.push(0xAA); // next attribute
        assert_eq!(decode(&v).unwrap(), (big[..].into(), 304));
        let mut v = Vec::new();
        write_short(&mut v, b"");
        assert_eq!(decode(&v).unwrap(), (b""[..].into(), 1));
    }

    #[test]
    fn toast_and_corruption() {
        let mut ext = vec![0x01, 18];
        for f in [3004u32, 2000, 77, 16384] {
            ext.extend_from_slice(&f.to_le_bytes());
        }
        assert_eq!(total_size(&ext), Some(18));
        let (Varlena::External(p), 18) = parse(&ext).unwrap() else {
            panic!()
        };
        assert_eq!(
            (p.rawsize, p.extsize(), p.valueid, p.toastrelid),
            (3004, 2000, 77, 16384)
        );
        assert!(p.is_compressed());
        assert_eq!(
            decode(&ext).unwrap_err().code,
            sqlstate::FEATURE_NOT_SUPPORTED
        );
        // Inline pglz: "abababab" (see pglz tests), tcinfo = 8, method 0.
        let data = [0b100, b'a', b'b', 0x03, 0x02];
        let mut comp = (((8 + data.len() as u32) << 2) | 0x02)
            .to_le_bytes()
            .to_vec();
        comp.extend_from_slice(&8u32.to_le_bytes());
        comp.extend_from_slice(&data);
        assert_eq!(decode(&comp).unwrap(), (b"abababab"[..].into(), 13));
        assert_eq!(decompress_slice(8, &data, 3).unwrap(), b"aba");
        // Wrong raw size: corrupt. Method 2/3: invalid.
        comp[4] = 9;
        let e = decode(&comp).unwrap_err();
        assert_eq!(e.code, sqlstate::DATA_CORRUPTED);
        assert_eq!(e.message.render(), "compressed pglz data is corrupt");
        comp[7] = 0x80;
        assert_eq!(
            decode(&comp).unwrap_err().message.render(),
            "invalid compression method id 2"
        );
        comp[7] = 0x40;
        assert_eq!(
            decode(&comp).unwrap_err().message.render(),
            "compressed lz4 data is corrupt"
        );
        let short = [((6u32 << 2) | 0x02) as u8, 0, 0, 0, 0, 0];
        assert_eq!(decode(&short).unwrap_err().code, sqlstate::DATA_CORRUPTED);
        assert_eq!(
            decode(&[0x0d, b'h']).unwrap_err().code,
            sqlstate::DATA_CORRUPTED
        );
        assert!(total_size(&[0, 0, 0, 0]).is_none());
        assert!(total_size(&[0x01, 3, 0]).is_none());
    }
}
