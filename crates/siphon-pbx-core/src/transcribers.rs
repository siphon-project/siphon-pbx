//! The service a call's audio is transcribed by, and the per-call sessions it works through.
//!
//! **What a transcriber is.** A WebSocket server the media engine streams a copy of a call's audio to,
//! two channels interleaved — channel 0 the caller, channel 1 the callee
//! ([`crate::ai::transcript::Speaker`]) — which recognises both sides and posts the finished transcript
//! back to siphon-pbx when the call is over. What the PBX hands it per call is only what it cannot know —
//! which call it is on, and whether that call's flow asked for a summary as well.
//!
//! **Two kinds, and neither is the real one.** A [`TranscriberKind::Endpoint`] transcriber is one
//! somebody else runs: it holds its own provider credentials and recognises the audio itself, which is
//! the division [`crate::voice_bots`] settled for a bot and the only shape this had before migration
//! 0047. A [`TranscriberKind::Hosted`] one is run by this deployment: it has no address of its own,
//! because the address the media engine dials is the deployment's own runtime, and what an administrator
//! chooses is which of the organisation's own recognisers hears the call. A flow's Transcribe step cannot
//! tell them apart — it names no transcriber at all — and neither can anything on the path that starts a
//! transcription, which asks [`reach`] and is handed one answer or the other.
//!
//! **What each kind sends is a sentence this module owns**, [`TranscriberKind::sends`], for the reason
//! [`crate::voice_bots::Role::sends`] does: a copy in the browser is a copy free to drift from what the
//! code actually sends. The two kinds' sentences are materially different and must stay so — an endpoint
//! transcriber takes the audio off this machine, and a hosted one takes it to a runtime on this machine
//! which then sends it on to whatever recogniser was named, **which may itself be off the machine**. A
//! wording that covered both would be true of neither.
//!
//! **A hosted transcriber holds no credential.** It names a row in [`crate::ai::providers`]'s models,
//! which already holds one sealed key per provider; the key is opened per call and handed to the runtime
//! over loopback for that call alone ([`runtime_configuration`]). Its `secret` is null — the database
//! refuses to store one — because a transcriber secret exists to tell one stranger's posts from
//! another's, and the runtime is not a stranger: it authenticates with the deployment's own runtime
//! token.
//!
//! **One per organisation, with no name, and that is deliberate.** A flow's Transcribe step names nothing
//! (`siphon_pbx_flow::model::Transcribe`): which recogniser does the work is the organisation's setting
//! rather than the flow's, so a published flow version holds no id to go stale when it is changed. A voice
//! bot is named because what a flow chooses there is which bot *takes the call*, and a receptionist and an
//! out-of-hours assistant are different conversations. There is no equivalent choice here.
//!
//! **Nothing is transcribed unless a flow says so.** There is no setting in here that turns transcription
//! on: configuring a transcriber makes the step *possible* and transcribes nothing by itself. An
//! organisation with no transcriber is the ordinary state, and a Transcribe step then takes its `failed`
//! port and the call carries on — which is what every release so far has done.
//!
//! **Why a session outlives its call.** A bot reports during the call, so [`crate::voice_sessions`] keeps
//! its sessions in memory and they die with the call. A transcript arrives *after* the call has ended,
//! because that is the only moment there is a whole call to transcribe. An in-memory session would
//! therefore be gone exactly when it is needed — and gone again on every restart, while the engine's
//! socket to the transcriber carries on, since that socket is the engine's and not ours. So a session is a
//! row, bounded by [`SESSION_LIFETIME`] rather than by the call.
//!
//! **What authenticates what.** The session token travels in the URL the engine dials and is not a
//! credential: it names one call's transcription and grants nothing. The transcriber's secret is the
//! credential, sealed under the master key, presented in an `Authorization` header over HTTPS, and checked
//! on every request the token appears in. A transcriber with no secret stored authenticates nothing and is
//! refused, exactly as a bot in that state is: the alternative is an endpoint anybody may post a call's
//! transcript to as soon as a token leaks.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Row};

use crate::ai::providers::{BaseUrl, Capability, ProviderKind};
use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::voice_bots::{Endpoint, Reach, RuntimeRole};
use crate::{AiModelId, TenantId, is_uuid, time};

/// How long a session names its call after the step opened it.
///
/// It has to cover a whole call plus however long the transcriber takes to finish recognising it, which is
/// seconds for a streaming recogniser and minutes for one that works on the finished audio. Four hours is
/// far past both and is a bound rather than a target: what it stops is a token being replayed
/// indefinitely, and it is also what makes the table drain instead of growing with the call log.
pub const SESSION_LIFETIME: std::time::Duration = std::time::Duration::from_secs(4 * 60 * 60);

/// The longest identifier of a model the runtime loads itself, matching the column.
const MAX_LOCAL_MODEL: usize = 128;

/// The longest secret accepted, in characters.
const MAX_SECRET_CHARS: usize = 512;
/// The shortest secret accepted. It authenticates every transcript posted, so a short one is worse than
/// none: none at least fails closed on a deployment that has to keep the endpoint on loopback.
const MIN_SECRET_CHARS: usize = 16;
/// Where the secret is sealed: the table and column, with the organisation as the row. The organisation
/// *is* the row here, so there is no distinction to get wrong of the kind migration 0041 introduced for
/// bots.
const SEALED_TABLE: &str = "transcribers";
const SEALED_COLUMN: &str = "secret";

/// How many bytes of randomness a session token carries. 32 bytes as hex, the same as a voice session's:
/// it appears in a URL and must not be guessable from another one.
pub const SESSION_TOKEN_BYTES: usize = 32;

/// The transcriber's shared secret as submitted. Never shown: its `Debug` says nothing of it, and it
/// cannot be serialized.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct TranscriberSecret(String);

impl std::fmt::Debug for TranscriberSecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TranscriberSecret(..)")
    }
}

impl TranscriberSecret {
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Whether `presented` is this secret. Compared in constant time, so a wrong guess tells a caller
    /// nothing about how much of it was right.
    pub fn matches(&self, presented: &str) -> bool {
        crate::totp::equal_in_constant_time(self.0.as_bytes(), presented.as_bytes())
    }
}

/// How the organisation's transcriber is reached, which is the one thing migration 0045 left unsaid.
///
/// Both kinds are ordinary and both are meant to stay. A flow's Transcribe step names no transcriber at
/// all, so nothing in a published flow version can tell them apart, and nothing has to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriberKind {
    /// A WebSocket somebody else serves. The administrator gives its address and the secret its posts are
    /// proved with, and everything about *how* it recognises — the recogniser, the language model behind
    /// a summary — is that service's own business and none of ours.
    Endpoint,
    /// One this deployment runs. It has no address of its own, because the address the media engine dials
    /// is the deployment's own runtime; what the administrator chooses is which of the organisation's
    /// recognisers hears the call, and which language model writes a summary where a flow asks for one.
    Hosted,
}

