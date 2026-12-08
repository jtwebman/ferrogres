//! contrib/pgcrypto (pgcrypto.c, px.c, px-hmac.c, openssl.c), without the
//! PGP functions. Stock Postgres is built against OpenSSL 3 without its
//! legacy provider, so Blowfish, DES and CAST5 fail the way it fails:
//! "Cipher cannot be initialized". `crypt` and `gen_salt` are in
//! [`crypt`]; they need the session (NOTICEs, the
//! `pgcrypto.builtin_crypto_enabled` setting) and are called from
//! crates/query.

mod bf_tables;
pub mod crypt;

use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::{Aes128, Aes192, Aes256};
use des::TdesEde3;
use errors::{error, sqlstate};
use sha1::Digest as _;
use types::{Builtin, Datum, Result, digest};

pub fn lookup(symbol: &str) -> Option<Builtin> {
    Some(match symbol {
        "pg_digest" => pg_digest,
        "pg_hmac" => pg_hmac,
        "pg_encrypt" => |a| cipher_fn(a, true, false),
        "pg_decrypt" => |a| cipher_fn(a, false, false),
        "pg_encrypt_iv" => |a| cipher_fn(a, true, true),
        "pg_decrypt_iv" => |a| cipher_fn(a, false, true),
        "pg_random_bytes" => pg_random_bytes,
        "pg_random_uuid" => |_| Ok(Datum::from_bytes(types::uuid::gen_random_uuid()?.to_vec())),
        // CheckFIPSMode: OpenSSL is not in FIPS mode
        "pg_check_fipsmode" => |_| Ok(Datum::from_bool(false)),
        // ponytail: the PGP functions are P1-318 slice b; the script needs
        // their symbols to exist
        "pgp_sym_encrypt_text"
        | "pgp_sym_encrypt_bytea"
        | "pgp_sym_decrypt_text"
        | "pgp_sym_decrypt_bytea"
        | "pgp_pub_encrypt_text"
        | "pgp_pub_encrypt_bytea"
        | "pgp_pub_decrypt_text"
        | "pgp_pub_decrypt_bytea"
        | "pgp_key_id_w"
        | "pg_armor"
        | "pg_dearmor"
        | "pgp_armor_headers" => |_| {
            Err(error!(
                sqlstate::FEATURE_NOT_SUPPORTED,
                "pgcrypto PGP functions are not implemented"
            ))
        },
        _ => return None,
    })
}

/// `find_provider`: the name downcased and cut to NAMEDATALEN - 1.
fn provider_name(b: &[u8]) -> String {
    let mut s = String::from_utf8_lossy(b).to_ascii_lowercase();
    if s.len() > 63 {
        let mut n = 63;
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
    }
    s
}

fn cannot_use(name: &str, why: &str) -> errors::PgError {
    error!(
        sqlstate::INVALID_PARAMETER_VALUE,
        "Cannot use \"%s\": %s", name, why
    )
}

// ---- digests ----

type HashFn = fn(&[u8]) -> Vec<u8>;

struct Hash {
    f: HashFn,
    block: usize,
}

/// `px_find_digest` (the OpenSSL names we know).
fn find_digest(name: &str) -> Option<Hash> {
    let (f, block): (HashFn, usize) = match name {
        "md5" => (|m| digest::md5(m).to_vec(), 64),
        "sha1" => (|m| sha1::Sha1::digest(m).to_vec(), 64),
        "sha224" => (digest::sha224, 64),
        "sha256" => (digest::sha256, 64),
        "sha384" => (digest::sha384, 128),
        "sha512" => (digest::sha512, 128),
        _ => return None,
    };
    Some(Hash { f, block })
}

fn pg_digest(a: &[Datum]) -> Result<Datum> {
    let name = provider_name(a[1].as_bytes());
    let h = find_digest(&name).ok_or_else(|| cannot_use(&name, "No such hash algorithm"))?;
    Ok(Datum::from_bytes((h.f)(a[0].as_bytes())))
}

/// `hmac(data, key, type)`: px-hmac.c.
fn pg_hmac(a: &[Datum]) -> Result<Datum> {
    let name = provider_name(a[2].as_bytes());
    let h = find_digest(&name).ok_or_else(|| cannot_use(&name, "No such hash algorithm"))?;
    let mut key = a[1].as_bytes().to_vec();
    if key.len() > h.block {
        key = (h.f)(&key);
    }
    key.resize(h.block, 0);
    let ipad: Vec<u8> = key.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = key.iter().map(|b| b ^ 0x5c).collect();
    let inner = (h.f)(&[&ipad, a[0].as_bytes()].concat());
    Ok(Datum::from_bytes((h.f)(&[&opad, &inner[..]].concat())))
}

