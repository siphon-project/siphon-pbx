//! The voice bot the deployment's operator provides for every organisation.
//!
//! A deployment whose operator runs one bot for everybody sets it here, once, instead of in each
//! organisation. A voice block that names no bot, in an organisation that has no bot of its own, then
//! reaches it: `siphon_pbx_flow::directory::choose_voice_bot` is the whole of that rule, and the validator,
//! the simulator and the live executor all ask it. An organisation's own bots always come first.
//!
//! **It is not one of the organisation's bots, and nothing an organisation does can reach it as one.** It is
//! in its own table (migration 0055 says why), so no query that reads an organisation's bots can see it; a
//! flow cannot name it; an organisation sees its name and nothing else, never where it is or whether it has
//! a secret.
//!
//! **It is reached at an endpoint and always holds a secret.** A bot this deployment runs itself names the
//! organisation's own AI providers, and a bot serving every organisation has no organisation whose providers
//! it could name. And because it serves every organisation's calls, a secret is not optional: without one
//! anybody who saw a session token could report on that call.
//!
//! **Its sessions are its own.** A session minted for it records its id, so the route a bot reports on opens
//! this bot's secret for it (`authentication`) and nothing else, exactly as it opens an organisation bot's
//! own secret for that bot's sessions. The secret is sealed to this table, this column and this row's id, so
//! a sealed value lifted out of an organisation's bot does not open here.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::call_context::BotContext;
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::password;
use crate::prompts::{self, PromptAudio, StoredAudio};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::voice_bot_audio::{self, AudioSettings};
use crate::voice_bot_media::BotMedia;
use crate::voice_bots::{
    BotSecret, Endpoint, InstanceDomain, InstanceNetwork, PrivateNetworks, Reach, Reached,
    check_bot_endpoint, check_prepare_url, checked_secret,
};
use crate::{VoiceBotId, clean_name};

/// Where the secret is sealed: the table and the column, with the row's id as the row.
const SEALED_TABLE: &str = "deployment_voice_bot";
const SEALED_COLUMN: &str = "secret";

/// The one recording notice the operator uploads, as the operator reads it back: what it measured as when it
/// was converted, never its audio (that is [`recording_notice_audio`]).
///
/// It is copied into each organisation created while `record_new_organisations` is on, as an ordinary prompt
/// of the organisation's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordingNotice {
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    /// As stored, which is 16-bit PCM whatever it was uploaded as.
    pub size_bytes: u64,
    pub updated_at: jiff::Timestamp,
}

/// The bot as the operator reads it back: whether it has a secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeploymentVoiceBot {
    pub id: VoiceBotId,
    pub name: String,
    /// Where the media engine dials it.
    pub endpoint: String,
    /// The host of `endpoint`: where every organisation's callers' voices go, said as a fact.
    pub endpoint_host: String,
    /// Always true: one is required to store it. Said anyway, so the console reads it the way it reads an
    /// organisation's bot.
    pub has_secret: bool,
    /// Whether an organisation created from now on starts with an inbound flow handing every call to this
    /// bot (`crate::new_organisation_flow`). Organisations that already exist are never touched by it.
    pub default_flow_for_new_organisations: bool,
    /// Whether the flow a new organisation starts with plays [`Self::recording_notice`] and records the call
    /// before it reaches this bot (`crate::new_organisation_flow::recording_document`). It only has an
    /// effect while `default_flow_for_new_organisations` is on, and it can only be on while a notice is
    /// stored. Organisations that already exist are never touched by it.
    pub record_new_organisations: bool,
    /// The notice that is played first, while there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_notice: Option<RecordingNotice>,
    /// Whether organisations may use voice bots of their own. Off, this bot is the only one any organisation
    /// uses: every voice block resolves to it, whatever bot it names, and an organisation cannot add one.
    pub organisations_may_add_bots: bool,
    /// How much of each call its brief carries: see [`crate::call_context`]. It serves every organisation,
    /// so `organisation` and `full` tell it the calling organisation's own details on each call.
    pub context: BotContext,
    /// What that setting sends, [`BotContext::sends`], so the console cannot show the setting without it.
    pub context_sends: &'static str,
    /// How the media engine treats the bot's audio: see [`crate::voice_bot_media`].
    pub media: BotMedia,
    /// What that setting does, [`BotMedia::describes`], so the console cannot show the setting without it.
    pub media_describes: &'static str,
    /// The audio settings the bot changes from its `media` preset, each one the engine's own name: see
    /// [`crate::voice_bot_audio`]. `{}` when it changes none.
    pub audio: AudioSettings,
    /// Where the call's brief is posted while the caller is still ringing. Absent when it is told nothing
    /// before the call is answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepare_url: Option<String>,
    /// The DNS suffix under which the bot may name the instance that takes the media connection. Absent
    /// when it may not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_domain: Option<String>,
    /// The networks within which the bot may name that instance by IP address. Absent when it may not.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub instance_network: Vec<String>,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// The bot as an organisation sees it: its name, that it is the operator's, and whether the organisation may
/// use bots of its own beside it.
///
/// **Nothing else, deliberately.** Where it is would tell one organisation where every organisation's callers'
/// audio goes, which is the operator's business; whether it has a secret is always yes and says nothing. Its
/// id is left out too, because nothing an organisation does can name it. Whether organisations may add bots
/// is the one setting shown, because it decides what the organisation's own Voice bots page can do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvidedVoiceBot {
    pub name: String,
    /// Off: this bot is the only one the organisation uses, and it cannot add one of its own.
    pub organisations_may_add_bots: bool,
}

