//! crypt() and gen_salt(): contrib/pgcrypto/px-crypt.c, crypt-gensalt.c,
//! crypt-des.c, crypt-md5.c, crypt-blowfish.c, crypt-sha.c.

use super::bf_tables;
use ext::errors::report;
use ext::{PgError, error, sqlstate};
use ext::{Result, digest};

const ITOA64: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
const BF_ITOA64: &[u8; 64] = b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

const XDES_ROUNDS: i64 = 29 * 25;
const BF_ROUNDS: i64 = 6;
const SHA_SALT_MAX: usize = 16;
const SHA_ROUNDS_DEFAULT: u32 = 5000;
const SHA_ROUNDS_MIN: i32 = 1000;
const SHA_ROUNDS_MAX: i32 = 999_999_999;

fn invalid_salt() -> PgError {
    error!(sqlstate::INVALID_PARAMETER_VALUE, "invalid salt")
}

/// `px_crypt`: the hash, or `None` where C returns NULL. NOTICEs go to
/// `notices`.
pub fn crypt(pw: &[u8], salt: &[u8], notices: &mut Vec<PgError>) -> Result<Option<Vec<u8>>> {
    // C strings end at a NUL
    let cut = |s: &[u8]| s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())].to_vec();
    let (pw, salt) = (cut(pw), cut(salt));
    let id = |p: &str| salt.starts_with(p.as_bytes());
    if id("$2a$") || id("$2x$") {
        blowfish(&pw, &salt).map(Some)
    } else if id("$2$") {
        Ok(None)
    } else if id("$1$") {
        Ok(Some(md5_crypt(&pw, &salt)))
    } else if id("$5$") || id("$6$") {
        shacrypt(&pw, &salt, notices).map(Some)
    } else {
        des_crypt(&pw, &salt)
    }
}

/// `px_gen_salt` (`rounds` 0 is the default).
pub fn gen_salt(salt_type: &str, rounds: i32) -> Result<String> {
    let fail = |m: &str| error!(sqlstate::INVALID_PARAMETER_VALUE, "gen_salt: %s", m);
    // name, input bytes, default/min/max rounds (default 0: not checked)
    let (name, input_len, def, min, max): (&str, usize, i64, i64, i64) =
        match salt_type.to_ascii_lowercase().as_str() {
            "des" => ("des", 2, 0, 0, 0),
            "md5" => ("md5", 6, 0, 0, 0),
            "xdes" => ("xdes", 3, XDES_ROUNDS, 1, 0xFFFFFF),
            "bf" => ("bf", 16, BF_ROUNDS, 4, 31),
            "sha256crypt" => ("sha256crypt", 16, 5000, 1000, 999_999_999),
            "sha512crypt" => ("sha512crypt", 16, 5000, 1000, 999_999_999),
            _ => return Err(fail("Unknown salt algorithm")),
        };
    let mut rounds = rounds as i64;
    if def != 0 {
        if rounds == 0 {
            rounds = def;
        }
        if rounds < min || rounds > max {
            return Err(fail("Incorrect number of rounds"));
        }
    }
    let mut inp = vec![0u8; input_len];
    ext::uuid::strong_random(&mut inp).map_err(|_| {
        error!(
            sqlstate::INTERNAL_ERROR,
            "could not generate a random number"
        )
    })?;
    // the generators take an unsigned long
    let count = rounds as u64;
    let out = match name {
        "des" if count == 0 || count == 25 => Some(vec![
            ITOA64[(inp[0] & 0x3f) as usize],
            ITOA64[(inp[1] & 0x3f) as usize],
        ]),
        "xdes" if count <= 0xffffff && (count == 0 || count & 1 == 1) => {
            let count = if count == 0 { 725 } else { count };
            let mut o = vec![b'_'];
            o.extend((0..4).map(|i| ITOA64[((count >> (6 * i)) & 0x3f) as usize]));
            o.extend(to64_3(&inp[..3]));
            Some(o)
        }
        "md5" if count == 0 || count == 1000 => {
            let mut o = b"$1$".to_vec();
            o.extend(to64_3(&inp[..3]));
            o.extend(to64_3(&inp[3..6]));
            Some(o)
        }
        "bf" if count == 0 || (4..=31).contains(&count) => {
            let count = if count == 0 { 5 } else { count };
            let mut o = format!("$2a${:02}$", count).into_bytes();
            bf_encode(&mut o, &inp, 16);
            Some(o)
        }
        "sha256crypt" | "sha512crypt" => {
            let magic = if name == "sha256crypt" { 5 } else { 6 };
            let mut o = format!("${}$rounds={}$", magic, count).into_bytes();
            o.extend(inp.iter().map(|b| ITOA64[(b & 0x3f) as usize]));
            Some(o)
        }
        _ => None,
    };
    match out {
        Some(o) => Ok(String::from_utf8(o).expect("ascii")),
        None => Err(fail("Incorrect number of rounds")),
    }
}

