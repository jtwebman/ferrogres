//! Client authentication: `src/backend/libpq/auth.c` (`ClientAuthentication`,
//! password, md5 and peer), `auth-sasl.c` `CheckSASLAuth` and the server side
//! of SCRAM-SHA-256 in `auth-scram.c`, `crypt.c` `get_role_password`, and the
//! `log_connections` lines of `backend_startup.c` / `postinit.c`.
// ponytail: no SASLprep of the password (same as CREATE ROLE's hashing,
// crypt.rs).

mod ber;
mod ldap;
mod oauth;

use crate::Shared;
use crate::session::Conn;
use catalog::CatalogSnapshot;
use errors::{Msg, PgError, Severity, args, report, sqlstate};
use query::hba::{HbaLine, Method};
use std::io::{Read, Write};
use std::net::SocketAddr;
use types::digest::{hmac_sha256, md5, sha256};
use wire::{Authentication, BackendMessage as B};

/// `log_connections` aspects (`LOG_CONNECTION_*`).
pub const LOG_RECEIPT: u32 = 1;
pub const LOG_AUTHENTICATION: u32 = 2;
pub const LOG_AUTHORIZATION: u32 = 4;
pub const LOG_SETUP_DURATIONS: u32 = 8;

/// The `log_connections` flags of a setting (`validate_log_connections_options`).
pub fn log_connections(s: &str) -> u32 {
    let items = guc::split_guc_list(s, b',').unwrap_or_default();
    let mut flags = 0;
    for i in &items {
        flags |= match i.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" | "1" => LOG_RECEIPT | LOG_AUTHENTICATION | LOG_AUTHORIZATION,
            "receipt" => LOG_RECEIPT,
            "authentication" => LOG_AUTHENTICATION,
            "authorization" => LOG_AUTHORIZATION,
            "setup_durations" => LOG_SETUP_DURATIONS,
            "all" => LOG_RECEIPT | LOG_AUTHENTICATION | LOG_AUTHORIZATION | LOG_SETUP_DURATIONS,
            _ => 0,
        };
    }
    flags
}

/// Logs `m` for a thread with no session of its own (the postmaster's).
fn shared_log(shared: &Shared, m: PgError) {
    shared.logger.log_as("postmaster", &m);
}

/// The client side of a connection.
pub struct Port<'a> {
    /// `None`: a Unix socket.
    pub client: Option<SocketAddr>,
    /// The local address the client connected to (TCP only).
    pub server: Option<SocketAddr>,
    pub fd: i32,
    pub user: &'a str,
    pub database: &'a str,
}

impl Port<'_> {
    /// `pg_getnameinfo_all(..., NI_NUMERICHOST)`.
    pub fn host(&self) -> String {
        self.client.map_or("[local]".into(), |a| a.ip().to_string())
    }
}

/// A successful authentication.
pub struct Outcome {
    /// `MyClientConnectionInfo.authn_id`, `auth_method` (SYSTEM_USER).
    pub authn_id: Option<String>,
    pub method: Method,
    /// Warnings sent once the connection is set up (`StoreConnectionWarning`);
    /// `true` = an MD5 warning, shown only if `md5_password_warnings`.
    pub warnings: Vec<(PgError, bool)>,
}

impl Outcome {
    /// `SYSTEM_USER`: `method:identity`, or NULL without an identity.
    pub fn system_user(&self) -> Option<String> {
        (self.authn_id.as_ref()).map(|id| format!("{}:{id}", self.method.name()))
    }
}

/// How an authentication step ended.
enum Status {
    Ok,
    /// Failed: `auth_failed` with this log-only detail.
    Error(Option<String>),
    /// The client went away; end without a word.
    Eof,
    /// The client gave up after OAuth discovery: FATAL to the client only
    /// (`FATAL_CLIENT_ONLY`).
    Abandoned,
    /// A protocol error (an ERROR before the session exists is FATAL).
    Fatal(Box<PgError>),
}

struct Auth<'a, S> {
    c: &'a mut Conn<S>,
    shared: &'a Shared,
    port: &'a Port<'a>,
    hba: &'a HbaLine,
    log_auth: bool,
    out: Outcome,
}

fn fatal(e: PgError) -> Status {
    Status::Fatal(Box::new(e))
}

fn detail_text(id: &'static str, a: Vec<errors::Arg>) -> String {
    Msg { id, args: a }.render()
}

fn protocol(id: &'static str, a: Vec<errors::Arg>) -> Status {
    fatal(PgError::new(
        Severity::Fatal,
        sqlstate::PROTOCOL_VIOLATION,
        id,
        a,
    ))
}

fn malformed(detail: &'static str, a: Vec<errors::Arg>) -> Status {
    fatal(
        report!(
            Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            "malformed SCRAM message"
        )
        .detail(detail, a),
    )
}

fn b64(b: &[u8]) -> String {
    String::from_utf8(types::binary_encode(b, b"base64").unwrap_or_default()).unwrap_or_default()
}

fn unb64(s: &str) -> Option<Vec<u8>> {
    if s.bytes().any(|c| c.is_ascii_whitespace()) {
        return None;
    }
    types::binary_decode(s.as_bytes(), b"base64").ok()
}

/// Constant-time comparison (`timingsafe_bcmp`).
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |x, (p, q)| x | (p ^ q)) == 0
}

