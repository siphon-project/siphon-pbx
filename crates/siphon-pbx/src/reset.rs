//! `siphon-pbx reset-password`: a forgotten password reset where siphon-pbx runs, for an operator or for
//! a user of one organisation. It reaches the database with the server's own configuration, so whoever
//! can run it could already read the database; a new password gives them nothing they did not have.

use std::cmp::Ordering;
use std::path::PathBuf;

use siphon_pbx_core::accounts::{self, PasswordReset, ResetFor};
use siphon_pbx_core::config::Config;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::hostnames::{self, Hostname};
use siphon_pbx_core::migrate::{latest_version, schema_version};

/// How long to keep trying to reach Postgres: ten seconds, since the server is expected to be running.
const DATABASE_ATTEMPTS: u32 = 5;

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
    let config_file = std::env::var_os("SIPHON_PBX_CONFIG").map(PathBuf::from);
    let config = Config::load(config_file.as_deref(), |name| std::env::var(name).ok())
        .map_err(|error| error.to_string())?;
    let database = Database::new(&config.database).map_err(|error| error.to_string())?;
    database
        .wait_until_reachable(DATABASE_ATTEMPTS)
        .await
        .map_err(|error| format!("cannot reach the database: {error}"))?;
    let schema = {
        let connection = database
            .get()
            .await
            .map_err(|error| format!("cannot reach the database: {error}"))?;
        schema_version(&*connection)
            .await
            .map_err(|error| format!("cannot read the database's schema version: {error}"))?
    };
    if let Some(problem) = schema_problem(schema, latest_version()) {
        return Err(problem);
    }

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

/// Why a reset cannot run against a database at schema `schema`, for a release written for
/// `written_for`; `None` when it can. The command never migrates: that is the server's to do, while
/// no older release is still running.
fn schema_problem(schema: i32, written_for: i32) -> Option<String> {
    match schema.cmp(&written_for) {
        Ordering::Equal => None,
        Ordering::Less => Some(format!(
            "the database is at schema {schema} and this release is written for schema {written_for}: start this release of siphon-pbx once so it migrates the database, then reset the password"
        )),
        Ordering::Greater => Some(format!(
            "the database is at schema {schema}, past this release's schema {written_for}: reset the password with the release that runs against it"
        )),
    }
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
    fn a_reset_runs_only_against_the_schema_its_release_is_written_for() {
        assert_eq!(schema_problem(15, 15), None);
        let behind = schema_problem(12, 15).expect("a problem");
        assert!(behind.contains("schema 12"), "{behind}");
        assert!(behind.contains("start this release"), "{behind}");
        let ahead = schema_problem(16, 15).expect("a problem");
        assert!(ahead.contains("schema 16"), "{ahead}");
        assert!(
            ahead.contains("the release that runs against it"),
            "{ahead}"
        );
    }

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
