//! Applying the receiver the operator provides from a directory, for configuration management:
//! `siphon-pbx recording-delivery apply <dir> --as <operator>`.
//!
//! The directory holds `recording-delivery.yaml` and the two files holding the secrets, which the YAML names
//! by a path relative to the directory:
//!
//! ```yaml
//! url: https://receiver.example.com/recordings
//! token_file: token                  # the receiver's Bearer token
//! signing_secret_file: signing-secret   # the key uploads are signed with: at least 32 characters
//! organisations_may_set_their_own: true   # optional: false makes this the only receiver any organisation uses
//! ```
//!
//! **Neither secret is ever a value in the YAML or an argument**, for the reason `voice-bot.yaml`'s is not (see
//! [`crate::voice_bot_apply`]): a file of its own can be written by a secret store with a mode only root reads.
//! **The signing secret is supplied here, not generated**, which is the one difference from setting the
//! receiver in the console: a deployment configured from code keeps its secrets in its own store, and a
//! secret shown once on a terminal would have nowhere to go. Make it with, say, `openssl rand -hex 32`.
//!
//! Everything is checked before anything is written, by the same checks the console's own save goes through
//! ([`crate::recording_delivery::check_url`]), every refusal is named at once, and the change is written in one
//! transaction, so the audit log gains the entries the console would write, under the operator named with
//! `--as`. Applying is idempotent: the stored secrets are opened to compare, and when nothing differs nothing is
//! written and nothing is recorded.

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use crate::apply_directory::{Mode, Refusal};
use crate::apply_directory::{read_inside, refusals_text};
use crate::db::Database;
use crate::error::Error;
use crate::operators::SessionOperator;
use crate::recording_delivery::{self, WantedDeployment};
use crate::seal::MasterKey;
use crate::voice_bots::PrivateNetworks;

/// The file in the directory that describes the receiver.
pub const FILE: &str = "recording-delivery.yaml";
/// The largest `recording-delivery.yaml`, in bytes.
pub const MAX_FILE_BYTES: usize = 16 * 1024;
/// The largest secret file, in bytes.
pub const MAX_SECRET_FILE_BYTES: usize = 4 * 1024;
/// The shortest signing secret accepted, in characters: the key of an HMAC-SHA256.
pub const MIN_SIGNING_SECRET: usize = 32;
const DIRECTORY: &str = "recording-delivery directory";

/// `recording-delivery.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryFile {
    pub url: String,
    pub token_file: String,
    pub signing_secret_file: String,
    #[serde(default)]
    pub organisations_may_set_their_own: Option<bool>,
}

/// Why the receiver was not applied. Whatever the reason, nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("{0}")]
    Unusable(String),
    #[error("the receiver was not applied, and nothing was written:{}", refusals_text(.0))]
    Refused(Vec<Refusal>),
    #[error(transparent)]
    Database(#[from] Error),
}

/// What names a receiver's files and refusals: `recording-delivery apply` and `cdr-delivery apply` read the
/// same file shape from a directory of their own.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Layout {
    /// The YAML file in the directory.
    pub file: &'static str,
    /// The directory as a refusal calls it.
    pub directory: &'static str,
    /// What the file is, as in "is not a recording-delivery file".
    pub noun: &'static str,
}

const LAYOUT: Layout = Layout {
    file: FILE,
    directory: DIRECTORY,
    noun: "recording-delivery",
};

/// Read `text` as `recording-delivery.yaml`. A refusal never repeats what the file holds: only the parser's
/// first line is kept, with every double-quoted value blanked, as `voice-bot.yaml`'s is.
pub fn parse(text: &str) -> Result<DeliveryFile, ApplyError> {
    parse_in(&LAYOUT, text)
}

pub(crate) fn parse_in(layout: &Layout, text: &str) -> Result<DeliveryFile, ApplyError> {
    let file: Option<DeliveryFile> = crate::config::from_yaml(text).map_err(|error| {
        let first = error.to_string();
        let first = first.lines().next().unwrap_or_default();
        let mut kept = String::new();
        let mut quoted = false;
        for character in first.chars() {
            if character == '"' {
                if quoted {
                    kept.push_str("…\"");
                } else {
                    kept.push('"');
                }
                quoted = !quoted;
            } else if !quoted {
                kept.push(character);
            }
        }
        ApplyError::Unusable(format!(
            "{} is not a {} file: {kept}",
            layout.file, layout.noun
        ))
    })?;
    file.ok_or_else(|| {
        ApplyError::Unusable(format!(
            "{} is empty: it needs url, token_file and signing_secret_file",
            layout.file
        ))
    })
}