/// `ClientAuthentication`. `None`: the connection is over (the failure
/// was reported).
pub fn client_authentication<S: Read + Write>(
    c: &mut Conn<S>,
    shared: &Shared,
    cat: &CatalogSnapshot,
    port: &Port,
) -> Option<Outcome> {
    let flags = log_connections(shared.guc().str("log_connections"));
    let hba_lines = shared.hba();
    let roleid = cat.authid_by_name(port.user).map(|a| a.oid);
    let is_member = |r: &str| match (roleid, cat.authid_by_name(r)) {
        (Some(u), Some(g)) => cat.is_member_of_role_nosuper(u, g.oid),
        _ => false,
    };
    let host = port.host();
    let ssl = c.ssl.is_some();
    let encryption = || {
        Msg::new(if ssl {
            "SSL encryption"
        } else {
            "no encryption"
        })
    };
    let Some(hba) = query::hba::check_hba(
        &hba_lines,
        port.client.map(|a| a.ip()),
        ssl,
        port.database,
        port.user,
        &is_member,
    ) else {
        // an empty database: a physical replication connection
        let _ = c.report(&if port.database.is_empty() {
            report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "no pg_hba.conf entry for replication connection from host \"%s\", user \"%s\", %s",
                host.as_str(),
                port.user,
                encryption()
            )
        } else {
            report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "no pg_hba.conf entry for host \"%s\", user \"%s\", database \"%s\", %s",
                host.as_str(),
                port.user,
                port.database,
                encryption()
            )
        });
        return None;
    };
    let mut a = Auth {
        c,
        shared,
        port,
        hba,
        log_auth: flags & LOG_AUTHENTICATION != 0,
        out: Outcome {
            authn_id: None,
            method: hba.method,
            warnings: Vec::new(),
        },
    };
    // options checked before authenticating
    if hba.clientcert.is_some() {
        let ca = a.c.ssl.as_ref().is_some_and(|s| s.ca);
        if !ca {
            let _ = a.c.report(&report!(
                Fatal,
                sqlstate::CONFIG_FILE_ERROR,
                "client certificates can only be checked if a root certificate store is available"
            ));
            return None;
        }
        // a certificate the client sent was verified in the handshake
        if !a.c.ssl.as_ref().is_some_and(|s| s.peer.is_some()) {
            let _ = a.c.report(&report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "connection requires a valid client certificate"
            ));
            return None;
        }
    }
    let mut status = match hba.method {
        Method::Reject => {
            let _ = a.c.report(&if port.database.is_empty() {
                report!(
                    Fatal,
                    sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                    "pg_hba.conf rejects replication connection for host \"%s\", user \"%s\", %s",
                    host.as_str(),
                    port.user,
                    encryption()
                )
            } else {
                report!(
                    Fatal,
                    sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                    "pg_hba.conf rejects connection for host \"%s\", user \"%s\", database \"%s\", %s",
                    host.as_str(),
                    port.user,
                    port.database,
                    encryption()
                )
            });
            return None;
        }
        // cert is checked below, as if clientcert=verify-full with trust
        Method::Trust | Method::Cert => Status::Ok,
        Method::Peer => a.peer(cat, &is_member),
        Method::Password => a.password(cat),
        Method::Md5 | Method::Scram => a.challenge(cat),
        Method::Ident => a.ident(&is_member),
        Method::OAuth => a.oauth(&is_member),
        Method::Ldap => a.ldap(),
        Method::ImplicitReject => Status::Error(None),
    };
    if matches!(status, Status::Ok) && hba.clientcert == Some(true) {
        status = a.cert_auth(&is_member);
    }
    let g = shared.guc();
    for h in query::modules::client_auth_hooks(&shared.libraries, &g) {
        h.client_authentication(port.user, matches!(status, Status::Ok), &|n| g.get(n));
    }
    match status {
        Status::Ok => {}
        Status::Eof => return None,
        Status::Fatal(e) => {
            let _ = a.c.report(&e);
            return None;
        }
        Status::Error(detail) => {
            a.failed(detail, false);
            return None;
        }
        Status::Abandoned => {
            a.failed(None, true);
            return None;
        }
    }
    if a.log_auth && a.out.authn_id.is_none() {
        a.log_line(report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "connection authenticated: user=\"%s\" method=%s (%s:%d)",
            port.user,
            hba.method.name(),
            hba.file.as_str(),
            hba.line
        ));
    }
    a.c.send(B::Authentication(Authentication::Ok));
    Some(a.out)
}

