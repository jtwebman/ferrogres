//! postgres_fdw's options (contrib/postgres_fdw/option.c).

use ext::fdw::catalog::{ATTRIBUTE, FOREIGN_SERVER, FOREIGN_TABLE, USER_MAPPING};
use ext::{Cx, Datum, Oid, Result, error, report, sqlstate};

/// `non_libpq_options`: (keyword, context).
const NON_LIBPQ: &[(&str, Oid)] = &[
    ("schema_name", FOREIGN_TABLE),
    ("table_name", FOREIGN_TABLE),
    ("column_name", ATTRIBUTE),
    ("use_remote_estimate", FOREIGN_SERVER),
    ("use_remote_estimate", FOREIGN_TABLE),
    ("fdw_startup_cost", FOREIGN_SERVER),
    ("fdw_tuple_cost", FOREIGN_SERVER),
    ("extensions", FOREIGN_SERVER),
    ("updatable", FOREIGN_SERVER),
    ("updatable", FOREIGN_TABLE),
    ("truncatable", FOREIGN_SERVER),
    ("truncatable", FOREIGN_TABLE),
    ("fetch_size", FOREIGN_SERVER),
    ("fetch_size", FOREIGN_TABLE),
    ("batch_size", FOREIGN_SERVER),
    ("batch_size", FOREIGN_TABLE),
    ("async_capable", FOREIGN_SERVER),
    ("async_capable", FOREIGN_TABLE),
    ("parallel_commit", FOREIGN_SERVER),
    ("parallel_abort", FOREIGN_SERVER),
    ("keep_connections", FOREIGN_SERVER),
    ("password_required", USER_MAPPING),
    ("analyze_sampling", FOREIGN_SERVER),
    ("analyze_sampling", FOREIGN_TABLE),
    ("import_stats", FOREIGN_SERVER),
    ("import_stats", FOREIGN_TABLE),
    ("use_scram_passthrough", FOREIGN_SERVER),
    ("use_scram_passthrough", USER_MAPPING),
    ("sslcert", USER_MAPPING),
    ("sslkey", USER_MAPPING),
    ("gssdelegation", USER_MAPPING),
];

/// `InitPgFdwOptions`: every (keyword, context, is_libpq_opt), libpq's first.
fn options() -> impl Iterator<Item = (&'static str, Oid, bool)> {
    let libpq = (pgclient::conninfo::OPTIONS.iter())
        .filter(|o| {
            !o.dispchar.contains('D')
                && o.keyword != "fallback_application_name"
                && o.keyword != "client_encoding"
                && !o.keyword.starts_with("oauth_")
        })
        .map(|o| {
            let ctx = if o.keyword == "user" || o.dispchar.contains('*') {
                USER_MAPPING
            } else {
                FOREIGN_SERVER
            };
            (o.keyword, ctx, true)
        });
    libpq.chain(NON_LIBPQ.iter().map(|&(k, c)| (k, c, false)))
}

/// `is_libpq_option`.
pub(super) fn is_libpq_option(kw: &str) -> bool {
    options().any(|(k, _, l)| l && k == kw)
}

/// `defGetBoolean` of a string option.
pub(super) fn def_bool(name: &str, v: &str) -> Result<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "t" | "yes" | "y" | "on" | "1" => Ok(true),
        "false" | "f" | "no" | "n" | "off" | "0" => Ok(false),
        _ => Err(error!(
            sqlstate::SYNTAX_ERROR,
            "%s requires a Boolean value", name
        )),
    }
}

/// `parse_real` without units.
pub(super) fn parse_real(v: &str) -> Option<f64> {
    v.trim().parse::<f64>().ok().filter(|x| !x.is_nan())
}

/// `parse_int` without units.
fn parse_int(v: &str) -> Option<i64> {
    let x = parse_real(v)?.round_ties_even();
    (x >= i32::MIN as f64 && x <= i32::MAX as f64).then_some(x as i64)
}