/// The bot as configured, in the console or by `siphon-pbx voice-bot apply`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentVoiceBotSettings {
    pub name: String,
    pub endpoint: String,
    /// Write-only. Required the first time; on a change none (or an empty one) keeps the stored secret.
    #[serde(default)]
    pub secret: Option<BotSecret>,
    /// Whether a new organisation starts with a flow handing every call to this bot. Left out, the stored
    /// value is kept; the first time, left out is off.
    #[serde(default)]
    pub default_flow_for_new_organisations: Option<bool>,
    /// Whether a new organisation's flow plays the operator's recording notice and records the call before
    /// the bot takes it. Left out, the stored value is kept; the first time, left out is off. Refused while
    /// no notice is stored: the notice is uploaded on its own (`set_recording_notice`).
    #[serde(default)]
    pub record_new_organisations: Option<bool>,
    /// How much of each call its brief carries. Absent keeps the stored setting, and is `none` the first
    /// time.
    #[serde(default)]
    pub context: Option<BotContext>,
    /// Whether organisations may use voice bots of their own. Left out, the stored value is kept; the first
    /// time, left out is on, which is what every deployment had before the setting existed.
    #[serde(default)]
    pub organisations_may_add_bots: Option<bool>,
    /// How the media engine treats the bot's audio. Absent keeps the stored setting, and is `engine_turns`
    /// the first time.
    #[serde(default)]
    pub media: Option<BotMedia>,
    /// The audio settings the bot changes from its `media` preset, as one object that replaces what is
    /// stored: absent keeps the stored settings, `{}` clears them, and the first time absent is `{}`. Read by
    /// [`voice_bot_audio::requested`], so a setting the engine does not name, or a value it does not take, is
    /// refused by name.
    #[serde(default)]
    pub audio: Option<serde_json::Value>,
    /// Where the call's brief is posted while the caller is still ringing ([`check_prepare_url`]). Absent
    /// keeps the stored address (none the first time) and an empty string clears it. The bot always has a
    /// secret to sign the post with.
    #[serde(default)]
    pub prepare_url: Option<String>,
    /// The DNS suffix under which the bot may name the instance that takes the media connection
    /// ([`InstanceDomain`]). Absent keeps the stored one and an empty string clears it.
    #[serde(default)]
    pub instance_domain: Option<String>,
    /// The networks within which the bot may name that instance by IP address
    /// ([`crate::voice_bots::InstanceNetwork`]): one to eight CIDRs, each wholly inside a private network
    /// the deployment names. Absent keeps the stored list and an empty list clears it.
    #[serde(default)]
    pub instance_network: Option<Vec<String>>,
}

/// Settings that passed every check. Its `Debug` is safe: [`BotSecret`]'s shows nothing of the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checked {
    pub(crate) name: String,
    pub(crate) endpoint: Endpoint,
    pub(crate) secret: Option<BotSecret>,
    /// `None` keeps what is stored.
    pub(crate) default_flow_for_new_organisations: Option<bool>,
    /// `None` keeps what is stored.
    pub(crate) record_new_organisations: Option<bool>,
    /// `None` keeps the stored setting.
    pub(crate) context: Option<BotContext>,
    /// `None` keeps what is stored, which is on for a bot set for the first time.
    pub(crate) organisations_may_add_bots: Option<bool>,
    /// `None` keeps the stored setting, which is `engine_turns` for a bot set for the first time.
    pub(crate) media: Option<BotMedia>,
    /// `None` keeps the stored settings, which are none for a bot set for the first time. Read and typed;
    /// whether each value is in range under the preset it ends up on is [`check_audio`]'s.
    pub(crate) audio: Option<AudioSettings>,
    /// What the write says about the prepare address: keep, clear or set.
    pub(crate) prepare_url: Change,
    /// What the write says about the instance domain: keep, clear or set.
    pub(crate) instance_domain: Change,
    /// What the write says about the instance network: keep, clear or set (a checked list).
    pub(crate) instance_network: NetworkChange,
}

/// What a write says about the instance network, the list counterpart of [`Change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NetworkChange {
    /// Absent: the stored list stays.
    Keep,
    /// An empty list: the stored list goes.
    Clear,
    /// A checked list.
    Set(Vec<String>),
}

impl NetworkChange {
    /// The list a column holds afterwards, given the one it holds now.
    pub(crate) fn applied(&self, stored: &[String]) -> Vec<String> {
        match self {
            Self::Keep => stored.to_vec(),
            Self::Clear => Vec::new(),
            Self::Set(networks) => networks.clone(),
        }
    }
}

/// What a write says about an optional text setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    /// Absent: the stored value stays.
    Keep,
    /// An empty string: the stored value goes.
    Clear,
    /// A checked value.
    Set(String),
}

impl Change {
    /// The value a column holds afterwards, given the one it holds now.
    pub(crate) fn applied(&self, stored: Option<&str>) -> Option<String> {
        match self {
            Self::Keep => stored.map(str::to_owned),
            Self::Clear => None,
            Self::Set(value) => Some(value.clone()),
        }
    }
}

/// An optional text setting as written, checked by `check` when it says something.
fn changed(given: Option<&str>, check: impl FnOnce(&str) -> Result<String>) -> Result<Change> {
    match given.map(str::trim) {
        None => Ok(Change::Keep),
        Some("") => Ok(Change::Clear),
        Some(value) => check(value).map(Change::Set),
    }
}

/// One setting that was refused, by the field it is about.
#[derive(Debug)]
pub(crate) enum Field {
    Name,
    Endpoint,
    Secret,
    Audio,
    PrepareUrl,
    InstanceDomain,
    InstanceNetwork,
}