/// The directory read and checked: what [`apply`] takes. Its `Debug` shows nothing of the secrets.
pub struct Prepared {
    wanted: WantedDeployment,
}

impl std::fmt::Debug for Prepared {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Prepared")
            .field("url", &self.wanted.url)
            .finish_non_exhaustive()
    }
}

/// Read the secret file `relative` from `directory` (called `label` in a refusal): inside the directory,
/// small, text, trimmed and not empty. A refusal names the file and why, never what is in it. Shared with
/// `announcement-endpoint apply`, so every such command reads a secret the same way.
pub(crate) fn read_secret(
    directory: &Path,
    label: &str,
    key: &str,
    relative: &str,
) -> Result<String, Refusal> {
    let refuse = |reason: String| Refusal {
        what: key.to_owned(),
        reason,
    };
    let bytes = read_inside(directory, label, relative, MAX_SECRET_FILE_BYTES).map_err(refuse)?;
    if bytes.len() > MAX_SECRET_FILE_BYTES {
        return Err(refuse(format!(
            "{relative:?} is larger than {} KiB, so it is not a secret",
            MAX_SECRET_FILE_BYTES / 1024
        )));
    }
    let text = String::from_utf8(bytes).map_err(|_| refuse(format!("{relative:?} is not text")))?;
    let text = text.trim().to_owned();
    if text.is_empty() {
        return Err(refuse(format!("{relative:?} holds no secret")));
    }
    Ok(text)
}

/// Read the directory: `recording-delivery.yaml`, then the two secret files it names, and check all of it.
/// Every refusal is gathered, so one run names all of them. `private_networks` is the operator's setting as
/// the server reads it, so this accepts an address exactly when the console's own save would.
pub fn prepare(
    directory: &Path,
    private_networks: &PrivateNetworks,
) -> Result<Prepared, ApplyError> {
    let wanted = prepare_in(&LAYOUT, directory, &|url| {
        recording_delivery::check_url(url, private_networks)
    })?;
    Ok(Prepared { wanted })
}

/// [`prepare`] for any receiver that reads this file shape: `check_url` is the receiver's own address rule.
pub(crate) fn prepare_in(
    layout: &Layout,
    directory: &Path,
    check_url: &dyn Fn(&str) -> crate::error::Result<String>,
) -> Result<WantedDeployment, ApplyError> {
    let directory: PathBuf = directory.canonicalize().map_err(|error| {
        ApplyError::Unusable(format!(
            "cannot open the {} directory {}: {error}",
            layout.noun,
            directory.display()
        ))
    })?;
    let file_name = layout.file;
    let text = read_inside(&directory, layout.directory, file_name, MAX_FILE_BYTES)
        .map_err(ApplyError::Unusable)?;
    if text.len() > MAX_FILE_BYTES {
        return Err(ApplyError::Unusable(format!(
            "{file_name} is larger than {} KiB",
            MAX_FILE_BYTES / 1024
        )));
    }
    let text = String::from_utf8(text)
        .map_err(|_| ApplyError::Unusable(format!("{file_name} is not UTF-8 text")))?;
    let file = parse_in(layout, &text)?;
    let mut refusals = Vec::new();
    let url = match check_url(&file.url) {
        Ok(url) => Some(url),
        Err(error) => {
            refusals.push(Refusal {
                what: "url".to_owned(),
                reason: error.to_string(),
            });
            None
        }
    };
    let token = match read_secret(&directory, layout.directory, "token_file", &file.token_file) {
        Ok(token) => match recording_delivery::check_token(&token) {
            Ok(token) => Some(token),
            Err(error) => {
                refusals.push(Refusal {
                    what: "token_file".to_owned(),
                    reason: error.to_string(),
                });
                None
            }
        },
        Err(refusal) => {
            refusals.push(refusal);
            None
        }
    };
    let signing_secret = match read_secret(
        &directory,
        layout.directory,
        "signing_secret_file",
        &file.signing_secret_file,
    ) {
        Ok(secret)
            if secret.len() < MIN_SIGNING_SECRET
                || !secret.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) =>
        {
            refusals.push(Refusal {
                what: "signing_secret_file".to_owned(),
                reason: format!(
                    "the signing secret must be at least {MIN_SIGNING_SECRET} visible characters with no spaces; make one with `openssl rand -hex 32`"
                ),
            });
            None
        }
        Ok(secret) => Some(secret),
        Err(refusal) => {
            refusals.push(refusal);
            None
        }
    };
    match (url, token, signing_secret) {
        (Some(url), Some(token), Some(signing_secret)) if refusals.is_empty() => {
            Ok(WantedDeployment {
                url,
                token,
                signing_secret,
                organisations_may_set_their_own: file.organisations_may_set_their_own,
            })
        }
        _ => Err(ApplyError::Refused(refusals)),
    }
}

