//! Applying the voice bot the operator provides from a directory, for configuration management:
//! `siphon-pbx voice-bot apply <dir> --as <operator>`.
//!
//! The directory holds `voice-bot.yaml` and the file holding the bot's secret, which the YAML names by a path
//! relative to the directory:
//!
//! ```yaml
//! name: Receptionist
//! endpoint: wss://bot.example.com/stream
//! secret_file: secret
//! context: organisation    # optional: none, organisation or full
//! organisations_may_add_bots: true   # optional: false makes this the only bot any organisation uses
//! record_new_organisations: true     # optional: new organisations play the notice and record the call
//! recording_notice_file: notice.wav  # optional: the notice, a WAV file checked as a prompt upload is
//! media: bot_turns         # optional: engine_turns, bot_turns or raw
//! audio:                   # optional: the media engine's settings this bot changes from its preset
//!   echo_cancellation: false
//! prepare_url: https://bot.example.com/prepare   # optional: where a call's brief is posted while it rings
//! instance_domain: bots.example.com   # optional: where the bot may ask the media connection to go
//! instance_network:        # optional: or, by IP address, inside these networks (each inside a private network)
//!   - 10.0.0.0/24
//! ```
//!
//! **The secret is never a value in the YAML and never an argument.** A YAML file is templated, diffed and
//! printed by the tools that write it, and an argument is visible to every process on the host; a file of its
//! own can be written by a secret store with a mode only root reads, and is read here and sealed under the
//! master key without ever being printed.
//!
//! Every key is required but three: the file describes the whole bot. The exceptions are
//! `organisations_may_add_bots: true|false`, whether organisations may use voice bots of their own (left out
//! keeps the stored value, on for a bot set for the first time), and
//! `default_flow_for_new_organisations: true|false`, whether an organisation created from then on starts with
//! an inbound flow handing every call to the bot, and `context: none|organisation|full`, how much of each call
//! the bot's brief carries, and `media: engine_turns|bot_turns|raw`, how the media engine treats the bot's
//! audio, and `audio:`, a map of the media engine's settings the bot changes from that preset
//! (`crate::voice_bot_audio`), which replaces the stored settings as a whole: `audio: {}` clears them. Any of
//! them left out keeps the stored value (off, `none`, `engine_turns` and no settings for a bot set for the
//! first time), so a file written before them changes nothing about them. Everything is checked
//! before anything is
//! written, by the checks the console's own save goes through (`deployment_voice_bot::check_each`), and
//! every refusal is named at once; then the change is written in one transaction, exactly as the console
//! writes it, so the audit log gains the same entry under the operator named with `--as`.
//!
//! Applying is idempotent: the request is compared with the bot as it is (the name and the endpoint by their
//! checked values, the secret by opening the stored one), and when nothing differs nothing is written and
//! nothing is recorded.

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use crate::apply_directory::{Mode, Refusal};
use crate::apply_directory::{read_inside, refusals_text};
use crate::call_context::BotContext;
use crate::db::Database;
use crate::deployment_voice_bot::{self, Checked, DeploymentVoiceBotSettings, Field};
use crate::error::Error;
use crate::operators::SessionOperator;
use crate::prompts::{self, StoredAudio};
use crate::seal::MasterKey;
use crate::voice_bot_media::BotMedia;
use crate::voice_bots::{BotSecret, PrivateNetworks};

/// The file in the voice-bot directory that describes the bot.
pub const VOICE_BOT_FILE: &str = "voice-bot.yaml";
/// The largest `voice-bot.yaml`, in bytes: three short keys.
pub const MAX_VOICE_BOT_FILE_BYTES: usize = 16 * 1024;
/// The largest secret file, in bytes. A secret is at most 512 characters; anything far past that is not one.
pub const MAX_SECRET_FILE_BYTES: usize = 4 * 1024;
/// The largest recording notice file, in bytes: the largest prompt, since it is checked as one.
pub const MAX_NOTICE_FILE_BYTES: usize = crate::prompts::MAX_PROMPT_BYTES;
/// What a refusal calls the directory a file must lie inside.
const DIRECTORY: &str = "voice-bot directory";
/// The optional key saying whether a new organisation starts with a flow to the bot, as `changed` names it.
const DEFAULT_FLOW_KEY: &str = "default_flow_for_new_organisations";
/// The optional key saying whether organisations may use bots of their own, as `changed` names it.
const ORGANISATION_BOTS_KEY: &str = "organisations_may_add_bots";
/// The optional key saying whether a new organisation's flow plays the notice and records, as `changed` names it.
const RECORD_KEY: &str = "record_new_organisations";
/// The optional key naming the recording notice's WAV file, as `changed` names it.
const NOTICE_KEY: &str = "recording_notice_file";

