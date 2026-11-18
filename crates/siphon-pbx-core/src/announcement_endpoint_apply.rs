//! Applying the announcement endpoint the operator provides from a directory, for configuration management:
//! `siphon-pbx announcement-endpoint apply <dir> --as <operator>`.
//!
//! The directory holds `announcement-endpoint.yaml` and the file holding the endpoint's signing secret, which
//! the YAML names by a path relative to the directory:
//!
//! ```yaml
//! name: Weather
//! url: https://audio.example.com/announce
//! signing_secret_file: signing-secret
//! context: organisation    # optional: none, organisation or full
//! organisations_may_add_endpoints: true   # optional: false makes this the only endpoint any organisation uses
//! ```
//!
//! **The secret is never a value in the YAML and never an argument**, for the reasons `voice-bot.yaml`'s is,
//! and unlike the console it is **required**: a deployment that applies its configuration from files holds
//! the secret in its own store, so the receiver and this deployment are given the same one, rather than this
//! deployment making one that is shown once on a terminal nobody reads. It is at least 32 visible characters
//! (`openssl rand -hex 32` makes one), read here and sealed under the master key without ever being printed.
//!
//! `name`, `url` and `signing_secret_file` are required. `context: none|organisation|full` and
//! `organisations_may_add_endpoints: true|false` left out keep the stored value (`full` and on for an endpoint
//! set for the first time). Everything is checked before anything is written, by the checks the console's own
//! save goes through (`deployment_announcement_endpoint::check_each`) and, as the console's save
//! does, against the operator's `remote_announcements` address policy; every refusal is named at once. Then
//! the change is written in one transaction, exactly as the console writes it, so the audit log gains the
//! same entries under the operator named with `--as`.
//!
//! Applying is idempotent: the request is compared with the endpoint as it is (the name and address by their
//! checked values, the secret by opening the stored one), and when nothing differs nothing is written and
//! nothing is recorded.

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use crate::apply_directory::{Mode, Refusal};
use crate::apply_directory::{read_inside, refusals_text};
use crate::call_context::BotContext;
use crate::db::Database;
use crate::deployment_announcement_endpoint::{
    self, Checked, DeploymentAnnouncementEndpointSettings, Field,
};
use crate::error::Error;
use crate::https::Destinations;
use crate::operators::SessionOperator;
use crate::recording_delivery_apply::read_secret;
use crate::seal::MasterKey;

/// The file in the announcement-endpoint directory that describes the endpoint.
pub const ANNOUNCEMENT_ENDPOINT_FILE: &str = "announcement-endpoint.yaml";
/// The largest `announcement-endpoint.yaml`, in bytes: a few short keys.
pub const MAX_ANNOUNCEMENT_ENDPOINT_FILE_BYTES: usize = 16 * 1024;
/// What a refusal calls the directory a file must lie inside.
const DIRECTORY: &str = "announcement-endpoint directory";
const SWITCH_KEY: &str = "organisations_may_add_endpoints";

/// `announcement-endpoint.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnouncementEndpointFile {
    pub name: String,
    pub url: String,
    /// The file holding the signing secret, by a path relative to the directory.
    pub signing_secret_file: String,
    /// How much of each call the endpoint is told. Left out keeps the stored setting.
    #[serde(default)]
    pub context: Option<BotContext>,
    /// Whether organisations may add endpoints of their own. Left out keeps the stored value.
    #[serde(default)]
    pub organisations_may_add_endpoints: Option<bool>,
}

/// Why the endpoint was not applied. Whatever the reason, nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// `announcement-endpoint.yaml` could not be read, or is not an announcement-endpoint file.
    #[error("{0}")]
    Unusable(String),
    /// A setting or the secret file was refused.
    #[error("the announcement endpoint was not applied, and nothing was written:{}", refusals_text(.0))]
    Refused(Vec<Refusal>),
    #[error(transparent)]
    Database(#[from] Error),
}

/// Read `text` as `announcement-endpoint.yaml`. A refusal never repeats what the file holds: only the parser's
/// first line is kept, with every double-quoted value blanked (a secret pasted under the wrong key must not
/// reach a terminal or a CI log).
pub fn parse(text: &str) -> Result<AnnouncementEndpointFile, ApplyError> {
    let file: Option<AnnouncementEndpointFile> =
        crate::config::from_yaml(text).map_err(|error| {
            ApplyError::Unusable(format!(
                "{ANNOUNCEMENT_ENDPOINT_FILE} is not an announcement-endpoint file: {}",
                crate::voice_bot_apply::without_values(&error.to_string())
            ))
        })?;
    file.ok_or_else(|| {
        ApplyError::Unusable(format!(
            "{ANNOUNCEMENT_ENDPOINT_FILE} is empty: it needs name, url and signing_secret_file"
        ))
    })
}