/// Check each setting, with the rules an organisation's endpoint bot is held to: a name, an address a
/// caller's voice may cross ([`check_bot_endpoint`]: TLS, loopback written out, or an address written out
/// inside one of the operator's `private_networks`), and a secret long and printable enough to be one.
///
/// Every refusal is gathered, each by its field, so `voice-bot apply` can name all of them at once; the
/// console takes the first. One implementation for both, so the two cannot come to accept different bots.
pub(crate) fn check_each(
    settings: &DeploymentVoiceBotSettings,
    private_networks: &PrivateNetworks,
) -> std::result::Result<Checked, Vec<(Field, Error)>> {
    let mut refused = Vec::new();
    let name = clean_name("voice bot", &settings.name)
        .and_then(|name| {
            if name.chars().any(char::is_control) {
                Err(Error::Invalid(
                    "the voice bot's name cannot hold control characters".to_owned(),
                ))
            } else {
                Ok(name)
            }
        })
        .map_err(|error| refused.push((Field::Name, error)))
        .ok();
    let endpoint = Endpoint::parse(&settings.endpoint)
        .and_then(|endpoint| check_bot_endpoint(&endpoint, private_networks).map(|()| endpoint))
        .map_err(|error| refused.push((Field::Endpoint, error)))
        .ok();
    let secret = checked_secret(settings.secret.as_ref())
        .map_err(|error| refused.push((Field::Secret, error)))
        .ok();
    let audio = voice_bot_audio::requested(settings.audio.as_ref())
        .map_err(|refusal| refused.push((Field::Audio, Error::from(refusal))))
        .ok();
    // The post is signed with the bot's secret, which this bot always has: required the first time.
    let prepare_url = changed(settings.prepare_url.as_deref(), |value| {
        check_prepare_url(value, private_networks, true)
    })
    .map_err(|error| refused.push((Field::PrepareUrl, error)))
    .ok();
    let instance_domain = changed(settings.instance_domain.as_deref(), |value| {
        InstanceDomain::parse(value).map(|domain| domain.as_str().to_owned())
    })
    .map_err(|error| refused.push((Field::InstanceDomain, error)))
    .ok();
    let instance_network = match settings.instance_network.as_deref() {
        None => Ok(NetworkChange::Keep),
        Some([]) => Ok(NetworkChange::Clear),
        Some(given) => InstanceNetwork::parse(given, private_networks)
            .map(|network| NetworkChange::Set(network.to_strings())),
    }
    .map_err(|error| refused.push((Field::InstanceNetwork, error)))
    .ok();
    match (
        name,
        endpoint,
        secret,
        audio,
        prepare_url,
        instance_domain,
        instance_network,
    ) {
        (
            Some(name),
            Some(endpoint),
            Some(secret),
            Some(audio),
            Some(prepare_url),
            Some(instance_domain),
            Some(instance_network),
        ) if refused.is_empty() => Ok(Checked {
            name,
            endpoint,
            secret,
            default_flow_for_new_organisations: settings.default_flow_for_new_organisations,
            record_new_organisations: settings.record_new_organisations,
            context: settings.context,
            organisations_may_add_bots: settings.organisations_may_add_bots,
            media: settings.media,
            audio,
            prepare_url,
            instance_domain,
            instance_network,
        }),
        _ => Err(refused),
    }
}

/// [`check_each`], answering with the first refusal: what the console shows.
pub(crate) fn check(
    settings: &DeploymentVoiceBotSettings,
    private_networks: &PrivateNetworks,
) -> Result<Checked> {
    check_each(settings, private_networks).map_err(|refused| {
        refused.into_iter().next().map_or_else(
            || Error::Invalid("the voice bot was refused".to_owned()),
            |(_, error)| error,
        )
    })
}

const COLUMNS: &str = "id::text, name, endpoint, created_at, updated_at, \
     default_flow_for_new_organisations, context, organisations_may_add_bots, media, audio::text, \
     prepare_url, instance_domain, record_new_organisations, notice_duration_ms, notice_sample_rate, \
     notice_channels, octet_length(notice_audio), notice_updated_at, instance_network::text[]";

fn from_row(row: &Row) -> Result<DeploymentVoiceBot> {
    let context = BotContext::from_stored(row.get(6))?;
    let media = BotMedia::from_stored(row.get(8))?;
    let audio = voice_bot_audio::from_stored(row.get(9))?;
    let endpoint: String = row.get(2);
    let recording_notice = recording_notice_from_row(row)?;
    Ok(DeploymentVoiceBot {
        id: VoiceBotId::new(row.get::<_, String>(0)),
        name: row.get(1),
        // Stored and unparseable: shown as it stands rather than hiding a row nobody could then fix.
        endpoint_host: Endpoint::parse(&endpoint)
            .map_or_else(|_| endpoint.clone(), |parsed| parsed.host().to_owned()),
        endpoint,
        has_secret: true,
        default_flow_for_new_organisations: row.get(5),
        record_new_organisations: row.get(12),
        recording_notice,
        organisations_may_add_bots: row.get(7),
        context,
        context_sends: context.sends(),
        media,
        media_describes: media.describes(),
        audio,
        prepare_url: row.get(10),
        instance_domain: row.get(11),
        instance_network: row.get(18),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(3))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(4))?,
    })
}

/// The notice's columns, which are all there or all null (the table says so).
fn recording_notice_from_row(row: &Row) -> Result<Option<RecordingNotice>> {
    let Some(duration) = row.get::<_, Option<i64>>(13) else {
        return Ok(None);
    };
    let corrupt = |field: &str| Error::Corrupt {
        what: "recording notice",
        reason: format!("{field} out of range"),
    };
    let sample_rate: i32 = row
        .get::<_, Option<i32>>(14)
        .ok_or_else(|| corrupt("sample rate"))?;
    let channels: i16 = row
        .get::<_, Option<i16>>(15)
        .ok_or_else(|| corrupt("channels"))?;
    let size: i32 = row
        .get::<_, Option<i32>>(16)
        .ok_or_else(|| corrupt("size"))?;
    let updated: SystemTime = row
        .get::<_, Option<SystemTime>>(17)
        .ok_or_else(|| corrupt("time"))?;
    Ok(Some(RecordingNotice {
        duration_ms: u64::try_from(duration).map_err(|_| corrupt("duration"))?,
        sample_rate: u32::try_from(sample_rate).map_err(|_| corrupt("sample rate"))?,
        channels: u16::try_from(channels).map_err(|_| corrupt("channels"))?,
        size_bytes: u64::try_from(size).map_err(|_| corrupt("size"))?,
        updated_at: crate::time::timestamp(updated)?,
    }))
}

pub(crate) async fn fetch(client: &impl GenericClient) -> Result<Option<DeploymentVoiceBot>> {
    client
        .query_opt(&format!("SELECT {COLUMNS} FROM deployment_voice_bot"), &[])
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

/// The bot, as the operator reads it, or `None` while none is set.
pub async fn get(database: &Database) -> Result<Option<DeploymentVoiceBot>> {
    let connection = database.get().await?;
    fetch(&*connection).await
}

/// The bot, as an organisation sees it, or `None` while none is set.
pub async fn provided(database: &Database) -> Result<Option<ProvidedVoiceBot>> {
    Ok(get(database).await?.map(|bot| ProvidedVoiceBot {
        name: bot.name,
        organisations_may_add_bots: bot.organisations_may_add_bots,
    }))
}

/// What the directory a flow is validated, simulated and run against needs of the operator's bot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForDirectory {
    /// The bot's id, while one is set. Which bot exists, never where it is: the address is read on the call's
    /// own path, once the flow has settled on it.
    pub id: Option<VoiceBotId>,
    /// Whether organisations may use bots of their own: true while no bot is set, since the setting is a
    /// column of the bot's own row.
    pub organisations_may_add_bots: bool,
}

