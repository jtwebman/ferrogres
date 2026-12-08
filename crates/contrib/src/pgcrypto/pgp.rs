//! contrib/pgcrypto's PGP functions: pgp.c, pgp-cfb.c, pgp-s2k.c,
//! pgp-armor.c, pgp-encrypt.c, pgp-decrypt.c, pgp-compress.c, pgp-pubkey.c,
//! pgp-pubenc.c, pgp-pubdec.c, pgp-info.c, pgp-mpi*.c and the wrappers of
//! pgp-pgsql.c.
//!
//! The upstream push/pull filter chains are replaced by whole buffers: a
//! packet's content is read into a [`Rd`] and parsed from there, and the
//! encrypter builds its packets bottom-up. The error codes, their order and
//! the `debug=1` notices follow upstream.
//
// ponytail: Blowfish and CAST5 (OpenSSL's legacy provider, absent in stock)
// fail at the first block like stock; Twofish and RIPEMD160 are unsupported;
// unicode-mode does no recoding (the database is assumed UTF8).

use super::{Block, new_block};
use ext::errors::report;
use ext::{Datum, Result, digest};
use ext::{PgError, error, sqlstate};
use miniz_oxide::deflate::{compress_to_vec, compress_to_vec_zlib};
use miniz_oxide::inflate::{decompress_to_vec, decompress_to_vec_zlib};
use num_bigint::BigUint;
use sha1::Digest as _;

type R<T> = std::result::Result<T, PgError>;

// ---- errors (px.c px_strerror texts) ----

fn px(m: &'static str) -> PgError {
    error!(sqlstate::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION, "%s", m)
}
fn corrupt() -> PgError {
    px("Wrong key or corrupt data")
}
fn corrupt_armor() -> PgError {
    px("Corrupt ascii-armor")
}
fn arg_err() -> PgError {
    px("Illegal argument to function")
}
fn bug() -> PgError {
    px("pgcrypto bug")
}
fn unsupported_cipher() -> PgError {
    px("Unsupported cipher algorithm")
}
fn unsupported_hash() -> PgError {
    px("Unsupported digest algorithm")
}
fn math_failed() -> PgError {
    px("Math operation failed")
}
fn no_random() -> PgError {
    error!(
        sqlstate::INTERNAL_ERROR,
        "could not generate a random number"
    )
}
fn random(buf: &mut [u8]) -> R<()> {
    ext::uuid::strong_random(buf).map_err(|_| no_random())
}

// ---- debug notices (px_debug) ----

#[derive(Default)]
struct Dbg {
    on: bool,
    notices: Vec<PgError>,
}

impl Dbg {
    fn log(&mut self, m: String) {
        if self.on {
            self.notices.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "dbg: %s",
                m
            ));
        }
    }
}

// ---- constants (pgp.h) ----

const S2K_SIMPLE: u8 = 0;
const S2K_SALTED: u8 = 1;
const S2K_ISALTED: u8 = 3;

const PKT_PUBENCRYPTED_SESSKEY: u8 = 1;
const PKT_SIGNATURE: u8 = 2;
const PKT_SYMENCRYPTED_SESSKEY: u8 = 3;
const PKT_SECRET_KEY: u8 = 5;
const PKT_PUBLIC_KEY: u8 = 6;
const PKT_SECRET_SUBKEY: u8 = 7;
const PKT_COMPRESSED_DATA: u8 = 8;
const PKT_SYMENCRYPTED_DATA: u8 = 9;
const PKT_MARKER: u8 = 10;
const PKT_LITERAL_DATA: u8 = 11;
const PKT_TRUST: u8 = 12;
const PKT_USER_ID: u8 = 13;
const PKT_PUBLIC_SUBKEY: u8 = 14;
const PKT_USER_ATTR: u8 = 17;
const PKT_SYMENCRYPTED_DATA_MDC: u8 = 18;
const PKT_MDC: u8 = 19;
const PKT_PRIV_61: u8 = 61;

const PUB_RSA_ENCRYPT_SIGN: u8 = 1;
const PUB_RSA_ENCRYPT: u8 = 2;
const PUB_RSA_SIGN: u8 = 3;
const PUB_ELG_ENCRYPT: u8 = 16;
const PUB_DSA_SIGN: u8 = 17;

const SYM_DES3: i32 = 2;
const SYM_CAST5: i32 = 3;
const SYM_BLOWFISH: i32 = 4;
const SYM_AES_128: i32 = 7;
const SYM_AES_192: i32 = 8;
const SYM_AES_256: i32 = 9;
const SYM_TWOFISH: i32 = 10;

const COMPR_ZIP: i32 = 1;
const COMPR_ZLIB: i32 = 2;
const COMPR_BZIP2: i32 = 3;

const DIGEST_MD5: i32 = 1;
const DIGEST_SHA1: i32 = 2;
const DIGEST_RIPEMD160: i32 = 3;
const DIGEST_SHA256: i32 = 8;
const DIGEST_SHA384: i32 = 9;
const DIGEST_SHA512: i32 = 10;

const MAX_KEY: usize = 32;
const MAX_CHUNK: u64 = 16 * 1024 * 1024;

/// `s2k_decode_count`
fn s2k_decode_count(c: u8) -> u32 {
    (16 + (c as u32 & 15)) << ((c >> 4) + 6)
}

// pgp.c: the digest and cipher tables

const DIGESTS: &[(&str, i32)] = &[
    ("md5", DIGEST_MD5),
    ("sha1", DIGEST_SHA1),
    ("sha-1", DIGEST_SHA1),
    ("ripemd160", DIGEST_RIPEMD160),
    ("sha256", DIGEST_SHA256),
    ("sha384", DIGEST_SHA384),
    ("sha512", DIGEST_SHA512),
];

/// name, code, key bytes, block bytes
const CIPHERS: &[(&str, i32, usize, usize)] = &[
    ("3des", SYM_DES3, 24, 8),
    ("cast5", SYM_CAST5, 16, 8),
    ("bf", SYM_BLOWFISH, 16, 8),
    ("blowfish", SYM_BLOWFISH, 16, 8),
    ("aes", SYM_AES_128, 16, 16),
    ("aes128", SYM_AES_128, 16, 16),
    ("aes192", SYM_AES_192, 24, 16),
    ("aes256", SYM_AES_256, 32, 16),
    ("twofish", SYM_TWOFISH, 32, 16),
];

fn cipher_info(code: i32) -> Option<&'static (&'static str, i32, usize, usize)> {
    CIPHERS.iter().find(|c| c.1 == code)
}
fn cipher_code(name: &str) -> Option<i32> {
    CIPHERS
        .iter()
        .find(|c| c.0.eq_ignore_ascii_case(name))
        .map(|c| c.1)
}
fn digest_code(name: &str) -> Option<i32> {
    DIGESTS
        .iter()
        .find(|c| c.0.eq_ignore_ascii_case(name))
        .map(|c| c.1)
}
fn cipher_key_size(code: i32) -> usize {
    cipher_info(code).map_or(0, |c| c.2)
}
fn cipher_block_size(code: i32) -> usize {
    cipher_info(code).map_or(0, |c| c.3)
}

/// `pgp_load_digest` + one-shot hashing.
fn hash(code: i32, data: &[u8]) -> R<Vec<u8>> {
    Ok(match code {
        DIGEST_MD5 => digest::md5(data).to_vec(),
        DIGEST_SHA1 => sha1::Sha1::digest(data).to_vec(),
        DIGEST_SHA256 => digest::sha256(data),
        DIGEST_SHA384 => digest::sha384(data),
        DIGEST_SHA512 => digest::sha512(data),
        DIGEST_RIPEMD160 => return Err(unsupported_hash()),
        _ => return Err(corrupt()),
    })
}
fn sha1(data: &[u8]) -> Vec<u8> {
    sha1::Sha1::digest(data).to_vec()
}

// ---- CFB (pgp-cfb.c) ----

struct Cfb {
    /// None: OpenSSL's legacy-provider ciphers, which fail on first use
    blk: Option<Block>,
    bs: usize,
    pos: usize,
    block_no: u32,
    resync: bool,
    ignore: bool,
    fr: [u8; 32],
    fre: [u8; 32],
    encbuf: [u8; 32],
}

impl Cfb {
    /// `pgp_cfb_create`
    fn new(algo: i32, key: &[u8], resync: bool, iv: Option<&[u8]>, ignore: bool) -> R<Cfb> {
        let Some(&(_, _, _, bs)) = cipher_info(algo) else {
            return Err(corrupt());
        };
        let blk = match algo {
            SYM_TWOFISH => return Err(unsupported_cipher()),
            SYM_CAST5 => None,
            SYM_BLOWFISH => {
                if key.len() > 16 {
                    return Err(px("Key was too big"));
                }
                None
            }
            SYM_DES3 => Some(new_block(false, key)),
            _ => {
                if key.len() > 32 {
                    return Err(px("Key was too big"));
                }
                Some(new_block(true, key))
            }
        };
        let mut c = Cfb {
            blk,
            bs,
            pos: 0,
            block_no: 0,
            resync,
            ignore,
            fr: [0; 32],
            fre: [0; 32],
            encbuf: [0; 32],
        };
        if let Some(iv) = iv {
            c.fr[..bs].copy_from_slice(&iv[..bs]);
        }
        Ok(c)
    }

    fn xor(&mut self, data: &[u8], enc: bool, out: &mut Vec<u8>) {
        for &b in data {
            let o = self.fre[self.pos] ^ b;
            self.encbuf[self.pos] = if enc { o } else { b };
            out.push(o);
            self.pos += 1;
        }
    }

