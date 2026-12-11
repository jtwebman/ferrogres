//! Password storage: `encrypt_password`, `get_password_type` (src/backend/libpq/crypt.c),
//! SCRAM secret building and parsing (src/backend/libpq/auth-scram.c
//! `pg_be_scram_build_secret`, `parse_scram_secret`; src/common/scram-common.c
//! `scram_build_secret`) and `pg_md5_encrypt` (src/common/md5_common.c).
// ponytail: SASLprep checks only controls, private use and non-characters
// as prohibited output (not the C.6-C.9 tables or the bidi rule): such a
// password is hashed normalized here where libpq would use it raw.

use errors::{PgError, Result, args, error, report, sqlstate};
use types::digest::{hmac_sha256, md5, pbkdf2_sha256, sha256};
use types::{binary_decode, binary_encode};

const MD5_PASSWD_LEN: usize = 35;
const MAX_ENCRYPTED_PASSWORD_LEN: usize = 512;
const SCRAM_SALT_LEN: usize = 16;

#[derive(PartialEq, Clone, Copy)]
pub enum PasswordType {
    Plaintext,
    Md5,
    Scram,
}

fn b64(b: &[u8]) -> String {
    String::from_utf8(binary_encode(b, b"base64").unwrap_or_default()).unwrap_or_default()
}

fn hex(b: &[u8]) -> String {
    String::from_utf8(binary_encode(b, b"hex").unwrap_or_default()).unwrap_or_default()
}

/// strtol(..., 10) accepting the whole string (an empty string counts, as in C).
fn strtol_all(s: &str) -> bool {
    let t = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    t.is_empty() || t.parse::<i32>().is_ok()
}

/// `pg_saslprep` (src/common/saslprep.c, RFC 4013): map, NFKC-normalize;
/// a password that isn't valid UTF-8 or is prohibited is used as given.
pub fn saslprep(p: &str) -> String {
    if p.is_ascii() {
        return p.to_string();
    }
    let in_ranges = |c: u32, r: &[(u32, u32)]| r.iter().any(|&(a, b)| (a..=b).contains(&c));
    const SPACES: &[(u32, u32)] = &[
        (0xA0, 0xA0),
        (0x1680, 0x1680),
        (0x2000, 0x200B),
        (0x202F, 0x202F),
        (0x205F, 0x205F),
        (0x3000, 0x3000),
    ];
    const NOTHING: &[(u32, u32)] = &[
        (0xAD, 0xAD),
        (0x34F, 0x34F),
        (0x1806, 0x1806),
        (0x180B, 0x180D),
        (0x200B, 0x200D),
        (0x2060, 0x2060),
        (0xFE00, 0xFE0F),
        (0xFEFF, 0xFEFF),
    ];
    const PROHIBITED: &[(u32, u32)] = &[
        (0, 0x1F),
        (0x7F, 0xA0),
        (0xE000, 0xF8FF),
        (0xFDD0, 0xFDEF),
        (0xFFFE, 0xFFFF),
        (0xF0000, 0x10FFFF),
    ];
    let mapped: String = p
        .chars()
        .filter(|&c| !in_ranges(c as u32, NOTHING))
        .map(|c| if in_ranges(c as u32, SPACES) { ' ' } else { c })
        .collect();
    let Ok(out) = types::unicode_normalize(mapped.as_bytes(), b"NFKC") else {
        return p.to_string();
    };
    let out = String::from_utf8(out).unwrap_or_default();
    if out.is_empty() || out.chars().any(|c| in_ranges(c as u32, PROHIBITED)) {
        return p.to_string();
    }
    out
}

/// matches parse_scram_secret: (iterations, salt, StoredKey)
fn parse_scram_secret(secret: &str) -> Option<(i32, Vec<u8>, Vec<u8>)> {
    let (scheme, rest) = secret.split_once('$')?;
    let (iters, rest) = rest.split_once(':')?;
    let (salt, rest) = rest.split_once('$')?;
    let (stored, server) = rest.split_once(':')?;
    let key = |k: &str| {
        binary_decode(k.as_bytes(), b"base64")
            .ok()
            .filter(|v| v.len() == 32)
    };
    let salt = binary_decode(salt.as_bytes(), b"base64").ok()?;
    let (stored, _) = (key(stored)?, key(server)?);
    (scheme == "SCRAM-SHA-256" && strtol_all(iters))
        .then(|| (iters.trim_start().parse().unwrap_or(0), salt, stored))
}

/// `plain_crypt_verify(role, secret, password)` (crypt.c): does the stored
/// secret match `password`?
pub fn verifies(role: &str, secret: &str, password: &str) -> bool {
    match get_password_type(secret) {
        PasswordType::Md5 => {
            secret == format!("md5{}", hex(&md5(format!("{password}{role}").as_bytes())))
        }
        PasswordType::Scram => parse_scram_secret(secret).is_some_and(|(it, salt, stored)| {
            let salted = pbkdf2_sha256(saslprep(password).as_bytes(), &salt, it.max(1) as u32);
            sha256(&hmac_sha256(&salted, b"Client Key")) == stored
        }),
        PasswordType::Plaintext => secret == password,
    }
}

