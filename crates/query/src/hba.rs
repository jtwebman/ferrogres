//! pg_hba.conf and pg_ident.conf (src/backend/libpq/hba.c): tokenizing
//! (quotes, comments, continuation lines, `@file`, include / include_if_exists
//! / include_dir), parsing each line, matching a connection, user name maps,
//! and the rows of `pg_hba_file_rules` / `pg_ident_file_mappings`
//! (src/backend/utils/adt/hbafuncs.c).
//!
//! Parse problems are returned as LOG messages (with upstream's CONTEXT
//! "line N of configuration file"); the caller prints them or drops them.
// ponytail: host names in an address field never match (no reverse DNS
// lookup, check_hostname) and samenet never matches (no interface netmask
// list); samehost compares against this machine's addresses.

use errors::{Arg, Msg, PgError, Severity, SqlState, args, sqlstate};
use std::net::IpAddr;
use std::sync::Arc;

/// CONF_FILE_MAX_DEPTH
const MAX_DEPTH: u32 = 10;

/// One token of a field (`AuthToken`).
#[derive(Clone)]
pub struct Token {
    pub s: String,
    pub quoted: bool,
    re: Option<Arc<regex::Regex>>,
}

impl Token {
    fn new(s: String, quoted: bool) -> Token {
        Token {
            s,
            quoted,
            re: None,
        }
    }
    fn keyword(&self, k: &str) -> bool {
        !self.quoted && self.s == k
    }
    fn member_check(&self) -> bool {
        !self.quoted && self.s.starts_with('+')
    }
    /// `regexec_auth_token`; `None` when it doesn't match.
    fn regexec(&self, s: &str) -> Option<Vec<regex::RegMatch>> {
        let chars: Vec<u32> = s.chars().map(|c| c as u32).collect();
        let mut m = [regex::RegMatch::UNSET; 2];
        let re = self.re.as_ref()?;
        re.exec(&chars, 0, &mut m, 0, None)
            .ok()
            .filter(|&b| b)
            .map(|_| m.to_vec())
    }
}

/// One tokenized line (`TokenizedAuthLine`).
pub struct TokLine {
    pub fields: Vec<Vec<Token>>,
    pub file: String,
    pub line: i32,
    pub raw: String,
    pub err: Option<String>,
}

fn blank(c: u8) -> bool {
    c == b' ' || c == b'\t'
}

fn ctx(e: PgError, file: &str, line: i32) -> PgError {
    let mut e = e;
    e.context = Some(Msg {
        id: "line %d of configuration file \"%s\"",
        args: args![line, file],
    });
    e
}

fn log_err(code: SqlState, id: &'static str, a: Vec<Arg>) -> PgError {
    PgError::new(Severity::Log, code, id, a)
}

/// A config-file error: logged with its line, and its text returned
/// for `err_msg`.
fn conf_err(log: &mut Vec<PgError>, file: &str, line: i32, e: PgError) -> String {
    let s = e.message.render();
    log.push(ctx(e, file, line));
    s
}

fn strerror(e: &std::io::Error) -> String {
    let s = e.to_string();
    match s.find(" (os error ") {
        Some(i) => s[..i].to_string(),
        None => s,
    }
}

/// `next_token`: (token, initial quote, terminated by a comma).
fn next_token(s: &[u8], pos: &mut usize) -> Option<(String, bool, bool)> {
    let mut i = *pos;
    while i < s.len() && (blank(s[i]) || s[i] == b',') {
        i += 1;
    }
    let mut buf = Vec::new();
    let (mut in_quote, mut was_quote, mut saw_quote) = (false, false, false);
    let (mut initial_quote, mut comma) = (false, false);
    while i < s.len() && (!blank(s[i]) || in_quote) {
        let c = s[i];
        if c == b'#' && !in_quote {
            i = s.len();
            break;
        }
        if c == b',' && !in_quote {
            comma = true;
            break;
        }
        if c != b'"' || was_quote {
            buf.push(c);
        }
        was_quote = in_quote && c == b'"' && !was_quote;
        if c == b'"' {
            in_quote = !in_quote;
            saw_quote = true;
            if buf.is_empty() {
                initial_quote = true;
            }
        }
        i += 1;
    }
    *pos = i;
    (saw_quote || !buf.is_empty()).then(|| {
        (
            String::from_utf8_lossy(&buf).into_owned(),
            initial_quote,
            comma,
        )
    })
}

/// `open_auth_file`: the file's bytes, or the error (logged, and its text).
fn open_auth_file(
    path: &str,
    depth: u32,
    log: &mut Vec<PgError>,
) -> Result<Vec<u8>, (Option<std::io::Error>, String)> {
    if depth > MAX_DEPTH {
        let e = log_err(
            sqlstate::PROGRAM_LIMIT_EXCEEDED,
            "could not open file \"%s\": maximum nesting depth exceeded",
            args![path],
        );
        let s = e.message.render();
        log.push(e);
        return Err((None, s));
    }
    std::fs::read(path).map_err(|e| {
        let m = log_err(
            sqlstate::UNDEFINED_FILE,
            "could not open file \"%s\": %m",
            args![path, strerror(&e)],
        );
        let s = m.message.render();
        log.push(m);
        (Some(e), s)
    })
}

/// `tokenize_expand_file`: the tokens of every line of an `@file`.
fn expand_file(
    tokens: &mut Vec<Token>,
    outer: &str,
    inc: &str,
    depth: u32,
    err: &mut Option<String>,
    log: &mut Vec<PgError>,
) {
    let full = guc::absolute_location(inc, Some(outer), None);
    let text = match open_auth_file(&full, depth, log) {
        Ok(t) => t,
        Err((_, s)) => {
            *err = Some(s);
            return;
        }
    };
    let mut lines = Vec::new();
    tokenize(&full, &text, &mut lines, depth, log);
    for l in lines {
        if let Some(e) = l.err {
            *err = Some(e);
            break;
        }
        tokens.extend(l.fields.into_iter().flatten());
    }
}

/// `tokenize_include_file`.
fn include_file(
    outer: &str,
    inc: &str,
    out: &mut Vec<TokLine>,
    depth: u32,
    missing_ok: bool,
    err: &mut Option<String>,
    log: &mut Vec<PgError>,
) {
    let full = guc::absolute_location(inc, Some(outer), None);
    match open_auth_file(&full, depth, log) {
        Ok(text) => tokenize(&full, &text, out, depth, log),
        Err((Some(e), _)) if missing_ok && e.kind() == std::io::ErrorKind::NotFound => {
            log.push(log_err(
                sqlstate::SUCCESSFUL_COMPLETION,
                "skipping missing authentication file \"%s\"",
                args![full],
            ));
        }
        Err((_, s)) => *err = Some(s),
    }
}

/// `GetConfFilesInDir`: the `*.conf` files of a directory, sorted.
fn conf_files_in_dir(
    dir: &str,
    calling: &str,
    log: &mut Vec<PgError>,
) -> Result<Vec<String>, String> {
    let abs = guc::absolute_location(dir, Some(calling), None);
    let rd = std::fs::read_dir(&abs).map_err(|e| {
        log.push(log_err(
            sqlstate::UNDEFINED_FILE,
            "could not open configuration directory \"%s\": %m",
            args![abs.as_str(), strerror(&e)],
        ));
        errors::printf(
            "could not open directory \"%s\"",
            &[Arg::from(abs.as_str())],
        )
    })?;
    let mut files: Vec<String> = rd
        .flatten()
        .filter(|de| {
            let n = de.file_name().to_string_lossy().into_owned();
            n.len() >= 6 && !n.starts_with('.') && n.ends_with(".conf") && !de.path().is_dir()
        })
        .map(|de| de.path().to_string_lossy().into_owned())
        .collect();
    files.sort();
    Ok(files)
}