/// [`ForDirectory`], read in one query so the two halves cannot come from different moments.
pub async fn for_directory(database: &Database) -> Result<ForDirectory> {
    let connection = database.get().await?;
    Ok(connection
        .query_opt(
            "SELECT id::text, organisations_may_add_bots FROM deployment_voice_bot",
            &[],
        )
        .await?
        .map_or(
            ForDirectory {
                id: None,
                organisations_may_add_bots: true,
            },
            |row| ForDirectory {
                id: Some(VoiceBotId::new(row.get::<_, String>(0))),
                organisations_may_add_bots: row.get(1),
            },
        ))
}

/// Refuse, in `client`'s transaction, when the operator lets organisations use only its own bot. Held there
/// (`FOR SHARE`), so the operator cannot turn the setting off between this answer and the organisation's bot
/// being committed: the operator's write waits for it, and a create that starts after it sees the new value.
pub(crate) async fn refuse_unless_organisations_may_add_bots(
    client: &impl GenericClient,
) -> Result<()> {
    let allowed = client
        .query_opt(
            "SELECT organisations_may_add_bots FROM deployment_voice_bot FOR SHARE",
            &[],
        )
        .await?
        .is_none_or(|row| row.get::<_, bool>(0));
    if allowed {
        Ok(())
    } else {
        Err(Error::OrganisationBotsNotAllowed)
    }
}

/// The key the secret is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so the voice bot's secret cannot be stored or read: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

fn seal_secret(key: &MasterKey, id: &str, secret: &BotSecret) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id),
        secret.expose().as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

fn open_secret(key: &MasterKey, id: &str, sealed: &[u8]) -> Result<BotSecret> {
    let opened = seal::open(key, &Context::new(SEALED_TABLE, SEALED_COLUMN, id), sealed).map_err(
        |error| Error::Corrupt {
            what: "voice bot secret",
            reason: format!("it will not open: {error}"),
        },
    )?;
    String::from_utf8(opened)
        .map(BotSecret::new)
        .map_err(|_| Error::Corrupt {
            what: "voice bot secret",
            reason: "it is not text".to_owned(),
        })
}

/// Take the bot for writing, so the console and `voice-bot apply` cannot write over each other's change
/// with a comparison made before it. Held to the end of the transaction; readers are not held up.
pub(crate) async fn lock(client: &impl GenericClient) -> Result<()> {
    client
        .execute(
            "LOCK TABLE deployment_voice_bot IN SHARE ROW EXCLUSIVE MODE",
            &[],
        )
        .await?;
    Ok(())
}

/// The stored secret, opened, or `None` while no bot is set. For `voice-bot apply`, which compares the
/// secret it was given with the one stored so an unchanged one is not written again.
pub(crate) async fn stored_secret(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
) -> Result<Option<BotSecret>> {
    let Some(row) = client
        .query_opt("SELECT id::text, secret FROM deployment_voice_bot", &[])
        .await?
    else {
        return Ok(None);
    };
    let id: String = row.get(0);
    let sealed: Vec<u8> = row.get(1);
    open_secret(sealing_key(key)?, &id, &sealed).map(Some)
}

/// Refuse audio settings the media engine would not run, under the preset the bot ends up on: the write's
/// own `media` and `audio` where it names them, the stored ones where it leaves them out. Checked against the
/// two together because one rule (the canceller's posture) turns on both, so changing the preset alone can
/// make stored settings unrunnable, and that change is refused with the setting named.
pub(crate) fn check_audio(current: Option<&DeploymentVoiceBot>, checked: &Checked) -> Result<()> {
    let media = checked
        .media
        .or(current.map(|bot| bot.media))
        .unwrap_or_default();
    let audio = checked
        .audio
        .or(current.map(|bot| bot.audio))
        .unwrap_or_default();
    voice_bot_audio::check(media, &audio)?;
    Ok(())
}