/// Four itoa64 characters from three bytes, little endian.
fn to64_3(b: &[u8]) -> impl Iterator<Item = u8> {
    let v = b[0] as u32 | (b[1] as u32) << 8 | (b[2] as u32) << 16;
    (0..4).map(move |i| ITOA64[((v >> (6 * i)) & 0x3f) as usize])
}

/// `_crypt_to64`
fn to64(out: &mut Vec<u8>, mut v: u32, n: usize) {
    for _ in 0..n {
        out.push(ITOA64[(v & 0x3f) as usize]);
        v >>= 6;
    }
}

// ---- md5 (crypt-md5.c) ----

fn md5_crypt(pw: &[u8], salt: &[u8]) -> Vec<u8> {
    let magic = b"$1$";
    let sp = salt.strip_prefix(&magic[..]).unwrap_or(salt);
    // up to the first '$', max 8 chars
    let sl = sp.iter().take(8).take_while(|&&c| c != b'$').count();
    let sp = &sp[..sl];

    let mut fin = digest::md5(&[pw, sp, pw].concat());
    let mut ctx = [pw, magic, sp].concat();
    let mut pl = pw.len() as isize;
    while pl > 0 {
        ctx.extend_from_slice(&fin[..pl.min(16) as usize]);
        pl -= 16;
    }
    // `final` is zeroed here, then the weird bit loop
    let mut i = pw.len();
    while i != 0 {
        ctx.push(if i & 1 == 1 { 0 } else { pw[0] });
        i >>= 1;
    }
    let mut out = [&magic[..], sp, b"$"].concat();
    fin = digest::md5(&ctx);
    for i in 0..1000 {
        let mut c = Vec::new();
        c.extend_from_slice(if i & 1 == 1 { pw } else { &fin });
        if i % 3 != 0 {
            c.extend_from_slice(sp);
        }
        if i % 7 != 0 {
            c.extend_from_slice(pw);
        }
        c.extend_from_slice(if i & 1 == 1 { &fin } else { pw });
        fin = digest::md5(&c);
    }
    let f = |i: usize| fin[i] as u32;
    to64(&mut out, f(0) << 16 | f(6) << 8 | f(12), 4);
    to64(&mut out, f(1) << 16 | f(7) << 8 | f(13), 4);
    to64(&mut out, f(2) << 16 | f(8) << 8 | f(14), 4);
    to64(&mut out, f(3) << 16 | f(9) << 8 | f(15), 4);
    to64(&mut out, f(4) << 16 | f(10) << 8 | f(5), 4);
    to64(&mut out, f(11), 2);
    out
}

// ---- sha256crypt / sha512crypt (crypt-sha.c) ----

/// `strtoint(s, &endp, 10)`: the value and the rest of the string.
fn strtoint(s: &[u8]) -> (i32, &[u8]) {
    let mut i = 0;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
        i += 1;
    }
    let neg = s.get(i) == Some(&b'-');
    if matches!(s.get(i), Some(b'-' | b'+')) {
        i += 1;
    }
    let start = i;
    let mut v: i64 = 0;
    while i < s.len() && s[i].is_ascii_digit() {
        v = (v * 10 + (s[i] - b'0') as i64).min(1 << 40);
        i += 1;
    }
    if i == start {
        return (0, s); // no digits: endp is the start
    }
    let v = if neg { -v } else { v };
    (v.clamp(i32::MIN as i64, i32::MAX as i64) as i32, &s[i..])
}

fn contains(h: &[u8], n: &[u8]) -> bool {
    h.windows(n.len()).any(|w| w == n)
}

