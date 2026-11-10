//! `siphon-pbx recording-delivery apply <dir> --as <operator email> [--check]`: set the receiver the deployment
//! provides for every organisation's recorded calls from a directory, for configuration management. The
//! directory holds `recording-delivery.yaml` and the two files holding its secrets (see
//! `siphon_pbx_core::recording_delivery_apply`).
//!
//! It takes its arguments, reaches the database and records its change exactly as `voice-bot apply` does, with
//! the same machinery, and reads the master key, since the secrets are sealed under it and the stored ones are
//! opened to compare.
//!
//! The last line it prints is one a playbook can read: `recording-delivery: unchanged`, or
//! `recording-delivery: changed (<what>)` (`would change` with `--check`). It never prints a secret.

use siphon_pbx_core::recording_delivery_apply::{self, Applied, Mode};

use crate::one_shot::{self, ApplyCommand};

/// What `recording-delivery apply` was asked to do.
pub type Apply = one_shot::Apply;

const COMMAND: ApplyCommand = ApplyCommand {
    name: "recording-delivery apply",
    operator_variable: "SIPHON_PBX_RECORDING_DELIVERY_OPERATOR",
    directory: "recording-delivery directory",
    file: "recording-delivery.yaml",
};

/// The arguments after `recording-delivery apply`: a directory, `--as <email>` and optionally `--check`.
pub fn parse_apply(arguments: &[String]) -> Result<Apply, String> {
    one_shot::parse_apply(&COMMAND, arguments)
}

/// Apply the receiver: the lines to print when it is done, or why it was not, in which case nothing was
/// written.
pub async fn run(apply: &Apply) -> Result<Vec<String>, String> {
    // The private networks as the server reads them, so this accepts an address exactly when the console would.
    let private_networks = one_shot::voice_bot_private_networks()?;
    let prepared = recording_delivery_apply::prepare(&apply.directory, &private_networks)
        .map_err(|error| error.to_string())?;
    let key = one_shot::master_key()?;
    let database = one_shot::database_for("apply the recording receiver").await?;
    let operator = one_shot::operator(&database, &apply.operator).await?;
    let applied =
        recording_delivery_apply::apply(&database, &operator, key.as_ref(), &prepared, apply.mode)
            .await
            .map_err(|error| error.to_string())?;
    Ok(report(&applied, apply.mode))
}

/// What the command prints, the summary a playbook reads last.
pub fn report(applied: &Applied, mode: Mode) -> Vec<String> {
    vec![if applied.changed.is_empty() {
        "recording-delivery: unchanged".to_owned()
    } else {
        let verb = match mode {
            Mode::Write => "changed",
            Mode::Check => "would change",
        };
        format!(
            "recording-delivery: {verb} ({})",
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
    fn recording_delivery_apply_takes_a_directory_an_operator_and_optionally_a_check() {
        assert_eq!(
            parse_apply(&arguments(&[
                "--check",
                "/rd",
                "--as",
                "operator@example.com"
            ])),
            Ok(Apply {
                directory: PathBuf::from("/rd"),
                operator: "operator@example.com".to_owned(),
                mode: Mode::Check,
            })
        );
        let unset = parse_apply(&arguments(&["/rd", "--as", ""]));
        assert!(
            unset
                .as_ref()
                .is_err_and(|message| message.contains("SIPHON_PBX_RECORDING_DELIVERY_OPERATOR")),
            "{unset:?}"
        );
        // A secret is a file the YAML names, never an argument.
        assert!(
            parse_apply(&arguments(&[
                "/rd",
                "--as",
                "o@example.com",
                "--token",
                "x"
            ]))
            .is_err()
        );
    }

    #[test]
    fn the_last_line_says_whether_the_receiver_changed_and_what() {
        let applied = |changed: &[&'static str]| Applied {
            changed: changed.to_vec(),
            written: !changed.is_empty(),
        };
        assert_eq!(
            report(&applied(&[]), Mode::Write),
            ["recording-delivery: unchanged"]
        );
        assert_eq!(
            report(&applied(&["url", "token"]), Mode::Write),
            ["recording-delivery: changed (url, token)"]
        );
        assert_eq!(
            report(&applied(&["signing_secret"]), Mode::Check),
            ["recording-delivery: would change (signing_secret)"]
        );
    }
}