impl<S: Read + Write> Auth<'_, S> {
    fn log_line(&self, m: PgError) {
        self.c.log.log(&m);
    }

    /// `auth_failed`: the FATAL goes to the client; the log also gets the
    /// detail and the matched line.
    fn failed(&mut self, detail: Option<String>, client_only: bool) {
        let user = self.port.user;
        let mut e = match self.hba.method {
            Method::Peer => report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "Peer authentication failed for user \"%s\"",
                user
            ),
            Method::Ident => report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "Ident authentication failed for user \"%s\"",
                user
            ),
            Method::Trust => report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "\"trust\" authentication failed for user \"%s\"",
                user
            ),
            Method::OAuth => report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "OAuth bearer authentication failed for user \"%s\"",
                user
            ),
            Method::Cert => report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "certificate authentication failed for user \"%s\"",
                user
            ),
            Method::Ldap => report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "LDAP authentication failed for user \"%s\"",
                user
            ),
            Method::Reject | Method::ImplicitReject => report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "authentication failed for user \"%s\": host rejected",
                user
            ),
            Method::Password | Method::Md5 | Method::Scram => report!(
                Fatal,
                sqlstate::INVALID_PASSWORD,
                "password authentication failed for user \"%s\"",
                user
            ),
        };
        let matched = detail_text(
            "Connection matched file \"%s\" line %d: \"%s\"",
            args![self.hba.file.as_str(), self.hba.line, self.hba.raw.as_str()],
        );
        let detail = match detail {
            Some(d) => format!("{d}\n{matched}"),
            None => matched,
        };
        // errdetail_log: the log only
        if !client_only {
            self.c.log.log(&e.clone().detail("%s", args![detail]));
        }
        e.severity = Severity::Fatal;
        if self.c.proto >> 16 < 3 {
            wire::encode_error_v2(&e, &mut self.c.out);
        } else {
            self.c.send(B::from_error(&e));
        }
        self.c.fatal = true;
        let _ = self.c.flush();
    }

    /// `set_authn_id`.
    fn set_authn_id(&mut self, id: &str) {
        self.out.authn_id = Some(id.to_string());
        if self.log_auth {
            self.log_line(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "connection authenticated: identity=\"%s\" method=%s (%s:%d)",
                id,
                self.hba.method.name(),
                self.hba.file.as_str(),
                self.hba.line
            ));
        }
    }

    fn request(&mut self, m: Authentication) -> Result<(), Status> {
        self.c.send(B::Authentication(m));
        self.c.flush().map_err(|_| Status::Eof)
    }

    /// The body of the client's next `p` message (`what`: the message for
    /// any other type).
    fn read_response(&mut self, what: &'static str, max: usize) -> Result<Vec<u8>, Status> {
        match wire::read_tag(&mut self.c.r) {
            Ok(Some(b'p')) => {}
            Ok(Some(t)) => return Err(protocol(what, args![t as i32])),
            _ => return Err(Status::Eof),
        }
        let log = self.c.log.clone();
        wire::read_body(&mut self.c.r, max).map_err(|e| match e {
            wire::Error::Comm(e) => {
                log.log(&e);
                Status::Eof
            }
            _ => Status::Eof,
        })
    }

    /// `recv_password_packet`.
    fn recv_password(&mut self) -> Result<String, Status> {
        let body = self.read_response(
            "expected password response, got message type %d",
            wire::MAX_AUTH_TOKEN_LENGTH,
        )?;
        let pw = wire::password(&body).map_err(|mut e| {
            e.severity = Severity::Fatal;
            fatal(e)
        })?;
        if pw.is_empty() {
            return Err(fatal(report!(
                Fatal,
                sqlstate::INVALID_PASSWORD,
                "empty password returned by client"
            )));
        }
        Ok(String::from_utf8_lossy(&pw).into_owned())
    }

    /// `get_role_password`: the stored secret, or the log detail why not.
    fn role_password(&mut self, cat: &CatalogSnapshot) -> Result<String, String> {
        let user = self.port.user;
        let Some(role) = cat.authid_by_name(user) else {
            return Err(detail_text("Role \"%s\" does not exist.", args![user]));
        };
        let Some(pw) = role.rolpassword.clone() else {
            return Err(detail_text(
                "User \"%s\" has no password assigned.",
                args![user],
            ));
        };
        if let Some(until) = role.rolvaliduntil {
            let now = types::datetime::current_timestamp();
            if until < now {
                return Err(detail_text(
                    "User \"%s\" has an expired password.",
                    args![user],
                ));
            }
            let threshold = self
                .shared
                .guc()
                .int("password_expiration_warning_threshold") as i64;
            let left = until.saturating_sub(now) as u64;
            if (left / 1_000_000) < threshold as u64 {
                const MIN: u64 = 60_000_000;
                let (days, hours, minutes) = (
                    left / (1440 * MIN),
                    left % (1440 * MIN) / (60 * MIN),
                    left % (60 * MIN) / MIN,
                );
                let detail = if days > 0 {
                    Msg::plural(
                        "The password for role \"%s\" will expire in %d day.",
                        "The password for role \"%s\" will expire in %d days.",
                        days,
                        args![user, days as i64],
                    )
                } else if hours > 0 {
                    Msg::plural(
                        "The password for role \"%s\" will expire in %d hour.",
                        "The password for role \"%s\" will expire in %d hours.",
                        hours,
                        args![user, hours as i64],
                    )
                } else if minutes > 0 {
                    Msg::plural(
                        "The password for role \"%s\" will expire in %d minute.",
                        "The password for role \"%s\" will expire in %d minutes.",
                        minutes,
                        args![user, minutes as i64],
                    )
                } else {
                    Msg {
                        id: "The password for role \"%s\" will expire in less than 1 minute.",
                        args: args![user],
                    }
                };
                let mut w = report!(Warning, sqlstate::WARNING, "role password will expire soon");
                w.detail = Some(detail);
                self.out.warnings.push((w, false));
            }
        }
        Ok(pw)
    }

    fn md5_warning(&mut self) {
        let w = report!(
            Warning,
            sqlstate::WARNING_DEPRECATED_FEATURE,
            "authenticated with an MD5-encrypted password"
        )
        .detail(
            "MD5 password support is deprecated and will be removed in a future release of PostgreSQL.",
            args![],
        );
        self.out.warnings.push((w, true));
    }

    /// `CheckPasswordAuth`.
    fn password(&mut self, cat: &CatalogSnapshot) -> Status {
        if let Err(s) = self.request(Authentication::CleartextPassword) {
            return s;
        }
        let pw = match self.recv_password() {
            Ok(p) => p,
            Err(s) => return s,
        };
        let user = self.port.user;
        let shadow = match self.role_password(cat) {
            Ok(s) => s,
            Err(d) => return Status::Error(Some(d)),
        };
        let ty = query::get_password_type(&shadow);
        if ty == query::PasswordType::Plaintext {
            return Status::Error(Some(detail_text(
                "Password of user \"%s\" is in unrecognized format.",
                args![user],
            )));
        }
        if !query::verifies(user, &shadow, &pw) {
            return Status::Error(Some(detail_text(
                "Password does not match for user \"%s\".",
                args![user],
            )));
        }
        if ty == query::PasswordType::Md5 {
            self.md5_warning();
        }
        self.set_authn_id(user);
        Status::Ok
    }

    /// `CheckPWChallengeAuth`: md5 for an md5 hash on an md5 line, else SCRAM.
    fn challenge(&mut self, cat: &CatalogSnapshot) -> Status {
        let (shadow, detail) = match self.role_password(cat) {
            Ok(s) => (Some(s), None),
            Err(d) => (None, Some(d)),
        };
        let md5_type = match &shadow {
            Some(s) => query::get_password_type(s) == query::PasswordType::Md5,
            None => self.shared.guc().get("password_encryption").as_deref() == Some("md5"),
        };
        let st = if self.hba.method == Method::Md5 && md5_type {
            self.md5(shadow.as_deref(), detail)
        } else {
            self.scram(shadow.as_deref(), detail)
        };
        if matches!(st, Status::Ok) {
            self.set_authn_id(self.port.user);
        }
        st
    }

    /// `CheckMD5Auth` / `md5_crypt_verify`.
    fn md5(&mut self, shadow: Option<&str>, detail: Option<String>) -> Status {
        let mut salt = [0u8; 4];
        if types::uuid::strong_random(&mut salt).is_err() {
            self.log_line(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "could not generate random MD5 salt"
            ));
            return Status::Error(None);
        }
        if let Err(s) = self.request(Authentication::Md5Password { salt }) {
            return s;
        }
        let pw = match self.recv_password() {
            Ok(p) => p,
            Err(s) => return s,
        };
        let Some(shadow) = shadow else {
            return Status::Error(detail);
        };
        let mut m = shadow.as_bytes()[3..].to_vec();
        m.extend_from_slice(&salt);
        let hex: String = md5(&m).iter().map(|b| format!("{b:02x}")).collect();
        if !same(format!("md5{hex}").as_bytes(), pw.as_bytes()) {
            return Status::Error(Some(detail_text(
                "Password does not match for user \"%s\".",
                args![self.port.user],
            )));
        }
        self.md5_warning();
        Status::Ok
    }

    /// `CheckSASLAuth` with the SCRAM-SHA-256 mechanism (`scram_init`,
    /// `scram_exchange`).
    fn scram(&mut self, shadow: Option<&str>, mut detail: Option<String>) -> Status {
        let user = self.port.user;
        // (iterations, salt base64, StoredKey, ServerKey), or a mock one
        let parsed = shadow.and_then(|s| {
            if query::get_password_type(s) != query::PasswordType::Scram {
                detail = Some(detail_text(
                    "User \"%s\" does not have a valid SCRAM secret.",
                    args![user],
                ));
                return None;
            }
            let (_, rest) = s.split_once('$')?;
            let (iters, rest) = rest.split_once(':')?;
            let (salt, rest) = rest.split_once('$')?;
            let (stored, server) = rest.split_once(':')?;
            Some((
                iters.trim().parse::<u32>().ok()?,
                salt.to_string(),
                unb64(stored)?,
                unb64(server)?,
            ))
        });
        let doomed = parsed.is_none();
        let (iterations, salt, stored_key, server_key) = parsed.unwrap_or_else(|| {
            // mock_scram_secret
            let mut m = user.as_bytes().to_vec();
            m.extend_from_slice(&self.shared.mock_nonce);
            let iters = self.shared.guc().int("scram_iterations").max(1) as u32;
            (iters, b64(&sha256(&m)[..16]), vec![0; 32], vec![0; 32])
        });
        // scram_get_mechanisms: the channel-binding variant first, with TLS
        let cbind = self.c.ssl.as_ref().map(|s| s.cert_hash.clone());
        let mut mechs = vec![b"SCRAM-SHA-256".to_vec()];
        if cbind.is_some() {
            mechs.insert(0, b"SCRAM-SHA-256-PLUS".to_vec());
        }
        if let Err(s) = self.request(Authentication::Sasl(mechs)) {
            return s;
        }
        const MAX_SASL: usize = 1024; // PG_MAX_SASL_MESSAGE_LENGTH
        let next = |a: &mut Self| -> Result<Vec<u8>, Status> {
            a.read_response("expected SASL response, got message type %d", MAX_SASL)
        };
        // SASLInitialResponse
        let body = match next(self) {
            Ok(b) => b,
            Err(s) => return s,
        };
        let init = match wire::SaslInitialResponse::decode(&body) {
            Ok(i) => i,
            Err(mut e) => {
                e.severity = Severity::Fatal;
                return fatal(e);
            }
        };
        // scram_init: PLUS only when it was offered
        let plus = init.mechanism == b"SCRAM-SHA-256-PLUS" && cbind.is_some();
        if init.mechanism != b"SCRAM-SHA-256" && !plus {
            return fatal(report!(
                Fatal,
                sqlstate::PROTOCOL_VIOLATION,
                "client selected an invalid SASL authentication mechanism"
            ));
        }
        let first = match init.data {
            Some(d) => d,
            None => {
                // no initial response: an empty challenge asks for it
                if let Err(s) = self.request(Authentication::SaslContinue(Vec::new())) {
                    return s;
                }
                match next(self) {
                    Ok(b) => b,
                    Err(s) => return s,
                }
            }
        };
        let first = match check_input(&first) {
            Ok(s) => s,
            Err(s) => return s,
        };
        let (bare, client_nonce) = match read_client_first(&first, plus, cbind.is_some()) {
            Ok(x) => x,
            Err(s) => return s,
        };
        let mut raw = [0u8; 18]; // SCRAM_RAW_NONCE_LEN
        if types::uuid::strong_random(&mut raw).is_err() {
            return fatal(report!(
                Fatal,
                sqlstate::INTERNAL_ERROR,
                "could not generate random nonce"
            ));
        }
        let server_nonce = b64(&raw);
        let server_first = format!("r={client_nonce}{server_nonce},s={salt},i={iterations}");
        if let Err(s) = self.request(Authentication::SaslContinue(
            server_first.clone().into_bytes(),
        )) {
            return s;
        }
        let fin = match next(self) {
            Ok(b) => b,
            Err(s) => return s,
        };
        let fin = match check_input(&fin) {
            Ok(s) => s,
            Err(s) => return s,
        };
        let cb = (plus).then_some(cbind.as_deref()).flatten();
        let (without_proof, final_nonce, proof) =
            match read_client_final(&fin, first.as_bytes()[0], cb) {
                Ok(x) => x,
                Err(s) => return s,
            };
        if !same(
            final_nonce.as_bytes(),
            format!("{client_nonce}{server_nonce}").as_bytes(),
        ) {
            return fatal(
                report!(
                    Fatal,
                    sqlstate::PROTOCOL_VIOLATION,
                    "invalid SCRAM response"
                )
                .detail("Nonce does not match.", args![]),
            );
        }
        // verify_client_proof, even for a mock secret (timing)
        let auth_msg = format!("{bare},{server_first},{without_proof}");
        let sig = hmac_sha256(&stored_key, auth_msg.as_bytes());
        let client_key: Vec<u8> = proof.iter().zip(&sig).map(|(a, b)| a ^ b).collect();
        if !same(&sha256(&client_key), &stored_key) || doomed {
            return Status::Error(detail);
        }
        let v = b64(&hmac_sha256(&server_key, auth_msg.as_bytes()));
        self.c.send(B::Authentication(Authentication::SaslFinal(
            format!("v={v}").into_bytes(),
        )));
        Status::Ok
    }

    /// `CheckCertAuth`: the client certificate's CN (or DN) must map to
    /// the user.
    fn cert_auth(&mut self, is_member: &dyn Fn(&str) -> bool) -> Status {
        let user = self.port.user;
        let Some(peer) = self.c.ssl.as_ref().and_then(|s| s.peer.clone()) else {
            return Status::Error(None);
        };
        let name = if self.hba.clientname_dn {
            Some(peer.dn.clone())
        } else {
            peer.cn.clone()
        };
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            self.log_line(report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "certificate authentication failed for user \"%s\": client certificate contains no user name",
                user
            ));
            return Status::Error(None);
        };
        // for cert, the subject DN is the identity even when the CN is
        // what's compared
        if self.hba.method == Method::Cert {
            self.set_authn_id(&peer.dn);
        }
        let mut msgs = Vec::new();
        let ok = query::hba::check_usermap(
            &self.shared.ident(),
            self.hba.usermap.as_deref(),
            user,
            &name,
            false,
            is_member,
            &mut msgs,
        );
        msgs.iter().for_each(|m| self.c.log.log(m));
        if ok {
            return Status::Ok;
        }
        if self.hba.method != Method::Cert {
            self.log_line(if self.hba.clientname_dn {
                report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "certificate validation (clientcert=verify-full) failed for user \"%s\": DN mismatch",
                    user
                )
            } else {
                report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "certificate validation (clientcert=verify-full) failed for user \"%s\": CN mismatch",
                    user
                )
            });
        }
        Status::Error(None)
    }

    /// `CheckLDAPAuth` (auth/ldap.rs).
    fn ldap(&mut self) -> Status {
        let o = &self.hba.ldap;
        if let Some(e) = ldap::precheck(o) {
            self.log_line(e);
            return Status::Error(None);
        }
        if let Err(s) = self.request(Authentication::CleartextPassword) {
            return s;
        }
        let pw = match self.recv_password() {
            Ok(p) => p,
            Err(s) => return s,
        };
        let g = self.shared.guc();
        let timeout = std::time::Duration::from_secs(g.int("authentication_timeout").max(1) as u64);
        let classical = g.bool("ferrogres.allow_classical_crypto");
        drop(g);
        let tls = ldap::Tls::from_env(classical);
        match ldap::authenticate(o, self.port.user, &pw, timeout, tls) {
            Ok(id) => {
                self.set_authn_id(&id);
                Status::Ok
            }
            Err(e) => {
                self.log_line(e);
                Status::Error(None)
            }
        }
    }

    /// `ident_inet`: asks the client host's Ident server (RFC 1413) who
    /// owns the connection, then checks the usermap.
    fn ident(&mut self, is_member: &dyn Fn(&str) -> bool) -> Status {
        let (Some(remote), Some(local)) = (self.port.client, self.port.server) else {
            return Status::Error(None);
        };
        let timeout = std::time::Duration::from_secs(
            self.shared.guc().int("authentication_timeout").max(1) as u64,
        );
        let name = match ident_query(remote, local, IDENT_PORT, timeout) {
            Ok(n) => n,
            Err(e) => {
                self.log_line(e);
                return Status::Error(None);
            }
        };
        self.set_authn_id(&name);
        let mut msgs = Vec::new();
        let ok = query::hba::check_usermap(
            &self.shared.ident(),
            self.hba.usermap.as_deref(),
            self.port.user,
            &name,
            false,
            is_member,
            &mut msgs,
        );
        msgs.iter().for_each(|m| self.c.log.log(m));
        if ok { Status::Ok } else { Status::Error(None) }
    }

    /// `auth_peer`.
    fn peer(&mut self, _cat: &CatalogSnapshot, is_member: &dyn Fn(&str) -> bool) -> Status {
        let uid = match crate::peer::peer_uid(self.port.fd) {
            Ok(u) => u,
            Err(e) => {
                self.log_line(report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "could not get peer credentials: %m",
                    strerror(&e)
                ));
                return Status::Error(None);
            }
        };
        let name = match crate::peer::user_name(uid) {
            Ok(Some(n)) => n,
            Ok(None) => {
                self.log_line(report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "local user with ID %ld does not exist",
                    uid as i64
                ));
                return Status::Error(None);
            }
            Err(e) => {
                self.log_line(report!(
                    Log,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "could not look up local user ID %ld: %m",
                    uid as i64,
                    strerror(&e)
                ));
                return Status::Error(None);
            }
        };
        self.set_authn_id(&name);
        let mut msgs = Vec::new();
        let ok = query::hba::check_usermap(
            &self.shared.ident(),
            self.hba.usermap.as_deref(),
            self.port.user,
            &name,
            false,
            is_member,
            &mut msgs,
        );
        msgs.iter().for_each(|m| self.c.log.log(m));
        if ok { Status::Ok } else { Status::Error(None) }
    }
}