/// `tokenize_auth_file`: appends the lines of `text` (from `file`) to `out`.
pub fn tokenize(
    file: &str,
    text: &[u8],
    out: &mut Vec<TokLine>,
    depth: u32,
    log: &mut Vec<PgError>,
) {
    let mut lines = text.split(|&b| b == b'\n').peekable();
    let mut line_number = 1;
    while lines.peek().is_some() {
        // the next line, with backslash continuations
        let (mut buf, mut last_bs, mut continuations) = (Vec::new(), 0, 0);
        for l in lines.by_ref() {
            buf.extend_from_slice(l);
            while matches!(buf.last(), Some(b'\r' | b'\n')) {
                buf.pop();
            }
            if buf.len() > last_bs && buf.last() == Some(&b'\\') {
                buf.pop();
                last_bs = buf.len();
                continuations += 1;
                continue;
            }
            break;
        }
        let mut fields = Vec::new();
        let mut err = None;
        let mut pos = 0;
        while pos < buf.len() && err.is_none() {
            let mut tokens = Vec::new();
            while let Some((t, iq, comma)) = next_token(&buf, &mut pos) {
                if !iq && t.len() > 1 && t.starts_with('@') {
                    expand_file(&mut tokens, file, &t[1..], depth + 1, &mut err, log);
                } else {
                    tokens.push(Token::new(t, iq));
                }
                if !comma || err.is_some() {
                    break;
                }
            }
            if !tokens.is_empty() {
                fields.push(tokens);
            }
        }
        let this_line = line_number;
        line_number += continuations + 1;
        if fields.is_empty() && err.is_none() {
            continue;
        }
        if err.is_none() && fields.len() == 2 {
            let (first, second) = (fields[0][0].s.clone(), fields[1][0].s.clone());
            match first.as_str() {
                "include" | "include_if_exists" => {
                    let missing_ok = first == "include_if_exists";
                    include_file(file, &second, out, depth + 1, missing_ok, &mut err, log);
                    if err.is_none() {
                        continue;
                    }
                }
                "include_dir" => match conf_files_in_dir(&second, file, log) {
                    Err(e) => err = Some(e),
                    Ok(files) => {
                        let mut errs = Vec::new();
                        for f in files {
                            let mut e = None;
                            include_file(file, &f, out, depth + 1, false, &mut e, log);
                            errs.extend(e);
                        }
                        if errs.is_empty() {
                            continue;
                        }
                        err = Some(errs.join("\n"));
                    }
                },
                _ => {}
            }
        }
        out.push(TokLine {
            fields,
            file: file.to_string(),
            line: this_line,
            raw: String::from_utf8_lossy(&buf).into_owned(),
            err,
        });
    }
}

/// Reads and tokenizes a top-level authentication file.
fn tokenize_top(path: &str, log: &mut Vec<PgError>) -> Result<Vec<TokLine>, std::io::Error> {
    let text = std::fs::read(path)?;
    let mut out = Vec::new();
    tokenize(path, &text, &mut out, 0, log);
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConnType {
    Local,
    Host,
    HostSsl,
    HostNoSsl,
    HostGss,
    HostNoGss,
}

impl ConnType {
    pub fn name(self) -> &'static str {
        match self {
            ConnType::Local => "local",
            ConnType::Host => "host",
            ConnType::HostSsl => "hostssl",
            ConnType::HostNoSsl => "hostnossl",
            ConnType::HostGss => "hostgssenc",
            ConnType::HostNoGss => "hostnogssenc",
        }
    }
}

/// `UserAuth` (only the methods this build parses).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Reject,
    ImplicitReject,
    Trust,
    Ident,
    Password,
    Md5,
    Scram,
    Peer,
    OAuth,
    Cert,
    Ldap,
}

impl Method {
    /// `hba_authname`.
    pub fn name(self) -> &'static str {
        match self {
            Method::Reject => "reject",
            Method::ImplicitReject => "implicit reject",
            Method::Trust => "trust",
            Method::Ident => "ident",
            Method::Password => "password",
            Method::Md5 => "md5",
            Method::Scram => "scram-sha-256",
            Method::Peer => "peer",
            Method::OAuth => "oauth",
            Method::Cert => "cert",
            Method::Ldap => "ldap",
        }
    }
}

/// The address field (`ip_cmp_method` with its address).
#[derive(Clone, Debug)]
pub enum Addr {
    /// local lines
    None,
    All,
    SameHost,
    SameNet,
    Mask(IpAddr, IpAddr),
    Hostname(String),
}

/// A parsed pg_hba.conf line (`HbaLine`).
#[derive(Clone)]
pub struct HbaLine {
    pub file: String,
    pub line: i32,
    pub raw: String,
    pub conntype: ConnType,
    pub databases: Vec<Token>,
    pub roles: Vec<Token>,
    pub addr: Addr,
    pub method: Method,
    pub usermap: Option<String>,
    /// `clientcert`: Some(true) verify-full, Some(false) verify-ca.
    pub clientcert: Option<bool>,
    /// `clientname=DN` (else the certificate's CN is compared).
    pub clientname_dn: bool,
    /// oauth: `issuer`, `scope`, `validator` (filled in from
    /// oauth_validator_libraries when that names one library).
    pub oauth_issuer: Option<String>,
    pub oauth_scope: Option<String>,
    pub oauth_validator: Option<String>,
    /// oauth: `validator.NAME=value` options, without the prefix.
    pub oauth_opts: Vec<(String, String)>,
    /// oauth: `delegate_ident_mapping=1`.
    pub oauth_skip_usermap: bool,
    pub ldap: LdapOpts,
}

/// The `ldap*` options of an `ldap` line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LdapOpts {
    /// Space-separated host names.
    pub server: Option<String>,
    /// 0: the scheme's default.
    pub port: i32,
    pub scheme: Option<String>,
    /// StartTLS.
    pub tls: bool,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
    pub basedn: Option<String>,
    pub binddn: Option<String>,
    pub bindpasswd: Option<String>,
    pub searchattribute: Option<String>,
    pub searchfilter: Option<String>,
    /// LDAP_SCOPE_BASE 0, ONELEVEL 1, SUBTREE 2, SUBORDINATE 3. Every
    /// option sets SUBTREE first (as upstream), so only a last ldapurl
    /// gives another scope.
    pub scope: i32,
}

/// The parts of an LDAP URL (OpenLDAP's `LDAPURLDesc`).
#[derive(Debug, PartialEq, Default)]
pub struct LdapUrl {
    pub scheme: String,
    pub host: Option<String>,
    pub port: i32,
    pub dn: Option<String>,
    pub attrs: Vec<String>,
    pub scope: i32,
    pub filter: Option<String>,
}