    /// The `mix_*` functions: returns the bytes consumed (upstream returns
    /// the remainder when block 2 is cut short).
    fn mix(&mut self, data: &[u8], enc: bool, out: &mut Vec<u8>) -> usize {
        let mut used = 0;
        if self.resync && self.block_no == 2 {
            used = (2 - self.pos).min(data.len());
            self.xor(&data[..used], enc, out);
            if self.pos == 2 {
                let (bs, eb) = (self.bs, self.encbuf);
                self.fr[..bs - 2].copy_from_slice(&eb[2..bs]);
                self.fr[bs - 2..bs].copy_from_slice(&eb[..2]);
                self.pos = 0;
                return used;
            }
        }
        self.xor(&data[used..], enc, out);
        data.len() - used
    }

    /// `cfb_process`
    fn process(&mut self, mut data: &[u8], enc: bool) -> R<Vec<u8>> {
        let mut out = Vec::with_capacity(data.len());
        let bs = self.bs;
        while !data.is_empty() && self.pos > 0 {
            let n = (bs - self.pos).min(data.len());
            let n = self.mix(&data[..n], enc, &mut out);
            data = &data[n..];
            if self.pos == bs {
                self.fr = self.encbuf;
                self.pos = 0;
            }
        }
        while !data.is_empty() {
            match &self.blk {
                Some(b) => {
                    let mut t = self.fr;
                    b.enc(&mut t[..bs]);
                    self.fre = t;
                }
                // CVE-2026-14663: failures are fatal unless ignored on decrypt
                None if enc || !self.ignore => {
                    return Err(error!(
                        sqlstate::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION,
                        "encrypt error: %s", "Cipher cannot be initialized"
                    ));
                }
                None => {}
            }
            if self.block_no < 5 {
                self.block_no += 1;
            }
            let n = bs.min(data.len());
            let res = self.mix(&data[..n], enc, &mut out);
            data = &data[res..];
            if self.pos == bs {
                self.fr = self.encbuf;
                self.pos = 0;
            }
        }
        Ok(out)
    }
}

// ---- S2K (pgp-s2k.c) ----

#[derive(Clone, Default)]
struct S2k {
    mode: u8,
    digest_algo: u8,
    salt: [u8; 8],
    iter: u8,
    key: Vec<u8>,
}

impl S2k {
    /// `pgp_s2k_fill`
    fn fill(mode: u8, digest_algo: i32, count: i32) -> R<S2k> {
        let mut s = S2k {
            mode,
            digest_algo: digest_algo as u8,
            ..Default::default()
        };
        match mode {
            S2K_SIMPLE => {}
            S2K_SALTED => random(&mut s.salt)?,
            S2K_ISALTED => {
                random(&mut s.salt)?;
                let mut t = [0u8];
                random(&mut t)?;
                s.iter = if count == -1 {
                    96 + (t[0] & 0x1F)
                } else {
                    (0..=255u8)
                        .find(|&i| s2k_decode_count(i) as i64 >= count as i64)
                        .unwrap_or(255)
                };
            }
            _ => return Err(px("Bad S2K mode")),
        }
        Ok(s)
    }

    /// `pgp_s2k_read`
    fn read(r: &mut Rd, d: &mut Dbg) -> R<S2k> {
        let mut s = S2k {
            mode: r.getbyte(d)?,
            digest_algo: r.getbyte(d)?,
            ..Default::default()
        };
        match s.mode {
            0 => {}
            1 => s.salt.copy_from_slice(&r.read_fixed(8, d)?),
            3 => {
                s.salt.copy_from_slice(&r.read_fixed(8, d)?);
                s.iter = r.getbyte(d)?;
            }
            _ => return Err(px("Bad S2K mode")),
        }
        Ok(s)
    }

    /// `pgp_s2k_process`
    fn process(&mut self, cipher: i32, key: &[u8]) -> R<()> {
        let klen = cipher_key_size(cipher);
        if klen == 0 {
            return Err(unsupported_cipher());
        }
        // the hash input of one round: the salt and password, repeated up to
        // the count for mode 3
        let mut unit = Vec::new();
        if self.mode > 0 {
            unit.extend_from_slice(&self.salt);
        }
        unit.extend_from_slice(key);
        let mut body = unit.clone();
        match self.mode {
            0 | 1 => {}
            3 => {
                let count = s2k_decode_count(self.iter) as usize;
                while body.len() < count && !unit.is_empty() {
                    let n = (count - body.len()).min(unit.len());
                    body.extend_from_slice(&unit[..n]);
                }
            }
            _ => return Err(px("Bad S2K mode")),
        }
        let algo = self.digest_algo as i32;
        let mut out = Vec::new();
        let mut preload = 0;
        while out.len() < klen {
            let mut input = vec![0u8; preload];
            input.extend_from_slice(&body);
            out.extend(hash(algo, &input)?);
            preload += 1;
        }
        out.truncate(klen);
        self.key = out;
        Ok(())
    }
}

// ---- armor (pgp-armor.c) ----

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(src: &[u8]) -> Vec<u8> {
    let mut dst: Vec<u8> = Vec::new();
    let mut lend = 76;
    let (mut pos, mut buf) = (2i32, 0u32);
    for &b in src {
        buf |= (b as u32) << (pos << 3);
        pos -= 1;
        if pos < 0 {
            for sh in [18, 12, 6, 0] {
                dst.push(B64[((buf >> sh) & 0x3f) as usize]);
            }
            pos = 2;
            buf = 0;
        }
        if dst.len() >= lend {
            dst.push(b'\n');
            lend = dst.len() + 76;
        }
    }
    if pos != 2 {
        dst.push(B64[((buf >> 18) & 0x3f) as usize]);
        dst.push(B64[((buf >> 12) & 0x3f) as usize]);
        dst.push(if pos == 0 {
            B64[((buf >> 6) & 0x3f) as usize]
        } else {
            b'='
        });
        dst.push(b'=');
    }
    dst
}

fn base64_decode(src: &[u8]) -> R<Vec<u8>> {
    let mut p = Vec::new();
    let (mut buf, mut pos, mut end) = (0u32, 0, 0);
    for &c in src {
        let b = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                if end == 0 {
                    match pos {
                        2 => end = 1,
                        3 => end = 2,
                        _ => return Err(corrupt_armor()),
                    }
                }
                0
            }
            b' ' | b'\t' | b'\n' | b'\r' => continue,
            _ => return Err(corrupt_armor()),
        };
        buf = (buf << 6) + b as u32;
        pos += 1;
        if pos == 4 {
            p.push((buf >> 16) as u8);
            if end == 0 || end > 1 {
                p.push((buf >> 8) as u8);
            }
            if end == 0 || end > 2 {
                p.push(buf as u8);
            }
            buf = 0;
            pos = 0;
        }
    }
    if pos != 0 {
        return Err(corrupt_armor());
    }
    Ok(p)
}

fn crc24(data: &[u8]) -> u32 {
    let mut crc: u32 = 0x00b7_04ce;
    for &b in data {
        crc ^= (b as u32) << 16;
        for _ in 0..8 {
            crc <<= 1;
            if crc & 0x100_0000 != 0 {
                crc ^= 0x0186_4cfb;
            }
        }
    }
    crc & 0xff_ffff
}

/// `pgp_armor_encode`
pub fn armor_encode(src: &[u8], keys: &[Vec<u8>], values: &[Vec<u8>]) -> Vec<u8> {
    let crc = crc24(src);
    let mut dst = b"-----BEGIN PGP MESSAGE-----\n".to_vec();
    for (k, v) in keys.iter().zip(values) {
        dst.extend(k);
        dst.extend(b": ");
        dst.extend(v);
        dst.push(b'\n');
    }
    dst.push(b'\n');
    dst.extend(base64_encode(src));
    if dst.last() != Some(&b'\n') {
        dst.push(b'\n');
    }
    dst.push(b'=');
    for sh in [18, 12, 6, 0] {
        dst.push(B64[((crc >> sh) & 0x3f) as usize]);
    }
    dst.extend(b"\n-----END PGP MESSAGE-----\n");
    dst
}

fn find_str(d: &[u8], from: usize, s: &[u8]) -> Option<usize> {
    if from > d.len() || d.len() - from < s.len() {
        return None;
    }
    (from..=d.len() - s.len()).find(|&i| &d[i..i + s.len()] == s)
}

/// `find_header`: the start of the header line and its length.
fn find_header(d: &[u8], from: usize, is_end: bool) -> R<(usize, usize)> {
    let sep: &[u8] = if is_end { b"-----END" } else { b"-----BEGIN" };
    let mut p = from;
    loop {
        p = find_str(d, p, sep).ok_or_else(corrupt_armor)?;
        if p == from || d[p - 1] == b'\n' {
            break;
        }
        p += sep.len();
    }
    let start = p;
    p += sep.len();
    while p < d.len() && d[p] != b'-' {
        if d[p] < b' ' {
            return Err(corrupt_armor());
        }
        p += 1;
    }
    if d.len() - p < 5 || d[p..p + 5] != sep[..5] {
        return Err(corrupt_armor());
    }
    p += 5;
    if p < d.len() {
        if d[p] != b'\n' && d[p] != b'\r' {
            return Err(corrupt_armor());
        }
        if d[p] == b'\r' {
            p += 1;
        }
        if p < d.len() && d[p] == b'\n' {
            p += 1;
        }
    }
    Ok((start, p - start))
}

