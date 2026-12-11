//! Startup check for classical (not post-quantum safe) crypto (plan.md
//! "Post-quantum only"; Ferrogres-only, see DEVIATIONS.md). P9-2 (pg_hba md5
//! lines) and P9-3 (ssl_groups, ssl_min_protocol_version) add a function
//! to `CHECKS`.
use catalog::CatalogSnapshot;
use errors::{PgError, Severity, report, sqlstate};
use guc::{Guc, Source};

type Check = fn(&Guc, Option<&CatalogSnapshot>) -> Vec<String>;

const CHECKS: &[Check] = &[md5_setting, md5_roles];

/// `password_encryption = md5` where it was configured: file and line, or
/// the command line.
fn md5_setting(g: &Guc, _: Option<&CatalogSnapshot>) -> Vec<String> {
    let name = "password_encryption";
    if g.get(name).as_deref() != Some("md5") {
        return vec![];
    }
    match (g.source(name), g.sourcefile(name)) {
        (Some(Source::File), Some((f, l))) => {
            vec![format!("password_encryption = md5 in \"{f}\" line {l}")]
        }
        (Some(Source::Argv), _) => vec!["password_encryption = md5 on the command line".into()],
        (Some(Source::EnvVar), _) => vec!["password_encryption = md5 from PGOPTIONS".into()],
        _ => vec![],
    }
}

/// Roles whose stored password is an md5 hash.
fn md5_roles(_: &Guc, cat: Option<&CatalogSnapshot>) -> Vec<String> {
    let Some(cat) = cat else { return vec![] };
    (cat.rows.authid.iter())
        .filter(|a| {
            (a.rolpassword.as_deref())
                .is_some_and(|p| query::get_password_type(p) == query::PasswordType::Md5)
        })
        .map(|a| format!("role \"{}\" has an md5 password hash", a.rolname))
        .collect()
}

/// Refuses to start (FATAL listing every item) unless
/// `ferrogres.allow_classical_crypto`; with it, one WARNING per item.
/// `cat` is `None` before recovery (config items only).
pub fn check(
    g: &Guc,
    cat: Option<&CatalogSnapshot>,
    log: impl Fn(&PgError),
) -> Result<(), PgError> {
    let items: Vec<String> = CHECKS.iter().flat_map(|c| c(g, cat)).collect();
    if items.is_empty() {
        return Ok(());
    }
    if g.bool("ferrogres.allow_classical_crypto") {
        // The pre-recovery pass warns about config items only; the pass
        // after recovery repeats them with the catalog ones, so skip it.
        if cat.is_some() {
            for i in &items {
                log(&report!(
                    Warning,
                    sqlstate::FEATURE_NOT_SUPPORTED,
                    "classical cryptography is configured: %s",
                    i.as_str()
                ));
            }
        }
        return Ok(());
    }
    // FEATURE_NOT_SUPPORTED: the build refuses a feature unless enabled.
    Err(PgError::new(
        Severity::Fatal,
        sqlstate::FEATURE_NOT_SUPPORTED,
        "classical (not post-quantum safe) cryptography is configured and refused",
        errors::args![],
    )
    .detail("%s", errors::args![items.join("\n")])
    .hint(
        "Remove these settings, or start the server with ferrogres.allow_classical_crypto = on.",
        errors::args![],
    ))
}
