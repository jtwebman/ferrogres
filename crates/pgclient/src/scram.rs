//! The client side of SCRAM-SHA-256 without channel binding (RFC 5802,
//! RFC 7677).
// matches src/interfaces/libpq/fe-auth-scram.c
// ponytail: no SASLprep of the password (ASCII passwords are unaffected).

use types::digest::{hmac_sha256, pbkdf2_sha256, sha256};

pub(crate) struct Client {
    password: String,
    nonce: String,
    first_bare: String,
    /// The AuthMessage and SaltedPassword, after the server's first message.
    state: Option<(String, Vec<u8>)>,
}

impl Client {
    pub fn new(password: &str) -> Client {
        let mut raw = [0u8; 18];
        let _ = types::uuid::strong_random(&mut raw);
        Client::with_nonce(password, &b64(&raw))
    }

    fn with_nonce(password: &str, nonce: &str) -> Client {
        Client {
            password: password.to_string(),
            nonce: nonce.to_string(),
            first_bare: format!("n=,r={nonce}"),
            state: None,
        }
    }

    /// client-first-message.
    pub fn first_message(&self) -> String {
        format!("n,,{}", self.first_bare)
    }

    /// client-final-message for server-first-message `server_first`.
    pub fn final_message(&mut self, server_first: &[u8]) -> Result<String, String> {
        let sf = String::from_utf8_lossy(server_first).into_owned();
        let attr = |k: &str| {
            sf.split(',')
                .find_map(|a| a.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
                .map(str::to_string)
        };
        let bad = || "malformed SCRAM message".to_string();
        let nonce = attr("r").ok_or_else(bad)?;
        if !nonce.starts_with(&self.nonce) {
            return Err("invalid SCRAM response (nonce mismatch)".into());
        }
        let salt = unb64(&attr("s").ok_or_else(bad)?).ok_or_else(bad)?;
        let iters: u32 = attr("i").and_then(|i| i.parse().ok()).ok_or_else(bad)?;
        let salted = pbkdf2_sha256(self.password.as_bytes(), &salt, iters);
        let without_proof = format!("c=biws,r={nonce}");
        let auth = format!("{},{sf},{without_proof}", self.first_bare);
        let client_key = hmac_sha256(&salted, b"Client Key");
        let sig = hmac_sha256(&sha256(&client_key), auth.as_bytes());
        let proof: Vec<u8> = client_key.iter().zip(&sig).map(|(a, b)| a ^ b).collect();
        self.state = Some((auth, salted));
        Ok(format!("{without_proof},p={}", b64(&proof)))
    }

    /// Checks server-final-message `server_final`.
    pub fn verify(&self, server_final: &[u8]) -> Result<(), String> {
        let (auth, salted) = self.state.as_ref().ok_or("malformed SCRAM message")?;
        let sf = String::from_utf8_lossy(server_final);
        if let Some(e) = sf.strip_prefix("e=") {
            return Err(format!("error received from server in SCRAM exchange: {e}"));
        }
        let v = sf
            .strip_prefix("v=")
            .and_then(unb64)
            .ok_or("malformed SCRAM message")?;
        let server_key = hmac_sha256(salted, b"Server Key");
        if hmac_sha256(&server_key, auth.as_bytes()) != v {
            return Err("incorrect server signature".into());
        }
        Ok(())
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn b64(data: &[u8]) -> String {
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(B64[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

pub(crate) fn unb64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for ch in s.bytes().filter(|&c| c != b'=') {
        acc = acc << 6 | B64.iter().position(|&b| b == ch)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7677 section 3 (user "user", password "pencil"; our bare
    /// message has an empty user like libpq's, so build the RFC's by hand).
    #[test]
    fn rfc7677() {
        let mut c = Client::with_nonce("pencil", "rOprNGfwEbeRWgbNEkqO");
        c.first_bare = "n=user,r=rOprNGfwEbeRWgbNEkqO".into();
        let fin = c
            .final_message(
                b"r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096",
            )
            .unwrap();
        assert_eq!(
            fin,
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ="
        );
        c.verify(b"v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
            .unwrap();
        assert_eq!(unb64(&b64(b"abcde")).unwrap(), b"abcde");
    }
}