/// `pgp_armor_decode`
pub fn armor_decode(src: &[u8]) -> R<Vec<u8>> {
    let (start, hlen) = find_header(src, 0, false)?;
    let mut p = start + hlen;
    let (armor_end, _) = find_header(src, p, true)?;
    while p < armor_end && src[p] != b'\n' && src[p] != b'\r' {
        p += src[p..armor_end]
            .iter()
            .position(|&b| b == b'\n')
            .ok_or_else(corrupt_armor)?
            + 1;
    }
    let b64_start = p;
    let eq = (b64_start..=armor_end)
        .rev()
        .find(|&i| src[i] == b'=')
        .ok_or_else(corrupt_armor)?;
    if eq == b64_start {
        return Err(corrupt_armor());
    }
    let crcb = base64_decode(&src[eq + 1..(eq + 5).min(src.len())])?;
    if crcb.len() != 3 {
        return Err(corrupt_armor());
    }
    let crc = ((crcb[0] as u32) << 16) + ((crcb[1] as u32) << 8) + crcb[2] as u32;
    let out = base64_decode(&src[b64_start..eq - 1])?;
    if crc24(&out) != crc {
        return Err(corrupt_armor());
    }
    Ok(out)
}

/// `pgp_extract_armor_headers`
pub fn armor_headers(src: &[u8]) -> R<Vec<(Vec<u8>, Vec<u8>)>> {
    let (start, hlen) = find_header(src, 0, false)?;
    let armor_start = start + hlen;
    let (armor_end, _) = find_header(src, armor_start, true)?;
    let mut p = armor_start;
    while p < armor_end && src[p] != b'\n' && src[p] != b'\r' {
        p += src[p..armor_end]
            .iter()
            .position(|&b| b == b'\n')
            .ok_or_else(corrupt_armor)?
            + 1;
    }
    let mut res = Vec::new();
    for line in src[armor_start..p].split_inclusive(|&b| b == b'\n') {
        let line = &line[..line.len() - 1];
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let colon = find_str(line, 0, b": ").ok_or_else(corrupt_armor)?;
        res.push((line[..colon].to_vec(), line[colon + 2..].to_vec()));
    }
    Ok(res)
}

// ---- readers (mbuf.c pull filters) ----

/// The mdcbuf filter's tail (`MDCBufData`): checked when the data runs out.
struct MdcTail {
    hdr_ok: bool,
    hash_ok: bool,
}

/// A packet's content (or any byte stream) being parsed.
struct Rd {
    buf: Vec<u8>,
    pos: usize,
    mdc: Option<MdcTail>,
}

impl Rd {
    fn new(buf: Vec<u8>) -> Rd {
        Rd {
            buf,
            pos: 0,
            mdc: None,
        }
    }

    /// `pullf_read`: up to `n` bytes, none at the end.
    fn read(&mut self, n: usize, d: &mut Dbg) -> R<Vec<u8>> {
        if n > self.buf.len() - self.pos
            && let Some(m) = self.mdc.take()
        {
            if !m.hdr_ok {
                d.log("mdcbuf_finish: bad MDC pkt hdr".into());
                return Err(corrupt());
            }
            if !m.hash_ok {
                d.log("mdcbuf_finish: MDC does not match".into());
                return Err(corrupt());
            }
        }
        let n = n.min(self.buf.len() - self.pos);
        let v = self.buf[self.pos..self.pos + n].to_vec();
        self.pos += n;
        Ok(v)
    }

    fn read_max(&mut self, n: usize, d: &mut Dbg) -> R<Vec<u8>> {
        self.read(n, d)
    }

    /// `pullf_read_fixed`
    fn read_fixed(&mut self, n: usize, d: &mut Dbg) -> R<Vec<u8>> {
        let v = self.read(n, d)?;
        if v.len() != n {
            d.log(format!("pullf_read_fixed: need={} got={}", n, v.len()));
            return Err(corrupt());
        }
        Ok(v)
    }

    /// `GETBYTE`
    fn getbyte(&mut self, d: &mut Dbg) -> R<u8> {
        Ok(self.read_fixed(1, d)?[0])
    }