fn shacrypt(pw: &[u8], salt: &[u8], notices: &mut Vec<PgError>) -> Result<Vec<u8>> {
    let sha512 = salt[1] == b'6';
    let hash = |v: &[u8]| -> Vec<u8> {
        if sha512 {
            digest::sha512(v)
        } else {
            digest::sha256(v)
        }
    };
    let buf_size = if sha512 { 64 } else { 32 };
    let len = pw.len();
    let mut rem = &salt[3..];
    let mut rounds = SHA_ROUNDS_DEFAULT;
    let mut rounds_custom = false;
    if let Some(num) = rem.strip_prefix(b"rounds=") {
        let (mut srounds, endp) = strtoint(num);
        if endp.first() != Some(&b'$') {
            return Err(error!(
                sqlstate::SYNTAX_ERROR,
                "could not parse salt options"
            ));
        }
        rem = &endp[1..];
        if srounds > SHA_ROUNDS_MAX {
            notices.push(report!(
                Notice,
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                "rounds=%d exceeds maximum supported value (%d), using %d instead",
                srounds,
                SHA_ROUNDS_MAX,
                SHA_ROUNDS_MAX
            ));
            srounds = SHA_ROUNDS_MAX;
        } else if srounds < SHA_ROUNDS_MIN {
            notices.push(report!(
                Notice,
                sqlstate::NUMERIC_VALUE_OUT_OF_RANGE,
                "rounds=%d is below supported value (%d), using %d instead",
                srounds,
                SHA_ROUNDS_MIN,
                SHA_ROUNDS_MIN
            ));
            srounds = SHA_ROUNDS_MIN;
        }
        rounds = srounds as u32;
        rounds_custom = true;
    }
    let mut out = if sha512 {
        b"$6$".to_vec()
    } else {
        b"$5$".to_vec()
    };
    if rounds_custom {
        out.extend(format!("rounds={}$", rounds).bytes());
    }
    // the decoded salt: itoa64 characters up to the first '$' after some
    // salt bytes, at most 16 bytes examined
    let mut dsalt = Vec::new();
    for (k, &c) in rem.iter().take(SHA_SALT_MAX).enumerate() {
        if contains(rem, b"$5$") || contains(rem, b"$6$") {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "bogus magic byte found in salt string"
            ));
        }
        if contains(rem, b"rounds=") {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "invalid rounds option specified in salt string"
            ));
        }
        if c != b'$' {
            if ITOA64.contains(&c) {
                dsalt.push(c);
            } else {
                let bad = String::from_utf8_lossy(&rem[k..])
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_string();
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid character in salt string: \"%s\"", bad
                ));
            }
        } else if !dsalt.is_empty() {
            break;
        }
    }
    let salt_len = dsalt.len();
    out.extend_from_slice(&dsalt);
    // (the C hashes the raw salt text in some steps, the decoded one in others)
    let raw_salt = &rem[..salt_len.min(rem.len())];

    let sha_b = hash(&[pw, raw_salt, pw].concat());
    let mut a = [pw, &dsalt[..]].concat();
    let mut block = len;
    while block > buf_size {
        a.extend_from_slice(&sha_b[..buf_size]);
        block -= buf_size;
    }
    a.extend_from_slice(&sha_b[..block]);
    let mut block = len;
    while block != 0 {
        if block & 1 == 1 {
            a.extend_from_slice(&sha_b[..buf_size]);
        } else {
            a.extend_from_slice(pw);
        }
        block >>= 1;
    }
    let mut sha_buf = hash(&a);
    let dp = hash(&pw.repeat(len));
    let seq = |n: usize, d: &[u8]| -> Vec<u8> {
        let mut v = Vec::with_capacity(n);
        while v.len() < n {
            let take = (n - v.len()).min(buf_size);
            v.extend_from_slice(&d[..take]);
        }
        v
    };
    let p_bytes = seq(len, &dp);
    let ds = hash(&raw_salt.repeat(16 + sha_buf[0] as usize));
    let s_bytes = seq(salt_len, &ds);
    for block in 0..rounds {
        let mut c = Vec::new();
        c.extend_from_slice(if block & 1 == 1 { &p_bytes } else { &sha_buf });
        if block % 3 != 0 {
            c.extend_from_slice(&s_bytes);
        }
        if block % 7 != 0 {
            c.extend_from_slice(&p_bytes);
        }
        c.extend_from_slice(if block & 1 == 1 { &sha_buf } else { &p_bytes });
        sha_buf = hash(&c);
    }
    out.push(b'$');
    let b = &sha_buf;
    let mut g = |b2: u8, b1: u8, b0: u8, n: usize| {
        to64(
            &mut out,
            (b2 as u32) << 16 | (b1 as u32) << 8 | b0 as u32,
            n,
        )
    };
    if !sha512 {
        const T: [(usize, usize, usize); 10] = [
            (0, 10, 20),
            (21, 1, 11),
            (12, 22, 2),
            (3, 13, 23),
            (24, 4, 14),
            (15, 25, 5),
            (6, 16, 26),
            (27, 7, 17),
            (18, 28, 8),
            (9, 19, 29),
        ];
        for (x, y, z) in T {
            g(b[x], b[y], b[z], 4);
        }
        g(0, b[31], b[30], 3);
    } else {
        const T: [(usize, usize, usize); 21] = [
            (0, 21, 42),
            (22, 43, 1),
            (44, 2, 23),
            (3, 24, 45),
            (25, 46, 4),
            (47, 5, 26),
            (6, 27, 48),
            (28, 49, 7),
            (50, 8, 29),
            (9, 30, 51),
            (31, 52, 10),
            (53, 11, 32),
            (12, 33, 54),
            (34, 55, 13),
            (56, 14, 35),
            (15, 36, 57),
            (37, 58, 16),
            (59, 17, 38),
            (18, 39, 60),
            (40, 61, 19),
            (62, 20, 41),
        ];
        for (x, y, z) in T {
            g(b[x], b[y], b[z], 4);
        }
        g(0, 0, b[63], 2);
    }
    Ok(out)
}

