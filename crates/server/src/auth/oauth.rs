//! The OAUTHBEARER SASL mechanism (RFC 7628) and the validator module
//! calls: `src/backend/libpq/auth-oauth.c`.

use super::{Auth, Status, detail_text, fatal, sanitize_char};
use errors::{PgError, Severity, args, report, sqlstate};
use ext::hooks::{OAuthValidator, OAuthValidatorResult, OAuthValidatorState};
use std::io::{Read, Write};
use wire::Authentication;

const KVSEP: u8 = 0x01;
const PG_VERSION_NUM: i32 = 190000;

/// `errcontext`.
fn with_context(mut e: PgError, id: &'static str, a: Vec<errors::Arg>) -> PgError {
    e.context = Some(errors::Msg { id, args: a });
    e
}

fn malformed(detail: &'static str, a: Vec<errors::Arg>) -> Status {
    fatal(
        report!(
            Fatal,
            sqlstate::PROTOCOL_VIOLATION,
            "malformed OAUTHBEARER message"
        )
        .detail(detail, a),
    )
}

/// `ValidatorModuleState` plus what the module may ask of the server.
struct State<'a> {
    shared: &'a crate::Shared,
    hba: &'a query::hba::HbaLine,
    log: &'a crate::elog::Log,
    /// `ValidatorOptions`.
    options: Vec<String>,
    /// `ValidatorOptionsChecked`.
    checked: bool,
}

impl OAuthValidatorState for State<'_> {
    fn sversion(&self) -> i32 {
        PG_VERSION_NUM
    }

    fn register_hba_options(&mut self, names: &[&str]) {
        for n in names {
            if !query::hba::valid_oauth_option_name(n) {
                self.log.log(&with_context(
                    report!(
                        Warning,
                        sqlstate::WARNING,
                        "HBA option name \"%s\" is invalid and will be ignored",
                        *n
                    ),
                    "validator module \"%s\", in call to %s",
                    args![
                        self.hba.oauth_validator.as_deref().unwrap_or(""),
                        "RegisterOAuthHBAOptions"
                    ],
                ));
                continue;
            }
            self.options.push(n.to_string());
        }
    }

    fn hba_option(&self, name: &str) -> Option<String> {
        if !self.checked {
            return None;
        }
        let o = self.hba.oauth_opts.iter().rev();
        o.into_iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    fn issuer(&self) -> &str {
        self.hba.oauth_issuer.as_deref().unwrap_or("")
    }

    fn scope(&self) -> &str {
        self.hba.oauth_scope.as_deref().unwrap_or("")
    }

    fn guc(&self, name: &str) -> Option<String> {
        // a placeholder whose setting was removed is back at its default
        let g = self.shared.guc();
        (g.source(name)? != guc::Source::Default).then(|| g.get(name))?
    }

    fn log(&self, msg: &str) {
        self.log
            .log(&report!(Log, sqlstate::SUCCESSFUL_COMPLETION, "%s", msg));
    }
}

/// `validate_token_format`: the token of a `Bearer` auth value; the
/// complaint goes to the log only (COMMERROR).
fn token_format(header: &str) -> Result<&str, &'static str> {
    if header.len() < 7 || !header[..7].eq_ignore_ascii_case("Bearer ") {
        return Err("Client response indicated a non-Bearer authentication scheme.");
    }
    let token = header[7..].trim_start_matches(' ');
    if token.is_empty() {
        return Err("Bearer token is empty.");
    }
    let body = token.trim_end_matches('=');
    let ok = |b: u8| b.is_ascii_alphanumeric() || b"-._~+/".contains(&b);
    if !body.bytes().all(ok) {
        return Err("Bearer token is not in the correct format.");
    }
    Ok(token)
}

/// `parse_kvpairs_for_auth` (with `validate_kvpair`): the `auth` value,
/// and the rest after the terminating kvsep.
fn parse_kvpairs(mut p: &[u8]) -> Result<(Option<&[u8]>, &[u8]), Status> {
    let mut auth = None;
    while !p.is_empty() {
        let Some(end) = p.iter().position(|&b| b == KVSEP) else {
            return Err(malformed(
                "Message contains an unterminated key/value pair.",
                args![],
            ));
        };
        let (pair, rest) = (&p[..end], &p[end + 1..]);
        if pair.is_empty() {
            return Ok((auth, rest));
        }
        let Some(eq) = pair.iter().position(|&b| b == b'=') else {
            return Err(malformed(
                "Message contains a key without a value.",
                args![],
            ));
        };
        let (key, val) = (&pair[..eq], &pair[eq + 1..]);
        if key.is_empty() {
            return Err(malformed("Message contains an empty key name.", args![]));
        }
        if !key.iter().all(u8::is_ascii_alphabetic) {
            return Err(malformed("Message contains an invalid key name.", args![]));
        }
        if !val
            .iter()
            .all(|&b| (0x21..=0x7e).contains(&b) || b" \t\r\n".contains(&b))
        {
            return Err(malformed("Message contains an invalid value.", args![]));
        }
        if key == b"auth" {
            if auth.is_some() {
                return Err(malformed("Message contains multiple auth values.", args![]));
            }
            auth = Some(val);
        }
        p = rest;
    }
    Err(malformed(
        "Message did not contain a final terminator.",
        args![],
    ))
}

