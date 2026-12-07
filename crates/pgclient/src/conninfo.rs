//! Connection strings (fe-connect.c `PQconninfoOptions`, `conninfo_parse`,
//! `parseServiceInfo`).

/// One libpq connection option: keyword, environment variable, `dispchar`
/// (`"*"` secret, `"D"` debug option).
pub struct ConnOption {
    pub keyword: &'static str,
    pub envvar: Option<&'static str>,
    pub dispchar: &'static str,
}

const fn o(
    keyword: &'static str,
    envvar: Option<&'static str>,
    dispchar: &'static str,
) -> ConnOption {
    ConnOption {
        keyword,
        envvar,
        dispchar,
    }
}

/// `PQconninfoOptions`, in libpq's order.
pub const OPTIONS: &[ConnOption] = &[
    o("service", Some("PGSERVICE"), ""),
    o("user", Some("PGUSER"), ""),
    o("password", Some("PGPASSWORD"), "*"),
    o("passfile", Some("PGPASSFILE"), ""),
    o("channel_binding", Some("PGCHANNELBINDING"), ""),
    o("connect_timeout", Some("PGCONNECT_TIMEOUT"), ""),
    o("dbname", Some("PGDATABASE"), ""),
    o("host", Some("PGHOST"), ""),
    o("hostaddr", Some("PGHOSTADDR"), ""),
    o("port", Some("PGPORT"), ""),
    o("client_encoding", Some("PGCLIENTENCODING"), ""),
    o("options", Some("PGOPTIONS"), ""),
    o("application_name", Some("PGAPPNAME"), ""),
    o("fallback_application_name", None, ""),
    o("keepalives", None, ""),
    o("keepalives_idle", None, ""),
    o("keepalives_interval", None, ""),
    o("keepalives_count", None, ""),
    o("tcp_user_timeout", None, ""),
    o("sslmode", Some("PGSSLMODE"), ""),
    o("sslnegotiation", Some("PGSSLNEGOTIATION"), ""),
    o("sslcompression", Some("PGSSLCOMPRESSION"), ""),
    o("sslcert", Some("PGSSLCERT"), ""),
    o("sslkey", Some("PGSSLKEY"), ""),
    o("sslcertmode", Some("PGSSLCERTMODE"), ""),
    o("sslpassword", None, "*"),
    o("sslrootcert", Some("PGSSLROOTCERT"), ""),
    o("sslcrl", Some("PGSSLCRL"), ""),
    o("sslcrldir", Some("PGSSLCRLDIR"), ""),
    o("sslsni", Some("PGSSLSNI"), ""),
    o("requirepeer", Some("PGREQUIREPEER"), ""),
    o("require_auth", Some("PGREQUIREAUTH"), ""),
    o("min_protocol_version", Some("PGMINPROTOCOLVERSION"), ""),
    o("max_protocol_version", Some("PGMAXPROTOCOLVERSION"), ""),
    o(
        "ssl_min_protocol_version",
        Some("PGSSLMINPROTOCOLVERSION"),
        "",
    ),
    o(
        "ssl_max_protocol_version",
        Some("PGSSLMAXPROTOCOLVERSION"),
        "",
    ),
    o("gssencmode", Some("PGGSSENCMODE"), ""),
    o("krbsrvname", Some("PGKRBSRVNAME"), ""),
    o("gsslib", Some("PGGSSLIB"), ""),
    o("gssdelegation", Some("PGGSSDELEGATION"), ""),
    o("replication", None, "D"),
    o("target_session_attrs", Some("PGTARGETSESSIONATTRS"), ""),
    o("load_balance_hosts", Some("PGLOADBALANCEHOSTS"), ""),
    o("scram_client_key", None, "D"),
    o("scram_server_key", None, "D"),
    o("oauth_issuer", None, ""),
    o("oauth_client_id", None, ""),
    o("oauth_client_secret", None, "*"),
    o("oauth_scope", None, ""),
    o("oauth_ca_file", Some("PGOAUTHCAFILE"), ""),
    o("sslkeylogfile", None, "D"),
];

/// The option named `kw`.
pub fn option(kw: &str) -> Option<&'static ConnOption> {
    OPTIONS.iter().find(|o| o.keyword == kw)
}

