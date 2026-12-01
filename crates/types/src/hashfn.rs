//! Bob Jenkins' lookup3 hash, as `hash_bytes` / `hash_bytes_extended` in
//! src/common/hashfn.c (little-endian), so hash values match stock.

fn mix(a: &mut u32, b: &mut u32, c: &mut u32) {
    *a = a.wrapping_sub(*c);
    *a ^= c.rotate_left(4);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= a.rotate_left(6);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= b.rotate_left(8);
    *b = b.wrapping_add(*a);
    *a = a.wrapping_sub(*c);
    *a ^= c.rotate_left(16);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= a.rotate_left(19);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= b.rotate_left(4);
    *b = b.wrapping_add(*a);
}

fn finish(a: &mut u32, b: &mut u32, c: &mut u32) {
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(14));
    *a ^= *c;
    *a = a.wrapping_sub(c.rotate_left(11));
    *b ^= *a;
    *b = b.wrapping_sub(a.rotate_left(25));
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(16));
    *a ^= *c;
    *a = a.wrapping_sub(c.rotate_left(4));
    *b ^= *a;
    *b = b.wrapping_sub(a.rotate_left(14));
    *c ^= *b;
    *c = c.wrapping_sub(b.rotate_left(24));
}

fn word(k: &[u8]) -> u32 {
    let mut w = [0u8; 4];
    w[..k.len()].copy_from_slice(k);
    u32::from_le_bytes(w)
}

/// Shared body; `seed` perturbs the state first when nonzero.
fn hash(k: &[u8], seed: u64) -> (u32, u32) {
    let init = 0x9e3779b9u32
        .wrapping_add(k.len() as u32)
        .wrapping_add(3923095);
    let (mut a, mut b, mut c) = (init, init, init);
    if seed != 0 {
        a = a.wrapping_add((seed >> 32) as u32);
        b = b.wrapping_add(seed as u32);
        mix(&mut a, &mut b, &mut c);
    }
    let mut k = k;
    while k.len() >= 12 {
        a = a.wrapping_add(word(&k[0..4]));
        b = b.wrapping_add(word(&k[4..8]));
        c = c.wrapping_add(word(&k[8..12]));
        mix(&mut a, &mut b, &mut c);
        k = &k[12..];
    }
    // The tail: the lowest byte of c is reserved for the length.
    let n = k.len();
    a = a.wrapping_add(word(&k[..n.min(4)]));
    if n > 4 {
        b = b.wrapping_add(word(&k[4..n.min(8)]));
    }
    if n > 8 {
        c = c.wrapping_add(word(&k[8..n]) << 8);
    }
    finish(&mut a, &mut b, &mut c);
    (b, c)
}

/// `hash_bytes` (`hash_any`)
pub fn hash_bytes(k: &[u8]) -> u32 {
    hash(k, 0).1
}

/// `hash_bytes_extended` (`hash_any_extended`)
pub fn hash_bytes_extended(k: &[u8], seed: u64) -> u64 {
    let (b, c) = hash(k, seed);
    ((b as u64) << 32) | c as u64
}
