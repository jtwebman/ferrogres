//! LZ4 block decompression: `LZ4_decompress_safe` and
//! `LZ4_decompress_safe_partial`, matching liblz4 1.11.1 (lib/lz4.c
//! `LZ4_decompress_generic`, no dictionary), the library stock links for
//! `lz4`-compressed TOAST values (src/backend/access/common/
//! toast_compression.c). No dependency on liblz4.
//!
//! Block format: sequences of a token (literal length in the high nibble,
//! match length - 4 in the low; 15 = more length bytes follow, each 255
//! continuing), the literals, a 2-byte little-endian offset, then the
//! match. The last sequence is literals only.
//!
//! Which malformed inputs fail depends on liblz4's exact control flow: a
//! "fast loop" while the output has 64 bytes to spare and the input 17, a
//! "safe loop" with a two-stage shortcut after that, and end-of-block rules
//! (the last 5 output bytes are literals, the last match starts 12 bytes
//! before the end). So this follows that flow step by step, with indices
//! instead of pointers and exact copies instead of wild copies (same
//! bytes). `crates/types/tests/compress_oracle.rs` checks it against the
//! real library: what liblz4 decodes, this decodes to the same bytes; what
//! it rejects, this rejects. liblz4's error codes (-1/-2/-3) are all `None`
//! here: stock only checks for < 0.

const MINMATCH: i64 = 4;
const LASTLITERALS: i64 = 5;
const MFLIMIT: i64 = 12;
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

