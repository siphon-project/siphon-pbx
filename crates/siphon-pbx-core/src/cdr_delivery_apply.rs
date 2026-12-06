//! Applying the receiver the operator provides for call detail records from a directory, for configuration
//! management: `siphon-pbx cdr-delivery apply <dir> --as <operator>`.
//!
//! The directory is [`crate::recording_delivery_apply`]'s, with `cdr-delivery.yaml` in place of
//! `recording-delivery.yaml`, read by the same code (so a secret is only ever a file the YAML names, never a
//! value or an argument, and the signing secret is supplied, not generated):
//!
//! ```yaml
//! url: https://receiver.example.com/cdrs
//! token_file: token                      # the receiver's Bearer token
//! signing_secret_file: signing-secret    # the key records are signed with: at least 32 characters
//! organisations_may_set_their_own: true  # optional: false leaves this the only receiver
//! ```
//!
//! Everything is checked before anything is written, by the same checks the console's own save goes through
//! ([`crate::cdr_delivery::check_url`]), and applying is idempotent: when nothing differs nothing is written
//! and nothing is recorded.

use std::path::Path;

use crate::cdr_delivery;
use crate::db::Database;
use crate::operators::SessionOperator;
use crate::recording_delivery::WantedDeployment;
pub use crate::recording_delivery_apply::{ApplyError, Mode};
use crate::recording_delivery_apply::{Layout, prepare_in};
use crate::seal::MasterKey;
use crate::voice_bots::PrivateNetworks;

/// The file in the directory that describes the receiver.
pub const FILE: &str = "cdr-delivery.yaml";

const LAYOUT: Layout = Layout {
    file: FILE,
    directory: "cdr-delivery directory",
    noun: "cdr-delivery",
};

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

/// Read the directory: `cdr-delivery.yaml`, then the two secret files it names, and check all of it. Every
/// refusal is gathered, so one run names all of them.
pub fn prepare(
    directory: &Path,
    private_networks: &PrivateNetworks,
) -> Result<Prepared, ApplyError> {
    let wanted = prepare_in(&LAYOUT, directory, &|url| {
        cdr_delivery::check_url(url, private_networks)
    })?;
    Ok(Prepared { wanted })
}

/// What applying did, or with [`Mode::Check`] would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Each key that differed, in the order `url`, `token`, `signing_secret`,
    /// `organisations_may_set_their_own`. Everything on a first apply.
    pub changed: Vec<&'static str>,
    pub written: bool,
}

/// Apply `prepared` to the deployment's CDR receiver, recorded against `by`, in one transaction. Nothing
/// differing writes nothing.
pub async fn apply(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    prepared: &Prepared,
    mode: Mode,
) -> Result<Applied, ApplyError> {
    let applied =
        cdr_delivery::apply_deployment(database, by, key, &prepared.wanted, mode == Mode::Write)
            .await?;
    Ok(Applied {
        changed: applied.changed,
        written: applied.written,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-cdr-delivery-apply-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        directory
    }

    const SECRET: &str = "0123456789abcdef0123456789abcdef0123";

    #[test]
    fn a_complete_directory_is_read_with_the_cdr_receivers_own_file_name_and_words() {
        let directory = scratch("complete");
        std::fs::write(
            directory.join(FILE),
            "url: https://receiver.example.com/cdrs\ntoken_file: token\nsigning_secret_file: signing\n",
        )
        .expect("write");
        std::fs::write(directory.join("token"), "token-value\n").expect("write");
        std::fs::write(directory.join("signing"), format!("{SECRET}\n")).expect("write");
        let prepared = prepare(&directory, &PrivateNetworks::none()).expect("prepared");
        assert_eq!(prepared.wanted.url, "https://receiver.example.com/cdrs");
        assert_eq!(prepared.wanted.token, "token-value");
        assert_eq!(prepared.wanted.signing_secret, SECRET);
        let debug = format!("{prepared:?}");
        assert!(
            !debug.contains("token-value") && !debug.contains(SECRET),
            "{debug}"
        );
    }

    #[test]
    fn the_recording_files_name_is_not_accepted_and_a_refusal_says_which_file_is_wanted() {
        let directory = scratch("wrong-file");
        std::fs::write(
            directory.join("recording-delivery.yaml"),
            "url: https://receiver.example.com/cdrs\ntoken_file: token\nsigning_secret_file: signing\n",
        )
        .expect("write");
        let error = prepare(&directory, &PrivateNetworks::none()).expect_err("refused");
        assert!(error.to_string().contains(FILE), "{error}");
    }

    #[test]
    fn every_refusal_is_named_at_once_and_none_repeats_a_secret() {
        let directory = scratch("refused");
        std::fs::write(
            directory.join(FILE),
            "url: http://receiver.example.com/in\ntoken_file: token\nsigning_secret_file: signing\n",
        )
        .expect("write");
        std::fs::write(directory.join("token"), "   \n").expect("write");
        std::fs::write(directory.join("signing"), "short").expect("write");
        let Err(ApplyError::Refused(refused)) = prepare(&directory, &PrivateNetworks::none())
        else {
            panic!("expected a refusal");
        };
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
}
