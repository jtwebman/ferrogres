//! contrib/passwordcheck (without cracklib): checks on CREATE/ALTER ROLE
//! ... PASSWORD once the module is loaded, as a `check_password_hook`.

use ext::hooks::{GucContext, GucDef, GucKind, GucUnit, PasswordCheckHook, PasswordType};
use ext::{Cx, Library, Result, args, error, sqlstate};

pub const LIBRARY: Library = Library {
    name: "passwordcheck",
    register: |r| {
        r.guc(&MIN_PASSWORD_LENGTH);
        r.reserve_guc_prefix("passwordcheck");
        r.password_check_hook(&PASSWORDCHECK);
    },
};

// matches contrib/passwordcheck/passwordcheck.c _PG_init
static MIN_PASSWORD_LENGTH: GucDef = GucDef {
    name: "passwordcheck.min_password_length",
    short_desc: "Minimum allowed password length.",
    long_desc: None,
    context: GucContext::Suset,
    unit: GucUnit::Byte,
    flags: 0,
    kind: GucKind::Int {
        boot: 8,
        min: 0,
        max: i32::MAX,
    },
};

struct PasswordCheck;
static PASSWORDCHECK: PasswordCheck = PasswordCheck;

impl PasswordCheckHook for PasswordCheck {
    // matches contrib/passwordcheck/passwordcheck.c check_password
    fn check_password(
        &self,
        cx: &dyn Cx,
        username: &str,
        shadow_pass: &str,
        password_type: PasswordType,
        _valid_until: Option<i64>,
    ) -> Result<()> {
        if password_type != PasswordType::Plaintext {
            // we can only guess: reject username = password
            if cx.plain_crypt_verify(username, shadow_pass, username) {
                return Err(error!(
                    sqlstate::INVALID_PARAMETER_VALUE,
                    "password must not equal user name"
                ));
            }
            return Ok(());
        }
        let min = cx
            .guc("passwordcheck.min_password_length")?
            .and_then(|v| {
                v.trim_end_matches(|c: char| !c.is_ascii_digit())
                    .parse()
                    .ok()
            })
            .unwrap_or(8i32);
        if (shadow_pass.len() as i64) < min as i64 {
            return Err(
                error!(sqlstate::INVALID_PARAMETER_VALUE, "password is too short").detail(
                    "Password must be at least \"passwordcheck.min_password_length\" (%d) bytes long.",
                    args![min],
                ),
            );
        }
        if shadow_pass.contains(username) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "password must not contain user name"
            ));
        }
        // non-ASCII characters count as non-letters
        let letter = shadow_pass.bytes().any(|b| b.is_ascii_alphabetic());
        let nonletter = shadow_pass.bytes().any(|b| !b.is_ascii_alphabetic());
        if !letter || !nonletter {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "password must contain both letters and nonletters"
            ));
        }
        Ok(())
    }
}