/// `%XX` decoding (`ldap_pvt_hex_unescape`).
fn hex_unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
            match (h(b.get(i + 1)), h(b.get(i + 2))) {
                (Some(x), Some(y)) => {
                    out.push((x * 16 + y) as u8);
                    i += 3;
                }
                // OpenLDAP stops at a truncated escape
                _ => break,
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `ldap_url_parse` (OpenLDAP, LDAP_PVT_URL_PARSE_HISTORIC: an empty host
/// is none, the scheme's default port, base scope by default). The error
/// is OpenLDAP's `LDAP_URL_ERR_*` code as `ldap_err2string` shows it.
// matches OpenLDAP libraries/libldap/url.c ldap_url_parse_ext
pub fn parse_ldap_url(url: &str) -> Result<LdapUrl, &'static str> {
    // LDAP_URL_ERR_BADSCHEME 3, BADENCLOSURE 4, BADURL 5, BADSCOPE 8,
    // BADFILTER 9, BADEXTS 10
    const BADSCHEME: &str = "Time limit exceeded";
    const BADENCLOSURE: &str = "Size limit exceeded";
    const BADURL: &str = "Compare False";
    const BADSCOPE: &str = "Strong(er) authentication required";
    const BADFILTER: &str = "Partial results and referral received";
    const BADEXTS: &str = "Referral";
    let mut u = url.trim_start_matches([' ', '\t']);
    let enclosed = u.starts_with('<');
    if enclosed {
        u = &u[1..];
    }
    if u.len() >= 4 && u.is_char_boundary(4) && u[..4].eq_ignore_ascii_case("URL:") {
        u = &u[4..];
    }
    let mut scheme = None;
    for s in ["ldap", "ldaps", "ldapi", "cldap"] {
        let n = s.len();
        if u.len() >= n + 3
            && u.is_char_boundary(n + 3)
            && u[..n].eq_ignore_ascii_case(s)
            && &u[n..n + 3] == "://"
        {
            scheme = Some(u[..n].to_ascii_lowercase());
            u = &u[n + 3..];
            break;
        }
    }
    let Some(scheme) = scheme else {
        return Err(BADSCHEME);
    };
    if enclosed {
        u = u.strip_suffix('>').ok_or(BADENCLOSURE)?;
    }
    let mut out = LdapUrl {
        scheme,
        ..Default::default()
    };
    let (hostport, rest) = match u.find('/') {
        Some(i) => (&u[..i], Some(&u[i + 1..])),
        // a '?' also ends the host part
        None => (u.split('?').next().unwrap_or(""), None),
    };
    let (host, port) = if let Some(h) = hostport.strip_prefix('[') {
        let (h, after) = h.split_once(']').ok_or(BADURL)?;
        match after {
            "" => (h, None),
            a => (h, Some(a.strip_prefix(':').ok_or(BADURL)?)),
        }
    } else {
        match hostport.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        }
    };
    if let Some(p) = port {
        // strtol, no range check (the reference build's libldap 2.4)
        let p = hex_unescape(p);
        let n: i64 = p
            .trim_start_matches(|c: char| c.is_ascii_whitespace())
            .parse()
            .map_err(|_| BADURL)?;
        out.port = n.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    }
    if out.port == 0 {
        out.port = if out.scheme == "ldaps" { 636 } else { 389 };
    }
    let host = hex_unescape(host);
    out.host = (!host.is_empty()).then_some(host);
    let Some(rest) = rest else {
        return Ok(out);
    };
    let mut parts = rest.splitn(5, '?');
    out.dn = Some(hex_unescape(parts.next().unwrap_or("")));
    if let Some(a) = parts.next().filter(|a| !a.is_empty()) {
        out.attrs = hex_unescape(a)
            .split(',')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }
    if let Some(sc) = parts.next().filter(|s| !s.is_empty()) {
        out.scope = match hex_unescape(sc).to_ascii_lowercase().as_str() {
            "base" => 0,
            "one" | "onelevel" => 1,
            "sub" | "subtree" => 2,
            "subord" | "subordinate" | "children" => 3,
            _ => return Err(BADSCOPE),
        };
    }
    if let Some(f) = parts.next().filter(|s| !s.is_empty()) {
        let f = hex_unescape(f);
        if f.is_empty() {
            return Err(BADFILTER);
        }
        out.filter = Some(f);
    }
    if let Some(e) = parts.next() {
        if e.contains('?') {
            return Err(BADURL);
        }
        if e.split(',').all(str::is_empty) {
            return Err(BADEXTS);
        }
    }
    Ok(out)
}

/// C `atoi`.
fn atoi(s: &str) -> i32 {
    let t = s.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c']);
    let (neg, t) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let n = t
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0i64, |a, d| (a * 10 + (d - b'0') as i64).min(1 << 40));
    (if neg { -n } else { n }) as i32
}

/// A parsed pg_ident.conf line (`IdentLine`).
#[derive(Clone)]
pub struct IdentLine {
    pub line: i32,
    pub usermap: String,
    pub system_user: Token,
    pub pg_user: Token,
}

/// `regcomp_auth_token`: compiles a `/regex` token.
fn regcomp(tok: &mut Token, file: &str, line: i32, log: &mut Vec<PgError>) -> Result<(), String> {
    let Some(pat) = tok.s.strip_prefix('/') else {
        return Ok(());
    };
    let chars: Vec<u32> = pat.chars().map(|c| c as u32).collect();
    match regex::Regex::new(&chars, regex::REG_ADVANCED) {
        Ok(r) => {
            tok.re = Some(Arc::new(r));
            Ok(())
        }
        Err(e) => Err(conf_err(
            log,
            file,
            line,
            log_err(
                sqlstate::INVALID_REGULAR_EXPRESSION,
                "invalid regular expression \"%s\": %s",
                args![pat, e.message()],
            ),
        )),
    }
}

/// `gai_strerror(EAI_NONAME)`.
#[cfg(target_os = "macos")]
const EAI_NONAME_TEXT: &str = "nodename nor servname provided, or not known";
#[cfg(not(target_os = "macos"))]
const EAI_NONAME_TEXT: &str = "Name or service not known";

/// `pg_sockaddr_cidr_mask`.
fn cidr_mask(bits: &str, v6: bool) -> Option<IpAddr> {
    let n: u32 = bits
        .parse()
        .ok()
        .filter(|_| bits.bytes().all(|b| b.is_ascii_digit()))?;
    if v6 {
        (n <= 128).then(|| IpAddr::from(u128::MAX.checked_shl(128 - n).unwrap_or(0).to_be_bytes()))
    } else {
        (n <= 32).then(|| IpAddr::from(u32::MAX.checked_shl(32 - n).unwrap_or(0).to_be_bytes()))
    }
}

/// Options valid only for methods this build doesn't have, with the
/// methods `INVALID_AUTH_OPTION` names.
const OTHER_OPTIONS: &[(&str, &str)] = &[
    ("pamservice", "pam"),
    ("pam_use_hostname", "pam"),
    ("krb_realm", "gssapi and sspi"),
    ("include_realm", "gssapi and sspi"),
    ("compat_realm", "sspi"),
    ("upn_username", "sspi"),
];

const LDAP_OPTIONS: &[&str] = &[
    "ldapurl",
    "ldaptls",
    "ldapscheme",
    "ldapserver",
    "ldapport",
    "ldapbinddn",
    "ldapbindpasswd",
    "ldapsearchattribute",
    "ldapsearchfilter",
    "ldapbasedn",
    "ldapprefix",
    "ldapsuffix",
];

