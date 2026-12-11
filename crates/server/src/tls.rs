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
}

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
        pub ca: bool,
        never: Conn,
    }

    pub fn load(g: &Guc) -> Result<Option<std::sync::Arc<Config>>, PgError> {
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

    pub fn accept<S>(cfg: &Config, _: &mut Stream<S>, _: &[u8]) -> Result<(Conn, Info), String> {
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
        server: Arc<ServerConfig>,
        /// `ssl_ca_file` was loaded (`secure_loaded_verify_locations`).
        pub ca: bool,
        /// tls-server-end-point channel binding data: our certificate's
        /// hash (`be_tls_get_certificate_hash`).
        pub cert_hash: Vec<u8>,
    }

    fn cfe(id: &'static str, a: Vec<errors::Arg>) -> PgError {
        PgError::new(errors::Severity::Fatal, sqlstate::CONFIG_FILE_ERROR, id, a)
    }

    /// `be_tls_init`: `None` with `ssl` off. Errors are FATAL; a reload
    /// logs them and keeps the old configuration.
    pub fn load(g: &Guc) -> Result<Option<Arc<Config>>, PgError> {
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
        let min = version("ssl_min_protocol_version")?.unwrap_or(2);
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
        let provider = Arc::new(provider);

        // certificate and key
        let cert_file = g.str("ssl_cert_file");
        let certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_file_iter(path(g, "ssl_cert_file"))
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
        let key_file = g.str("ssl_key_file");
        check_key_permissions(g, key_file)?;
        let key = PrivateKeyDer::from_pem_file(path(g, "ssl_key_file"))
            .map_err(pem_error)
            .and_then(|k| {
                provider
                    .key_provider
                    .load_private_key(k)
                    .map_err(|e| e.to_string())
            })
            .map_err(|e| {
                cfe(
                    "could not load private key file \"%s\": %s",
                    errors::args![key_file, e],
                )
            })?;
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
        let ca_file = g.str("ssl_ca_file");
        let builder = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&versions)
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
            CertificateDer::pem_file_iter(path(g, "ssl_ca_file"))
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
            builder.with_client_cert_verifier(v)
        };
        let mut server =
            builder.with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
        server.alpn_protocols = vec![b"postgresql".to_vec()];
        // no session resumption: each connection does a full handshake
        server.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        server.send_tls13_tickets = 0;
        Ok(Some(Arc::new(Config {
            server: Arc::new(server),
            ca: !ca_file.is_empty(),
            cert_hash,
        })))
    }

    /// Resolves a file setting against the data directory (the server runs
    /// there upstream).
    fn path(g: &Guc, name: &str) -> std::path::PathBuf {
        std::path::Path::new(g.str("data_directory")).join(g.str(name))
    }

    /// `check_ssl_key_file_permissions`. The database user is the data
    /// directory's owner (we don't call geteuid).
    fn check_key_permissions(g: &Guc, file: &str) -> Result<(), PgError> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let full = path(g, "ssl_key_file");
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
            let entries = std::fs::read_dir(path(g, "ssl_crl_dir"))
                .map_err(|e| fail(storage::smgr::file_error(&e).1))?;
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

    /// `be_tls_open_server`: the handshake on `s`, after `initial` (bytes
    /// already read: a direct-SSL ClientHello). The error is the reason
    /// for "could not accept SSL connection: %s".
    pub fn accept<S: Read + Write>(
        cfg: &Config,
        s: &mut Stream<S>,
        mut initial: &[u8],
    ) -> Result<(Conn, Info), String> {
        let mut c = ServerConnection::new(cfg.server.clone()).map_err(|e| e.to_string())?;
        while !initial.is_empty() {
            c.read_tls(&mut initial).map_err(|e| e.to_string())?;
            if let Err(e) = c.process_new_packets() {
                let _ = c.write_tls(&mut s.sock);
                return Err(e.to_string());
            }
        }
        while c.is_handshaking() {
            match c.complete_io(&mut s.sock) {
                Ok((0, 0)) => return Err("EOF detected".into()),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    return Err("EOF detected".into());
                }
                Err(e) => return Err(e.to_string()),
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
            cert_hash: cfg.cert_hash.clone(),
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
