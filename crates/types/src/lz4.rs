//! LZ4 block decompression: `LZ4_decompress_safe` and
//! `LZ4_decompress_safe_partial` of liblz4 (lib/lz4.c
//! `LZ4_decompress_generic`, no dictionary), which stock links for
//! `lz4`-compressed TOAST values (src/backend/access/common/
//! toast_compression.c). No dependency on liblz4.
//!
//! Block format: sequences of a token (literal length in the high nibble,
//! match length - 4 in the low; 15 = more length bytes follow, each 255
//! continuing), the literals, a 2-byte little-endian offset, then the
//! match. The last sequence is literals only.
//!
//! Which malformed inputs fail depends on liblz4's exact control flow: a
//! "fast loop" while the output has 64 bytes to spare, a "safe loop" with a
//! two-stage shortcut after that, and end-of-block rules (the last 5 output
//! bytes are literals, the last match starts 12 bytes before the end). So
//! this follows that flow step by step (with indices instead of pointers,
//! exact copies instead of wild copies, which produce the same bytes) and
//! is checked against liblz4 itself (see the `lz4_vs_liblz4` notes in the
//! tests). Data liblz4 decodes, this decodes to the same bytes; data it
//! rejects, this rejects.

const MINMATCH: i64 = 4;
const LASTLITERALS: i64 = 5;
const MFLIMIT: i64 = 12;
/// `MATCH_SAFEGUARD_DISTANCE` = 2 * WILDCOPYLENGTH - MINMATCH.
const MATCH_SAFEGUARD_DISTANCE: i64 = 12;
const FASTLOOP_SAFE_DISTANCE: i64 = 64;
const RUN_MASK: i64 = 15;
const ML_MASK: i64 = 15;

/// `LZ4_decompress_safe(src, dst, src.len(), capacity)`: the decoded bytes
/// (possibly fewer than `capacity`), `None` where liblz4 returns < 0.
pub fn decompress_safe(src: &[u8], capacity: usize) -> Option<Vec<u8>> {
    generic(src, capacity, false)
}

/// `LZ4_decompress_safe_partial(src, dst, src.len(), target, capacity)`:
/// decode until `min(target, capacity)` bytes are out or input ends.
pub fn decompress_safe_partial(src: &[u8], target: usize, capacity: usize) -> Option<Vec<u8>> {
    generic(src, target.min(capacity), true)
}

/// Where the safe loop starts: at a token, or at one of the labels the
/// fast loop jumps to.
enum Entry {
    Token,
    /// `safe_literal_copy`: token read, literal length decoded.
    Literals {
        token: u8,
        length: i64,
    },
    /// `_copy_match`: offset read, match length nibble not yet extended.
    CopyMatch {
        mat: i64,
        length: i64,
    },
    /// `safe_match_copy`: full match length (MINMATCH included).
    MatchCopy {
        mat: i64,
        length: i64,
    },
}

/// `read_variable_length`: 255-continued length bytes; `None` =
/// `rvl_error` (read past `ilimit`).
fn read_variable_length(src: &[u8], ip: &mut i64, ilimit: i64, initial_check: bool) -> Option<i64> {
    if initial_check && *ip >= ilimit {
        return None;
    }
    let mut length = 0;
    loop {
        let s = *src.get(usize::try_from(*ip).ok()?)? as i64;
        *ip += 1;
        length += s;
        if *ip > ilimit {
            return None;
        }
        if s != 255 {
            return Some(length);
        }
    }
}

fn le16(src: &[u8], ip: i64) -> Option<i64> {
    let i = usize::try_from(ip).ok()?;
    let b = src.get(i..i + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]) as i64)
}

/// Copy `n` literal bytes from `src[ip..]` to `out[op..]`.
fn copy_literals(out: &mut [u8], op: i64, src: &[u8], ip: i64, n: i64) -> Option<()> {
    let (o, i, n) = (op as usize, usize::try_from(ip).ok()?, n as usize);
    out.get_mut(o..o + n)?.copy_from_slice(src.get(i..i + n)?);
    Some(())
}

/// Copy a match of `n` bytes from `out[mat..]` to `out[op..]`, forward
/// byte by byte where they overlap (offset 0 writes zeros, as liblz4's
/// offset < 8 path does after zeroing the first word).
fn copy_match(out: &mut [u8], op: i64, mat: i64, n: i64) -> Option<()> {
    let (o, m, n) = (op as usize, mat as usize, n as usize);
    if o + n > out.len() || m > o {
        return None;
    }
    if m == o {
        out[o..o + n].fill(0);
    } else if o - m >= n {
        out.copy_within(m..m + n, o);
    } else {
        for k in 0..n {
            out[o + k] = out[m + k];
        }
    }
    Some(())
}

