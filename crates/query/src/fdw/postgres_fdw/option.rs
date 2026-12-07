//! postgres_fdw's options (contrib/postgres_fdw/option.c).

use catalog::{CatalogSnapshot, PG_FOREIGN_SERVER, PG_FOREIGN_TABLE, PG_USER_MAPPING};
use errors::{Result, error, report, sqlstate};
use storage::Oid;

const PG_ATTRIBUTE: Oid = 1249;

/// `non_libpq_options`: (keyword, context).
const NON_LIBPQ: &[(&str, Oid)] = &[
    ("schema_name", PG_FOREIGN_TABLE),
    ("table_name", PG_FOREIGN_TABLE),
    ("column_name", PG_ATTRIBUTE),
    ("use_remote_estimate", PG_FOREIGN_SERVER),
    ("use_remote_estimate", PG_FOREIGN_TABLE),
    ("fdw_startup_cost", PG_FOREIGN_SERVER),
    ("fdw_tuple_cost", PG_FOREIGN_SERVER),
    ("extensions", PG_FOREIGN_SERVER),
    ("updatable", PG_FOREIGN_SERVER),
    ("updatable", PG_FOREIGN_TABLE),
    ("truncatable", PG_FOREIGN_SERVER),
    ("truncatable", PG_FOREIGN_TABLE),
    ("fetch_size", PG_FOREIGN_SERVER),
    ("fetch_size", PG_FOREIGN_TABLE),
    ("batch_size", PG_FOREIGN_SERVER),
    ("batch_size", PG_FOREIGN_TABLE),
    ("async_capable", PG_FOREIGN_SERVER),
    ("async_capable", PG_FOREIGN_TABLE),
    ("parallel_commit", PG_FOREIGN_SERVER),
    ("parallel_abort", PG_FOREIGN_SERVER),
    ("keep_connections", PG_FOREIGN_SERVER),
    ("password_required", PG_USER_MAPPING),
    ("analyze_sampling", PG_FOREIGN_SERVER),
    ("analyze_sampling", PG_FOREIGN_TABLE),
    ("import_stats", PG_FOREIGN_SERVER),
    ("import_stats", PG_FOREIGN_TABLE),
    ("use_scram_passthrough", PG_FOREIGN_SERVER),
    ("use_scram_passthrough", PG_USER_MAPPING),
    ("sslcert", PG_USER_MAPPING),
    ("sslkey", PG_USER_MAPPING),
    ("gssdelegation", PG_USER_MAPPING),
];

/// `InitPgFdwOptions`: every (keyword, context, is_libpq_opt), libpq's first.
fn options() -> impl Iterator<Item = (&'static str, Oid, bool)> {
    let libpq = pgclient::conninfo::OPTIONS
        .iter()
        .filter(|o| {
            !o.dispchar.contains('D')
                && o.keyword != "fallback_application_name"
                && o.keyword != "client_encoding"
                && !o.keyword.starts_with("oauth_")
        })
        .map(|o| {
            let ctx = if o.keyword == "user" || o.dispchar.contains('*') {
                PG_USER_MAPPING
            } else {
                PG_FOREIGN_SERVER
            };
            (o.keyword, ctx, true)
        });
    libpq.chain(NON_LIBPQ.iter().map(|&(k, c)| (k, c, false)))
}

/// `is_libpq_option`.
pub(crate) fn is_libpq_option(kw: &str) -> bool {
    options().any(|(k, _, l)| l && k == kw)
}

/// `postgres_fdw_validator`.
// matches contrib/postgres_fdw/option.c postgres_fdw_validator
pub(crate) fn validator(
    cat: &CatalogSnapshot,
    role: Oid,
    session: &crate::Session,
    opts: &[String],
    catalog: Oid,
) -> Result<()> {
    let superuser = cat.is_superuser(role);
    for o in opts {
        let (name, value) = crate::fdw::untransform(o);
        if !options().any(|(k, c, _)| c == catalog && k == name) {
            let valid: Vec<&str> = options().filter(|o| o.1 == catalog).map(|o| o.0).collect();
            return Err(crate::foreigncmds::invalid_option(
                sqlstate::FDW_INVALID_OPTION_NAME,
                &name,
                &valid,
            ));
        }
        match name.as_str() {
            "use_remote_estimate"
            | "updatable"
            | "truncatable"
            | "async_capable"
            | "parallel_commit"
            | "parallel_abort"
            | "keep_connections"
            | "import_stats"
            | "use_scram_passthrough" => {
                crate::dblink::def_get_boolean(&name, &value)?;
            }
            "fdw_startup_cost" | "fdw_tuple_cost" => match guc::parse_real(&value, 0) {
                Err(_) => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid value for floating point option \"%s\": %s",
                        name.as_str(),
                        value.as_str()
                    ));
                }
                Ok(v) if v < 0.0 => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "\"%s\" must be a floating point value greater than or equal to zero",
                        name.as_str()
                    ));
                }
                Ok(_) => {}
            },
            "extensions" => {
                for w in extension_list(cat, &value)?.1 {
                    session.notices.borrow_mut().push(w);
                }
            }
            "fetch_size" | "batch_size" => match guc::parse_int(&value, 0) {
                Err(_) => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "invalid value for integer option \"%s\": %s",
                        name.as_str(),
                        value.as_str()
                    ));
                }
                Ok(v) if v <= 0 => {
                    return Err(error!(
                        sqlstate::INVALID_PARAMETER_VALUE,
                        "\"%s\" must be an integer value greater than zero",
                        name.as_str()
                    ));
                }
                Ok(_) => {}
            },
            "password_required" => {
                if !crate::dblink::def_get_boolean(&name, &value)? && !superuser {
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
            "sslcert" | "sslkey" if catalog == PG_USER_MAPPING && !superuser => {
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
                if !["off", "auto", "random", "system", "bernoulli"].contains(&value.as_str()) =>
            {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "invalid value for string option \"%s\": %s",
                    name.as_str(),
                    value.as_str()
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// `ExtractExtensionList`: the OIDs of the installed extensions named in
/// `s`, and the WARNINGs for the others.
pub(crate) fn extension_list(
    cat: &CatalogSnapshot,
    s: &str,
) -> Result<(Vec<Oid>, Vec<errors::PgError>)> {
    let Some(names) = guc::split_identifier_string(s, b',') else {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "parameter \"%s\" must be a list of extension names", "extensions"
        ));
    };
    let (mut out, mut warnings) = (Vec::new(), Vec::new());
    for n in names {
        match cat.extension_by_name(&n) {
            Some(e) => out.push(e.oid),
            None => warnings.push(report!(
                Warning,
                sqlstate::UNDEFINED_OBJECT,
                "extension \"%s\" is not installed",
                n.as_str()
            )),
        }
    }
    Ok((out, warnings))
}

/// `process_pgfdw_appname`: `%` escapes of `application_name`.
pub(crate) fn process_appname(s: &str, app: &str, pid: i32, db: &str, user: &str) -> String {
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
            // ponytail: %c (session id) and %C (cluster_name) print nothing
            Some(_) => {}
        }
    }
    out
}
