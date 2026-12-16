//! CRC-32C (Castagnoli) for WAL records: hardware instructions where present
//! (matches src/port/pg_crc32c_armv8.c, src/port/pg_crc32c_sse42.c), else
//! slicing-by-8 (matches src/port/pg_crc32c_sb8.c). All paths give the same
//! result as the bytewise reference `update_ref`.

const POLY: u32 = 0x82F6_3B78;

/// Slicing-by-8 tables; `T[0]` is the plain bytewise table.
static T: [[u32; 256]; 8] = {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ POLY } else { c >> 1 };
            k += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut j = 1;
    while j < 8 {
        let mut i = 0;
        while i < 256 {
            let p = t[j - 1][i];
            t[j][i] = (p >> 8) ^ t[0][(p & 0xFF) as usize];
            i += 1;
        }
        j += 1;
    }
    t
};

/// Bytewise reference (the test oracle).
pub fn update_ref(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = T[0][((crc ^ b as u32) & 0xFF) as usize] ^ (crc >> 8);
    }
    crc
}

#[allow(clippy::chunks_exact_to_as_chunks)]
fn update_sb8(mut crc: u32, data: &[u8]) -> u32 {
    let mut chunks = data.chunks_exact(8);
    for c in &mut chunks {
        let lo = u32::from_le_bytes([c[0], c[1], c[2], c[3]]) ^ crc;
        let hi = u32::from_le_bytes([c[4], c[5], c[6], c[7]]);
        crc = T[7][(lo & 0xFF) as usize]
            ^ T[6][((lo >> 8) & 0xFF) as usize]
            ^ T[5][((lo >> 16) & 0xFF) as usize]
            ^ T[4][(lo >> 24) as usize]
            ^ T[3][(hi & 0xFF) as usize]
            ^ T[2][((hi >> 8) & 0xFF) as usize]
            ^ T[1][((hi >> 16) & 0xFF) as usize]
            ^ T[0][(hi >> 24) as usize];
    }
    update_ref(crc, chunks.remainder())
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
unsafe fn update_hw(mut crc: u32, data: &[u8]) -> u32 {
    use core::arch::aarch64::{__crc32cb, __crc32cd};
    // SAFETY: u64 is valid for any bytes; align_to splits at alignment.
    let (head, mid, tail) = unsafe { data.align_to::<u64>() };
    for &b in head {
        crc = __crc32cb(crc, b);
    }
    for &w in mid {
        crc = __crc32cd(crc, w);
    }
    for &b in tail {
        crc = __crc32cb(crc, b);
    }
    crc
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
unsafe fn update_hw(crc: u32, data: &[u8]) -> u32 {
    use core::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};
    let mut c = crc as u64;
    // SAFETY: u64 is valid for any bytes; align_to splits at alignment.
    let (head, mid, tail) = unsafe { data.align_to::<u64>() };
    let mut c32 = crc;
    for &b in head {
        c32 = _mm_crc32_u8(c32, b);
    }
    c = c32 as u64;
    for &w in mid {
        c = _mm_crc32_u64(c, w);
    }
    let mut c32 = c as u32;
    for &b in tail {
        c32 = _mm_crc32_u8(c32, b);
    }
    c32
}

/// `COMP_CRC32C`: `crc` (starting at `!0`, finished with `!`) over `data`.
pub fn update(crc: u32, data: &[u8]) -> u32 {
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("crc") {
        // SAFETY: feature checked above.
        return unsafe { update_hw(crc, data) };
    }
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("sse4.2") {
        // SAFETY: feature checked above.
        return unsafe { update_hw(crc, data) };
    }
    update_sb8(crc, data)
}

/// Fast path and slicing-by-8 against the reference (fuzz target, tests).
pub fn check_against_ref(data: &[u8]) {
    let want = update_ref(!0, data);
    assert_eq!(update(!0, data), want);
    assert_eq!(update_sb8(!0, data), want);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_reference() {
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        let buf: Vec<u8> = (0..10_100)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s as u8
            })
            .collect();
        for off in 0..9 {
            for len in (0..300).chain([1000, 4097, 8192, 10_000]) {
                check_against_ref(&buf[off..off + len]);
            }
        }
        // chaining
        let (a, b) = buf.split_at(777);
        assert_eq!(update(update(!0, a), b), update_ref(!0, &buf));
    }

    /// `cargo test -p storage --release throughput -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn throughput() {
        let buf = vec![0xA5u8; 64 << 20];
        for (name, f) in [
            ("ref", update_ref as fn(u32, &[u8]) -> u32),
            ("sb8", update_sb8),
            ("fast", update),
        ] {
            let t = std::time::Instant::now();
            let mut x = 0;
            for _ in 0..4 {
                x ^= f(!0, std::hint::black_box(&buf));
            }
            let gbs = 4.0 * buf.len() as f64 / t.elapsed().as_secs_f64() / 1e9;
            println!("crc32c {name}: {gbs:.2} GB/s ({x})");
        }
    }
}
