//! `siphon-pbx operator reset-second-factor`: take a lost second factor off an account, so it can enrol
//! again. For an operator or for a user of one organisation, as `reset-password` names them.
//!
//! It removes the authenticator app, its recovery codes, any pending sign-in and every passkey, and ends the
//! account's sessions, in one transaction recorded in the audit log against the operator `--as` names (the
//! command line has no account of its own). It reaches the database with the server's own configuration, so
//! whoever can run it could already change the account there. Where a second factor is required and the
//! account's grace is over, its next sign-in is a session that can enrol and do nothing else.

use siphon_pbx_core::hostnames::{self, Hostname};
use siphon_pbx_core::second_factor_policy::{self, ResetFor};

use crate::one_shot;

/// Whose second factor to reset.
#[derive(Debug, PartialEq, Eq)]
pub enum Account {
    /// An operator, by the address they sign in with.
    Operator { email: String },
    /// A user of the organisation that answers on `hostname`, by the address they sign in with there.
    User { hostname: Hostname, email: String },
}

/// Which account, and the operator the change is recorded against.
#[derive(Debug, PartialEq, Eq)]
pub struct Reset {
    pub account: Account,
    pub operator: String,
}

const USAGE: &str = "operator reset-second-factor takes --operator <email> or --organisation <hostname> <email>, and --as <operator email>, the operator the change is recorded against";

/// The arguments after `operator reset-second-factor`: one target and `--as <operator email>`, in any order.
pub fn parse(arguments: &[String]) -> Result<Reset, String> {
    let value = |argument: Option<&String>| {
        argument
            .filter(|value| !value.starts_with('-') && !value.trim().is_empty())
            .cloned()
    };
    let mut account = None;
    let mut operator = None;
    let mut arguments = arguments.iter();
    while let Some(flag) = arguments.next() {
        match flag.as_str() {
            "--as" => {
                if operator
                    .replace(value(arguments.next()).ok_or(USAGE)?)
                    .is_some()
                {
                    return Err(USAGE.to_owned());
                }
            }
            "--operator" => {
                let email = value(arguments.next()).ok_or(USAGE)?;
                if account.replace(Account::Operator { email }).is_some() {
                    return Err(USAGE.to_owned());
                }
            }
            "--organisation" => {
                let hostname = value(arguments.next()).ok_or(USAGE)?;
                let email = value(arguments.next()).ok_or(USAGE)?;
                let hostname = Hostname::parse(&hostname).map_err(|error| {
                    format!("--organisation takes one of the organisation's hostnames: {error}")
                })?;
                if account.replace(Account::User { hostname, email }).is_some() {
                    return Err(USAGE.to_owned());
                }
            }
            _ => return Err(USAGE.to_owned()),
        }
    }
    match (account, operator) {
        (Some(account), Some(operator)) => Ok(Reset { account, operator }),
        _ => Err(USAGE.to_owned()),
    }
}

/// What to print, or why nothing was changed.
pub async fn run(reset: &Reset) -> Result<Vec<String>, String> {
    let database = one_shot::database_for("reset the second factor").await?;
    let operator = one_shot::operator(&database, &reset.operator).await?;
    let (done, name) = match &reset.account {
        Account::Operator { email } => (
            second_factor_policy::reset(&database, &operator, ResetFor::Operator { email })
                .await
                .map_err(|error| format!("the second factor was not reset: {error}"))?,
            format!("operator {email}"),
        ),
        Account::User { hostname, email } => {
            let tenant = hostnames::tenant_for(&database, hostname)
                .await
                .map_err(|error| format!("cannot look the organisation up: {error}"))?
                .ok_or_else(|| format!("no organisation answers on {hostname}"))?;
            (
                second_factor_policy::reset(
                    &database,
                    &operator,
                    ResetFor::User {
                        tenant: &tenant,
                        email,
                    },
                )
                .await
                .map_err(|error| format!("the second factor was not reset: {error}"))?,
                format!("{email} on {hostname}"),
            )
        }
    };
    let done = done.ok_or_else(|| format!("nobody signs in as {name}"))?;
    Ok(vec![format!(
        "The second factor of {} is reset: {}{} removed, and every session of the account has ended. Where a second factor is required, signing in now lets it set one up and nothing else.",
        done.email,
        if done.authenticator_removed {
            "the authenticator app and its recovery codes, "
        } else {
            "no authenticator app was on, "
        },
        match done.passkeys_removed {
            0 => "no passkeys".to_owned(),
            1 => "1 passkey".to_owned(),
            count => format!("{count} passkeys"),
        },
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn it_names_an_operator_or_an_organisations_user_and_the_operator_it_is_recorded_against() {
        let operator = parse(&arguments(&[
            "--operator",
            "lost@example.com",
            "--as",
            "operator@example.com",
        ]))
        .expect("parses");
        assert_eq!(
            operator,
            Reset {
                account: Account::Operator {
                    email: "lost@example.com".to_owned()
                },
                operator: "operator@example.com".to_owned(),
            }
        );
        // Either order, since each part is named.
        let user = parse(&arguments(&[
            "--as",
            "operator@example.com",
            "--organisation",
            "office.example.com",
            "member@example.com",
        ]))
        .expect("parses");
        assert_eq!(user.operator, "operator@example.com");
        match user.account {
            Account::User { hostname, email } => {
                assert_eq!(hostname.to_string(), "office.example.com");
                assert_eq!(email, "member@example.com");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn it_refuses_a_missing_target_a_missing_actor_two_targets_and_a_bad_hostname() {
        for refused in [
            &[][..],
            &["--as", "operator@example.com"],
            &["--operator", "lost@example.com"],
            &["--operator", "--as", "operator@example.com"],
            &["--operator", "lost@example.com", "--as", " "],
            &["--operator", "lost@example.com", "--as", "--x"],
            &[
                "--operator",
                "lost@example.com",
                "--operator",
                "other@example.com",
                "--as",
                "operator@example.com",
            ],
            &[
                "--operator",
                "lost@example.com",
                "--organisation",
                "office.example.com",
                "member@example.com",
                "--as",
                "operator@example.com",
            ],
            &[
                "--organisation",
                "office.example.com",
                "--as",
                "operator@example.com",
            ],
            &[
                "--organisation",
                "not a hostname",
                "member@example.com",
                "--as",
                "operator@example.com",
            ],
            &[
                "--operator",
                "lost@example.com",
                "--as",
                "operator@example.com",
                "--extra",
            ],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }
}