fn pg_random_bytes(a: &[Datum]) -> Result<Datum> {
    let len = a[0].as_i32();
    if !(1..=1024).contains(&len) {
        return Err(error!(
            sqlstate::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION,
            "Length not in range"
        ));
    }
    let mut b = vec![0u8; len as usize];
    types::uuid::strong_random(&mut b)?;
    Ok(Datum::from_bytes(b))
}

// ---- ciphers ----

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Ecb,
    Cbc,
    Cfb,
}

enum Block {
    A128(Aes128),
    A192(Aes192),
    A256(Aes256),
    Tdes(TdesEde3),
}

impl Block {
    fn size(&self) -> usize {
        match self {
            Block::Tdes(_) => 8,
            _ => 16,
        }
    }

    fn enc(&self, b: &mut [u8]) {
        match self {
            Block::A128(c) => c.encrypt_block(GenericArray::from_mut_slice(b)),
            Block::A192(c) => c.encrypt_block(GenericArray::from_mut_slice(b)),
            Block::A256(c) => c.encrypt_block(GenericArray::from_mut_slice(b)),
            Block::Tdes(c) => c.encrypt_block(GenericArray::from_mut_slice(b)),
        }
    }

    fn dec(&self, b: &mut [u8]) {
        match self {
            Block::A128(c) => c.decrypt_block(GenericArray::from_mut_slice(b)),
            Block::A192(c) => c.decrypt_block(GenericArray::from_mut_slice(b)),
            Block::A256(c) => c.decrypt_block(GenericArray::from_mut_slice(b)),
            Block::Tdes(c) => c.decrypt_block(GenericArray::from_mut_slice(b)),
        }
    }
}

#[derive(Clone, Copy)]
enum Algo {
    /// Blowfish, DES, CAST5: OpenSSL's legacy provider (max key bytes, is Blowfish).
    Legacy(usize, bool),
    Aes(Mode),
    Des3(Mode),
}

/// `px_resolve_alias` + the cipher table of openssl.c.
fn find_cipher(name: &str) -> Option<Algo> {
    Some(match name {
        "bf" | "blowfish" | "blowfish-cbc" | "bf-cbc" | "blowfish-ecb" | "bf-ecb"
        | "blowfish-cfb" | "bf-cfb" => Algo::Legacy(56, true),
        "des" | "des-cbc" | "des-ecb" => Algo::Legacy(8, false),
        "cast5" | "cast5-cbc" | "cast5-ecb" => Algo::Legacy(16, false),
        "3des" | "3des-cbc" | "des3-cbc" => Algo::Des3(Mode::Cbc),
        "3des-ecb" | "des3-ecb" => Algo::Des3(Mode::Ecb),
        "aes" | "aes-cbc" | "rijndael" | "rijndael-cbc" => Algo::Aes(Mode::Cbc),
        "aes-ecb" | "rijndael-ecb" => Algo::Aes(Mode::Ecb),
        "aes-cfb" | "rijndael-cfb" => Algo::Aes(Mode::Cfb),
        _ => return None,
    })
}

/// `px_find_combo`: the algorithm and padding from `cipher/pad:pkcs`.
fn find_combo(name: &str) -> std::result::Result<(Algo, bool), &'static str> {
    let mut parts = name.split('/');
    let cipher = parts.next().unwrap_or("");
    let mut pad = None;
    for p in parts {
        if p.is_empty() {
            continue;
        }
        match p.split_once(':') {
            Some(("pad", v)) => pad = Some(v),
            Some(_) => return Err("Unknown option"),
            None => return Err("Badly formatted type"),
        }
    }
    let algo = find_cipher(cipher).ok_or("No such cipher algorithm")?;
    let padding = match pad {
        Some("pkcs") | None => true,
        Some("none") => false,
        Some(_) => return Err("No such cipher algorithm"),
    };
    Ok((algo, padding))
}

/// `encrypt`/`decrypt`/`encrypt_iv`/`decrypt_iv` (pgcrypto.c).
fn cipher_fn(a: &[Datum], encrypt: bool, with_iv: bool) -> Result<Datum> {
    let tname = provider_name(a[if with_iv { 3 } else { 2 }].as_bytes());
    let (algo, padding) = find_combo(&tname).map_err(|e| cannot_use(&tname, e))?;
    let data = a[0].as_bytes();
    let key = a[1].as_bytes();
    let iv = if with_iv { a[2].as_bytes() } else { &[] };
    let fname = match (encrypt, with_iv) {
        (true, false) => "encrypt",
        (false, false) => "decrypt",
        (true, true) => "encrypt_iv",
        (false, true) => "decrypt_iv",
    };
    match run_cipher(algo, padding, encrypt, data, key, iv) {
        Ok(v) => Ok(Datum::from_bytes(v)),
        Err(e) => Err(error!(
            sqlstate::EXTERNAL_ROUTINE_INVOCATION_EXCEPTION,
            "%s error: %s", fname, e
        )),
    }
}