impl TranscriberKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Endpoint => "endpoint",
            Self::Hosted => "hosted",
        }
    }

    fn from_stored(word: &str) -> Result<Self> {
        match word {
            "endpoint" => Ok(Self::Endpoint),
            "hosted" => Ok(Self::Hosted),
            other => Err(Error::Corrupt {
                what: "transcriber",
                reason: format!("{other:?} is not a kind of transcriber"),
            }),
        }
    }

    /// What a transcribed call sends to a transcriber of this kind, in a sentence the console prints as it
    /// stands.
    ///
    /// **The two differ in the one way that matters, and getting that right is the whole job of this
    /// function.** An endpoint transcriber is somewhere else, so the audio leaves this machine at the
    /// first step and that is the end of what we can say about it. A hosted one is here, so the audio
    /// does *not* leave at that step — but the runtime then uses whichever recogniser the organisation
    /// named, and that may well be a provider on the other side of the internet. Saying only "it stays on
    /// this machine" would be a false reassurance; reusing the endpoint sentence would be a false alarm
    /// and would hide that the destination is a setting on this page. So the hosted sentence names both
    /// hops and says plainly that the second one depends on the recogniser chosen.
    pub fn sends(self) -> &'static str {
        match self {
            Self::Endpoint => {
                "both parties\u{2019} voices as audio, continuously, from the moment the Transcribe step runs until the call ends \u{2014} the caller\u{2019}s and whoever answers. Nothing else about the call leaves: no number, no name and no recording is kept here."
            }
            Self::Hosted => {
                "both parties\u{2019} voices as audio, continuously, from the moment the Transcribe step runs until the call ends \u{2014} the caller\u{2019}s and whoever answers. That first hop is to this deployment\u{2019}s own runtime, over loopback, so nothing leaves this machine for it. Where the audio goes next is whichever recogniser is named below, and that is the half to read twice: one of this organisation\u{2019}s speech providers is sent the call\u{2019}s audio over the internet, while a recogniser the runtime loads into its own process is sent it inside this machine and nowhere else. Nothing else about the call travels either way: no number and no name."
            }
        }
    }

    /// What asking for a summary sends on top, which is a second provider and a second decision.
    pub fn summary_sends(self) -> &'static str {
        match self {
            Self::Endpoint => {
                "the finished transcript, as text, to whatever language model the transcriber uses. A flow step that does not ask for a summary sends none, and transcribing does not imply it."
            }
            Self::Hosted => {
                "the finished transcript, as text, to the language model named below for summaries. Name none and nothing is ever sent to one: a flow step that asks for a summary then gets the transcript without it, and says so. A flow step that does not ask for a summary sends none either way, and transcribing does not imply it."
            }
        }
    }
}

/// One of the jobs a hosted transcriber names something for.
///
/// Named as the settings field it fills, so the console has nothing to map: a role is the name of the
/// thing to choose. Same spelling as [`crate::voice_bots::Role`]'s two matching variants, and the
/// sentences are deliberately **not** shared with it — a bot sends one party's voice from the moment it
/// takes the call, and a transcriber sends both parties' for the whole of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Hearing the call. Required.
    SpeechToText,
    /// Writing the summary, where a flow's step asks for one. Optional.
    LanguageModel,
}

impl Role {
    /// Every role, in the order they happen, which is the order the console asks for them.
    pub const ALL: [Self; 2] = [Self::SpeechToText, Self::LanguageModel];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SpeechToText => "speech_to_text",
            Self::LanguageModel => "language_model",
        }
    }

    /// What a hosted transcriber's call sends to the provider serving this role.
    pub fn sends(self) -> &'static str {
        match self {
            Self::SpeechToText => {
                "both parties\u{2019} voices as audio, for the whole of every call a flow transcribes."
            }
            Self::LanguageModel => {
                "the finished transcript of a call, as text, and only where that call\u{2019}s flow step asked for a summary."
            }
        }
    }

    /// What a model running inside the deployment's own runtime sends, which is nothing.
    pub fn sends_when_local(self) -> &'static str {
        "nothing at all. This model runs inside the PBX\u{2019}s own runtime, so a call\u{2019}s audio never leaves this machine for it."
    }

    /// Which capability of an AI provider serves this role.
    pub fn capability(self) -> Capability {
        match self {
            Self::SpeechToText => Capability::SpeechToText,
            Self::LanguageModel => Capability::LanguageModel,
        }
    }

    /// Whether a provider of `kind` can do this role for a transcriber this deployment runs.
    ///
    /// **Exactly the capability, with nothing narrowed, and that is worth saying because it was not
    /// obvious.** The runtime's pinned dependency set covers every dialect the PBX offers — both kinds
    /// that recognise speech and both that serve a language model — so there is no kind an administrator
    /// can configure for one of these jobs that the runtime cannot then reach. A predicate that narrowed
    /// it would have been a second copy of [`ProviderKind::capabilities`] that always agreed with it, and
    /// the runtime keeps a defensive refusal by name for a brief naming something unexpected.
    pub fn can_be_served_by(self, kind: ProviderKind) -> bool {
        kind.serves(self.capability())
    }

    /// Whether the runtime can do this job with a model of its own at all.
    ///
    /// False for the language model, for the reason migration 0042 gives: an open-weight model served
    /// over the `v1` shape is already an `openai-compatible` provider with a base URL on the
    /// organisation's own hardware, so a second way to say one thing would be two ways to get it wrong.
    pub fn can_be_local(self) -> bool {
        matches!(self, Self::SpeechToText)
    }
}

/// One of a hosted transcriber's roles: something the organisation configured, or a model the runtime
/// loads into its own process.
///
/// [`crate::voice_bots::Chosen`] is the same idea for a bot. Not shared, because a bot's roles are three
/// and always filled while these are one required and one optional, and a type that had to express both
/// would express neither clearly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recogniser {
    /// A model set up under AI providers, with its own sealed key.
    Configured(AiModelId),
    /// A model the runtime loads itself, named by the identifier it is loaded with. Nothing leaves the
    /// machine for it — and a runtime built without the local models refuses such a call outright rather
    /// than serving half of it.
    Local(String),
}

impl Recogniser {
    /// The configured row's identifier, where one is named.
    pub fn configured(&self) -> Option<&AiModelId> {
        match self {
            Self::Configured(id) => Some(id),
            Self::Local(_) => None,
        }
    }

    /// The local model's identifier, where one is named.
    pub fn local(&self) -> Option<&str> {
        match self {
            Self::Configured(_) => None,
            Self::Local(model) => Some(model),
        }
    }
}

/// One role of a hosted transcriber as the console shows it.
///
/// The same fields [`crate::voice_bots::BotRole`] carries, and for the same reason: a console that shows
/// which provider does a job cannot show it without the sentence that says what the job sends there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfiguredRole {
    pub role: Role,
    /// Which model row this is, where it is one of the organisation's. Absent for a local model, which is
    /// a row in no table.
    ///
    /// Carried so the console can show the choice it is editing. Without it a page that reads a stored
    /// transcriber has only the model's *name* and cannot pre-select the picker, which is how an edit
    /// comes to silently clear a job nobody touched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<AiModelId>,
    /// The organisation's own name for the model, or the identifier a local model is loaded with.
    pub name: String,
    /// Whether this role runs inside the deployment's runtime rather than at a provider.
    pub is_local: bool,
    /// The organisation's name for the provider serving it. Absent for a local model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    /// The host a call for this role reaches. Absent for a local model, which reaches nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_host: Option<String>,
    /// What this role sends, in a sentence the console prints as it stands.
    pub sends: &'static str,
}

/// Everything the deployment's own runtime needs to transcribe one call, with each provider's key opened.
///
/// Built per call, in the request that serves the brief, and dropped when that response is written —
/// exactly as [`crate::voice_bots::HostedRuntime`] is, and carrying the same [`RuntimeRole`] so that the
/// one type in this crate that serializes a provider key stays the one type that does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostedTranscription {
    /// What hears the call.
    pub speech_to_text: RuntimeRole,
    /// What writes the summary. Absent where the organisation named none, and then a call whose flow
    /// asked for a summary gets a transcript without one rather than a transcript nobody gets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_model: Option<RuntimeRole>,
}