/// `plain_crypt_verify(role, secret, "")`: does the stored secret match the
/// empty password?
pub fn verifies_empty(role: &str, secret: &str) -> bool {
    verifies(role, secret, "")
}

/// matches crypt.c get_password_type
pub fn get_password_type(p: &str) -> PasswordType {
    if p.len() == MD5_PASSWD_LEN
        && p.starts_with("md5")
        && p[3..]
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        PasswordType::Md5
    } else if parse_scram_secret(p).is_some() {
        PasswordType::Scram
    } else {
        PasswordType::Plaintext
    }
}

/// 16 random bytes from the OS. Kept separate so WASM can swap it.
fn random_salt() -> Result<[u8; SCRAM_SALT_LEN]> {
    use std::io::Read;
    let mut b = [0u8; SCRAM_SALT_LEN];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|_| error!(sqlstate::INTERNAL_ERROR, "could not generate random salt"))?;
    Ok(b)
}

/// matches scram_build_secret (SHA-256)
fn scram_secret(password: &str, iterations: i32) -> Result<String> {
    let salt = random_salt()?;
    let salted = pbkdf2_sha256(
        saslprep(password).as_bytes(),
        &salt,
        iterations.max(1) as u32,
    );
    let stored = sha256(&hmac_sha256(&salted, b"Client Key"));
    let server = hmac_sha256(&salted, b"Server Key");
    Ok(format!(
        "SCRAM-SHA-256${iterations}:{}${}:{}",
        b64(&salt),
        b64(&stored),
        b64(&server)
    ))
}

/// matches crypt.c encrypt_password; `md5_warnings` is the GUC md5_password_warnings.
/// A warning, if any, is pushed on `notices`.
pub fn encrypt_password(
    target: PasswordType,
    role: &str,
    password: &str,
    scram_iterations: i32,
    md5_warnings: bool,
    notices: &mut Vec<PgError>,
) -> Result<String> {
    let enc = if get_password_type(password) != PasswordType::Plaintext {
        password.to_string()
    } else if target == PasswordType::Md5 {
        let mut m = password.as_bytes().to_vec();
        m.extend_from_slice(role.as_bytes());
        format!("md5{}", hex(&md5(&m)))
    } else {
        scram_secret(password, scram_iterations)?
    };
    if enc.len() > MAX_ENCRYPTED_PASSWORD_LEN {
        return Err(error!(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "encrypted password is too long"
        )
        .detail(
            "Encrypted passwords must be no longer than %d bytes.",
            args![MAX_ENCRYPTED_PASSWORD_LEN as i32],
        ));
    }
    if md5_warnings && get_password_type(&enc) == PasswordType::Md5 {
        notices.push(
            report!(
                Warning,
                sqlstate::WARNING_DEPRECATED_FEATURE,
                "setting an MD5-encrypted password"
            )
            .detail(
                "MD5 password support is deprecated and will be removed in a future release of PostgreSQL.",
                args![],
            )
            .hint(
                "Refer to the PostgreSQL documentation for details about migrating to another password type.",
                args![],
            ),
        );
    }
    Ok(enc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types() {
        assert!(get_password_type("md5cd3578025fe2c3d7ed1b9a9b26238b70") == PasswordType::Md5);
        assert!(
            get_password_type("md5CD3578025fe2c3d7ed1b9a9b26238b70") == PasswordType::Plaintext
        );
        assert!(get_password_type("SCRAM-SHA-256$1234") == PasswordType::Plaintext);
        let s = scram_secret("foo", 4096).unwrap();
        assert!(get_password_type(&s) == PasswordType::Scram);
        assert!(
            get_password_type(
                "SCRAM-SHA-256$4096:VLK4RMaQLCvNtQ==$6YtlR4t69SguDiwFvbVgVZtuz6gpJQQqUMZ7IQJK5yI=:ps75jrHeYU4lXCcXI4O8oIdJ3eO8o2jirjruw9phBTo="
            ) == PasswordType::Scram
        );
        assert_eq!(saslprep("\u{aa}"), "a");
        assert_eq!(saslprep("I\u{ad}X"), "IX");
        assert_eq!(saslprep("\u{2168}"), "IX");
        assert_eq!(saslprep("foo\u{7}bar"), "foo\u{7}bar");
        let mut n = Vec::new();
        let e = encrypt_password(PasswordType::Md5, "u", "p", 4096, false, &mut n).unwrap();
        assert_eq!(e, "md5".to_string() + &hex(&md5(b"pu")));
    }
}