/// Write `checked` in `client`'s transaction, which must already hold [`lock`]: the bot set for the first
/// time, which needs a secret, or changed, which keeps the stored secret when none is given. Recorded in the
/// machine's own audit log against the operator.
pub(crate) async fn store(
    client: &impl GenericClient,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    checked: &Checked,
    notice: Option<&StoredAudio>,
) -> Result<DeploymentVoiceBot> {
    let current = fetch(client).await?;
    check_audio(current.as_ref(), checked)?;
    check_recording(current.as_ref(), checked, notice)?;
    let prepare_url = checked
        .prepare_url
        .applied(current.as_ref().and_then(|bot| bot.prepare_url.as_deref()));
    let instance_domain = checked.instance_domain.applied(
        current
            .as_ref()
            .and_then(|bot| bot.instance_domain.as_deref()),
    );
    let instance_network = checked.instance_network.applied(
        current
            .as_ref()
            .map_or(&[][..], |bot| bot.instance_network.as_slice()),
    );
    let stored: Option<(String, bool, bool)> = client
        .query_opt(
            "SELECT id::text, default_flow_for_new_organisations, organisations_may_add_bots
             FROM deployment_voice_bot",
            &[],
        )
        .await?
        .map(|row| (row.get(0), row.get(1), row.get(2)));
    let record_before = current
        .as_ref()
        .is_some_and(|bot| bot.record_new_organisations);
    // The notice's columns, which an upload sets and nothing else touches: all null when none is given.
    let notice_columns = notice.map(|audio| NoticeColumns {
        duration_ms: audio.duration_ms,
        sample_rate: audio.sample_rate,
        channels: audio.channels,
        audio: audio.audio.as_slice(),
    });
    // What the setting was before this write: off while there was no bot, since a new row starts off.
    let flow_before = stored.as_ref().is_some_and(|(_, flow, _)| *flow);
    // And whether organisations could add bots: yes while there was no bot, as a new row starts.
    let allowed_before = stored.as_ref().is_none_or(|(_, _, allowed)| *allowed);
    match stored {
        Some((id, _, _)) => {
            let sealed = checked
                .secret
                .as_ref()
                .map(|secret| seal_secret(sealing_key(key)?, &id, secret))
                .transpose()?;
            client
                .execute(
                    "UPDATE deployment_voice_bot SET name = $1, endpoint = $2,
                         secret = COALESCE($3::bytea, secret),
                         default_flow_for_new_organisations =
                             COALESCE($4::boolean, default_flow_for_new_organisations),
                         context = COALESCE($5, context),
                         organisations_may_add_bots =
                             COALESCE($6::boolean, organisations_may_add_bots),
                         media = COALESCE($7, media),
                         audio = COALESCE($8::text::jsonb, audio),
                         prepare_url = $9, instance_domain = $10,
                         record_new_organisations =
                             COALESCE($11::boolean, record_new_organisations),
                         notice_audio = COALESCE($12::bytea, notice_audio),
                         notice_duration_ms = COALESCE($13::bigint, notice_duration_ms),
                         notice_sample_rate = COALESCE($14::integer, notice_sample_rate),
                         notice_channels = COALESCE($15::smallint, notice_channels),
                         instance_network = $16::text[]::cidr[],
                         notice_updated_at = CASE WHEN $12::bytea IS NULL THEN notice_updated_at
                                                  ELSE now() END,
                         updated_at = now()",
                    &[
                        &checked.name,
                        &checked.endpoint.as_str(),
                        &sealed,
                        &checked.default_flow_for_new_organisations,
                        &checked.context.map(BotContext::as_str),
                        &checked.organisations_may_add_bots,
                        &checked.media.map(BotMedia::as_str),
                        &checked.audio.map(|audio| audio.to_json().to_string()),
                        &prepare_url,
                        &instance_domain,
                        &checked.record_new_organisations,
                        &notice_columns.as_ref().map(|columns| columns.audio),
                        &notice_columns.as_ref().map(|columns| columns.duration_ms),
                        &notice_columns.as_ref().map(|columns| columns.sample_rate),
                        &notice_columns.as_ref().map(|columns| columns.channels),
                        &instance_network,
                    ],
                )
                .await?;
        }
        None => {
            let Some(secret) = &checked.secret else {
                return Err(Error::Invalid(
                    "the voice bot every organisation may reach needs a secret: it is the whole of what tells its reports from a stranger's, on every organisation's calls".to_owned(),
                ));
            };
            // The id comes first: the secret is sealed to the row it is stored in.
            let id: String = client
                .query_one("SELECT gen_random_uuid()::text", &[])
                .await?
                .get(0);
            let sealed = seal_secret(sealing_key(key)?, &id, secret)?;
            client
                .execute(
                    "INSERT INTO deployment_voice_bot
                         (id, name, endpoint, secret, default_flow_for_new_organisations, context,
                          organisations_may_add_bots, media, audio, prepare_url, instance_domain,
                          record_new_organisations, notice_audio, notice_duration_ms,
                          notice_sample_rate, notice_channels, notice_updated_at, instance_network)
                     VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7, $8, $9::text::jsonb, $10, $11,
                             $12, $13::bytea, $14::bigint, $15::integer, $16::smallint,
                             CASE WHEN $13::bytea IS NULL THEN NULL ELSE now() END,
                             $17::text[]::cidr[])",
                    &[
                        &id,
                        &checked.name,
                        &checked.endpoint.as_str(),
                        &sealed,
                        &checked.default_flow_for_new_organisations.unwrap_or(false),
                        &checked.context.unwrap_or_default().as_str(),
                        &checked.organisations_may_add_bots.unwrap_or(true),
                        &checked.media.unwrap_or_default().as_str(),
                        &checked.audio.unwrap_or_default().to_json().to_string(),
                        &prepare_url,
                        &instance_domain,
                        &checked.record_new_organisations.unwrap_or(false),
                        &notice_columns.as_ref().map(|columns| columns.audio),
                        &notice_columns.as_ref().map(|columns| columns.duration_ms),
                        &notice_columns.as_ref().map(|columns| columns.sample_rate),
                        &notice_columns.as_ref().map(|columns| columns.channels),
                        &instance_network,
                    ],
                )
                .await?;
        }
    }
    let bot = fetch(client)
        .await?
        .ok_or(Error::NotFound("deployment voice bot"))?;
    audit::record(
        client,
        None,
        Actor::Operator(by),
        "deployment_voice_bot.set",
        &bot.name,
    )
    .await?;
    // Its own entry, because it changes what every organisation created from now on starts with, which is a
    // different thing from changing the bot.
    if bot.default_flow_for_new_organisations != flow_before {
        audit::record(
            client,
            None,
            Actor::Operator(by),
            "deployment_voice_bot.default_flow_for_new_organisations",
            if bot.default_flow_for_new_organisations {
                "on"
            } else {
                "off"
            },
        )
        .await?;
    }
    // Its own entry: it changes what every organisation created from now on starts with, and what its
    // callers are told and recorded under.
    if bot.record_new_organisations != record_before {
        audit::record(
            client,
            None,
            Actor::Operator(by),
            "deployment_voice_bot.record_new_organisations",
            if bot.record_new_organisations {
                "on"
            } else {
                "off"
            },
        )
        .await?;
    }
    if notice.is_some() {
        audit::record(
            client,
            None,
            Actor::Operator(by),
            "deployment_voice_bot.recording_notice_set",
            &bot.name,
        )
        .await?;
    }
    // Its own entry too: it decides which bot every organisation's calls reach.
    if bot.organisations_may_add_bots != allowed_before {
        audit::record(
            client,
            None,
            Actor::Operator(by),
            "deployment_voice_bot.organisations_may_add_bots",
            if bot.organisations_may_add_bots {
                "on"
            } else {
                "off"
            },
        )
        .await?;
    }
    Ok(bot)
}

/// The notice's columns as an upload writes them.
struct NoticeColumns<'a> {
    duration_ms: i64,
    sample_rate: i32,
    channels: i16,
    audio: &'a [u8],
}

/// Refuse the setting being on with no notice to play, with what was said and what is stored together: the
/// notice an upload brings with it counts, the stored one counts, and nothing else does. The table refuses
/// the same combination (migration 0113), so this is only what says it by name.
pub(crate) fn check_recording(
    current: Option<&DeploymentVoiceBot>,
    checked: &Checked,
    notice: Option<&StoredAudio>,
) -> Result<()> {
    let on = checked
        .record_new_organisations
        .or(current.map(|bot| bot.record_new_organisations))
        .unwrap_or(false);
    let has_notice = notice.is_some() || current.is_some_and(|bot| bot.recording_notice.is_some());
    if on && !has_notice {
        Err(Error::RecordingNoticeMissing)
    } else {
        Ok(())
    }
}