    fn read_all(&mut self, d: &mut Dbg) -> R<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let c = self.read(32 * 1024, d)?;
            if c.is_empty() {
                return Ok(out);
            }
            out.extend(c);
        }
    }

    /// `pgp_expect_packet_end`
    fn expect_end(&mut self, d: &mut Dbg) -> R<()> {
        if !self.read(32 * 1024, d)?.is_empty() {
            d.log("pgp_expect_packet_end: got data".into());
            return Err(corrupt());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Normal,
    Stream,
    Context,
}

fn parse_new_len(r: &mut Rd, d: &mut Dbg) -> R<(usize, Kind)> {
    let b = r.getbyte(d)?;
    let mut kind = Kind::Normal;
    let len: u64 = match b {
        0..=191 => b as u64,
        192..=223 => (((b as u64) - 192) << 8) + 192 + r.getbyte(d)? as u64,
        255 => {
            let mut l = 0u64;
            for _ in 0..4 {
                l = (l << 8) | r.getbyte(d)? as u64;
            }
            l
        }
        _ => {
            kind = Kind::Stream;
            1u64 << (b & 0x1F)
        }
    };
    // an i32 length: above 2^31 it is negative upstream
    if len > MAX_CHUNK {
        d.log("parse_new_len: weird length".into());
        return Err(corrupt());
    }
    Ok((len as usize, kind))
}

/// `pgp_parse_pkt_hdr`: None at the end of the data.
fn parse_pkt_hdr(r: &mut Rd, allow_ctx: bool, d: &mut Dbg) -> R<Option<(u8, usize, Kind)>> {
    let first = r.read(1, d)?;
    let Some(&b) = first.first() else {
        return Ok(None);
    };
    if b & 0x80 == 0 {
        d.log("pgp_parse_pkt_hdr: not pkt hdr".into());
        return Err(corrupt());
    }
    if b & 0x40 != 0 {
        let (len, kind) = parse_new_len(r, d)?;
        return Ok(Some((b & 0x3f, len, kind)));
    }
    let lentype = b & 3;
    let tag = (b >> 2) & 0x0F;
    if lentype == 3 {
        return if allow_ctx {
            Ok(Some((tag, 0, Kind::Context)))
        } else {
            Err(corrupt())
        };
    }
    let mut len = r.getbyte(d)? as u64;
    for _ in 0..[0, 1, 3][lentype as usize] {
        len = (len << 8) | r.getbyte(d)? as u64;
    }
    if len > MAX_CHUNK {
        d.log("parse_old_len: weird length".into());
        return Err(corrupt());
    }
    Ok(Some((tag, len as usize, Kind::Normal)))
}

/// `pgp_create_pkt_reader`: the packet's content.
fn pkt_reader(r: &mut Rd, mut len: usize, mut kind: Kind, d: &mut Dbg) -> R<Rd> {
    let mut out = Vec::new();
    loop {
        if kind == Kind::Context {
            out.extend_from_slice(&r.buf[r.pos..]);
            r.pos = r.buf.len();
            break;
        }
        let n = len.min(r.buf.len() - r.pos);
        out.extend_from_slice(&r.buf[r.pos..r.pos + n]);
        r.pos += n;
        if n < len || kind == Kind::Normal {
            break;
        }
        (len, kind) = parse_new_len(r, d)?;
    }
    Ok(Rd::new(out))
}

fn skip_packet(pkt: &mut Rd, d: &mut Dbg) -> R<()> {
    pkt.read_all(d).map(|_| ())
}

// ---- MPIs and keys (pgp-mpi*.c, pgp-pubkey.c) ----

#[derive(Clone)]
struct Mpi {
    bits: usize,
    data: Vec<u8>,
}

impl Mpi {
    fn read(r: &mut Rd, d: &mut Dbg) -> R<Mpi> {
        let h = r.read_fixed(2, d)?;
        let bits = ((h[0] as usize) << 8) + h[1] as usize;
        let data = r.read_fixed(bits.div_ceil(8), d)?;
        Ok(Mpi { bits, data })
    }
    fn write(&self, out: &mut Vec<u8>) {
        out.extend([(self.bits >> 8) as u8, self.bits as u8]);
        out.extend(&self.data);
    }
    /// `mpi_to_bn`
    fn bn(&self) -> R<BigUint> {
        let n = BigUint::from_bytes_be(&self.data);
        if n.bits() as usize != self.bits {
            return Err(math_failed());
        }
        Ok(n)
    }
    /// `bn_to_mpi`
    fn from_bn(n: &BigUint) -> Mpi {
        let bits = n.bits() as usize;
        let data = if bits == 0 { vec![] } else { n.to_bytes_be() };
        Mpi { bits, data }
    }
    fn cksum(&self, mut c: u32) -> u32 {
        c += (self.bits >> 8) as u32 + (self.bits & 0xff) as u32;
        c += self.data.iter().map(|&b| b as u32).sum::<u32>();
        c & 0xFFFF
    }
    fn hashed(&self) -> Vec<u8> {
        let mut v = vec![(self.bits >> 8) as u8, self.bits as u8];
        v.extend(&self.data);
        v
    }
}

struct PubKey {
    algo: u8,
    can_encrypt: bool,
    key_id: [u8; 8],
    /// elg: p g y; rsa: n e; dsa: p q g y
    pubm: Vec<Mpi>,
    /// elg: x; rsa: d p q u; dsa: x
    sec: Vec<Mpi>,
}

/// `_pgp_read_public_key`, with `calc_key_id`.
fn read_public_key(pkt: &mut Rd, d: &mut Dbg) -> R<PubKey> {
    let ver = pkt.getbyte(d)?;
    if ver != 4 {
        return Err(px("Only V4 key packets are supported"));
    }
    let time = pkt.read_fixed(4, d)?;
    let algo = pkt.getbyte(d)?;
    let (n, can_encrypt) = match algo {
        PUB_DSA_SIGN => (4, false),
        PUB_RSA_SIGN => (2, false),
        PUB_RSA_ENCRYPT | PUB_RSA_ENCRYPT_SIGN => (2, true),
        PUB_ELG_ENCRYPT => (3, true),
        _ => {
            d.log(format!("unknown public algo: {}", algo));
            return Err(px("Unknown public-key encryption algorithm"));
        }
    };
    let mut pubm = Vec::new();
    for _ in 0..n {
        pubm.push(Mpi::read(pkt, d)?);
    }
    let len: usize = 6 + pubm.iter().map(|m| 2 + m.data.len()).sum::<usize>();
    let mut h = vec![0x99, (len >> 8) as u8, len as u8, ver];
    h.extend(&time);
    h.push(algo);
    for m in &pubm {
        h.extend(m.hashed());
    }
    let hv = sha1(&h);
    let mut key_id = [0u8; 8];
    key_id.copy_from_slice(&hv[12..20]);
    Ok(PubKey {
        algo,
        can_encrypt,
        key_id,
        pubm,
        sec: vec![],
    })
}

/// `process_secret_key`
fn process_secret_key(pkt: &mut Rd, key: Option<&[u8]>, d: &mut Dbg) -> R<PubKey> {
    let mut pk = read_public_key(pkt, d)?;
    let hide = pkt.getbyte(d)?;
    let mut dec;
    let pf: &mut Rd = if hide == 254 || hide == 255 {
        let Some(key) = key else {
            return Err(px("Need password for secret key"));
        };
        let cipher = pkt.getbyte(d)? as i32;
        let mut s2k = S2k::read(pkt, d)?;
        s2k.process(cipher, key)?;
        let bs = cipher_block_size(cipher);
        if bs == 0 {
            d.log(format!("unknown cipher algo={}", cipher));
            return Err(unsupported_cipher());
        }
        let iv = pkt.read_fixed(bs, d)?;
        // ignore-cipher-failure does not apply to the secret key itself
        let mut cfb = Cfb::new(cipher, &s2k.key, false, Some(&iv), false)?;
        let rest = pkt.read_all(d)?;
        dec = Rd::new(cfb.process(&rest, false)?);
        &mut dec
    } else if hide == 0 {
        pkt
    } else {
        d.log("unknown hide type".into());
        return Err(px("Corrupt key packet"));
    };
    let nsec = match pk.algo {
        PUB_RSA_SIGN | PUB_RSA_ENCRYPT | PUB_RSA_ENCRYPT_SIGN => 4,
        PUB_ELG_ENCRYPT | PUB_DSA_SIGN => 1,
        _ => {
            d.log(format!("unknown public algo: {}", pk.algo));
            return Err(px("Corrupt key packet"));
        }
    };
    for _ in 0..nsec {
        pk.sec.push(Mpi::read(pf, d)?);
    }
    if hide == 254 {
        let got = pf.read_fixed(20, d)?;
        let all: Vec<u8> = pk.sec.iter().flat_map(|m| m.hashed()).collect();
        if sha1(&all) != got {
            d.log("key sha1 check failed".into());
            return Err(px("Corrupt key packet"));
        }
    } else {
        let b = pf.read_fixed(2, d)?;
        let got = ((b[0] as u32) << 8) + b[1] as u32;
        let my = pk.sec.iter().fold(0, |c, m| m.cksum(c));
        if my != got {
            d.log("key cksum check failed".into());
            return Err(px("Corrupt key packet"));
        }
    }
    pf.expect_end(d)?;
    Ok(pk)
}

/// `internal_read_key`; `pubtype` 0 to encrypt, 1 to decrypt.
fn read_key(src: &mut Rd, psw: Option<&[u8]>, pubtype: u8, d: &mut Dbg) -> R<PubKey> {
    let mut enc_key: Option<PubKey> = None;
    let mut got_main = false;
    while let Some((tag, len, kind)) = parse_pkt_hdr(src, false, d)? {
        let mut pkt = pkt_reader(src, len, kind, d)?;
        let mut pk = None;
        match tag {
            PKT_PUBLIC_KEY | PKT_SECRET_KEY => {
                if got_main {
                    return Err(px("Several keys given - pgcrypto does not handle keyring"));
                }
                got_main = true;
                skip_packet(&mut pkt, d)?;
            }
            PKT_PUBLIC_SUBKEY => {
                if pubtype != 0 {
                    return Err(px("Cannot decrypt with public key"));
                }
                pk = Some(read_public_key(&mut pkt, d)?);
            }
            PKT_SECRET_SUBKEY => {
                if pubtype != 1 {
                    return Err(px("Refusing to encrypt with secret key"));
                }
                pk = Some(process_secret_key(&mut pkt, psw, d)?);
            }
            PKT_SIGNATURE | PKT_MARKER | PKT_TRUST | PKT_USER_ID | PKT_USER_ATTR | PKT_PRIV_61 => {
                skip_packet(&mut pkt, d)?
            }
            _ => {
                d.log(format!("unknown/unexpected packet: {}", tag));
                return Err(px("Unexpected packet in key data"));
            }
        }
        if let Some(pk) = pk.filter(|p| p.can_encrypt) {
            if enc_key.is_some() {
                return Err(px("Several subkeys not supported"));
            }
            enc_key = Some(pk);
        }
    }
    enc_key.ok_or_else(|| px("No encryption key found"))
}

/// `pgp_get_keyid`
pub fn key_id(data: &[u8]) -> R<String> {
    let d = &mut Dbg::default();
    let mut src = Rd::new(data.to_vec());
    let (mut got_pub, mut got_sym, mut got_pubenc, mut got_main) = (0, 0, 0, false);
    let mut keyid = [0u8; 8];
    while let Some((tag, len, kind)) = parse_pkt_hdr(&mut src, false, d)? {
        let mut pkt = pkt_reader(&mut src, len, kind, d)?;
        let mut stop = false;
        match tag {
            PKT_SECRET_KEY | PKT_PUBLIC_KEY => {
                if got_main {
                    return Err(px("Several keys given - pgcrypto does not handle keyring"));
                }
                got_main = true;
                skip_packet(&mut pkt, d)?;
            }
            PKT_SECRET_SUBKEY | PKT_PUBLIC_SUBKEY => {
                let pk = read_public_key(&mut pkt, d)?;
                skip_packet(&mut pkt, d)?;
                if matches!(
                    pk.algo,
                    PUB_ELG_ENCRYPT | PUB_RSA_ENCRYPT | PUB_RSA_ENCRYPT_SIGN
                ) {
                    keyid = pk.key_id;
                    got_pub += 1;
                }
            }
            PKT_PUBENCRYPTED_SESSKEY => {
                got_pubenc += 1;
                if pkt.getbyte(d)? != 3 {
                    return Err(px("Some PX error (not specified)")); // upstream returns -1
                }
                keyid.copy_from_slice(&pkt.read_fixed(8, d)?);
                skip_packet(&mut pkt, d)?;
            }
            PKT_SYMENCRYPTED_DATA | PKT_SYMENCRYPTED_DATA_MDC => stop = true,
            PKT_SYMENCRYPTED_SESSKEY => {
                got_sym += 1;
                skip_packet(&mut pkt, d)?;
            }
            PKT_SIGNATURE | PKT_MARKER | PKT_TRUST | PKT_USER_ID | PKT_USER_ATTR | PKT_PRIV_61 => {
                skip_packet(&mut pkt, d)?
            }
            _ => return Err(corrupt()),
        }
        if stop {
            break;
        }
    }
    let mut err = None;
    if got_pub > 0 && got_pubenc > 0 {
        err = Some(corrupt());
    }
    if got_pub > 1 || got_pubenc > 1 {
        err = Some(px("Several keys given - pgcrypto does not handle keyring"));
    }
    if let Some(e) = err {
        return Err(e);
    }
    if got_pubenc > 0 || got_pub > 0 {
        if keyid == [0; 8] {
            Ok("ANYKEY".into())
        } else {
            Ok(keyid.iter().map(|b| format!("{b:02X}")).collect())
        }
    } else if got_sym > 0 {
        Ok("SYMKEY".into())
    } else {
        Err(px("No encryption key found"))
    }
}

// ---- public-key math (pgp-mpi-openssl.c) ----

fn rand_bits(bits: usize) -> R<BigUint> {
    let mut b = vec![0u8; bits.div_ceil(8)];
    random(&mut b)?;
    let extra = b.len() * 8 - bits;
    b[0] &= 0xFFu8 >> extra;
    b[0] |= 0x80 >> extra;
    Ok(BigUint::from_bytes_be(&b))
}

fn mod_inverse(a: &BigUint, m: &BigUint) -> Option<BigUint> {
    use num_bigint::BigInt;
    use num_bigint::Sign;
    let (mut r0, mut r1) = (BigInt::from(m.clone()), BigInt::from(a % m));
    let (mut t0, mut t1) = (BigInt::from(0), BigInt::from(1));
    while r1.sign() != Sign::NoSign {
        let q = &r0 / &r1;
        (r0, r1) = (r1.clone(), r0 - &q * &r1);
        (t0, t1) = (t1.clone(), t0 - &q * &t1);
    }
    if r0 != BigInt::from(1) {
        return None;
    }
    let m = BigInt::from(m.clone());
    ((t0 % &m + &m) % &m).to_biguint()
}

fn modpow(b: &BigUint, e: &BigUint, m: &BigUint) -> R<BigUint> {
    if m.bits() == 0 {
        return Err(math_failed());
    }
    Ok(b.modpow(e, m))
}

/// `pgp_elgamal_encrypt`
fn elgamal_encrypt(pk: &PubKey, m: &Mpi) -> R<(Mpi, Mpi)> {
    let (m, p, g, y) = (
        m.bn()?,
        pk.pubm[0].bn()?,
        pk.pubm[1].bn()?,
        pk.pubm[2].bn()?,
    );
    let pb = p.bits() as usize;
    let k_bits = if pb <= 5120 {
        pb / 10 + 160
    } else {
        (pb / 8 + 200) * 3 / 2
    };
    let k = rand_bits(k_bits)?;
    let c1 = modpow(&g, &k, &p)?;
    let yk = modpow(&y, &k, &p)?;
    let c2 = (m * yk) % &p;
    Ok((Mpi::from_bn(&c1), Mpi::from_bn(&c2)))
}

/// `pgp_elgamal_decrypt`
fn elgamal_decrypt(pk: &PubKey, c1: &Mpi, c2: &Mpi) -> R<Mpi> {
    let (c1, c2) = (c1.bn()?, c2.bn()?);
    let (p, x) = (pk.pubm[0].bn()?, pk.sec[0].bn()?);
    let c1x = modpow(&c1, &x, &p)?;
    let div = mod_inverse(&c1x, &p).ok_or_else(math_failed)?;
    Ok(Mpi::from_bn(&((c2 * div) % &p)))
}

// ---- the context (pgp.h PGP_Context, pgp.c) ----

struct Ctx {
    cipher_algo: i32,
    s2k_cipher_algo: i32,
    s2k_mode: i32,
    s2k_count: i32,
    s2k_digest_algo: i32,
    compress_algo: i32,
    compress_level: i32,
    disable_mdc: bool,
    use_sess_key: bool,
    text_mode: bool,
    unicode_mode: bool,
    convert_crlf: bool,
    ignore_cipher_failure: bool,
    sym_key: Option<Vec<u8>>,
    pub_key: Option<PubKey>,
    sess_key: Vec<u8>,
    corrupt_prefix: bool,
    unexpected_binary: bool,
    unsupported_compr: bool,
    use_mdcbuf: bool,
    dbg: Dbg,
}

impl Ctx {
    /// `pgp_init`
    fn new() -> Ctx {
        Ctx {
            cipher_algo: SYM_AES_128,
            s2k_cipher_algo: -1,
            s2k_mode: S2K_ISALTED as i32,
            s2k_count: -1,
            s2k_digest_algo: DIGEST_SHA1,
            compress_algo: 0,
            compress_level: 6,
            disable_mdc: false,
            use_sess_key: false,
            text_mode: false,
            unicode_mode: false,
            convert_crlf: false,
            ignore_cipher_failure: false,
            sym_key: None,
            pub_key: None,
            sess_key: vec![],
            corrupt_prefix: false,
            unexpected_binary: false,
            unsupported_compr: false,
            use_mdcbuf: false,
            dbg: Dbg::default(),
        }
    }
}

/// The `expect-*` options (struct debug_expect); -1: not set.
struct Expect {
    debug: bool,
    expect: bool,
    cipher_algo: i32,
    s2k_mode: i32,
    s2k_count: i32,
    s2k_cipher_algo: i32,
    s2k_digest_algo: i32,
    compress_algo: i32,
    use_sess_key: i32,
    disable_mdc: i32,
    unicode_mode: i32,
}

/// C `atoi`
fn atoi(s: &str) -> i32 {
    let s = s.trim_start();
    let (neg, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for c in s.bytes().take_while(u8::is_ascii_digit) {
        v = (v * 10 + (c - b'0') as i64).min(i64::MAX / 20);
    }
    (if neg { -v } else { v }) as i32
}

/// `set_arg`
fn set_arg(ctx: &mut Ctx, key: &str, val: &str, ex: &mut Expect) -> R<()> {
    let flag = |v: &str| atoi(v) != 0;
    match key {
        "cipher-algo" => ctx.cipher_algo = cipher_code(val).ok_or_else(unsupported_cipher)?,
        "disable-mdc" => ctx.disable_mdc = flag(val),
        "sess-key" => ctx.use_sess_key = flag(val),
        "s2k-mode" => match atoi(val) {
            m @ (0 | 1 | 3) => ctx.s2k_mode = m,
            _ => return Err(arg_err()),
        },
        "s2k-count" => {
            let c = atoi(val);
            if ctx.s2k_mode == S2K_ISALTED as i32 && (1024..=65011712).contains(&c) {
                ctx.s2k_count = c;
            } else {
                return Err(arg_err());
            }
        }
        "s2k-digest-algo" => ctx.s2k_digest_algo = digest_code(val).ok_or_else(unsupported_hash)?,
        "s2k-cipher-algo" => {
            ctx.s2k_cipher_algo = cipher_code(val).ok_or_else(unsupported_cipher)?
        }
        "compress-algo" => match atoi(val) {
            a @ 0..=3 => ctx.compress_algo = a,
            _ => return Err(arg_err()),
        },
        "compress-level" => match atoi(val) {
            l @ 0..=9 => ctx.compress_level = l,
            _ => return Err(arg_err()),
        },
        "convert-crlf" => ctx.convert_crlf = flag(val),
        "unicode-mode" => ctx.unicode_mode = flag(val),
        "ignore-cipher-failure" => ctx.ignore_cipher_failure = flag(val),
        "debug" => ex.debug = flag(val),
        _ if key.starts_with("expect-") => {
            let k = &key[7..];
            let v = match k {
                "cipher-algo" | "s2k-cipher-algo" => cipher_code(val).unwrap_or(-1),
                "s2k-digest-algo" => digest_code(val).unwrap_or(-1),
                "disable-mdc" | "sess-key" | "s2k-mode" | "s2k-count" | "compress-algo"
                | "unicode-mode" => atoi(val),
                _ => return Err(arg_err()),
            };
            ex.expect = true;
            match k {
                "cipher-algo" => ex.cipher_algo = v,
                "s2k-cipher-algo" => ex.s2k_cipher_algo = v,
                "s2k-digest-algo" => ex.s2k_digest_algo = v,
                "disable-mdc" => ex.disable_mdc = v,
                "sess-key" => ex.use_sess_key = v,
                "s2k-mode" => ex.s2k_mode = v,
                "s2k-count" => ex.s2k_count = v,
                "compress-algo" => ex.compress_algo = v,
                _ => ex.unicode_mode = v,
            }
        }
        _ => return Err(arg_err()),
    }
    Ok(())
}

/// `parse_args`: words split at whitespace, `=` and `,`.
fn parse_args(ctx: &mut Ctx, args: &[u8], ex: &mut Expect) -> R<()> {
    let mut s: Vec<u8> = args.iter().map(u8::to_ascii_lowercase).collect();
    s.push(0);
    let at = |s: &[u8], i: usize| s.get(i).copied().unwrap_or(0);
    let is_ws = |c: u8| matches!(c, b' ' | b'\t' | b'\n');
    let getword = |s: &[u8], mut p: usize| -> (usize, usize, usize) {
        while at(s, p) != 0 && is_ws(at(s, p)) {
            p += 1;
        }
        let start = p;
        if matches!(at(s, p), b'=' | b',') {
            p += 1;
        } else {
            while at(s, p) != 0 && !is_ws(at(s, p)) && !matches!(at(s, p), b'=' | b',') {
                p += 1;
            }
        }
        let end = p;
        while at(s, p) != 0 && is_ws(at(s, p)) {
            p += 1;
        }
        (start, end, p)
    };
    let mut p = 0;
    while at(&s, p) != 0 {
        let (ks, ke, np) = getword(&s, p);
        p = np;
        if at(&s, p) != b'=' {
            return Err(arg_err());
        }
        p += 1;
        let (vs, ve, np) = getword(&s, p);
        p = np;
        if at(&s, p) != 0 {
            if at(&s, p) != b',' {
                return Err(arg_err());
            }
            p += 1;
        }
        if at(&s, ks) == 0 || at(&s, vs) == 0 || ve == vs {
            return Err(arg_err());
        }
        let key = String::from_utf8_lossy(&s[ks..ke]).into_owned();
        let val = String::from_utf8_lossy(&s[vs..ve]).into_owned();
        set_arg(ctx, &key, &val, ex)?;
    }
    Ok(())
}

/// `init_work`
fn init_work(is_text: bool, args: Option<&[u8]>) -> R<(Ctx, Expect)> {
    let mut ctx = Ctx::new();
    let mut ex = Expect {
        debug: false,
        expect: false,
        cipher_algo: -1,
        s2k_mode: -1,
        s2k_count: -1,
        s2k_cipher_algo: -1,
        s2k_digest_algo: -1,
        compress_algo: -1,
        use_sess_key: -1,
        disable_mdc: -1,
        unicode_mode: -1,
    };
    if let Some(a) = args {
        parse_args(&mut ctx, a, &mut ex)?;
    }
    ctx.dbg.on = ex.debug;
    ctx.text_mode = is_text;
    Ok((ctx, ex))
}

/// `check_expect`
fn check_expect(ctx: &Ctx, ex: &Expect, out: &mut Vec<PgError>) {
    let mut chk = |name: &str, want: i32, got: i32| {
        if want >= 0 && want != got {
            out.push(report!(
                Notice,
                sqlstate::SUCCESSFUL_COMPLETION,
                "pgp_decrypt: unexpected %s: expected %d got %d",
                name,
                want,
                got
            ));
        }
    };
    chk("cipher_algo", ex.cipher_algo, ctx.cipher_algo);
    chk("s2k_mode", ex.s2k_mode, ctx.s2k_mode);
    chk("s2k_count", ex.s2k_count, ctx.s2k_count);
    chk("s2k_digest_algo", ex.s2k_digest_algo, ctx.s2k_digest_algo);
    chk("use_sess_key", ex.use_sess_key, ctx.use_sess_key as i32);
    if ctx.use_sess_key {
        chk("s2k_cipher_algo", ex.s2k_cipher_algo, ctx.s2k_cipher_algo);
    }
    chk("disable_mdc", ex.disable_mdc, ctx.disable_mdc as i32);
    chk("compress_algo", ex.compress_algo, ctx.compress_algo);
    chk("unicode_mode", ex.unicode_mode, ctx.unicode_mode as i32);
}

// ---- encrypt (pgp-encrypt.c, pgp-pubenc.c) ----

fn render_newlen(out: &mut Vec<u8>, len: usize) {
    if len <= 191 {
        out.push(len as u8);
    } else if len <= 8383 {
        out.push((((len - 192) >> 8) + 192) as u8);
        out.push(((len - 192) & 255) as u8);
    } else {
        out.push(255);
        out.extend((len as u32).to_be_bytes());
    }
}

/// A packet written through `pkt_stream_filter`: 16 kB partial chunks, then a
/// normal length.
fn stream_pkt(tag: u8, content: &[u8]) -> Vec<u8> {
    const BLOCK: usize = 1 << 14;
    let mut out = vec![0xC0 | tag];
    let mut fin = false;
    for c in content.chunks(BLOCK) {
        if c.len() == BLOCK {
            out.push(0xE0 | 14);
        } else {
            render_newlen(&mut out, c.len());
            fin = true;
        }
        out.extend(c);
    }
    if !fin {
        render_newlen(&mut out, 0);
    }
    out
}

/// `pad_eme_pkcs1_v15` and `create_secmsg`
fn create_secmsg(ctx: &Ctx, full_bytes: usize) -> R<Mpi> {
    let klen = ctx.sess_key.len();
    let cksum: u32 = ctx.sess_key.iter().map(|&b| b as u32).sum();
    let mut sec = vec![ctx.cipher_algo as u8];
    sec.extend(&ctx.sess_key);
    sec.extend([(cksum >> 8) as u8, cksum as u8]);
    let data_len = klen + 3;
    if full_bytes < data_len + 2 + 8 {
        return Err(bug());
    }
    let pad_len = full_bytes - 2 - data_len;
    let mut buf = vec![0u8; full_bytes];
    buf[0] = 2;
    random(&mut buf[1..1 + pad_len])?;
    for i in 1..1 + pad_len {
        while buf[i] == 0 {
            random(&mut buf[i..i + 1])?;
        }
    }
    buf[pad_len + 1] = 0;
    buf[pad_len + 2..].copy_from_slice(&sec);
    Ok(Mpi {
        bits: full_bytes * 8 - 6,
        data: buf,
    })
}

/// `pgp_write_pubenc_sesskey`
fn write_pubenc_sesskey(ctx: &Ctx) -> R<Vec<u8>> {
    let Some(pk) = &ctx.pub_key else {
        return Err(bug());
    };
    let mut c = vec![3];
    c.extend(pk.key_id);
    c.push(pk.algo);
    match pk.algo {
        PUB_ELG_ENCRYPT => {
            let m = create_secmsg(ctx, pk.pubm[0].data.len() - 1)?;
            let (c1, c2) = elgamal_encrypt(pk, &m)?;
            c1.write(&mut c);
            c2.write(&mut c);
        }
        PUB_RSA_ENCRYPT | PUB_RSA_ENCRYPT_SIGN => {
            let m = create_secmsg(ctx, pk.pubm[0].data.len() - 1)?;
            let (n, e) = (pk.pubm[0].bn()?, pk.pubm[1].bn()?);
            let cm = modpow(&m.bn()?, &e, &n)?;
            Mpi::from_bn(&cm).write(&mut c);
        }
        _ => {}
    }
    Ok(stream_pkt(PKT_PUBENCRYPTED_SESSKEY, &c))
}

/// `write_symenc_sesskey`
fn write_symenc_sesskey(ctx: &Ctx, s2k: &S2k) -> R<Vec<u8>> {
    let mut p = vec![4, ctx.s2k_cipher_algo as u8, s2k.mode, s2k.digest_algo];
    if s2k.mode > 0 {
        p.extend(s2k.salt);
    }
    if s2k.mode == 3 {
        p.push(s2k.iter);
    }
    if ctx.use_sess_key {
        let mut cfb = Cfb::new(ctx.s2k_cipher_algo, &s2k.key, false, None, false)?;
        let mut plain = vec![ctx.cipher_algo as u8];
        plain.extend(&ctx.sess_key);
        p.extend(cfb.process(&plain, true)?);
    }
    let mut out = vec![0xC0 | PKT_SYMENCRYPTED_SESSKEY];
    render_newlen(&mut out, p.len());
    out.extend(p);
    Ok(out)
}

/// `pgp_encrypt`
fn pgp_encrypt(ctx: &mut Ctx, src: &[u8]) -> R<Vec<u8>> {
    if ctx.sym_key.is_none() && ctx.pub_key.is_none() {
        return Err(arg_err());
    }
    let mut s2k = S2k::default();
    if let Some(key) = &ctx.sym_key {
        if ctx.s2k_cipher_algo < 0 {
            ctx.s2k_cipher_algo = ctx.cipher_algo;
        }
        s2k = S2k::fill(ctx.s2k_mode as u8, ctx.s2k_digest_algo, ctx.s2k_count)?;
        s2k.process(ctx.s2k_cipher_algo, key)?;
    }
    if ctx.use_sess_key || ctx.pub_key.is_some() {
        ctx.sess_key = vec![0; cipher_key_size(ctx.cipher_algo)];
        random(&mut ctx.sess_key)?;
    } else {
        ctx.sess_key = s2k.key.clone();
    }
    let mut out = if ctx.pub_key.is_some() {
        write_pubenc_sesskey(ctx)?
    } else {
        write_symenc_sesskey(ctx, &s2k)?
    };

    let mdc = !ctx.disable_mdc;
    let mut cfb = Cfb::new(ctx.cipher_algo, &ctx.sess_key, !mdc, None, false)?;

    // literal data packet
    let ty = if ctx.text_mode {
        if ctx.unicode_mode { b'u' } else { b't' }
    } else {
        b'b'
    };
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as u32);
    let mut lit = vec![ty, 0];
    lit.extend(t.to_be_bytes());
    if ctx.text_mode && ctx.convert_crlf {
        for &b in src {
            if b == b'\n' {
                lit.push(b'\r');
            }
            lit.push(b);
        }
    } else {
        lit.extend(src);
    }
    let mut body = stream_pkt(PKT_LITERAL_DATA, &lit);
    if ctx.compress_algo > 0 && ctx.compress_level > 0 {
        let lvl = ctx.compress_level as u8;
        let mut c = vec![ctx.compress_algo as u8];
        match ctx.compress_algo {
            COMPR_ZIP => c.extend(compress_to_vec(&body, lvl)),
            COMPR_ZLIB => c.extend(compress_to_vec_zlib(&body, lvl)),
            _ => return Err(px("Unsupported compression algorithm")),
        }
        body = stream_pkt(PKT_COMPRESSED_DATA, &c);
    }

    // prefix, body and MDC, then the CFB
    let bs = cipher_block_size(ctx.cipher_algo);
    let mut plain = vec![0u8; bs + 2];
    random(&mut plain[..bs])?;
    plain[bs] = plain[bs - 2];
    plain[bs + 1] = plain[bs - 1];
    plain.extend(body);
    if mdc {
        plain.extend([0xD3, 0x14]);
        plain.extend(sha1(&plain));
    }
    let mut enc = if mdc { vec![1] } else { vec![] };
    enc.extend(cfb.process(&plain, true)?);
    out.extend(stream_pkt(
        if mdc {
            PKT_SYMENCRYPTED_DATA_MDC
        } else {
            PKT_SYMENCRYPTED_DATA
        },
        &enc,
    ));
    Ok(out)
}

// ---- decrypt (pgp-decrypt.c, pgp-pubdec.c, pgp-compress.c) ----

/// `prefix_init`
fn prefix_init(ctx: &mut Ctx, r: &mut Rd) -> R<()> {
    let len = cipher_block_size(ctx.cipher_algo);
    let b = r.read_max(len + 2, &mut ctx.dbg)?;
    if b.len() != len + 2 {
        ctx.dbg.log("prefix_init: short read".into());
        return Err(corrupt());
    }
    if b[len - 2] != b[len] || b[len - 1] != b[len + 1] {
        ctx.dbg.log("prefix_init: corrupt prefix".into());
        ctx.corrupt_prefix = true;
    }
    Ok(())
}

/// `decrypt_key`: the separately encrypted session key.
fn decrypt_key(ctx: &mut Ctx, s2k: &S2k, src: &[u8]) -> R<()> {
    let mut cfb = Cfb::new(
        ctx.s2k_cipher_algo,
        &s2k.key,
        false,
        None,
        ctx.ignore_cipher_failure,
    )?;
    let algo = cfb.process(&src[..1], false)?[0];
    let key = cfb.process(&src[1..], false)?;
    ctx.sess_key = key.clone();
    ctx.cipher_algo = algo as i32;
    if cipher_key_size(algo as i32) != key.len() {
        ctx.dbg.log(format!(
            "sesskey bad len: algo={}, expected={}, got={}",
            algo,
            cipher_key_size(algo as i32),
            key.len()
        ));
        return Err(corrupt());
    }
    Ok(())
}

/// `parse_symenc_sesskey`
fn parse_symenc_sesskey(ctx: &mut Ctx, pkt: &mut Rd) -> R<()> {
    let ver = pkt.getbyte(&mut ctx.dbg)?;
    ctx.s2k_cipher_algo = pkt.getbyte(&mut ctx.dbg)? as i32;
    if ver != 4 {
        ctx.dbg.log("bad key pkt ver".into());
        return Err(corrupt());
    }
    let mut s2k = S2k::read(pkt, &mut ctx.dbg)?;
    ctx.s2k_mode = s2k.mode as i32;
    ctx.s2k_count = s2k_decode_count(s2k.iter) as i32;
    ctx.s2k_digest_algo = s2k.digest_algo as i32;
    s2k.process(ctx.s2k_cipher_algo, ctx.sym_key.as_deref().unwrap_or(&[]))?;
    let p = pkt.read_max(MAX_KEY + 2, &mut ctx.dbg)?;
    if p.is_empty() {
        ctx.sess_key = s2k.key.clone();
        ctx.cipher_algo = ctx.s2k_cipher_algo;
        ctx.use_sess_key = false;
        Ok(())
    } else {
        if p.len() < 17 || p.len() > MAX_KEY + 1 {
            ctx.dbg.log("expect key, but bad data".into());
            return Err(corrupt());
        }
        ctx.use_sess_key = true;
        decrypt_key(ctx, &s2k, &p)
    }
}

/// `pgp_parse_pubenc_sesskey`
fn parse_pubenc_sesskey(ctx: &mut Ctx, pkt: &mut Rd) -> R<()> {
    if ctx.pub_key.is_none() {
        ctx.dbg.log("no pubkey?".into());
        return Err(bug());
    }
    let d = &mut ctx.dbg;
    let ver = pkt.getbyte(d)?;
    if ver != 3 {
        d.log(format!("unknown pubenc_sesskey pkt ver={}", ver));
        return Err(corrupt());
    }
    let key_id = pkt.read_fixed(8, d)?;
    let pk = ctx.pub_key.as_ref().unwrap();
    if key_id != [0; 8] && key_id != pk.key_id {
        d.log("key_id's does not match".into());
        return Err(px("Wrong key"));
    }
    let algo = pkt.getbyte(d)?;
    let m = match algo {
        PUB_ELG_ENCRYPT => {
            if pk.algo != PUB_ELG_ENCRYPT {
                return Err(px("Wrong key"));
            }
            let c1 = Mpi::read(pkt, d)?;
            let c2 = Mpi::read(pkt, d)?;
            elgamal_decrypt(pk, &c1, &c2)?
        }
        PUB_RSA_ENCRYPT | PUB_RSA_ENCRYPT_SIGN => {
            if pk.algo != PUB_RSA_ENCRYPT && pk.algo != PUB_RSA_ENCRYPT_SIGN {
                return Err(px("Wrong key"));
            }
            let c = Mpi::read(pkt, d)?;
            let (n, dd) = (pk.pubm[0].bn()?, pk.sec[0].bn()?);
            Mpi::from_bn(&modpow(&c.bn()?, &dd, &n)?)
        }
        _ => return Err(px("Unknown public-key encryption algorithm")),
    };
    // check_eme_pkcs1_v15: 02 || PS (>= 8, no zeros) || 00 || msg
    let data = &m.data;
    let wrong = || px("Wrong key");
    if data.len() < 10 || data[0] != 2 {
        d.log("check_eme_pkcs1_v15 failed".into());
        return Err(wrong());
    }
    let rnd = data[1..].iter().take_while(|&&b| b != 0).count();
    if 1 + rnd >= data.len() || rnd < 8 {
        d.log("check_eme_pkcs1_v15 failed".into());
        return Err(wrong());
    }
    let msg = &data[1 + rnd + 1..];
    // control_cksum: algo, key, 2-byte sum of the key
    if msg.len() < 3 {
        return Err(wrong());
    }
    let my: u32 = msg[1..msg.len() - 2].iter().map(|&b| b as u32).sum::<u32>() & 0xFFFF;
    let got = ((msg[msg.len() - 2] as u32) << 8) + msg[msg.len() - 1] as u32;
    if my != got {
        d.log("pubenc cksum failed".into());
        return Err(wrong());
    }
    let sess_len = msg.len() - 3;
    if sess_len > MAX_KEY {
        d.log(format!("incorrect session key length={}", sess_len));
        return Err(px("Session key too big"));
    }
    ctx.cipher_algo = msg[0] as i32;
    ctx.sess_key = msg[1..1 + sess_len].to_vec();
    pkt.expect_end(&mut ctx.dbg)
}

/// `copy_crlf`
fn copy_crlf(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'\r' {
            if i + 1 < data.len() {
                if data[i + 1] == b'\n' {
                    i += 1;
                }
            } else {
                break;
            }
        }
        out.push(data[i]);
        i += 1;
    }
    if i < data.len() {
        out.push(b'\r');
    }
    out
}