/// `PQconninfoParse`: the `keyword = value` pairs in order, or libpq's
/// error message (with its trailing newline).
// matches src/interfaces/libpq/fe-connect.c conninfo_parse
// ponytail: URIs (postgresql://...) are accepted without a look inside.
pub fn parse(s: &str) -> Result<Vec<(String, String)>, String> {
    if s.starts_with("postgresql://") || s.starts_with("postgres://") {
        return Ok(Vec::new());
    }
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    loop {
        while i < b.len() && b[i].is_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            return Ok(out);
        }
        let start = i;
        while i < b.len() && b[i] != '=' && !b[i].is_whitespace() {
            i += 1;
        }
        let name: String = b[start..i].iter().collect();
        while i < b.len() && b[i].is_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != '=' {
            return Err(format!(
                "missing \"=\" after \"{name}\" in connection info string\n"
            ));
        }
        i += 1;
        while i < b.len() && b[i].is_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < b.len() && b[i] == '\'' {
            i += 1;
            loop {
                if i >= b.len() {
                    return Err("unterminated quoted string in connection info string\n".into());
                }
                if b[i] == '\\' && i + 1 < b.len() {
                    i += 1;
                    val.push(b[i]);
                } else if b[i] == '\'' {
                    i += 1;
                    break;
                } else {
                    val.push(b[i]);
                }
                i += 1;
            }
        } else {
            while i < b.len() && !b[i].is_whitespace() {
                if b[i] == '\\' && i + 1 < b.len() {
                    i += 1;
                }
                val.push(b[i]);
                i += 1;
            }
        }
        if option(&name).is_none() {
            return Err(format!("invalid connection option \"{name}\"\n"));
        }
        out.push((name, val));
    }
}

/// `parseServiceInfo`: the options of the service named by `service` (or
/// PGSERVICE), added to `opts` where not set; libpq's error message (no
/// trailing newline) if the service can't be read.
// matches src/interfaces/libpq/fe-connect.c parseServiceInfo, parseServiceFile
// ponytail: no LDAP; a line starting with "ldap" is a syntax error, as in
// a libpq built without it.
pub fn apply_service(
    opts: &mut Vec<(String, String)>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), String> {
    let service = match opts.iter().rev().find(|(k, _)| k == "service") {
        Some((_, v)) => v.clone(),
        None => match env("PGSERVICE") {
            Some(s) => s,
            None => return Ok(()),
        },
    };
    let mut files = Vec::new();
    match env("PGSERVICEFILE") {
        Some(f) => files.push(f),
        None => {
            if let Some(h) = env("HOME") {
                files.push(format!("{h}/.pg_service.conf"));
            }
        }
    }
    let sysconf = env("PGSYSCONFDIR").unwrap_or_else(|| "/etc".into());
    files.push(format!("{sysconf}/pg_service.conf"));
    for (n, file) in files.iter().enumerate() {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            // an explicit PGSERVICEFILE must exist; the others are optional
            Err(_) if n == 0 && env("PGSERVICEFILE").is_some() => {
                return Err(format!("service file \"{file}\" not found"));
            }
            Err(_) => continue,
        };
        let mut in_group = false;
        let mut found = false;
        for (ln, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(g) = line.strip_prefix('[') {
                if found {
                    break;
                }
                in_group = g.strip_suffix(']') == Some(service.as_str());
                found |= in_group;
                continue;
            }
            if !in_group {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                return Err(format!(
                    "syntax error in service file \"{file}\", line {}",
                    ln + 1
                ));
            };
            if option(k).is_none() {
                return Err(format!(
                    "syntax error in service file \"{file}\", line {}",
                    ln + 1
                ));
            }
            if !opts.iter().any(|(o, _)| o == k) {
                opts.push((k.to_string(), v.to_string()));
            }
        }
        if found {
            return Ok(());
        }
    }
    Err(format!("definition of service \"{service}\" not found"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let p = parse("dbname='a b' port=5 user=x\\ y").unwrap();
        assert_eq!(p[0], ("dbname".into(), "a b".into()));
        assert_eq!(p[1], ("port".into(), "5".into()));
        assert_eq!(p[2], ("user".into(), "x y".into()));
        assert_eq!(
            parse("myconn").unwrap_err(),
            "missing \"=\" after \"myconn\" in connection info string\n"
        );
        assert!(
            parse("bogus=1")
                .unwrap_err()
                .contains("invalid connection option")
        );
    }
}
