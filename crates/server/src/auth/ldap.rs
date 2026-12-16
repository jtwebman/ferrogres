//! LDAP authentication: `auth.c` `CheckLDAPAuth`, `InitializeLDAPConnection`,
//! `FormatSearchFilter`, `errdetail_for_ldap`, on a small LDAPv3 client of
//! our own (RFC 4511: simple bind, search, StartTLS, unbind; RFC 4515
//! search filters as OpenLDAP's `ldap_pvt_put_filter` reads them).
//! Blocking I/O; every connect/read/write is bounded by
//! `authentication_timeout`. TLS (ldaps, StartTLS) through rustls with
//! the hybrid ML-KEM groups (classical ones too with
//! `ferrogres.allow_classical_crypto`); `LDAPTLS_REQCERT` and
//! `LDAPTLS_CACERT` are read from the environment like libldap does.

use super::ber::{self, Reader};
use errors::{Msg, PgError, args, sqlstate};
use query::hba::LdapOpts;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// libldap's API result codes.
const SERVER_DOWN: i32 = -1;
const DECODING_ERROR: i32 = -4;
const TIMEOUT: i32 = -5;
const FILTER_ERROR: i32 = -7;
const CONNECT_ERROR: i32 = -11;

/// An LDAP failure: the result code and the server's diagnostic message.
#[derive(Debug)]
pub struct LdapError {
    pub code: i32,
    pub diag: Option<String>,
}

fn err(code: i32) -> LdapError {
    LdapError { code, diag: None }
}

/// `ldap_err2string` (OpenLDAP's texts).
pub fn err2string(code: i32) -> &'static str {
    match code {
        0 => "Success",
        1 => "Operations error",
        2 => "Protocol error",
        3 => "Time limit exceeded",
        4 => "Size limit exceeded",
        5 => "Compare False",
        6 => "Compare True",
        7 => "Authentication method not supported",
        8 => "Strong(er) authentication required",
        9 => "Partial results and referral received",
        10 => "Referral",
        11 => "Administrative limit exceeded",
        12 => "Critical extension is unavailable",
        13 => "Confidentiality required",
        14 => "SASL bind in progress",
        16 => "No such attribute",
        17 => "Undefined attribute type",
        18 => "Inappropriate matching",
        19 => "Constraint violation",
        20 => "Type or value exists",
        21 => "Invalid syntax",
        32 => "No such object",
        33 => "Alias problem",
        34 => "Invalid DN syntax",
        35 => "Entry is a leaf",
        36 => "Alias dereferencing problem",
        47 => "Proxy Authorization Failure",
        48 => "Inappropriate authentication",
        49 => "Invalid credentials",
        50 => "Insufficient access",
        51 => "Server is busy",
        52 => "Server is unavailable",
        53 => "Server is unwilling to perform",
        54 => "Loop detected",
        64 => "Naming violation",
        65 => "Object class violation",
        66 => "Operation not allowed on non-leaf",
        67 => "Operation not allowed on RDN",
        68 => "Already exists",
        69 => "Cannot modify object class",
        70 => "Results too large",
        71 => "Operation affects multiple DSAs",
        76 => "Virtual List View error",
        80 => "Other (e.g., implementation specific) error",
        118 => "Cancelled",
        119 => "No Operation to Cancel",
        120 => "Too Late to Cancel",
        121 => "Cannot Cancel",
        122 => "Assertion Failed",
        123 => "Proxied Authorization Denied",
        -1 => "Can't contact LDAP server",
        -2 => "Local error",
        -3 => "Encoding error",
        -4 => "Decoding error",
        -5 => "Timed out",
        -6 => "Unknown authentication method",
        -7 => "Bad search filter",
        -8 => "User cancelled operation",
        -9 => "Bad parameter to an ldap routine",
        -10 => "Out of memory",
        -11 => "Connect error",
        -12 => "Not Supported",
        -13 => "Control not found",
        -14 => "No results returned",
        -15 => "More results to return",
        -16 => "Client Loop",
        -17 => "Referral Limit Exceeded",
        _ => "Unknown error",
    }
}

// ---------------------------------------------------------------------
// Search filters (RFC 4515)

/// Filter CHOICE tags.
const F_AND: u8 = 0xa0;
const F_OR: u8 = 0xa1;
const F_NOT: u8 = 0xa2;
const F_EQ: u8 = 0xa3;
const F_SUBSTRINGS: u8 = 0xa4;
const F_GE: u8 = 0xa5;
const F_LE: u8 = 0xa6;
const F_PRESENT: u8 = 0x87;
const F_APPROX: u8 = 0xa8;
const F_EXT: u8 = 0xa9;

/// Nesting bound (the filter comes from pg_hba.conf; no stack overflow).
const MAX_FILTER_DEPTH: usize = 64;

/// A filter string as BER (`ldap_pvt_put_filter`); `None`: "Bad search
/// filter". A string without parentheses is one item, as in OpenLDAP.
pub fn encode_filter(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut p = FilterParser { b, i: 0, depth: 0 };
    p.ws();
    let f = if p.b.get(p.i) == Some(&b'(') {
        p.filter()?
    } else {
        let start = p.i;
        let end = item_end(b, start)?;
        p.i = end;
        item(&b[start..end])?
    };
    p.ws();
    (p.i == b.len()).then_some(f)
}

struct FilterParser<'a> {
    b: &'a [u8],
    i: usize,
    depth: usize,
}

