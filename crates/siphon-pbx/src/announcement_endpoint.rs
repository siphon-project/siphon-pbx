//! `siphon-pbx announcement-endpoint apply <dir> --as <operator email> [--check]`: set the announcement
//! endpoint the deployment provides for every organisation from a directory, for configuration management.
//! The directory holds `announcement-endpoint.yaml` and the file holding the endpoint's signing secret (see
//! `siphon_pbx_core::announcement_endpoint_apply`).
//!
//! It reaches the database and records its change exactly as `voice-bot apply` does, and reads the master
//! key, since the secret is sealed under it and the stored one is opened to compare. The address is held to
//! the operator's `remote_announcements` address policy, read from
//! `SIPHON_PBX_REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS`, as the console's save holds it. It checks the
//! address only (resolution and admission) and never connects, so it needs no CA file and reads none.
//!
//! The last line it prints is one a playbook can read: `announcement-endpoint: unchanged`, or
//! `announcement-endpoint: changed (<what>)` (`would change` with `--check`). It never prints the secret.

use siphon_pbx_core::announcement_endpoint_apply::{self, Applied, Mode};
use siphon_pbx_core::config::RemoteAnnouncementsConfig;
use siphon_pbx_core::https::Destinations;

use crate::one_shot::{self, ApplyCommand};

/// What `announcement-endpoint apply` was asked to do.
pub type Apply = one_shot::Apply;

/// How `announcement-endpoint apply` is called.
const COMMAND: ApplyCommand = ApplyCommand {
    name: "announcement-endpoint apply",
    operator_variable: "SIPHON_PBX_ANNOUNCEMENT_ENDPOINT_OPERATOR",
    directory: "announcement-endpoint directory",
    file: "announcement-endpoint.yaml",
};

/// The arguments after `announcement-endpoint apply`: a directory, `--as <email>` and optionally `--check`,
/// in any order.
pub fn parse_apply(arguments: &[String]) -> Result<Apply, String> {
    one_shot::parse_apply(&COMMAND, arguments)
}

/// The address policy as the server reads it from the environment, so this accepts an address exactly when
/// the console's save would. Only whether private networks are allowed matters here: the apply resolves and
/// admits an address and never makes a TLS connection, so the trust anchors file is neither needed nor read.
fn destinations_from(lookup: impl Fn(&str) -> Option<String>) -> Result<Destinations, String> {
    let policy =
        RemoteAnnouncementsConfig::from_environment(lookup).map_err(|error| error.to_string())?;
    Destinations::configured(policy.allow_private_networks, None).map_err(|error| error.to_string())
}

fn destinations() -> Result<Destinations, String> {
    destinations_from(|name| std::env::var(name).ok())
}

/// Apply the announcement endpoint: the lines to print when it is done, or why it was not, in which case
/// nothing was written.
pub async fn run(apply: &Apply) -> Result<Vec<String>, String> {
    // The directory first: a refused file is reported without the database being reachable.
    let prepared = announcement_endpoint_apply::prepare(&apply.directory)
        .map_err(|error| error.to_string())?;
    let destinations = destinations()?;
    let key = one_shot::master_key()?;
    let database = one_shot::database_for("apply the announcement endpoint").await?;
    let operator = one_shot::operator(&database, &apply.operator).await?;
    let applied = announcement_endpoint_apply::apply(
        &database,
        &operator,
        key.as_ref(),
        &destinations,
        &prepared,
        apply.mode,
    )
    .await
    .map_err(|error| error.to_string())?;
    Ok(report(&applied, apply.mode))
}

/// What the command prints, the summary a playbook reads last.
pub fn report(applied: &Applied, mode: Mode) -> Vec<String> {
    vec![if applied.changed.is_empty() {
        "announcement-endpoint: unchanged".to_owned()
    } else {
        let verb = match mode {
            Mode::Write => "changed",
            Mode::Check => "would change",
        };
        format!(
            "announcement-endpoint: {verb} ({})",
            applied.changed.join(", ")
        )
    }]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn arguments(text: &[&str]) -> Vec<String> {
        text.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn announcement_endpoint_apply_takes_a_directory_an_operator_and_optionally_a_check_in_any_order()
     {
        assert_eq!(
            parse_apply(&arguments(&[
                "/announcement-endpoint",
                "--as",
                "operator@example.com"
            ])),
            Ok(Apply {
                directory: PathBuf::from("/announcement-endpoint"),
                operator: "operator@example.com".to_owned(),
                mode: Mode::Write,
            })
        );
        assert_eq!(
            parse_apply(&arguments(&[
                "--check",
                "--as",
                "operator@example.com",
                "/announcement-endpoint"
            ])),
            Ok(Apply {
                directory: PathBuf::from("/announcement-endpoint"),
                operator: "operator@example.com".to_owned(),
                mode: Mode::Check,
            })
        );
    }

    #[test]
    fn announcement_endpoint_apply_is_refused_without_an_operator_and_names_its_own_variable() {
        let unset = parse_apply(&arguments(&["/announcement-endpoint", "--as", ""]));
        assert!(
            unset.as_ref().is_err_and(
                |message| message.contains("SIPHON_PBX_ANNOUNCEMENT_ENDPOINT_OPERATOR")
            ),
            "{unset:?}"
        );
        let missing = parse_apply(&arguments(&["/announcement-endpoint"]));
        assert!(
            missing
                .as_ref()
                .is_err_and(|message| message.starts_with("announcement-endpoint apply needs --as")),
            "{missing:?}"
        );
        // The secret is a file the YAML names, never an argument.
        assert!(
            parse_apply(&arguments(&[
                "/announcement-endpoint",
                "--as",
                "operator@example.com",
                "--secret",
                "x"
            ]))
            .is_err()
        );
    }

    #[test]
    fn the_policy_is_built_without_reading_a_trust_anchors_file_and_private_networks_still_apply() {
        use siphon_pbx_core::config::environment::{
            REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS, REMOTE_ANNOUNCEMENTS_TRUST_ANCHORS_FILE,
        };
        let loopback: std::net::IpAddr = "127.0.0.1".parse().expect("address");
        let lookup = |allow: &'static str| {
            move |name: &str| match name {
                REMOTE_ANNOUNCEMENTS_TRUST_ANCHORS_FILE => {
                    Some("/nonexistent/anchors.pem".to_owned())
                }
                REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS => Some(allow.to_owned()),
                _ => None,
            }
        };
        let strict = destinations_from(lookup("false")).expect("built with a missing CA file");
        assert!(!strict.admits(loopback));
        // The positive control: the same environment with private networks allowed admits it.
        let allowed = destinations_from(lookup("true")).expect("built with a missing CA file");
        assert!(allowed.admits(loopback));
    }

    #[test]
    fn the_last_line_says_whether_the_endpoint_changed_and_what() {
        let applied = |changed: &[&'static str]| Applied {
            changed: changed.to_vec(),
            written: !changed.is_empty(),
        };
        assert_eq!(
            report(&applied(&[]), Mode::Write),
            ["announcement-endpoint: unchanged"]
        );
        assert_eq!(
            report(&applied(&["url", "secret"]), Mode::Write),
            ["announcement-endpoint: changed (url, secret)"]
        );
        assert_eq!(
            report(&applied(&["name"]), Mode::Check),
            ["announcement-endpoint: would change (name)"]
        );
    }
}
