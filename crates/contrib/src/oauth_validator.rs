//! src/test/modules/oauth_validator: the test-only OAuth validator modules
//! (`validator`, `fail_validator`, `magic_validator`) the oauth TAP tests
//! load through `oauth_validator_libraries`.

use ext::hooks::{
    GucContext, GucDef, GucKind, GucUnit, OAuthValidator, OAuthValidatorResult, OAuthValidatorState,
};
use ext::{Library, Result, error, sqlstate};

pub const VALIDATOR: Library = Library {
    name: "validator",
    register: |r| {
        for g in GUCS {
            r.guc(g);
        }
        r.reserve_guc_prefix("oauth_validator");
        r.oauth_validator(&Validator);
    },
};

pub const FAIL_VALIDATOR: Library = Library {
    name: "fail_validator",
    register: |r| r.oauth_validator(&Fail),
};

pub const MAGIC_VALIDATOR: Library = Library {
    name: "magic_validator",
    register: |r| r.oauth_validator(&Magic),
};

const fn guc(name: &'static str, short_desc: &'static str, kind: GucKind) -> GucDef {
    GucDef {
        name,
        short_desc,
        long_desc: None,
        context: GucContext::Sighup,
        unit: GucUnit::None,
        flags: 0,
        kind,
    }
}

const STR: GucKind = GucKind::Str {
    boot: None,
    check: None,
};

// matches src/test/modules/oauth_validator/validator.c _PG_init
static GUCS: &[&GucDef] = &[
    &guc(
        "oauth_validator.authn_id",
        "Authenticated identity to use for future connections",
        STR,
    ),
    &guc(
        "oauth_validator.authorize_tokens",
        "Should tokens be marked valid?",
        GucKind::Bool { boot: true },
    ),
    &guc(
        "oauth_validator.error_detail",
        "Error message to print during failures",
        STR,
    ),
    &guc(
        "oauth_validator.internal_error",
        "Should the validator report an internal error?",
        GucKind::Bool { boot: false },
    ),
    &guc(
        "oauth_validator.invalid_hba",
        "Should the validator register an invalid option?",
        GucKind::Bool { boot: false },
    ),
];

/// A Boolean parameter as set in the configuration files.
fn flag(st: &dyn OAuthValidatorState, name: &str, default: bool) -> bool {
    match st.guc(name).map(|v| v.to_ascii_lowercase()) {
        Some(v) if ["on", "true", "yes", "1", "t", "y"].contains(&v.as_str()) => true,
        Some(v) if ["off", "false", "no", "0", "f", "n"].contains(&v.as_str()) => false,
        _ => default,
    }
}

struct Validator;

impl OAuthValidator for Validator {
    // matches validator.c validator_startup
    fn startup(&self, st: &mut dyn OAuthValidatorState) -> Result<()> {
        if st.sversion() != 190000 {
            return Err(error!(
                sqlstate::INTERNAL_ERROR,
                "%s",
                format!("oauth_validator: sversion set to {}", st.sversion())
            ));
        }
        let opts = ["authn_id", "log"];
        st.register_hba_options(&opts);
        for o in opts {
            if st.hba_option(o).is_some() {
                return Err(error!(
                    sqlstate::INTERNAL_ERROR,
                    "%s",
                    format!(
                        "oauth_validator: GetOAuthValidatorOption(\"{o}\") was non-NULL during startup_cb"
                    )
                ));
            }
        }
        if flag(st, "oauth_validator.invalid_hba", false) {
            st.register_hba_options(&["bad option name"]);
        }
        Ok(())
    }

    // matches validator.c validate_token
    fn validate(
        &self,
        st: &dyn OAuthValidatorState,
        token: &str,
        role: &str,
        res: &mut OAuthValidatorResult,
    ) -> Result<bool> {
        if let Some(l) = st.hba_option("log") {
            st.log(&l);
        }
        st.log(&format!(
            "oauth_validator: token=\"{token}\", role=\"{role}\""
        ));
        st.log(&format!(
            "oauth_validator: issuer=\"{}\", scope=\"{}\"",
            st.issuer(),
            st.scope()
        ));
        res.error_detail = st.guc("oauth_validator.error_detail");
        if flag(st, "oauth_validator.internal_error", false) {
            return Ok(false);
        }
        res.authorized = flag(st, "oauth_validator.authorize_tokens", true);
        res.authn_id = Some(
            st.guc("oauth_validator.authn_id")
                .or_else(|| st.hba_option("authn_id"))
                .unwrap_or_else(|| role.to_string()),
        );
        Ok(true)
    }
}

struct Fail;

impl OAuthValidator for Fail {
    // matches fail_validator.c fail_token
    fn validate(
        &self,
        _: &dyn OAuthValidatorState,
        _: &str,
        _: &str,
        _: &mut OAuthValidatorResult,
    ) -> Result<bool> {
        Err(error!(
            sqlstate::INTERNAL_ERROR,
            "%s", "fail_validator: sentinel error"
        ))
    }
}

struct Magic;

impl OAuthValidator for Magic {
    // matches magic_validator.c
    fn magic(&self) -> u32 {
        0xdead_beef
    }

    fn validate(
        &self,
        _: &dyn OAuthValidatorState,
        _: &str,
        _: &str,
        _: &mut OAuthValidatorResult,
    ) -> Result<bool> {
        Err(error!(
            sqlstate::INTERNAL_ERROR,
            "%s", "magic_validator: this should be unreachable"
        ))
    }
}