/// What an administrator submits.
///
/// One struct rather than a tagged pair, because a `PUT` that names no kind is an endpoint transcriber —
/// which is what every transcriber was, and what the harness, the console and any client written before
/// this still send. The combinations that make no sense are refused when it is checked, which turns this
/// into an internal enum where they are not representable.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriberSettings {
    /// Absent means `endpoint`.
    #[serde(default)]
    pub kind: Option<TranscriberKind>,
    /// Where an endpoint transcriber is. Refused on a hosted one.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Absent, or empty, keeps the secret already stored. There is no way to read one back. Refused on a
    /// hosted transcriber, which authenticates as the deployment's own runtime.
    #[serde(default)]
    pub secret: Option<TranscriberSecret>,
    /// Which of the organisation's recognisers hears the call, or a local model instead. Exactly one, on
    /// a hosted transcriber; neither, on an endpoint one.
    #[serde(default)]
    pub speech_to_text: Option<AiModelId>,
    #[serde(default)]
    pub local_speech_to_text: Option<String>,
    /// Which of the organisation's language models writes a summary. Optional even on a hosted
    /// transcriber: an organisation that only wants transcripts names none, and then nothing is ever sent
    /// to one.
    #[serde(default)]
    pub language_model: Option<AiModelId>,
}

/// The organisation's transcriber as it is read back: whether it has a secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Transcriber {
    /// How it is reached. Neither kind is the real one.
    pub kind: TranscriberKind,
    /// Where the media engine dials it. Absent for a hosted transcriber, whose address is the
    /// deployment's own runtime rather than anything anybody typed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The host on its own: where a caller's voice goes, said as a fact rather than as a setting. Absent
    /// for a hosted transcriber, for the same reason as `endpoint`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Whether a caller's audio and a session token may cross this address: over TLS, or to a loopback
    /// address written out. True for a hosted transcriber, whose runtime address is held to the same rule
    /// at start-up, so there is nothing in its row that could make it otherwise.
    pub protected: bool,
    /// Whether a secret is stored. Without one nothing can tell this transcriber's posts from a
    /// stranger's, so a transcript posted for one of its sessions is refused. Always false for a hosted
    /// transcriber, which has nothing of its own to prove.
    pub has_secret: bool,
    /// What does the jobs of a transcription, for a hosted transcriber, and what each one sends. Empty for
    /// an endpoint transcriber, which runs its own and is told nothing about ours.
    pub roles: Vec<ConfiguredRole>,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// Which credential authorises reading a brief and posting a transcript for this organisation's sessions.
///
/// **The kind decides which credential is accepted, and it decides it exclusively.** A transcriber
/// somebody else runs is authenticated by its own secret; one this deployment runs is authenticated by
/// the deployment's runtime token, which is the only credential that reaches a brief carrying provider
/// keys. So the runtime's token cannot open a session of somebody else's transcriber, and no transcriber
/// secret can open one of the runtime's.
#[derive(Debug)]
pub enum TranscriberAuthentication {
    /// A secret is stored: the credential presented must be it.
    Secret(TranscriberSecret),
    /// None is stored, which authenticates nothing. Refused, for the reason in this module's own notes.
    NoSecret,
    /// A hosted transcriber: the credential presented must be the deployment's runtime token.
    TheRuntime,
}

/// One live session as the transcriber is told about it: which call, and what was asked for.
///
/// **This is the whole of what leaves the machine about a call besides its audio.** No caller number, no
/// name, no organisation detail, no flow — a transcriber that needs none of it is not given it. The same
/// rule [`crate::voice_sessions::SessionBrief`] states for a bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionBrief {
    /// The SIP Call-ID, so the transcriber's own logs can be lined up with the PBX's. The same identifier
    /// every call record, capture and CDR row is keyed on.
    pub call_id: String,
    /// Whether to summarise the transcript as well as produce it. Per call, because it is per flow: a
    /// summary sends the transcript on to a language model, which is a second thing to have agreed to.
    pub summarise: bool,
}

/// A session as this process reads it back: who it belongs to, and what it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub tenant: TenantId,
    pub brief: SessionBrief,
}

fn refused(reason: &str) -> Error {
    Error::Invalid(format!("the transcriber's address {reason}"))
}

/// The key the secret is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a transcriber's secret cannot be stored: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

fn seal_secret(key: &MasterKey, tenant: &TenantId, secret: &TranscriberSecret) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, tenant.as_str()),
        secret.0.as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

/// A secret as submitted; none if empty. No message ever names it.
fn checked_secret(secret: Option<&TranscriberSecret>) -> Result<Option<TranscriberSecret>> {
    let Some(trimmed) = secret
        .map(|secret| secret.0.trim())
        .filter(|trimmed| !trimmed.is_empty())
    else {
        return Ok(None);
    };
    let characters = trimmed.chars().count();
    if characters < MIN_SECRET_CHARS {
        return Err(Error::Invalid(format!(
            "the transcriber's secret needs at least {MIN_SECRET_CHARS} characters: it is the whole of what tells its posts from a stranger's"
        )));
    }
    if characters > MAX_SECRET_CHARS {
        return Err(Error::Invalid(format!(
            "the transcriber's secret is longer than {MAX_SECRET_CHARS} characters"
        )));
    }
    Ok(Some(TranscriberSecret::new(trimmed)))
}

/// The address an administrator submitted, held to the rule that a caller's voice may cross TLS or
/// loopback and nothing else.
///
/// The same rule a voice bot's endpoint is held to, and the same parser: this is the same kind of address,
/// dialled by the same media engine, carrying the same caller's audio. A second parser would be a second
/// place for the loopback exemption to drift.
fn checked_endpoint(endpoint: &str) -> Result<Endpoint> {
    let endpoint = Endpoint::parse(endpoint)?;
    if !endpoint.is_protected() {
        return Err(refused(&format!(
            "is plain ws:// to a host that is not loopback ({}), so every caller's voice would cross the network in clear text: serve the transcriber over wss://, or run it beside the PBX and reach it over loopback",
            endpoint.host()
        )));
    }
    Ok(endpoint)
}