// ---- blowfish (crypt-blowfish.c) ----

/// `BF_encode`: `size` bytes as 6-bit groups, no padding.
fn bf_encode(out: &mut Vec<u8>, src: &[u8], size: usize) {
    let src = &src[..size];
    let mut i = 0;
    loop {
        let c1 = src[i] as usize;
        i += 1;
        out.push(BF_ITOA64[c1 >> 2]);
        let c1 = (c1 & 0x03) << 4;
        if i >= size {
            out.push(BF_ITOA64[c1]);
            break;
        }
        let c2 = src[i] as usize;
        i += 1;
        out.push(BF_ITOA64[c1 | (c2 >> 4)]);
        let c1 = (c2 & 0x0f) << 2;
        if i >= size {
            out.push(BF_ITOA64[c1]);
            break;
        }
        let c2 = src[i] as usize;
        i += 1;
        out.push(BF_ITOA64[c1 | (c2 >> 6)]);
        out.push(BF_ITOA64[c2 & 0x3f]);
        if i >= size {
            break;
        }
    }
}

/// `BF_decode` of 16 bytes (22 characters); `None` on a bad character.
fn bf_decode(src: &[u8]) -> Option<[u8; 16]> {
    let a = |c: Option<&u8>| {
        BF_ITOA64
            .iter()
            .position(|&x| Some(&x) == c)
            .map(|p| p as u8)
    };
    let mut dst = [0u8; 16];
    let (mut d, mut s) = (0, 0);
    loop {
        let c1 = a(src.get(s))?;
        let c2 = a(src.get(s + 1))?;
        s += 2;
        dst[d] = (c1 << 2) | ((c2 & 0x30) >> 4);
        d += 1;
        if d >= 16 {
            break;
        }
        let c3 = a(src.get(s))?;
        s += 1;
        dst[d] = ((c2 & 0x0f) << 4) | ((c3 & 0x3c) >> 2);
        d += 1;
        if d >= 16 {
            break;
        }
        let c4 = a(src.get(s))?;
        s += 1;
        dst[d] = ((c3 & 0x03) << 6) | c4;
        d += 1;
        if d >= 16 {
            break;
        }
    }
    Some(dst)
}

struct Bf {
    s: [[u32; 256]; 4],
    p: [u32; 18],
}