const IDENT_PORT: u16 = 113;
const IDENT_USERNAME_MAX: usize = 512;

/// The Ident exchange of `ident_inet` with the server on `port` of the
/// client's host: the user name, or the LOG line saying why not.
// ponytail: no bind() to `local` first (std has no bind-then-connect); the
// kernel picks the source address, the same one unless the server listens
// on an IP alias.
fn ident_query(
    remote: SocketAddr,
    local: SocketAddr,
    port: u16,
    timeout: std::time::Duration,
) -> Result<String, PgError> {
    let addr = remote.ip().to_string();
    let port_s = port.to_string();
    let err = |id: &'static str, e: std::io::Error| {
        PgError::new(
            Severity::Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            id,
            args![addr.as_str(), port_s.as_str(), strerror(&e)],
        )
    };
    let mut s = std::net::TcpStream::connect_timeout(&SocketAddr::new(remote.ip(), port), timeout)
        .map_err(|e| {
            err(
                "could not connect to Ident server at address \"%s\", port %s: %m",
                e,
            )
        })?;
    let _ = s.set_read_timeout(Some(timeout));
    s.write_all(format!("{},{}\r\n", remote.port(), local.port()).as_bytes())
        .map_err(|e| {
            err(
                "could not send query to Ident server at address \"%s\", port %s: %m",
                e,
            )
        })?;
    // one recv, as upstream
    let mut buf = vec![0u8; 80 + IDENT_USERNAME_MAX - 1];
    let n = s.read(&mut buf).map_err(|e| {
        err(
            "could not receive response from Ident server at address \"%s\", port %s: %m",
            e,
        )
    })?;
    let resp = String::from_utf8_lossy(&buf[..n]).into_owned();
    interpret_ident_response(&resp).ok_or_else(|| {
        report!(
            Log,
            sqlstate::SUCCESSFUL_COMPLETION,
            "invalidly formatted response from Ident server: \"%s\"",
            resp
        )
    })
}