/// What applying did, or with [`Mode::Check`] would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Each key that differed, in the order `url`, `token`, `signing_secret`,
    /// `organisations_may_set_their_own`. Everything on a first apply.
    pub changed: Vec<&'static str>,
    pub written: bool,
}

/// Apply `prepared` to the deployment's receiver, recorded against `by`, in one transaction. Nothing differing
/// writes nothing. `key` is the master key: the secrets are sealed under it and the stored ones opened under it
/// to compare, so without it nothing is applied.
pub async fn apply(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    prepared: &Prepared,
    mode: Mode,
) -> Result<Applied, ApplyError> {
    let applied = recording_delivery::apply_deployment(
        database,
        by,
        key,
        &prepared.wanted,
        mode == Mode::Write,
    )
    .await?;
    Ok(Applied {
        changed: applied.changed,
        written: applied.written,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-recording-delivery-apply-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        directory
    }

    fn write(directory: &Path, name: &str, text: &str) {
        std::fs::write(directory.join(name), text).expect("write");
    }

    const SECRET: &str = "0123456789abcdef0123456789abcdef0123";

    fn refusals(result: Result<Prepared, ApplyError>) -> Vec<Refusal> {
        match result {
            Err(ApplyError::Refused(refusals)) => refusals,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_complete_directory_is_read_and_checked() {
        let directory = scratch("complete");
        write(
            &directory,
            FILE,
            "url: https://receiver.example.com/recordings\ntoken_file: token\nsigning_secret_file: signing\norganisations_may_set_their_own: false\n",
        );
        write(&directory, "token", "token-value\n");
        write(&directory, "signing", &format!("{SECRET}\n"));
        let prepared = prepare(&directory, &PrivateNetworks::none()).expect("prepared");
        assert_eq!(
            prepared.wanted.url,
            "https://receiver.example.com/recordings"
        );
        assert_eq!(prepared.wanted.token, "token-value");
        assert_eq!(prepared.wanted.signing_secret, SECRET);
        assert_eq!(prepared.wanted.organisations_may_set_their_own, Some(false));
        let debug = format!("{prepared:?}");
        assert!(
            !debug.contains("token-value") && !debug.contains(SECRET),
            "{debug}"
        );
    }

    #[test]
    fn every_refusal_is_named_at_once_and_none_repeats_a_secret() {
        let directory = scratch("refused");
        write(
            &directory,
            FILE,
            "url: http://receiver.example.com/in\ntoken_file: token\nsigning_secret_file: signing\n",
        );
        write(&directory, "token", "   \n");
        write(&directory, "signing", "short");
        let refused = refusals(prepare(&directory, &PrivateNetworks::none()));
        let keys: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.what.as_str())
            .collect();
        assert_eq!(keys, ["url", "token_file", "signing_secret_file"]);
        assert!(
            refused
                .iter()
                .all(|refusal| !refusal.reason.contains("short"))
        );
    }

    #[test]
    fn a_secret_file_outside_the_directory_is_refused_and_one_inside_beside_it_is_not() {
        let directory = scratch("outside");
        write(
            &directory,
            FILE,
            "url: https://receiver.example.com/in\ntoken_file: ../token\nsigning_secret_file: signing\n",
        );
        write(&directory, "signing", SECRET);
        let refused = refusals(prepare(&directory, &PrivateNetworks::none()));
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].what, "token_file");
        // Positive control: the same directory with the file named inside it is accepted.
        write(
            &directory,
            FILE,
            "url: https://receiver.example.com/in\ntoken_file: token\nsigning_secret_file: signing\n",
        );
        write(&directory, "token", "t");
        assert!(prepare(&directory, &PrivateNetworks::none()).is_ok());
    }

    #[test]
    fn a_secret_as_a_value_is_not_a_key_and_the_refusal_does_not_repeat_it() {
        let error = parse("url: https://receiver.example.com/in\ntoken: hunter2hunter2\n")
            .expect_err("refused");
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }
}