impl FilterParser<'_> {
    fn ws(&mut self) {
        while self.b.get(self.i) == Some(&b' ') {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: u8) -> Option<()> {
        (self.b.get(self.i) == Some(&c)).then(|| self.i += 1)
    }

    /// `( filtercomp )`
    fn filter(&mut self) -> Option<Vec<u8>> {
        self.ws();
        self.eat(b'(')?;
        self.depth += 1;
        if self.depth > MAX_FILTER_DEPTH {
            return None;
        }
        self.ws();
        let f = match *self.b.get(self.i)? {
            c @ (b'&' | b'|') => {
                self.i += 1;
                let mut list = Vec::new();
                loop {
                    self.ws();
                    if self.b.get(self.i)? == &b')' {
                        break;
                    }
                    list.push(self.filter()?);
                }
                ber::seq(if c == b'&' { F_AND } else { F_OR }, &list)
            }
            b'!' => {
                self.i += 1;
                ber::tlv(F_NOT, &self.filter()?)
            }
            _ => {
                let start = self.i;
                let end = item_end(self.b, start)?;
                self.i = end;
                item(&self.b[start..end])?
            }
        };
        self.ws();
        self.eat(b')')?;
        self.depth -= 1;
        Some(f)
    }
}

/// Where an item starting at `start` ends: at its unescaped closing
/// parenthesis, or the end of the string (balance counted as OpenLDAP).
fn item_end(b: &[u8], start: usize) -> Option<usize> {
    let (mut bal, mut esc) = (1, false);
    let mut i = start;
    while i < b.len() {
        if !esc {
            match b[i] {
                b'(' => bal += 1,
                b')' => bal -= 1,
                _ => {}
            }
        }
        if bal == 0 {
            return Some(i);
        }
        esc = b[i] == b'\\' && !esc;
        i += 1;
    }
    (bal == 1).then_some(i)
}

/// `ldap_is_oid`: a numeric OID or a descriptor.
fn is_oid(s: &[u8]) -> bool {
    match s.first() {
        Some(c) if c.is_ascii_alphabetic() => {
            s.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        }
        Some(c) if c.is_ascii_digit() => s
            .split(|&c| c == b'.')
            .all(|p| !p.is_empty() && p.iter().all(u8::is_ascii_digit)),
        _ => false,
    }
}

/// `ldap_is_desc`: an attribute type with `;options`.
fn is_desc(s: &[u8]) -> bool {
    let mut parts = s.split(|&c| c == b';');
    parts.next().is_some_and(is_oid)
        && parts.all(|o| !o.is_empty() && o.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-'))
}

/// `ldap_pvt_filter_value_unescape`: `\XX` (and the LDAPv2 `\(`, `\)`,
/// `\*`, `\\`); unescaped parentheses and `*` are errors.
fn unescape(v: &[u8]) -> Option<Vec<u8>> {
    let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::with_capacity(v.len());
    let mut i = 0;
    while i < v.len() {
        match v[i] {
            b'(' | b')' | b'*' => return None,
            b'\\' => {
                i += 1;
                match (hex(v.get(i)), v.get(i)) {
                    (Some(h), _) => {
                        out.push((h * 16 + hex(v.get(i + 1))?) as u8);
                        i += 1;
                    }
                    (None, Some(&c @ (b'(' | b')' | b'*' | b'\\'))) => out.push(c),
                    _ => return None,
                }
            }
            c => out.push(c),
        }
        i += 1;
    }
    Some(out)
}

/// The value split at its unescaped `*`s.
fn split_stars(v: &[u8]) -> Vec<&[u8]> {
    let (mut parts, mut start, mut esc) = (Vec::new(), 0, false);
    for (i, &c) in v.iter().enumerate() {
        if c == b'*' && !esc {
            parts.push(&v[start..i]);
            start = i + 1;
        }
        esc = c == b'\\' && !esc;
    }
    parts.push(&v[start..]);
    parts
}

fn ava(tag: u8, attr: &[u8], v: &[u8]) -> Option<Vec<u8>> {
    if !is_desc(attr) {
        return None;
    }
    Some(ber::seq(
        tag,
        &[
            ber::tlv(ber::OCTET_STRING, attr),
            ber::tlv(ber::OCTET_STRING, &unescape(v)?),
        ],
    ))
}

/// `put_simple_filter`: `attr=value`, `~=`, `>=`, `<=`, `=*`,
/// substrings, extensible match.
fn item(s: &[u8]) -> Option<Vec<u8>> {
    let eq = s.iter().position(|&c| c == b'=')?;
    let (lhs, v) = (&s[..eq], &s[eq + 1..]);
    let attr = &lhs[..lhs.len().saturating_sub(1)];
    match lhs.last()? {
        b'~' => ava(F_APPROX, attr, v),
        b'>' => ava(F_GE, attr, v),
        b'<' => ava(F_LE, attr, v),
        b':' => extensible(attr, v),
        _ if !is_desc(lhs) => None,
        _ if v == b"*" => Some(ber::tlv(F_PRESENT, lhs)),
        _ => {
            let parts = split_stars(v);
            if parts.len() == 1 {
                return ava(F_EQ, lhs, v);
            }
            let last = parts.len() - 1;
            let mut subs = Vec::new();
            for (i, p) in parts.iter().enumerate() {
                let tag = match i {
                    0 => 0x80,
                    _ if i == last => 0x82,
                    _ => 0x81,
                };
                if p.is_empty() && tag != 0x81 {
                    continue;
                }
                let u = unescape(p)?;
                if u.is_empty() {
                    return None;
                }
                subs.push(ber::tlv(tag, &u));
            }
            Some(ber::seq(
                F_SUBSTRINGS,
                &[
                    ber::tlv(ber::OCTET_STRING, lhs),
                    ber::seq(ber::SEQUENCE, &subs),
                ],
            ))
        }
    }
}

/// `type [:dn] [:rule] := value` or `[:dn]:rule := value`.
fn extensible(lhs: &[u8], v: &[u8]) -> Option<Vec<u8>> {
    let (mut ty, mut dn, mut rule): (&[u8], bool, &[u8]) = (lhs, false, b"");
    if let Some(c) = lhs.iter().position(|&c| c == b':') {
        ty = &lhs[..c];
        let rest = &lhs[c + 1..];
        match rest.iter().position(|&c| c == b':') {
            None if rest.eq_ignore_ascii_case(b"dn") => {
                if !is_desc(ty) {
                    return None;
                }
                dn = true;
            }
            None => rule = rest,
            Some(c2) => {
                if !rest[..c2].eq_ignore_ascii_case(b"dn") {
                    return None;
                }
                dn = true;
                rule = &rest[c2 + 1..];
            }
        }
    }
    if (ty.is_empty() && rule.is_empty())
        || (!ty.is_empty() && !is_desc(ty))
        || (!rule.is_empty() && !is_oid(rule))
    {
        return None;
    }
    let mut parts = Vec::new();
    if !rule.is_empty() {
        parts.push(ber::tlv(0x81, rule));
    }
    if !ty.is_empty() {
        parts.push(ber::tlv(0x82, ty));
    }
    parts.push(ber::tlv(0x83, &unescape(v)?));
    if dn {
        parts.push(ber::tlv(0x84, &[0xff]));
    }
    Some(ber::seq(F_EXT, &parts))
}

// ---------------------------------------------------------------------
// The client

enum Stream {
    Plain(TcpStream),
    #[cfg(feature = "tls")]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(b),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.read(b),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.write(b),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Stream::Plain(s) => s.flush(),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.flush(),
        }
    }
}