/// What the client's first message asked for.
enum Ask<'a> {
    /// An empty auth value: issuer discovery.
    Discovery,
    Token(&'a str),
}

/// The gs2 header and kvpairs of the client's initial response
/// (`oauth_exchange`, OAUTH_STATE_INIT).
fn parse_initial(input: &[u8]) -> Result<Ask<'_>, Status> {
    let at = |i: usize| input.get(i).copied();
    let p = match at(0) {
        Some(b'p') => {
            return Err(malformed(
                "The server does not support channel binding for OAuth, but the client message includes channel binding data.",
                args![],
            ));
        }
        Some(b'y' | b'n') => {
            if at(1) != Some(b',') {
                return Err(malformed(
                    "Comma expected, but found character \"%s\".",
                    args![sanitize_char(at(1))],
                ));
            }
            2
        }
        c => {
            return Err(malformed(
                "Unexpected channel-binding flag \"%s\".",
                args![sanitize_char(c)],
            ));
        }
    };
    if at(p) == Some(b'a') {
        return Err(fatal(report!(
            Fatal,
            sqlstate::FEATURE_NOT_SUPPORTED,
            "client uses authorization identity, but it is not supported"
        )));
    }
    if at(p) != Some(b',') {
        return Err(malformed(
            "Unexpected attribute \"%s\" in client-first-message.",
            args![sanitize_char(at(p))],
        ));
    }
    let p = p + 1;
    if at(p) != Some(KVSEP) {
        return Err(malformed(
            "Key-value separator expected, but found character \"%s\".",
            args![sanitize_char(at(p))],
        ));
    }
    let (auth, rest) = parse_kvpairs(&input[p + 1..])?;
    let Some(auth) = auth else {
        return Err(malformed(
            "Message does not contain an auth value.",
            args![],
        ));
    };
    if !rest.is_empty() {
        return Err(malformed(
            "Message contains additional data after the final terminator.",
            args![],
        ));
    }
    // validate_kvpair allowed only ASCII
    let auth = std::str::from_utf8(auth).unwrap_or_default();
    Ok(if auth.is_empty() {
        Ask::Discovery
    } else {
        Ask::Token(auth)
    })
}

/// `load_validator_library`: the module `name` names.
fn load_validator(
    shared: &crate::Shared,
    name: &str,
) -> Result<&'static dyn OAuthValidator, PgError> {
    let Some((_, hooks)) = shared.libraries.hooks(name) else {
        let file = format!("$libdir/{}", ext::library_stem(name));
        return Err(report!(
            Fatal,
            sqlstate::UNDEFINED_FILE,
            "could not access file \"%s\": %m",
            file,
            "No such file or directory"
        ));
    };
    let Some(v) = hooks.oauth_validator else {
        return Err(report!(
            Fatal,
            sqlstate::INTERNAL_ERROR,
            "OAuth validator module \"%s\" must define the symbol \"%s\"",
            name,
            "_PG_oauth_validator_module_init"
        ));
    };
    let magic = ext::hooks::PG_OAUTH_VALIDATOR_MAGIC;
    if v.magic() != magic {
        return Err(report!(
            Fatal,
            sqlstate::INTERNAL_ERROR,
            "OAuth validator module \"%s\": magic number mismatch",
            name
        )
        .detail(
            "Server has magic number 0x%08X, module has 0x%08X.",
            args![magic as i64, v.magic() as i64],
        ));
    }
    Ok(v)
}

fn ext_fatal(e: ext::Error) -> Status {
    let mut e = ext::host::host_error(e);
    if e.severity < Severity::Fatal {
        e.severity = Severity::Fatal;
    }
    fatal(e)
}