/// `parse_literal_data`
fn parse_literal_data(ctx: &mut Ctx, dst: &mut Vec<u8>, pkt: &mut Rd) -> R<()> {
    let d = &mut ctx.dbg;
    let ty = pkt.getbyte(d)?;
    let mut name_len = pkt.getbyte(d)? as usize;
    while name_len > 0 {
        let n = pkt.read(name_len, d)?.len();
        if n == 0 {
            break;
        }
        name_len -= n;
    }
    if name_len > 0 {
        d.log("parse_literal_data: unexpected eof".into());
        return Err(corrupt());
    }
    if pkt.read_max(4, d)?.len() != 4 {
        d.log("parse_literal_data: unexpected eof".into());
        return Err(corrupt());
    }
    if ctx.text_mode && ty != b't' && ty != b'u' {
        d.log(format!("parse_literal_data: data type={}", ty as char));
        ctx.unexpected_binary = true;
    }
    ctx.unicode_mode = ty == b'u';
    let data = pkt.read_all(d)?;
    if ctx.text_mode && ctx.convert_crlf {
        dst.extend(copy_crlf(&data));
    } else {
        dst.extend(data);
    }
    Ok(())
}

/// `parse_compressed_data`
fn parse_compressed_data(ctx: &mut Ctx, dst: &mut Vec<u8>, pkt: &mut Rd) -> R<()> {
    let ty = pkt.getbyte(&mut ctx.dbg)? as i32;
    ctx.compress_algo = ty;
    match ty {
        0 => process_data_packets(ctx, dst, pkt, false, false),
        COMPR_ZIP | COMPR_ZLIB => {
            let input = pkt.read_all(&mut ctx.dbg)?;
            let out = if ty == COMPR_ZIP {
                decompress_to_vec(&input)
            } else {
                decompress_to_vec_zlib(&input)
            };
            let Ok(out) = out else {
                ctx.dbg.log("decompress_read: inflate error".into());
                return Err(corrupt());
            };
            process_data_packets(ctx, dst, &mut Rd::new(out), false, false)
        }
        COMPR_BZIP2 => {
            ctx.dbg
                .log("parse_compressed_data: bzip2 unsupported".into());
            ctx.unsupported_compr = true;
            // discard the data: it still feeds the MDC check
            pkt.read_all(&mut ctx.dbg).map(|_| ())
        }
        _ => {
            ctx.dbg
                .log("parse_compressed_data: unknown compr type".into());
            Err(corrupt())
        }
    }
}