/// Store the operator's recording notice, or replace it, in one transaction.
///
/// **Checked exactly as a prompt's upload is** (`prompts::checked_upload`): the same size limit, the same
/// WAV rules, the same conversion to 16-bit PCM, so a notice the operator can store is one every
/// organisation can play. An upload that is refused changes nothing. Refused (`Error::Conflict`) while no bot
/// is set, since the notice is a column of the bot's row and has nowhere to go without it.
pub async fn set_recording_notice(
    database: &Database,
    by: &SessionOperator,
    upload: &[u8],
) -> Result<DeploymentVoiceBot> {
    let audio = prompts::checked_upload(upload)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock(&transaction).await?;
    let name: String = transaction
        .query_opt(
            "UPDATE deployment_voice_bot
             SET notice_audio = $1, notice_duration_ms = $2, notice_sample_rate = $3,
                 notice_channels = $4, notice_updated_at = now(), updated_at = now()
             RETURNING name",
            &[
                &audio.audio,
                &audio.duration_ms,
                &audio.sample_rate,
                &audio.channels,
            ],
        )
        .await?
        .ok_or_else(|| {
            Error::Conflict(
                "this deployment has no voice bot, so there is nothing to attach a recording notice to: set the voice bot first"
                    .to_owned(),
            )
        })?
        .get(0);
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_voice_bot.recording_notice_set",
        &name,
    )
    .await?;
    let bot = fetch(&transaction)
        .await?
        .ok_or(Error::NotFound("deployment voice bot"))?;
    transaction.commit().await?;
    Ok(bot)
}

/// Remove the recording notice.
///
/// **Refused (`Error::Conflict`, with the way out) while `record_new_organisations` is on**, rather than
/// quietly switching it off: the operator who removes the notice may not have meant to stop recording, and the
/// one who did can turn the setting off in the same breath. `Error::NotFound` when there is none.
pub async fn clear_recording_notice(
    database: &Database,
    by: &SessionOperator,
) -> Result<DeploymentVoiceBot> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock(&transaction).await?;
    let Some(current) = fetch(&transaction).await? else {
        return Err(Error::NotFound("recording notice"));
    };
    if current.recording_notice.is_none() {
        return Err(Error::NotFound("recording notice"));
    }
    if current.record_new_organisations {
        return Err(Error::Conflict(
            "new organisations are set to be recorded, which needs the notice: turn \u{201c}record calls of new organisations\u{201d} off before removing it"
                .to_owned(),
        ));
    }
    if crate::default_flow_template::fetch(&transaction)
        .await?
        .is_some_and(|template| crate::default_flow_template::uses_notice(&template.document))
    {
        return Err(Error::NoticeUsedByDefaultFlowTemplate);
    }
    transaction
        .execute(
            "UPDATE deployment_voice_bot
             SET notice_audio = NULL, notice_duration_ms = NULL, notice_sample_rate = NULL,
                 notice_channels = NULL, notice_updated_at = NULL, updated_at = now()",
            &[],
        )
        .await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_voice_bot.recording_notice_removed",
        &current.name,
    )
    .await?;
    let bot = fetch(&transaction)
        .await?
        .ok_or(Error::NotFound("deployment voice bot"))?;
    transaction.commit().await?;
    Ok(bot)
}

/// The recording notice's WAV file (16-bit PCM) with the digest of those bytes, or `None` while there is none.
pub async fn recording_notice_audio(database: &Database) -> Result<Option<PromptAudio>> {
    let connection = database.get().await?;
    Ok(connection
        .query_opt(
            "SELECT notice_audio_sha256, notice_audio FROM deployment_voice_bot
             WHERE notice_audio IS NOT NULL",
            &[],
        )
        .await?
        .map(|row| PromptAudio {
            digest: password::to_hex(row.get(0)),
            wav: row.get(1),
        }))
}

/// Whether the stored recording notice is exactly this audio (as converted for storage), for
/// `voice-bot apply`, which writes nothing when the directory's notice is the one already stored.
pub(crate) async fn recording_notice_is(
    client: &impl GenericClient,
    audio: &StoredAudio,
) -> Result<bool> {
    Ok(client
        .query_opt(
            "SELECT 1 FROM deployment_voice_bot WHERE notice_audio = $1::bytea",
            &[&audio.audio],
        )
        .await?
        .is_some())
}

/// The recording notice as stored, whether or not new organisations are set to be recorded: what a default-flow
/// template that plays it copies into an organisation. `None` while there is none.
pub(crate) async fn stored_notice(client: &impl GenericClient) -> Result<Option<StoredAudio>> {
    let Some(row) = client
        .query_opt(
            "SELECT notice_audio, notice_duration_ms, notice_sample_rate, notice_channels
             FROM deployment_voice_bot WHERE notice_audio IS NOT NULL",
            &[],
        )
        .await?
    else {
        return Ok(None);
    };
    let corrupt = || Error::Corrupt {
        what: "recording notice",
        reason: "its measurements are missing".to_owned(),
    };
    Ok(Some(StoredAudio {
        audio: row.get(0),
        duration_ms: row.get::<_, Option<i64>>(1).ok_or_else(corrupt)?,
        sample_rate: row.get::<_, Option<i32>>(2).ok_or_else(corrupt)?,
        channels: row.get::<_, Option<i16>>(3).ok_or_else(corrupt)?,
    }))
}

/// What a new organisation starts with, when the operator has set a bot and the setting is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewOrganisationStart {
    /// The operator's bot.
    pub(crate) bot: VoiceBotId,
    /// The recording notice to copy into the organisation's prompts, when `record_new_organisations` is on.
    pub(crate) notice: Option<StoredAudio>,
}

