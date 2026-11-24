//! Applying the retention policy from a directory, for configuration management:
//! `siphon-pbx retention apply <dir> --as <operator> [--check]`.
//!
//! The directory holds `retention.yaml`, **the whole policy**: a kind it does not list has its rule
//! removed, so the file is what the deployment is set to and nothing is left over from the console.
//!
//! ```yaml
//! kinds:
//!   recordings:
//!     default_days: 90
//!     min_days: 30
//!     max_days: 365
//!     organisations_may_change: true   # optional, false when left out
//! limits:
//!   sip_traces_max_bytes: 10737418240  # optional
//! ```
//!
//! Everything is checked before anything is written, by the checks the console's own save goes through
//! ([`crate::retention::Policy::check`]); every refusal is named at once; the change is written in one
//! transaction, so the audit log gains the entries the console would write under the operator named with
//! `--as`. Applying is idempotent: when nothing differs nothing is written and nothing is recorded. A kind no
//! sweep enforces yet is refused rather than stored, as it is by the API.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

pub use crate::apply_directory::{Mode, Refusal};
use crate::apply_directory::{read_inside, refusals_text};
use crate::db::Database;
use crate::error::Error;
use crate::operators::SessionOperator;
use crate::retention::{self, Kind, Limits, Policy, Rule};

/// The file in the directory that describes the policy.
pub const FILE: &str = "retention.yaml";
/// The largest `retention.yaml`, in bytes.
pub const MAX_FILE_BYTES: usize = 16 * 1024;
const DIRECTORY: &str = "retention directory";

/// `retention.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetentionFile {
    #[serde(default)]
    pub kinds: BTreeMap<String, Rule>,
    #[serde(default)]
    pub limits: Limits,
}

/// Why the policy was not applied. Whatever the reason, nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("{0}")]
    Unusable(String),
    #[error("the retention policy was not applied, and nothing was written:{}", refusals_text(.0))]
    Refused(Vec<Refusal>),
    #[error(transparent)]
    Database(#[from] Error),
}

/// Read `text` as `retention.yaml`. An empty file is refused: it would remove the whole policy, which is
/// written as `kinds: {}`.
pub fn parse(text: &str) -> Result<RetentionFile, ApplyError> {
    let file: Option<RetentionFile> = crate::config::from_yaml(text).map_err(|error| {
        let first = error.to_string();
        ApplyError::Unusable(format!(
            "{FILE} is not a retention file: {}",
            first.lines().next().unwrap_or_default()
        ))
    })?;
    file.ok_or_else(|| {
        ApplyError::Unusable(format!(
            "{FILE} is empty; to remove every rule write `kinds: {{}}`"
        ))
    })
}

/// The directory read and checked: what [`apply`] takes.
#[derive(Debug)]
pub struct Prepared {
    policy: Policy,
}

impl Prepared {
    pub fn policy(&self) -> &Policy {
        &self.policy
    }
}

/// Read the directory and check all of it. Every refusal is gathered, so one run names all of them.
pub fn prepare(directory: &Path) -> Result<Prepared, ApplyError> {
    let directory = directory.canonicalize().map_err(|error| {
        ApplyError::Unusable(format!(
            "cannot open the retention directory {}: {error}",
            directory.display()
        ))
    })?;
    let text =
        read_inside(&directory, DIRECTORY, FILE, MAX_FILE_BYTES).map_err(ApplyError::Unusable)?;
    if text.len() > MAX_FILE_BYTES {
        return Err(ApplyError::Unusable(format!(
            "{FILE} is larger than {} KiB",
            MAX_FILE_BYTES / 1024
        )));
    }
    let text = String::from_utf8(text)
        .map_err(|_| ApplyError::Unusable(format!("{FILE} is not UTF-8 text")))?;
    let file = parse(&text)?;
    let mut refusals = Vec::new();
    let mut policy = Policy {
        rules: BTreeMap::new(),
        limits: file.limits,
    };
    for (name, rule) in &file.kinds {
        let what = format!("kinds.{name}");
        let Some(kind) = Kind::parse(name) else {
            refusals.push(Refusal {
                what,
                reason: "is not a kind of data this deployment keeps".to_owned(),
            });
            continue;
        };
        if let Some(reason) = kind.refusal() {
            refusals.push(Refusal { what, reason });
            continue;
        }
        if let Err(error) = rule.check(kind) {
            refusals.push(Refusal {
                what,
                reason: error.to_string(),
            });
            continue;
        }
        policy.rules.insert(kind, *rule);
    }
    if let Err(error) = policy.limits.check() {
        refusals.push(Refusal {
            what: "limits".to_owned(),
            reason: error.to_string(),
        });
    }
    if refusals.is_empty() {
        Ok(Prepared { policy })
    } else {
        Err(ApplyError::Refused(refusals))
    }
}