/// An identifier a local model is loaded with, as submitted.
fn checked_local_model(model: &str) -> Result<String> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid(
            "the recogniser the runtime loads needs a name, such as the size of the model"
                .to_owned(),
        ));
    }
    if trimmed.chars().count() > MAX_LOCAL_MODEL {
        return Err(Error::Invalid(format!(
            "a model identifier may have at most {MAX_LOCAL_MODEL} characters"
        )));
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::Invalid(
            "a model identifier holds no spaces and nothing outside printable ASCII, which is how every one of them is spelled".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// The roles a hosted transcriber names, each settled to exactly one thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedRoles {
    pub speech_to_text: Recogniser,
    /// `None` is an organisation that does not want summaries, which is a complete configuration.
    pub language_model: Option<AiModelId>,
}

/// Settings that passed every check.
///
/// An enum rather than a struct of options, so the combinations that make no sense — a hosted
/// transcriber with an endpoint, an endpoint one naming a model, a recogniser that is both configured and
/// local — cannot be represented past [`checked`] rather than being refused again at each use.
#[derive(Debug)]
enum Checked {
    Endpoint {
        endpoint: Endpoint,
        secret: Option<TranscriberSecret>,
    },
    Hosted {
        roles: HostedRoles,
    },
}

impl Checked {
    fn kind(&self) -> TranscriberKind {
        match self {
            Self::Endpoint { .. } => TranscriberKind::Endpoint,
            Self::Hosted { .. } => TranscriberKind::Hosted,
        }
    }
}

/// Refuse `field` where the kind being configured has no use for it.
fn not_for_this_kind(kind: TranscriberKind, field: &str, instead: &str) -> Error {
    Error::Invalid(format!(
        "a {} transcriber takes no {field}: {instead}",
        kind.as_str()
    ))
}

/// Check each setting on its own, then that they fit together and fit the kind.
///
/// `runs_transcription` is whether this deployment has a runtime at all. A hosted transcriber on a
/// deployment that runs none would be one whose every call takes the Transcribe step's `failed` port, so
/// it is refused at the door rather than accepted and then silently useless. The same argument
/// [`crate::voice_bots`] makes for a hosted bot, and the same runtime answers both.
fn checked(settings: &TranscriberSettings, runs_transcription: bool) -> Result<Checked> {
    match settings.kind.unwrap_or(TranscriberKind::Endpoint) {
        TranscriberKind::Endpoint => {
            for (present, field) in [
                (
                    settings.speech_to_text.is_some() || settings.local_speech_to_text.is_some(),
                    "recogniser",
                ),
                (settings.language_model.is_some(), "language model"),
            ] {
                if present {
                    return Err(not_for_this_kind(
                        TranscriberKind::Endpoint,
                        field,
                        "it runs its own, and is never given this organisation's",
                    ));
                }
            }
            let Some(endpoint) = settings.endpoint.as_deref() else {
                return Err(Error::Invalid(
                    "a transcriber somebody else runs needs its address, such as wss://transcribe.example.com/calls"
                        .to_owned(),
                ));
            };
            Ok(Checked::Endpoint {
                endpoint: checked_endpoint(endpoint)?,
                secret: checked_secret(settings.secret.as_ref())?,
            })
        }
        TranscriberKind::Hosted => {
            if !runs_transcription {
                return Err(Error::Conflict(format!(
                    "this deployment runs no transcription of its own, so there is nothing for one to run in: deploy the voice runtime ({} and {}), or point the transcriber at a service somebody else runs",
                    environment::VOICE_RUNTIME_URL,
                    environment::VOICE_RUNTIME_TOKEN_FILE
                )));
            }
            if settings.endpoint.is_some() {
                return Err(not_for_this_kind(
                    TranscriberKind::Hosted,
                    "address",
                    "this deployment runs it, so where the media engine dials it is the deployment's own setting",
                ));
            }
            if settings.secret.is_some() {
                return Err(not_for_this_kind(
                    TranscriberKind::Hosted,
                    "secret",
                    "it reads a call's brief as this deployment's own runtime, which has a token of its own",
                ));
            }
            let speech_to_text = match (
                settings.speech_to_text.clone(),
                settings.local_speech_to_text.as_deref(),
            ) {
                (Some(model), None) => Recogniser::Configured(model),
                (None, Some(model)) => Recogniser::Local(checked_local_model(model)?),
                (None, None) => {
                    return Err(Error::Invalid(
                        "a transcriber this PBX runs needs something to hear the call with: one of this organisation's recognisers, or a model the runtime loads itself".to_owned(),
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(Error::Invalid(
                        "a transcriber hears the call with one recogniser, not two: name either one of this organisation's or a model the runtime loads itself".to_owned(),
                    ));
                }
            };
            Ok(Checked::Hosted {
                roles: HostedRoles {
                    speech_to_text,
                    language_model: settings.language_model.clone(),
                },
            })
        }
    }
}

/// Check that each role a hosted transcriber names exists, belongs to this organisation and is set up for
/// the job.
///
/// The composite foreign keys already make "belongs to this organisation" impossible to get wrong; what
/// they cannot say is that a model set up for synthesising speech is not a recogniser. Without this a
/// transcriber could name a text-to-speech model as its recogniser, and the failure would arrive as a
/// call that was transcribed to nothing on a setting that looked complete.
async fn refuse_a_role_that_cannot_do_the_job(
    client: &impl GenericClient,
    tenant: &TenantId,
    roles: &HostedRoles,
) -> Result<()> {
    for (role, id) in [
        (Role::SpeechToText, roles.speech_to_text.configured()),
        (Role::LanguageModel, roles.language_model.as_ref()),
    ] {
        let Some(id) = id else { continue };
        let capability = role.capability();
        let stored = client
            .query_opt(
                "SELECT ai_models.capability, ai_providers.kind
                 FROM ai_models JOIN ai_providers
                   ON ai_providers.tenant_id = ai_models.tenant_id
                  AND ai_providers.id = ai_models.provider_id
                 WHERE ai_models.tenant_id = $1::text::uuid AND ai_models.id = $2::text::uuid",
                &[&tenant.as_str(), &id.as_str()],
            )
            .await?;
        let Some(row) = stored else {
            return Err(Error::Invalid(format!(
                "this organisation has no {} set up with that identifier; add one under AI providers",
                capability.as_str()
            )));
        };
        let set_up_for: String = row.get(0);
        if set_up_for != capability.as_str() {
            return Err(Error::Invalid(format!(
                "that model is set up for {set_up_for}, not for {}, so it cannot do that job on a call",
                capability.as_str()
            )));
        }
        // **The provider's kind is read and deliberately not narrowed.** The runtime's pinned dependency
        // set covers every dialect the PBX offers for these two jobs, so there is nothing to refuse here
        // that `create_model` has not refused already — a recogniser can only exist on a kind that
        // recognises. It is read so this stays the one place that would say otherwise if that changed.
        let kind = ProviderKind::from_stored(row.get(1))?;
        debug_assert!(
            role.can_be_served_by(kind),
            "a {} model on a {} provider reached a transcriber",
            capability.as_str(),
            kind.as_str()
        );
    }
    Ok(())
}

/// The columns [`from_row`] reads, in its order.
///
/// The roles are joined rather than fetched afterwards, so reading the organisation's transcriber is one
/// query whether or not it names a provider. Left joins throughout: an endpoint transcriber names none of
/// them, a hosted one's recogniser is either a configured row or a local identifier, and its language
/// model may legitimately be absent.
const COLUMNS: &str = "transcribers.endpoint, transcribers.secret IS NOT NULL,
    transcribers.created_at, transcribers.updated_at, transcribers.kind,
    speech_to_text.id::text, speech_to_text.name, speech_to_text_provider.name,
    speech_to_text_provider.base_url, transcribers.local_speech_to_text,
    language_model.id::text, language_model.name, language_model_provider.name,
    language_model_provider.base_url";

/// The joins [`COLUMNS`] reads. Each role reaches its provider through the composite key, so a join can
/// never wander into another organisation's row even if an id were somehow wrong.
const FROM: &str = "FROM transcribers
    LEFT JOIN ai_models speech_to_text
        ON speech_to_text.tenant_id = transcribers.tenant_id
       AND speech_to_text.id = transcribers.speech_to_text_id
    LEFT JOIN ai_providers speech_to_text_provider
        ON speech_to_text_provider.tenant_id = speech_to_text.tenant_id
       AND speech_to_text_provider.id = speech_to_text.provider_id
    LEFT JOIN ai_models language_model
        ON language_model.tenant_id = transcribers.tenant_id
       AND language_model.id = transcribers.language_model_id
    LEFT JOIN ai_providers language_model_provider
        ON language_model_provider.tenant_id = language_model.tenant_id
       AND language_model_provider.id = language_model.provider_id";

/// One role as the console shows it, read from the row.
///
/// `configured` is where the configured model's id sits, with its name, its provider's name and its
/// provider's base URL in the three columns after it; `local` is where the local identifier sits, and is
/// `None` for the language model because there is no local one. `None` where the transcriber names
/// neither, which is every role of an endpoint transcriber and the language model of a hosted one that
/// wants no summaries.
fn role_from_row(
    row: &Row,
    role: Role,
    configured: usize,
    local: Option<usize>,
) -> Option<ConfiguredRole> {
    if let Some(id) = row.get::<_, Option<String>>(configured) {
        let base_url: Option<String> = row.get(configured + 3);
        return Some(ConfiguredRole {
            role,
            id: Some(AiModelId::new(id)),
            name: row.get(configured + 1),
            is_local: false,
            provider_name: row.get(configured + 2),
            endpoint_host: base_url
                .map(|url| BaseUrl::parse(&url).map_or(url, |parsed| parsed.host().to_owned())),
            sends: role.sends(),
        });
    }
    local
        .and_then(|column| row.get::<_, Option<String>>(column))
        .map(|model| ConfiguredRole {
            role,
            id: None,
            name: model,
            is_local: true,
            provider_name: None,
            endpoint_host: None,
            sends: role.sends_when_local(),
        })
}

fn from_row(row: &Row) -> Result<Transcriber> {
    let kind = TranscriberKind::from_stored(row.get(4))?;
    let stored: Option<String> = row.get(0);
    // Parsed rather than split by hand, so what the console shows as the host is the host the engine
    // dials. A stored row that will not parse is corrupt rather than invalid: nothing but this module
    // writes one, and the writer checked it.
    let endpoint = stored
        .as_deref()
        .map(Endpoint::parse)
        .transpose()
        .map_err(|error| Error::Corrupt {
            what: "transcriber",
            reason: error.to_string(),
        })?;
    Ok(Transcriber {
        kind,
        endpoint: endpoint.as_ref().map(|parsed| parsed.as_str().to_owned()),
        host: endpoint.as_ref().map(|parsed| parsed.host().to_owned()),
        // A hosted transcriber's audio goes to the deployment's own runtime, whose address is held to the
        // same rule at start-up, so there is nothing in this row that could make it unprotected.
        protected: match &endpoint {
            Some(parsed) => parsed.is_protected(),
            None => kind == TranscriberKind::Hosted,
        },
        has_secret: row.get(1),
        roles: [
            role_from_row(row, Role::SpeechToText, 5, Some(9)),
            role_from_row(row, Role::LanguageModel, 10, None),
        ]
        .into_iter()
        .flatten()
        .collect(),
        created_at: time::timestamp(row.get::<_, SystemTime>(2))?,
        updated_at: time::timestamp(row.get::<_, SystemTime>(3))?,
    })
}

/// The organisation's transcriber, or `None` where it has configured none — which is the ordinary state.
pub async fn get(database: &Database, tenant: &TenantId) -> Result<Option<Transcriber>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!("SELECT {COLUMNS} {FROM} WHERE transcribers.tenant_id = $1::text::uuid"),
            &[&tenant.as_str()],
        )
        .await?;
    row.as_ref().map(from_row).transpose()
}

/// Set the organisation's transcriber, or change the one it has.
///
/// Sent without a secret, or with an empty one, it keeps the secret already stored — so an administrator
/// may correct an address without being made to retype a credential they cannot read back. The first save
/// of an address with no secret stores none, which is refused at post time rather than here: a transcriber
/// on loopback that is still being set up is a legitimate intermediate state, and the console says so.
pub async fn set(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    runs_transcription: bool,
    settings: &TranscriberSettings,
) -> Result<Transcriber> {
    let checked = checked(settings, runs_transcription)?;
    // **A transcriber turned from an endpoint one into a hosted one loses its secret**, and has to: a
    // hosted one holds none, the database refuses to store one on it, and a secret kept "in case" would be
    // a credential nobody could see, nobody could rotate and nothing would use. Turning it back needs a
    // new one, which is right — a secret that was written down somewhere while nothing was using it is not
    // a secret any more. The same judgement `voice_bots::update` makes.
    let (endpoint, roles, keep, sealed) = match &checked {
        Checked::Endpoint {
            endpoint,
            secret: Some(secret),
        } => (
            Some(endpoint.as_str()),
            None,
            false,
            Some(seal_secret(sealing_key(key)?, tenant, secret)?),
        ),
        Checked::Endpoint {
            endpoint,
            secret: None,
        } => (Some(endpoint.as_str()), None, true, None),
        Checked::Hosted { roles } => (None, Some(roles), false, None),
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Locked, so an administrator storing a secret while an operator's change is in flight cannot slip
    // it through between the check below and the write.
    let stored = transaction
        .query_opt(
            "SELECT secret IS NOT NULL FROM transcribers
             WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?;
    let existed = stored.is_some();
    // An operator acting as the organisation may not change a transcriber that holds a secret, whatever
    // the change is: the endpoint is where that secret is sent next, so keeping it while moving the
    // address would hand it to a host the operator chose. The whole record is closed rather than the
    // secret field, which is the rule `audit::Actor` states and the reason it is decided here against the
    // locked row rather than in the API. One that holds none stays an operator's to fix.
    by.may_change_what_holds_a_secret(
        "the transcriber",
        stored.as_ref().is_some_and(|row| row.get(0)),
    )?;
    if let Some(roles) = roles {
        refuse_a_role_that_cannot_do_the_job(&transaction, tenant, roles).await?;
    }
    transaction
        .execute(
            "INSERT INTO transcribers (tenant_id, kind, endpoint, secret,
                 speech_to_text_id, local_speech_to_text, language_model_id)
             VALUES ($1::text::uuid, $2, $3, $5::bytea,
                 $6::text::uuid, $7, $8::text::uuid)
             ON CONFLICT (tenant_id) DO UPDATE SET
                 kind = excluded.kind,
                 endpoint = excluded.endpoint,
                 -- Keeping it is said outright rather than inferred from a null, because a hosted
                 -- transcriber's secret has to go and `coalesce` cannot express that: it would keep the
                 -- credential of the endpoint transcriber this row used to be, on a row the database
                 -- refuses to hold one on.
                 secret = CASE WHEN $4::boolean THEN transcribers.secret ELSE excluded.secret END,
                 speech_to_text_id = excluded.speech_to_text_id,
                 local_speech_to_text = excluded.local_speech_to_text,
                 language_model_id = excluded.language_model_id,
                 updated_at = now()",
            &[
                &tenant.as_str(),
                &checked.kind().as_str(),
                &endpoint,
                &keep,
                &sealed,
                &roles.and_then(|roles| roles.speech_to_text.configured().map(AiModelId::as_str)),
                &roles.and_then(|roles| roles.speech_to_text.local()),
                &roles.and_then(|roles| roles.language_model.as_ref().map(AiModelId::as_str)),
            ],
        )
        .await?;
    let transcriber = fetch(&transaction, tenant).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        if existed {
            "transcriber.changed"
        } else {
            "transcriber.configured"
        },
        // The host, never the secret and never the whole URL's path, which can carry a token somebody put
        // there. The host is the disclosure: it is where a caller's voice goes. A hosted transcriber has
        // no host of its own, so the kind is what the log says instead — the deployment's runtime address
        // is configuration and is in the start-up log already.
        transcriber
            .host
            .as_deref()
            .unwrap_or_else(|| transcriber.kind.as_str()),
    )
    .await?;
    transaction.commit().await?;
    tracing::info!(
        organisation = %tenant,
        kind = transcriber.kind.as_str(),
        host = transcriber.host.as_deref().unwrap_or("this deployment's own runtime"),
        protected = transcriber.protected,
        has_secret = transcriber.has_secret,
        "the organisation's transcriber was set"
    );
    Ok(transcriber)
}

/// Remove the organisation's transcriber. Every Transcribe step then takes its `failed` port, which is
/// what having none has always meant, so this is never refused on account of a flow.
///
/// Its live sessions go with it: a transcriber that is no longer configured has nothing to authenticate a
/// post with, so leaving the rows would leave tokens naming calls nothing may post for.
pub async fn remove(database: &Database, by: Actor<'_>, tenant: &TenantId) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let removed = transaction
        .execute(
            "DELETE FROM transcribers WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    if removed == 0 {
        return Err(Error::NotFound("transcriber"));
    }
    let sessions = transaction
        .execute(
            "DELETE FROM transcription_sessions WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    audit::record(&transaction, Some(tenant), by, "transcriber.removed", "").await?;
    transaction.commit().await?;
    tracing::info!(
        organisation = %tenant,
        sessions,
        "the organisation's transcriber was removed, and its live sessions with it"
    );
    Ok(())
}

async fn fetch(client: &impl GenericClient, tenant: &TenantId) -> Result<Transcriber> {
    let row = client
        .query_opt(
            &format!("SELECT {COLUMNS} {FROM} WHERE transcribers.tenant_id = $1::text::uuid"),
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("transcriber"))?;
    from_row(&row)
}

/// How the organisation's transcriber is to be reached, for a Transcribe step to point the media engine
/// at. On the call's path, so it is one query and no more.
///
/// Returns [`Reach`] rather than an [`Endpoint`] so core says nothing about the deployment's own
/// configuration: the adapter knows where the runtime is, and this knows whether the transcriber wants
/// it. The same division [`crate::voice_bots::reach`] makes, with the same type, because it is the same
/// question about the same two kinds.
///
/// The address only — never the secret, and never the provider keys a hosted transcriber will be given.
/// Both are read on the route a transcript arrives on, which is the one place a credential is being
/// checked; nothing on the path that starts a transcription needs either, so nothing on that path opens
/// them.
///
/// `None` where the organisation has configured no transcriber, which is the ordinary state and makes the
/// Transcribe step take its `failed` port.
pub async fn reach(database: &Database, tenant: &TenantId) -> Result<Option<Reach>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT kind, endpoint FROM transcribers WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    match TranscriberKind::from_stored(row.get(0))? {
        TranscriberKind::Hosted => Ok(Some(Reach::HostedRuntime)),
        TranscriberKind::Endpoint => {
            let stored: Option<String> = row.get(1);
            let stored = stored.ok_or(Error::Corrupt {
                what: "transcriber",
                reason: "it is reached at an endpoint and has none".to_owned(),
            })?;
            Endpoint::parse(&stored)
                .map(|endpoint| Some(Reach::At(endpoint)))
                .map_err(|error| Error::Corrupt {
                    what: "transcriber",
                    reason: error.to_string(),
                })
        }
    }
}

/// Everything the deployment's own runtime needs to transcribe one of `tenant`'s calls, with each
/// provider's key opened under the master key.
///
/// **This is the only place a provider key is put into something that can be serialized on the
/// transcription path, and its lifetime is one HTTP response.** It is called from the route that serves a
/// call's brief, once the presented credential has been checked against the runtime's token, and the value
/// is dropped when that response is written. Nothing stores it: the session row holds the call's
/// identifier and whether a summary was asked for, and has never held a credential.
///
/// Refused for a transcriber somebody else runs. That is not a courtesy — it is the rule that an endpoint
/// transcriber is never handed this organisation's credentials, stated where the credentials are read.
pub async fn runtime_configuration(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
) -> Result<HostedTranscription> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT transcribers.kind,
                     speech_to_text_provider.id::text, speech_to_text_provider.kind,
                     speech_to_text_provider.base_url, speech_to_text_provider.api_key,
                     speech_to_text.model, speech_to_text.language,
                     transcribers.local_speech_to_text,
                     language_model_provider.id::text, language_model_provider.kind,
                     language_model_provider.base_url, language_model_provider.api_key,
                     language_model.model
                 {FROM} WHERE transcribers.tenant_id = $1::text::uuid"
            ),
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("transcriber"))?;
    if TranscriberKind::from_stored(row.get(0))? != TranscriberKind::Hosted {
        return Err(Error::Conflict(
            "that transcriber is one somebody else runs, so it holds its own credentials and is not given this organisation's".to_owned(),
        ));
    }
    let speech_to_text = match row.get::<_, Option<String>>(7) {
        Some(local) => crate::voice_bots::local_runtime_role(local),
        None => {
            let mut role = crate::voice_bots::runtime_role_from_row(&row, key, 1)?;
            role.language = row.get(6);
            role
        }
    };
    // Absent rather than refused, because an organisation that wants no summaries is fully configured.
    // The runtime reads the absence as "post the transcript and say the summary was not made".
    let language_model = match row.get::<_, Option<String>>(8) {
        Some(_) => Some(crate::voice_bots::runtime_role_from_row(&row, key, 8)?),
        None => None,
    };
    Ok(HostedTranscription {
        speech_to_text,
        language_model,
    })
}