/// The operator's bot, when a new organisation is to start with a flow handing every call to it: `None`
/// when no bot is set or the setting is off.
///
/// Read in the transaction creating the organisation, and held there (`FOR SHARE`), so the bot cannot be
/// removed or the setting turned off between this answer and the organisation being committed with its flow.
pub(crate) async fn for_new_organisation(
    client: &impl GenericClient,
) -> Result<Option<NewOrganisationStart>> {
    let Some(row) = client
        .query_opt(
            "SELECT id::text FROM deployment_voice_bot
             WHERE default_flow_for_new_organisations FOR SHARE",
            &[],
        )
        .await?
    else {
        return Ok(None);
    };
    let bot = VoiceBotId::new(row.get::<_, String>(0));
    Ok(Some(start_for(client, bot).await?))
}

/// What the default flow is made from now, for the operator's explicit request to bring organisations that
/// exist up to it: the same [`NewOrganisationStart`] a new organisation gets, without asking whether new
/// organisations get a flow at all (`default_flow_for_new_organisations`), since this is the operator asking.
/// `None` when no bot is set. Held `FOR SHARE`, so the bot and the setting cannot change under the run.
pub(crate) async fn current_default(
    client: &impl GenericClient,
) -> Result<Option<NewOrganisationStart>> {
    let Some(row) = client
        .query_opt("SELECT id::text FROM deployment_voice_bot FOR SHARE", &[])
        .await?
    else {
        return Ok(None);
    };
    let bot = VoiceBotId::new(row.get::<_, String>(0));
    Ok(Some(start_for(client, bot).await?))
}

/// The recording columns, read once a bot is known and held.
async fn start_for(client: &impl GenericClient, bot: VoiceBotId) -> Result<NewOrganisationStart> {
    // Read under the lock the caller holds, and only once a bot is known: a deployment that sets no bot
    // never asks for the recording columns.
    let row = client
        .query_one(
            "SELECT record_new_organisations, notice_audio, notice_duration_ms,
                    notice_sample_rate, notice_channels
             FROM deployment_voice_bot",
            &[],
        )
        .await?;
    let record: bool = row.get(0);
    let notice = if record {
        // The table refuses the setting without a notice; read as absent rather than assumed.
        let Some(audio) = row.get::<_, Option<Vec<u8>>>(1) else {
            tracing::error!(
                "new organisations are set to be recorded but the deployment holds no recording notice"
            );
            return Err(Error::RecordingNoticeMissing);
        };
        let corrupt = || Error::Corrupt {
            what: "recording notice",
            reason: "its measurements are missing".to_owned(),
        };
        Some(StoredAudio {
            audio,
            duration_ms: row.get::<_, Option<i64>>(2).ok_or_else(corrupt)?,
            sample_rate: row.get::<_, Option<i32>>(3).ok_or_else(corrupt)?,
            channels: row.get::<_, Option<i16>>(4).ok_or_else(corrupt)?,
        })
    } else {
        None
    };
    Ok(NewOrganisationStart { bot, notice })
}

/// Set the bot, or change it. Given no secret it keeps the stored one; the first time, one is required.
pub async fn set(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    private_networks: &PrivateNetworks,
    settings: &DeploymentVoiceBotSettings,
) -> Result<DeploymentVoiceBot> {
    let checked = check(settings, private_networks)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock(&transaction).await?;
    let bot = store(&transaction, by, key, &checked, None).await?;
    transaction.commit().await?;
    Ok(bot)
}

/// Remove the bot and its secret.
///
/// Nothing names it, so nothing stands in the way: a flow cannot reference it. A voice block that reached it
/// because it names no bot, in an organisation with none of its own, takes its unavailable port from then on,
/// which is what it did before the bot was set, and what the validator warns about again.
///
/// Whether a new organisation starts with a flow to it goes with it: the setting is a column of this row, so
/// it cannot be on while there is no bot. An organisation already created with that flow keeps it; its block
/// then takes the unavailable port, which the flow ends with a hang-up, so no call is left waiting.
///
/// **Refused while organisations may not add bots of their own.** That setting is a column of this row, so
/// removing the bot would quietly turn it back on and move every organisation's calls to bots of their own,
/// which is exactly what the setting exists to stop happening without anybody deciding it. Turning it on is
/// that decision, and it is one step away.
pub async fn delete(database: &Database, by: &SessionOperator) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock(&transaction).await?;
    let locked = transaction
        .query_opt(
            "SELECT 1 FROM deployment_voice_bot WHERE NOT organisations_may_add_bots",
            &[],
        )
        .await?
        .is_some();
    if locked {
        return Err(Error::Conflict(
            "organisations may not add their own voice bot, so this bot is the only one any organisation \
             uses: turn \u{201c}organisations may add their own voice bot\u{201d} on before removing it"
                .to_owned(),
        ));
    }
    let name: String = transaction
        .query_opt("DELETE FROM deployment_voice_bot RETURNING name", &[])
        .await?
        .ok_or(Error::NotFound("deployment voice bot"))?
        .get(0);
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_voice_bot.removed",
        &name,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Where the bot with this id is and how much of a call it is told, for the handover that dials it, or
/// `None` when the deployment's bot is not this one. Asked by [`crate::voice_bots::reach`] once the
/// organisation turned out to have no bot of that id, so a session minted for the operator's bot is reached
/// the same way an organisation's is.
pub(crate) async fn reach(client: &impl GenericClient, id: &VoiceBotId) -> Result<Option<Reached>> {
    let Some(row) = client
        .query_opt(
            "SELECT endpoint, context, media, audio::text FROM deployment_voice_bot
             WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(Reached {
        reach: Reach::At(Endpoint::parse(row.get(0))?),
        context: BotContext::from_stored(row.get(1))?,
        media: BotMedia::from_stored(row.get(2))?,
        audio: voice_bot_audio::from_stored(row.get(3))?,
    }))
}