/// `valid_oauth_hba_option_name`.
pub fn valid_oauth_option_name(n: &str) -> bool {
    !n.is_empty()
        && n.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `check_oauth_validator`: the line's validator must be allowed by
/// oauth_validator_libraries (`libs`); with one library and no
/// `validator`, that one. The error, for the log and `err_msg`.
pub fn check_oauth_validator(h: &mut HbaLine, libs: &str) -> Result<(), PgError> {
    let cfe = |id: &'static str, a: Vec<Arg>| log_err(sqlstate::CONFIG_FILE_ERROR, id, a);
    let list_err = || {
        cfe(
            "invalid list syntax in parameter \"%s\"",
            args!["oauth_validator_libraries"],
        )
    };
    let Some(list) = guc::split_guc_list(libs, b',') else {
        return Err(list_err());
    };
    if list.is_empty() {
        return Err(cfe(
            "parameter \"%s\" must be set for authentication method \"%s\"",
            args!["oauth_validator_libraries", "oauth"],
        ));
    }
    if list.iter().any(|l| l.is_empty()) {
        return Err(list_err());
    }
    match &h.oauth_validator {
        None if list.len() == 1 => {
            h.oauth_validator = Some(list[0].clone());
            Ok(())
        }
        None => Err(cfe(
            "authentication method \"oauth\" requires option \"validator\" to be set when \"%s\" contains multiple options",
            args!["oauth_validator_libraries"],
        )),
        Some(v) if list.contains(v) => Ok(()),
        Some(v) => Err(log_err(
            sqlstate::INVALID_PARAMETER_VALUE,
            "validator \"%s\" is not permitted by \"%s\"",
            args![v.as_str(), "oauth_validator_libraries"],
        )),
    }
}

/// `parse_hba_auth_opt`.
fn parse_opt(name: &str, val: &str, h: &mut HbaLine, log: &mut Vec<PgError>) -> Result<(), String> {
    let (file, line) = (h.file.clone(), h.line);
    // upstream resets it for every option (LDAP_SCOPE_SUBTREE)
    h.ldap.scope = 2;
    let mut fail = |e: PgError| conf_err(log, &file, line, e);
    let invalid = |opt: &str, methods: &str| {
        log_err(
            sqlstate::CONFIG_FILE_ERROR,
            "authentication option \"%s\" is only valid for authentication methods %s",
            args![opt, methods],
        )
    };
    match name {
        "map" => {
            if !matches!(
                h.method,
                Method::Ident | Method::Peer | Method::OAuth | Method::Cert
            ) {
                return Err(fail(invalid(
                    "map",
                    "ident, peer, gssapi, sspi, cert, and oauth",
                )));
            }
            h.usermap = Some(val.to_string());
        }
        "issuer" | "scope" | "validator" | "delegate_ident_mapping" => {
            if h.method != Method::OAuth {
                return Err(fail(invalid(name, "oauth")));
            }
            let v = Some(val.to_string());
            match name {
                "issuer" => h.oauth_issuer = v,
                "scope" => h.oauth_scope = v,
                "validator" => h.oauth_validator = v,
                _ => h.oauth_skip_usermap = val == "1",
            }
        }
        _ if name.starts_with("validator.") => {
            if h.method != Method::OAuth {
                return Err(fail(invalid(name, "oauth")));
            }
            let key = &name["validator.".len()..];
            if !valid_oauth_option_name(key) {
                // logged; upstream sets no err_msg here (the view shows none)
                fail(log_err(
                    sqlstate::CONFIG_FILE_ERROR,
                    "invalid OAuth validator option name: \"%s\"",
                    args![name],
                ));
                return Err(String::new());
            }
            h.oauth_opts.push((key.to_string(), val.to_string()));
        }
        _ if LDAP_OPTIONS.contains(&name) => {
            if h.method != Method::Ldap {
                return Err(fail(invalid(name, "ldap")));
            }
            let l = &mut h.ldap;
            let v = Some(val.to_string());
            match name {
                "ldapurl" => {
                    // logged without errcontext, as upstream
                    let mut no_ctx = |e: PgError| {
                        let s = e.message.render();
                        log.push(e);
                        s
                    };
                    let u = match parse_ldap_url(val) {
                        Ok(u) => u,
                        Err(why) => {
                            return Err(no_ctx(log_err(
                                sqlstate::CONFIG_FILE_ERROR,
                                "could not parse LDAP URL \"%s\": %s",
                                args![val, why],
                            )));
                        }
                    };
                    if u.scheme != "ldap" && u.scheme != "ldaps" {
                        return Err(no_ctx(log_err(
                            sqlstate::CONFIG_FILE_ERROR,
                            "unsupported LDAP URL scheme: %s",
                            args![u.scheme.as_str()],
                        )));
                    }
                    l.scheme = Some(u.scheme);
                    if u.host.is_some() {
                        l.server = u.host;
                    }
                    l.port = u.port;
                    if u.dn.is_some() {
                        l.basedn = u.dn;
                    }
                    if let Some(a) = u.attrs.into_iter().next() {
                        l.searchattribute = Some(a);
                    }
                    l.scope = u.scope;
                    if u.filter.is_some() {
                        l.searchfilter = u.filter;
                    }
                }
                "ldaptls" => l.tls = val == "1",
                "ldapscheme" => {
                    if val != "ldap" && val != "ldaps" {
                        // logged, but the line stays valid (as upstream)
                        fail(log_err(
                            sqlstate::CONFIG_FILE_ERROR,
                            "invalid ldapscheme value: \"%s\"",
                            args![val],
                        ));
                    }
                    l.scheme = v;
                }
                "ldapserver" => l.server = v,
                "ldapport" => {
                    l.port = atoi(val);
                    if l.port == 0 {
                        return Err(fail(log_err(
                            sqlstate::CONFIG_FILE_ERROR,
                            "invalid LDAP port number: \"%s\"",
                            args![val],
                        )));
                    }
                }
                "ldapbinddn" => l.binddn = v,
                "ldapbindpasswd" => l.bindpasswd = v,
                "ldapsearchattribute" => l.searchattribute = v,
                "ldapsearchfilter" => l.searchfilter = v,
                "ldapbasedn" => l.basedn = v,
                "ldapprefix" => l.prefix = v,
                _ => l.suffix = v,
            }
        }
        "clientcert" | "clientname" => {
            if h.conntype != ConnType::HostSsl {
                return Err(fail(if name == "clientcert" {
                    log_err(
                        sqlstate::CONFIG_FILE_ERROR,
                        "clientcert can only be configured for \"hostssl\" rows",
                        args![],
                    )
                } else {
                    log_err(
                        sqlstate::CONFIG_FILE_ERROR,
                        "clientname can only be configured for \"hostssl\" rows",
                        args![],
                    )
                }));
            }
            match (name, val) {
                ("clientcert", "verify-full") => h.clientcert = Some(true),
                ("clientcert", "verify-ca") if h.method == Method::Cert => {
                    fail(log_err(
                        sqlstate::CONFIG_FILE_ERROR,
                        "clientcert only accepts \"verify-full\" when using \"cert\" authentication",
                        args![],
                    ));
                    return Err(
                        "clientcert can only be set to \"verify-full\" when using \"cert\" authentication"
                            .into(),
                    );
                }
                ("clientcert", "verify-ca") => h.clientcert = Some(false),
                ("clientname", "CN" | "DN") => h.clientname_dn = val == "DN",
                ("clientcert", _) => {
                    fail(log_err(
                        sqlstate::CONFIG_FILE_ERROR,
                        "invalid value for clientcert: \"%s\"",
                        args![val],
                    ));
                    return Err(String::new());
                }
                _ => {
                    fail(log_err(
                        sqlstate::CONFIG_FILE_ERROR,
                        "invalid value for clientname: \"%s\"",
                        args![val],
                    ));
                    return Err(String::new());
                }
            }
        }
        _ => {
            let other = OTHER_OPTIONS.iter().find(|(n, _)| *n == name);
            return Err(fail(match other {
                Some((_, methods)) => invalid(name, methods),
                None => log_err(
                    sqlstate::CONFIG_FILE_ERROR,
                    "unrecognized authentication option name: \"%s\"",
                    args![name],
                ),
            }));
        }
    }
    Ok(())
}

/// `parse_hba_line`. On an error, `tl.err` is set (and logged); a line can
/// come back parsed with `tl.err` set (a `hostssl` line that can't match).
/// `ssl`: the `ssl` setting (`EnableSSL`).
/// `oauth_libs`: the `oauth_validator_libraries` setting.
pub fn parse_hba_line(
    tl: &mut TokLine,
    ssl: bool,
    oauth_libs: &str,
    log: &mut Vec<PgError>,
) -> Option<HbaLine> {
    let r = parse_hba_line_inner(tl, ssl, oauth_libs, log);
    match r {
        Ok(h) => h,
        Err(e) => {
            tl.err = Some(e);
            None
        }
    }
}

fn parse_hba_line_inner(
    tl: &mut TokLine,
    ssl: bool,
    oauth_libs: &str,
    log: &mut Vec<PgError>,
) -> Result<Option<HbaLine>, String> {
    let (file, line) = (tl.file.clone(), tl.line);
    let mut fail = |e: PgError| conf_err(log, &file, line, e);
    let cfe = |id: &'static str, a: Vec<Arg>| log_err(sqlstate::CONFIG_FILE_ERROR, id, a);
    let mut fields = tl.fields.iter();
    let tokens = fields.next().expect("non-empty line");
    if tokens.len() > 1 {
        return Err(fail(
            cfe("multiple values specified for connection type", args![])
                .hint("Specify exactly one connection type per line.", args![]),
        ));
    }
    let t = &tokens[0].s;
    let conntype = match t.as_str() {
        "local" => ConnType::Local,
        "host" => ConnType::Host,
        "hostssl" => ConnType::HostSsl,
        "hostnossl" => ConnType::HostNoSsl,
        "hostgssenc" => ConnType::HostGss,
        "hostnogssenc" => ConnType::HostNoGss,
        _ => {
            return Err(fail(cfe(
                "invalid connection type \"%s\"",
                args![t.as_str()],
            )));
        }
    };
    // no GSSAPI in this build
    let mut line_err = match conntype {
        ConnType::HostSsl if !ssl => Some(fail(
            cfe(
                "hostssl record cannot match because SSL is disabled",
                args![],
            )
            .hint("Set \"ssl = on\" in postgresql.conf.", args![]),
        )),
        ConnType::HostGss => Some(fail(cfe(
            "hostgssenc record cannot match because GSSAPI is not supported by this build",
            args![],
        ))),
        _ => None,
    };
    let Some(dbs) = fields.next() else {
        return Err(fail(cfe(
            "end-of-line before database specification",
            args![],
        )));
    };
    let mut databases = dbs.clone();
    for t in &mut databases {
        regcomp(t, &tl.file, tl.line, log)?;
    }
    let Some(roles) = fields.next() else {
        return Err(conf_err(
            log,
            &tl.file,
            tl.line,
            cfe("end-of-line before role specification", args![]),
        ));
    };
    let mut roles = roles.clone();
    for t in &mut roles {
        regcomp(t, &tl.file, tl.line, log)?;
    }
    let mut fail = |e: PgError| conf_err(log, &file, line, e);
    let mut addr = Addr::None;
    if conntype != ConnType::Local {
        let Some(tokens) = fields.next() else {
            return Err(fail(cfe(
                "end-of-line before IP address specification",
                args![],
            )));
        };
        if tokens.len() > 1 {
            return Err(fail(
                cfe("multiple values specified for host address", args![])
                    .hint("Specify one address range per line.", args![]),
            ));
        }
        let tok = &tokens[0];
        addr = if tok.keyword("all") {
            Addr::All
        } else if tok.keyword("samehost") {
            Addr::SameHost
        } else if tok.keyword("samenet") {
            Addr::SameNet
        } else {
            let (ip, cidr) = match tok.s.split_once('/') {
                Some((a, b)) => (a, Some(b)),
                None => (tok.s.as_str(), None),
            };
            match (ip.parse::<IpAddr>(), cidr) {
                (Err(_), Some(_)) => {
                    return Err(fail(cfe(
                        "specifying both host name and CIDR mask is invalid: \"%s\"",
                        args![tok.s.as_str()],
                    )));
                }
                (Err(_), None) => Addr::Hostname(ip.to_string()),
                (Ok(a), Some(bits)) => match cidr_mask(bits, a.is_ipv6()) {
                    Some(m) => Addr::Mask(a, m),
                    None => {
                        return Err(fail(cfe(
                            "invalid CIDR mask in address \"%s\"",
                            args![tok.s.as_str()],
                        )));
                    }
                },
                (Ok(a), None) => {
                    let Some(tokens) = fields.next() else {
                        return Err(fail(
                            cfe("end-of-line before netmask specification", args![]).hint(
                                "Specify an address range in CIDR notation, or provide a separate netmask.",
                                args![],
                            ),
                        ));
                    };
                    if tokens.len() > 1 {
                        return Err(fail(cfe("multiple values specified for netmask", args![])));
                    }
                    let Ok(m) = tokens[0].s.parse::<IpAddr>() else {
                        return Err(fail(cfe(
                            "invalid IP mask \"%s\": %s",
                            args![tokens[0].s.as_str(), EAI_NONAME_TEXT],
                        )));
                    };
                    if m.is_ipv6() != a.is_ipv6() {
                        return Err(fail(cfe("IP address and mask do not match", args![])));
                    }
                    Addr::Mask(a, m)
                }
            }
        };
    }
    let Some(tokens) = fields.next() else {
        return Err(fail(cfe(
            "end-of-line before authentication method",
            args![],
        )));
    };
    if tokens.len() > 1 {
        return Err(fail(
            cfe("multiple values specified for authentication type", args![])
                .hint("Specify exactly one authentication type per line.", args![]),
        ));
    }
    let m = tokens[0].s.as_str();
    let mut method = match m {
        "trust" => Method::Trust,
        "ident" => Method::Ident,
        "peer" => Method::Peer,
        "password" => Method::Password,
        "reject" => Method::Reject,
        "md5" => Method::Md5,
        "scram-sha-256" => Method::Scram,
        "oauth" => Method::OAuth,
        "cert" => Method::Cert,
        "ldap" => Method::Ldap,
        "gss" | "sspi" | "pam" | "bsd" => {
            return Err(fail(cfe(
                "invalid authentication method \"%s\": not supported by this build",
                args![m],
            )));
        }
        _ => return Err(fail(cfe("invalid authentication method \"%s\"", args![m]))),
    };
    if conntype == ConnType::Local && method == Method::Ident {
        method = Method::Peer;
    }
    if conntype != ConnType::Local && method == Method::Peer {
        return Err(fail(cfe(
            "peer authentication is only supported on local sockets",
            args![],
        )));
    }
    if conntype != ConnType::HostSsl && method == Method::Cert {
        return Err(fail(cfe(
            "cert authentication is only supported on hostssl connections",
            args![],
        )));
    }
    let mut h = HbaLine {
        file: tl.file.clone(),
        line: tl.line,
        raw: tl.raw.clone(),
        conntype,
        databases,
        roles,
        addr,
        method,
        usermap: None,
        clientcert: None,
        clientname_dn: false,
        oauth_issuer: None,
        oauth_scope: None,
        oauth_validator: None,
        oauth_opts: Vec::new(),
        oauth_skip_usermap: false,
        ldap: LdapOpts::default(),
    };
    for tokens in fields {
        for t in tokens {
            let Some((name, val)) = t.s.split_once('=') else {
                return Err(conf_err(
                    log,
                    &file,
                    line,
                    cfe(
                        "authentication option not in name=value format: %s",
                        args![t.s.as_str()],
                    ),
                ));
            };
            parse_opt(name, val, &mut h, log)?;
        }
    }
    // cert implies clientcert=verify-full
    if method == Method::Cert {
        h.clientcert = Some(true);
    }
    if method == Method::Ldap {
        // ldapserver isn't mandatory: DNS SRV records (HAVE_LDAP_INITIALIZE)
        let l = &h.ldap;
        let e = if l.prefix.is_some() || l.suffix.is_some() {
            (l.basedn.is_some()
                || l.binddn.is_some()
                || l.bindpasswd.is_some()
                || l.searchattribute.is_some()
                || l.searchfilter.is_some())
            .then(|| {
                cfe(
                    "cannot mix options for simple bind and search+bind modes",
                    args![],
                )
            })
        } else if l.basedn.is_none() {
            Some(cfe(
                "authentication method \"ldap\" requires argument \"ldapbasedn\", \"ldapprefix\", or \"ldapsuffix\" to be set",
                args![],
            ))
        } else {
            None
        };
        let e = e.or_else(|| {
            (l.searchattribute.is_some() && l.searchfilter.is_some()).then(|| {
                cfe(
                    "cannot use ldapsearchattribute together with ldapsearchfilter",
                    args![],
                )
            })
        });
        if let Some(e) = e {
            return Err(conf_err(log, &tl.file, tl.line, e));
        }
    }
    if method == Method::OAuth {
        let missing = |arg: &str| {
            cfe(
                "authentication method \"%s\" requires argument \"%s\" to be set",
                args!["oauth", arg],
            )
        };
        let e = if h.oauth_scope.is_none() {
            Some(missing("scope"))
        } else if h.oauth_issuer.is_none() {
            Some(missing("issuer"))
        } else if let Err(e) = check_oauth_validator(&mut h, oauth_libs) {
            Some(e)
        } else if h.oauth_skip_usermap && h.usermap.is_some() {
            Some(cfe(
                "%s cannot be used in combination with %s",
                args!["map", "delegate_ident_mapping"],
            ))
        } else {
            None
        };
        if let Some(e) = e {
            return Err(conf_err(log, &tl.file, tl.line, e));
        }
    }
    if let Some(e) = line_err.take() {
        tl.err = Some(e);
    }
    Ok(Some(h))
}

/// `parse_ident_line`.
pub fn parse_ident_line(tl: &mut TokLine, log: &mut Vec<PgError>) -> Option<IdentLine> {
    let (file, line) = (tl.file.clone(), tl.line);
    let cfe = |id: &'static str| log_err(sqlstate::CONFIG_FILE_ERROR, id, args![]);
    let mut fields = tl.fields.iter();
    let mut take = |log: &mut Vec<PgError>| -> Result<Token, String> {
        let Some(tokens) = fields.next() else {
            return Err(conf_err(
                log,
                &file,
                line,
                cfe("missing entry at end of line"),
            ));
        };
        if tokens.len() > 1 {
            return Err(conf_err(
                log,
                &file,
                line,
                cfe("multiple values in ident field"),
            ));
        }
        Ok(tokens[0].clone())
    };
    let r = (|| {
        let map = take(log)?;
        let mut sys = take(log)?;
        let mut pg = take(log)?;
        regcomp(&mut sys, &file, line, log)?;
        regcomp(&mut pg, &file, line, log)?;
        Ok(IdentLine {
            line,
            usermap: map.s,
            system_user: sys,
            pg_user: pg,
        })
    })();
    r.map_err(|e| tl.err = Some(e)).ok()
}

fn open_top_failed(path: &str, e: &std::io::Error) -> PgError {
    log_err(
        sqlstate::UNDEFINED_FILE,
        "could not open file \"%s\": %m",
        args![path, strerror(e)],
    )
}

/// `load_hba`: `None` if the file has errors (logged) or no entries.
pub fn load_hba(
    path: &str,
    ssl: bool,
    oauth_libs: &str,
    log: &mut Vec<PgError>,
) -> Option<Vec<HbaLine>> {
    let lines = match tokenize_top(path, log) {
        Ok(l) => l,
        Err(e) => {
            log.push(open_top_failed(path, &e));
            return None;
        }
    };
    let mut ok = true;
    let mut out = Vec::new();
    for mut tl in lines {
        if tl.err.is_some() {
            ok = false;
            continue;
        }
        match parse_hba_line(&mut tl, ssl, oauth_libs, log) {
            Some(h) => out.push(h),
            None => ok = false,
        }
    }
    if ok && out.is_empty() {
        log.push(log_err(
            sqlstate::CONFIG_FILE_ERROR,
            "configuration file \"%s\" contains no entries",
            args![path],
        ));
        return None;
    }
    ok.then_some(out)
}

/// `load_ident`.
pub fn load_ident(path: &str, log: &mut Vec<PgError>) -> Option<Vec<IdentLine>> {
    let lines = match tokenize_top(path, log) {
        Ok(l) => l,
        Err(e) => {
            log.push(open_top_failed(path, &e));
            return None;
        }
    };
    let mut ok = true;
    let mut out = Vec::new();
    for mut tl in lines {
        if tl.err.is_some() {
            ok = false;
            continue;
        }
        match parse_ident_line(&mut tl, log) {
            Some(l) => out.push(l),
            None => ok = false,
        }
    }
    ok.then_some(out)
}

/// `check_role`. `is_member(role)`: is the connecting role a member
/// (not via superuser) of `role`?
fn check_role(role: &str, tokens: &[Token], ci: bool, is_member: &dyn Fn(&str) -> bool) -> bool {
    tokens.iter().any(|t| {
        if t.member_check() {
            is_member(&t.s[1..])
        } else if t.keyword("all") {
            true
        } else if t.re.is_some() {
            t.regexec(role).is_some()
        } else if ci {
            t.s.eq_ignore_ascii_case(role)
        } else {
            t.s == role
        }
    })
}

/// `check_db`. A physical replication connection has no database (`db`
/// empty, as stock clears `port->database_name`): only `replication`
/// matches it.
fn check_db(db: &str, role: &str, tokens: &[Token], is_member: &dyn Fn(&str) -> bool) -> bool {
    if db.is_empty() {
        return tokens.iter().any(|t| t.keyword("replication"));
    }
    tokens.iter().any(|t| {
        if t.keyword("all") {
            true
        } else if t.keyword("sameuser") {
            db == role
        } else if t.keyword("samegroup") || t.keyword("samerole") {
            is_member(db)
        } else if t.keyword("replication") {
            false
        } else if t.re.is_some() {
            t.regexec(db).is_some()
        } else {
            t.s == db
        }
    })
}

fn masked(a: IpAddr, m: IpAddr) -> Option<u128> {
    match (a, m) {
        (IpAddr::V4(a), IpAddr::V4(m)) => Some((u32::from(a) & u32::from(m)) as u128),
        (IpAddr::V6(a), IpAddr::V6(m)) => Some(u128::from(a) & u128::from(m)),
        _ => None,
    }
}

/// Is `a` one of this machine's addresses? (binding to it works)
fn is_local_addr(a: IpAddr) -> bool {
    std::net::UdpSocket::bind((a, 0)).is_ok()
}

/// `check_hba`: the first line matching a connection from `client`
/// (`None`: Unix socket) over TLS or not; `None` means an implicit reject.
pub fn check_hba<'a>(
    lines: &'a [HbaLine],
    client: Option<IpAddr>,
    ssl_in_use: bool,
    db: &str,
    user: &str,
    is_member: &dyn Fn(&str) -> bool,
) -> Option<&'a HbaLine> {
    lines.iter().find(|h| {
        let addr_ok = match (h.conntype, client) {
            (ConnType::Local, c) => c.is_none(),
            (_, None) => false,
            (ConnType::HostSsl, _) if !ssl_in_use => false,
            (ConnType::HostNoSsl, _) if ssl_in_use => false,
            // no GSS encryption
            (ConnType::HostGss, _) => false,
            (_, Some(ip)) => match &h.addr {
                Addr::All => true,
                Addr::SameHost => is_local_addr(ip),
                Addr::Mask(a, m) => masked(ip, *m).is_some() && masked(ip, *m) == masked(*a, *m),
                Addr::SameNet | Addr::Hostname(_) | Addr::None => false,
            },
        };
        addr_ok
            && check_db(db, user, &h.databases, is_member)
            && check_role(user, &h.roles, false, is_member)
    })
}