impl<S: Read + Write> Auth<'_, S> {
    /// `CheckSASLAuth` with `pg_be_oauth_mech` (`oauth_init`, then
    /// `oauth_exchange`); the validator's startup and shutdown around it.
    pub(super) fn oauth(&mut self, is_member: &dyn Fn(&str) -> bool) -> Status {
        if let Err(s) = self.request(Authentication::Sasl(vec![b"OAUTHBEARER".to_vec()])) {
            return s;
        }
        let max = wire::MAX_AUTH_TOKEN_LENGTH;
        let what = "expected SASL response, got message type %d";
        let body = match self.read_response(what, max) {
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
        // oauth_init
        if init.mechanism != b"OAUTHBEARER" {
            return fatal(report!(
                Fatal,
                sqlstate::PROTOCOL_VIOLATION,
                "client selected an invalid SASL authentication mechanism"
            ));
        }
        // the allowlist again: a failed reload may have kept old lines
        let mut hba = self.hba.clone();
        let libs = self
            .shared
            .guc()
            .str("oauth_validator_libraries")
            .to_string();
        if let Err(e) = query::hba::check_oauth_validator(&mut hba, &libs) {
            self.c.log.log(&with_context(
                e,
                "line %d of configuration file \"%s\"",
                args![hba.line, hba.file.as_str()],
            ));
            return fatal(report!(
                Fatal,
                sqlstate::INVALID_AUTHORIZATION_SPECIFICATION,
                "OAuth bearer authentication failed for user \"%s\"",
                self.port.user
            ));
        }
        let name = hba.oauth_validator.clone().unwrap_or_default();
        let validator = match load_validator(self.shared, &name) {
            Ok(v) => v,
            Err(e) => return fatal(e),
        };
        let log = self.c.log.clone();
        let mut st = State {
            shared: self.shared,
            hba: &hba,
            log: &log,
            options: Vec::new(),
            checked: false,
        };
        if let Err(e) = validator.startup(&mut st) {
            return ext_fatal(e);
        }
        let status = self.oauth_exchange(&init.data, validator, &mut st, is_member);
        validator.shutdown(&st);
        status
    }

    fn oauth_exchange(
        &mut self,
        first: &Option<Vec<u8>>,
        validator: &dyn OAuthValidator,
        st: &mut State,
        is_member: &dyn Fn(&str) -> bool,
    ) -> Status {
        let max = wire::MAX_AUTH_TOKEN_LENGTH;
        let what = "expected SASL response, got message type %d";
        let input = match first {
            Some(d) => d.clone(),
            None => {
                // no initial response: an empty challenge asks for it
                if let Err(s) = self.request(Authentication::SaslContinue(Vec::new())) {
                    return s;
                }
                match self.read_response(what, max) {
                    Ok(b) => b,
                    Err(s) => return s,
                }
            }
        };
        if input.is_empty() {
            return malformed("The message is empty.", args![]);
        }
        if input.contains(&0) {
            return malformed("Message length does not match input length.", args![]);
        }
        let ask = match parse_initial(&input) {
            Ok(a) => a,
            Err(s) => return s,
        };
        // check_validator_hba_options
        for (key, _) in &st.hba.oauth_opts {
            if !st.options.contains(key) {
                let name = format!("validator.{key}");
                let w = report!(
                    Warning,
                    sqlstate::CONFIG_FILE_ERROR,
                    "unrecognized authentication option name: \"%s\"",
                    name.as_str()
                )
                .detail(
                    "The installed validator module (\"%s\") did not define an option named \"%s\".",
                    args![st.hba.oauth_validator.as_deref().unwrap_or(""), key.as_str()],
                )
                .hint(
                    "All OAuth connections matching this line will fail. Correct the option and reload the server configuration.",
                    args![],
                );
                self.c.log.log(&with_context(
                    w,
                    "line %d of configuration file \"%s\"",
                    args![st.hba.line, st.hba.file.as_str()],
                ));
                return Status::Error(Some(detail_text(
                    "unrecognized authentication option name: \"%s\"",
                    args![name],
                )));
            }
        }
        st.checked = true;
        let (discovery, detail) = match ask {
            Ask::Discovery => (true, None),
            Ask::Token(auth) => match self.validate(auth, validator, st, is_member) {
                Ok(()) => return Status::Ok,
                Err(Status::Error(d)) => (false, d),
                Err(s) => return s,
            },
        };
        // generate_error_response
        let (Some(issuer), Some(scope)) = (&st.hba.oauth_issuer, &st.hba.oauth_scope) else {
            return fatal(
                report!(
                    Fatal,
                    sqlstate::INTERNAL_ERROR,
                    "OAuth is not properly configured for this user"
                )
                .detail(
                    "The options \"issuer\" and \"scope\" must be set in pg_hba.conf.",
                    args![],
                ),
            );
        };
        let mut uri = issuer.clone();
        if !uri.contains("/.well-known/") {
            uri += "/.well-known/openid-configuration";
        }
        let mut out = String::from("{ \"status\": \"invalid_token\", \"openid-configuration\": ");
        types::json::escape_json(&mut out, &uri);
        out += ", \"scope\": ";
        types::json::escape_json(&mut out, scope);
        out += " }";
        if let Err(s) = self.request(Authentication::SaslContinue(out.into_bytes())) {
            return s;
        }
        // OAUTH_STATE_ERROR*: only a lone kvsep may follow
        let reply = match self.read_response(what, max) {
            Ok(b) => b,
            Err(s) => return s,
        };
        if reply.is_empty() {
            return malformed("The message is empty.", args![]);
        }
        if reply != [KVSEP] {
            return malformed("Client did not send a kvsep response.", args![]);
        }
        if discovery {
            self.c.log.log(&report!(
                Debug1,
                sqlstate::SUCCESSFUL_COMPLETION,
                "OAuth issuer discovery requested"
            ));
            return Status::Abandoned;
        }
        Status::Error(detail)
    }

    /// `validate`: the bearer token through the validator, then the usermap.
    fn validate(
        &mut self,
        auth: &str,
        validator: &dyn OAuthValidator,
        st: &State,
        is_member: &dyn Fn(&str) -> bool,
    ) -> Result<(), Status> {
        let token = token_format(auth).map_err(|d| {
            self.c.log.log(
                &report!(
                    Log,
                    sqlstate::PROTOCOL_VIOLATION,
                    "malformed OAuth bearer token"
                )
                .detail(d, args![]),
            );
            Status::Error(None)
        })?;
        let mut res = OAuthValidatorResult::default();
        match validator.validate(st, token, self.port.user, &mut res) {
            Err(e) => return Err(ext_fatal(e)),
            Ok(false) => {
                let mut w = report!(
                    Warning,
                    sqlstate::INTERNAL_ERROR,
                    "internal error in OAuth validator module"
                );
                if let Some(d) = &res.error_detail {
                    w = w.detail("%s", args![d.as_str()]);
                }
                self.c.log.log(&w);
                return Err(Status::Error(res.error_detail));
            }
            Ok(true) => {}
        }
        if let Some(id) = &res.authn_id {
            self.set_authn_id(id);
        }
        if !res.authorized {
            return Err(Status::Error(Some(res.error_detail.unwrap_or_else(|| {
                detail_text("Validator failed to authorize the provided token.", args![])
            }))));
        }
        if st.hba.oauth_skip_usermap {
            return Ok(());
        }
        let Some(id) = res.authn_id.filter(|a| !a.is_empty()) else {
            return Err(Status::Error(Some(detail_text(
                "Validator provided no identity.",
                args![],
            ))));
        };
        let mut msgs = Vec::new();
        let ok = query::hba::check_usermap(
            &self.shared.ident(),
            st.hba.usermap.as_deref(),
            self.port.user,
            &id,
            false,
            is_member,
            &mut msgs,
        );
        msgs.iter().for_each(|m| self.c.log.log(m));
        if ok { Ok(()) } else { Err(Status::Error(None)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauthbearer_messages() {
        let ok = |m: &[u8]| match parse_initial(m) {
            Ok(Ask::Token(t)) => Some(t.to_string()),
            Ok(Ask::Discovery) => Some(String::new()),
            Err(_) => None,
        };
        assert_eq!(
            ok(b"n,,\x01auth=Bearer abc\x01host=x\x01\x01").as_deref(),
            Some("Bearer abc")
        );
        assert_eq!(ok(b"y,,\x01auth=\x01\x01").as_deref(), Some(""));
        assert_eq!(ok(b"n,,\x01host=x\x01\x01"), None);
        assert_eq!(ok(b"n,,\x01auth=a\x01auth=b\x01\x01"), None);
        assert_eq!(ok(b"n,,\x01auth=a\x01\x01x"), None);
        assert_eq!(ok(b"p=x,,\x01auth=a\x01\x01"), None);
        assert_eq!(ok(b"n,,\x01auth=a\x01"), None);
        assert_eq!(token_format("bearer  abc.-_~+/=="), Ok("abc.-_~+/=="));
        assert!(token_format("Basic abc").is_err());
        assert!(token_format("Bearer ").is_err());
        assert!(token_format("Bearer a=b").is_err());
    }
}