/// `interpret_ident_response`: the user name of a `port , port : USERID :
/// os : name\r\n` answer.
fn interpret_ident_response(r: &str) -> Option<String> {
    let r = r.split('\0').next().unwrap_or("");
    if r.len() < 2 || r.as_bytes()[r.len() - 2] != b'\r' {
        return None;
    }
    let line = &r[..r.find('\r')?];
    let ws = |c: char| c == ' ' || c == '\t';
    let (_, rest) = line.split_once(':')?;
    let rest = rest.trim_start_matches(ws);
    let end = rest.find(|c: char| c == ':' || ws(c)).unwrap_or(rest.len());
    // response_type[80]
    if &rest[..end.min(79)] != "USERID" || end > 79 {
        return None;
    }
    let rest = rest[end..].trim_start_matches(ws).strip_prefix(':')?;
    let (_os, name) = rest.split_once(':')?;
    let name = name.trim_start_matches(ws);
    Some(name.chars().take(IDENT_USERNAME_MAX).collect())
}

pub(crate) fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    s.find(" (os error ")
        .map_or(s.clone(), |i| s[..i].to_string())
}

/// The length checks of `scram_exchange`.
fn check_input(b: &[u8]) -> Result<String, Status> {
    if b.is_empty() {
        return Err(malformed("The message is empty.", args![]));
    }
    if b.contains(&0) {
        return Err(malformed(
            "Message length does not match input length.",
            args![],
        ));
    }
    Ok(String::from_utf8_lossy(b).into_owned())
}