/// `check_usermap`: may `system_user` log in as `pg_user` under map
/// `usermap`? Failures are logged.
pub fn check_usermap(
    lines: &[IdentLine],
    usermap: Option<&str>,
    pg_user: &str,
    system_user: &str,
    ci: bool,
    is_member: &dyn Fn(&str) -> bool,
    log: &mut Vec<PgError>,
) -> bool {
    let Some(map) = usermap.filter(|m| !m.is_empty()) else {
        let same = if ci {
            pg_user.eq_ignore_ascii_case(system_user)
        } else {
            pg_user == system_user
        };
        if !same {
            log.push(log_err(
                sqlstate::SUCCESSFUL_COMPLETION,
                "provided user name (%s) and authenticated user name (%s) do not match",
                args![pg_user, system_user],
            ));
        }
        return same;
    };
    for l in lines.iter().filter(|l| l.usermap == map) {
        if l.system_user.re.is_some() {
            let Some(m) = l.system_user.regexec(system_user) else {
                continue;
            };
            let pg = &l.pg_user;
            if !pg.member_check() && pg.re.is_none() && pg.s.contains("\\1") {
                if m[1].so < 0 {
                    log.push(log_err(
                        sqlstate::INVALID_REGULAR_EXPRESSION,
                        "regular expression \"%s\" has no subexpressions as requested by backreference in \"%s\"",
                        args![&l.system_user.s[1..], pg.s.as_str()],
                    ));
                    return false;
                }
                let chars: Vec<char> = system_user.chars().collect();
                let repl: String = chars[m[1].so as usize..m[1].eo as usize].iter().collect();
                let expanded = Token::new(pg.s.replace("\\1", &repl), true);
                if check_role(pg_user, &[expanded], ci, is_member) {
                    return true;
                }
            } else if check_role(pg_user, std::slice::from_ref(pg), ci, is_member) {
                return true;
            }
            continue;
        }
        let sys_ok = if ci {
            l.system_user.s.eq_ignore_ascii_case(system_user)
        } else {
            l.system_user.s == system_user
        };
        if sys_ok && check_role(pg_user, std::slice::from_ref(&l.pg_user), ci, is_member) {
            return true;
        }
    }
    log_no_match(log, map, pg_user, system_user);
    false
}

