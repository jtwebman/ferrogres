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

const PGLZ_HISTORY_SIZE: usize = 4096;
const PGLZ_MAX_MATCH: usize = 273;

#[derive(Clone, Copy, Default)]
struct Hist {
    next: usize,
    prev: usize,
    hindex: usize,
    pos: usize,
}

/// `pglz_hist_idx` (`char` is signed, as on the platforms stock is built for).
fn hist_idx(s: &[u8], at: usize, mask: usize) -> usize {
    let c = |i: usize| s[at + i] as i8 as i32;
    let h = if s.len() - at < 4 {
        c(0)
    } else {
        (c(0) << 6) ^ (c(1) << 4) ^ (c(2) << 2) ^ c(3)
    };
    h as usize & mask
}

/// `pglz_compress` with `PGLZ_strategy_default`: `None` when the input is
/// under 32 bytes, doesn't shrink by 25%, or has no match in its first 1 kB
/// (upstream returns -1). Matches src/common/pg_lzcompress.c.
pub fn compress(src: &[u8]) -> Option<Vec<u8>> {
    let slen = src.len();
    if slen < 32 || slen > i32::MAX as usize {
        return None;
    }
    // match_size_good 128, match_size_drop 10, min_comp_rate 25, first_success_by 1024
    let (mut good_match_init, good_drop) = (128i32, 10i32);
    good_match_init = good_match_init.clamp(17, PGLZ_MAX_MATCH as i32);
    let result_max = if slen > (i32::MAX / 100) as usize {
        (slen / 100) * 75
    } else {
        slen * 75 / 100
    };
    let hashsz = match slen {
        0..128 => 512,
        128..256 => 1024,
        256..512 => 2048,
        512..1024 => 4096,
        _ => 8192,
    };
    let mask = hashsz - 1;
    let mut start = vec![0u16; hashsz];
    let mut ents = vec![Hist::default(); PGLZ_HISTORY_SIZE + 1];
    let (mut hist_next, mut recycle) = (1usize, false);
    let mut out: Vec<u8> = Vec::with_capacity(result_max + 16);
    // ctrlp: index of the current control byte in `out` (None = dummy)
    let (mut ctrlp, mut ctrlb, mut ctrl) = (None::<usize>, 0u8, 0u32);
    let mut found_match = false;
    let mut dp = 0;

    macro_rules! out_ctrl {
        () => {
            if ctrl & 0xff == 0 {
                if let Some(p) = ctrlp {
                    out[p] = ctrlb;
                }
                ctrlp = Some(out.len());
                out.push(0);
                ctrlb = 0;
                ctrl = 1;
            }
        };
    }
    macro_rules! hist_add {
        () => {{
            let hindex = hist_idx(src, dp, mask);
            let m = hist_next;
            if recycle {
                let e = ents[m];
                if e.prev == 0 {
                    start[e.hindex] = e.next as u16;
                } else {
                    ents[e.prev].next = e.next;
                }
                ents[e.next].prev = e.prev;
            }
            let head = start[hindex] as usize;
            ents[m].next = head;
            ents[m].prev = 0;
            ents[m].hindex = hindex;
            ents[m].pos = dp;
            ents[head].prev = m;
            start[hindex] = m as u16;
            hist_next += 1;
            if hist_next > PGLZ_HISTORY_SIZE {
                hist_next = 1;
                recycle = true;
            }
        }};
    }

    while dp < slen {
        if out.len() >= result_max {
            return None;
        }
        if !found_match && out.len() >= 1024 {
            return None;
        }
        // pglz_find_match
        let (mut len, mut off) = (0usize, 0usize);
        let mut good_match = good_match_init;
        let mut h = start[hist_idx(src, dp, mask)] as usize;
        while h != 0 {
            let hp0 = ents[h].pos;
            let thisoff = dp - hp0;
            if thisoff >= 0x0fff {
                break;
            }
            let (mut ip, mut hp, mut thislen) = (dp, hp0, 0usize);
            if len >= 16 {
                if src[ip..ip + len] == src[hp..hp + len] {
                    thislen = len;
                    ip += len;
                    hp += len;
                    while ip < slen && src[ip] == src[hp] && thislen < PGLZ_MAX_MATCH {
                        thislen += 1;
                        ip += 1;
                        hp += 1;
                    }
                }
            } else {
                while ip < slen && src[ip] == src[hp] && thislen < PGLZ_MAX_MATCH {
                    thislen += 1;
                    ip += 1;
                    hp += 1;
                }
            }
            if thislen > len {
                len = thislen;
                off = thisoff;
            }
            h = ents[h].next;
            if h != 0 {
                if len as i32 >= good_match {
                    break;
                }
                good_match -= (good_match * good_drop) / 100;
            }
        }
        if len > 2 {
            out_ctrl!();
            ctrlb |= ctrl as u8;
            ctrl <<= 1;
            if len > 17 {
                out.extend_from_slice(&[
                    (((off & 0xf00) >> 4) | 0x0f) as u8,
                    off as u8,
                    (len - 18) as u8,
                ]);
            } else {
                out.extend_from_slice(&[(((off & 0xf00) >> 4) | (len - 3)) as u8, off as u8]);
            }
            for _ in 0..len {
                hist_add!();
                dp += 1;
            }
            found_match = true;
        } else {
            out_ctrl!();
            out.push(src[dp]);
            ctrl <<= 1;
            hist_add!();
            dp += 1;
        }
    }
    if let Some(p) = ctrlp {
        out[p] = ctrlb;
    }
    (out.len() < result_max).then_some(out)
}

#[cfg(test)]
mod compress_tests {
    use super::*;

    #[test]
    fn round_trip() {
        let v: Vec<u8> = (0..20000u32)
            .map(|i| (i * i / 7 % 13) as u8 + b'a')
            .collect();
        let c = compress(&v).unwrap();
        assert_eq!(decompress(&c, v.len(), true).unwrap(), v);
        assert!(compress(b"short").is_none());
    }
}
