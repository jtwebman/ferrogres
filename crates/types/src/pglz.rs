//! PGLZ decompression; matches src/common/pg_lzcompress.c `pglz_decompress`
//! and `pglz_maximum_compressed_size`.
//!
//! The format: a control byte, then up to 8 items, one per control bit (LSB
//! first). A clear bit is a literal byte; a set bit is a match tag of 2 or 3
//! bytes: length - 3 in the low nibble of the first byte (0xf: a third byte
//! adds 0..255), the offset's high 4 bits in its high nibble, the low 8 bits
//! in the second byte. A match copies from `offset` bytes back in the output
//! and may overlap what it writes.

/// Decompress `src` into at most `rawsize` bytes. With `check_complete`,
/// the output must be exactly `rawsize` bytes and use all of `src`
/// (a whole value); without, decoding stops at `rawsize` (a slice) or at
/// the end of `src`. `None` = corrupt data (upstream returns -1).
pub fn decompress(src: &[u8], rawsize: usize, check_complete: bool) -> Option<Vec<u8>> {
    // A corrupt header can claim up to 1 GB; don't reserve more than the
    // input could expand to (a 3-byte tag yields at most 273 bytes).
    let mut out: Vec<u8> = Vec::with_capacity(rawsize.min(src.len().saturating_mul(91) + 8));
    let mut sp = 0;
    while sp < src.len() && out.len() < rawsize {
        let mut ctrl = src[sp];
        sp += 1;
        for _ in 0..8 {
            if sp >= src.len() || out.len() >= rawsize {
                break;
            }
            if ctrl & 1 != 0 {
                if sp + 2 > src.len() {
                    return None;
                }
                let mut len = (src[sp] & 0x0f) as usize + 3;
                let off = ((src[sp] & 0xf0) as usize) << 4 | src[sp + 1] as usize;
                sp += 2;
                if len == 18 {
                    len += *src.get(sp)? as usize;
                    sp += 1;
                }
                if off == 0 || off > out.len() {
                    return None;
                }
                let len = len.min(rawsize - out.len());
                let start = out.len() - off;
                if off >= len {
                    out.extend_from_within(start..start + len);
                } else {
                    // Overlapping: repeats the last `off` bytes.
                    for i in 0..len {
                        out.push(out[start + i]);
                    }
                }
            } else {
                out.push(src[sp]);
                sp += 1;
            }
            ctrl >>= 1;
        }
    }
    if check_complete && (out.len() != rawsize || sp != src.len()) {
        return None;
    }
    Some(out)
}

/// How many compressed bytes can be needed to decompress the first
/// `rawsize` bytes, capped at the total (`pglz_maximum_compressed_size`).
pub fn maximum_compressed_size(rawsize: i32, total_compressed_size: i32) -> i32 {
    let n = (rawsize as i64 * 9 + 7) / 8 + 2;
    n.min(total_compressed_size as i64) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_and_matches() {
        // ctrl 0b0000_0100: two literals 'a' 'b', then a match (len 3+3=6,
        // off 2) => "abababab".
        let src = [0b100, b'a', b'b', 0x03, 0x02];
        assert_eq!(decompress(&src, 8, true).unwrap(), b"abababab");
        // Slices stop early; check_complete then fails.
        assert_eq!(decompress(&src, 5, false).unwrap(), b"ababa");
        assert!(decompress(&src, 9, true).is_none());
        // Extended length: nibble 0xf + 10 => 28 bytes.
        let src = [0b10, b'z', 0x0f, 0x01, 10];
        assert_eq!(decompress(&src, 29, true).unwrap(), vec![b'z'; 29]);
    }

    #[test]
    fn corrupt() {
        assert!(decompress(&[0b1, 0x00, 0x00], 3, true).is_none()); // off 0
        assert!(decompress(&[0b10, b'a', 0x00, 0x02], 4, true).is_none()); // off > out
        assert!(decompress(&[0b1, 0x00], 3, true).is_none()); // truncated tag
        assert!(decompress(&[0b10, b'a', 0x0f, 0x01], 30, true).is_none()); // missing ext byte
        assert!(decompress(&[0, b'a', b'b'], 2, true).is_some());
        assert!(decompress(&[0, b'a', b'b', b'c'], 2, true).is_none()); // input left over
        assert_eq!(decompress(&[], 0, true).unwrap(), b"");
    }

    #[test]
    fn max_size() {
        assert_eq!(maximum_compressed_size(8, 1000), 11);
        assert_eq!(maximum_compressed_size(100, 50), 50);
        assert_eq!(maximum_compressed_size(i32::MAX, i32::MAX), i32::MAX);
    }
}