/// `combo_init` and the cipher itself; errors are `px_strerror` texts.
fn run_cipher(
    algo: Algo,
    padding: bool,
    encrypt: bool,
    data: &[u8],
    key: &[u8],
    iv: &[u8],
) -> std::result::Result<Vec<u8>, &'static str> {
    let (ks, mode, blk) = match algo {
        Algo::Legacy(ks, bf) => {
            // bf_init: the strong-key probe fails without the legacy provider
            if bf && key.len().min(ks) > 16 {
                return Err("Key was too big");
            }
            return Err("Cipher cannot be initialized");
        }
        Algo::Aes(m) => (32, m, 16),
        Algo::Des3(m) => (24, m, 8),
    };
    let key = &key[..key.len().min(ks)];
    let block = match algo {
        Algo::Aes(_) => {
            let n = if key.len() <= 16 {
                16
            } else if key.len() <= 24 {
                24
            } else {
                32
            };
            let mut k = key.to_vec();
            k.resize(n, 0);
            match n {
                16 => Block::A128(Aes128::new_from_slice(&k).unwrap()),
                24 => Block::A192(Aes192::new_from_slice(&k).unwrap()),
                _ => Block::A256(Aes256::new_from_slice(&k).unwrap()),
            }
        }
        _ => {
            let mut k = key.to_vec();
            k.resize(24, 0);
            Block::Tdes(TdesEde3::new_from_slice(&k).unwrap())
        }
    };
    let mut ivb = iv[..iv.len().min(blk)].to_vec();
    ivb.resize(blk, 0);
    let bs = block.size();
    let fail = if encrypt {
        "Encryption failed"
    } else {
        "Decryption failed"
    };
    if mode == Mode::Cfb {
        // a stream: no padding (EVP ignores it)
        let mut out = Vec::with_capacity(data.len());
        let mut reg = ivb;
        for chunk in data.chunks(bs) {
            let mut ks = reg.clone();
            block.enc(&mut ks);
            let o: Vec<u8> = chunk.iter().zip(&ks).map(|(d, k)| d ^ k).collect();
            if o.len() == bs {
                reg = if encrypt { o.clone() } else { chunk.to_vec() };
            }
            out.extend(o);
        }
        return Ok(out);
    }
    let mut buf = data.to_vec();
    if encrypt {
        if padding {
            let n = bs - buf.len() % bs;
            buf.resize(buf.len() + n, n as u8);
        } else if !buf.len().is_multiple_of(bs) {
            return Err(fail);
        }
        let mut prev = ivb;
        for c in buf.chunks_mut(bs) {
            if mode == Mode::Cbc {
                c.iter_mut().zip(&prev).for_each(|(x, p)| *x ^= p);
            }
            block.enc(c);
            prev = c.to_vec();
        }
        Ok(buf)
    } else {
        if !buf.len().is_multiple_of(bs) || (padding && buf.is_empty()) {
            return Err(fail);
        }
        let mut prev = ivb;
        for c in buf.chunks_mut(bs) {
            let cipher_block = c.to_vec();
            block.dec(c);
            if mode == Mode::Cbc {
                c.iter_mut().zip(&prev).for_each(|(x, p)| *x ^= p);
            }
            prev = cipher_block;
        }
        if padding {
            let n = *buf.last().unwrap() as usize;
            if n == 0 || n > bs || buf[buf.len() - n..].iter().any(|&b| b as usize != n) {
                return Err(fail);
            }
            buf.truncate(buf.len() - n);
        }
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(x: &[u8]) -> Datum {
        Datum::from_bytes(x)
    }

    #[test]
    fn digests_and_hmac() {
        let d = pg_digest(&[b(b"abc"), b(b"sha1")]).unwrap();
        assert_eq!(d.as_bytes()[..4], [0xa9, 0x99, 0x3e, 0x36]);
        // RFC 2202 test case 2
        let h = pg_hmac(&[b(b"what do ya want for nothing?"), b(b"Jefe"), b(b"md5")]).unwrap();
        assert_eq!(h.as_bytes()[..4], [0x75, 0x0c, 0x78, 0x3e]);
    }

    #[test]
    fn aes_roundtrip() {
        let e = run_cipher(
            Algo::Aes(Mode::Cbc),
            true,
            true,
            b"foo",
            b"0123456",
            b"abcd",
        )
        .unwrap();
        assert_eq!(e.len(), 16);
        let d = run_cipher(Algo::Aes(Mode::Cbc), true, false, &e, b"0123456", b"abcd").unwrap();
        assert_eq!(d, b"foo");
    }

    #[test]
    fn crypt_known() {
        let mut n = Vec::new();
        let c = crypt::crypt(b"foox", b"NB", &mut n).unwrap().unwrap();
        assert_eq!(c, b"NB53EGGqrrb5E".to_vec());
    }
}