/// `sanitize_char`.
fn sanitize_char(c: Option<u8>) -> String {
    match c.unwrap_or(0) {
        c @ 0x21..=0x7e => format!("'{}'", c as char),
        c => format!("0x{c:02x}"),
    }
}

/// `sanitize_str`: at most 30 characters, unprintable ones as '?'.
fn sanitize_str(s: &str) -> String {
    (s.bytes().take(30))
        .map(|c| {
            if (0x21..=0x7e).contains(&c) {
                c as char
            } else {
                '?'
            }
        })
        .collect()
}

/// `read_attr_value`: `attr=value`, then past the comma.
fn read_attr<'a>(p: &mut &'a str, attr: u8) -> Result<&'a str, Status> {
    let b = p.as_bytes();
    if b.first() != Some(&attr) {
        return Err(malformed(
            "Expected attribute \"%c\" but found \"%s\".",
            args![
                (attr as char).to_string(),
                sanitize_char(b.first().copied())
            ],
        ));
    }
    if b.get(1) != Some(&b'=') {
        return Err(malformed(
            "Expected character \"=\" for attribute \"%c\".",
            args![(attr as char).to_string()],
        ));
    }
    let rest = &p[2..];
    let (v, r) = rest.split_once(',').unwrap_or((rest, ""));
    *p = r;
    Ok(v)
}

/// `read_any_attr`.
fn read_any_attr<'a>(p: &mut &'a str) -> Result<(u8, &'a str), Status> {
    let Some(&a) = p.as_bytes().first() else {
        return Err(malformed(
            "Attribute expected, but found end of string.",
            args![],
        ));
    };
    if !a.is_ascii_alphabetic() {
        return Err(malformed(
            "Attribute expected, but found invalid character \"%s\".",
            args![sanitize_char(Some(a))],
        ));
    }
    read_attr(p, a).map(|v| (a, v))
}

