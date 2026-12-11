//! TLS on rustls (BACKLOG Q7): `be-secure-openssl.c` (`be_tls_init`,
//! `be_tls_open_server`, the pg_stat_ssl getters,
//! `be_tls_get_certificate_hash`), `be-secure-common.c`
//! (`check_ssl_key_file_permissions`). Post-quantum rules (plan.md): TLS
//! 1.3 and hybrid ML-KEM groups by default; classical groups and TLS 1.2
//! only with `ferrogres.allow_classical_crypto` (classical.rs), see
//! DEVIATIONS.md.
use errors::{PgError, report, sqlstate};
use guc::Guc;

/// How a `ssl_groups` name counts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    /// Hybrid ML-KEM or pure ML-KEM: post-quantum safe.
    PostQuantum,
    Classical,
}

/// OpenSSL's group names (case-insensitive), what they are, and whether
/// our provider (aws-lc-rs) has them. Names it lacks are skipped.
const GROUPS: &[(&str, GroupKind, bool)] = {
    use GroupKind::*;
    &[
        ("X25519MLKEM768", PostQuantum, true),
        ("SecP256r1MLKEM768", PostQuantum, true),
        ("SecP384r1MLKEM1024", PostQuantum, false),
        ("X448MLKEM1024", PostQuantum, false),
        ("curveSM2MLKEM768", PostQuantum, false),
        ("MLKEM768", PostQuantum, true),
        ("MLKEM1024", PostQuantum, true),
        ("MLKEM512", PostQuantum, false),
        ("X25519", Classical, true),
        ("prime256v1", Classical, true),
        ("P-256", Classical, true),
        ("secp256r1", Classical, true),
        ("secp384r1", Classical, true),
        ("P-384", Classical, true),
        ("secp521r1", Classical, false),
        ("P-521", Classical, false),
        ("X448", Classical, false),
        ("ffdhe2048", Classical, false),
        ("ffdhe3072", Classical, false),
        ("ffdhe4096", Classical, false),
        ("ffdhe6144", Classical, false),
        ("ffdhe8192", Classical, false),
        ("brainpoolP256r1", Classical, false),
        ("brainpoolP384r1", Classical, false),
        ("brainpoolP512r1", Classical, false),
        ("secp256k1", Classical, false),
    ]
};

/// The entries of a `ssl_groups` list (OpenSSL's `SSL_CTX_set1_groups_list`
/// syntax: `:` and `/` separate, `?` and `*` prefix), with what each is
/// (`None`: unknown name).
pub fn groups(list: &str) -> Vec<(&str, Option<(GroupKind, bool)>)> {
    list.split([':', '/'])
        .map(|n| n.trim_start_matches(['?', '*']))
        .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("DEFAULT"))
        .map(|n| {
            let g = GROUPS.iter().find(|g| g.0.eq_ignore_ascii_case(n));
            (n, g.map(|g| (g.1, g.2)))
        })
        .collect()
}

/// The classical-crypto items of the TLS settings (classical.rs): with
/// `ssl` on, classical groups in `ssl_groups` and protocol versions below
/// TLS 1.3. (setting, item)
pub fn classical_items(g: &Guc) -> Vec<(&'static str, String)> {
    if !g.bool("ssl") {
        return vec![];
    }
    let mut out: Vec<(&'static str, String)> = groups(g.str("ssl_groups"))
        .into_iter()
        .filter(|(_, k)| matches!(k, Some((GroupKind::Classical, _))))
        .map(|(n, _)| {
            (
                "ssl_groups",
                format!("classical key exchange group {n} in ssl_groups"),
            )
        })
        .collect();
    for (name, bad) in [
        (
            "ssl_min_protocol_version",
            g.enum_str("ssl_min_protocol_version") != "TLSv1.3",
        ),
        (
            "ssl_max_protocol_version",
            !matches!(g.enum_str("ssl_max_protocol_version"), "" | "TLSv1.3"),
        ),
    ] {
        if bad {
            out.push((name, format!("{name} = {}", g.enum_str(name))));
        }
    }
    out
}

#[derive(Clone)]
/// What pg_stat_ssl, sslinfo and authentication see of a connection.
pub struct Info {
    /// `SSL_get_version`: "TLSv1.3".
    pub version: &'static str,
    /// OpenSSL's cipher name: "TLS_AES_256_GCM_SHA384".
    pub cipher: String,
    pub bits: i32,
    /// The verified client certificate.
    pub peer: Option<x509::Peer>,
    /// The client negotiated ALPN "postgresql".
    pub alpn: bool,
    pub cert_hash: Vec<u8>,
    /// The host's `ssl_ca_file` was loaded (`secure_loaded_verify_locations`).
    pub ca: bool,
}

/// Why `accept` failed: the reason for "could not accept SSL connection:
/// %s" and the detail (certificate verification failure data).
pub type AcceptError = (String, Option<String>);

#[cfg(feature = "tls")]
pub use imp::*;

#[cfg(not(feature = "tls"))]
pub use none::*;

/// A build without TLS: `ssl = on` can't load, SSLRequest gets 'N'.
#[cfg(not(feature = "tls"))]
mod none {
    use super::*;
    use std::io::{self, Read, Write};

    #[derive(Clone)]
    pub enum Conn {}
    pub struct Config {
        pub sni: bool,
        never: Conn,
    }

    pub fn load(g: &Guc, _: bool) -> Result<Option<std::sync::Arc<Config>>, PgError> {
        if !g.bool("ssl") {
            return Ok(None);
        }
        Err(report!(
            Fatal,
            sqlstate::CONFIG_FILE_ERROR,
            "SSL is not supported by this build"
        ))
    }

    pub struct Stream<S> {
        pub sock: S,
    }

    impl<S> Stream<S> {
        pub fn new(sock: S) -> Stream<S> {
            Stream { sock }
        }
    }

    impl<S: Read> Read for Stream<S> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.sock.read(buf)
        }
    }

    impl<S: Write> Write for Stream<S> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.sock.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.sock.flush()
        }
    }

    pub fn pending(t: &Conn) -> bool {
        match *t {}
    }

    pub struct Writer {
        pub tls: Conn,
        #[allow(dead_code)]
        pub sock: Box<dyn Write>,
    }

    impl Write for Writer {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            match self.tls {}
        }
        fn flush(&mut self) -> io::Result<()> {
            match self.tls {}
        }
    }

    pub fn accept<S>(
        cfg: &Config,
        _: &mut Stream<S>,
        _: &[u8],
    ) -> Result<(Conn, Info), AcceptError> {
        match cfg.never {}
    }
}