/// `process_data_packets`; `src` of the encrypted stream is the whole
/// decrypted buffer (the MDC covers everything before its own content).
fn process_data_packets(
    ctx: &mut Ctx,
    dst: &mut Vec<u8>,
    src: &mut Rd,
    allow_compr: bool,
    need_mdc: bool,
) -> R<()> {
    let (mut got_data, mut got_mdc) = (false, false);
    loop {
        let Some((tag, len, kind)) = parse_pkt_hdr(src, true, &mut ctx.dbg)? else {
            if need_mdc && !got_mdc && !ctx.use_mdcbuf {
                ctx.dbg.log("mdc_read: unexpected eof".into());
                return Err(corrupt());
            }
            break;
        };
        if got_mdc {
            ctx.dbg.log("process_data_packets: data after mdc".into());
            return Err(corrupt());
        }
        let start = src.pos;
        let mut pkt = if need_mdc && kind == Kind::Context {
            // mdcbuf_filter: the data ends 22 bytes before the end
            ctx.use_mdcbuf = true;
            let rest = &src.buf[src.pos..];
            let all_len = src.buf.len();
            let mut tail = [0u8; 22];
            let dlen = rest.len().saturating_sub(22);
            let t = &rest[dlen..];
            tail[..t.len()].copy_from_slice(t);
            let hash_ok = all_len >= 20 && sha1(&src.buf[..all_len - 20]) == tail[2..22];
            let mut rd = Rd::new(rest[..dlen].to_vec());
            rd.mdc = Some(MdcTail {
                hdr_ok: tail[0] == 0xD3 && tail[1] == 0x14,
                hash_ok,
            });
            src.pos = src.buf.len();
            rd
        } else {
            pkt_reader(src, len, kind, &mut ctx.dbg)?
        };
        match tag {
            PKT_LITERAL_DATA => {
                got_data = true;
                parse_literal_data(ctx, dst, &mut pkt)?;
            }
            PKT_COMPRESSED_DATA => {
                if !allow_compr {
                    ctx.dbg
                        .log("process_data_packets: unexpected compression".into());
                    return Err(corrupt());
                } else if got_data {
                    ctx.dbg
                        .log("process_data_packets: only one cmpr pkt allowed".into());
                    return Err(corrupt());
                }
                got_data = true;
                parse_compressed_data(ctx, dst, &mut pkt)?;
            }
            PKT_MDC => {
                if !need_mdc {
                    ctx.dbg.log("process_data_packets: unexpected MDC".into());
                    return Err(corrupt());
                }
                // mdc_finish
                if ctx.use_mdcbuf {
                    return Err(bug());
                }
                if len != 20 {
                    return Err(corrupt());
                }
                let d = &mut ctx.dbg;
                let got = pkt.read_max(len, d)?;
                if got.is_empty() {
                    d.log("no mdc".into());
                    return Err(corrupt());
                }
                if got.len() != 20 {
                    d.log(format!("mdc_finish: read failed, res={}", got.len()));
                    return Err(corrupt());
                }
                if sha1(&src.buf[..start]) != got {
                    d.log("mdc_finish: mdc failed".into());
                    return Err(corrupt());
                }
                got_mdc = true;
            }
            _ => {
                ctx.dbg
                    .log(format!("process_data_packets: unexpected pkt tag={}", tag));
                return Err(corrupt());
            }
        }
    }
    if !got_data {
        ctx.dbg.log("process_data_packets: no data".into());
        return Err(corrupt());
    }
    if need_mdc && !got_mdc && !ctx.use_mdcbuf {
        ctx.dbg.log("process_data_packets: got no mdc".into());
        return Err(corrupt());
    }
    Ok(())
}