fn log_no_match(log: &mut Vec<PgError>, map: &str, pg_user: &str, system_user: &str) {
    log.push(log_err(
        sqlstate::SUCCESSFUL_COMPLETION,
        "no match in usermap \"%s\" for user \"%s\" authenticated as \"%s\"",
        args![map, pg_user, system_user],
    ));
}

impl HbaLine {
    /// The view's address and netmask columns.
    pub fn addr_columns(&self) -> (Option<String>, Option<String>) {
        match &self.addr {
            Addr::None => (None, None),
            Addr::All => (Some("all".into()), None),
            Addr::SameHost => (Some("samehost".into()), None),
            Addr::SameNet => (Some("samenet".into()), None),
            Addr::Hostname(h) => (Some(h.clone()), None),
            Addr::Mask(a, m) => (Some(a.to_string()), Some(m.to_string())),
        }
    }

    /// `get_hba_options`.
    pub fn options(&self) -> Vec<String> {
        let mut o = Vec::new();
        if let Some(m) = &self.usermap {
            o.push(format!("map={m}"));
        }
        if let Some(full) = self.clientcert {
            o.push(format!(
                "clientcert={}",
                if full { "verify-full" } else { "verify-ca" }
            ));
        }
        if self.method == Method::Ldap {
            let l = &self.ldap;
            let mut opt = |k: &str, v: Option<String>| {
                if let Some(v) = v {
                    o.push(format!("{k}={v}"));
                }
            };
            opt("ldapserver", l.server.clone());
            opt("ldapport", (l.port != 0).then(|| l.port.to_string()));
            opt("ldapscheme", l.scheme.clone());
            opt("ldaptls", l.tls.then(|| "true".into()));
            opt("ldapprefix", l.prefix.clone());
            opt("ldapsuffix", l.suffix.clone());
            opt("ldapbasedn", l.basedn.clone());
            opt("ldapbinddn", l.binddn.clone());
            opt("ldapbindpasswd", l.bindpasswd.clone());
            opt("ldapsearchattribute", l.searchattribute.clone());
            opt("ldapsearchfilter", l.searchfilter.clone());
            opt("ldapscope", (l.scope != 0).then(|| l.scope.to_string()));
        }
        if self.method == Method::OAuth {
            for (k, v) in [
                ("issuer", &self.oauth_issuer),
                ("scope", &self.oauth_scope),
                ("validator", &self.oauth_validator),
            ] {
                if let Some(v) = v {
                    o.push(format!("{k}={v}"));
                }
            }
            if self.oauth_skip_usermap {
                o.push("delegate_ident_mapping=true".into());
            }
        }
        o
    }
}

