//! `siphon-pbx reset-sign-in-methods`: allow every way in again for an organisation that allows its
//! identity provider only, while the provider is down and nobody can sign in. The sibling of
//! `reset-password` for the case a password cannot help, because the organisation refuses passwords.
//!
//! It reaches the database with the server's own configuration, so whoever can run it could already change
//! the setting there; the change is recorded in the organisation's audit log against the operator it names.
//! It changes `methods` and nothing else: the client secret and the group mappings are neither read nor
//! written, and an organisation that does not allow the provider only is left exactly as it was.

use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::hostnames::{self, Hostname};
use siphon_pbx_core::identity_providers;

use crate::one_shot;

/// Which organisation, and the operator the change is recorded against.
#[derive(Debug, PartialEq, Eq)]
pub struct Reset {
    pub hostname: Hostname,
    pub operator: String,
}

/// The arguments after `reset-sign-in-methods`: `--organisation <hostname> --as <operator email>`.
pub fn parse(arguments: &[String]) -> Result<Reset, String> {
    const USAGE: &str = "reset-sign-in-methods takes --organisation <hostname> --as <operator email>, the operator the change is recorded against";
    match arguments {
        [organisation, hostname, as_flag, email]
            if organisation == "--organisation"
                && as_flag == "--as"
                && !hostname.starts_with('-')
                && !email.starts_with('-')
                && !email.trim().is_empty() =>
        {
            Ok(Reset {
                hostname: Hostname::parse(hostname).map_err(|error| {
                    format!("--organisation takes one of the organisation's hostnames: {error}")
                })?,
                operator: email.clone(),
            })
        }
        _ => Err(USAGE.to_owned()),
    }
}

/// What to print, or why nothing was changed.
pub async fn run(reset: &Reset) -> Result<Vec<String>, String> {
    let database = one_shot::database_for("reset the sign-in methods").await?;
    let operator = one_shot::operator(&database, &reset.operator).await?;
    let tenant = hostnames::tenant_for(&database, &reset.hostname)
        .await
        .map_err(|error| format!("cannot look the organisation up: {error}"))?
        .ok_or_else(|| format!("no organisation answers on {}", reset.hostname))?;
    let changed =
        identity_providers::allow_every_way_in(&database, Actor::Operator(&operator), &tenant)
            .await
            .map_err(|error| match error {
                siphon_pbx_core::error::Error::NotFound(_) => format!(
                    "{} has no identity provider, so there is nothing to reset",
                    reset.hostname
                ),
                other => format!("the sign-in methods were not reset: {other}"),
            })?;
    Ok(vec![if changed {
        format!(
            "{} allows every way in again: passwords and passkeys work, and so does the identity provider",
            reset.hostname
        )
    } else {
        format!(
            "{} did not allow its identity provider only, so nothing was changed",
            reset.hostname
        )
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn it_names_the_organisation_and_the_operator_it_is_recorded_against() {
        let parsed = parse(&arguments(&[
            "--organisation",
            "office.example.com",
            "--as",
            "operator@example.com",
        ]))
        .expect("parses");
        assert_eq!(parsed.operator, "operator@example.com");
        assert_eq!(parsed.hostname.to_string(), "office.example.com");
        for refused in [
            &[][..],
            &["--organisation", "office.example.com"],
            &["--as", "operator@example.com"],
            &["--organisation", "--as", "operator@example.com"],
            &["--organisation", "office.example.com", "--as", " "],
            &["--organisation", "office.example.com", "--as", "--x"],
            &[
                "--organisation",
                "not a hostname",
                "--as",
                "operator@example.com",
            ],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }
}