/// `read_client_first_message`: (client-first-message-bare, nonce).
/// `plus`: SCRAM-SHA-256-PLUS was selected; `ssl`: TLS is in use.
fn read_client_first(input: &str, plus: bool, ssl: bool) -> Result<(String, String), Status> {
    let b = input.as_bytes();
    let no_cbind = || {
        malformed(
            "The client selected SCRAM-SHA-256-PLUS, but the SCRAM message does not include channel binding data.",
            args![],
        )
    };
    let mut p = match b[0] {
        c @ (b'n' | b'y') => {
            if plus {
                return Err(no_cbind());
            }
            if c == b'y' && ssl {
                return Err(fatal(
                    report!(
                        Fatal,
                        sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                        "SCRAM channel binding negotiation error"
                    )
                    .detail(
                        "The client supports SCRAM channel binding but thinks the server does not.  However, this server does support channel binding.",
                        args![],
                    ),
                ));
            }
            if b.get(1) != Some(&b',') {
                return Err(malformed(
                    "Comma expected, but found character \"%s\".",
                    args![sanitize_char(b.get(1).copied())],
                ));
            }
            &input[2..]
        }
        b'p' => {
            if !plus {
                return Err(malformed(
                    "The client selected SCRAM-SHA-256 without channel binding, but the SCRAM message includes channel binding data.",
                    args![],
                ));
            }
            let mut p = input;
            let ty = read_attr(&mut p, b'p')?;
            if ty != "tls-server-end-point" {
                return Err(fatal(report!(
                    Fatal,
                    sqlstate::PROTOCOL_VIOLATION,
                    "unsupported SCRAM channel-binding type \"%s\"",
                    sanitize_str(ty)
                )));
            }
            p
        }
        c => {
            return Err(malformed(
                "Unexpected channel-binding flag \"%s\".",
                args![sanitize_char(Some(c))],
            ));
        }
    };
    if p.starts_with('a') {
        return Err(fatal(report!(
            Fatal,
            sqlstate::FEATURE_NOT_SUPPORTED,
            "client uses authorization identity, but it is not supported"
        )));
    }
    if !p.starts_with(',') {
        return Err(malformed(
            "Unexpected attribute \"%s\" in client-first-message.",
            args![sanitize_char(p.bytes().next())],
        ));
    }
    p = &p[1..];
    let bare = p.to_string();
    if p.starts_with('m') {
        return Err(fatal(report!(
            Fatal,
            sqlstate::FEATURE_NOT_SUPPORTED,
            "client requires an unsupported SCRAM extension"
        )));
    }
    read_attr(&mut p, b'n')?;
    let nonce = read_attr(&mut p, b'r')?;
    if nonce
        .bytes()
        .any(|c| !(0x21..=0x7e).contains(&c) || c == b',')
    {
        return Err(fatal(report!(
            Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            "non-printable characters in SCRAM nonce"
        )));
    }
    while !p.is_empty() {
        read_any_attr(&mut p)?;
    }
    Ok((bare, nonce.to_string()))
}

/// `read_client_final_message`: (message without proof, nonce, proof).
/// `cbind`: our certificate hash when channel binding is in use.
fn read_client_final(
    input: &str,
    cbind_flag: u8,
    cbind: Option<&[u8]>,
) -> Result<(String, String, Vec<u8>), Status> {
    let mut p = input;
    let cb = read_attr(&mut p, b'c')?;
    if let Some(hash) = cbind {
        let mut want = b"p=tls-server-end-point,,".to_vec();
        want.extend_from_slice(hash);
        if cb != b64(&want) {
            return Err(fatal(report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "SCRAM channel binding check failed"
            )));
        }
    } else if !((cb == "biws" && cbind_flag == b'n') || (cb == "eSws" && cbind_flag == b'y')) {
        return Err(fatal(report!(
            Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            "unexpected SCRAM channel-binding attribute in client-final-message"
        )));
    }
    let nonce = read_attr(&mut p, b'r')?.to_string();
    let (proof_at, value) = loop {
        let at = input.len() - p.len();
        let (a, v) = read_any_attr(&mut p)?;
        if a == b'p' {
            break (at, v);
        }
    };
    let proof = unb64(value)
        .filter(|v| v.len() == 32)
        .ok_or_else(|| malformed("Malformed proof in client-final-message.", args![]))?;
    if !p.is_empty() {
        return Err(malformed(
            "Garbage found at the end of client-final-message.",
            args![],
        ));
    }
    Ok((input[..proof_at - 1].to_string(), nonce, proof))
}

/// `connection received` (log_connections receipt).
pub fn log_receipt(shared: &Shared, client: Option<SocketAddr>) {
    if log_connections(shared.guc().str("log_connections")) & LOG_RECEIPT == 0 {
        return;
    }
    shared_log(
        shared,
        match client {
            Some(a) => report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "connection received: host=%s port=%s",
                a.ip().to_string(),
                a.port().to_string()
            ),
            None => report!(
                Log,
                sqlstate::SUCCESSFUL_COMPLETION,
                "connection received: host=%s",
                "[local]"
            ),
        },
    );
}

/// `connection authorized` (log_connections authorization).
pub fn log_authorized(shared: &Shared, user: &str, db: &str, application_name: Option<&str>) {
    if log_connections(shared.guc().str("log_connections")) & LOG_AUTHORIZATION == 0 {
        return;
    }
    // an empty database: a physical replication connection
    let mut m = if db.is_empty() {
        detail_text("replication connection authorized: user=%s", args![user])
    } else {
        detail_text("connection authorized: user=%s", args![user])
            + &detail_text(" database=%s", args![db])
    };
    if let Some(a) = application_name {
        m += &detail_text(" application_name=%s", args![a]);
    }
    shared_log(
        shared,
        report!(Log, sqlstate::SUCCESSFUL_COMPLETION, "%s", m),
    );
}