#[cfg(feature = "tls")]
mod imp {
    use super::*;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, CertificateRevocationListDer, PrivateKeyDer};
    use rustls::{ServerConfig, ServerConnection};
    use std::cell::RefCell;
    use std::io::{self, Read, Write};
    use std::rc::Rc;
    use std::sync::Arc;

    /// A loaded TLS configuration (`SSL_context`).
    pub struct Config {
        /// Loaded with `ssl_sni` on (`SSL_hosts->sni_enabled`).
        pub sni: bool,
        /// pg_hosts.conf entries by (lower case) host names.
        hosts: Vec<(Vec<String>, Arc<Host>)>,
        /// The `*` entry, or the postgresql.conf settings.
        default_host: Option<Arc<Host>>,
        /// The `/no_sni/` entry.
        no_sni: Option<Arc<Host>>,
    }

    /// One host's TLS configuration (`HostsLine` with its `ssl_ctx`).
    struct Host {
        server: Arc<ServerConfig>,
        /// tls-server-end-point channel binding data: its certificate's
        /// hash (`be_tls_get_certificate_hash`).
        cert_hash: Vec<u8>,
        /// `ssl_ca_file` was loaded (`secure_loaded_verify_locations`).
        ca: bool,
    }

    /// A `HostsLine`: the settings of one host.
    struct HostLine {
        names: Vec<String>,
        cert: String,
        key: String,
        ca: String,
        cmd: String,
        reload: bool,
        /// pg_hosts.conf position, for messages.
        line: i32,
        file: String,
    }

    thread_local! {
        /// The last client certificate failure of this thread's handshake
        /// (`CallbackErr.cert_errdetail`).
        static VERIFY_FAILED: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// Wraps the client certificate verifier to keep `verify_cb`'s detail:
    /// the failing certificate's depth and subject/serial/issuer.
    #[derive(Debug)]
    struct LoggingVerifier(Arc<dyn rustls::server::danger::ClientCertVerifier>);

    /// `prepare_cert_name`: the last 71 characters ("..." in front), ASCII only.
    fn prepare_cert_name(n: &str) -> String {
        let mut n = n.to_string();
        if n.len() > 71 {
            let mut at = n.len() - 71;
            while !n.is_char_boundary(at) {
                at += 1;
            }
            n = format!("...{}", &n[at + 3.min(n.len() - at)..]);
        }
        // pg_clean_ascii (escapes bytes >= 0x80 and controls as \xNN)
        n.bytes()
            .map(|b| match b {
                32..=126 => (b as char).to_string(),
                _ => format!("\\x{b:02x}"),
            })
            .collect()
    }

    impl rustls::server::danger::ClientCertVerifier for LoggingVerifier {
        fn offer_client_auth(&self) -> bool {
            self.0.offer_client_auth()
        }
        fn client_auth_mandatory(&self) -> bool {
            self.0.client_auth_mandatory()
        }
        fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
            self.0.root_hint_subjects()
        }
        fn verify_client_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            intermediates: &[CertificateDer<'_>],
            now: rustls::pki_types::UnixTime,
        ) -> Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
            let r = self.0.verify_client_cert(end_entity, intermediates, now);
            if let Err(rustls::Error::InvalidCertificate(why)) = &r {
                use rustls::CertificateError as C;
                let chain: Vec<_> = std::iter::once(end_entity)
                    .chain(intermediates)
                    .filter_map(|c| x509::parse(c).map(|p| p.peer()))
                    .collect();
                // an unknown issuer is reported for the last certificate
                // that chains up from ours
                let (depth, msg) = match why {
                    C::Revoked => (0, "certificate revoked".to_string()),
                    C::UnknownIssuer => {
                        let mut i = 0;
                        while i + 1 < chain.len() && chain[i].issuer == chain[i + 1].subject {
                            i += 1;
                        }
                        (i, "unable to get local issuer certificate".to_string())
                    }
                    C::Expired | C::ExpiredContext { .. } => (0, "certificate has expired".into()),
                    C::NotValidYet | C::NotValidYetContext { .. } => {
                        (0, "certificate is not yet valid".into())
                    }
                    C::BadSignature => (0, "certificate signature failure".into()),
                    e => (0, format!("{e:?}")),
                };
                if let Some(c) = chain.get(depth) {
                    VERIFY_FAILED.with(|v| {
                        *v.borrow_mut() = Some(format!(
                            "Client certificate verification failed at depth {depth}: {msg}.\nFailed certificate data (unverified): subject \"{}\", serial number {}, issuer \"{}\".",
                            prepare_cert_name(&c.subject),
                            c.serial,
                            prepare_cert_name(&c.issuer)
                        ));
                    });
                }
            }
            r
        }
        fn verify_tls12_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            self.0.verify_tls12_signature(message, cert, dss)
        }
        fn verify_tls13_signature(
            &self,
            message: &[u8],
            cert: &CertificateDer<'_>,
            dss: &rustls::DigitallySignedStruct,
        ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
            self.0.verify_tls13_signature(message, cert, dss)
        }
        fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
            self.0.supported_verify_schemes()
        }
    }

    /// What every host shares: crypto provider and protocol versions.
    struct Common {
        provider: Arc<rustls::crypto::CryptoProvider>,
        versions: Vec<&'static rustls::SupportedProtocolVersion>,
    }

    fn cfe(id: &'static str, a: Vec<errors::Arg>) -> PgError {
        PgError::new(errors::Severity::Fatal, sqlstate::CONFIG_FILE_ERROR, id, a)
    }

    /// `be_tls_init`: `None` with `ssl` off. Errors are FATAL; a reload
    /// logs them and keeps the old configuration.
    pub fn load(g: &Guc, is_start: bool) -> Result<Option<Arc<Config>>, PgError> {
        if !g.bool("ssl") {
            return Ok(None);
        }
        use rustls::crypto::aws_lc_rs as p;
        let mut provider = p::default_provider();
        // protocol versions
        let version = |name: &str| -> Result<Option<u8>, PgError> {
            Ok(match g.enum_str(name) {
                "" => None,
                "TLSv1.2" => Some(2),
                "TLSv1.3" => Some(3),
                v => {
                    return Err(report!(
                        Fatal,
                        sqlstate::SUCCESSFUL_COMPLETION,
                        "\"%s\" setting \"%s\" not supported by this build",
                        name,
                        v
                    ));
                }
            })
        };
        let mut min = version("ssl_min_protocol_version")?.unwrap_or(2);
        // with the classical-crypto flag an unset minimum is stock's TLSv1.2
        if g.bool("ferrogres.allow_classical_crypto")
            && g.source("ssl_min_protocol_version") == Some(guc::Source::Default)
        {
            min = 2;
        }
        let max = version("ssl_max_protocol_version")?.unwrap_or(3);
        if min > max {
            return Err(
                cfe("could not set SSL protocol version range", vec![]).detail(
                    "\"%s\" cannot be higher than \"%s\".",
                    errors::args!["ssl_min_protocol_version", "ssl_max_protocol_version"],
                ),
            );
        }
        let versions: Vec<&'static rustls::SupportedProtocolVersion> =
            [(2, &rustls::version::TLS12), (3, &rustls::version::TLS13)]
                .into_iter()
                .filter(|(v, _)| (min..=max).contains(v))
                .map(|(_, v)| v)
                .collect();
        // ssl_groups (initialize_ecdh)
        let mut kx = Vec::new();
        let mut unknown = None;
        for (name, kind) in groups(g.str("ssl_groups")) {
            let group: &'static dyn rustls::crypto::SupportedKxGroup =
                match name.to_ascii_lowercase().as_str() {
                    "x25519mlkem768" => p::kx_group::X25519MLKEM768,
                    "secp256r1mlkem768" => p::kx_group::SECP256R1MLKEM768,
                    "mlkem768" => p::kx_group::MLKEM768,
                    "mlkem1024" => p::kx_group::MLKEM1024,
                    "x25519" => p::kx_group::X25519,
                    "prime256v1" | "p-256" | "secp256r1" => p::kx_group::SECP256R1,
                    "secp384r1" | "p-384" => p::kx_group::SECP384R1,
                    _ => {
                        if kind.is_none() {
                            unknown.get_or_insert(name.to_string());
                        }
                        continue;
                    }
                };
            if !kx
                .iter()
                .any(|k: &&dyn rustls::crypto::SupportedKxGroup| k.name() == group.name())
            {
                kx.push(group);
            }
        }
        if unknown.is_some() || kx.is_empty() {
            let why = match unknown {
                Some(n) => format!("group '{n}' cannot be set"),
                None => "No valid groups found".into(),
            };
            return Err(cfe(
                "could not set group names specified in ssl_groups: %s",
                errors::args![why],
            )
            .hint(
                "Ensure that each group name is spelled correctly and supported by the installed version of OpenSSL.",
                vec![],
            ));
        }
        provider.kx_groups = kx;
        // ssl_tls13_ciphers; ssl_ciphers (TLS 1.2, OpenSSL syntax) is not
        // mapped: rustls has only ECDHE AEAD suites (DEVIATIONS.md)
        let tls13 = g.str("ssl_tls13_ciphers");
        if !tls13.is_empty() {
            let names: Vec<&str> = tls13.split(':').collect();
            provider.cipher_suites.retain(|s| {
                let n = s.suite().as_str().unwrap_or("");
                match n.strip_prefix("TLS13_") {
                    Some(rest) => names.iter().any(|w| w.strip_prefix("TLS_") == Some(rest)),
                    None => true,
                }
            });
            if !provider
                .cipher_suites
                .iter()
                .any(|s| s.version() == &rustls::version::TLS13)
            {
                return Err(cfe(
                    "could not set the TLSv1.3 cipher suites (no valid ciphers available)",
                    vec![],
                ));
            }
        }
        let common = Common {
            provider: Arc::new(provider),
            versions,
        };

        // hosts: pg_hosts.conf with ssl_sni (an empty or missing file counts
        // as none), else the postgresql.conf settings
        let sni = g.bool("ssl_sni");
        let mut lines = if sni { load_hosts(g)? } else { vec![] };
        if lines.is_empty() {
            lines.push(HostLine {
                names: vec![],
                cert: g.str("ssl_cert_file").into(),
                key: g.str("ssl_key_file").into(),
                ca: g.str("ssl_ca_file").into(),
                cmd: g.str("ssl_passphrase_command").into(),
                reload: g.bool("ssl_passphrase_command_supports_reload"),
                line: 0,
                file: String::new(),
            });
        }
        let mut cfg = Config {
            sni,
            hosts: vec![],
            default_host: None,
            no_sni: None,
        };
        let mut seen: Vec<String> = vec![];
        for h in lines {
            let at = |mut e: PgError| {
                e.context = Some(errors::Msg {
                    id: "line %d of configuration file \"%s\"",
                    args: errors::args![h.line, h.file.clone()],
                });
                e
            };
            // names are checked before the host's files are loaded
            let kind = h.names.first().map(String::as_str);
            match kind {
                None | Some("*") if cfg.default_host.is_some() => {
                    return Err(at(cfe("multiple default hosts specified", vec![])));
                }
                Some("/no_sni/") if cfg.no_sni.is_some() => {
                    return Err(at(cfe("multiple no_sni hosts specified", vec![])));
                }
                Some(n) if n != "*" && n != "/no_sni/" => {
                    for n in &h.names {
                        let n = n.to_ascii_lowercase();
                        if seen.contains(&n) {
                            return Err(at(cfe(
                                "multiple entries for host \"%s\" specified",
                                errors::args![n],
                            )));
                        }
                        seen.push(n);
                    }
                }
                _ => {}
            }
            let host = Arc::new(load_host(g, &common, &h, is_start)?);
            match kind {
                None | Some("*") => cfg.default_host = Some(host),
                Some("/no_sni/") => cfg.no_sni = Some(host),
                Some(_) => {
                    let names = h.names.iter().map(|n| n.to_ascii_lowercase()).collect();
                    cfg.hosts.push((names, host));
                }
            }
        }
        // (a hosts file of only non-default entries is fine: connections
        // without a matching name fail the handshake)
        Ok(Some(Arc::new(cfg)))
    }

    /// `init_host_context`: one host's certificate, key and client CA.
    fn load_host(g: &Guc, common: &Common, h: &HostLine, is_start: bool) -> Result<Host, PgError> {
        let provider = &common.provider;
        // certificate and key
        let cert_file = h.cert.as_str();
        let certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_file_iter(resolve(g, cert_file))
                .and_then(|i| i.collect::<Result<Vec<_>, _>>())
                .map_err(pem_error)
                .and_then(|c| match c.is_empty() {
                    true => Err("no certificate found".into()),
                    false => Ok(c),
                })
                .map_err(|e| {
                    cfe(
                        "could not load server certificate file \"%s\": %s",
                        errors::args![cert_file, e],
                    )
                })?;
        let key_file = h.key.as_str();
        check_key_permissions(g, key_file)?;
        let key = load_key(g, h, is_start, provider)?;
        let leaf = x509::parse(&certs[0]).ok_or_else(|| {
            cfe(
                "could not load server certificate file \"%s\": %s",
                errors::args![cert_file, "bad certificate"],
            )
        })?;
        // SSL_CTX_check_private_key; rustls's own check (keys_match)
        // refuses X.509 v1 certificates, which OpenSSL takes
        if key.public_key().is_some_and(|k| k.as_ref() != leaf.spki) {
            return Err(cfe(
                "check of private key failed: %s",
                errors::args!["key values mismatch"],
            ));
        }
        let cert_hash = leaf.end_point_hash(&certs[0]);
        let certified = rustls::sign::CertifiedKey::new(certs, key);

        // CA and CRLs: client certificates are requested only with a CA
        let ca_file = h.ca.as_str();
        let builder = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&common.versions)
            .map_err(|e| {
                report!(
                    Fatal,
                    sqlstate::SUCCESSFUL_COMPLETION,
                    "could not create SSL context: %s",
                    e.to_string()
                )
            })?;
        let builder = if ca_file.is_empty() {
            builder.with_no_client_auth()
        } else {
            let mut roots = rustls::RootCertStore::empty();
            CertificateDer::pem_file_iter(resolve(g, ca_file))
                .and_then(|i| i.collect::<Result<Vec<_>, _>>())
                .map_err(pem_error)
                .and_then(|c| {
                    c.into_iter()
                        .try_for_each(|c| roots.add(c))
                        .map_err(|e| e.to_string())
                })
                .map_err(|e| {
                    cfe(
                        "could not load root certificate file \"%s\": %s",
                        errors::args![ca_file, e],
                    )
                })?;
            let crls = load_crls(g)?;
            let v = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::new(roots),
                provider.clone(),
            )
            .with_crls(crls)
            .allow_unauthenticated()
            .build()
            .map_err(|e| {
                cfe(
                    "could not load root certificate file \"%s\": %s",
                    errors::args![ca_file, e.to_string()],
                )
            })?;
            builder.with_client_cert_verifier(Arc::new(LoggingVerifier(v)))
        };
        let mut server =
            builder.with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
        server.alpn_protocols = vec![b"postgresql".to_vec()];
        // no session resumption: each connection does a full handshake
        server.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        server.send_tls13_tickets = 0;
        Ok(Host {
            server: Arc::new(server),
            cert_hash,
            ca: !ca_file.is_empty(),
        })
    }

    /// Resolves a file setting against the data directory (the server runs
    /// there upstream).
    fn resolve(g: &Guc, file: &str) -> std::path::PathBuf {
        std::path::Path::new(g.str("data_directory")).join(file)
    }

    /// A setting's file.
    fn path(g: &Guc, name: &str) -> std::path::PathBuf {
        resolve(g, g.str(name))
    }

    /// `pg_hosts.conf` line context.
    fn at_line(mut e: PgError, line: i32, file: &str) -> PgError {
        e.context = Some(errors::Msg {
            id: "line %d of configuration file \"%s\"",
            args: errors::args![line, file.to_string()],
        });
        e
    }

    /// `wait_result_to_str`.
    fn wait_reason(st: std::process::ExitStatus) -> String {
        use std::os::unix::process::ExitStatusExt;
        match (st.code(), st.signal()) {
            (Some(127), _) => "command not found".into(),
            (Some(126), _) => "command not executable".into(),
            (Some(c), _) => format!("child process exited with exit code {c}"),
            (None, Some(s)) => format!("child process was terminated by signal {s}"),
            _ => "child process exited with unrecognized status".into(),
        }
    }

    /// `run_ssl_passphrase_command` (be-secure-common.c): `cmd` with `%p`
    /// replaced by the prompt, through the shell; the first line of its
    /// output without the line ending. Failures are FATAL at server start,
    /// else the reload fails.
    // ponytail: %f is accepted (stock rejects it); a failing command on
    // reload fails the reload (stock logs, then fails on the empty passphrase).
    fn run_passphrase_command(cmd: &str, is_start: bool) -> Result<Vec<u8>, PgError> {
        use std::process::{Command, Stdio};
        let sev = if is_start {
            errors::Severity::Fatal
        } else {
            errors::Severity::Log
        };
        // same prompt as OpenSSL uses internally
        let command = crate::pgarch::replace_placeholders(
            cmd,
            "ssl_passphrase_command",
            "",
            "Enter PEM pass phrase:",
        )?;
        let io_err = |e: io::Error, id: &'static str| {
            let (code, m) = storage::smgr::file_error(&e);
            PgError::new(sev, code, id, errors::args![command.clone(), m])
        };
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(&command)
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| io_err(e, "could not execute command \"%s\": %m"))?;
        // fgets(buf, PEM_BUFSIZE): up to 1023 bytes or a line
        let mut out = child.stdout.take().expect("piped");
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while buf.len() < 1023 {
            match out.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    buf.push(byte[0]);
                    if byte[0] == b'\n' {
                        break;
                    }
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(io_err(e, "could not read from command \"%s\": %m"));
                }
            }
        }
        let _ = io::copy(&mut out, &mut io::sink());
        let st = child.wait().map_err(|_| {
            PgError::new(
                sev,
                sqlstate::IO_ERROR,
                "could not close pipe to external command: %m",
                errors::args!["unknown error"],
            )
        })?;
        if !st.success() {
            return Err(PgError::new(
                sev,
                sqlstate::IO_ERROR,
                "command \"%s\" failed",
                errors::args![command.clone()],
            )
            .detail("%s", errors::args![wait_reason(st)]));
        }
        // pg_strip_crlf
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        Ok(buf)
    }

    /// `SSL_CTX_use_PrivateKey_file` with the passphrase callbacks
    /// `init_host_context` installs: the command at server start, on reload
    /// only with `supports_reload`; a key that needs one otherwise can't be
    /// reloaded.
    fn load_key(
        g: &Guc,
        h: &HostLine,
        is_start: bool,
        provider: &rustls::crypto::CryptoProvider,
    ) -> Result<Arc<dyn rustls::sign::SigningKey>, PgError> {
        let key_file = h.key.as_str();
        let fail = |e: String| {
            cfe(
                "could not load private key file \"%s\": %s",
                errors::args![key_file, e],
            )
        };
        let bytes = std::fs::read(resolve(g, key_file))
            .map_err(|e| fail(storage::smgr::file_error(&e).1))?;
        let text = String::from_utf8_lossy(&bytes);
        let key = if text.contains(crate::tls_key::BEGIN) {
            let enc = crate::tls_key::pem_section(&text)
                .ok_or_else(|| fail("bad base64 decode".into()))?;
            if h.cmd.is_empty() || !(is_start || h.reload) {
                return Err(if is_start {
                    // OpenSSL would prompt on the terminal
                    fail("bad password read".into())
                } else {
                    cfe(
                        "private key file \"%s\" cannot be reloaded because it requires a passphrase",
                        errors::args![key_file],
                    )
                });
            }
            let pass = run_passphrase_command(&h.cmd, is_start)?;
            let der = crate::tls_key::decrypt(&enc, &pass).map_err(|e| fail(e.into()))?;
            PrivateKeyDer::from(rustls::pki_types::PrivatePkcs8KeyDer::from(der))
        } else {
            PrivateKeyDer::from_pem_slice(&bytes).map_err(|e| fail(pem_error(e)))?
        };
        provider
            .key_provider
            .load_private_key(key)
            .map_err(|e| fail(e.to_string()))
    }

    /// `load_hosts` / `parse_hosts_line` (be-secure-common.c): the lines of
    /// pg_hosts.conf; none when the file is missing or empty.
    fn load_hosts(g: &Guc) -> Result<Vec<HostLine>, PgError> {
        let file = g.str("hosts_file");
        let text = match std::fs::read(file) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => {
                return Err(cfe(
                    "could not load file \"%s\": %s",
                    errors::args![file, storage::smgr::file_error(&e).1],
                ));
            }
        };
        let mut toks = Vec::new();
        let mut log = Vec::new();
        query::hba::tokenize(file, &text, &mut toks, 0, &mut log);
        if let Some(e) = log.into_iter().next() {
            return Err(e);
        }
        let mut out = Vec::new();
        for t in toks {
            if let Some(e) = &t.err {
                return Err(at_line(
                    cfe("%s", errors::args![e.clone()]),
                    t.line,
                    &t.file,
                ));
            }
            let err = |id: &'static str| at_line(cfe(id, vec![]), t.line, &t.file);
            let mut f = t.fields.iter();
            let names: Vec<String> = f
                .next()
                .map_or(vec![], |v| v.iter().map(|x| x.s.clone()).collect());
            if names.len() > 1 && names.iter().any(|n| n == "*" || n == "/no_sni/") {
                return Err(err(
                    "default and non-SNI entries cannot be mixed with other entries",
                ));
            }
            // one value per field
            let mut one = |multi: &'static str| -> Result<Option<String>, PgError> {
                match f.next() {
                    None => Ok(None),
                    Some(v) if v.len() > 1 => Err(err(multi)),
                    Some(v) => Ok(v.first().map(|x| x.s.clone())),
                }
            };
            let cert = one("multiple values specified for SSL certificate")?
                .ok_or_else(|| err("missing entry at end of line"))?;
            let key = one("multiple values specified for SSL key")?
                .ok_or_else(|| err("missing entry at end of line"))?;
            let ca = one("multiple values specified for SSL CA")?.unwrap_or_default();
            let cmd = one("multiple values specified for SSL passphrase command")?;
            let mut reload = false;
            if cmd.is_some() {
                let r = f.next();
                if f.next().is_some() {
                    return Err(err("extra fields at end of line"));
                }
                if let Some(v) = r {
                    reload = match v.as_slice() {
                        [x] => types::parse_bool(&x.s),
                        _ => None,
                    }
                    .ok_or_else(|| {
                        err("incorrect syntax for boolean value SSL_passphrase_cmd_reload")
                    })?;
                }
            }
            out.push(HostLine {
                names,
                cert,
                key,
                ca,
                cmd: cmd.unwrap_or_default(),
                reload,
                line: t.line,
                file: t.file.clone(),
            });
        }
        Ok(out)
    }

    /// `check_ssl_key_file_permissions`. The database user is the data
    /// directory's owner (we don't call geteuid).
    fn check_key_permissions(g: &Guc, file: &str) -> Result<(), PgError> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let full = resolve(g, file);
        let m = std::fs::metadata(&full).map_err(|e| {
            let (code, m) = storage::smgr::file_error(&e);
            report!(
                Fatal,
                code,
                "could not access private key file \"%s\": %m",
                file,
                m
            )
        })?;
        let ft = m.file_type();
        if !ft.is_file() || ft.is_fifo() {
            return Err(report!(
                Fatal,
                sqlstate::CONFIG_FILE_ERROR,
                "private key file \"%s\" is not a regular file",
                file
            ));
        }
        let me = std::fs::metadata(g.str("data_directory")).map_or(m.uid(), |d| d.uid());
        if m.uid() != me && m.uid() != 0 {
            return Err(report!(
                Fatal,
                sqlstate::CONFIG_FILE_ERROR,
                "private key file \"%s\" must be owned by the database user or root",
                file
            ));
        }
        let mode = m.mode();
        if (m.uid() == me && mode & 0o077 != 0) || (m.uid() == 0 && mode & 0o037 != 0) {
            return Err(report!(
                Fatal,
                sqlstate::CONFIG_FILE_ERROR,
                "private key file \"%s\" has group or world access",
                file
            )
            .detail(
                "File must have permissions u=rw (0600) or less if owned by the database user, or permissions u=rw,g=r (0640) or less if owned by root.",
                vec![],
            ));
        }
        Ok(())
    }

    fn pem_error(e: rustls::pki_types::pem::Error) -> String {
        use rustls::pki_types::pem::Error as E;
        match e {
            E::Io(e) => storage::smgr::file_error(&e).1,
            E::NoItemsFound => "no PEM item found".into(),
            e => format!("{e:?}"),
        }
    }

    /// `ssl_crl_file` and the files of `ssl_crl_dir`.
    fn load_crls(g: &Guc) -> Result<Vec<CertificateRevocationListDer<'static>>, PgError> {
        let (file, dir) = (g.str("ssl_crl_file"), g.str("ssl_crl_dir"));
        let mut out = Vec::new();
        let mut read = |p: std::path::PathBuf| {
            CertificateRevocationListDer::pem_file_iter(p)
                .and_then(|i| i.collect::<Result<Vec<_>, _>>())
                .map(|c| out.extend(c))
                .map_err(pem_error)
        };
        let fail = |e: String| match (file.is_empty(), dir.is_empty()) {
            (false, true) => cfe(
                "could not load SSL certificate revocation list file \"%s\": %s",
                errors::args![file, e],
            ),
            (true, false) => cfe(
                "could not load SSL certificate revocation list directory \"%s\": %s",
                errors::args![dir, e],
            ),
            _ => cfe(
                "could not load SSL certificate revocation list file \"%s\" or directory \"%s\": %s",
                errors::args![file, dir, e],
            ),
        };
        if !file.is_empty() {
            read(path(g, "ssl_crl_file")).map_err(fail)?;
        }
        if !dir.is_empty() {
            // OpenSSL looks the directory up at verification time: a missing
            // one is no error here
            let entries = std::fs::read_dir(path(g, "ssl_crl_dir"))
                .into_iter()
                .flatten();
            for e in entries.flatten() {
                // a c_rehash folder: CRLs are <hash>.r<n>
                if e.file_name().to_string_lossy().contains(".r") {
                    read(e.path()).map_err(fail)?;
                }
            }
        }
        Ok(out)
    }

    /// A TLS connection: shared by the session's stream and its
    /// lock-wait notice writer (same thread).
    pub type Conn = Rc<RefCell<ServerConnection>>;

    /// The client stream, plain until [`accept`] turns on TLS.
    pub struct Stream<S> {
        pub sock: S,
        tls: Option<Conn>,
    }

    impl<S> Stream<S> {
        pub fn new(sock: S) -> Stream<S> {
            Stream { sock, tls: None }
        }
    }

    impl<S: Read + Write> Read for Stream<S> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            match &self.tls {
                None => self.sock.read(buf),
                Some(t) => rustls::Stream::new(&mut *t.borrow_mut(), &mut self.sock).read(buf),
            }
        }
    }

    impl<S: Read + Write> Write for Stream<S> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match &self.tls {
                None => self.sock.write(buf),
                Some(t) => rustls::Stream::new(&mut *t.borrow_mut(), &mut self.sock).write(buf),
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            match &self.tls {
                None => self.sock.flush(),
                Some(t) => rustls::Stream::new(&mut *t.borrow_mut(), &mut self.sock).flush(),
            }
        }
    }

    /// Decrypted bytes not read yet (a poll on the socket can't see them).
    pub fn pending(t: &Conn) -> bool {
        (t.borrow_mut().process_new_packets()).map_or(true, |s| s.plaintext_bytes_to_read() > 0)
    }

    /// Writes through the TLS connection to a second handle on the socket
    /// (the lock-wait notice writer).
    pub struct Writer {
        pub tls: Conn,
        pub sock: Box<dyn Write>,
    }

    impl Write for Writer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tls.borrow_mut().writer().write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            let mut t = self.tls.borrow_mut();
            while t.wants_write() {
                t.write_tls(&mut self.sock)?;
            }
            self.sock.flush()
        }
    }

    /// The host for a ClientHello (`sni_clienthello_cb`): the pg_hosts.conf
    /// entry named by SNI (case-insensitive), else the default, or for no
    /// SNI the `/no_sni/` entry, else the default. The alert is the TLS
    /// alert code to send when none applies.
    fn pick_host<'a>(cfg: &'a Config, sni: Option<&str>) -> Result<&'a Arc<Host>, u8> {
        // handshake_failure: OpenSSL turns missing_extension into it before a
        // version is chosen; unrecognized_name
        match sni {
            _ if !cfg.sni => cfg.default_host.as_ref().ok_or(80),
            Some(n) => cfg
                .hosts
                .iter()
                .find(|(names, _)| names.iter().any(|h| h.eq_ignore_ascii_case(n)))
                .map(|(_, h)| h)
                .or(cfg.default_host.as_ref())
                .ok_or(112),
            None => cfg.no_sni.as_ref().or(cfg.default_host.as_ref()).ok_or(40),
        }
    }

    /// `be_tls_open_server`: the handshake on `s`, after `initial` (bytes
    /// already read: a direct-SSL ClientHello). The error is the reason
    /// for "could not accept SSL connection: %s".
    pub fn accept<S: Read + Write>(
        cfg: &Config,
        s: &mut Stream<S>,
        initial: &[u8],
    ) -> Result<(Conn, Info), AcceptError> {
        // the verifier's failure data goes with the failure
        accept_inner(cfg, s, initial).map_err(|(e, d)| {
            (
                e,
                d.or_else(|| VERIFY_FAILED.with(|v| v.borrow_mut().take())),
            )
        })
    }

    fn accept_inner<S: Read + Write>(
        cfg: &Config,
        s: &mut Stream<S>,
        mut initial: &[u8],
    ) -> Result<(Conn, Info), AcceptError> {
        VERIFY_FAILED.with(|v| v.borrow_mut().take());
        // read the ClientHello, pick the host, continue with its config
        let mut acc = rustls::server::Acceptor::default();
        let accepted = loop {
            if !initial.is_empty() {
                acc.read_tls(&mut initial)
                    .map_err(|e| (e.to_string(), None))?;
            } else {
                match acc.read_tls(&mut s.sock) {
                    Ok(0) => return Err(("EOF detected".into(), None)),
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        return Err(("EOF detected".into(), None));
                    }
                    Err(e) => return Err((e.to_string(), None)),
                }
            }
            match acc.accept() {
                Ok(Some(a)) => break a,
                Ok(None) => {}
                Err((e, mut alert)) => {
                    let _ = alert.write(&mut s.sock);
                    return Err((e.to_string(), None));
                }
            }
        };
        let name = accepted.client_hello().server_name().map(str::to_string);
        let host = match pick_host(cfg, name.as_deref()) {
            Ok(h) => h,
            Err(code) => {
                // a fatal alert record (TLS 1.2 record layer, accepted by all)
                let code = if code == 80 { 40 } else { code };
                let _ = s.sock.write_all(&[21, 3, 3, 0, 2, 2, code]);
                return Err((
                    match name {
                        Some(_) => "no SSL configuration for the host name".into(),
                        None => {
                            "no hostname provided in callback, and no fallback configured".into()
                        }
                    },
                    None,
                ));
            }
        };
        let mut c = match accepted.into_connection(host.server.clone()) {
            Ok(c) => c,
            Err((e, mut alert)) => {
                let _ = alert.write(&mut s.sock);
                return Err((e.to_string(), None));
            }
        };
        while c.is_handshaking() {
            match c.complete_io(&mut s.sock) {
                Ok((0, 0)) => return Err(("EOF detected".into(), None)),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return Err(("EOF detected".into(), None));
                }
                Err(e) => return Err((e.to_string(), None)),
            }
        }
        let suite = c.negotiated_cipher_suite();
        let name = suite.and_then(|s| s.suite().as_str()).unwrap_or("");
        let info = Info {
            version: match c.protocol_version() {
                Some(rustls::ProtocolVersion::TLSv1_2) => "TLSv1.2",
                _ => "TLSv1.3",
            },
            cipher: match name.strip_prefix("TLS13_") {
                Some(rest) => format!("TLS_{rest}"),
                None => name.to_string(),
            },
            bits: if name.contains("AES_128") { 128 } else { 256 },
            peer: (c.peer_certificates())
                .and_then(|p| p.first())
                .and_then(|p| x509::parse(p))
                .map(|p| p.peer()),
            alpn: c.alpn_protocol() == Some(b"postgresql"),
            cert_hash: host.cert_hash.clone(),
            ca: host.ca,
        };
        let t = Rc::new(RefCell::new(c));
        s.tls = Some(t.clone());
        Ok((t, info))
    }
}