/// `read_variable_length`: 255-continued length bytes, none read at or
/// past `ilimit`; `None` = `rvl_error`.
fn read_variable_length(src: &[u8], ip: &mut i64, ilimit: i64) -> Option<i64> {
    let mut length = 0;
    loop {
        if *ip >= ilimit {
            return None;
        }
        let s = *src.get(usize::try_from(*ip).ok()?)? as i64;
        *ip += 1;
        length += s;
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

/// Copy a match of `n` bytes from `out[mat..]` to `out[op..]`, forward byte
/// by byte where they overlap; offset 0 writes zeros (as every liblz4 copy
/// path does, e.g. `LZ4_copyMatchExact`).
fn copy_match(out: &mut [u8], op: i64, mat: i64, n: i64) -> Option<()> {
    let (o, m, n) = (op as usize, usize::try_from(mat).ok()?, n as usize);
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

/// A match decoded by the fast loop, handed to the safe loop's
/// `safe_match_copy` (offset not validated yet).
struct Handover {
    mat: i64,
    ml: i64,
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

    // Fast loop: while output has FASTLOOP_SAFE_DISTANCE to spare and input
    // isn't close to its end. Hands over at a sequence start or a match.
    let mut handover = None;
    if oend - op >= FASTLOOP_SAFE_DISTANCE {
        loop {
            let token = byte(ip)?;
            ip += 1;
            let mut ll = (token >> 4) as i64;
            if ip > iend - (16 + 1) {
                ip -= 1; // the safe loop restarts this sequence
                break;
            }
            if ll == RUN_MASK {
                let token_pos = ip - 1;
                ll += read_variable_length(src, &mut ip, iend - RUN_MASK)?;
                let cpy = op + ll;
                if cpy > oend - 64 || ip + ll > iend - 64 {
                    ip = token_pos;
                    break;
                }
                copy_literals(&mut out, op, src, ip, ll)?;
                ip += ll;
                op = cpy;
            } else {
                copy_literals(&mut out, op, src, ip, ll)?;
                ip += ll;
                op += ll;
            }
            let offset = le16(src, ip)?;
            ip += 2;
            let mat = op - offset;
            let mut ml = (token & 0x0f) as i64;
            if ml == ML_MASK {
                ml += read_variable_length(src, &mut ip, iend - (1 + LASTLITERALS))?;
            }
            ml += MINMATCH;
            if op + ml >= oend - FASTLOOP_SAFE_DISTANCE {
                handover = Some(Handover { mat, ml });
                break;
            }
            if (token & 0x0f) as i64 != ML_MASK && offset >= 8 && mat >= 0 {
                copy_match(&mut out, op, mat, ml)?;
                op += ml;
                continue;
            }
            if mat < 0 {
                return None; // offset outside buffers
            }
            copy_match(&mut out, op, mat, ml)?;
            op += ml;
        }
    }

    // Safe loop: the rest of the block, never past oend or iend.
    loop {
        let (mat, mut ml) = match handover.take() {
            Some(h) => (h.mat, h.ml),
            None => {
                let token = byte(ip)?;
                ip += 1;
                let mut ll = (token >> 4) as i64;
                let (mat, ml);
                if ll != RUN_MASK && ip < shortiend && op <= shortoend {
                    // Two-stage shortcut: short literals, then a short
                    // non-overlapping match, with room to spare.
                    copy_literals(&mut out, op, src, ip, ll)?;
                    op += ll;
                    ip += ll;
                    let offset = le16(src, ip)?;
                    ip += 2;
                    mat = op - offset;
                    ml = (token & 0x0f) as i64;
                    if ml != ML_MASK && offset >= 8 && mat >= 0 {
                        copy_match(&mut out, op, mat, ml + MINMATCH)?;
                        op += ml + MINMATCH;
                        continue;
                    }
                } else {
                    if ll == RUN_MASK {
                        ll += read_variable_length(src, &mut ip, iend - RUN_MASK)?;
                    }
                    let cpy = op + ll;
                    if cpy > oend - MFLIMIT || ip + ll > iend - (2 + 1 + LASTLITERALS) {
                        // Must be the block's last literals; partial
                        // decoding may also stop within them.
                        if partial {
                            ll = ll.min(iend - ip).min(oend - op);
                        } else if ip + ll != iend || cpy > oend {
                            return None;
                        }
                        copy_literals(&mut out, op, src, ip, ll)?;
                        ip += ll;
                        op += ll;
                        if !partial || op == oend || ip >= iend - 2 {
                            break;
                        }
                    } else {
                        copy_literals(&mut out, op, src, ip, ll)?;
                        ip += ll;
                        op = cpy;
                    }
                    let offset = le16(src, ip)?;
                    ip += 2;
                    mat = op - offset;
                    ml = (token & 0x0f) as i64;
                }
                let mut ml = ml;
                if ml == ML_MASK {
                    ml += read_variable_length(src, &mut ip, iend - (1 + LASTLITERALS))?;
                }
                (mat, ml + MINMATCH)
            }
        };
        // safe_match_copy
        if mat < 0 {
            return None; // offset outside buffers
        }
        if op + ml > oend - LASTLITERALS {
            if !partial {
                return None; // the last LASTLITERALS bytes must be literals
            }
            ml = ml.min(oend - op);
        }
        copy_match(&mut out, op, mat, ml)?;
        op += ml;
        if op == oend {
            break; // partial decoding: output full
        }
    }
    out.truncate(op as usize);
    Some(out)
}

/// `LZ4_compress_default(src, dst, src.len(), LZ4_compressBound)`: the
/// fast-scan block compressor (lib/lz4.c `LZ4_compress_generic`, no
/// dictionary, acceleration 1, hash4 for the 16-bit table, hash5 for the 32-bit one), step for step so the bytes
/// are the library's. `None` for input over `LZ4_MAX_INPUT_SIZE`.
pub fn compress_default(src: &[u8]) -> Option<Vec<u8>> {
    const LZ4_MAX_INPUT_SIZE: usize = 0x7E00_0000;
    const SKIP_TRIGGER: u32 = 6;
    const DISTANCE_MAX: usize = 65535;
    let n = src.len();
    if n > LZ4_MAX_INPUT_SIZE {
        return None;
    }
    let mut out: Vec<u8> = Vec::with_capacity(n + n / 255 + 16);
    // LZ4_64Klimit = 64 KB + (MFLIMIT - 1): byU16 below, byU32 above.
    let u16_table = n < 65536 + 11;
    let hash_log: u32 = if u16_table { 13 } else { 12 };
    let hash = |p: usize| -> usize {
        if u16_table {
            // LZ4_hash4 (LZ4_hashPosition uses hash5 only for the U32 table)
            let seq = u32::from_le_bytes(src[p..p + 4].try_into().unwrap());
            return (seq.wrapping_mul(2654435761) >> (32 - hash_log)) as usize;
        }
        let seq = u64::from_le_bytes(src[p..p + 8].try_into().unwrap());
        ((seq << 24).wrapping_mul(889523592379) >> (64 - hash_log)) as usize
    };
    let rd32 = |p: usize| u32::from_le_bytes(src[p..p + 4].try_into().unwrap());
    let mut table = vec![0u32; 1 << hash_log];
    let mut anchor = 0usize;
    if n >= 13 {
        let mflimit_plus_one = n - MFLIMIT as usize + 1;
        let matchlimit = n - LASTLITERALS as usize;
        let mut ip = 0usize;
        table[hash(ip)] = ip as u32;
        ip += 1;
        let mut forward_h = hash(ip);
        'outer: loop {
            // Find a match.
            let mut forward_ip = ip;
            let mut step = 1usize;
            let mut search_nb = 1u32 << SKIP_TRIGGER;
            let mut m;
            loop {
                let h = forward_h;
                let current = forward_ip;
                let match_index = table[h] as usize;
                ip = forward_ip;
                forward_ip += step;
                step = (search_nb >> SKIP_TRIGGER) as usize;
                search_nb += 1;
                if forward_ip > mflimit_plus_one {
                    break 'outer;
                }
                m = match_index;
                forward_h = hash(forward_ip);
                table[h] = current as u32;
                if !u16_table && match_index + DISTANCE_MAX < current {
                    continue;
                }
                if rd32(m) == rd32(ip) {
                    break;
                }
            }
            // Catch up.
            while ip > anchor && m > 0 && src[ip - 1] == src[m - 1] {
                ip -= 1;
                m -= 1;
            }
            // Literal length, then the literals.
            let lit = ip - anchor;
            let mut token = out.len();
            out.push(0);
            if lit >= 15 {
                out[token] = 15 << 4;
                let mut len = lit - 15;
                while len >= 255 {
                    out.push(255);
                    len -= 255;
                }
                out.push(len as u8);
            } else {
                out[token] = (lit as u8) << 4;
            }
            out.extend_from_slice(&src[anchor..ip]);
            loop {
                // _next_match
                out.extend_from_slice(&((ip - m) as u16).to_le_bytes());
                let mut e = ip + MINMATCH as usize;
                let mut mm = m + MINMATCH as usize;
                while e < matchlimit && src[e] == src[mm] {
                    e += 1;
                    mm += 1;
                }
                let mut code = e - ip - MINMATCH as usize;
                ip = e;
                if code >= 15 {
                    out[token] += 15;
                    code -= 15;
                    while code >= 255 {
                        out.push(255);
                        code -= 255;
                    }
                    out.push(code as u8);
                } else {
                    out[token] += code as u8;
                }
                anchor = ip;
                if ip >= mflimit_plus_one {
                    break 'outer;
                }
                // Fill table, and test next position: first the position
                // after the previous occurrence of ip-1, if 8+ bytes match.
                let h = hash(ip);
                let current = ip;
                let h_prev = hash(ip - 1);
                let prev_index = table[h_prev] as usize;
                table[h_prev] = (current - 1) as u32;
                let ctx_index = prev_index + 1;
                let match_index = if (u16_table || ctx_index + DISTANCE_MAX >= current)
                    && src[ctx_index..ctx_index + 8] == src[ip..ip + 8]
                {
                    ctx_index
                } else {
                    table[h] as usize
                };
                table[h] = current as u32;
                if (u16_table || match_index + DISTANCE_MAX >= current)
                    && rd32(match_index) == rd32(ip)
                {
                    m = match_index;
                    token = out.len();
                    out.push(0);
                    continue;
                }
                break;
            }
            ip += 1;
            forward_h = hash(ip);
        }
    }
    // _last_literals
    let last = n - anchor;
    if last >= 15 {
        out.push(15 << 4);
        let mut acc = last - 15;
        while acc >= 255 {
            out.push(255);
            acc -= 255;
        }
        out.push(acc as u8);
    } else {
        out.push((last as u8) << 4);
    }
    out.extend_from_slice(&src[anchor..]);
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