/// `postgres_fdw_validator(text[], oid)`.
// matches contrib/postgres_fdw/option.c postgres_fdw_validator
pub(super) fn validator(cx: &dyn Cx, a: &[Option<Datum>]) -> Result<Option<Datum>> {
    let items = match a.first().cloned().flatten() {
        Some(d) => ext::array::Array::decode(d.as_bytes(), &ext::array::TEXT)?.items,
        None => Vec::new(),
    };
    let catalog = a.get(1).cloned().flatten().map_or(0, |d| d.as_oid());
    let items: Vec<String> = (items.iter().flatten())
        .map(|d| String::from_utf8_lossy(d.as_bytes()).into_owned())
        .collect();
    let opts = ext::fdw::parse_options(items.iter().map(String::as_str));
    let superuser = cx.superuser();
    for (name, value) in &opts {
        let (name, value) = (name.as_str(), value.as_str());
        if !options().any(|(k, c, _)| c == catalog && k == name) {
            let valid: Vec<&str> = options().filter(|o| o.1 == catalog).map(|o| o.0).collect();
            return Err(ext::fdw::invalid_option(name, &valid));
        }
        match name {
            "use_remote_estimate"
            | "updatable"
            | "truncatable"
            | "async_capable"
            | "parallel_commit"
            | "parallel_abort"
            | "keep_connections"
            | "import_stats"
            | "use_scram_passthrough" => {
                def_bool(name, value)?;
            }
            "fdw_startup_cost" | "fdw_tuple_cost" => match parse_real(value) {
                None => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid value for floating point option \"%s\": %s", name, value
                    ));
                }
                Some(v) if v < 0.0 => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "\"%s\" must be a floating point value greater than or equal to zero", name
                    ));
                }
                Some(_) => {}
            },
            "extensions" => {
                extension_list(cx, value, true)?;
            }
            "fetch_size" | "batch_size" => match parse_int(value) {
                None => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid value for integer option \"%s\": %s", name, value
                    ));
                }
                Some(v) if v <= 0 => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "\"%s\" must be an integer value greater than zero", name
                    ));
                }
                Some(_) => {}
            },
            "password_required" => {
                if !def_bool(name, value)? && !superuser {
                    return Err(error!(
                        sqlstate::INSUFFICIENT_PRIVILEGE,
                        "password_required=false is superuser-only"
                    )
                    .hint(
                        "User mappings with the password_required option set to false may only be created or modified by the superuser.",
                        vec![],
                    ));
                }
            }
            "sslcert" | "sslkey" if catalog == USER_MAPPING && !superuser => {
                return Err(error!(
                    sqlstate::INSUFFICIENT_PRIVILEGE,
                    "sslcert and sslkey are superuser-only"
                )
                .hint(
                    "User mappings with the sslcert or sslkey options set may only be created or modified by the superuser.",
                    vec![],
                ));
            }
            "analyze_sampling"
                if !["off", "auto", "random", "system", "bernoulli"].contains(&value) =>
            {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid value for string option \"%s\": %s", name, value
                ));
            }
            _ => {}
        }
    }
    Ok(None)
}

/// `SplitIdentifierString(s, ',')`: the names, unquoted ones downcased.
fn split_identifiers(s: &str) -> Option<Vec<String>> {
    let b = s.as_bytes();
    let space = |c: u8| c.is_ascii_whitespace();
    let mut i = 0;
    let skip = |i: &mut usize| {
        while *i < b.len() && space(b[*i]) {
            *i += 1;
        }
    };
    skip(&mut i);
    let mut out = Vec::new();
    if i == b.len() {
        return Some(out);
    }
    loop {
        let name = if b.get(i) == Some(&b'"') {
            let mut v = Vec::new();
            i += 1;
            loop {
                let q = b[i..].iter().position(|&c| c == b'"')? + i;
                v.extend_from_slice(&b[i..q]);
                if b.get(q + 1) == Some(&b'"') {
                    v.push(b'"');
                    i = q + 2;
                } else {
                    i = q + 1;
                    break;
                }
            }
            String::from_utf8(v).ok()?
        } else {
            let st = i;
            while i < b.len() && b[i] != b',' && !space(b[i]) {
                i += 1;
            }
            if i == st {
                return None;
            }
            s[st..i].to_ascii_lowercase()
        };
        out.push(name);
        skip(&mut i);
        if b.get(i) == Some(&b',') {
            i += 1;
            skip(&mut i);
        } else if i == b.len() {
            return Some(out);
        } else {
            return None;
        }
    }
}

/// `ExtractExtensionList`: the OIDs of the installed extensions named in
/// `s` (`warn`: a WARNING for each one that isn't).
pub(super) fn extension_list(cx: &dyn Cx, s: &str, warn: bool) -> Result<Vec<Oid>> {
    let Some(names) = split_identifiers(s) else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "parameter \"%s\" must be a list of extension names", "extensions"
        ));
    };
    let mut out = Vec::new();
    for n in names {
        match cx.extension_oid(&n) {
            Some(e) => out.push(e),
            None if warn => cx.notice(report!(
                Warning,
                sqlstate::UNDEFINED_OBJECT,
                "extension \"%s\" is not installed",
                n
            )),
            None => {}
        }
    }
    Ok(out)
}

/// `process_pgfdw_appname`: `%` escapes of `application_name`.
pub(super) fn process_appname(
    s: &str,
    app: &str,
    pid: i32,
    db: &str,
    user: &str,
    cluster: &str,
    start: i64,
) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match it.next() {
            None => break,
            Some('%') => out.push('%'),
            Some('a') => out.push_str(app),
            Some('p') => out.push_str(&pid.to_string()),
            Some('d') => out.push_str(db),
            Some('u') => out.push_str(user),
            Some('C') => out.push_str(cluster),
            // the session ID: start time (epoch seconds) and pid, in hex
            // (log_line_prefix's %c)
            Some('c') => {
                let secs = start.div_euclid(1_000_000) + 946_684_800;
                out.push_str(&format!("{secs:x}.{pid:x}"));
            }
            Some(_) => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_and_appname() {
        assert_eq!(
            split_identifiers(" Foo, \"Bar\"\"x\" ,baz"),
            Some(vec!["foo".into(), "Bar\"x".into(), "baz".into()])
        );
        assert_eq!(split_identifiers("a,,b"), None);
        assert_eq!(
            process_appname("x%a-%p%%", "app", 7, "d", "u", "", 0),
            "xapp-7%"
        );
        assert_eq!(parse_int("2.5"), Some(2));
        assert_eq!(parse_int("x"), None);
    }
}