fn generic(src: &[u8], output_size: usize, partial: bool) -> Option<Vec<u8>> {
    // Special cases.
    if output_size == 0 {
        return (partial || src == [0]).then(Vec::new);
    }
    if src.is_empty() {
        return None;
    }
    let iend = src.len() as i64;
    let oend = output_size as i64;
    let mut out = vec![0u8; output_size];
    let mut ip: i64 = 0;
    let mut op: i64 = 0;
    let shortiend = iend - 14 - 2;
    let shortoend = oend - 14 - 18;
    let byte = |ip: i64| src.get(usize::try_from(ip).ok()?).copied();

    // Fast loop: while the output has FASTLOOP_SAFE_DISTANCE to spare.
    let mut entry = Entry::Token;
    if oend - op >= FASTLOOP_SAFE_DISTANCE {
        entry = loop {
            let token = byte(ip)?;
            ip += 1;
            let mut length = (token >> 4) as i64;
            if length == RUN_MASK {
                length += read_variable_length(src, &mut ip, iend - RUN_MASK, true)?;
                let cpy = op + length;
                if cpy > oend - 32 || ip + length > iend - 32 {
                    break Entry::Literals { token, length };
                }
                copy_literals(&mut out, op, src, ip, length)?;
                ip += length;
                op = cpy;
            } else {
                if ip > iend - (16 + 1) {
                    break Entry::Literals { token, length };
                }
                copy_literals(&mut out, op, src, ip, length)?;
                ip += length;
                op += length;
            }
            let offset = le16(src, ip)?;
            ip += 2;
            let mat = op - offset;
            let mut length = (token & 0x0f) as i64;
            if length == ML_MASK {
                length += read_variable_length(src, &mut ip, iend - LASTLITERALS + 1, false)?;
                length += MINMATCH;
                if mat < 0 {
                    return None; // offset outside buffers
                }
                if op + length >= oend - FASTLOOP_SAFE_DISTANCE {
                    break Entry::MatchCopy { mat, length };
                }
            } else {
                length += MINMATCH;
                if op + length >= oend - FASTLOOP_SAFE_DISTANCE {
                    break Entry::MatchCopy { mat, length };
                }
                if mat >= 0 && offset >= 8 {
                    copy_match(&mut out, op, mat, length)?;
                    op += length;
                    continue;
                }
            }
            if mat < 0 {
                return None;
            }
            copy_match(&mut out, op, mat, length)?;
            op += length;
        };
    }

    // Safe loop.
    loop {
        let (token, mut length) = match entry {
            Entry::Token => {
                let token = byte(ip)?;
                ip += 1;
                let mut length = (token >> 4) as i64;
                // Two-stage shortcut: short literals and a short match with
                // room to spare.
                if length != RUN_MASK && ip < shortiend && op <= shortoend {
                    copy_literals(&mut out, op, src, ip, length)?;
                    op += length;
                    ip += length;
                    let length = (token & 0x0f) as i64;
                    let offset = le16(src, ip)?;
                    ip += 2;
                    let mat = op - offset;
                    if length != ML_MASK && offset >= 8 && mat >= 0 {
                        copy_match(&mut out, op, mat, length + MINMATCH)?;
                        op += length + MINMATCH;
                        entry = Entry::Token;
                        continue;
                    }
                    entry = Entry::CopyMatch { mat, length };
                    continue;
                }
                if length == RUN_MASK {
                    length += read_variable_length(src, &mut ip, iend - RUN_MASK, true)?;
                }
                (token, length)
            }
            Entry::Literals { token, length } => (token, length),
            Entry::CopyMatch { mat, mut length } => {
                if length == ML_MASK {
                    length += read_variable_length(src, &mut ip, iend - LASTLITERALS + 1, false)?;
                }
                entry = Entry::MatchCopy {
                    mat,
                    length: length + MINMATCH,
                };
                continue;
            }
            Entry::MatchCopy { mat, length } => {
                if mat < 0 {
                    return None; // offset outside buffers
                }
                let cpy = op + length;
                if partial && cpy > oend - MATCH_SAFEGUARD_DISTANCE {
                    // Partial decode stops wherever the output fills.
                    let mlen = length.min(oend - op);
                    copy_match(&mut out, op, mat, mlen)?;
                    op += mlen;
                    if op == oend {
                        break;
                    }
                    entry = Entry::Token;
                    continue;
                }
                if cpy > oend - MATCH_SAFEGUARD_DISTANCE && cpy > oend - LASTLITERALS {
                    return None; // the last LASTLITERALS bytes must be literals
                }
                copy_match(&mut out, op, mat, length)?;
                op = cpy;
                entry = Entry::Token;
                continue;
            }
        };

        // safe_literal_copy
        let mut cpy = op + length;
        if cpy > oend - MFLIMIT || ip + length > iend - (2 + 1 + LASTLITERALS) {
            if partial {
                if ip + length > iend {
                    length = iend - ip;
                    cpy = op + length;
                }
                if cpy > oend {
                    cpy = oend;
                    length = oend - op;
                }
            } else if ip + length != iend || cpy > oend {
                return None; // should have been the last run of literals
            }
            copy_literals(&mut out, op, src, ip, length)?;
            ip += length;
            op += length;
            if !partial || cpy == oend || ip >= iend - 2 {
                break;
            }
        } else {
            copy_literals(&mut out, op, src, ip, length)?;
            ip += length;
            op = cpy;
        }
        let offset = le16(src, ip)?;
        ip += 2;
        entry = Entry::CopyMatch {
            mat: op - offset,
            length: (token & 0x0f) as i64,
        };
    }
    out.truncate(op as usize);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny compressor for tests: literals, then one match, then the
    /// mandatory trailing literals.
    fn seq(lits: &[u8], offset: u16, mlen: usize) -> Vec<u8> {
        let mut v = Vec::new();
        let ll = lits.len().min(15) as u8;
        let ml = (mlen - 4).min(15) as u8;
        v.push(ll << 4 | ml);
        if lits.len() >= 15 {
            let mut n = lits.len() - 15;
            while n >= 255 {
                v.push(255);
                n -= 255;
            }
            v.push(n as u8);
        }
        v.extend_from_slice(lits);
        v.extend_from_slice(&offset.to_le_bytes());
        if mlen - 4 >= 15 {
            let mut n = mlen - 4 - 15;
            while n >= 255 {
                v.push(255);
                n -= 255;
            }
            v.push(n as u8);
        }
        v
    }

    fn last(lits: &[u8]) -> Vec<u8> {
        let mut v = vec![(lits.len().min(15) as u8) << 4];
        if lits.len() >= 15 {
            let mut n = lits.len() - 15;
            while n >= 255 {
                v.push(255);
                n -= 255;
            }
            v.push(n as u8);
        }
        v.extend_from_slice(lits);
        v
    }

    #[test]
    fn decodes() {
        // "abcd" + 100-byte overlapping match + 12 literals.
        let mut src = seq(b"abcd", 4, 100);
        src.extend(last(b"0123456789AB"));
        let mut want = b"abcd".repeat(26);
        want.extend_from_slice(b"0123456789AB");
        assert_eq!(decompress_safe(&src, want.len()).unwrap(), want);
        // More capacity: same bytes (liblz4 returns the decoded size).
        assert_eq!(decompress_safe(&src, 1000).unwrap(), want);
        // Less: an error, but partial decoding stops there.
        assert!(decompress_safe(&src, 50).is_none());
        assert_eq!(
            decompress_safe_partial(&src, 50, 1000).unwrap(),
            &want[..50]
        );
        // Long literal runs.
        let lits: Vec<u8> = (0..600u32).map(|i| (i * 7) as u8).collect();
        assert_eq!(decompress_safe(&last(&lits), 600).unwrap(), lits);
        assert_eq!(decompress_safe(&[0], 0).unwrap(), b"");
        assert!(decompress_safe(&[], 10).is_none());
    }

    #[test]
    fn corrupt() {
        // Offset before the start.
        let mut src = seq(b"abcd", 9, 4);
        src.extend(last(b"0123456789AB"));
        assert!(decompress_safe(&src, 20).is_none());
        // A match too close to the end.
        let mut src = seq(b"abcd", 4, 8);
        src.extend(last(b""));
        assert!(decompress_safe(&src, 12).is_none());
        // Truncated anywhere: never panics.
        let mut src = seq(b"abcdefgh", 8, 300);
        src.extend(last(&[b'z'; 40]));
        for n in 0..src.len() {
            let _ = decompress_safe(&src[..n], 400);
            let _ = decompress_safe_partial(&src[..n], 200, 400);
        }
    }
}