impl Bf {
    /// `BF_ENCRYPT` on one block.
    fn encrypt(&self, mut l: u32, mut r: u32) -> (u32, u32) {
        let f = |x: u32| {
            ((self.s[0][(x >> 24) as usize].wrapping_add(self.s[1][((x >> 16) & 0xff) as usize]))
                ^ self.s[2][((x >> 8) & 0xff) as usize])
                .wrapping_add(self.s[3][(x & 0xff) as usize])
        };
        l ^= self.p[0];
        for i in (0..16).step_by(2) {
            r ^= f(l) ^ self.p[i + 1];
            l ^= f(r) ^ self.p[i + 2];
        }
        (r ^ self.p[17], l)
    }

    /// `BF_body`: re-encrypt P and S in place.
    fn body(&mut self) {
        let (mut l, mut r) = (0, 0);
        for i in (0..18).step_by(2) {
            (l, r) = self.encrypt(l, r);
            self.p[i] = l;
            self.p[i + 1] = r;
        }
        for i in 0..4 {
            for j in (0..256).step_by(2) {
                (l, r) = self.encrypt(l, r);
                self.s[i][j] = l;
                self.s[i][j + 1] = r;
            }
        }
    }
}

fn blowfish(key: &[u8], st: &[u8]) -> Result<Vec<u8>> {
    if st.len() < 29 {
        return Err(invalid_salt());
    }
    if st[0] != b'$'
        || st[1] != b'2'
        || (st[2] != b'a' && st[2] != b'x')
        || st[3] != b'$'
        || !(b'0'..=b'3').contains(&st[4])
        || !st[5].is_ascii_digit()
        || (st[4] == b'3' && st[5] > b'1')
        || st[6] != b'$'
    {
        return Err(invalid_salt());
    }
    let log = ((st[4] - b'0') * 10 + (st[5] - b'0')) as u32;
    let mut count = 1u32 << log;
    let salt_bytes = match bf_decode(&st[7..]) {
        Some(b) if count >= 16 => b,
        _ => return Err(invalid_salt()),
    };
    // BF_swap on little-endian hardware: the words are big-endian reads
    let salt: [u32; 4] = std::array::from_fn(|i| {
        u32::from_be_bytes(salt_bytes[4 * i..4 * i + 4].try_into().unwrap())
    });
    // BF_set_key ($2x$ keeps the sign-extension bug of old crypt_blowfish)
    let sign_bug = st[2] == b'x';
    let mut expanded = [0u32; 18];
    let mut bf = Bf {
        s: bf_tables::S,
        p: [0; 18],
    };
    let mut pos = 0usize;
    for (i, ex) in expanded.iter_mut().enumerate() {
        let mut tmp = 0u32;
        for _ in 0..4 {
            let c = key.get(pos).copied().unwrap_or(0);
            tmp <<= 8;
            tmp |= if sign_bug {
                c as i8 as i32 as u32
            } else {
                c as u32
            };
            pos = if pos >= key.len() { 0 } else { pos + 1 };
        }
        *ex = tmp;
        bf.p[i] = bf_tables::P[i] ^ tmp;
    }
    let (mut l, mut r) = (0u32, 0u32);
    for i in (0..18).step_by(2) {
        l ^= salt[i & 2];
        r ^= salt[(i & 2) + 1];
        (l, r) = bf.encrypt(l, r);
        bf.p[i] = l;
        bf.p[i + 1] = r;
    }
    for i in 0..4 {
        for j in (0..256).step_by(4) {
            l ^= salt[2];
            r ^= salt[3];
            (l, r) = bf.encrypt(l, r);
            bf.s[i][j] = l;
            bf.s[i][j + 1] = r;
            l ^= salt[0];
            r ^= salt[1];
            (l, r) = bf.encrypt(l, r);
            bf.s[i][j + 2] = l;
            bf.s[i][j + 3] = r;
        }
    }
    loop {
        for (p, e) in bf.p.iter_mut().zip(&expanded) {
            *p ^= e;
        }
        bf.body();
        for i in 0..18 {
            bf.p[i] ^= salt[i & 3];
        }
        bf.body();
        count -= 1;
        if count == 0 {
            break;
        }
    }
    const MAGIC: [u32; 6] = [
        0x4F727068, 0x65616E42, 0x65686F6C, 0x64657253, 0x63727944, 0x6F756274,
    ];
    let mut output = [0u32; 6];
    for i in (0..6).step_by(2) {
        let (mut l, mut r) = (MAGIC[i], MAGIC[i + 1]);
        for _ in 0..64 {
            (l, r) = bf.encrypt(l, r);
        }
        output[i] = l;
        output[i + 1] = r;
    }
    let mut out = st[..28].to_vec();
    // the last salt character keeps only its top two bits
    let atoi = BF_ITOA64.iter().position(|&x| x == st[28]).unwrap_or(64);
    out.push(BF_ITOA64[atoi & 0x30]);
    // bug compatible: only 23 of the 24 bytes are encoded
    let bytes: Vec<u8> = output.iter().flat_map(|w| w.to_be_bytes()).collect();
    bf_encode(&mut out, &bytes, 23);
    Ok(out)
}