/// This bot's secret, opened, when the deployment's bot has this id; `None` when it has not.
///
/// **Keyed on the id the session was minted for**, exactly as an organisation's bot is, so the operator's
/// bot's secret is compared only for the operator's bot's sessions and an organisation bot's secret is never
/// compared for them.
pub(crate) async fn authentication(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
    id: &VoiceBotId,
) -> Result<Option<BotSecret>> {
    let Some(row) = client
        .query_opt(
            "SELECT secret FROM deployment_voice_bot WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let sealed: Vec<u8> = row.get(0);
    open_secret(sealing_key(key)?, id.as_str(), &sealed).map(Some)
}

/// What the operator's bot is told about a call before it is answered, when it has this id: its prepare
/// address and instance domain as stored, and its secret opened. `None` when the deployment's bot has not.
pub(crate) async fn prepare_settings(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
    id: &VoiceBotId,
) -> Result<Option<crate::voice_bots::PrepareSettings>> {
    let Some(row) = client
        .query_opt(
            "SELECT secret, prepare_url, instance_domain, instance_network::text[]
             FROM deployment_voice_bot
             WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let sealed: Vec<u8> = row.get(0);
    let secret = open_secret(sealing_key(key)?, id.as_str(), &sealed)?;
    Ok(Some(crate::voice_bots::PrepareSettings::from_stored(
        false,
        row.get(1),
        row.get(2),
        row.get(3),
        Some(secret),
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(endpoint: &str, secret: Option<&str>) -> DeploymentVoiceBotSettings {
        DeploymentVoiceBotSettings {
            name: "Receptionist".to_owned(),
            endpoint: endpoint.to_owned(),
            secret: secret.map(BotSecret::new),
            default_flow_for_new_organisations: None,
            record_new_organisations: None,
            context: None,
            organisations_may_add_bots: None,
            media: None,
            audio: None,
            prepare_url: None,
            instance_domain: None,
            instance_network: None,
        }
    }

    /// The check with no private networks named, which is the rule every deployment had before the
    /// setting existed and the one most of these tests are about.
    fn check(settings: &DeploymentVoiceBotSettings) -> Result<Checked> {
        super::check(settings, &PrivateNetworks::none())
    }

    fn invalid(result: Result<Checked>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_operators_bot_is_held_to_the_rules_an_organisations_endpoint_bot_is() {
        let message = invalid(check(&settings(
            "ws://bot.example.com/stream",
            Some("a-long-enough-secret"),
        )));
        assert!(message.contains("clear text"), "{message}");
        assert!(!message.contains("a-long-enough-secret"), "{message}");
        let short = invalid(check(&settings(
            "wss://bot.example.com/stream",
            Some("tooshortx"),
        )));
        assert!(short.contains("at least"), "{short}");
        assert!(
            !short.contains("tooshortx"),
            "the secret leaks into {short}"
        );
        let unnamed = invalid(check(&DeploymentVoiceBotSettings {
            name: "  ".to_owned(),
            ..settings("wss://bot.example.com/stream", None)
        }));
        assert!(unnamed.contains("needs a name"), "{unnamed}");
        // The controls: TLS, and loopback written out, both pass, with or without a secret on a change.
        let checked = check(&settings(
            "wss://bot.example.com/stream/",
            Some("a-long-enough-secret"),
        ))
        .expect("accepted");
        assert_eq!(checked.endpoint.as_str(), "wss://bot.example.com/stream");
        assert!(check(&settings("ws://127.0.0.1:9001/stream", None)).is_ok());
    }

    #[test]
    fn the_operators_bot_takes_a_private_address_only_where_the_network_is_named() {
        let at = settings("ws://10.20.30.40:9001/stream", Some("a-long-enough-secret"));
        let message = invalid(check(&at));
        assert!(message.contains("clear text"), "{message}");
        let named = PrivateNetworks::parse(&["10.20.0.0/16"]).expect("private networks");
        let checked = super::check(&at, &named).expect("accepted inside the named network");
        assert_eq!(checked.endpoint.as_str(), "ws://10.20.30.40:9001/stream");
        // A name inside the same setting is still refused.
        assert!(
            super::check(
                &settings("ws://bot.internal.example:9001/stream", None),
                &named
            )
            .is_err()
        );
    }

    #[test]
    fn a_settings_body_takes_no_field_an_organisations_hosted_bot_has() {
        // A bot every organisation reaches cannot name one organisation's models, so the field is refused
        // rather than ignored: a body carrying it was meant for something else.
        let refused = serde_json::from_str::<DeploymentVoiceBotSettings>(
            r#"{"name":"Receptionist","endpoint":"wss://bot.example.com/stream","kind":"hosted"}"#,
        );
        assert!(refused.is_err());
        // The control: the same body without it is read.
        assert!(
            serde_json::from_str::<DeploymentVoiceBotSettings>(
                r#"{"name":"Receptionist","endpoint":"wss://bot.example.com/stream"}"#,
            )
            .is_ok()
        );
    }

    #[test]
    fn the_new_organisation_setting_left_out_keeps_what_is_stored() {
        let read = |body: &str| {
            check(&serde_json::from_str::<DeploymentVoiceBotSettings>(body).expect("read"))
                .expect("accepted")
                .default_flow_for_new_organisations
        };
        // Left out is "keep", which is not "off": a client that predates the setting must not turn it off.
        assert_eq!(
            read(r#"{"name":"Receptionist","endpoint":"wss://bot.example.com/stream"}"#),
            None
        );
        assert_eq!(
            read(
                r#"{"name":"Receptionist","endpoint":"wss://bot.example.com/stream","default_flow_for_new_organisations":true}"#
            ),
            Some(true)
        );
        assert_eq!(
            read(
                r#"{"name":"Receptionist","endpoint":"wss://bot.example.com/stream","default_flow_for_new_organisations":false}"#
            ),
            Some(false)
        );
    }

    #[test]
    fn what_an_organisation_sees_is_the_name_and_whether_it_may_add_bots() {
        let json = serde_json::to_value(ProvidedVoiceBot {
            name: "Receptionist".to_owned(),
            organisations_may_add_bots: false,
        })
        .expect("serialize");
        let fields: Vec<&String> = json.as_object().expect("an object").keys().collect();
        assert_eq!(fields, vec!["name", "organisations_may_add_bots"]);
    }

    #[test]
    fn whether_organisations_may_add_bots_left_out_keeps_what_is_stored() {
        let read = |body: &str| {
            check(&serde_json::from_str::<DeploymentVoiceBotSettings>(body).expect("read"))
                .expect("accepted")
                .organisations_may_add_bots
        };
        // Left out is "keep": a client that predates the setting must not turn it either way.
        assert_eq!(
            read(r#"{"name":"Receptionist","endpoint":"wss://bot.example.com/stream"}"#),
            None
        );
        assert_eq!(
            read(
                r#"{"name":"Receptionist","endpoint":"wss://bot.example.com/stream","organisations_may_add_bots":false}"#
            ),
            Some(false)
        );
    }
}