/// Just enough X.509 DER for the names, serial and key of a certificate.
#[cfg_attr(not(feature = "tls"), allow(dead_code))]
pub mod x509 {
    /// One TLV: (tag, contents, rest).
    fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (&tag, b) = b.split_first()?;
        let (&l, mut b) = b.split_first()?;
        let len = if l < 0x80 {
            l as usize
        } else {
            let n = (l & 0x7f) as usize;
            if n == 0 || n > 4 || b.len() < n {
                return None;
            }
            let v = b[..n].iter().fold(0usize, |a, &x| (a << 8) | x as usize);
            b = &b[n..];
            v
        };
        (b.len() >= len).then(|| (tag, &b[..len], &b[len..]))
    }

    fn whole(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
        let (t, c, rest) = tlv(b)?;
        Some((t, c, &b[..b.len() - rest.len()]))
    }

    /// A parsed certificate (borrowing its DER).
    pub struct Cert<'a> {
        serial: &'a [u8],
        issuer: &'a [u8],
        subject: &'a [u8],
        /// The whole SubjectPublicKeyInfo.
        pub spki: &'a [u8],
        sig_alg: &'a [u8],
    }

    pub fn parse(der: &[u8]) -> Option<Cert<'_>> {
        let (0x30, cert, _) = tlv(der)? else {
            return None;
        };
        let (0x30, mut tbs, rest) = tlv(cert)? else {
            return None;
        };
        let (0x30, sig_alg, _) = tlv(rest)? else {
            return None;
        };
        if tbs.first() == Some(&0xa0) {
            tbs = tlv(tbs)?.2;
        }
        let (0x02, serial, tbs) = tlv(tbs)? else {
            return None;
        };
        let (_, _, tbs) = tlv(tbs)?; // signature
        let (0x30, issuer, tbs) = tlv(tbs)? else {
            return None;
        };
        let (_, _, tbs) = tlv(tbs)?; // validity
        let (0x30, subject, tbs) = tlv(tbs)? else {
            return None;
        };
        let (0x30, _, spki) = whole(tbs)? else {
            return None;
        };
        Some(Cert {
            serial,
            issuer,
            subject,
            spki,
            sig_alg,
        })
    }

    /// A client certificate's names as authentication and pg_stat_ssl use
    /// them.
    #[derive(Clone, Debug)]
    pub struct Peer {
        /// The first commonName (`peer_cn`).
        pub cn: Option<String>,
        /// RFC 2253, last RDN first (`peer_dn`).
        pub dn: String,
        /// `X509_NAME_to_cstring`: "/CN=x/O=y".
        pub subject: String,
        pub issuer: String,
        /// Decimal (`BN_bn2dec`).
        pub serial: String,
    }

    const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
    const SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
    const SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];

    impl Cert<'_> {
        /// tls-server-end-point (RFC 5929): the certificate hashed with its
        /// signature's hash, SHA-256 for MD5/SHA-1 and unknown ones.
        pub fn end_point_hash(&self, der: &[u8]) -> Vec<u8> {
            use types::digest::{sha256, sha384, sha512};
            let Some((_, oid, params)) = tlv(self.sig_alg) else {
                return sha256(der);
            };
            let hash =
                match oid {
                    // sha384WithRSAEncryption, ecdsa-with-SHA384
                    [.., 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c]
                    | [.., 0xce, 0x3d, 0x04, 0x03, 0x03] => SHA384,
                    [.., 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d]
                    | [.., 0xce, 0x3d, 0x04, 0x03, 0x04] => SHA512,
                    // RSASSA-PSS: params [0] hashAlgorithm
                    [.., 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a] => (|| {
                        let (_, seq, _) = tlv(params)?;
                        let (0xa0, h, _) = tlv(seq)? else { return None };
                        let (_, alg, _) = tlv(h)?;
                        Some(tlv(alg)?.1)
                    })()
                    .unwrap_or(SHA256),
                    _ => SHA256,
                };
            match hash {
                SHA384 => sha384(der),
                SHA512 => sha512(der),
                _ => sha256(der),
            }
        }

        pub fn peer(&self) -> Peer {
            let subject = rdns(self.subject);
            let issuer = rdns(self.issuer);
            let slash = |n: &[Vec<(String, String)>]| {
                n.iter()
                    .flatten()
                    .map(|(k, v)| format!("/{k}={}", escape(v, false)))
                    .collect::<String>()
            };
            let dn = subject
                .iter()
                .rev()
                .map(|rdn| {
                    rdn.iter()
                        .map(|(k, v)| format!("{k}={}", escape(v, true)))
                        .collect::<Vec<_>>()
                        .join("+")
                })
                .collect::<Vec<_>>()
                .join(",");
            Peer {
                cn: subject
                    .iter()
                    .flatten()
                    .find(|(k, _)| k == "CN")
                    .map(|(_, v)| v.clone()),
                dn,
                subject: slash(&subject),
                issuer: slash(&issuer),
                serial: decimal(self.serial),
            }
        }
    }

    /// OpenSSL's short names (`OBJ_nid2sn`) of the usual name attributes.
    fn short_name(oid: &[u8]) -> String {
        let known: &[(&[u8], &str)] = &[
            (&[0x55, 0x04, 0x03], "CN"),
            (&[0x55, 0x04, 0x04], "SN"),
            (&[0x55, 0x04, 0x05], "serialNumber"),
            (&[0x55, 0x04, 0x06], "C"),
            (&[0x55, 0x04, 0x07], "L"),
            (&[0x55, 0x04, 0x08], "ST"),
            (&[0x55, 0x04, 0x09], "street"),
            (&[0x55, 0x04, 0x0a], "O"),
            (&[0x55, 0x04, 0x0b], "OU"),
            (&[0x55, 0x04, 0x0c], "title"),
            (&[0x55, 0x04, 0x11], "postalCode"),
            (&[0x55, 0x04, 0x2a], "GN"),
            (&[0x55, 0x04, 0x2b], "initials"),
            (&[0x55, 0x04, 0x2e], "dnQualifier"),
            (
                &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01],
                "emailAddress",
            ),
            (
                &[0x09, 0x92, 0x26, 0x89, 0x93, 0xf2, 0x2c, 0x64, 0x01, 0x19],
                "DC",
            ),
            (
                &[0x09, 0x92, 0x26, 0x89, 0x93, 0xf2, 0x2c, 0x64, 0x01, 0x01],
                "UID",
            ),
        ];
        if let Some((_, n)) = known.iter().find(|(o, _)| *o == oid) {
            return n.to_string();
        }
        // dotted form
        let mut parts = Vec::new();
        if let Some((&first, rest)) = oid.split_first() {
            parts.push((first / 40) as u64);
            parts.push((first % 40) as u64);
            let mut v = 0u64;
            for &b in rest {
                v = (v << 7) | (b & 0x7f) as u64;
                if b & 0x80 == 0 {
                    parts.push(v);
                    v = 0;
                }
            }
        }
        parts
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(".")
    }

    /// A Name's RDNs, each a list of (short name, value).
    fn rdns(mut b: &[u8]) -> Vec<Vec<(String, String)>> {
        let mut out = Vec::new();
        while let Some((_, mut set, rest)) = tlv(b) {
            b = rest;
            let mut rdn = Vec::new();
            while let Some((_, atv, rest)) = tlv(set) {
                set = rest;
                let Some((_, oid, v)) = tlv(atv) else { break };
                let Some((tag, v, _)) = tlv(v) else { break };
                let text = match tag {
                    // BMPString
                    0x1e => String::from_utf16_lossy(
                        &v.chunks(2)
                            .map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]))
                            .collect::<Vec<_>>(),
                    ),
                    _ => String::from_utf8_lossy(v).into_owned(),
                };
                rdn.push((short_name(oid), text));
            }
            out.push(rdn);
        }
        out
    }

    /// `ASN1_STRFLGS_RFC2253` escaping (`msb`: bytes above 127 as \XX too).
    fn escape(v: &str, msb: bool) -> String {
        let mut out = String::new();
        let n = v.len();
        for (i, c) in v.char_indices() {
            let first = i == 0;
            let last = i + c.len_utf8() == n;
            match c {
                ',' | '+' | '"' | '\\' | '<' | '>' | ';' => {
                    out.push('\\');
                    out.push(c);
                }
                '#' if first => out.push_str("\\#"),
                ' ' if first || last => out.push_str("\\ "),
                c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                    out.push_str(&format!("\\{:02X}", c as u32))
                }
                c if msb && !c.is_ascii() => {
                    let mut b = [0; 4];
                    for x in c.encode_utf8(&mut b).bytes() {
                        out.push_str(&format!("\\{x:02X}"));
                    }
                }
                c => out.push(c),
            }
        }
        out
    }

    /// A DER INTEGER in decimal (`BN_bn2dec`).
    fn decimal(b: &[u8]) -> String {
        let neg = b.first().is_some_and(|&x| x & 0x80 != 0);
        let mut mag: Vec<u8> = if neg {
            // two's complement magnitude
            let mut m: Vec<u8> = b.iter().map(|x| !x).collect();
            for x in m.iter_mut().rev() {
                let (v, carry) = x.overflowing_add(1);
                *x = v;
                if !carry {
                    break;
                }
            }
            m
        } else {
            b.to_vec()
        };
        let mut digits = Vec::new();
        while mag.iter().any(|&x| x != 0) {
            let mut rem = 0u32;
            for x in mag.iter_mut() {
                let cur = (rem << 8) | *x as u32;
                *x = (cur / 10) as u8;
                rem = cur % 10;
            }
            digits.push(b'0' + rem as u8);
        }
        if digits.is_empty() {
            digits.push(b'0');
        }
        if neg {
            digits.push(b'-');
        }
        digits.reverse();
        String::from_utf8(digits).unwrap()
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn decimal_and_escape() {
            assert_eq!(super::decimal(&[0x01, 0x00]), "256");
            assert_eq!(super::decimal(&[0x00]), "0");
            assert_eq!(super::decimal(&[0xff]), "-1");
            assert_eq!(
                super::decimal(&[0x20, 0x21, 0x12, 0x14, 0x12, 0x00, 0x00]),
                "9043560784592896"
            );
            assert_eq!(super::escape(" a,b ", false), "\\ a\\,b\\ ");
            assert_eq!(super::short_name(&[0x2b, 0x06, 0x01]), "1.3.6.1");
        }
    }
}