/// `voice-bot.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceBotFile {
    pub name: String,
    pub endpoint: String,
    /// The file holding the secret, by a path relative to the directory.
    pub secret_file: String,
    /// Whether a new organisation starts with an inbound flow handing every call to this bot. The one
    /// optional key: left out, the stored value is kept (off for a bot set for the first time), so a file
    /// written before the setting existed applies exactly as it did.
    #[serde(default)]
    pub default_flow_for_new_organisations: Option<bool>,
    /// Whether a new organisation's flow plays the recording notice and records the call before the bot takes
    /// it. Left out, the stored value is kept (off for a bot set for the first time). Refused when no notice
    /// is stored and the directory brings none.
    #[serde(default)]
    pub record_new_organisations: Option<bool>,
    /// The recording notice, a WAV file named by a path relative to the directory, checked as a prompt upload
    /// is. Left out keeps the stored notice; a notice is removed in the console, never by leaving the key out.
    #[serde(default)]
    pub recording_notice_file: Option<String>,
    /// How much of each call the bot's brief carries. Left out keeps the stored setting.
    #[serde(default)]
    pub context: Option<BotContext>,
    /// Whether organisations may use voice bots of their own. False makes this the only bot any organisation
    /// uses. Left out keeps the stored value, which is true for a bot set for the first time.
    #[serde(default)]
    pub organisations_may_add_bots: Option<bool>,
    /// How the media engine treats the bot's audio. Left out keeps the stored setting.
    #[serde(default)]
    pub media: Option<BotMedia>,
    /// The media engine's settings the bot changes from its `media` preset. Left out keeps the stored
    /// settings, and `{}` clears them.
    #[serde(default)]
    pub audio: Option<serde_json::Value>,
    /// Where the call's brief is posted while the caller is still ringing. Left out keeps the stored
    /// address; an empty string clears it.
    #[serde(default)]
    pub prepare_url: Option<String>,
    /// The DNS suffix under which the bot may name the instance that takes the media connection. Left out
    /// keeps the stored one; an empty string clears it.
    #[serde(default)]
    pub instance_domain: Option<String>,
    /// The networks within which the bot may name that instance by IP address, each wholly inside a private
    /// network the deployment names. Left out keeps the stored list; `[]` clears it.
    #[serde(default)]
    pub instance_network: Option<Vec<String>>,
}

/// Why the bot was not applied. Whatever the reason, nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    /// `voice-bot.yaml` could not be read, or is not a voice-bot file.
    #[error("{0}")]
    Unusable(String),
    /// A setting or the secret file was refused.
    #[error("the voice bot was not applied, and nothing was written:{}", refusals_text(.0))]
    Refused(Vec<Refusal>),
    #[error(transparent)]
    Database(#[from] Error),
}

/// Read `text` as `voice-bot.yaml`.
///
/// **A refusal never repeats what the file holds.** The parser's own message quotes the offending line,
/// which is how a secret pasted in as a value under the wrong key would reach a terminal and a CI log; so
/// only its first line is kept, with every double-quoted value in it blanked. The key path and the line and
/// column still say where to look.
pub fn parse(text: &str) -> Result<VoiceBotFile, ApplyError> {
    let file: Option<VoiceBotFile> = crate::config::from_yaml(text).map_err(|error| {
        ApplyError::Unusable(format!(
            "{VOICE_BOT_FILE} is not a voice-bot file: {}",
            without_values(&error.to_string())
        ))
    })?;
    file.ok_or_else(|| {
        ApplyError::Unusable(format!(
            "{VOICE_BOT_FILE} is empty: it needs name, endpoint and secret_file"
        ))
    })
}

/// The first line of a parser message, with each double-quoted value replaced by `"…"`. Field names, which
/// the parser quotes with backticks, are kept: they are what the reader needs.
pub(crate) fn without_values(message: &str) -> String {
    let first = message.lines().next().unwrap_or_default();
    let mut kept = String::with_capacity(first.len());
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
    kept
}

/// `voice-bot.yaml` and its secret, read and checked: what [`apply`] takes. Its `Debug` shows nothing of the
/// secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prepared {
    checked: Checked,
    /// The notice the directory brings, converted for storage.
    notice: Option<StoredAudio>,
}

/// The key of `voice-bot.yaml` a refused field is about.
fn key_of(field: &Field) -> &'static str {
    match field {
        Field::Name => "name",
        Field::Endpoint => "endpoint",
        Field::Secret => "secret_file",
        Field::Audio => "audio",
        Field::PrepareUrl => "prepare_url",
        Field::InstanceDomain => "instance_domain",
        Field::InstanceNetwork => "instance_network",
    }
}

