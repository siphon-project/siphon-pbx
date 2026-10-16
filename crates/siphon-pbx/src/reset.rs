//! `siphon-pbx reset-password`: a forgotten password reset where siphon-pbx runs, for an operator or for
//! a user of one organisation. It reaches the database with the server's own configuration, so whoever
//! can run it could already read the database; a new password gives them nothing they did not have.

use siphon_pbx_core::accounts::{self, PasswordReset, ResetFor};
use siphon_pbx_core::hostnames::{self, Hostname};

use crate::one_shot;

/// Whose password to reset.
#[derive(Debug)]
pub enum Account {
    /// An operator, by the address they sign in with.
    Operator { email: String },
    /// A user of the organisation that answers on `hostname`, by the address they sign in with there.
    User { hostname: Hostname, email: String },
}

/// Reset `account`'s password with the configuration the server reads (SIPHON_PBX_CONFIG and the
/// environment): what to print when it is done, or why it was not.
pub async fn run(account: &Account) -> Result<String, String> {
    let database = one_shot::database_for("reset the password").await?;

    let reset = match account {
        Account::Operator { email } => {
            accounts::reset_password(&database, ResetFor::Operator { email })
                .await
                .map_err(|error| format!("the password was not reset: {error}"))?
                .ok_or_else(|| format!("no operator signs in with {email}"))?
        }
        Account::User { hostname, email } => {
            let tenant = hostnames::tenant_for(&database, hostname)
                .await
                .map_err(|error| format!("cannot look the organisation up: {error}"))?
                .ok_or_else(|| format!("no organisation answers on {hostname}"))?;
            accounts::reset_password(
                &database,
                ResetFor::User {
                    tenant: &tenant,
                    email,
                },
            )
            .await
            .map_err(|error| format!("the password was not reset: {error}"))?
            .ok_or_else(|| format!("nobody signs in with {email} on {hostname}"))?
        }
    };
    Ok(report(&reset))
}

/// What the command prints: the new password, this once, and what became of the account.
fn report(reset: &PasswordReset) -> String {
    let mut text = format!(
        "The password of {} is now:\n\n    {}\n\nIt is shown this once. Every session of the account has ended. Sign in with this password, then change it in Settings.",
        reset.email, reset.password
    );
    if reset.second_factor {
        text.push_str(
            "\nTwo-step sign-in stays on: signing in still asks for a code from the authenticator app, or a recovery code.",
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_shows_the_password_once_and_says_whether_the_app_is_still_asked_for() {
        let mut reset = PasswordReset {
            email: "admin@example.com".to_owned(),
            password: "abcdefghijkmnpqrstuvwxyz".to_owned(),
            second_factor: false,
        };
        let text = report(&reset);
        assert!(text.contains("admin@example.com"), "{text}");
        assert_eq!(
            text.matches("abcdefghijkmnpqrstuvwxyz").count(),
            1,
            "{text}"
        );
        assert!(
            text.contains("Every session of the account has ended"),
            "{text}"
        );
        assert!(!text.contains("Two-step sign-in"), "{text}");

        reset.second_factor = true;
        assert!(report(&reset).contains("Two-step sign-in stays on"));
    }
}