/// Bound on one message from the server (an entry has only its DN here).
const MAX_MESSAGE: usize = 1 << 20;

/// A connection to the first reachable server of a list, made at the
/// first operation like libldap's `ldap_initialize`.
pub struct Client {
    hosts: Vec<(String, u16)>,
    ldaps: bool,
    timeout: Duration,
    tls: Tls,
    stream: Option<Stream>,
    /// The host `stream` is connected to (names its certificate).
    host: String,
    msgid: i64,
}

impl Client {
    pub fn new(hosts: Vec<(String, u16)>, ldaps: bool, timeout: Duration, tls: Tls) -> Client {
        Client {
            hosts,
            ldaps,
            timeout,
            tls,
            stream: None,
            host: String::new(),
            msgid: 0,
        }
    }

    /// Connects to each host in turn (each of its addresses), with TLS
    /// for ldaps; the last failure's text is the diagnostic.
    fn connect(&mut self) -> Result<&mut Stream, LdapError> {
        if self.stream.is_none() {
            let mut why = None;
            'hosts: for (host, port) in &self.hosts {
                let addrs = match (host.as_str(), *port).to_socket_addrs() {
                    Ok(a) => a,
                    Err(e) => {
                        why = Some(e.to_string());
                        continue;
                    }
                };
                for a in addrs {
                    let tcp = match TcpStream::connect_timeout(&a, self.timeout) {
                        Ok(s) => s,
                        Err(e) => {
                            why = Some(super::strerror(&e));
                            continue;
                        }
                    };
                    let _ = tcp.set_read_timeout(Some(self.timeout));
                    let _ = tcp.set_write_timeout(Some(self.timeout));
                    let _ = tcp.set_nodelay(true);
                    let s = if self.ldaps {
                        tls_wrap(tcp, host, &self.tls)
                    } else {
                        Ok(Stream::Plain(tcp))
                    };
                    match s {
                        Ok(s) => {
                            self.stream = Some(s);
                            self.host = host.clone();
                            break 'hosts;
                        }
                        Err(e) => why = Some(e),
                    }
                }
            }
            if self.stream.is_none() {
                return Err(LdapError {
                    code: SERVER_DOWN,
                    diag: why,
                });
            }
        }
        Ok(self.stream.as_mut().expect("connected"))
    }

    fn io_err(&mut self, e: io::Error) -> LdapError {
        self.stream = None;
        err(match e.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => TIMEOUT,
            io::ErrorKind::InvalidData => DECODING_ERROR,
            _ => SERVER_DOWN,
        })
    }

    /// Sends `op` in an LDAPMessage; its message ID.
    fn send(&mut self, op: Vec<u8>) -> Result<i64, LdapError> {
        self.msgid += 1;
        let id = self.msgid;
        let msg = ber::seq(ber::SEQUENCE, &[ber::int(ber::INTEGER, id), op]);
        let s = self.connect()?;
        match s.write_all(&msg).and_then(|_| s.flush()) {
            Ok(()) => Ok(id),
            Err(e) => Err(self.io_err(e)),
        }
    }

    /// The next response to `id`: (protocolOp tag, its content).
    fn recv(&mut self, id: i64) -> Result<(u8, Vec<u8>), LdapError> {
        loop {
            let s = self.connect()?;
            let msg = match ber::read_element(s, MAX_MESSAGE) {
                Ok(m) => m,
                Err(e) => return Err(self.io_err(e)),
            };
            let parsed = (|| {
                let body = Reader(&msg).expect(ber::SEQUENCE)?;
                let mut r = Reader(body);
                let mid = ber::to_int(r.expect(ber::INTEGER)?)?;
                let (tag, op) = r.next()?;
                Some((mid, tag, op.to_vec()))
            })();
            match parsed {
                None => {
                    self.stream = None;
                    return Err(err(DECODING_ERROR));
                }
                Some((mid, tag, op)) if mid == id => return Ok((tag, op)),
                // unsolicited (Notice of Disconnection): the server is going
                Some((0, _, _)) => {
                    self.stream = None;
                    return Err(err(SERVER_DOWN));
                }
                Some(_) => continue,
            }
        }
    }

    /// An LDAPResult (bind/search done/extended responses).
    fn result(op: &[u8]) -> Result<(), LdapError> {
        let mut r = Reader(op);
        let parsed = (|| {
            let code = ber::to_int(r.expect(ber::ENUMERATED)?)?;
            r.expect(ber::OCTET_STRING)?;
            let diag = r.expect(ber::OCTET_STRING)?;
            Some((code, diag))
        })();
        let Some((code, diag)) = parsed else {
            return Err(err(DECODING_ERROR));
        };
        if code == 0 {
            return Ok(());
        }
        Err(LdapError {
            code: i32::try_from(code).unwrap_or(80),
            diag: (!diag.is_empty()).then(|| String::from_utf8_lossy(diag).into_owned()),
        })
    }

    /// `ldap_simple_bind_s`.
    pub fn bind(&mut self, dn: &str, pw: &str) -> Result<(), LdapError> {
        let id = self.send(ber::seq(
            0x60,
            &[
                ber::int(ber::INTEGER, 3),
                ber::tlv(ber::OCTET_STRING, dn.as_bytes()),
                ber::tlv(0x80, pw.as_bytes()),
            ],
        ))?;
        match self.recv(id)? {
            (0x61, op) => Self::result(&op),
            _ => Err(err(DECODING_ERROR)),
        }
    }

    /// `ldap_search_s` asking for no attributes: the DNs found.
    pub fn search(
        &mut self,
        base: &str,
        scope: i32,
        filter: &str,
    ) -> Result<Vec<String>, LdapError> {
        let f = encode_filter(filter).ok_or(err(FILTER_ERROR))?;
        let id = self.send(ber::seq(
            0x63,
            &[
                ber::tlv(ber::OCTET_STRING, base.as_bytes()),
                ber::int(ber::ENUMERATED, scope as i64),
                ber::int(ber::ENUMERATED, 0),
                ber::int(ber::INTEGER, 0),
                ber::int(ber::INTEGER, 0),
                ber::boolean(false),
                f,
                ber::seq(ber::SEQUENCE, &[ber::tlv(ber::OCTET_STRING, b"1.1")]),
            ],
        ))?;
        let mut dns = Vec::new();
        loop {
            match self.recv(id)? {
                (0x64, op) => {
                    let dn = Reader(&op)
                        .expect(ber::OCTET_STRING)
                        .ok_or(err(DECODING_ERROR))?;
                    dns.push(String::from_utf8_lossy(dn).into_owned());
                }
                // a continuation reference: not an entry
                (0x73, _) => {}
                (0x65, op) => return Self::result(&op).map(|_| dns),
                _ => return Err(err(DECODING_ERROR)),
            }
        }
    }

    /// `ldap_start_tls_s`: the StartTLS extended operation, then the
    /// handshake on the same connection.
    pub fn start_tls(&mut self) -> Result<(), LdapError> {
        let id = self.send(ber::seq(0x77, &[ber::tlv(0x80, b"1.3.6.1.4.1.1466.20037")]))?;
        match self.recv(id)? {
            (0x78, op) => Self::result(&op)?,
            _ => return Err(err(DECODING_ERROR)),
        }
        match self.stream.take() {
            Some(Stream::Plain(tcp)) => match tls_wrap(tcp, &self.host, &self.tls) {
                Ok(s) => {
                    self.stream = Some(s);
                    Ok(())
                }
                Err(e) => Err(LdapError {
                    code: CONNECT_ERROR,
                    diag: Some(e),
                }),
            },
            // already TLS: libldap's "TLS already in place"
            other => {
                self.stream = other;
                Err(err(-2))
            }
        }
    }

    /// `ldap_unbind`: best effort.
    pub fn unbind(mut self) {
        if self.stream.is_some() {
            let _ = self.send(ber::tlv(0x42, &[]));
        }
        #[cfg(feature = "tls")]
        if let Some(Stream::Tls(s)) = &mut self.stream {
            s.conn.send_close_notify();
            let _ = s.flush();
        }
    }
}