/// `parse_symenc_data` and `parse_symenc_mdc_data`
fn parse_symenc_data(ctx: &mut Ctx, pkt: &mut Rd, dst: &mut Vec<u8>, mdc: bool) -> R<()> {
    if mdc {
        let ver = pkt.getbyte(&mut ctx.dbg)?;
        if ver != 1 {
            ctx.dbg.log("parse_symenc_mdc_data: pkt ver != 1".into());
            return Err(corrupt());
        }
    }
    let mut cfb = Cfb::new(
        ctx.cipher_algo,
        &ctx.sess_key,
        !mdc,
        None,
        ctx.ignore_cipher_failure,
    )?;
    let enc = pkt.read_all(&mut ctx.dbg)?;
    let mut s = Rd::new(cfb.process(&enc, false)?);
    prefix_init(ctx, &mut s)?;
    process_data_packets(ctx, dst, &mut s, true, mdc)
}

/// `pgp_decrypt`
fn pgp_decrypt(ctx: &mut Ctx, data: &[u8], dst: &mut Vec<u8>) -> R<()> {
    let mut src = Rd::new(data.to_vec());
    let (mut got_key, mut got_data) = (false, false);
    while let Some((tag, len, kind)) = parse_pkt_hdr(&mut src, false, &mut ctx.dbg)? {
        let mut pkt = pkt_reader(&mut src, len, kind, &mut ctx.dbg)?;
        match tag {
            PKT_MARKER => skip_packet(&mut pkt, &mut ctx.dbg)?,
            PKT_PUBENCRYPTED_SESSKEY => {
                let r = parse_pubenc_sesskey(ctx, &mut pkt);
                got_key = true;
                r?;
            }
            PKT_SYMENCRYPTED_SESSKEY => {
                if got_key {
                    ctx.dbg
                        .log("pgp_decrypt: using first of several keys".into());
                    return Err(corrupt());
                }
                got_key = true;
                parse_symenc_sesskey(ctx, &mut pkt)?;
            }
            PKT_SYMENCRYPTED_DATA | PKT_SYMENCRYPTED_DATA_MDC => {
                let mdc = tag == PKT_SYMENCRYPTED_DATA_MDC;
                if !got_key {
                    ctx.dbg.log("pgp_decrypt: have data but no key".into());
                } else if got_data {
                    ctx.dbg.log(if mdc {
                        "pgp_decrypt: several data pkts not supported".into()
                    } else {
                        "pgp_decrypt: got second data packet".into()
                    });
                } else {
                    got_data = true;
                    ctx.disable_mdc = !mdc;
                    parse_symenc_data(ctx, &mut pkt, dst, mdc)?;
                    continue;
                }
                return Err(corrupt());
            }
            _ => {
                ctx.dbg
                    .log(format!("pgp_decrypt: unknown tag: 0x{:02x}", tag));
                return Err(corrupt());
            }
        }
    }
    if !got_data || ctx.corrupt_prefix {
        return Err(corrupt());
    }
    if ctx.unsupported_compr {
        return Err(px("Unsupported compression algorithm"));
    }
    if ctx.unexpected_binary {
        return Err(px("Not text data"));
    }
    Ok(())
}