/// The directory read and checked: what [`apply`] takes. Its `Debug` shows nothing of the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    checked: Checked,
}

/// The key of `announcement-endpoint.yaml` a refused field is about.
fn key_of(field: &Field) -> &'static str {
    match field {
        Field::Name => "name",
        Field::Url => "url",
        Field::SigningSecret => "signing_secret_file",
    }
}

/// Read the directory: `announcement-endpoint.yaml`, then the secret file it names, and check both. Every
/// refusal is gathered, so one run names all of them. Only files inside the directory are read.
pub fn prepare(directory: &Path) -> Result<Prepared, ApplyError> {
    let directory: PathBuf = directory.canonicalize().map_err(|error| {
        ApplyError::Unusable(format!(
            "cannot open the announcement-endpoint directory {}: {error}",
            directory.display()
        ))
    })?;
    let text = read_inside(
        &directory,
        DIRECTORY,
        ANNOUNCEMENT_ENDPOINT_FILE,
        MAX_ANNOUNCEMENT_ENDPOINT_FILE_BYTES,
    )
    .map_err(ApplyError::Unusable)?;
    if text.len() > MAX_ANNOUNCEMENT_ENDPOINT_FILE_BYTES {
        return Err(ApplyError::Unusable(format!(
            "{ANNOUNCEMENT_ENDPOINT_FILE} is larger than {} KiB",
            MAX_ANNOUNCEMENT_ENDPOINT_FILE_BYTES / 1024
        )));
    }
    let text = String::from_utf8(text).map_err(|_| {
        ApplyError::Unusable(format!("{ANNOUNCEMENT_ENDPOINT_FILE} is not UTF-8 text"))
    })?;
    let file = parse(&text)?;

    let mut refusals = Vec::new();
    let secret = match read_secret(
        &directory,
        DIRECTORY,
        "signing_secret_file",
        &file.signing_secret_file,
    ) {
        Ok(secret) => Some(secret),
        Err(refusal) => {
            refusals.push(refusal);
            None
        }
    };
    let settings = DeploymentAnnouncementEndpointSettings {
        name: file.name,
        url: file.url,
        signing_secret: secret,
        context: file.context,
        organisations_may_add_endpoints: file.organisations_may_add_endpoints,
    };
    match deployment_announcement_endpoint::check_each(&settings) {
        Ok(checked) if refusals.is_empty() => Ok(Prepared { checked }),
        Ok(_) => Err(ApplyError::Refused(refusals)),
        Err(refused) => {
            refusals.extend(refused.into_iter().map(|(field, error)| Refusal {
                what: key_of(&field).to_owned(),
                reason: match error {
                    Error::Invalid(reason) => reason,
                    other => other.to_string(),
                },
            }));
            Err(ApplyError::Refused(refusals))
        }
    }
}

/// What applying did, or with [`Mode::Check`] would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    /// Each key that differed, in the order `name`, `url`, `secret`, `context`,
    /// `organisations_may_add_endpoints`: the first three always when no endpoint was set, none when it
    /// already was what the directory describes. The last two only when the file names them and they move
    /// the stored value (`full` and on for an endpoint not yet set).
    pub changed: Vec<&'static str>,
    /// Whether anything was written: false when nothing differed, and always false with [`Mode::Check`].
    pub written: bool,
}