/// TLS settings for the LDAP server connection.
#[derive(Clone)]
pub struct Tls {
    /// `ferrogres.allow_classical_crypto`: classical groups and TLS 1.2 too.
    pub classical: bool,
    /// Check the server's certificate (`LDAPTLS_REQCERT` other than
    /// `never`/`allow`; libldap's default is `demand`).
    pub verify: bool,
    /// `LDAPTLS_CACERT` (else the system's CA bundle).
    pub cacert: Option<String>,
}

impl Tls {
    /// The `LDAPTLS_*` environment variables, as libldap reads them.
    pub fn from_env(classical: bool) -> Tls {
        let req = std::env::var("LDAPTLS_REQCERT").unwrap_or_default();
        Tls {
            classical,
            verify: !matches!(req.to_ascii_lowercase().as_str(), "never" | "allow"),
            cacert: std::env::var("LDAPTLS_CACERT").ok(),
        }
    }
}

/// The TLS handshake over `tcp`, checking `host`'s certificate as `t`
/// says. The error text is the diagnostic.
#[cfg(feature = "tls")]
fn tls_wrap(mut tcp: TcpStream, host: &str, t: &Tls) -> Result<Stream, String> {
    use rustls::client::WebPkiServerVerifier;
    use rustls::crypto::aws_lc_rs as p;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, ServerName};
    use std::sync::Arc;
    let mut provider = p::default_provider();
    // post-quantum key exchange only, unless classical crypto is allowed
    provider.kx_groups = vec![p::kx_group::X25519MLKEM768, p::kx_group::SECP256R1MLKEM768];
    let mut versions = vec![&rustls::version::TLS13];
    if t.classical {
        provider.kx_groups.extend([
            p::kx_group::X25519,
            p::kx_group::SECP256R1,
            p::kx_group::SECP384R1,
        ]);
        versions.push(&rustls::version::TLS12);
    }
    let provider = Arc::new(provider);
    let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> = if !t.verify {
        Arc::new(NoVerify(provider.clone()))
    } else {
        // ponytail: the CA file is read per connection; cache it if LDAP
        // logins get frequent
        let files = match &t.cacert {
            Some(f) => vec![f.clone()],
            None => [
                "/etc/ssl/cert.pem",
                "/etc/ssl/certs/ca-certificates.crt",
                "/etc/pki/tls/certs/ca-bundle.crt",
            ]
            .map(String::from)
            .to_vec(),
        };
        let mut roots = rustls::RootCertStore::empty();
        for f in files {
            if let Ok(it) = CertificateDer::pem_file_iter(&f) {
                roots.add_parsable_certificates(it.flatten());
                break;
            }
        }
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
            .build()
            .map_err(|e| e.to_string())?
    };
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&versions)
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    let name = ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
    let mut conn = rustls::ClientConnection::new(Arc::new(cfg), name).map_err(|e| e.to_string())?;
    while conn.is_handshaking() {
        conn.complete_io(&mut tcp).map_err(|e| e.to_string())?;
    }
    Ok(Stream::Tls(Box::new(rustls::StreamOwned::new(conn, tcp))))
}

