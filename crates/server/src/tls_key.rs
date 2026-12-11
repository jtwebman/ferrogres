//! Encrypted private keys for `ssl_passphrase_command`: PKCS#8
//! EncryptedPrivateKeyInfo with PBES2 (PBKDF2 + AES-CBC), which is what
//! OpenSSL 3 writes for `openssl pkey -aes256`. Stands in for the PEM
//! passphrase handling OpenSSL does inside `SSL_CTX_use_PrivateKey_file`.
//! Other schemes (scrypt, PBES1, the old `Proc-Type: 4,ENCRYPTED` PEM) are
//! refused with "unsupported".

use aws_lc_rs::cipher::{
    AES_128, AES_256, DecryptionContext, PaddedBlockDecryptingKey, UnboundCipherKey,
};
use aws_lc_rs::{iv::FixedLength, pbkdf2};
use std::num::NonZeroU32;

pub const BEGIN: &str = "-----BEGIN ENCRYPTED PRIVATE KEY-----";
const END: &str = "-----END ENCRYPTED PRIVATE KEY-----";

/// One DER TLV: (tag, contents, rest).
fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, b) = b.split_first()?;
    let (&l, b) = b.split_first()?;
    let (len, b) = if l < 0x80 {
        (l as usize, b)
    } else {
        let n = (l & 0x7f) as usize;
        if n == 0 || n > 4 || b.len() < n {
            return None;
        }
        (b[..n].iter().fold(0, |a, &x| a << 8 | x as usize), &b[n..])
    };
    (b.len() >= len).then(|| (tag, &b[..len], &b[len..]))
}

/// The contents of the next TLV, which must have `tag`.
fn expect<'a>(b: &mut &'a [u8], tag: u8) -> Option<&'a [u8]> {
    let (t, v, rest) = tlv(b)?;
    *b = rest;
    (t == tag).then_some(v)
}

/// Base64 of the first encrypted-key section of a PEM file: its DER, or
/// `None` when the file has none.
pub fn pem_section(text: &str) -> Option<Vec<u8>> {
    let body = text.split_once(BEGIN)?.1.split_once(END)?.0;
    let b64: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    types::binary_decode(b64.as_bytes(), b"base64").ok()
}

/// Decrypts an EncryptedPrivateKeyInfo to the PKCS#8 PrivateKeyInfo DER.
/// The error is OpenSSL's reason ("bad decrypt", ...).
pub fn decrypt(der: &[u8], passphrase: &[u8]) -> Result<Vec<u8>, &'static str> {
    const BAD: &str = "bad decrypt";
    const UNSUPPORTED: &str = "unsupported";
    let mut top = expect(&mut &*der, 0x30).ok_or(BAD)?;
    let mut alg = expect(&mut top, 0x30).ok_or(BAD)?;
    let data = expect(&mut top, 0x04).ok_or(BAD)?;
    // PBES2 (1.2.840.113549.1.5.13)
    if expect(&mut alg, 0x06) != Some(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 5, 13]) {
        return Err(UNSUPPORTED);
    }
    let mut params = expect(&mut alg, 0x30).ok_or(BAD)?;
    let mut kdf = expect(&mut params, 0x30).ok_or(BAD)?;
    let mut scheme = expect(&mut params, 0x30).ok_or(BAD)?;
    // PBKDF2 (1.2.840.113549.1.5.12)
    if expect(&mut kdf, 0x06) != Some(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 5, 12]) {
        return Err(UNSUPPORTED);
    }
    let mut kp = expect(&mut kdf, 0x30).ok_or(BAD)?;
    let salt = expect(&mut kp, 0x04).ok_or(BAD)?;
    let iter = expect(&mut kp, 0x02).ok_or(BAD)?;
    let iter = iter.iter().fold(0u32, |a, &x| a << 8 | x as u32);
    let iter = NonZeroU32::new(iter).ok_or(BAD)?;
    // optional keyLength, then the PRF (default hmacWithSHA1)
    let mut prf = pbkdf2::PBKDF2_HMAC_SHA1;
    while let Some((t, v, rest)) = tlv(kp) {
        kp = rest;
        if t == 0x30 {
            let mut v = v;
            prf = match expect(&mut v, 0x06) {
                Some([0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 2, 7]) => pbkdf2::PBKDF2_HMAC_SHA1,
                Some([0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 2, 9]) => pbkdf2::PBKDF2_HMAC_SHA256,
                Some([0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 2, 10]) => pbkdf2::PBKDF2_HMAC_SHA384,
                Some([0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 2, 11]) => pbkdf2::PBKDF2_HMAC_SHA512,
                _ => return Err(UNSUPPORTED),
            };
        }
    }
    // aes-128-cbc / aes-256-cbc (2.16.840.1.101.3.4.1.2 / .42)
    let (aes, klen) = match expect(&mut scheme, 0x06) {
        Some([0x60, 0x86, 0x48, 1, 0x65, 3, 4, 1, 2]) => (&AES_128, 16),
        Some([0x60, 0x86, 0x48, 1, 0x65, 3, 4, 1, 0x2a]) => (&AES_256, 32),
        _ => return Err(UNSUPPORTED),
    };
    let iv = expect(&mut scheme, 0x04).ok_or(BAD)?;
    let iv = FixedLength::<16>::try_from(iv).map_err(|_| BAD)?;
    let mut key = vec![0u8; klen];
    pbkdf2::derive(prf, iter, salt, passphrase, &mut key);
    let key = UnboundCipherKey::new(aes, &key).map_err(|_| BAD)?;
    let key = PaddedBlockDecryptingKey::cbc_pkcs7(key).map_err(|_| BAD)?;
    let mut buf = data.to_vec();
    let n = key
        .decrypt(&mut buf, DecryptionContext::Iv128(iv))
        .map_err(|_| BAD)?
        .len();
    buf.truncate(n);
    // a wrong passphrase that happens to unpad is still not a SEQUENCE
    (buf.first() == Some(&0x30)).then_some(buf).ok_or(BAD)
}

#[cfg(test)]
mod tests {
    #[test]
    fn decrypts_openssl_pkey_aes256() {
        // upstream/src/test/ssl/ssl/server-password.key, passphrase secret1
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../upstream/src/test/ssl/ssl/server-password.key"
        ));
        let Ok(text) = text else { return };
        let der = super::pem_section(&text).unwrap();
        assert!(super::decrypt(&der, b"secret1").is_ok());
        assert_eq!(super::decrypt(&der, b"wrong").unwrap_err(), "bad decrypt");
    }
}