/// Apply `prepared` to the deployment's announcement endpoint, recording the change against `by`, in one
/// transaction. Nothing differing writes nothing.
///
/// `destinations` is the operator's `remote_announcements` policy: the address is resolved and refused unless
/// every address it resolves to is admitted, exactly as the console's save does, and before anything is
/// opened. `key` is the master key: the secret is sealed under it, and the stored one is opened under it to
/// tell an unchanged secret from a new one.
pub async fn apply(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    destinations: &Destinations,
    prepared: &Prepared,
    mode: Mode,
) -> Result<Applied, ApplyError> {
    let wanted = &prepared.checked;
    crate::announcement_endpoints::check_destination(&wanted.url, destinations)
        .await
        .map_err(|error| {
            ApplyError::Refused(vec![Refusal {
                what: "url".to_owned(),
                reason: match error {
                    Error::Invalid(reason) => reason,
                    other => other.to_string(),
                },
            }])
        })?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await.map_err(Error::from)?;
    // Held while the endpoint is compared and written, so a save in the console in between waits rather than
    // being written over by a comparison made before it.
    deployment_announcement_endpoint::lock(&transaction).await?;
    let current = deployment_announcement_endpoint::fetch(&transaction).await?;
    let stored_secret = match &current {
        Some(_) => deployment_announcement_endpoint::stored_secret(&transaction, key).await?,
        None => None,
    };
    let secret_differs = match (&stored_secret, &wanted.signing_secret) {
        (Some(stored), Some(wanted)) => {
            !crate::totp::equal_in_constant_time(stored.expose().as_bytes(), wanted.as_bytes())
        }
        (None, _) | (_, None) => true,
    };
    // Left out keeps what is stored, which for an endpoint not yet set is `full` and on.
    let stored_context = current
        .as_ref()
        .map_or(BotContext::Full, |current| current.context);
    let context_differs = wanted
        .context
        .is_some_and(|wanted| wanted != stored_context);
    let allowed_before = current
        .as_ref()
        .is_none_or(|current| current.organisations_may_add_endpoints);
    let allowed_differs = wanted
        .organisations_may_add_endpoints
        .is_some_and(|wanted| wanted != allowed_before);
    let (name_differs, url_differs) = match &current {
        None => (true, true),
        Some(current) => (current.name != wanted.name, current.url != wanted.url),
    };
    let changed: Vec<&'static str> = [
        ("name", name_differs),
        ("url", url_differs),
        ("secret", secret_differs),
        ("context", context_differs),
        (SWITCH_KEY, allowed_differs),
    ]
    .into_iter()
    .filter(|(_, differs)| *differs)
    .map(|(key, _)| key)
    .collect();
    if changed.is_empty() || mode == Mode::Check {
        // Dropping the transaction rolls it back: nothing was written to roll back.
        return Ok(Applied {
            changed,
            written: false,
        });
    }
    // An unchanged secret is kept rather than sealed again, so the stored value only moves when it changes
    // and no rotation is recorded for it.
    let writing = Checked {
        signing_secret: if secret_differs {
            wanted.signing_secret.clone()
        } else {
            None
        },
        ..wanted.clone()
    };
    deployment_announcement_endpoint::store(&transaction, by, key, &writing).await?;
    transaction.commit().await.map_err(Error::from)?;
    Ok(Applied {
        changed,
        written: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    /// A fresh directory of its own under the system's temporary directory.
    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-announcement-endpoint-apply-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        directory
    }

    fn write(directory: &Path, name: &str, bytes: &[u8]) {
        std::fs::write(directory.join(name), bytes).expect("write");
    }

    fn file(secret_file: &str, url: &str) -> String {
        format!("name: Weather\nurl: {url}\nsigning_secret_file: {secret_file}\n")
    }

    fn refusals(result: Result<Prepared, ApplyError>) -> Vec<Refusal> {
        match result {
            Err(ApplyError::Refused(refusals)) => refusals,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// The `announcement-endpoint.yaml` the architecture document shows, which is what an operator copies.
    fn documented_file() -> String {
        let document = include_str!("../../../docs/architecture.md");
        document
            .split("```yaml\n")
            .skip(1)
            .filter_map(|block| block.split_once("```").map(|(body, _)| body))
            // The block sits in a list item, so its lines are indented; the YAML is the same without that.
            .map(|body| {
                body.lines()
                    .map(|line| line.strip_prefix("  ").unwrap_or(line))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .find(|body| body.starts_with("name:") && body.contains("signing_secret_file:"))
            .unwrap_or_else(|| panic!("docs/architecture.md shows no announcement-endpoint.yaml"))
    }

    #[test]
    fn the_documented_file_reads_as_written() {
        let file = parse(&documented_file()).expect("the documented file");
        assert_eq!(file.name, "Weather");
        assert_eq!(file.url, "https://audio.example.com/announce");
        assert_eq!(file.signing_secret_file, "signing-secret");
        assert_eq!(file.context, Some(BotContext::Organisation));
        assert_eq!(file.organisations_may_add_endpoints, Some(true));
    }

    #[test]
    fn an_unknown_key_is_refused_beside_the_known_keys_being_read_and_no_value_is_repeated() {
        let known = parse(&file("secret", "https://audio.example.com/announce")).expect("known");
        assert_eq!(known.context, None);
        assert_eq!(known.organisations_may_add_endpoints, None);
        let pasted = "0123456789abcdef-pasted-secret-value";
        let text = format!(
            "{}signing_secret: \"{pasted}\"\n",
            file("secret", "https://a.example.com")
        );
        match parse(&text) {
            Err(ApplyError::Unusable(message)) => {
                assert!(message.contains("signing_secret"), "{message}");
                assert!(!message.contains(pasted), "{message}");
            }
            other => panic!("an unknown key was taken: {other:?}"),
        }
        // A setting that is not one of the three levels is refused, not read as `none`.
        assert!(
            parse(&format!(
                "{}context: everything\n",
                file("s", "https://a.example.com")
            ))
            .is_err()
        );
    }

    #[test]
    fn a_secret_file_inside_the_directory_is_accepted_and_one_outside_it_is_refused() {
        let directory = scratch("inside");
        write(
            &directory,
            ANNOUNCEMENT_ENDPOINT_FILE,
            file("secret", "https://audio.example.com/announce").as_bytes(),
        );
        write(&directory, "secret", format!("{SECRET}\n").as_bytes());
        assert!(prepare(&directory).is_ok(), "the positive control");

        write(
            &directory,
            ANNOUNCEMENT_ENDPOINT_FILE,
            file("../outside", "https://audio.example.com/announce").as_bytes(),
        );
        let refused = refusals(prepare(&directory));
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].what, "signing_secret_file");

        let outside = scratch("outside");
        write(&outside, "elsewhere", SECRET.as_bytes());
        std::os::unix::fs::symlink(outside.join("elsewhere"), directory.join("linked"))
            .expect("symlink");
        write(
            &directory,
            ANNOUNCEMENT_ENDPOINT_FILE,
            file("linked", "https://audio.example.com/announce").as_bytes(),
        );
        let refused = refusals(prepare(&directory));
        assert!(refused[0].reason.contains("outside"), "{refused:?}");
        let _ = std::fs::remove_dir_all(&directory);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_secret_is_refused_when_empty_or_short_and_accepted_at_thirty_two_characters() {
        let directory = scratch("length");
        write(
            &directory,
            ANNOUNCEMENT_ENDPOINT_FILE,
            file("secret", "https://audio.example.com/announce").as_bytes(),
        );
        write(&directory, "secret", b"  \n");
        let refused = refusals(prepare(&directory));
        assert!(refused[0].reason.contains("holds no secret"), "{refused:?}");

        write(&directory, "secret", &SECRET.as_bytes()[..31]);
        let refused = refusals(prepare(&directory));
        assert_eq!(refused[0].what, "signing_secret_file");
        assert!(refused[0].reason.contains("32"), "{refused:?}");
        assert!(!refused[0].reason.contains(&SECRET[..31]));

        write(&directory, "secret", SECRET.as_bytes());
        assert!(prepare(&directory).is_ok(), "32 characters is the minimum");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_plain_http_address_is_refused_and_every_refusal_is_collected_at_once() {
        let directory = scratch("every");
        write(&directory, "secret", SECRET.as_bytes());
        write(
            &directory,
            ANNOUNCEMENT_ENDPOINT_FILE,
            file("secret", "https://audio.example.com/announce").as_bytes(),
        );
        assert!(prepare(&directory).is_ok(), "the positive control");

        write(
            &directory,
            ANNOUNCEMENT_ENDPOINT_FILE,
            file("secret", "http://audio.example.com/announce").as_bytes(),
        );
        let refused = refusals(prepare(&directory));
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].what, "url");

        write(
            &directory,
            ANNOUNCEMENT_ENDPOINT_FILE,
            "name: \"\"\nurl: http://audio.example.com/announce\nsigning_secret_file: missing\n"
                .as_bytes(),
        );
        let refused = refusals(prepare(&directory));
        let keys: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.what.as_str())
            .collect();
        assert!(keys.contains(&"signing_secret_file"), "{keys:?}");
        assert!(keys.contains(&"url"), "{keys:?}");
        assert!(keys.contains(&"name"), "{keys:?}");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn prepared_shows_nothing_of_the_secret() {
        let directory = scratch("debug");
        write(
            &directory,
            ANNOUNCEMENT_ENDPOINT_FILE,
            file("secret", "https://audio.example.com/announce").as_bytes(),
        );
        write(&directory, "secret", SECRET.as_bytes());
        let prepared = prepare(&directory).expect("prepared");
        assert!(!format!("{prepared:?}").contains(SECRET));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