// ---- DES (crypt-des.c) ----
// ponytail: a bitwise DES with the tables of the FreeSec original and none
// of its lookup masks; xdes with counts in the millions is slow. Precompute
// the masks as the C does if that matters.

const IP: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
    64, 56, 48, 40, 32, 24, 16, 8, 57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61,
    53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];
const KEY_PERM: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60,
    52, 44, 36, 63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29,
    21, 13, 5, 28, 20, 12, 4,
];
const KEY_SHIFTS: [u8; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const COMP_PERM: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2, 41, 52,
    31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];
const PBOX: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19,
    13, 30, 6, 22, 11, 4, 25,
];
const SBOX: [u8; 512] = [
    14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7, 0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11,
    9, 5, 3, 8, 4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0, 15, 12, 8, 2, 4, 9, 1, 7, 5,
    11, 3, 14, 10, 0, 6, 13, 15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10, 3, 13, 4, 7, 15,
    2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5, 0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15, 13,
    8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9, 10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11,
    4, 2, 8, 13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1, 13, 6, 4, 9, 8, 15, 3, 0, 11, 1,
    2, 12, 5, 10, 14, 7, 1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12, 7, 13, 14, 3, 0, 6,
    9, 10, 1, 2, 8, 5, 11, 12, 4, 15, 13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9, 10, 6,
    9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4, 3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7,
    2, 14, 2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9, 14, 11, 2, 12, 4, 7, 13, 1, 5, 0,
    15, 10, 3, 9, 8, 6, 4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14, 11, 8, 12, 7, 1, 14,
    2, 13, 6, 15, 0, 9, 10, 4, 5, 3, 12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11, 10, 15,
    4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8, 9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13,
    11, 6, 4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13, 4, 11, 2, 14, 15, 0, 8, 13, 3, 12,
    9, 7, 5, 10, 6, 1, 13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6, 1, 4, 11, 13, 12, 3,
    7, 14, 10, 15, 6, 8, 0, 5, 9, 2, 6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12, 13, 2,
    8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7, 1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14,
    9, 2, 7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8, 2, 1, 14, 7, 4, 10, 8, 13, 15, 12,
    9, 0, 3, 5, 6, 11,
];

/// Bits `table` (1-based from the MSB of an `in_bits`-bit value) of `x`.
fn permute(x: u64, in_bits: u32, table: &[u8]) -> u64 {
    table
        .iter()
        .fold(0, |o, &t| (o << 1) | ((x >> (in_bits - t as u32)) & 1))
}

struct Des {
    keys: [u64; 16],
    saltmask: u32,
}

impl Des {
    /// `des_setkey`, with the salt off.
    fn new(key: [u8; 8]) -> Des {
        let cd = permute(u64::from_be_bytes(key), 64, &KEY_PERM);
        let (c, d) = (cd >> 28, cd & 0xfff_ffff);
        let rot = |v: u64, n: u32| ((v << n) | (v >> (28 - n))) & 0xfff_ffff;
        let mut keys = [0; 16];
        let mut shifts = 0;
        for (r, k) in keys.iter_mut().enumerate() {
            shifts += KEY_SHIFTS[r] as u32;
            *k = permute(rot(c, shifts) << 28 | rot(d, shifts), 56, &COMP_PERM);
        }
        Des { keys, saltmask: 0 }
    }

    /// `setup_salt`: salt bit i swaps E-box outputs i and i + 24.
    fn salt(&mut self, salt: u32) {
        self.saltmask = (0..24)
            .filter(|i| salt >> i & 1 == 1)
            .fold(0, |m, i| m | 1 << (23 - i));
    }