// ---- the SQL functions (pgp-pgsql.c) ----

fn encrypt_internal(
    is_pub: bool,
    is_text: bool,
    data: &[u8],
    key: &[u8],
    args: Option<&[u8]>,
    notices: &mut Vec<PgError>,
) -> R<Datum> {
    let (mut ctx, _ex) = init_work(is_text, args)?;
    let mut r = if is_pub {
        read_key(&mut Rd::new(key.to_vec()), None, 0, &mut ctx.dbg).map(|k| {
            ctx.pub_key = Some(k);
        })
    } else if key.is_empty() {
        Err(arg_err())
    } else {
        ctx.sym_key = Some(key.to_vec());
        Ok(())
    };
    let mut out = Vec::new();
    if r.is_ok() {
        match pgp_encrypt(&mut ctx, data) {
            Ok(v) => out = v,
            Err(e) => r = Err(e),
        }
    }
    notices.append(&mut ctx.dbg.notices);
    r.map(|_| Datum::from_bytes(out))
}

fn decrypt_internal(
    is_pub: bool,
    need_text: bool,
    data: &[u8],
    key: &[u8],
    psw: Option<&[u8]>,
    args: Option<&[u8]>,
    notices: &mut Vec<PgError>,
) -> R<Datum> {
    let (mut ctx, ex) = init_work(need_text, args)?;
    let mut r = if is_pub {
        read_key(&mut Rd::new(key.to_vec()), psw, 1, &mut ctx.dbg).map(|k| {
            ctx.pub_key = Some(k);
        })
    } else if key.is_empty() {
        Err(arg_err())
    } else {
        ctx.sym_key = Some(key.to_vec());
        Ok(())
    };
    let mut out = Vec::new();
    if r.is_ok() {
        r = pgp_decrypt(&mut ctx, data, &mut out);
        if ex.expect {
            let mut n = Vec::new();
            check_expect(&ctx, &ex, &mut n);
            ctx.dbg.notices.append(&mut n);
        }
    }
    notices.append(&mut ctx.dbg.notices);
    r?;
    if need_text {
        // pg_verifymbstr; ponytail: the database encoding is assumed UTF8
        ext::mb::verify("UTF8", &out)?;
    }
    Ok(Datum::from_bytes(out))
}

/// `parse_key_value_arrays`
type Headers = (Vec<Vec<u8>>, Vec<Vec<u8>>);

fn key_value_arrays(k: &Datum, v: &Datum) -> R<Headers> {
    use ext::array::Array;
    let (ka, va) = (
        Array::decode(k.as_bytes(), &crate::hstore::TEXT)?,
        Array::decode(v.as_bytes(), &crate::hstore::TEXT)?,
    );
    if ka.ndim() > 1 || ka.ndim() != va.ndim() {
        return Err(error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "wrong number of array subscripts"
        ));
    }
    if ka.ndim() == 0 {
        return Ok((vec![], vec![]));
    }
    if ka.items.len() != va.items.len() {
        return Err(error!(
            sqlstate::ARRAY_SUBSCRIPT_ERROR,
            "mismatched array dimensions"
        ));
    }
    let (mut keys, mut vals) = (vec![], vec![]);
    for (k, v) in ka.items.iter().zip(&va.items) {
        let k = k.as_ref().ok_or_else(|| {
            error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "null value not allowed for header key"
            )
        })?;
        let k = k.as_bytes();
        if !k.is_ascii() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "header key must not contain non-ASCII characters"
            ));
        }
        if find_str(k, 0, b": ").is_some() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "header key must not contain \": \""
            ));
        }
        if k.contains(&b'\n') {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "header key must not contain newlines"
            ));
        }
        let v = v.as_ref().ok_or_else(|| {
            error!(
                sqlstate::NULL_VALUE_NOT_ALLOWED,
                "null value not allowed for header value"
            )
        })?;
        let v = v.as_bytes();
        if !v.is_ascii() {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "header value must not contain non-ASCII characters"
            ));
        }
        if v.contains(&b'\n') {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "header value must not contain newlines"
            ));
        }
        keys.push(k.to_vec());
        vals.push(v.to_vec());
    }
    Ok((keys, vals))
}

/// The pgp_* and armor symbols; `notices` gets the debug and `expect-*`
/// NOTICEs (also when the call fails). `None`: not one of ours.
pub fn call(symbol: &str, a: &[Datum], notices: &mut Vec<PgError>) -> Option<Result<Datum>> {
    let arg = |i: usize| a.get(i).map(|d| d.as_bytes());
    Some(match symbol {
        "pgp_sym_encrypt_text" | "pgp_sym_encrypt_bytea" => encrypt_internal(
            false,
            symbol.ends_with("text"),
            a[0].as_bytes(),
            a[1].as_bytes(),
            arg(2),
            notices,
        ),
        "pgp_pub_encrypt_text" | "pgp_pub_encrypt_bytea" => encrypt_internal(
            true,
            symbol.ends_with("text"),
            a[0].as_bytes(),
            a[1].as_bytes(),
            arg(2),
            notices,
        ),
        "pgp_sym_decrypt_text" | "pgp_sym_decrypt_bytea" => decrypt_internal(
            false,
            symbol.ends_with("text"),
            a[0].as_bytes(),
            a[1].as_bytes(),
            None,
            arg(2),
            notices,
        ),
        "pgp_pub_decrypt_text" | "pgp_pub_decrypt_bytea" => decrypt_internal(
            true,
            symbol.ends_with("text"),
            a[0].as_bytes(),
            a[1].as_bytes(),
            arg(2),
            arg(3),
            notices,
        ),
        "pgp_key_id_w" => key_id(a[0].as_bytes()).map(|s| Datum::from_bytes(s.into_bytes())),
        "pg_armor" => {
            let (k, v) = if a.len() == 3 {
                match key_value_arrays(&a[1], &a[2]) {
                    Ok(kv) => kv,
                    Err(e) => return Some(Err(e)),
                }
            } else {
                (vec![], vec![])
            };
            Ok(Datum::from_bytes(armor_encode(a[0].as_bytes(), &k, &v)))
        }
        "pg_dearmor" => armor_decode(a[0].as_bytes()).map(Datum::from_bytes),
        _ => return None,
    })
}