/// The pg_hba.conf lines refused without `ferrogres.allow_classical_crypto`
/// (plan.md "Post-quantum only", Q11): md5, and cleartext `password`
/// outside `hostssl`.
pub fn classical_hba_items(lines: &[HbaLine]) -> Vec<String> {
    use query::hba::ConnType;
    let mut out = Vec::new();
    for h in lines {
        let at = format!("in \"{}\" line {}", h.file, h.line);
        let tls = h.conntype == ConnType::HostSsl;
        match h.method {
            Method::Md5 => out.push(format!("md5 authentication {at}")),
            Method::Password if !tls => {
                out.push(format!("password authentication without TLS {at}"))
            }
            // a bearer token is a credential in the clear like a password
            Method::OAuth if !tls => out.push(format!("OAuth bearer tokens without TLS {at}")),
            // the password crosses two links: client -> us, us -> the LDAP
            // server; each one in the clear is an item
            Method::Ldap => {
                if !tls {
                    out.push(format!("LDAP authentication without TLS {at}"));
                }
                if !h.ldap.tls && h.ldap.scheme.as_deref() != Some("ldaps") {
                    out.push(format!(
                        "LDAP server connection without TLS (ldaps or ldaptls) {at}"
                    ));
                }
            }
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ldap lines: the client link outside hostssl and the LDAP server
    /// link without ldaps/ldaptls are each a classical-crypto item.
    #[test]
    fn classical_ldap_items() {
        let (mut log, mut lines) = (Vec::new(), Vec::new());
        let text = "local all a ldap ldapserver=h ldapbasedn=x\n\
                    hostssl all b 0.0.0.0/0 ldap ldapserver=h ldapbasedn=x ldaptls=1\n\
                    hostssl all c 0.0.0.0/0 ldap ldapurl=\"ldaps://h/x\"\n\
                    hostssl all d 0.0.0.0/0 ldap ldapserver=h ldapprefix=x\n";
        query::hba::tokenize("f", text.as_bytes(), &mut lines, 0, &mut log);
        let h: Vec<_> = (lines.iter_mut())
            .filter_map(|tl| query::hba::parse_hba_line(tl, true, "", &mut log))
            .collect();
        assert_eq!(h.len(), 4);
        assert_eq!(
            classical_hba_items(&h),
            [
                "LDAP authentication without TLS in \"f\" line 1",
                "LDAP server connection without TLS (ldaps or ldaptls) in \"f\" line 1",
                "LDAP server connection without TLS (ldaps or ldaptls) in \"f\" line 4",
            ]
        );
    }

    /// `ident_inet` against a fake Ident server: the query names the two
    /// ports, the answer parses like `interpret_ident_response`.
    #[test]
    fn ident_exchange() {
        assert_eq!(
            interpret_ident_response("6193, 23 : USERID : UNIX : stjohns\r\n").as_deref(),
            Some("stjohns")
        );
        assert_eq!(interpret_ident_response("1,2:USERID:UNIX:x\n"), None);
        assert_eq!(interpret_ident_response("1,2 : ERROR : NO-USER\r\n"), None);
        assert_eq!(interpret_ident_response("1,2 : USERID\r\n"), None);
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut q = [0u8; 80];
            let n = s.read(&mut q).unwrap();
            s.write_all(b"40000 , 5432 : USERID : UNIX :  bob\r\n")
                .unwrap();
            String::from_utf8_lossy(&q[..n]).into_owned()
        });
        let remote: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        let local: SocketAddr = "127.0.0.1:5432".parse().unwrap();
        let d = std::time::Duration::from_secs(5);
        assert_eq!(ident_query(remote, local, port, d).unwrap(), "bob");
        assert_eq!(t.join().unwrap(), "40000,5432\r\n");
        // nobody listening
        let e = ident_query(remote, local, port, d).unwrap_err();
        assert!(
            e.message
                .render()
                .contains("could not connect to Ident server at address \"127.0.0.1\""),
            "{}",
            e.message.render()
        );
    }

    /// RFC 7677's exchange, server side.
    #[test]
    fn scram_messages() {
        let (bare, nonce) = read_client_first("n,,n=user,r=rOprNGfwEbeRWgbNEkqO", false, false)
            .ok()
            .unwrap();
        assert_eq!(
            (bare.as_str(), nonce.as_str()),
            ("n=user,r=rOprNGfwEbeRWgbNEkqO", "rOprNGfwEbeRWgbNEkqO")
        );
        let fin = "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=";
        let (without, n, proof) = read_client_final(fin, b'n', None).ok().unwrap();
        assert_eq!(
            without,
            "c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0"
        );
        assert_eq!(n, "rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0");
        let salted = types::digest::pbkdf2_sha256(
            b"pencil",
            &unb64("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap(),
            4096,
        );
        let stored = sha256(&hmac_sha256(&salted, b"Client Key"));
        let auth = format!("{bare},r={n},s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096,{without}");
        let sig = hmac_sha256(&stored, auth.as_bytes());
        let ck: Vec<u8> = proof.iter().zip(&sig).map(|(a, b)| a ^ b).collect();
        assert_eq!(sha256(&ck), stored);
        let v = b64(&hmac_sha256(
            &hmac_sha256(&salted, b"Server Key"),
            auth.as_bytes(),
        ));
        assert_eq!(v, "6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=");
        assert!(matches!(
            read_client_first("p=x,,n=,r=a", false, false),
            Err(Status::Fatal(_))
        ));
        assert_eq!(log_connections("on"), 7);
        assert_eq!(log_connections("receipt,setup_durations"), 9);
    }

    /// Mutated SCRAM client messages (as they arrive: bytes, through
    /// `check_input`) never panic the parsers (deterministic fuzz, P9-9).
    #[test]
    fn scram_parsers_fuzz() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let samples: [&[u8]; 5] = [
            b"n,,n=user,r=rOprNGfwEbeRWgbNEkqO",
            b"p=tls-server-end-point,,n=,r=abc",
            b"y,,n=,r=abc,x=ext",
            b"c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=",
            "c=cD10bHMtc2VydmVyLWVuZC1wb2ludCws,r=é,p=,".as_bytes(),
        ];
        let poke = |b: &[u8]| {
            let Ok(s) = check_input(b) else { return };
            for (plus, ssl) in [(false, false), (false, true), (true, true)] {
                let _ = read_client_first(&s, plus, ssl);
            }
            for flag in *b"nyp" {
                let _ = read_client_final(&s, flag, None);
                let _ = read_client_final(&s, flag, Some(&[1, 2, 3]));
            }
        };
        for s in samples {
            for n in 0..=s.len() {
                poke(&s[..n]);
            }
            for _ in 0..3000 {
                let mut x = s.to_vec();
                for _ in 0..1 + rand() % 3 {
                    let i = rand() as usize % (x.len() + 1);
                    let c =
                        [b',', b'=', b'p', b'r', b'c', 0xc3, 0, rand() as u8][rand() as usize % 8];
                    match rand() % 3 {
                        0 if i < x.len() => x[i] = c,
                        1 if i < x.len() => {
                            x.remove(i);
                        }
                        _ => x.insert(i, c),
                    }
                }
                poke(&x);
            }
        }
    }
}