#[cfg(not(feature = "tls"))]
fn tls_wrap(_tcp: TcpStream, _host: &str, _t: &Tls) -> Result<Stream, String> {
    Err("TLS is not supported by this build".into())
}

/// `LDAPTLS_REQCERT=never`/`allow`: any server certificate.
// ponytail: the handshake signature isn't checked either (webpki can't
// parse the v1 test certificates); with no certificate check it proves
// nothing anyway.
#[cfg(feature = "tls")]
#[derive(Debug)]
struct NoVerify(std::sync::Arc<rustls::crypto::CryptoProvider>);

#[cfg(feature = "tls")]
impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

// ---------------------------------------------------------------------
// CheckLDAPAuth

const LDAP_PORT: i32 = 389;
const LDAPS_PORT: i32 = 636;

/// `ldap_dn2domain`: the trailing `dc=` components as a domain
/// (`ou=x,dc=foo,dc=bar` -> `foo.bar`).
fn dn2domain(dn: &str) -> Option<String> {
    let mut dom: Vec<&str> = Vec::new();
    for rdn in dn.split(',') {
        match rdn.trim().split_once('=') {
            Some((a, v))
                if !rdn.contains('+')
                    && (a.trim().eq_ignore_ascii_case("dc")
                        || a.trim() == "0.9.2342.19200300.100.1.25")
                    && !v.is_empty() =>
            {
                dom.push(v.trim())
            }
            _ => dom.clear(),
        }
    }
    (!dom.is_empty()).then(|| dom.join("."))
}

/// `ldap_domain2hostlist`: the `_ldap._tcp.<domain>` SRV records (host,
/// port) by priority, asking the nameservers of /etc/resolv.conf.
// ponytail: UDP only (a truncated answer is used as far as it goes), no
// RFC 2782 random weighting (heavier first); enough for a fallback that
// names no server.
fn srv_hosts(domain: &str, timeout: Duration) -> Option<Vec<(String, u16)>> {
    let conf = std::fs::read_to_string("/etc/resolv.conf").ok()?;
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos() as u16);
    let q = dns_query(&format!("_ldap._tcp.{domain}"), id)?;
    for ns in conf
        .lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
    {
        let Ok(ip) = ns.trim().parse::<std::net::IpAddr>() else {
            continue;
        };
        let any = if ip.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
        let Ok(sock) = std::net::UdpSocket::bind(any) else {
            continue;
        };
        let _ = sock.set_read_timeout(Some(timeout));
        if sock.send_to(&q, (ip, 53)).is_err() {
            continue;
        }
        let mut buf = [0u8; 4096];
        while let Ok((n, from)) = sock.recv_from(&mut buf) {
            if from.ip() == ip
                && let Some(h) = parse_srv(&buf[..n], id)
            {
                return (!h.is_empty()).then_some(h);
            }
        }
    }
    None
}