/// Apply `prepared` as the deployment's policy, recorded against `by`, in one transaction. With
/// [`Mode::Check`] everything runs and nothing is written.
pub async fn apply(
    database: &Database,
    by: &SessionOperator,
    prepared: &Prepared,
    mode: Mode,
) -> Result<retention::Applied, ApplyError> {
    Ok(retention::apply_policy(database, by, &prepared.policy, mode == Mode::Write).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-retention-apply-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        directory
    }

    fn refusals(result: Result<Prepared, ApplyError>) -> Vec<Refusal> {
        match result {
            Err(ApplyError::Refused(refusals)) => refusals,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_complete_file_is_read_and_checked() {
        let directory = scratch("complete");
        std::fs::write(
            directory.join(FILE),
            "kinds:\n  recordings:\n    default_days: 90\n    min_days: 30\n    max_days: 365\n    organisations_may_change: true\n  sip_traces:\n    default_days: 7\n    min_days: 1\n    max_days: 30\nlimits:\n  sip_traces_max_bytes: 1073741824\n",
        )
        .expect("write");
        let prepared = prepare(&directory).expect("prepared");
        let recordings = prepared.policy().rules[&Kind::Recordings];
        assert_eq!(recordings.default_days, 90);
        assert!(recordings.organisations_may_change);
        assert!(!prepared.policy().rules[&Kind::SipTraces].organisations_may_change);
        assert_eq!(
            prepared.policy().limits.sip_traces_max_bytes,
            Some(1_073_741_824)
        );
    }

    #[test]
    fn every_refusal_is_named_at_once_and_a_kind_nothing_sweeps_is_one() {
        let directory = scratch("refused");
        std::fs::write(
            directory.join(FILE),
            "kinds:\n  recordings:\n    default_days: 500\n    min_days: 30\n    max_days: 365\n  voicemail_heard:\n    default_days: 100\n    min_days: 1\n    max_days: 90\n  nonsense:\n    default_days: 30\n    min_days: 1\n    max_days: 90\n  sip_traces:\n    default_days: 7\n    min_days: 1\n    max_days: 30\n    organisations_may_change: true\nlimits:\n  voicemail_max_messages: 0\n",
        )
        .expect("write");
        let refused = refusals(prepare(&directory));
        let keys: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.what.as_str())
            .collect();
        assert_eq!(
            keys,
            [
                "kinds.nonsense",
                "kinds.recordings",
                "kinds.sip_traces",
                "kinds.voicemail_heard",
                "limits"
            ]
        );
    }

    #[test]
    fn voicemail_windows_and_a_mailbox_cap_are_accepted() {
        let directory = scratch("voicemail");
        std::fs::write(
            directory.join(FILE),
            "kinds:\n  voicemail_heard:\n    default_days: 30\n    min_days: 1\n    max_days: 90\n  voicemail_unheard:\n    default_days: 60\n    min_days: 1\n    max_days: 90\n    organisations_may_change: true\nlimits:\n  voicemail_max_messages: 50\n",
        )
        .expect("write");
        let prepared = prepare(&directory).expect("prepared");
        assert_eq!(prepared.policy().limits.voicemail_max_messages, Some(50));
        assert!(prepared.policy().rules.contains_key(&Kind::VoicemailHeard));
        assert!(
            prepared
                .policy()
                .rules
                .contains_key(&Kind::VoicemailUnheard)
        );
    }

    #[test]
    fn an_empty_file_is_refused_but_an_empty_policy_is_written_out() {
        let directory = scratch("empty");
        std::fs::write(directory.join(FILE), "").expect("write");
        assert!(matches!(prepare(&directory), Err(ApplyError::Unusable(_))));
        // The control: saying so outright is accepted, and removes every rule.
        std::fs::write(directory.join(FILE), "kinds: {}\n").expect("write");
        assert!(
            prepare(&directory)
                .expect("prepared")
                .policy()
                .rules
                .is_empty()
        );
    }

    #[test]
    fn a_key_the_file_does_not_know_is_refused() {
        let error = parse("kinds: {}\nforever: true\n").expect_err("refused");
        assert!(matches!(error, ApplyError::Unusable(_)), "{error}");
    }
}