/// Whether `tenant`'s transcriber names the model `id` for one of its jobs.
///
/// Read before a model is deleted, so the refusal says that the organisation's transcriber would stop
/// working instead of surfacing a foreign-key error. The constraints are still there behind this, for two
/// administrators racing between the check and the delete.
pub async fn uses(client: &impl GenericClient, tenant: &TenantId, id: &str) -> Result<bool> {
    if !is_uuid(id) {
        return Ok(false);
    }
    Ok(client
        .query_opt(
            "SELECT 1 FROM transcribers
             WHERE tenant_id = $1::text::uuid
               AND $2::text::uuid IN (speech_to_text_id, language_model_id)",
            &[&tenant.as_str(), &id],
        )
        .await?
        .is_some())
}

/// Which credential authorises reading a brief and posting a transcript for `tenant`'s sessions.
///
/// `None` where the organisation has no transcriber at all, which is answered the same way a wrong secret
/// is on the routes that call this: a service learns nothing about what exists.
pub async fn authentication(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
) -> Result<Option<TranscriberAuthentication>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT secret, kind FROM transcribers WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    if TranscriberKind::from_stored(row.get(1))? == TranscriberKind::Hosted {
        return Ok(Some(TranscriberAuthentication::TheRuntime));
    }
    let Some(sealed) = row.get::<_, Option<Vec<u8>>>(0) else {
        return Ok(Some(TranscriberAuthentication::NoSecret));
    };
    let opened = seal::open(
        sealing_key(key)?,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, tenant.as_str()),
        &sealed,
    )
    .map_err(|error| Error::Corrupt {
        what: "transcriber secret",
        reason: format!("it will not open: {error}"),
    })?;
    Ok(Some(TranscriberAuthentication::Secret(
        TranscriberSecret::new(String::from_utf8(opened).map_err(|_| Error::Corrupt {
            what: "transcriber secret",
            reason: "it is not text".to_owned(),
        })?),
    )))
}

