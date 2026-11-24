//! `siphon-pbx retention apply <dir> --as <operator email> [--check]`: set how long the deployment keeps each
//! kind of data from a directory, for configuration management. The directory holds `retention.yaml`, the
//! whole policy (see `siphon_pbx_core::retention_apply`).
//!
//! It takes its arguments, reaches the database and records its change exactly as `recording-delivery apply`
//! does, with the same machinery. There is no secret in it and so no master key.
//!
//! The last line it prints is one a playbook can read: `retention: unchanged`, or
//! `retention: changed (<what>)` (`would change` with `--check`).

use siphon_pbx_core::retention::Applied;
use siphon_pbx_core::retention_apply::{self, Mode};

use crate::one_shot::{self, ApplyCommand};

/// What `retention apply` was asked to do.
pub type Apply = one_shot::Apply;

const COMMAND: ApplyCommand = ApplyCommand {
    name: "retention apply",
    operator_variable: "SIPHON_PBX_RETENTION_OPERATOR",
    directory: "retention directory",
    file: "retention.yaml",
};

/// The arguments after `retention apply`: a directory, `--as <email>` and optionally `--check`.
pub fn parse_apply(arguments: &[String]) -> Result<Apply, String> {
    one_shot::parse_apply(&COMMAND, arguments)
}

/// Apply the policy: the lines to print when it is done, or why it was not, in which case nothing was written.
pub async fn run(apply: &Apply) -> Result<Vec<String>, String> {
    let prepared = retention_apply::prepare(&apply.directory).map_err(|error| error.to_string())?;
    let database = one_shot::database_for("apply the retention policy").await?;
    let operator = one_shot::operator(&database, &apply.operator).await?;
    let applied = retention_apply::apply(&database, &operator, &prepared, apply.mode)
        .await
        .map_err(|error| error.to_string())?;
    Ok(report(&applied, apply.mode))
}

/// What the command prints, the summary a playbook reads last.
pub fn report(applied: &Applied, mode: Mode) -> Vec<String> {
    vec![if applied.changed.is_empty() {
        "retention: unchanged".to_owned()
    } else {
        let verb = match mode {
            Mode::Write => "changed",
            Mode::Check => "would change",
        };
        format!("retention: {verb} ({})", applied.changed.join(", "))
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
    fn retention_apply_takes_a_directory_an_operator_and_optionally_a_check() {
        assert_eq!(
            parse_apply(&arguments(&[
                "--check",
                "/retention",
                "--as",
                "operator@example.com"
            ])),
            Ok(Apply {
                directory: PathBuf::from("/retention"),
                operator: "operator@example.com".to_owned(),
                mode: Mode::Check,
            })
        );
        let unset = parse_apply(&arguments(&["/retention", "--as", ""]));
        assert!(
            unset
                .as_ref()
                .is_err_and(|message| message.contains("SIPHON_PBX_RETENTION_OPERATOR")),
            "{unset:?}"
        );
    }

    #[test]
    fn the_last_line_says_whether_the_policy_changed_and_what() {
        let applied = |changed: &[&str]| Applied {
            changed: changed.iter().map(|kind| (*kind).to_owned()).collect(),
            written: !changed.is_empty(),
        };
        assert_eq!(report(&applied(&[]), Mode::Write), ["retention: unchanged"]);
        assert_eq!(
            report(&applied(&["recordings", "limits"]), Mode::Write),
            ["retention: changed (recordings, limits)"]
        );
        assert_eq!(
            report(&applied(&["sip_traces"]), Mode::Check),
            ["retention: would change (sip_traces)"]
        );
    }
}
