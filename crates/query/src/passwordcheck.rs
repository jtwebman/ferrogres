//! contrib/passwordcheck/passwordcheck.c `check_password` (without
//! cracklib): the checks run on CREATE/ALTER ROLE ... PASSWORD once the
//! module is LOADed.

use crate::crypt::{PasswordType, get_password_type, verifies};
use errors::{Result, error, sqlstate};

pub(crate) fn check(username: &str, password: &str, min_password_length: i32) -> Result<()> {
    if get_password_type(password) != PasswordType::Plaintext {
        // we can only guess: reject username = password
        if verifies(username, password, username) {
            return Err(error!(
                sqlstate::INVALID_PARAMETER_VALUE,
                "password must not equal user name"
            ));
        }
        return Ok(());
    }
    if (password.len() as i64) < min_password_length as i64 {
        return Err(
            error!(sqlstate::INVALID_PARAMETER_VALUE, "password is too short").detail(
                "Password must be at least \"passwordcheck.min_password_length\" (%d) bytes long.",
                errors::args![min_password_length],
            ),
        );
    }
    if password.contains(username) {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "password must not contain user name"
        ));
    }
    // non-ASCII characters count as non-letters
    let letter = password.bytes().any(|b| b.is_ascii_alphabetic());
    let nonletter = password.bytes().any(|b| !b.is_ascii_alphabetic());
    if !letter || !nonletter {
        return Err(error!(
            sqlstate::INVALID_PARAMETER_VALUE,
            "password must contain both letters and nonletters"
        ));
    }
    Ok(())
}