/// Open a session naming `sip_call_id` to the transcriber, and return the token that names it.
///
/// Expired rows are swept in the same statement that opens one, which is the whole of the housekeeping:
/// the table is written only here, so the moment a session is opened is the only moment it can have grown.
/// The same shape an operator view's links are pruned with — and with the same consequence, stated so
/// nobody reads it as a leak: one abandoned session legitimately sits past its `expires_at` until the next
/// one is opened. It names nothing in the meantime, because every read checks the expiry.
pub async fn open_session(
    database: &Database,
    tenant: &TenantId,
    sip_call_id: &str,
    summarise: bool,
    now: jiff::Timestamp,
) -> Result<String> {
    let token = crate::password::random_hex(SESSION_TOKEN_BYTES)?;
    let expires_at = now
        .checked_add(
            jiff::SignedDuration::try_from(SESSION_LIFETIME).map_err(|_| Error::Corrupt {
                what: "transcription session",
                reason: "its lifetime is not a duration".to_owned(),
            })?,
        )
        .map_err(|_| Error::Corrupt {
            what: "transcription session",
            reason: "its expiry is out of range".to_owned(),
        })?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let swept = transaction
        .execute(
            "DELETE FROM transcription_sessions WHERE expires_at <= $1::text::timestamptz",
            &[&now.to_string()],
        )
        .await?;
    transaction
        .execute(
            "INSERT INTO transcription_sessions (token, tenant_id, sip_call_id, summarise, expires_at)
             VALUES ($1, $2::text::uuid, $3, $4, $5::text::timestamptz)",
            &[
                &token,
                &tenant.as_str(),
                &sip_call_id,
                &summarise,
                &expires_at.to_string(),
            ],
        )
        .await?;
    transaction.commit().await?;
    if swept > 0 {
        tracing::debug!(swept, "expired transcription sessions were swept");
    }
    Ok(token)
}

/// The session `token` names, or `None` where it names none: never minted, already past its expiry, or
/// belonging to an organisation whose transcriber has been removed.
///
/// One answer for all of those on purpose. The routes that call this answer `404` either way, so nothing
/// can be learnt about which tokens exist by presenting one.
pub async fn session(
    database: &Database,
    token: &str,
    now: jiff::Timestamp,
) -> Result<Option<Session>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT tenant_id::text, sip_call_id, summarise FROM transcription_sessions
             WHERE token = $1 AND expires_at > $2::text::timestamptz",
            &[&token, &now.to_string()],
        )
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(Session {
        tenant: TenantId::new(row.get::<_, String>(0)),
        brief: SessionBrief {
            call_id: row.get(1),
            summarise: row.get(2),
        },
    }))
}