/// A DNS query (recursion desired) for `name`'s SRV records.
fn dns_query(name: &str, id: u16) -> Option<Vec<u8>> {
    let mut q = id.to_be_bytes().to_vec();
    q.extend_from_slice(&[1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for l in name.split('.').filter(|l| !l.is_empty()) {
        if l.len() > 63 {
            return None;
        }
        q.push(l.len() as u8);
        q.extend_from_slice(l.as_bytes());
    }
    q.extend_from_slice(&[0, 0, 33, 0, 1]);
    Some(q)
}

/// A (possibly compressed) domain name at `pos`; `pos` moves past it.
fn dns_name(b: &[u8], pos: &mut usize) -> Option<String> {
    let (mut at, mut out, mut jumped) = (*pos, Vec::new(), false);
    for _ in 0..128 {
        let len = *b.get(at)? as usize;
        if len & 0xc0 == 0xc0 {
            let to = ((len & 0x3f) << 8) | *b.get(at + 1)? as usize;
            if !jumped {
                *pos = at + 2;
            }
            (at, jumped) = (to, true);
        } else if len == 0 {
            if !jumped {
                *pos = at + 1;
            }
            return Some(out.join("."));
        } else {
            out.push(String::from_utf8_lossy(b.get(at + 1..at + 1 + len)?).into_owned());
            at += 1 + len;
        }
    }
    None
}

/// The SRV answers of a DNS response to query `id`, best first.
fn parse_srv(b: &[u8], id: u16) -> Option<Vec<(String, u16)>> {
    let u16_at = |i: usize| Some(u16::from_be_bytes([*b.get(i)?, *b.get(i + 1)?]));
    if u16_at(0)? != id || b.get(2)? & 0x80 == 0 || b.get(3)? & 0x0f != 0 {
        return None;
    }
    let mut pos = 12;
    for _ in 0..u16_at(4)? {
        dns_name(b, &mut pos)?;
        pos += 4;
    }
    let mut srv = Vec::new();
    for _ in 0..u16_at(6)? {
        dns_name(b, &mut pos)?;
        let (ty, rdlen) = (u16_at(pos)?, u16_at(pos + 8)? as usize);
        let rd = pos + 10;
        b.get(rd..rd + rdlen)?;
        if ty == 33 && rdlen >= 7 {
            let mut t = rd + 6;
            let target = dns_name(b, &mut t)?;
            // "." = no service there
            if !target.is_empty() {
                srv.push((u16_at(rd)?, u16_at(rd + 2)?, target, u16_at(rd + 4)?));
            }
        }
        pos = rd + rdlen;
    }
    srv.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    Some(srv.into_iter().map(|(_, _, h, p)| (h, p)).collect())
}

fn log(id: &'static str, a: Vec<errors::Arg>) -> PgError {
    PgError::new(
        errors::Severity::Log,
        sqlstate::SUCCESSFUL_COMPLETION,
        id,
        a,
    )
}

/// `errdetail_for_ldap`.
fn with_diag(e: PgError, l: &LdapError) -> PgError {
    match &l.diag {
        Some(d) => e.detail("LDAP diagnostics: %s", args![d.as_str()]),
        None => e,
    }
}

/// The checks of `CheckLDAPAuth` before the password is asked for
/// (`None`: go on): a server or a base DN to find one.
pub fn precheck(o: &LdapOpts) -> Option<PgError> {
    let empty = |s: &Option<String>| s.as_deref().is_none_or(str::is_empty);
    (empty(&o.server) && empty(&o.basedn))
        .then(|| log("LDAP server not specified, and no ldapbasedn", args![]))
}

/// The rest of `CheckLDAPAuth` once the client sent `passwd`: the bind
/// DN that logged in (the authenticated identity), or the LOG line.
pub fn authenticate(
    o: &LdapOpts,
    user: &str,
    passwd: &str,
    timeout: Duration,
    tls: Tls,
) -> Result<String, PgError> {
    let server_name = o.server.as_deref().unwrap_or("");
    let ldaps = o.scheme.as_deref() == Some("ldaps");
    let port = match o.port {
        0 if ldaps => LDAPS_PORT,
        0 => LDAP_PORT,
        p => p,
    };
    // InitializeLDAPConnection: the URI list
    let hosts: Vec<(String, u16)> = if server_name.is_empty() {
        // ponytail: the base DN isn't checked for DN syntax, so stock's
        // "could not extract domain name from ldapbasedn" never comes
        let domain = o.basedn.as_deref().and_then(dn2domain);
        match domain.as_deref().and_then(|d| srv_hosts(d, timeout)) {
            Some(h) => h,
            None => {
                return Err(log(
                    "LDAP authentication could not find DNS SRV records for \"%s\"",
                    args![domain.unwrap_or_else(|| "(null)".into())],
                )
                .hint("Set an LDAP server name explicitly.", args![]));
            }
        }
    } else {
        server_name
            .split(' ')
            .filter(|h| !h.is_empty())
            // an out-of-range port (an ldapurl allows one) reaches nothing
            .filter_map(|h| Some((h.to_string(), u16::try_from(port).ok().filter(|&p| p > 0)?)))
            .collect()
    };
    let mut l = Client::new(hosts, ldaps, timeout, tls);
    let r = run(&mut l, o, user, passwd, server_name);
    l.unbind();
    r
}

fn run(
    l: &mut Client,
    o: &LdapOpts,
    user: &str,
    passwd: &str,
    server_name: &str,
) -> Result<String, PgError> {
    if o.tls {
        l.start_tls().map_err(|e| {
            with_diag(
                log(
                    "could not start LDAP TLS session: %s",
                    args![err2string(e.code)],
                ),
                &e,
            )
        })?;
    }
    let fulluser = if let Some(basedn) = &o.basedn {
        if user.contains(['*', '(', ')', '\\', '/']) {
            return Err(log(
                "invalid character in user name for LDAP authentication",
                args![],
            ));
        }
        let binddn = o.binddn.as_deref().unwrap_or("");
        l.bind(binddn, o.bindpasswd.as_deref().unwrap_or("")).map_err(|e| {
            with_diag(
                log(
                    "could not perform initial LDAP bind for ldapbinddn \"%s\" on server \"%s\": %s",
                    args![binddn, server_name, err2string(e.code)],
                ),
                &e,
            )
        })?;
        // FormatSearchFilter
        let filter = match (&o.searchfilter, &o.searchattribute) {
            (Some(f), _) => f.replace("$username", user),
            (None, Some(a)) => format!("({a}={user})"),
            (None, None) => format!("(uid={user})"),
        };
        let dns = l.search(basedn, o.scope, &filter).map_err(|e| {
            with_diag(
                log(
                    "could not search LDAP for filter \"%s\" on server \"%s\": %s",
                    args![filter.as_str(), server_name, err2string(e.code)],
                ),
                &e,
            )
        })?;
        match dns.len() {
            1 => dns.into_iter().next().unwrap_or_default(),
            0 => {
                return Err(log("LDAP user \"%s\" does not exist", args![user]).detail(
                    "LDAP search for filter \"%s\" on server \"%s\" returned no entries.",
                    args![filter.as_str(), server_name],
                ));
            }
            n => {
                let mut e = log("LDAP user \"%s\" is not unique", args![user]);
                e.detail = Some(Msg::plural(
                    "LDAP search for filter \"%s\" on server \"%s\" returned %d entry.",
                    "LDAP search for filter \"%s\" on server \"%s\" returned %d entries.",
                    n as u64,
                    args![filter.as_str(), server_name, n as i64],
                ));
                return Err(e);
            }
        }
    } else {
        format!(
            "{}{user}{}",
            o.prefix.as_deref().unwrap_or(""),
            o.suffix.as_deref().unwrap_or("")
        )
    };
    l.bind(&fulluser, passwd).map_err(|e| {
        with_diag(
            log(
                "LDAP login failed for user \"%s\" on server \"%s\": %s",
                args![fulluser.as_str(), server_name, err2string(e.code)],
            ),
            &e,
        )
    })?;
    Ok(fulluser)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn filters() {
        // RFC 4511 encodings, checked by hand
        assert_eq!(
            hex(&encode_filter("(uid=bob)").unwrap()),
            "a30a04037569640403626f62"
        );
        assert_eq!(encode_filter("uid=bob"), encode_filter("(uid=bob)"));
        assert_eq!(hex(&encode_filter("(cn=*)").unwrap()), "8702636e");
        assert_eq!(
            hex(&encode_filter("(cn=a*b*c)").unwrap()),
            "a40f0402636e3009800161810162820163"
        );
        assert_eq!(
            hex(&encode_filter("(cn=*b*)").unwrap()),
            "a4090402636e3003810162"
        );
        assert_eq!(
            hex(&encode_filter("(|(uid=a)(mail=a))").unwrap()),
            "a115a3080403756964040161a30904046d61696c040161"
        );
        assert_eq!(
            hex(&encode_filter("(!(a=1))").unwrap()),
            "a208a306040161040131"
        );
        assert_eq!(hex(&encode_filter("(&)").unwrap()), "a000");
        assert_eq!(hex(&encode_filter("(a>=1)").unwrap()), "a506040161040131");
        assert_eq!(hex(&encode_filter("(a<=1)").unwrap()), "a606040161040131");
        assert_eq!(hex(&encode_filter("(a~=1)").unwrap()), "a806040161040131");
        // escapes: \2a is '*', legacy \(
        assert_eq!(
            hex(&encode_filter("(a=\\2a\\()").unwrap()),
            "a30704016104022a28"
        );
        assert_eq!(
            hex(&encode_filter("(cn:dn:2.5.13.5:=x)").unwrap()),
            "a9148108322e352e31332e358202636e8301788401ff"
        );
        assert!(encode_filter("(:caseExactMatch:=x)").is_some());
        assert!(encode_filter("(cn:dn:=x)").is_some());
        assert!(encode_filter(" ( & (a=1) (b=2) ) ").is_some());
        for bad in [
            "",
            "(",
            ")",
            "()",
            "(a=1",
            "a=1)",
            "(a=1))",
            "(=1)",
            "(a)",
            "(a=b(c)",
            "(a=\\)",
            "(a=\\g0)",
            "(a=\\2)",
            "(a=b**c)",
            "(1a=b)",
            "(a b=1)",
            "(!)",
            "(:dn:=1)",
            "(a:foo:b:=1)",
            "(&(a=1)",
            "(|(a=1)))",
            "(cn:1..2:=x)",
        ] {
            assert_eq!(encode_filter(bad), None, "{bad}");
        }
        let deep = "(!".repeat(200) + "(a=1)" + &")".repeat(200);
        assert_eq!(encode_filter(&deep), None);
    }

    /// Random bytes (and mutations of good filters and messages) never
    /// panic the filter parser or the BER/LDAP decoders.
    #[test]
    fn fuzz_no_panics() {
        let mut x: u64 = 0x9e3779b97f4a7c15;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let alphabet = b"()&|!=*~<>:\\ab1.;-2f ";
        let good = encode_filter("(|(uid=a)(mail=b*c))").unwrap();
        for _ in 0..20000 {
            let n = (rnd() % 24) as usize;
            let s: Vec<u8> = (0..n)
                .map(|_| alphabet[(rnd() % alphabet.len() as u64) as usize])
                .collect();
            let _ = encode_filter(&String::from_utf8_lossy(&s));
            let n = (rnd() % 40) as usize;
            let mut b: Vec<u8> = (0..n).map(|_| rnd() as u8).collect();
            if rnd() % 2 == 0 {
                b = good.clone();
                let i = (rnd() as usize) % b.len();
                b[i] = rnd() as u8;
            }
            let _ = Client::result(&b);
            let id = u16::from_be_bytes([
                b.first().copied().unwrap_or(0),
                b.get(1).copied().unwrap_or(0),
            ]);
            let _ = parse_srv(&b, id);
            let mut r = Reader(&b);
            while let Some((_, c)) = r.next() {
                let _ = ber::to_int(c);
                let mut inner = Reader(c);
                while inner.next().is_some() {}
            }
            let _ = ber::read_element(&mut &b[..], 1 << 16);
        }
    }

    #[test]
    fn srv_answers() {
        let mut r = dns_query("_ldap._tcp.x.y", 7).unwrap();
        r[2] = 0x81;
        r[3] = 0x80;
        r[7] = 2; // two answers
        let x_y = 12 + 6 + 5; // "x.y" inside the question's name
        for (prio, port, target) in [
            (10u16, 389u16, &b"\x01b\x01x\x01y\x00"[..]),
            (0, 636, &[1, b'a', 0xc0, x_y as u8][..]),
        ] {
            r.extend_from_slice(&[0xc0, 12, 0, 33, 0, 1, 0, 0, 0, 0]);
            r.extend_from_slice(&(6 + target.len() as u16).to_be_bytes());
            for v in [prio, 0, port] {
                r.extend_from_slice(&v.to_be_bytes());
            }
            r.extend_from_slice(target);
        }
        assert_eq!(
            parse_srv(&r, 7).unwrap(),
            [("a.x.y".to_string(), 636), ("b.x.y".to_string(), 389)]
        );
        assert_eq!(parse_srv(&r, 8), None);
        assert_eq!(parse_srv(&r[..r.len() - 1], 7), None);
        // a pointer loop
        let mut l = r.clone();
        let n = l.len();
        l[n - 2] = 0xc0;
        l[n - 1] = (n - 2) as u8;
        assert_eq!(parse_srv(&l, 7), None);
        assert_eq!(dns_query(&"a".repeat(64), 1), None);
    }

    #[test]
    fn domains() {
        assert_eq!(
            dn2domain("ou=blah,dc=foo,dc=bar").as_deref(),
            Some("foo.bar")
        );
        assert_eq!(dn2domain("dc=foo,ou=x,dc=bar").as_deref(), Some("bar"));
        assert_eq!(dn2domain("ou=x"), None);
    }

    /// A scripted LDAP server on `s`: binds (`uid=bob,dc=x`/`pw` or
    /// anonymous), a search finding that entry; the operations seen.
    fn fake_server(s: &mut (impl Read + Write)) -> Vec<u8> {
        let reply = |s: &mut dyn Write, id: i64, op: Vec<u8>| {
            s.write_all(&ber::seq(ber::SEQUENCE, &[ber::int(ber::INTEGER, id), op]))
                .unwrap();
            s.flush().unwrap();
        };
        let ok = |tag: u8, code: i64, diag: &[u8]| {
            ber::seq(
                tag,
                &[
                    ber::int(ber::ENUMERATED, code),
                    ber::tlv(4, b""),
                    ber::tlv(4, diag),
                ],
            )
        };
        let mut ops = Vec::new();
        while let Ok(m) = ber::read_element(s, 1 << 16) {
            let body = Reader(&m).expect(ber::SEQUENCE).unwrap().to_vec();
            let mut r = Reader(&body);
            let id = ber::to_int(r.expect(2).unwrap()).unwrap();
            let (tag, op) = r.next().unwrap();
            ops.push(tag);
            match tag {
                0x60 => {
                    let mut b = Reader(op);
                    b.next();
                    let dn = b.next().unwrap().1;
                    let pw = b.next().unwrap().1;
                    let good = dn.is_empty() || (dn == b"uid=bob,dc=x" && pw == b"pw");
                    let (code, diag): (i64, &[u8]) = if good { (0, b"") } else { (49, b"nope") };
                    reply(s, id, ok(0x61, code, diag));
                }
                0x63 => {
                    let entry =
                        ber::seq(0x64, &[ber::tlv(4, b"uid=bob,dc=x"), ber::seq(0x30, &[])]);
                    reply(s, id, entry);
                    reply(s, id, ok(0x65, 0, b""));
                }
                _ => break,
            }
        }
        ops
    }

    fn opts(port: u16) -> LdapOpts {
        LdapOpts {
            server: Some("localhost".into()),
            port: port as i32,
            basedn: Some("dc=x".into()),
            ..Default::default()
        }
    }

    const D: Duration = Duration::from_secs(5);

    fn tls(classical: bool) -> Tls {
        Tls {
            classical,
            verify: true,
            cacert: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/certs/ca.crt").into()),
        }
    }

    #[test]
    fn client_exchange() {
        let lis = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = lis.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || fake_server(&mut lis.accept().unwrap().0));
        let mut o = opts(port);
        o.server = Some("127.0.0.1".into());
        assert_eq!(
            authenticate(&o, "bob", "pw", D, tls(false)).unwrap(),
            "uid=bob,dc=x"
        );
        assert_eq!(srv.join().unwrap(), vec![0x60, 0x63, 0x60, 0x42]);
        // no server listening there now
        let e = authenticate(&o, "bob", "pw", D, tls(false)).unwrap_err();
        let m = e.message.render();
        assert!(m.contains("Can't contact LDAP server"), "{m}");
        // simple bind mode, the second host after an unknown one; a wrong
        // password with the server's diagnostics
        let lis = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let live = lis.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || fake_server(&mut lis.accept().unwrap().0));
        let o = LdapOpts {
            server: Some("nosuchhost.invalid 127.0.0.1".into()),
            port: live as i32,
            prefix: Some("uid=".into()),
            suffix: Some(",dc=x".into()),
            ..Default::default()
        };
        let e = authenticate(&o, "bob", "bad", D, tls(false)).unwrap_err();
        assert_eq!(
            e.message.render(),
            "LDAP login failed for user \"uid=bob,dc=x\" on server \"nosuchhost.invalid 127.0.0.1\": Invalid credentials"
        );
        assert_eq!(e.detail.clone().unwrap().render(), "LDAP diagnostics: nope");
        srv.join().unwrap();
    }

    /// ldaps against a server offering only `groups`: post-quantum
    /// groups work without the classical flag, X25519 alone doesn't.
    #[cfg(feature = "tls")]
    #[test]
    fn ldaps_key_exchange() {
        use rustls::crypto::aws_lc_rs as p;
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        use std::sync::Arc;
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/certs/");
        let run = |groups: Vec<&'static dyn rustls::crypto::SupportedKxGroup>, t: Tls| {
            let mut prov = p::default_provider();
            prov.kx_groups = groups;
            let certs: Vec<_> = CertificateDer::pem_file_iter(format!("{dir}server.crt"))
                .unwrap()
                .flatten()
                .collect();
            let key = PrivateKeyDer::from_pem_file(format!("{dir}server.key")).unwrap();
            let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(prov))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .unwrap();
            let lis = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = lis.local_addr().unwrap().port();
            let srv = std::thread::spawn(move || {
                let tcp = lis.accept().unwrap().0;
                let conn = rustls::ServerConnection::new(Arc::new(cfg)).unwrap();
                fake_server(&mut rustls::StreamOwned::new(conn, tcp))
            });
            let mut o = opts(port);
            o.scheme = Some("ldaps".into());
            let r = authenticate(&o, "bob", "pw", D, t);
            let _ = srv.join();
            r.map_err(|e| e.message.render())
        };
        let pq = || vec![p::kx_group::X25519MLKEM768];
        assert_eq!(run(pq(), tls(false)).unwrap(), "uid=bob,dc=x");
        let e = run(vec![p::kx_group::X25519], tls(false)).unwrap_err();
        assert!(e.contains("Can't contact LDAP server"), "{e}");
        assert!(run(vec![p::kx_group::X25519], tls(true)).is_ok());
        // the certificate is checked: a CA that didn't sign it fails
        let mut t = tls(false);
        t.cacert = Some(format!("{dir}client.crt"));
        assert!(run(pq(), t).is_err());
    }
}