    fn f(&self, r: u32, k: u64) -> u32 {
        // E: six bits per group, from four input bits and the neighbours
        let mut e = 0u64;
        for i in 0..48 {
            let pos = (4 * (i / 6) + i % 6 + 31) % 32 + 1;
            e = (e << 1) | ((r >> (32 - pos)) & 1) as u64;
        }
        let (mut l, mut rr) = ((e >> 24) as u32, (e & 0xff_ffff) as u32);
        let sw = (l ^ rr) & self.saltmask;
        l ^= sw;
        rr ^= sw;
        let x = ((l as u64) << 24 | rr as u64) ^ k;
        let mut out = 0u64;
        for j in 0..8 {
            let six = ((x >> (42 - 6 * j)) & 0x3f) as usize;
            let row = ((six >> 4) & 2) | (six & 1);
            out = (out << 4) | SBOX[64 * j + row * 16 + ((six >> 1) & 0xf)] as u64;
        }
        permute(out, 32, &PBOX) as u32
    }

    /// `do_des` encrypting `count` times; `None` for a zero count.
    fn run(&self, block: u64, count: u32) -> Option<u64> {
        if count == 0 {
            return None;
        }
        let ip = permute(block, 64, &IP);
        let (mut l, mut r) = ((ip >> 32) as u32, ip as u32);
        for _ in 0..count {
            for k in &self.keys {
                let f = self.f(r, *k) ^ l;
                l = r;
                r = f;
            }
            (l, r) = (r, l);
        }
        // the final permutation, the inverse of IP
        let pre = (l as u64) << 32 | r as u64;
        let mut out = 0u64;
        for (src, &t) in IP.iter().enumerate() {
            out |= ((pre >> (63 - src)) & 1) << (64 - t as u32);
        }
        Some(out)
    }
}

fn ascii_to_bin(ch: u8) -> u32 {
    match ch {
        b'a'..=b'z' => (ch - b'a') as u32 + 38,
        b'A'..=b'Z' => (ch - b'A') as u32 + 12,
        b'.'..=b'9' => (ch - b'.') as u32,
        _ => 0,
    }
}

fn des_crypt(key: &[u8], setting: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut kb = [0u8; 8];
    for (q, b) in kb.iter_mut().enumerate() {
        *b = key.get(q).map_or(0, |c| c << 1);
    }
    let mut rest = key.get(8..).unwrap_or(&[]);
    let mut des = Des::new(kb);
    let (count, salt, mut out);
    if setting.first() == Some(&b'_') {
        // "extended crypt": all of the key is used
        if setting.len() < 9 {
            return Err(invalid_salt());
        }
        count = (1..5).fold(0u32, |c, i| c | ascii_to_bin(setting[i]) << ((i - 1) * 6));
        salt = (5..9).fold(0u32, |c, i| c | ascii_to_bin(setting[i]) << ((i - 5) * 6));
        while !rest.is_empty() {
            // encrypt the key with itself, XOR the next 8 characters
            kb = des.run(u64::from_be_bytes(kb), 1).unwrap().to_be_bytes();
            for (q, c) in rest.iter().take(8).enumerate() {
                kb[q] ^= c << 1;
            }
            rest = rest.get(8..).unwrap_or(&[]);
            des = Des::new(kb);
        }
        out = setting[..9].to_vec();
    } else {
        count = 25;
        if setting.len() < 2 {
            return Err(invalid_salt());
        }
        salt = ascii_to_bin(setting[1]) << 6 | ascii_to_bin(setting[0]);
        out = setting[..2].to_vec();
    }
    des.salt(salt);
    let Some(o) = des.run(0, count) else {
        return Ok(None);
    };
    let (r0, r1) = ((o >> 32) as u32, o as u32);
    let enc = |out: &mut Vec<u8>, l: u32, n: usize| {
        for s in (0..n).rev() {
            out.push(ITOA64[((l >> (6 * s)) & 0x3f) as usize]);
        }
    };
    enc(&mut out, r0 >> 8, 4);
    enc(&mut out, (r0 << 16) | ((r1 >> 16) & 0xffff), 4);
    enc(&mut out, r1 << 2, 3);
    Ok(Some(out))
}