/// How many sessions `tenant` has open, for the steady-state leak test this crate's stores all carry.
pub async fn open_sessions(database: &Database, tenant: &TenantId) -> Result<i64> {
    let connection = database.get().await?;
    Ok(connection
        .query_one(
            "SELECT count(*) FROM transcription_sessions WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .get(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_compared_in_constant_time_and_never_shown() {
        let secret = TranscriberSecret::new("a-secret-long-enough");
        assert!(secret.matches("a-secret-long-enough"));
        assert!(!secret.matches("a-secret-long-enoug"));
        assert!(!secret.matches(""));
        // The whole point of the type: nothing about it reaches a log or a message.
        let shown = format!("{secret:?}");
        assert!(
            !shown.contains("a-secret"),
            "a transcriber's secret must not be printable: {shown}"
        );
    }

    #[test]
    fn a_secret_too_short_to_tell_a_stranger_apart_is_refused() {
        let message = checked_secret(Some(&TranscriberSecret::new("short")))
            .expect_err("a five-character secret is refused")
            .to_string();
        assert!(
            message.contains(&MIN_SECRET_CHARS.to_string()),
            "the refusal must say how long a secret has to be: {message}"
        );
        // And an absent or blank one is not a refusal: it keeps whatever is stored.
        assert!(checked_secret(None).expect("accepted").is_none());
        assert!(
            checked_secret(Some(&TranscriberSecret::new("   ")))
                .expect("accepted")
                .is_none()
        );
        assert!(
            checked_secret(Some(&TranscriberSecret::new("s".repeat(MIN_SECRET_CHARS))))
                .expect("accepted")
                .is_some()
        );
    }

    /// The settings every client sent before the hosted kind existed: an address and nothing else.
    fn at(endpoint: &str) -> TranscriberSettings {
        TranscriberSettings {
            kind: None,
            endpoint: Some(endpoint.to_owned()),
            secret: None,
            speech_to_text: None,
            local_speech_to_text: None,
            language_model: None,
        }
    }

    /// A uuid that is one, so `is_uuid` and the column cast both accept it.
    fn identifier(last: u8) -> String {
        format!("bbbbbbbb-0000-4000-8000-0000000000{last:02}")
    }

    /// A hosted transcriber with a configured recogniser and no summaries.
    fn hosted() -> TranscriberSettings {
        TranscriberSettings {
            kind: Some(TranscriberKind::Hosted),
            endpoint: None,
            secret: None,
            speech_to_text: Some(AiModelId::new(identifier(1))),
            local_speech_to_text: None,
            language_model: None,
        }
    }

    fn invalid_message<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// `checked` on a deployment that runs transcription, which is what the hosted tests are about.
    fn checked_here(settings: &TranscriberSettings) -> Result<Checked> {
        checked(settings, true)
    }

    #[test]
    fn a_transcriber_naming_no_kind_is_one_somebody_else_runs_which_is_what_every_one_was() {
        let stored: TranscriberSettings =
            serde_json::from_str(r#"{"endpoint":"wss://transcribe.example.com/calls"}"#)
                .expect("the shape every client sent before this existed");
        assert_eq!(stored.kind, None);
        assert_eq!(
            checked_here(&stored).expect("accepted").kind(),
            TranscriberKind::Endpoint
        );
    }

    #[test]
    fn a_hosted_transcriber_takes_no_address_and_no_secret_of_its_own() {
        let with_address = TranscriberSettings {
            endpoint: Some("wss://transcribe.example.com/calls".to_owned()),
            ..hosted()
        };
        let message = invalid_message(checked_here(&with_address));
        assert!(message.contains("no address"), "{message}");
        let with_secret = TranscriberSettings {
            secret: Some(TranscriberSecret::new("a-transcriber-secret-value")),
            ..hosted()
        };
        let message = invalid_message(checked_here(&with_secret));
        assert!(message.contains("no secret"), "{message}");
        assert!(
            !message.contains("a-transcriber-secret-value"),
            "the secret leaks into {message}"
        );
        // The control: the same transcriber with neither is accepted.
        assert!(checked_here(&hosted()).is_ok());
    }

    #[test]
    fn a_transcriber_somebody_else_runs_is_never_given_one_of_this_organisations_models() {
        for (settings, field) in [
            (
                TranscriberSettings {
                    speech_to_text: Some(AiModelId::new(identifier(1))),
                    ..at("wss://transcribe.example.com/calls")
                },
                "recogniser",
            ),
            (
                TranscriberSettings {
                    local_speech_to_text: Some("small".to_owned()),
                    ..at("wss://transcribe.example.com/calls")
                },
                "recogniser",
            ),
            (
                TranscriberSettings {
                    language_model: Some(AiModelId::new(identifier(2))),
                    ..at("wss://transcribe.example.com/calls")
                },
                "language model",
            ),
        ] {
            let message = invalid_message(checked_here(&settings));
            assert!(message.contains(field), "{message}");
            assert!(message.contains("runs its own"), "{message}");
        }
        // The control: without any of them the same address is accepted.
        assert!(checked_here(&at("wss://transcribe.example.com/calls")).is_ok());
    }

    #[test]
    fn a_hosted_transcriber_hears_the_call_with_exactly_one_recogniser() {
        let both = TranscriberSettings {
            local_speech_to_text: Some("small".to_owned()),
            ..hosted()
        };
        assert!(
            invalid_message(checked_here(&both)).contains("not two"),
            "two recognisers were accepted"
        );
        let neither = TranscriberSettings {
            speech_to_text: None,
            ..hosted()
        };
        assert!(
            invalid_message(checked_here(&neither)).contains("hear the call"),
            "no recogniser was accepted"
        );
        // The controls: one of each, configured or local.
        assert!(checked_here(&hosted()).is_ok());
        assert!(
            checked_here(&TranscriberSettings {
                speech_to_text: None,
                local_speech_to_text: Some("small".to_owned()),
                ..hosted()
            })
            .is_ok()
        );
    }

    #[test]
    fn a_hosted_transcriber_needs_no_language_model_and_takes_one_where_it_wants_summaries() {
        // The optional half, stated as a test because it is the one asymmetry with a hosted bot: an
        // organisation that only wants transcripts configures nothing for summaries and nothing is ever
        // sent to one.
        match checked_here(&hosted()).expect("accepted") {
            Checked::Hosted { roles } => assert!(roles.language_model.is_none()),
            other => panic!("expected a hosted transcriber, got {other:?}"),
        }
        match checked_here(&TranscriberSettings {
            language_model: Some(AiModelId::new(identifier(2))),
            ..hosted()
        })
        .expect("accepted")
        {
            Checked::Hosted { roles } => {
                assert_eq!(
                    roles.language_model.as_ref().map(AiModelId::as_str),
                    Some(identifier(2).as_str())
                );
            }
            other => panic!("expected a hosted transcriber, got {other:?}"),
        }
    }

    #[test]
    fn a_hosted_transcriber_is_refused_where_the_deployment_runs_none_and_accepted_where_it_does() {
        // The positive control matters here more than usual: the refusal is about the deployment and not
        // about the settings, so the same settings have to be accepted with the runtime configured or this
        // test would pass against a `checked` that refused every hosted transcriber.
        match checked(&hosted(), false) {
            Err(Error::Conflict(message)) => {
                assert!(message.contains("runs no transcription"), "{message}");
                assert!(
                    message.contains(environment::VOICE_RUNTIME_URL),
                    "the refusal does not name what to set: {message}"
                );
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert!(checked(&hosted(), true).is_ok());
        // And an endpoint transcriber is unaffected by the deployment's own configuration, which is the
        // whole of "the overlay not deployed behaves exactly as before".
        assert!(checked(&at("wss://transcribe.example.com/calls"), false).is_ok());
    }

    #[test]
    fn a_local_recognisers_identifier_is_one_word_of_printable_ascii() {
        assert_eq!(checked_local_model("  small\n").expect("accepted"), "small");
        assert!(invalid_message(checked_local_model("   ")).contains("needs a name"));
        assert!(invalid_message(checked_local_model("two words")).contains("no spaces"));
        assert!(checked_local_model(&"s".repeat(MAX_LOCAL_MODEL + 1)).is_err());
    }

    #[test]
    fn every_kind_that_serves_one_of_these_jobs_is_one_the_runtime_can_reach() {
        // **The claim this pins is that nothing is narrowed**, which is the whole reason there is no gate
        // in front of a hosted transcriber's recogniser: the runtime's pinned dependency set covers both
        // kinds that recognise speech and both that serve a language model. If a fifth provider kind ever
        // arrives, this fails and whoever adds it has to say which half is true.
        for kind in ProviderKind::ALL {
            for role in Role::ALL {
                assert_eq!(
                    role.can_be_served_by(kind),
                    kind.serves(role.capability()),
                    "{kind:?} and {role:?} disagree about who can do the job"
                );
            }
        }
        // Both recognisers, named, so the list above is not vacuously true of an empty set.
        assert!(Role::SpeechToText.can_be_served_by(ProviderKind::OpenAiCompatible));
        assert!(Role::SpeechToText.can_be_served_by(ProviderKind::Deepgram));
        assert!(Role::LanguageModel.can_be_served_by(ProviderKind::OpenAiCompatible));
        assert!(Role::LanguageModel.can_be_served_by(ProviderKind::Anthropic));
        // And a kind that speaks and does not listen serves neither of these jobs, which is why its
        // absence from a hosted transcriber is not a narrowing: a recogniser cannot exist on it.
        assert!(!ProviderKind::Cartesia.serves(Capability::SpeechToText));
        assert!(!Role::SpeechToText.can_be_served_by(ProviderKind::Cartesia));
        assert!(!Role::LanguageModel.can_be_served_by(ProviderKind::Cartesia));
    }

    #[test]
    fn what_each_kind_sends_is_a_different_sentence_and_each_names_what_it_actually_does() {
        // **The disclosure requirement, as a test rather than as a comment.** The two kinds send a call's
        // audio to materially different places, and the whole value of the sentence is that it says which.
        // A wording shared between them would pass a spellcheck and mislead an administrator about whether
        // their callers' voices leave the building.
        let theirs = TranscriberKind::Endpoint.sends();
        let ours = TranscriberKind::Hosted.sends();
        assert_ne!(theirs, ours);

        // Both are honest about what is sent: both parties, continuously, for the whole call.
        for sentence in [theirs, ours] {
            assert!(sentence.contains("both parties"), "{sentence}");
            assert!(sentence.contains("continuously"), "{sentence}");
            assert!(sentence.contains("until the call ends"), "{sentence}");
        }

        // The endpoint kind says nothing about this machine, because the audio does not stay on it.
        assert!(
            !theirs.contains("this machine"),
            "the endpoint wording implies the audio stays here: {theirs}"
        );

        // **The hosted kind says both hops.** The first is to the deployment's own runtime and leaves
        // nothing; where the second goes depends on the recogniser named, and the sentence has to say so
        // rather than implying either that nothing ever leaves or that everything always does.
        assert!(ours.contains("own runtime"), "{ours}");
        assert!(ours.contains("loopback"), "{ours}");
        assert!(
            ours.contains("nothing leaves this machine for it"),
            "the hosted wording does not say the first hop stays here: {ours}"
        );
        assert!(
            ours.contains("Where the audio goes next"),
            "the hosted wording does not say there is a second hop: {ours}"
        );
        assert!(
            ours.contains("over the internet"),
            "the hosted wording does not admit a configured provider is reached off this machine: {ours}"
        );
        assert!(
            ours.contains("loads into its own process"),
            "the hosted wording does not say a model the runtime loads reaches nothing: {ours}"
        );
        // **Both halves, and neither alone.** The second hop depends on the recogniser chosen, so a
        // wording that promised only one of them would be the misleading kind: "it never leaves" to
        // somebody about to point it at a cloud recogniser, or "it always leaves" to somebody running one
        // in the runtime's own process.
        assert!(
            ours.contains("named below"),
            "the hosted wording does not say the second hop is a setting on this page: {ours}"
        );
    }

    #[test]
    fn no_two_kinds_capabilities_or_roles_share_a_disclosure_sentence() {
        // Every sentence any console prints about what leaves the machine, in one list. A duplicate here
        // is a disclosure describing something it is not about, which is exactly how a sentence written for
        // one feature comes to be shown for another — and it is how a reader would be told that
        // transcribing a call sends what generating a prompt sends.
        let mut sentences: Vec<(&'static str, &'static str)> = Vec::new();
        for kind in [TranscriberKind::Endpoint, TranscriberKind::Hosted] {
            sentences.push(("transcriber kind", kind.sends()));
            sentences.push(("transcriber summary", kind.summary_sends()));
        }
        for role in Role::ALL {
            sentences.push(("transcriber role", role.sends()));
        }
        for role in crate::voice_bots::Role::ALL {
            sentences.push(("voice bot role", role.sends()));
        }
        // Listed rather than iterated, because `Capability` has no `ALL`: a new one added without being
        // added here is the only way this list goes stale, and the compiler cannot say so. The match below
        // is what makes it say so.
        for capability in [
            Capability::TextToSpeech,
            Capability::SpeechToText,
            Capability::LanguageModel,
        ] {
            match capability {
                // Exhaustive on purpose: a fourth capability stops this compiling, which is the reminder
                // to put its sentence in the list above.
                Capability::TextToSpeech | Capability::SpeechToText | Capability::LanguageModel => {
                }
            }
            sentences.push(("provider capability", capability.sends()));
        }
        for (index, (what, sentence)) in sentences.iter().enumerate() {
            for (other_what, other) in sentences.iter().skip(index + 1) {
                assert_ne!(
                    sentence, other,
                    "the {what} and the {other_what} disclosure are the same sentence"
                );
            }
        }
        // And the one that has bitten before, pinned on its own: a transcriber's audio sentence must not
        // read like a prompt's, which sends text somebody typed rather than a caller's voice.
        let prompt = crate::ai::providers::Capability::TextToSpeech.sends();
        for kind in [TranscriberKind::Endpoint, TranscriberKind::Hosted] {
            assert_ne!(kind.sends(), prompt);
            assert!(
                !kind.sends().contains("No caller"),
                "a transcriber claims no caller audio is sent: {}",
                kind.sends()
            );
        }
        // A role the runtime serves itself claims to send nothing, and says where "nothing" means.
        for role in Role::ALL {
            assert!(
                role.sends_when_local()
                    .contains("never leaves this machine"),
                "a local model claims to send something: {}",
                role.sends_when_local()
            );
        }
    }

    #[test]
    fn a_callers_voice_may_cross_tls_or_loopback_and_nothing_else() {
        assert!(checked_endpoint("wss://transcribe.example.com/calls").is_ok());
        assert!(checked_endpoint("ws://127.0.0.1:9100/calls").is_ok());
        assert!(checked_endpoint("ws://[::1]:9100").is_ok());
        // The one that matters: plain ws to somewhere else would put every caller's voice on the wire in
        // clear text, and the refusal says so rather than only refusing.
        let message = checked_endpoint("ws://transcribe.example.com/calls")
            .expect_err("plain ws to a named host is refused")
            .to_string();
        assert!(
            message.contains("clear text") && message.contains("wss://"),
            "the refusal must say what is wrong and what to do instead: {message}"
        );
    }
}