/// Read the voice-bot directory: `voice-bot.yaml`, then the secret file it names, and check the three.
/// Every refusal is gathered, so one run names all of them.
///
/// `private_networks` is the operator's setting as the server reads it
/// ([`crate::config::Config::voice_bot_private_networks`]), so this accepts an endpoint exactly when the
/// console's own save would.
pub fn prepare(
    directory: &Path,
    private_networks: &PrivateNetworks,
) -> Result<Prepared, ApplyError> {
    let directory: PathBuf = directory.canonicalize().map_err(|error| {
        ApplyError::Unusable(format!(
            "cannot open the voice-bot directory {}: {error}",
            directory.display()
        ))
    })?;
    let text = read_inside(
        &directory,
        DIRECTORY,
        VOICE_BOT_FILE,
        MAX_VOICE_BOT_FILE_BYTES,
    )
    .map_err(ApplyError::Unusable)?;
    if text.len() > MAX_VOICE_BOT_FILE_BYTES {
        return Err(ApplyError::Unusable(format!(
            "{VOICE_BOT_FILE} is larger than {} KiB",
            MAX_VOICE_BOT_FILE_BYTES / 1024
        )));
    }
    let text = String::from_utf8(text)
        .map_err(|_| ApplyError::Unusable(format!("{VOICE_BOT_FILE} is not UTF-8 text")))?;
    let file = parse(&text)?;

    let mut refusals = Vec::new();
    // The secret, read and never repeated: a refusal names the file and why, not what is in it.
    let secret = match read_inside(
        &directory,
        DIRECTORY,
        &file.secret_file,
        MAX_SECRET_FILE_BYTES,
    )
    .and_then(|bytes| {
        if bytes.len() > MAX_SECRET_FILE_BYTES {
            return Err(format!(
                "{:?} is larger than {} KiB, so it is not a secret",
                file.secret_file,
                MAX_SECRET_FILE_BYTES / 1024
            ));
        }
        String::from_utf8(bytes).map_err(|_| format!("{:?} is not text", file.secret_file))
    }) {
        Ok(text) if text.trim().is_empty() => {
            refusals.push(Refusal {
                what: "secret_file".to_owned(),
                reason: format!("{:?} holds no secret", file.secret_file),
            });
            None
        }
        Ok(text) => Some(BotSecret::new(text)),
        Err(reason) => {
            refusals.push(Refusal {
                what: "secret_file".to_owned(),
                reason,
            });
            None
        }
    };
    // The notice, read and checked as a prompt upload is, and never repeated: a refusal names the file and why.
    let notice = file.recording_notice_file.as_deref().and_then(|name| {
        match read_inside(&directory, DIRECTORY, name, MAX_NOTICE_FILE_BYTES).and_then(|bytes| {
            prompts::checked_upload(&bytes).map_err(|error| match error {
                Error::Invalid(reason) => format!("{name:?}: {reason}"),
                other => other.to_string(),
            })
        }) {
            Ok(audio) => Some(audio),
            Err(reason) => {
                refusals.push(Refusal {
                    what: NOTICE_KEY.to_owned(),
                    reason,
                });
                None
            }
        }
    });
    let settings = DeploymentVoiceBotSettings {
        name: file.name,
        endpoint: file.endpoint,
        secret,
        default_flow_for_new_organisations: file.default_flow_for_new_organisations,
        record_new_organisations: file.record_new_organisations,
        context: file.context,
        organisations_may_add_bots: file.organisations_may_add_bots,
        media: file.media,
        audio: file.audio,
        prepare_url: file.prepare_url,
        instance_domain: file.instance_domain,
        instance_network: file.instance_network,
    };
    match deployment_voice_bot::check_each(&settings, private_networks) {
        Ok(checked) if refusals.is_empty() => Ok(Prepared { checked, notice }),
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
    /// Each key that differed — `name`, `endpoint`, `secret`, `default_flow_for_new_organisations`,
    /// `context`, `organisations_may_add_bots`, `media`, `audio`, `prepare_url`, `instance_domain`, `instance_network` — in that order; the first three always when no bot was
    /// set, none when the bot already was what the directory describes. The others only when the file names
    /// them and they move the stored value (off, `none`, on and `engine_turns` for a bot not yet set).
    pub changed: Vec<&'static str>,
    /// Whether anything was written: false when nothing differed, and always false with [`Mode::Check`].
    pub written: bool,
}

/// Apply `prepared` to the deployment's voice bot, recording the change against `by`, in one transaction.
/// Nothing differing writes nothing.
///
/// `key` is the master key: the secret is sealed under it, and the stored one is opened under it to tell an
/// unchanged secret from a new one. Without it nothing can be compared, so nothing is applied.
pub async fn apply(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    prepared: &Prepared,
    mode: Mode,
) -> Result<Applied, ApplyError> {
    let wanted = &prepared.checked;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await.map_err(Error::from)?;
    // Held while the bot is compared and written, so a save in the console in between waits rather than
    // being written over by a comparison made before it.
    deployment_voice_bot::lock(&transaction).await?;
    let current = deployment_voice_bot::fetch(&transaction).await?;
    let stored_secret = match &current {
        Some(_) => deployment_voice_bot::stored_secret(&transaction, key).await?,
        None => None,
    };
    let secret_differs = match (&stored_secret, &wanted.secret) {
        (Some(stored), Some(wanted)) => !stored.matches(wanted.expose()),
        (None, _) | (_, None) => true,
    };
    // Left out keeps what is stored, which for a bot not yet set is off: only a value that moves it differs.
    let flow_before = current
        .as_ref()
        .is_some_and(|current| current.default_flow_for_new_organisations);
    let flow_differs = wanted
        .default_flow_for_new_organisations
        .is_some_and(|wanted| wanted != flow_before);
    // The recording setting and the notice: only a value that moves what is stored differs. The notice is
    // compared by its audio as converted for storage, so the same file applied twice is one change.
    let record_before = current
        .as_ref()
        .is_some_and(|current| current.record_new_organisations);
    let record_differs = wanted
        .record_new_organisations
        .is_some_and(|wanted| wanted != record_before);
    let notice_differs = match &prepared.notice {
        Some(notice) => {
            current.is_none()
                || !deployment_voice_bot::recording_notice_is(&transaction, notice).await?
        }
        None => false,
    };
    // Refused here, with `--check` as with a write: the setting needs a notice, the stored one or this one.
    deployment_voice_bot::check_recording(current.as_ref(), wanted, prepared.notice.as_ref())
        .map_err(|_| {
            ApplyError::Refused(vec![Refusal {
                what: RECORD_KEY.to_owned(),
                reason: format!(
                    "the notice every new organisation hears first is missing: name a WAV file with {NOTICE_KEY}, or upload one in the console, before turning this on"
                ),
            }])
        })?;
    // The same for the context, which for a bot not yet set is `none`.
    let stored_context = current
        .as_ref()
        .map_or(BotContext::default(), |current| current.context);
    let context_differs = wanted
        .context
        .is_some_and(|wanted| wanted != stored_context);
    // And whether organisations may add bots, which for a bot not yet set is on.
    let allowed_before = current
        .as_ref()
        .is_none_or(|current| current.organisations_may_add_bots);
    let allowed_differs = wanted
        .organisations_may_add_bots
        .is_some_and(|wanted| wanted != allowed_before);
    // And the media setting, which for a bot not yet set is `engine_turns`.
    let stored_media = current
        .as_ref()
        .map_or(BotMedia::default(), |current| current.media);
    let media_differs = wanted.media.is_some_and(|wanted| wanted != stored_media);
    // And the audio settings, which for a bot not yet set are none. Checked here, under the preset the bot
    // ends up on, so `--check` refuses what writing would refuse rather than reporting a change.
    let stored_audio = current
        .as_ref()
        .map(|current| current.audio)
        .unwrap_or_default();
    let audio_differs = wanted.audio.is_some_and(|wanted| wanted != stored_audio);
    deployment_voice_bot::check_audio(current.as_ref(), wanted).map_err(|error| {
        ApplyError::Refused(vec![Refusal {
            what: "audio".to_owned(),
            reason: error.to_string(),
        }])
    })?;
    // And the two prepare settings, which for a bot not yet set are none: only a value that moves the stored
    // one differs, and clearing differs only where there is something to clear.
    let prepare_url_differs = wanted.prepare_url != deployment_voice_bot::Change::Keep
        && wanted
            .prepare_url
            .applied(current.as_ref().and_then(|bot| bot.prepare_url.as_deref()))
            != current.as_ref().and_then(|bot| bot.prepare_url.clone());
    let instance_domain_differs = wanted.instance_domain != deployment_voice_bot::Change::Keep
        && wanted.instance_domain.applied(
            current
                .as_ref()
                .and_then(|bot| bot.instance_domain.as_deref()),
        ) != current.as_ref().and_then(|bot| bot.instance_domain.clone());
    let instance_network_differs = wanted.instance_network
        != deployment_voice_bot::NetworkChange::Keep
        && wanted.instance_network.applied(
            current
                .as_ref()
                .map_or(&[][..], |bot| bot.instance_network.as_slice()),
        ) != current
            .as_ref()
            .map_or_else(Vec::new, |bot| bot.instance_network.clone());
    let changed: Vec<&'static str> = match &current {
        None => [
            ("name", true),
            ("endpoint", true),
            ("secret", true),
            (DEFAULT_FLOW_KEY, flow_differs),
            (RECORD_KEY, record_differs),
            (NOTICE_KEY, notice_differs),
            ("context", context_differs),
            (ORGANISATION_BOTS_KEY, allowed_differs),
            ("media", media_differs),
            ("audio", audio_differs),
            ("prepare_url", prepare_url_differs),
            ("instance_domain", instance_domain_differs),
            ("instance_network", instance_network_differs),
        ]
        .into_iter()
        .filter(|(_, differs)| *differs)
        .map(|(key, _)| key)
        .collect(),
        Some(current) => [
            ("name", current.name != wanted.name),
            ("endpoint", current.endpoint != wanted.endpoint.as_str()),
            ("secret", secret_differs),
            (DEFAULT_FLOW_KEY, flow_differs),
            (RECORD_KEY, record_differs),
            (NOTICE_KEY, notice_differs),
            ("context", context_differs),
            (ORGANISATION_BOTS_KEY, allowed_differs),
            ("media", media_differs),
            ("audio", audio_differs),
            ("prepare_url", prepare_url_differs),
            ("instance_domain", instance_domain_differs),
            ("instance_network", instance_network_differs),
        ]
        .into_iter()
        .filter(|(_, differs)| *differs)
        .map(|(key, _)| key)
        .collect(),
    };
    if changed.is_empty() || mode == Mode::Check {
        // Dropping the transaction rolls it back: nothing was written to roll back.
        return Ok(Applied {
            changed,
            written: false,
        });
    }
    // An unchanged secret is kept rather than sealed again, so the stored value only moves when it changes.
    let writing = Checked {
        secret: if secret_differs {
            wanted.secret.clone()
        } else {
            None
        },
        ..wanted.clone()
    };
    // An unchanged notice is not written again, so the stored one's time only moves when it changes.
    let notice = if notice_differs {
        prepared.notice.as_ref()
    } else {
        None
    };
    deployment_voice_bot::store(&transaction, by, key, &writing, notice).await?;
    transaction.commit().await.map_err(Error::from)?;
    Ok(Applied {
        changed,
        written: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory of its own under the system's temporary directory.
    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-voice-bot-apply-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        directory
    }

    fn write(directory: &Path, name: &str, bytes: &[u8]) {
        std::fs::write(directory.join(name), bytes).expect("write");
    }

    fn refusals(result: Result<Prepared, ApplyError>) -> Vec<Refusal> {
        match result {
            Err(ApplyError::Refused(refusals)) => refusals,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// The `voice-bot.yaml` the architecture document shows, which is what an operator copies.
    fn documented_voice_bot_file() -> &'static str {
        let document = include_str!("../../../docs/architecture.md");
        document
            .split("```yaml\n")
            .skip(1)
            .filter_map(|block| block.split_once("```").map(|(body, _)| body))
            .find(|body| body.starts_with("name:") && body.contains("secret_file:"))
            .unwrap_or_else(|| panic!("docs/architecture.md shows no voice-bot.yaml"))
    }

    #[test]
    fn the_documented_voice_bot_file_reads_as_written() {
        let file = parse(documented_voice_bot_file()).expect("the documented voice-bot file");
        assert_eq!(file.name, "Receptionist");
        assert_eq!(file.endpoint, "wss://bot.example.com/stream");
        assert_eq!(file.secret_file, "secret");
        assert_eq!(file.context, Some(BotContext::Organisation));
    }

    #[test]
    fn organisations_may_add_bots_is_optional_and_read_when_written() {
        let base =
            "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: secret\n";
        assert_eq!(
            parse(base).expect("without it").organisations_may_add_bots,
            None
        );
        assert_eq!(
            parse(&format!("{base}organisations_may_add_bots: false\n"))
                .expect("off")
                .organisations_may_add_bots,
            Some(false)
        );
        assert_eq!(
            parse(&format!("{base}organisations_may_add_bots: true\n"))
                .expect("on")
                .organisations_may_add_bots,
            Some(true)
        );
    }

    #[test]
    fn context_is_optional_and_takes_only_the_three_settings() {
        let base =
            "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: secret\n";
        // Left out keeps whatever is stored, which is not the same as asking for `none`.
        assert_eq!(parse(base).expect("without context").context, None);
        for (written, expected) in [
            ("none", BotContext::None),
            ("organisation", BotContext::Organisation),
            ("full", BotContext::Full),
        ] {
            let file = parse(&format!("{base}context: {written}\n")).expect(written);
            assert_eq!(file.context, Some(expected), "{written}");
        }
        // A setting that is not one of the three is refused, naming the key, rather than read as `none`.
        match parse(&format!("{base}context: everything\n")) {
            Err(ApplyError::Unusable(message)) => assert!(message.contains("context"), "{message}"),
            other => panic!("an unknown context was taken: {other:?}"),
        }
    }

    #[test]
    fn media_is_optional_and_takes_only_the_three_settings() {
        let base =
            "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: secret\n";
        // Left out keeps whatever is stored, which is not the same as asking for `engine_turns`.
        assert_eq!(parse(base).expect("without media").media, None);
        for (written, expected) in [
            ("engine_turns", BotMedia::EngineTurns),
            ("bot_turns", BotMedia::BotTurns),
            ("raw", BotMedia::Raw),
        ] {
            let file = parse(&format!("{base}media: {written}\n")).expect(written);
            assert_eq!(file.media, Some(expected), "{written}");
        }
        match parse(&format!("{base}media: quiet\n")) {
            Err(ApplyError::Unusable(message)) => assert!(message.contains("media"), "{message}"),
            other => panic!("an unknown media setting was taken: {other:?}"),
        }
    }

    #[test]
    fn the_media_key_reaches_what_is_written() {
        let directory = scratch("media");
        write(&directory, "secret", b"a-long-enough-secret-for-the-bot\n");
        write(
            &directory,
            VOICE_BOT_FILE,
            b"name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: secret\nmedia: bot_turns\n",
        );
        let prepared = prepare(&directory, &PrivateNetworks::none()).expect("prepared");
        assert_eq!(prepared.checked.media, Some(BotMedia::BotTurns));
        // The control: a file without the key leaves it to the stored value.
        write(
            &directory,
            VOICE_BOT_FILE,
            b"name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: secret\n",
        );
        let prepared = prepare(&directory, &PrivateNetworks::none()).expect("prepared");
        assert_eq!(prepared.checked.media, None);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_documented_file_names_a_prepare_url_and_an_instance_domain() {
        let file = parse(documented_voice_bot_file()).expect("the documented voice-bot file");
        assert_eq!(
            file.prepare_url.as_deref(),
            Some("https://bot.example.com/prepare")
        );
        assert_eq!(file.instance_domain.as_deref(), Some("bots.example.com"));
    }

    #[test]
    fn the_documented_file_names_an_instance_network() {
        let file = parse(documented_voice_bot_file()).expect("the documented voice-bot file");
        assert_eq!(file.instance_network, Some(vec!["10.0.0.0/24".to_owned()]));
    }

    #[test]
    fn the_instance_network_key_reaches_what_is_written_and_is_refused_outside_the_private_networks()
     {
        use crate::deployment_voice_bot::NetworkChange;
        let directory = scratch("instance-network");
        write(&directory, "secret", b"a-long-enough-secret-for-the-bot\n");
        let base =
            "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: secret\n";
        let private = PrivateNetworks::parse(&["10.0.0.0/8"]).expect("private networks");
        let prepare_with = |extra: &str| {
            write(
                &directory,
                VOICE_BOT_FILE,
                format!("{base}{extra}").as_bytes(),
            );
            prepare(&directory, &private)
        };
        let set = prepare_with("instance_network: [10.1.0.0/16, '10.2.3.0/24']\n").expect("set");
        assert_eq!(
            set.checked.instance_network,
            NetworkChange::Set(vec!["10.1.0.0/16".to_owned(), "10.2.3.0/24".to_owned()])
        );
        let cleared = prepare_with("instance_network: []\n").expect("cleared");
        assert_eq!(cleared.checked.instance_network, NetworkChange::Clear);
        let kept = prepare_with("").expect("kept");
        assert_eq!(kept.checked.instance_network, NetworkChange::Keep);
        // Refused, by key: outside the private networks, with the same file passing inside them.
        match prepare_with("instance_network: [192.0.2.0/24]\n") {
            Err(ApplyError::Refused(refusals)) => {
                assert_eq!(refusals.len(), 1, "{refusals:?}");
                assert_eq!(refusals[0].what, "instance_network");
                assert!(
                    refusals[0].reason.contains("not inside a private network"),
                    "{refusals:?}"
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_prepare_keys_reach_what_is_written_and_are_checked_by_the_consoles_rules() {
        use crate::deployment_voice_bot::Change;
        let directory = scratch("prepare");
        write(&directory, "secret", b"a-long-enough-secret-for-the-bot\n");
        let base =
            "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: secret\n";
        let with = |extra: &str| format!("{base}{extra}");
        write(
            &directory,
            VOICE_BOT_FILE,
            with(
                "prepare_url: https://bot.example.com/prepare\ninstance_domain: bots.example.com\n",
            )
            .as_bytes(),
        );
        let prepared = prepare(&directory, &PrivateNetworks::none()).expect("prepared");
        assert_eq!(
            prepared.checked.prepare_url,
            Change::Set("https://bot.example.com/prepare".to_owned())
        );
        assert_eq!(
            prepared.checked.instance_domain,
            Change::Set("bots.example.com".to_owned())
        );
        // Empty clears, and left out keeps.
        write(
            &directory,
            VOICE_BOT_FILE,
            with("prepare_url: ''\ninstance_domain: ''\n").as_bytes(),
        );
        let prepared = prepare(&directory, &PrivateNetworks::none()).expect("prepared");
        assert_eq!(prepared.checked.prepare_url, Change::Clear);
        assert_eq!(prepared.checked.instance_domain, Change::Clear);
        write(&directory, VOICE_BOT_FILE, base.as_bytes());
        let prepared = prepare(&directory, &PrivateNetworks::none()).expect("prepared");
        assert_eq!(prepared.checked.prepare_url, Change::Keep);
        assert_eq!(prepared.checked.instance_domain, Change::Keep);
        // Refused by key, as the console refuses them.
        write(
            &directory,
            VOICE_BOT_FILE,
            with("prepare_url: http://bot.example.com/prepare\ninstance_domain: '*.example.com'\n")
                .as_bytes(),
        );
        let refused = refusals(prepare(&directory, &PrivateNetworks::none()));
        let keys: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.what.as_str())
            .collect();
        assert_eq!(keys, ["prepare_url", "instance_domain"]);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_secret_written_into_the_yaml_is_refused_rather_than_read() {
        // The reason the secret is a file: a value in the YAML is templated, diffed and printed by the tools
        // that write it. A `secret` key is therefore not a spelling this accepts.
        // And the refusal does not repeat it, however it was written: the parser quotes the line it refuses,
        // which would print a pasted secret into a terminal and a CI log.
        for text in [
            "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret: hunter2hunter2hunter2\n",
            "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret: \"hunter2hunter2hunter2\"\n",
            "name: Receptionist\nendpoint: [\"hunter2hunter2hunter2\"]\nsecret_file: secret\n",
        ] {
            match parse(text) {
                Err(ApplyError::Unusable(message)) => {
                    assert!(message.contains("line"), "{message}");
                    assert!(
                        !message.contains("hunter2"),
                        "the secret leaks into {message}"
                    );
                }
                other => panic!("{text:?} was taken: {other:?}"),
            }
        }
        // The control: the file naming its secret by path is read.
        assert!(
            parse(
                "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: secret\n"
            )
            .is_ok()
        );
    }

    #[test]
    fn every_key_is_required_and_an_empty_file_says_what_it_needs() {
        for (text, missing) in [
            (
                "endpoint: wss://bot.example.com/stream\nsecret_file: secret\n",
                "name",
            ),
            ("name: Receptionist\nsecret_file: secret\n", "endpoint"),
            (
                "name: Receptionist\nendpoint: wss://bot.example.com/stream\n",
                "secret_file",
            ),
        ] {
            match parse(text) {
                Err(ApplyError::Unusable(message)) => {
                    assert!(message.contains(missing), "{message}")
                }
                other => panic!("{text:?} was taken: {other:?}"),
            }
        }
        match parse("# nothing yet\n") {
            Err(ApplyError::Unusable(message)) => {
                assert!(
                    message.contains("name, endpoint and secret_file"),
                    "{message}"
                );
            }
            other => panic!("an empty file was taken: {other:?}"),
        }
    }

    #[test]
    fn the_secret_is_read_only_from_inside_the_directory_and_never_repeated() {
        let root = scratch("secret");
        let directory = root.join("bot");
        std::fs::create_dir_all(&directory).expect("directory");
        write(&root, "outside", b"a-secret-outside-the-directory");
        std::os::unix::fs::symlink(root.join("outside"), directory.join("link")).expect("link");
        write(&directory, "short", b"tooshortx\n");
        write(&directory, "empty", b"\n");
        write(&directory, "secret", b"a-long-enough-secret-for-the-bot\n");
        let yaml = |secret_file: &str| {
            format!(
                "name: Receptionist\nendpoint: wss://bot.example.com/stream\nsecret_file: {secret_file}\n"
            )
        };
        // The positive control: a secret file inside the directory, with the line ending a tool leaves.
        write(&directory, VOICE_BOT_FILE, yaml("secret").as_bytes());
        let prepared = prepare(&directory, &PrivateNetworks::none()).expect("prepared");
        assert!(
            prepared
                .checked
                .secret
                .as_ref()
                .is_some_and(|secret| secret.matches("a-long-enough-secret-for-the-bot"))
        );
        assert!(!format!("{prepared:?}").contains("a-long-enough-secret"));

        for (path, reason) in [
            ("../outside", "leaves the voice-bot directory"),
            ("link", "through a link"),
            ("missing", "cannot read"),
            ("empty", "holds no secret"),
            ("short", "at least"),
        ] {
            write(&directory, VOICE_BOT_FILE, yaml(path).as_bytes());
            let refused = refusals(prepare(&directory, &PrivateNetworks::none()));
            assert_eq!(refused.len(), 1, "{path}: {refused:?}");
            assert_eq!(refused[0].what, "secret_file");
            assert!(refused[0].reason.contains(reason), "{path}: {}", refused[0]);
            assert!(
                !refused[0].reason.contains("a-secret-outside")
                    && !refused[0].reason.contains("tooshortx"),
                "a secret leaks into {}",
                refused[0]
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn every_bad_key_is_named_at_once() {
        let directory = scratch("bad-keys");
        write(&directory, "secret", b"tooshortx");
        write(
            &directory,
            VOICE_BOT_FILE,
            b"name: \"  \"\nendpoint: ws://bot.example.com/stream\nsecret_file: secret\n",
        );
        let refused = refusals(prepare(&directory, &PrivateNetworks::none()));
        let named: Vec<&str> = refused
            .iter()
            .map(|refusal| refusal.what.as_str())
            .collect();
        assert_eq!(named, ["name", "endpoint", "secret_file"], "{refused:?}");
        assert!(refused[1].reason.contains("clear text"), "{}", refused[1]);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn apply_and_the_console_give_the_same_verdict_on_a_private_address() {
        let directory = scratch("private-networks");
        write(&directory, "secret", b"a-long-enough-secret-for-the-bot\n");
        let named = PrivateNetworks::parse(&["10.20.0.0/16"]).expect("private networks");
        for (endpoint, private_networks, accepted) in [
            ("ws://10.20.30.40:9001/stream", &named, true),
            (
                "ws://10.20.30.40:9001/stream",
                &PrivateNetworks::none(),
                false,
            ),
            ("ws://10.99.0.1:9001/stream", &named, false),
            ("ws://bot.internal.example:9001/stream", &named, false),
            (
                "wss://bot.example.com/stream",
                &PrivateNetworks::none(),
                true,
            ),
        ] {
            write(
                &directory,
                VOICE_BOT_FILE,
                format!("name: Receptionist\nendpoint: {endpoint}\nsecret_file: secret\n")
                    .as_bytes(),
            );
            let applied = prepare(&directory, private_networks);
            let console = deployment_voice_bot::check(
                &DeploymentVoiceBotSettings {
                    name: "Receptionist".to_owned(),
                    endpoint: endpoint.to_owned(),
                    secret: Some(BotSecret::new("a-long-enough-secret-for-the-bot")),
                    default_flow_for_new_organisations: None,
                    record_new_organisations: None,
                    context: None,
                    organisations_may_add_bots: None,
                    media: None,
                    audio: None,
                    prepare_url: None,
                    instance_domain: None,
                    instance_network: None,
                },
                private_networks,
            );
            assert_eq!(applied.is_ok(), accepted, "{endpoint}: {applied:?}");
            assert_eq!(console.is_ok(), accepted, "{endpoint}: {console:?}");
            if let (Err(ApplyError::Refused(refused)), Err(Error::Invalid(reason))) =
                (&applied, &console)
            {
                assert_eq!(refused.len(), 1, "{refused:?}");
                assert_eq!(refused[0].what, "endpoint");
                assert_eq!(&refused[0].reason, reason, "the same words on both paths");
            }
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn voice_bot_yaml_itself_must_be_inside_the_directory() {
        let root = scratch("file-link");
        let directory = root.join("bot");
        std::fs::create_dir_all(&directory).expect("directory");
        write(&root, "elsewhere.yaml", b"name: Receptionist\n");
        std::os::unix::fs::symlink(root.join("elsewhere.yaml"), directory.join(VOICE_BOT_FILE))
            .expect("link");
        assert!(matches!(
            prepare(&directory, &PrivateNetworks::none()),
            Err(ApplyError::Unusable(message)) if message.contains("through a link")
        ));
        let _ = std::fs::remove_dir_all(&root);
    }
}