/// One row of `pg_hba_file_rules`: the rule number (None on an error),
/// file, line, the parsed line if any, and the error.
pub type HbaRow = (Option<i32>, String, i32, Option<HbaLine>, Option<String>);

/// `fill_hba_view`: every line of the hba file, freshly read.
pub fn hba_file_rules(path: &str, ssl: bool, oauth_libs: &str) -> Result<Vec<HbaRow>, PgError> {
    let mut log = Vec::new();
    let lines = tokenize_top(path, &mut log).map_err(|e| {
        let mut e = open_top_failed(path, &e);
        e.severity = Severity::Error;
        e
    })?;
    let mut rule = 0;
    Ok(lines
        .into_iter()
        .map(|mut tl| {
            let h = if tl.err.is_none() {
                parse_hba_line(&mut tl, ssl, oauth_libs, &mut log)
            } else {
                None
            };
            if tl.err.is_none() {
                rule += 1;
            }
            (
                tl.err.is_none().then_some(rule),
                tl.file,
                tl.line,
                h,
                tl.err,
            )
        })
        .collect())
}

/// One row of `pg_ident_file_mappings`.
pub type IdentRow = (Option<i32>, String, i32, Option<IdentLine>, Option<String>);

/// `fill_ident_view`.
pub fn ident_file_mappings(path: &str) -> Result<Vec<IdentRow>, PgError> {
    let mut log = Vec::new();
    let lines = tokenize_top(path, &mut log).map_err(|e| {
        let mut e = open_top_failed(path, &e);
        e.severity = Severity::Error;
        e
    })?;
    let mut n = 0;
    Ok(lines
        .into_iter()
        .map(|mut tl| {
            let l = if tl.err.is_none() {
                parse_ident_line(&mut tl, &mut log)
            } else {
                None
            };
            if tl.err.is_none() {
                n += 1;
            }
            (tl.err.is_none().then_some(n), tl.file, tl.line, l, tl.err)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<TokLine> {
        let mut out = Vec::new();
        tokenize(
            "/x/pg_hba.conf",
            text.as_bytes(),
            &mut out,
            0,
            &mut Vec::new(),
        );
        out
    }

    #[test]
    fn tokenizing() {
        let l =
            lines("# c\nlocal all \"a,b\",c\\\n trust # x\n\nhost \"\"\"q\" all 1.2.3.0/24 md5\n");
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].line, 2);
        let f: Vec<Vec<&str>> = l[0]
            .fields
            .iter()
            .map(|f| f.iter().map(|t| t.s.as_str()).collect())
            .collect();
        assert_eq!(
            f,
            vec![vec!["local"], vec!["all"], vec!["a,b", "c"], vec!["trust"]]
        );
        assert_eq!(l[1].line, 5);
        assert_eq!(l[1].fields[1][0].s, "\"q");
    }

    #[test]
    fn replication_keyword() {
        let mut log = Vec::new();
        let mut l = lines("local all all reject\nlocal replication all trust\n");
        let h: Vec<HbaLine> = l
            .iter_mut()
            .filter_map(|t| parse_hba_line(t, false, "", &mut log))
            .collect();
        let no = |_: &str| false;
        let m = |db| check_hba(&h, None, false, db, "u", &no).map(|x| x.method);
        assert_eq!(
            (m("replication"), m("")),
            (Some(Method::Reject), Some(Method::Trust))
        );
    }

    #[test]
    fn parsing_and_matching() {
        let mut log = Vec::new();
        let mut l = lines(
            "local all /^scr.*$ password\nhost all all 10.0.0.0 255.0.0.0 trust\nhost all +grp ::1/128 scram-sha-256\nlocal x y bogus\nhostssl all all all trust\n",
        );
        let h: Vec<HbaLine> = l
            .iter_mut()
            .filter_map(|t| parse_hba_line(t, false, "", &mut log))
            .collect();
        assert_eq!(h.len(), 4);
        assert_eq!(
            l[3].err.as_deref(),
            Some("invalid authentication method \"bogus\"")
        );
        assert_eq!(
            l[4].err.as_deref(),
            Some("hostssl record cannot match because SSL is disabled")
        );
        let no = |_: &str| false;
        let yes = |r: &str| r == "grp";
        assert!(
            check_hba(&h, None, false, "d", "scram_role", &no)
                .is_some_and(|x| x.method == Method::Password)
        );
        assert!(check_hba(&h, None, false, "d", "other", &no).is_none());
        let ip = |s: &str| Some(s.parse().unwrap());
        assert!(
            check_hba(&h, ip("10.1.2.3"), false, "d", "u", &no)
                .is_some_and(|x| x.method == Method::Trust)
        );
        assert!(check_hba(&h, ip("11.1.2.3"), false, "d", "u", &no).is_none());
        assert!(
            check_hba(&h, ip("::1"), false, "d", "u", &yes)
                .is_some_and(|x| x.method == Method::Scram)
        );
        assert_eq!(
            h[2].addr_columns().1.as_deref(),
            Some("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff")
        );
    }

    #[test]
    fn usermaps() {
        let mut log = Vec::new();
        let mut l = Vec::new();
        tokenize(
            "/x/i",
            b"m /^(.*)@ex$ \\1\nm bob alice\n",
            &mut l,
            0,
            &mut log,
        );
        let id: Vec<IdentLine> = l
            .iter_mut()
            .filter_map(|t| parse_ident_line(t, &mut log))
            .collect();
        let no = |_: &str| false;
        assert!(check_usermap(
            &id,
            Some("m"),
            "joe",
            "joe@ex",
            false,
            &no,
            &mut log
        ));
        assert!(check_usermap(
            &id,
            Some("m"),
            "alice",
            "bob",
            false,
            &no,
            &mut log
        ));
        assert!(!check_usermap(
            &id,
            Some("m"),
            "alice",
            "eve",
            false,
            &no,
            &mut log
        ));
        assert!(check_usermap(&id, None, "a", "a", false, &no, &mut log));
    }

    #[test]
    fn ldap_urls() {
        let u = parse_ldap_url("ldaps://h:1/dc=a%2Cb?uid,cn?one?(x=1)").unwrap();
        assert_eq!(
            (
                u.scheme.as_str(),
                u.host.as_deref(),
                u.port,
                u.dn.as_deref()
            ),
            ("ldaps", Some("h"), 1, Some("dc=a,b"))
        );
        assert_eq!(
            (u.attrs, u.scope, u.filter.as_deref()),
            (vec!["uid".into(), "cn".into()], 1, Some("(x=1)"))
        );
        let u = parse_ldap_url("ldap:///x").unwrap();
        assert_eq!((u.host, u.port, u.scope), (None, 389, 0));
        assert_eq!(
            parse_ldap_url("ldap://[::1]:7").unwrap().host.as_deref(),
            Some("::1")
        );
        for bad in [
            "",
            "x",
            "http://h",
            "ldap://h:",
            "ldap://h:x/",
            "ldap://[::1",
            "<ldap://h",
            "ldap://h/x??bad",
            "ldap://h/x????a?b",
        ] {
            assert!(parse_ldap_url(bad).is_err(), "{bad}");
        }
        // arbitrary input never panics
        for s in [
            "ldap://\u{e9}:\u{e9}/%",
            "%%%",
            "ldaps://[",
            "ldap://h/%zz?%?%?%?%",
            "URL:\u{1f600}",
        ] {
            let _ = parse_ldap_url(s);
        }
    }
}
