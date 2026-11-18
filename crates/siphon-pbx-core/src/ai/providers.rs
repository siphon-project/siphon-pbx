//! The AI providers an organisation configures, and the voices it has set up on them.
//!
//! A provider is a credential and an endpoint, nothing more: its [`ProviderKind`] says which dialect to
//! speak, its base URL says where, and its key is sealed under the master key ([`crate::seal`]) with the
//! table, the column and the provider's id bound to it. The key is write-only: it goes in a body and
//! never comes back out in one, and a provider as read back says only whether it has one.
//!
//! **Local and hosted are the same kind of thing here.** A provider is reached by base URL, so an
//! endpoint on the organisation's own hardware is configured exactly as a hosted one is, with the same
//! kinds, the same voices and the same code path. [`Hosting`] records which the administrator says it
//! is, because an administrator knows and the PBX cannot: nothing here verifies it, and nothing the
//! console tells an administrator about what leaves the machine rests on it. What the console shows is
//! the host of the base URL, which is a fact rather than a declaration.
//!
//! Two rules about the credential are enforced rather than advised, since a key in clear text would be
//! worse than no feature:
//!
//!   * plain HTTP is only ever allowed to an endpoint the administrator declared local;
//!   * a key is only stored for an endpoint that can carry it, which means `https` or a loopback
//!     address written out.
//!
//! Nothing here is required. No provider configured is the normal state, prompts are recorded and
//! uploaded as they always were, and a prompt that was generated is an ordinary prompt afterwards.

use std::fmt;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, is_foreign_key_violation};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::{AiModelId, AiProviderId, AiVoiceId, TenantId, clean_name, is_uuid};

/// The longest base URL accepted, matching the column.
const MAX_BASE_URL: usize = 512;
/// The longest key accepted, in characters. Every published key format is far under this.
const MAX_API_KEY_CHARS: usize = 512;
/// The longest model or voice identifier accepted, matching the columns.
const MAX_IDENTIFIER: usize = 128;
/// The longest language tag accepted, matching the column. A BCP 47 tag is far under this.
const MAX_LANGUAGE: usize = 32;
/// Where a provider's key is sealed: the table and column, with the provider's id as the row.
const SEALED_TABLE: &str = "ai_providers";
const SEALED_COLUMN: &str = "api_key";

/// A setting that is one of a few words, the same word in the database and in JSON.
macro_rules! word_setting {
    ($(#[$meta:meta])* $name:ident, $what:literal {
        $($(#[$variant_meta:meta])* $variant:ident = $word:literal,)+
    }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$variant_meta])* #[serde(rename = $word)] $variant,)+
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $word,)+
                }
            }

            pub(crate) fn from_stored(word: &str) -> Result<Self> {
                match word {
                    $($word => Ok(Self::$variant),)+
                    other => Err(Error::Corrupt {
                        what: "ai provider",
                        reason: format!("{other:?} is not a {}", $what),
                    }),
                }
            }
        }
    };
}

word_setting!(
    /// Which provider's interface an endpoint speaks. It is the dialect and not the company: an
    /// endpoint anywhere that serves the same route, on the organisation's own hardware or not, is
    /// reached with the same kind and a base URL of its own.
    ProviderKind, "provider kind" {
        Cartesia = "cartesia",
        Deepgram = "deepgram",
        /// The `v1` shape the hosted service that defined it serves, and which a self-hosted server
        /// implementing the same routes serves too — including a local one that only implements some of
        /// them, which is why a capability is configured rather than assumed.
        OpenAiCompatible = "openai-compatible",
        /// The `v1/messages` shape: one instruction field beside a list of messages, and the key in a
        /// header of its own. A language model and nothing else.
        ///
        /// Named for the vendor, like the two speech kinds above, because that is what an administrator
        /// is looking for when they pick one. A gateway or a proxy that speaks the same shape is
        /// configured as this kind with a base URL of its own, which is the whole reason a provider is
        /// reached by base URL rather than by name.
        Anthropic = "anthropic",
    }
);

word_setting!(
    /// What a provider is set up to do. A provider is a kind *and* a capability: the pair decides which
    /// path a call goes to, which dialect the body is in, and — the part that matters to whoever agrees
    /// to it — what leaves this machine.
    ///
    /// One kind can serve several. The same account, one base URL and one sealed key can speak text and
    /// recognise it on two different paths, so the capability belongs to what an organisation sets up on
    /// a provider rather than to the provider row.
    Capability, "capability" {
        /// Turning a prompt an administrator wrote into audio. [`crate::ai::speech`].
        TextToSpeech = "text-to-speech",
        /// Turning a call's recorded audio into a transcript. Carried out by the transcription
        /// service the media tee streams to, not in this process; what is here is the configuration
        /// it is given and the disclosure an administrator reads before agreeing to it.
        SpeechToText = "speech-to-text",
        /// Asking a model about text we already have, which for a call is its transcript. Carried out
        /// by the same service, for the same reason.
        LanguageModel = "language-model",
        /// Drafting a call flow from a description an administrator writes. [`crate::ai::copilot`].
        ///
        /// **Separate from [`Self::LanguageModel`] although the endpoint and the dialect are the same**,
        /// because a capability is "what leaves this machine" and these two send different things. A
        /// language model is sent what was said on a call; this is sent what an administrator typed
        /// together with the organisation's own directory — its extension numbers, trunk names, prompt
        /// names, schedules and queues. Neither sentence covers the other, and [`Self::sends`] is the
        /// single definition the console prints, so one word for both would have printed a false one.
        ///
        /// What that buys, and the reason it is worth a second row to configure: consent is per
        /// capability. An organisation that set a language model up to summarise its transcripts has not
        /// thereby agreed to send its directory anywhere.
        ///
        /// Carried out **in this process**, which makes it the second such capability after speaking.
        FlowCopilot = "flow-copilot",
    }
);

word_setting!(
    /// Where an endpoint runs, as the administrator declares it.
    Hosting, "hosting" {
        /// Somebody else's service, reached over the internet.
        Cloud = "cloud",
        /// The organisation's own hardware.
        Local = "local",
    }
);

impl ProviderKind {
    /// Every kind, for the catalogue the console offers.
    pub const ALL: [Self; 4] = [
        Self::Cartesia,
        Self::Deepgram,
        Self::OpenAiCompatible,
        Self::Anthropic,
    ];

    /// Whether this kind's voice is named by a voice identifier beside the model, or by the model on its
    /// own. One provider's models each *are* a voice, so a voice identifier beside it would be a field
    /// with nowhere to go.
    pub fn needs_a_voice_identifier(self) -> bool {
        match self {
            Self::Cartesia | Self::OpenAiCompatible => true,
            Self::Deepgram | Self::Anthropic => false,
        }
    }

    /// What this kind's published interface serves, in the order the console offers it.
    ///
    /// Read from each provider's own documentation rather than assumed from the others. Two are worth
    /// stating because guessing them wrongly would be a broken feature that looked configured:
    /// one serves speech in both directions under one key, and the `v1` shape covers all three — which
    /// is what lets a self-hosted endpoint stand in for a hosted one. A stock build of the usual
    /// self-hosted server serves speech-to-*text* and a language model but no synthesis, and that is
    /// exactly why a capability is set up per model instead of being inferred from the kind.
    pub fn capabilities(self) -> &'static [Capability] {
        match self {
            Self::Cartesia => &[Capability::TextToSpeech],
            Self::Deepgram => &[Capability::TextToSpeech, Capability::SpeechToText],
            Self::OpenAiCompatible => &[
                Capability::TextToSpeech,
                Capability::SpeechToText,
                Capability::LanguageModel,
                Capability::FlowCopilot,
            ],
            Self::Anthropic => &[Capability::LanguageModel, Capability::FlowCopilot],
        }
    }

    /// Whether this kind serves `capability` at all.
    pub fn serves(self, capability: Capability) -> bool {
        self.capabilities().contains(&capability)
    }

    /// The path appended to the base URL for `capability`, or none where this kind does not serve it.
    /// Stated here so the console can show an administrator the whole URL a call will use rather than
    /// leaving them to guess, and so no shape of a request is duplicated in the browser.
    pub fn path_for(self, capability: Capability) -> Option<&'static str> {
        Some(match (self, capability) {
            (Self::Cartesia, Capability::TextToSpeech) => "/tts/bytes",
            (Self::Deepgram, Capability::TextToSpeech) => "/v1/speak",
            (Self::Deepgram, Capability::SpeechToText) => "/v1/listen",
            (Self::OpenAiCompatible, Capability::TextToSpeech) => "/v1/audio/speech",
            (Self::OpenAiCompatible, Capability::SpeechToText) => "/v1/audio/transcriptions",
            (Self::OpenAiCompatible, Capability::LanguageModel) => "/v1/chat/completions",
            (Self::Anthropic, Capability::LanguageModel) => "/v1/messages",
            // Drafting a flow is one question to a language model, so it goes to the same route. The
            // arms are written out rather than folded in with the one above: the path is a property of
            // the pair, and two capabilities happening to share one today is not a reason to lose the
            // place where a third would have to say which route it takes.
            (Self::OpenAiCompatible, Capability::FlowCopilot) => "/v1/chat/completions",
            (Self::Anthropic, Capability::FlowCopilot) => "/v1/messages",
            _ => return None,
        })
    }

    /// The path a generation appends, where this kind speaks at all.
    pub fn speech_path(self) -> Option<&'static str> {
        self.path_for(Capability::TextToSpeech)
    }
}

impl Capability {
    /// Every capability, in the order the console offers them. A kind serves a subset
    /// ([`ProviderKind::capabilities`]); this is the whole set, so a test that sweeps them cannot go
    /// stale when one is added.
    pub const ALL: [Self; 4] = [
        Self::TextToSpeech,
        Self::SpeechToText,
        Self::LanguageModel,
        Self::FlowCopilot,
    ];

    /// What a call to a provider set up for this capability sends off this machine, said in a sentence
    /// the console prints as it stands.
    ///
    /// This is the one thing an administrator has to be told plainly, so it is written once, here, where
    /// the code that builds the request can be read beside it — not in the browser, where it would drift
    /// from what is actually sent.
    pub fn sends(self) -> &'static str {
        match self {
            Self::TextToSpeech => {
                "the text you write for a prompt. No caller's audio, no call detail and no phone numbers."
            }
            Self::SpeechToText => {
                "the recorded audio of every call a Transcribe step runs on \u{2014} the callers' own voices, both sides of the conversation."
            }
            Self::LanguageModel => {
                "the text of a call's transcript, which is what was said on the call."
            }
            // Deliberately longer and more specific than the others, because this is the one an
            // administrator is most likely to agree to without thinking. "It drafts a call flow" sounds
            // like a schema goes out; what actually goes out is the shape of their business.
            Self::FlowCopilot => {
                "what you type in the copilot, and this organisation's own directory: its extension numbers and names, trunk names, prompt names, flow names, voicemail boxes, schedules, toggles and queues. That is configuration about a real business, not just a schema. No caller's audio, no transcript and no call detail \u{2014} the copilot never reads a call."
            }
        }
    }

    /// What this capability sends when it is asked to work from the flow language alone, where it can.
    ///
    /// Only the copilot can: the other three have nothing to leave out. [`crate::ai::copilot::Sharing`]
    /// is the setting, and a draft made this way names placeholders an administrator then replaces, so the
    /// narrower disclosure is paid for in work rather than being free.
    pub fn sends_without_the_directory(self) -> Option<&'static str> {
        match self {
            Self::TextToSpeech | Self::SpeechToText | Self::LanguageModel => None,
            Self::FlowCopilot => Some(
                "what you type in the copilot, and nothing else. No extension number, trunk name, prompt name, flow name or queue of yours leaves this machine: the draft comes back naming placeholders, and you pick the real ones in the editor.",
            ),
        }
    }

    /// Whether what this sends came off a call rather than out of the console.
    ///
    /// Synthesis sends a sentence an administrator typed and the copilot sends what one typed beside the
    /// directory they built; the other two send what a caller said. That is a materially different thing
    /// to agree to, so the console is given the distinction as a fact rather than left to infer it from
    /// the wording above.
    ///
    /// **The copilot is `false` and that is load-bearing, not an oversight.** It is why the operator-view
    /// carve-out on a call's content does not reach it, and why reusing [`Self::LanguageModel`] for
    /// drafting would have been wrong twice over: a false sentence, and a true flag that is not true here.
    pub fn sends_call_content(self) -> bool {
        match self {
            Self::TextToSpeech | Self::FlowCopilot => false,
            Self::SpeechToText | Self::LanguageModel => true,
        }
    }

    /// Whether a model set up for this capability takes a language, which only a recogniser does.
    pub fn takes_a_language(self) -> bool {
        self == Self::SpeechToText
    }
}

/// A provider's key as submitted. Never shown: its `Debug` says nothing of it, and it cannot be
/// serialized.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct ApiKey(String);

impl ApiKey {
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    /// The key as a header value is formed from. Two callers: [`crate::ai::speech`], which puts it in a
    /// request header, and [`crate::voice_bots::runtime_configuration`], which puts it in one brief served
    /// to the deployment's own voice runtime over loopback.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ApiKey(..)")
    }
}

/// A provider as read back: whether it has a key, never the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Provider {
    pub id: AiProviderId,
    pub name: String,
    pub kind: ProviderKind,
    pub hosting: Hosting,
    pub base_url: String,
    /// The host of `base_url`: where an organisation's text goes, said as a fact rather than a setting.
    pub endpoint_host: String,
    pub has_api_key: bool,
    /// How many of the organisation's voices are set up on it.
    pub voices: u32,
    /// How many of the organisation's recognisers and language models are set up on it.
    pub models: u32,
    /// What this provider's kind serves, each with its path and what a call to it sends off the machine.
    /// Carried on the provider itself so the console can say what leaves for *this* provider's host
    /// without joining the answer to the catalogue.
    pub capabilities: Vec<CapabilityDescription>,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// A provider as created or changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSettings {
    pub name: String,
    pub kind: ProviderKind,
    pub hosting: Hosting,
    /// The prefix each call's path is appended to. Its kind's [`ProviderKind::default_base_url`] is
    /// what the console offers.
    pub base_url: String,
    /// Write-only. On a change, none (or an empty one) keeps the stored key.
    #[serde(default)]
    pub api_key: Option<ApiKey>,
}

/// A voice as read back, with the provider it is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Voice {
    pub id: AiVoiceId,
    pub name: String,
    pub provider_id: AiProviderId,
    pub provider_name: String,
    pub provider_kind: ProviderKind,
    pub provider_hosting: Hosting,
    /// Where speaking with this voice sends the text.
    pub endpoint_host: String,
    pub model: String,
    pub voice: Option<String>,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// A model as read back, with the provider it is on.
///
/// The counterpart of [`Voice`] for the two capabilities a voice does not cover. It carries no voice
/// identifier, because neither recognising speech nor asking a language model has one, and it carries a
/// [`Capability`], because the same provider can hold one of each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Model {
    pub id: AiModelId,
    pub name: String,
    pub capability: Capability,
    pub provider_id: AiProviderId,
    pub provider_name: String,
    pub provider_kind: ProviderKind,
    pub provider_hosting: Hosting,
    /// Where using this model sends what [`Capability::sends`] describes.
    pub endpoint_host: String,
    /// The whole URL a call with this model goes to, so the console never rebuilds it.
    pub endpoint_url: String,
    /// What leaves this machine when this model is used, in a sentence the console prints as it stands.
    pub sends: &'static str,
    pub model: String,
    pub language: Option<String>,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// A model as created or changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelSettings {
    pub name: String,
    pub capability: Capability,
    pub provider_id: AiProviderId,
    /// The provider's own model identifier.
    pub model: String,
    /// The language a recogniser should expect, as the provider spells it. None lets the provider decide.
    #[serde(default)]
    pub language: Option<String>,
}

/// Everything one call with a model needs, with the key opened. Not serializable, and it never leaves the
/// process except as a request to the endpoint it names.
#[derive(Debug)]
pub struct ConfiguredModel {
    pub kind: ProviderKind,
    pub capability: Capability,
    pub base_url: String,
    pub api_key: Option<ApiKey>,
    pub model: String,
    pub language: Option<String>,
    /// For a message that names what refused, without naming the credential.
    pub provider_name: String,
    pub model_name: String,
}

/// A voice as created or changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSettings {
    pub name: String,
    pub provider_id: AiProviderId,
    /// The provider's own model identifier.
    pub model: String,
    /// The provider's own voice identifier, for a kind whose model does not name the voice.
    #[serde(default)]
    pub voice: Option<String>,
}

/// Everything one generation needs, with the key opened. Not serializable, and it never leaves the
/// process except as a request to the endpoint it names.
#[derive(Debug)]
pub struct ConfiguredVoice {
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Option<ApiKey>,
    pub model: String,
    pub voice: Option<String>,
    /// For a message that names what refused, without naming the credential.
    pub provider_name: String,
    pub voice_name: String,
}

impl ProviderKind {
    /// The base URL the console offers for this kind. For a self-hosted endpoint the administrator
    /// replaces it; for a hosted one it is already right.
    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Cartesia => "https://api.cartesia.ai",
            Self::Deepgram => "https://api.deepgram.com",
            Self::OpenAiCompatible => "https://api.openai.com",
            Self::Anthropic => "https://api.anthropic.com",
        }
    }
}

/// One capability of one kind as the console lists it: where a call goes, and what it takes with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapabilityDescription {
    pub capability: Capability,
    /// The path a call for this capability appends to the base URL.
    pub path: &'static str,
    /// What leaves this machine, in a sentence the console prints as it stands.
    pub sends: &'static str,
    /// What leaves instead where this capability can be asked to work without the organisation's own
    /// data, which only the copilot can. Absent for the three that have nothing to leave out, so a
    /// console cannot offer a narrower choice where there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sends_without_the_directory: Option<&'static str>,
    /// Whether that came off a call rather than out of the console.
    pub sends_call_content: bool,
}

/// One kind as the console lists it: everything needed to draw the form for it, with no shape of a
/// request and no claim about what is sent duplicated in the browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindDescription {
    pub kind: ProviderKind,
    pub default_base_url: &'static str,
    /// What this kind serves, each with its path and its disclosure.
    pub capabilities: Vec<CapabilityDescription>,
    /// Whether a voice on this kind carries a voice identifier beside its model.
    pub needs_a_voice_identifier: bool,
}

/// Every kind the console can offer, in the order it offers them.
pub fn kinds() -> Vec<KindDescription> {
    ProviderKind::ALL
        .into_iter()
        .map(|kind| KindDescription {
            kind,
            default_base_url: kind.default_base_url(),
            capabilities: describe_capabilities(kind),
            needs_a_voice_identifier: kind.needs_a_voice_identifier(),
        })
        .collect()
}

/// A base URL as it will be stored: trimmed, without a trailing slash, and checkable.
///
/// The parse is deliberately by hand rather than through the HTTP client's URL type: the column holds a
/// text form this has to agree with exactly, and the rule about what may carry a credential is about the
/// host, which is the part worth being explicit over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseUrl {
    url: String,
    host: String,
    secure: bool,
}

impl BaseUrl {
    /// Parse a base URL, or say what is wrong with it.
    pub fn parse(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        let refused = |reason: &str| {
            Error::Invalid(format!(
                "{trimmed:?} is not an endpoint address: {reason}. Give one such as https://api.example.com, or http://127.0.0.1:8000 for an endpoint on this machine"
            ))
        };
        if trimmed.len() > MAX_BASE_URL {
            return Err(Error::Invalid(format!(
                "an endpoint address may have at most {MAX_BASE_URL} characters"
            )));
        }
        let (secure, rest) = match trimmed.split_once("://") {
            Some(("https", rest)) => (true, rest),
            Some(("http", rest)) => (false, rest),
            _ => return Err(refused("it must begin http:// or https://")),
        };
        // Trailing slashes go: the path each call appends begins with one, and two in a row would be a
        // different path on some servers.
        let rest = rest.trim_end_matches('/');
        // The path is taken by length from `rest` rather than from the split, so it keeps its leading
        // slash and every later one.
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(authority, _)| {
            (authority, &rest[authority.len()..])
        });
        if authority.is_empty() {
            return Err(refused("it names no host"));
        }
        if authority.contains('@') {
            return Err(refused(
                "it must not carry a user name or a password; the key is a setting of its own",
            ));
        }
        if rest.contains('?') || rest.contains('#') {
            return Err(refused("it must have no query string and no fragment"));
        }
        if rest.chars().any(char::is_whitespace) || rest.chars().any(char::is_control) {
            return Err(refused("it must have no spaces in it"));
        }
        // Host and port, with an IPv6 literal's brackets kept.
        let host = match authority.strip_prefix('[') {
            Some(inside) => match inside.split_once(']') {
                Some((address, _)) => format!("[{address}]"),
                None => return Err(refused("an IPv6 address must be in brackets")),
            },
            None => authority
                .split_once(':')
                .map_or(authority, |(host, _)| host)
                .to_owned(),
        };
        if host.is_empty() || host == "[]" {
            return Err(refused("it names no host"));
        }
        Ok(Self {
            url: format!(
                "{}://{authority}{path}",
                if secure { "https" } else { "http" }
            ),
            host,
            secure,
        })
    }

    /// The URL as it is stored.
    pub fn as_str(&self) -> &str {
        &self.url
    }

    /// The host on its own: where an organisation's text goes.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Whether a credential may be sent here: over TLS, or to a loopback address written out. A name is
    /// not a loopback address, however it usually resolves.
    pub fn may_carry_a_credential(&self) -> bool {
        self.secure || is_loopback(&self.host)
    }
}

/// Whether `host` is a loopback address written out.
fn is_loopback(host: &str) -> bool {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

/// A key as submitted; none if empty. No message ever names it.
///
/// Whitespace around it goes: a key copied out of a dashboard or a terminal usually arrives with a
/// newline on the end, no published key format has one in it, and refusing it would send an
/// administrator hunting for a character they cannot see. Whitespace *inside* it is a different matter
/// and is refused — that is two things pasted together, not a stray line ending.
fn checked_api_key(key: Option<&ApiKey>) -> Result<Option<ApiKey>> {
    let Some(trimmed) = key
        .map(|key| key.0.trim())
        .filter(|trimmed| !trimmed.is_empty())
    else {
        return Ok(None);
    };
    if trimmed.chars().count() > MAX_API_KEY_CHARS {
        return Err(Error::Invalid(format!(
            "a provider key may have at most {MAX_API_KEY_CHARS} characters"
        )));
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::Invalid(
            "a provider key cannot hold spaces, line breaks or characters outside printable ASCII; check what was pasted"
                .to_owned(),
        ));
    }
    Ok(Some(ApiKey::new(trimmed)))
}

/// A model or voice identifier as the provider spells it.
fn checked_identifier(what: &str, value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.len() > MAX_IDENTIFIER {
        return Err(Error::Invalid(format!(
            "a {what} may have at most {MAX_IDENTIFIER} characters"
        )));
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && byte != b'"' && byte != b'\\')
    {
        return Err(Error::Invalid(format!(
            "{value:?} is not a {what}: use the identifier the provider gives, which is printable ASCII without spaces"
        )));
    }
    Ok(Some(value.to_owned()))
}

/// Settings that passed every check. Its `Debug` is safe: [`ApiKey`]'s shows nothing of the key.
#[derive(Debug)]
struct Checked {
    name: String,
    kind: ProviderKind,
    hosting: Hosting,
    base_url: BaseUrl,
    api_key: Option<ApiKey>,
}

/// Check every setting on its own, then that they fit together.
fn checked(settings: &ProviderSettings) -> Result<Checked> {
    let name = clean_name("provider", &settings.name)?;
    let base_url = BaseUrl::parse(&settings.base_url)?;
    let api_key = checked_api_key(settings.api_key.as_ref())?;
    if !base_url.may_carry_a_credential() && api_key.is_some() {
        return Err(Error::Invalid(format!(
            "{} is plain HTTP to a host that is not loopback, so a key sent to it would travel in clear text: serve the endpoint over https, or reach it over loopback",
            base_url.as_str()
        )));
    }
    if settings.hosting == Hosting::Cloud && !base_url.may_carry_a_credential() {
        return Err(Error::Invalid(format!(
            "{} is plain HTTP, which a provider reached over the internet must not be: give an https:// address, or say the endpoint runs on your own hardware",
            base_url.as_str()
        )));
    }
    Ok(Checked {
        name,
        kind: settings.kind,
        hosting: settings.hosting,
        base_url,
        api_key,
    })
}

fn needs_a_key() -> Error {
    Error::Invalid(
        "a provider reached over the internet needs a key; an endpoint on your own hardware may have none"
            .to_owned(),
    )
}

/// The key a provider's key is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a provider key cannot be stored: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

/// Seal a provider's key to its row.
fn seal_api_key(key: &MasterKey, id: &AiProviderId, api_key: &ApiKey) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
        api_key.0.as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

fn check_provider_id(id: &AiProviderId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("ai provider"))
    }
}

fn check_voice_id(id: &AiVoiceId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("voice"))
    }
}

/// Every column a [`Provider`] is read from. The key itself is never selected.
const PROVIDER_COLUMNS: &str = "ai_providers.id::text, ai_providers.name, ai_providers.kind,
    ai_providers.hosting, ai_providers.base_url, ai_providers.api_key IS NOT NULL,
    (SELECT count(*) FROM ai_voices
      WHERE ai_voices.tenant_id = ai_providers.tenant_id
        AND ai_voices.provider_id = ai_providers.id),
    (SELECT count(*) FROM ai_models
      WHERE ai_models.tenant_id = ai_providers.tenant_id
        AND ai_models.provider_id = ai_providers.id),
    ai_providers.created_at, ai_providers.updated_at";

fn provider_from_row(row: &Row) -> Result<Provider> {
    let base_url: String = row.get(4);
    let host = BaseUrl::parse(&base_url)
        .map_or_else(|_| base_url.clone(), |parsed| parsed.host().to_owned());
    let voices: i64 = row.get(6);
    let models: i64 = row.get(7);
    let kind = ProviderKind::from_stored(row.get(2))?;
    Ok(Provider {
        id: AiProviderId::new(row.get::<_, String>(0)),
        name: row.get(1),
        kind,
        hosting: Hosting::from_stored(row.get(3))?,
        base_url,
        endpoint_host: host,
        has_api_key: row.get(5),
        voices: u32::try_from(voices).unwrap_or(u32::MAX),
        models: u32::try_from(models).unwrap_or(u32::MAX),
        capabilities: describe_capabilities(kind),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(8))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(9))?,
    })
}

/// What a kind serves, as the console shows it on a provider. Shared with [`kinds`] so the catalogue and
/// a stored provider can never disagree about what a call sends.
fn describe_capabilities(kind: ProviderKind) -> Vec<CapabilityDescription> {
    kind.capabilities()
        .iter()
        .filter_map(|&capability| {
            Some(CapabilityDescription {
                capability,
                path: kind.path_for(capability)?,
                sends: capability.sends(),
                sends_without_the_directory: capability.sends_without_the_directory(),
                sends_call_content: capability.sends_call_content(),
            })
        })
        .collect()
}

async fn fetch_provider(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &AiProviderId,
) -> Result<Provider> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {PROVIDER_COLUMNS} FROM ai_providers
                 WHERE ai_providers.tenant_id = $1::text::uuid AND ai_providers.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("ai provider"))?;
    provider_from_row(&row)
}

fn provider_name_taken(name: &str) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let name = name.to_owned();
    conflict_on_duplicate(move || format!("a provider named \u{201c}{name}\u{201d} already exists"))
}

/// The organisation's providers, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Provider>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {PROVIDER_COLUMNS} FROM ai_providers
                 WHERE ai_providers.tenant_id = $1::text::uuid ORDER BY ai_providers.name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(provider_from_row).collect()
}

/// One of the organisation's providers.
pub async fn get(database: &Database, tenant: &TenantId, id: &AiProviderId) -> Result<Provider> {
    check_provider_id(id)?;
    let connection = database.get().await?;
    fetch_provider(&*connection, tenant, id).await
}

/// Add a provider. A key needs the master key to seal it under, and a provider reached over the
/// internet needs a key.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    settings: &ProviderSettings,
) -> Result<Provider> {
    let checked = checked(settings)?;
    let sealing = match (checked.hosting, checked.api_key.as_ref()) {
        (_, Some(api_key)) => Some((sealing_key(key)?, api_key)),
        (Hosting::Local, None) => None,
        (Hosting::Cloud, None) => return Err(needs_a_key()),
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The id comes first: the key is sealed to the row it is stored in.
    let id = AiProviderId::new(
        transaction
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await?
            .get::<_, String>(0),
    );
    let sealed = sealing
        .map(|(master, api_key)| seal_api_key(master, &id, api_key))
        .transpose()?;
    transaction
        .execute(
            "INSERT INTO ai_providers (id, tenant_id, name, kind, hosting, base_url, api_key)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6, $7)",
            &[
                &id.as_str(),
                &tenant.as_str(),
                &checked.name,
                &checked.kind.as_str(),
                &checked.hosting.as_str(),
                &checked.base_url.as_str(),
                &sealed,
            ],
        )
        .await
        .map_err(provider_name_taken(&checked.name))?;
    let provider = fetch_provider(&transaction, tenant, &id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "ai_provider.created",
        &provider.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(provider)
}

/// Change a provider. Given no key it keeps the one stored.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    id: &AiProviderId,
    settings: &ProviderSettings,
) -> Result<Provider> {
    check_provider_id(id)?;
    let checked = checked(settings)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let has_api_key: bool = transaction
        .query_opt(
            "SELECT api_key IS NOT NULL FROM ai_providers
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("ai provider"))?
        .get(0);
    // Its base URL and kind are where, and how, the key goes, so a provider holding one is the
    // organisation's alone to change.
    by.may_change_what_holds_a_secret("the provider", has_api_key)?;
    // Whether the stored key stays, and what replaces it otherwise.
    let (keep, sealed) = match (checked.api_key.as_ref(), has_api_key, checked.hosting) {
        (Some(api_key), _, _) => (false, Some(seal_api_key(sealing_key(key)?, id, api_key)?)),
        (None, true, _) => (true, None),
        (None, false, Hosting::Local) => (false, None),
        (None, false, Hosting::Cloud) => return Err(needs_a_key()),
    };
    // A provider moved to plain HTTP must not keep a key it can no longer carry safely.
    if keep && !checked.base_url.may_carry_a_credential() {
        return Err(Error::Invalid(format!(
            "{} is plain HTTP to a host that is not loopback, and this provider has a stored key, which would then travel in clear text: serve the endpoint over https, or remove the provider and add it again without a key",
            checked.base_url.as_str()
        )));
    }
    transaction
        .execute(
            "UPDATE ai_providers SET name = $3, kind = $4, hosting = $5, base_url = $6,
                 api_key = CASE WHEN $7::boolean THEN api_key ELSE $8::bytea END,
                 updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &checked.name,
                &checked.kind.as_str(),
                &checked.hosting.as_str(),
                &checked.base_url.as_str(),
                &keep,
                &sealed,
            ],
        )
        .await
        .map_err(provider_name_taken(&checked.name))?;
    let provider = fetch_provider(&transaction, tenant, id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "ai_provider.updated",
        &provider.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(provider)
}

/// Delete a provider, its key and its voices with it. Prompts already generated are untouched: their
/// audio is in the library like any other prompt's.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &AiProviderId,
) -> Result<()> {
    check_provider_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // A provider takes its models and voices with it (`ON DELETE CASCADE`), so a bot naming one of them
    // would be left with a role pointing at nothing. The references from `voice_bots` take no action, so
    // the cascade fails on them and the whole delete is refused — correctly, but as a constraint name.
    // Asked first so the refusal is a sentence that says which bots.
    for row in transaction
        .query(
            "SELECT id::text FROM ai_models WHERE tenant_id = $1::text::uuid
                 AND provider_id = $2::text::uuid
             UNION ALL
             SELECT id::text FROM ai_voices WHERE tenant_id = $1::text::uuid
                 AND provider_id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
    {
        refuse_while_a_voice_bot_uses_it(
            &transaction,
            tenant,
            row.get(0),
            "uses something set up on it",
        )
        .await?;
    }
    let name: String = transaction
        .query_opt(
            "DELETE FROM ai_providers WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await
        .map_err(still_used_by_a_voice_bot)?
        .ok_or(Error::NotFound("ai provider"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "ai_provider.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}

/// Every column a [`Voice`] is read from.
const VOICE_COLUMNS: &str = "ai_voices.id::text, ai_voices.name, ai_voices.provider_id::text,
    ai_providers.name, ai_providers.kind, ai_providers.hosting, ai_providers.base_url,
    ai_voices.model, ai_voices.voice, ai_voices.created_at, ai_voices.updated_at";

/// The join every voice read goes through, so a voice always arrives with its provider.
const VOICE_FROM: &str = "FROM ai_voices
    JOIN ai_providers ON ai_providers.tenant_id = ai_voices.tenant_id
                     AND ai_providers.id = ai_voices.provider_id";

fn voice_from_row(row: &Row) -> Result<Voice> {
    let base_url: String = row.get(6);
    let host =
        BaseUrl::parse(&base_url).map_or_else(|_| base_url, |parsed| parsed.host().to_owned());
    Ok(Voice {
        id: AiVoiceId::new(row.get::<_, String>(0)),
        name: row.get(1),
        provider_id: AiProviderId::new(row.get::<_, String>(2)),
        provider_name: row.get(3),
        provider_kind: ProviderKind::from_stored(row.get(4))?,
        provider_hosting: Hosting::from_stored(row.get(5))?,
        endpoint_host: host,
        model: row.get(7),
        voice: row.get(8),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(9))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(10))?,
    })
}

fn voice_name_taken(name: &str) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let name = name.to_owned();
    move |error| {
        if is_foreign_key_violation(&error) {
            Error::NotFound("ai provider")
        } else {
            conflict_on_duplicate(move || {
                format!("a voice named \u{201c}{name}\u{201d} already exists")
            })(error)
        }
    }
}

/// The organisation's voices, by name.
pub async fn list_voices(database: &Database, tenant: &TenantId) -> Result<Vec<Voice>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {VOICE_COLUMNS} {VOICE_FROM}
                 WHERE ai_voices.tenant_id = $1::text::uuid ORDER BY ai_voices.name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(voice_from_row).collect()
}

async fn fetch_voice(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &AiVoiceId,
) -> Result<Voice> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {VOICE_COLUMNS} {VOICE_FROM}
                 WHERE ai_voices.tenant_id = $1::text::uuid AND ai_voices.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice"))?;
    voice_from_row(&row)
}

/// A voice's settings checked against its provider's kind: one kind names the voice by its model, and
/// the others take an identifier beside it.
fn checked_voice(
    kind: ProviderKind,
    settings: &VoiceSettings,
) -> Result<(String, String, Option<String>)> {
    let name = clean_name("voice", &settings.name)?;
    // A provider that does not speak has no voice to set up. Checked before anything else so the message
    // is about the provider rather than about a model identifier on a provider that could never use one.
    if !kind.serves(Capability::TextToSpeech) {
        return Err(Error::Invalid(
            "this provider does not turn text into speech, so it has no voices; set it up as a recogniser or a language model instead"
                .to_owned(),
        ));
    }
    let model = checked_identifier("model", Some(&settings.model))?.ok_or_else(|| {
        Error::Invalid("a voice needs the provider's model identifier".to_owned())
    })?;
    let voice = checked_identifier("voice identifier", settings.voice.as_deref())?;
    match (kind.needs_a_voice_identifier(), &voice) {
        (true, None) => Err(Error::Invalid(
            "this provider needs a voice identifier beside the model".to_owned(),
        )),
        (false, Some(_)) => Err(Error::Invalid(
            "this provider's model names the voice by itself, so there is no voice identifier to give"
                .to_owned(),
        )),
        _ => Ok((name, model, voice)),
    }
}

/// The kind of the organisation's provider `id`, or not found.
async fn provider_kind(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &AiProviderId,
) -> Result<ProviderKind> {
    check_provider_id(id)?;
    let row = client
        .query_opt(
            "SELECT kind FROM ai_providers
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("ai provider"))?;
    ProviderKind::from_stored(row.get(0))
}

/// Set a voice up on one of the organisation's providers.
pub async fn create_voice(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &VoiceSettings,
) -> Result<Voice> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let kind = provider_kind(&transaction, tenant, &settings.provider_id).await?;
    let (name, model, voice) = checked_voice(kind, settings)?;
    let id: String = transaction
        .query_one(
            "INSERT INTO ai_voices (tenant_id, provider_id, name, model, voice)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5) RETURNING id::text",
            &[
                &tenant.as_str(),
                &settings.provider_id.as_str(),
                &name,
                &model,
                &voice,
            ],
        )
        .await
        .map_err(voice_name_taken(&name))?
        .get(0);
    let created = fetch_voice(&transaction, tenant, &AiVoiceId::new(id)).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "ai_voice.created",
        &created.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(created)
}

/// Change a voice, including moving it to another of the organisation's providers.
pub async fn update_voice(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &AiVoiceId,
    settings: &VoiceSettings,
) -> Result<Voice> {
    check_voice_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let kind = provider_kind(&transaction, tenant, &settings.provider_id).await?;
    let (name, model, voice) = checked_voice(kind, settings)?;
    let changed = transaction
        .execute(
            "UPDATE ai_voices SET provider_id = $3::text::uuid, name = $4, model = $5, voice = $6,
                 updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &settings.provider_id.as_str(),
                &name,
                &model,
                &voice,
            ],
        )
        .await
        .map_err(voice_name_taken(&name))?;
    if changed == 0 {
        return Err(Error::NotFound("voice"));
    }
    let updated = fetch_voice(&transaction, tenant, id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "ai_voice.updated",
        &updated.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(updated)
}

/// Delete a voice. Prompts generated with it keep their audio: it is in the library like any other's.
pub async fn delete_voice(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &AiVoiceId,
) -> Result<()> {
    check_voice_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    refuse_while_a_voice_bot_uses_it(&transaction, tenant, id.as_str(), "speaks with it").await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM ai_voices WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await
        .map_err(still_used_by_a_voice_bot)?
        .ok_or(Error::NotFound("voice"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "ai_voice.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}

fn check_model_id(id: &AiModelId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("ai model"))
    }
}

/// Every column a [`Model`] is read from.
const MODEL_COLUMNS: &str = "ai_models.id::text, ai_models.name, ai_models.capability,
    ai_models.provider_id::text, ai_providers.name, ai_providers.kind, ai_providers.hosting,
    ai_providers.base_url, ai_models.model, ai_models.language,
    ai_models.created_at, ai_models.updated_at";

/// The join every model read goes through, so a model always arrives with its provider.
const MODEL_FROM: &str = "FROM ai_models
    JOIN ai_providers ON ai_providers.tenant_id = ai_models.tenant_id
                     AND ai_providers.id = ai_models.provider_id";

fn model_from_row(row: &Row) -> Result<Model> {
    let base_url: String = row.get(7);
    let host = BaseUrl::parse(&base_url)
        .map_or_else(|_| base_url.clone(), |parsed| parsed.host().to_owned());
    let kind = ProviderKind::from_stored(row.get(5))?;
    let capability = Capability::from_stored(row.get(2))?;
    Ok(Model {
        id: AiModelId::new(row.get::<_, String>(0)),
        name: row.get(1),
        capability,
        provider_id: AiProviderId::new(row.get::<_, String>(3)),
        provider_name: row.get(4),
        provider_kind: kind,
        provider_hosting: Hosting::from_stored(row.get(6))?,
        endpoint_host: host,
        // A stored row whose kind no longer serves its capability has no path. It cannot be created that
        // way, so this is a row changed behind the console's back; the URL is shown as empty rather than
        // guessed, and the call itself refuses with a message that says which.
        endpoint_url: kind
            .path_for(capability)
            .map(|path| format!("{base_url}{path}"))
            .unwrap_or_default(),
        sends: capability.sends(),
        model: row.get(8),
        language: row.get(9),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(10))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(11))?,
    })
}

fn model_name_taken(name: &str) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let name = name.to_owned();
    move |error| {
        if is_foreign_key_violation(&error) {
            Error::NotFound("ai provider")
        } else {
            conflict_on_duplicate(move || {
                format!("a model named \u{201c}{name}\u{201d} already exists")
            })(error)
        }
    }
}

/// The organisation's models, by name. Both capabilities together: the console lists them in one place
/// and an organisation names them however it likes.
pub async fn list_models(database: &Database, tenant: &TenantId) -> Result<Vec<Model>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {MODEL_COLUMNS} {MODEL_FROM}
                 WHERE ai_models.tenant_id = $1::text::uuid ORDER BY ai_models.name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(model_from_row).collect()
}

async fn fetch_model(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &AiModelId,
) -> Result<Model> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {MODEL_COLUMNS} {MODEL_FROM}
                 WHERE ai_models.tenant_id = $1::text::uuid AND ai_models.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("ai model"))?;
    model_from_row(&row)
}

/// A model's settings checked against its provider's kind: the kind has to serve the capability asked
/// for, and a language belongs to a recogniser.
fn checked_model(
    kind: ProviderKind,
    settings: &ModelSettings,
) -> Result<(String, String, Option<String>)> {
    let name = clean_name("model", &settings.name)?;
    if !kind.serves(settings.capability) {
        // Said with both halves named, because the fix is either to pick another provider or to pick
        // another capability and an administrator cannot tell which from "not supported".
        return Err(Error::Invalid(format!(
            "this provider does not serve {}; it serves {}",
            settings.capability.as_str(),
            kind.capabilities()
                .iter()
                .map(|capability| capability.as_str())
                .collect::<Vec<_>>()
                .join(" and ")
        )));
    }
    let model = checked_identifier("model", Some(&settings.model))?.ok_or_else(|| {
        Error::Invalid("a model needs the provider's model identifier".to_owned())
    })?;
    let language = checked_language(settings.language.as_deref())?;
    if language.is_some() && !settings.capability.takes_a_language() {
        return Err(Error::Invalid(
            "a language model takes the transcript in whatever language it is already in, so there is no language to set"
                .to_owned(),
        ));
    }
    Ok((name, model, language))
}

/// A language tag as the provider spells it: letters, digits and hyphens, such as `nl` or `en-GB`.
///
/// Checked separately from [`checked_identifier`] because the character set is narrower — a tag with a
/// slash or a question mark in it would change the meaning of the query string one recogniser takes it in.
fn checked_language(value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if value.len() > MAX_LANGUAGE {
        return Err(Error::Invalid(format!(
            "a language may have at most {MAX_LANGUAGE} characters"
        )));
    }
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(Error::Invalid(format!(
            "{value:?} is not a language: use the tag the provider gives, such as \u{201c}nl\u{201d} or \u{201c}en-GB\u{201d}"
        )));
    }
    Ok(Some(value.to_owned()))
}

/// Set a model up on one of the organisation's providers.
pub async fn create_model(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &ModelSettings,
) -> Result<Model> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let kind = provider_kind(&transaction, tenant, &settings.provider_id).await?;
    let (name, model, language) = checked_model(kind, settings)?;
    let id: String = transaction
        .query_one(
            "INSERT INTO ai_models (tenant_id, provider_id, capability, name, model, language)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6) RETURNING id::text",
            &[
                &tenant.as_str(),
                &settings.provider_id.as_str(),
                &settings.capability.as_str(),
                &name,
                &model,
                &language,
            ],
        )
        .await
        .map_err(model_name_taken(&name))?
        .get(0);
    let created = fetch_model(&transaction, tenant, &AiModelId::new(id)).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "ai_model.created",
        &created.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(created)
}

/// Change a model, including moving it to another of the organisation's providers.
pub async fn update_model(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &AiModelId,
    settings: &ModelSettings,
) -> Result<Model> {
    check_model_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let kind = provider_kind(&transaction, tenant, &settings.provider_id).await?;
    let (name, model, language) = checked_model(kind, settings)?;
    let changed = transaction
        .execute(
            "UPDATE ai_models SET provider_id = $3::text::uuid, capability = $4, name = $5,
                 model = $6, language = $7, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &settings.provider_id.as_str(),
                &settings.capability.as_str(),
                &name,
                &model,
                &language,
            ],
        )
        .await
        .map_err(model_name_taken(&name))?;
    if changed == 0 {
        return Err(Error::NotFound("ai model"));
    }
    let updated = fetch_model(&transaction, tenant, id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "ai_model.updated",
        &updated.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(updated)
}

/// Refuse to remove the model or voice `id` while a voice bot this PBX runs names it, saying which bots.
///
/// **The foreign keys behind this would refuse it anyway**, and the point of asking first is that they
/// refuse it as a constraint name rather than as a sentence: an administrator removing a recogniser wants
/// to be told which bots go quiet, not shown a SQLSTATE. The constraints stay as the backstop for two
/// administrators racing between this check and the delete, which is why the refusal below maps a
/// foreign-key violation to the same conflict.
async fn refuse_while_a_voice_bot_uses_it(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &str,
    what: &str,
) -> Result<()> {
    let bots = crate::voice_bots::using(client, tenant, id).await?;
    if bots.is_empty() {
        return Ok(());
    }
    Err(Error::Conflict(format!(
        "the voice {} {} {what} on every call, so removing it would leave {} with nothing to do that job with: point {} at something else first",
        if bots.len() == 1 { "bot" } else { "bots" },
        bots.iter()
            .map(|name| format!("\u{201c}{name}\u{201d}"))
            .collect::<Vec<_>>()
            .join(", "),
        if bots.len() == 1 { "it" } else { "them" },
        if bots.len() == 1 { "it" } else { "them" },
    )))
}

/// Turn a foreign-key violation into the same conflict [`refuse_while_a_voice_bot_uses_it`] raises.
fn still_used_by_a_voice_bot(error: tokio_postgres::Error) -> Error {
    if crate::error::is_foreign_key_violation(&error) {
        Error::Conflict(
            "a voice bot or transcriber this PBX runs started using that while it was being removed; try again"
                .to_owned(),
        )
    } else {
        Error::Database(error)
    }
}

/// Refuse to remove the model `id` while the organisation's own transcriber names it for one of its jobs.
///
/// A separate sentence from the bot one rather than a shared list, because a transcriber has no name —
/// there is one per organisation — so "which ones" is not a question here and the refusal has to say what
/// would stop working instead of naming it. Its own guard for the same reason
/// [`refuse_while_a_voice_bot_uses_it`] has one: the composite foreign key would refuse this anyway, as a
/// SQLSTATE rather than as something an administrator can act on.
async fn refuse_while_the_transcriber_uses_it(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &str,
) -> Result<()> {
    if !crate::transcribers::uses(client, tenant, id).await? {
        return Ok(());
    }
    Err(Error::Conflict(
        "this organisation's transcriber uses that model, so removing it would leave transcription with \
         nothing to do that job with: point the transcriber at something else first"
            .to_owned(),
    ))
}

/// Delete a model. Transcripts already produced keep their text: it is stored with the call, not here.
///
/// Refused while a voice bot this PBX runs uses it, and the refusal names the bots. Refused too while the
/// organisation's own transcriber names it, which since migration 0047 is the other thing that can.
pub async fn delete_model(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &AiModelId,
) -> Result<()> {
    check_model_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    refuse_while_a_voice_bot_uses_it(&transaction, tenant, id.as_str(), "uses it").await?;
    refuse_while_the_transcriber_uses_it(&transaction, tenant, id.as_str()).await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM ai_models WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await
        .map_err(still_used_by_a_voice_bot)?
        .ok_or(Error::NotFound("ai model"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "ai_model.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}

/// Open the provider's key for the row `provider_id` under the master key, or say why it will not open.
pub(crate) fn opened_api_key(
    key: Option<&MasterKey>,
    provider_id: &AiProviderId,
    sealed: Option<Vec<u8>>,
) -> Result<Option<ApiKey>> {
    let Some(sealed) = sealed else {
        return Ok(None);
    };
    let master = sealing_key(key)?;
    let opened = seal::open(
        master,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, provider_id.as_str()),
        &sealed,
    )
    .map_err(|error| Error::Corrupt {
        what: "provider key",
        reason: format!("it will not open: {error}"),
    })?;
    Ok(Some(ApiKey::new(String::from_utf8(opened).map_err(
        |_| Error::Corrupt {
            what: "provider key",
            reason: "it is not text".to_owned(),
        },
    )?)))
}

/// Everything one call with the organisation's model `id` needs, with the provider's key opened under the
/// master key.
pub async fn configured_model(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    id: &AiModelId,
) -> Result<ConfiguredModel> {
    check_model_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT {MODEL_COLUMNS}, ai_providers.api_key {MODEL_FROM}
                 WHERE ai_models.tenant_id = $1::text::uuid AND ai_models.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("ai model"))?;
    configured_model_from_row(&row, key)
}

/// The organisation's model for `capability`, where it has exactly one set up.
///
/// A flow step names no model: an organisation configures its recogniser once and every Transcribe step
/// uses it. None configured and the step says so; more than one is ambiguous and says which, rather than
/// picking the first by name and transcribing a call somewhere nobody chose.
pub async fn configured_model_for(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    capability: Capability,
) -> Result<ConfiguredModel> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {MODEL_COLUMNS}, ai_providers.api_key {MODEL_FROM}
                 WHERE ai_models.tenant_id = $1::text::uuid AND ai_models.capability = $2
                 ORDER BY ai_models.name"
            ),
            &[&tenant.as_str(), &capability.as_str()],
        )
        .await?;
    match rows.len() {
        0 => Err(Error::Invalid(format!(
            "this organisation has no {} set up, so there is nothing to do this with; add one under AI providers",
            capability.as_str()
        ))),
        1 => configured_model_from_row(&rows[0], key),
        more => Err(Error::Invalid(format!(
            "this organisation has {more} {} set up, so which one to use is ambiguous; leave one",
            capability.as_str()
        ))),
    }
}

/// A [`ConfiguredModel`] from a row of [`MODEL_COLUMNS`] with the sealed key appended.
fn configured_model_from_row(row: &Row, key: Option<&MasterKey>) -> Result<ConfiguredModel> {
    let model = model_from_row(row)?;
    // The base URL as stored, not rebuilt from the host: rebuilding would drop a port and a path prefix.
    let base_url: String = row.get(7);
    let sealed: Option<Vec<u8>> = row.get(12);
    let api_key = opened_api_key(key, &model.provider_id, sealed)?;
    Ok(ConfiguredModel {
        kind: model.provider_kind,
        capability: model.capability,
        base_url,
        api_key,
        model: model.model,
        language: model.language,
        provider_name: model.provider_name,
        model_name: model.name,
    })
}

/// Everything one generation with this voice needs, with the provider's key opened under the master
/// key. The only caller is [`crate::ai::speech::generate`].
pub async fn configured_voice(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    id: &AiVoiceId,
) -> Result<ConfiguredVoice> {
    check_voice_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT {VOICE_COLUMNS}, ai_providers.api_key {VOICE_FROM}
                 WHERE ai_voices.tenant_id = $1::text::uuid AND ai_voices.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice"))?;
    let voice = voice_from_row(&row)?;
    // The base URL as stored, not rebuilt from the host: rebuilding would drop a port and a path prefix.
    let base_url: String = row.get(6);
    let sealed: Option<Vec<u8>> = row.get(11);
    let api_key = opened_api_key(key, &voice.provider_id, sealed)?;
    Ok(ConfiguredVoice {
        kind: voice.provider_kind,
        base_url,
        api_key,
        model: voice.model,
        voice: voice.voice,
        provider_name: voice.provider_name,
        voice_name: voice.name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invalid_message<T: fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn settings(base_url: &str, hosting: Hosting, api_key: Option<&str>) -> ProviderSettings {
        ProviderSettings {
            name: "Speech".to_owned(),
            kind: ProviderKind::OpenAiCompatible,
            hosting,
            base_url: base_url.to_owned(),
            api_key: api_key.map(ApiKey::new),
        }
    }

    #[test]
    fn a_base_url_keeps_its_port_and_path_and_loses_its_trailing_slashes() {
        let parsed = BaseUrl::parse("  https://speech.example.com/gateway/  ").expect("a base URL");
        assert_eq!(parsed.as_str(), "https://speech.example.com/gateway");
        assert_eq!(parsed.host(), "speech.example.com");
        let with_port = BaseUrl::parse("http://127.0.0.1:8000").expect("a base URL");
        assert_eq!(with_port.as_str(), "http://127.0.0.1:8000");
        assert_eq!(with_port.host(), "127.0.0.1");
        let bare = BaseUrl::parse("https://api.example.com/").expect("a base URL");
        assert_eq!(bare.as_str(), "https://api.example.com");
        let ipv6 = BaseUrl::parse("http://[::1]:8000/v1").expect("a base URL");
        assert_eq!(ipv6.as_str(), "http://[::1]:8000/v1");
        assert_eq!(ipv6.host(), "[::1]");
    }

    #[test]
    fn a_base_url_that_is_not_one_is_refused_and_the_refusal_says_what_to_give() {
        for refused in [
            "",
            "speech.example.com",
            "ftp://speech.example.com",
            "https://",
            "https:///v1",
            "wss://speech.example.com",
            "https://speech.example.com/v1?key=abc",
            "https://speech.example.com/v1#part",
            "https://speech example.com",
            "https://user:secret@speech.example.com",
        ] {
            assert!(BaseUrl::parse(refused).is_err(), "{refused:?} was accepted");
        }
        let message = invalid_message(BaseUrl::parse("speech.example.com"));
        assert!(message.contains("https://"), "{message}");
    }

    #[test]
    fn a_credential_may_go_over_tls_or_to_a_loopback_address_and_nowhere_else() {
        let carries = |url: &str| {
            BaseUrl::parse(url)
                .expect("a base URL")
                .may_carry_a_credential()
        };
        assert!(carries("https://api.example.com"));
        assert!(carries("http://127.0.0.1:8000"));
        assert!(carries("http://[::1]:8000"));
        assert!(!carries("http://speech.example.com"));
        assert!(!carries("http://192.0.2.7:8000"));
        // A name that usually resolves to loopback is still a name.
        assert!(!carries("http://localhost:8000"));
    }

    #[test]
    fn a_key_is_refused_over_plain_http_to_anything_but_loopback() {
        let message = invalid_message(checked(&settings(
            "http://192.0.2.7:8000",
            Hosting::Local,
            Some("sk-secret"),
        )));
        assert!(message.contains("clear text"), "{message}");
        // The refusal never repeats the key.
        assert!(!message.contains("sk-secret"), "{message}");
        // The same endpoint without a key is fine, which is what shows the refusal was about the key.
        assert!(checked(&settings("http://192.0.2.7:8000", Hosting::Local, None)).is_ok());
        // And over loopback, or over TLS, the key is fine.
        assert!(
            checked(&settings(
                "http://127.0.0.1:8000",
                Hosting::Local,
                Some("sk-secret")
            ))
            .is_ok()
        );
        assert!(
            checked(&settings(
                "https://api.example.com",
                Hosting::Cloud,
                Some("sk-secret")
            ))
            .is_ok()
        );
    }

    #[test]
    fn a_provider_reached_over_the_internet_must_be_over_tls() {
        let message = invalid_message(checked(&settings(
            "http://speech.example.com",
            Hosting::Cloud,
            None,
        )));
        assert!(message.contains("https://"), "{message}");
        // Declared local, the same plain endpoint is accepted, so the refusal was about the declaration.
        assert!(checked(&settings("http://speech.example.com", Hosting::Local, None)).is_ok());
    }

    #[test]
    fn an_empty_key_is_no_key_so_a_change_can_keep_the_stored_one() {
        assert!(
            checked_api_key(Some(&ApiKey::new("")))
                .expect("checked")
                .is_none()
        );
        assert!(checked_api_key(None).expect("checked").is_none());
        assert!(
            checked_api_key(Some(&ApiKey::new("sk-abc")))
                .expect("checked")
                .is_some()
        );
    }

    #[test]
    fn a_pasted_key_loses_the_whitespace_around_it_and_keeps_everything_else() {
        // The line ending a copy out of a dashboard leaves behind is the common case, and no published
        // key format has one in it.
        for pasted in ["sk-abc\n", "sk-abc\r\n", "  sk-abc  ", "\tsk-abc\t"] {
            let checked = checked_api_key(Some(&ApiKey::new(pasted)))
                .expect("checked")
                .expect("a key");
            assert_eq!(checked.as_str(), "sk-abc", "{pasted:?}");
        }
    }

    #[test]
    fn a_key_with_whitespace_inside_it_is_refused_without_being_repeated() {
        // Two things pasted together, not a stray line ending, so it is refused rather than mended.
        for pasted in ["sk abc", "sk-a\nbc", "sk-\u{00e9}bc", "sk-abc def"] {
            let message = invalid_message(checked_api_key(Some(&ApiKey::new(pasted))));
            assert!(message.contains("check what was pasted"), "{message}");
            assert!(!message.contains("sk-"), "the key leaks into {message}");
        }
        let long = "s".repeat(MAX_API_KEY_CHARS + 1);
        assert!(checked_api_key(Some(&ApiKey::new(long))).is_err());
    }

    #[test]
    fn a_keys_debug_says_nothing_of_it() {
        let key = ApiKey::new("sk-do-not-print-me");
        assert_eq!(format!("{key:?}"), "ApiKey(..)");
        let debug = format!(
            "{:?}",
            settings(
                "https://api.example.com",
                Hosting::Cloud,
                Some("sk-do-not-print-me")
            )
        );
        assert!(
            !debug.contains("sk-do-not-print-me"),
            "the key leaks into {debug}"
        );
    }

    #[test]
    fn a_kind_whose_model_names_the_voice_takes_no_voice_identifier_and_the_others_need_one() {
        let named = |voice: Option<&str>| VoiceSettings {
            name: "Receptionist".to_owned(),
            provider_id: AiProviderId::new("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"),
            model: "a-model".to_owned(),
            voice: voice.map(str::to_owned),
        };
        // The model names the voice: an identifier beside it would go nowhere, so it is refused.
        assert!(checked_voice(ProviderKind::Deepgram, &named(None)).is_ok());
        let message = invalid_message(checked_voice(ProviderKind::Deepgram, &named(Some("v1"))));
        assert!(message.contains("names the voice by itself"), "{message}");
        // The other kinds need one.
        for kind in [ProviderKind::Cartesia, ProviderKind::OpenAiCompatible] {
            assert!(checked_voice(kind, &named(Some("v1"))).is_ok(), "{kind:?}");
            let message = invalid_message(checked_voice(kind, &named(None)));
            assert!(
                message.contains("needs a voice identifier"),
                "{kind:?}: {message}"
            );
        }
    }

    #[test]
    fn a_model_or_voice_identifier_is_printable_ascii_without_spaces() {
        assert_eq!(
            checked_identifier("model", Some("  aura-2-thalia-en  ")).expect("checked"),
            Some("aura-2-thalia-en".to_owned())
        );
        assert_eq!(
            checked_identifier("model", Some("   ")).expect("checked"),
            None
        );
        assert_eq!(checked_identifier("model", None).expect("checked"), None);
        // A trailing line ending is trimmed off, like a pasted key's.
        assert_eq!(
            checked_identifier("model", Some("sonic-3.6\n")).expect("checked"),
            Some("sonic-3.6".to_owned())
        );
        // Whitespace inside it, a quote, a backslash, anything outside ASCII, or too long: refused.
        for refused in [
            "a model",
            "mod\nel",
            "mod\"el",
            "mod\\el",
            "mod\u{00e8}l",
            &"x".repeat(MAX_IDENTIFIER + 1),
        ] {
            assert!(
                checked_identifier("model", Some(refused)).is_err(),
                "{refused:?} was accepted"
            );
        }
    }

    #[test]
    fn every_kind_is_in_the_catalogue_with_a_path_for_each_capability_it_serves() {
        let catalogue = kinds();
        assert_eq!(catalogue.len(), ProviderKind::ALL.len());
        for description in &catalogue {
            // A base URL the console offers must be one it would accept back.
            let parsed = BaseUrl::parse(description.default_base_url).expect("a base URL");
            assert_eq!(parsed.as_str(), description.default_base_url);
            assert!(parsed.may_carry_a_credential(), "{description:?}");
            // A kind that serves nothing could be configured and never used.
            assert!(!description.capabilities.is_empty(), "{description:?}");
            // Every capability the kind claims survived into the catalogue, which is what would silently
            // not happen if `capabilities()` and `path_for()` ever disagreed: the description is built by
            // filtering on the path, so a missing one would drop the capability rather than fail.
            assert_eq!(
                description.capabilities.len(),
                description.kind.capabilities().len(),
                "{:?} claims a capability it has no path for",
                description.kind
            );
            for capability in &description.capabilities {
                // The path is absolute and has nothing to join wrongly.
                assert!(capability.path.starts_with('/'), "{capability:?}");
                assert!(!capability.path.ends_with('/'), "{capability:?}");
                // The disclosure is a sentence, not a word, and it is what an administrator reads before
                // agreeing to it.
                assert!(capability.sends.len() > 20, "{capability:?}");
                assert!(capability.sends.ends_with('.'), "{capability:?}");
            }
        }
    }

    /// Two capabilities on one kind may share a path only where the request really does go to the same
    /// route, and that pair has to be named below. Anything else is a path copied from another
    /// capability, which would show up as a 404 on a live call rather than as a compile error.
    ///
    /// This replaced a flat "every path is distinct", which was the same protection while no two
    /// capabilities shared a route. Asking a language model about a transcript and asking one to draft a
    /// flow genuinely are one route, so the rule is stated rather than the test dropped: a third
    /// capability landing on an existing path still fails here.
    #[test]
    fn a_kind_reuses_a_path_only_for_a_pair_declared_to_be_one_route() {
        use std::collections::BTreeMap;

        /// One chat route, two disclosures. The pair is written here, in capability order, so adding a
        /// capability that quietly reuses a path is a failure and not a merge.
        const ONE_ROUTE: [(Capability, Capability); 1] =
            [(Capability::LanguageModel, Capability::FlowCopilot)];

        for kind in ProviderKind::ALL {
            let mut by_path: BTreeMap<&str, Vec<Capability>> = BTreeMap::new();
            for &capability in kind.capabilities() {
                if let Some(path) = kind.path_for(capability) {
                    by_path.entry(path).or_default().push(capability);
                }
            }
            for (path, sharing) in by_path {
                match sharing.as_slice() {
                    [_] => {}
                    [first, second] => assert!(
                        ONE_ROUTE.contains(&(*first, *second)),
                        "{kind:?} sends {first:?} and {second:?} both to {path}, and that pair is not declared to be one route"
                    ),
                    several => panic!(
                        "{kind:?} sends {} capabilities to {path}: {several:?}",
                        several.len()
                    ),
                }
            }
        }
    }

    /// `serves` and `path_for` are two statements of the same fact and are read in different places, so a
    /// kind that claims a capability with no path, or has a path for one it does not claim, is a bug that
    /// would show up as a 404 on a live call rather than as a compile error.
    #[test]
    fn a_kind_has_a_path_for_exactly_the_capabilities_it_serves() {
        for kind in ProviderKind::ALL {
            for capability in Capability::ALL {
                assert_eq!(
                    kind.serves(capability),
                    kind.path_for(capability).is_some(),
                    "{kind:?} and {capability:?} disagree"
                );
            }
        }
        // And the one the whole feature turns on: what came off a call, and what came out of the
        // console. Speaking and drafting are the console's own text; the other two are a caller's.
        assert!(!Capability::TextToSpeech.sends_call_content());
        assert!(Capability::SpeechToText.sends_call_content());
        assert!(Capability::LanguageModel.sends_call_content());
        assert!(!Capability::FlowCopilot.sends_call_content());
        // A language belongs to a recogniser and nothing else.
        assert!(Capability::SpeechToText.takes_a_language());
        assert!(!Capability::TextToSpeech.takes_a_language());
        assert!(!Capability::LanguageModel.takes_a_language());
        assert!(!Capability::FlowCopilot.takes_a_language());
    }

    /// Each kind's capability set was read from that provider's published interface, and getting one wrong
    /// is a feature that looks configured and cannot work. Pinned here so a change to the list is a
    /// deliberate edit to a test rather than a silent one.
    #[test]
    fn each_kinds_capabilities_are_the_ones_its_interface_publishes() {
        assert_eq!(
            ProviderKind::Cartesia.capabilities(),
            [Capability::TextToSpeech]
        );
        // Speech in both directions, under one account and one key.
        assert_eq!(
            ProviderKind::Deepgram.capabilities(),
            [Capability::TextToSpeech, Capability::SpeechToText]
        );
        // Everything, which is what lets one self-hosted endpoint stand in for a hosted provider.
        assert_eq!(
            ProviderKind::OpenAiCompatible.capabilities(),
            [
                Capability::TextToSpeech,
                Capability::SpeechToText,
                Capability::LanguageModel,
                Capability::FlowCopilot
            ]
        );
        // Language models only: it has no voices and no recogniser, which is why it could not be
        // configured at all before a capability existed to configure it for. Both of the two things one
        // can be asked, because they send different things and are agreed to separately.
        assert_eq!(
            ProviderKind::Anthropic.capabilities(),
            [Capability::LanguageModel, Capability::FlowCopilot]
        );
        assert!(!ProviderKind::Anthropic.serves(Capability::TextToSpeech));
        assert!(!ProviderKind::Cartesia.serves(Capability::SpeechToText));
        // A kind that cannot hold a conversation cannot draft a flow either, so a copilot model cannot
        // be set up on one. Without this the console would offer a form that could never work.
        assert!(!ProviderKind::Cartesia.serves(Capability::FlowCopilot));
        assert!(!ProviderKind::Deepgram.serves(Capability::FlowCopilot));
    }

    /// Four capabilities, four different things to agree to, four sentences that cannot be swapped.
    ///
    /// The disclosure requirement as a test rather than as a comment, in the shape
    /// `voice_bots::tests::what_a_bot_sends_reads_differently_from_what_a_prompt_sends` already uses. The
    /// failure this guards against is not a missing sentence — it is a *plausible* one: a wording that
    /// covered drafting and summarising at once would pass a spellcheck, read fine on the page, and tell
    /// an administrator the copilot reads their calls (it does not) or that it sends only a schema (it
    /// does not). Each claim below is a thing the sentence has to say and a thing it must not.
    /// `Capability::ALL` is hand-written, so it can go stale in silence: adding a variant does not make
    /// `[Self; 4]` complain, and every test that sweeps `ALL` would then quietly skip the new one.
    ///
    /// The match below is what makes that a compile error instead. It matters because `ALL` replaced a
    /// hand-written list of three in `transcribers`' disclosure test, which carried an exhaustive match
    /// of its own for exactly this reason — so this is where that protection now lives, and removing it
    /// there without putting it somewhere would have left the tree weaker than before.
    #[test]
    fn every_capability_is_listed_in_all() {
        for capability in Capability::ALL {
            match capability {
                Capability::TextToSpeech
                | Capability::SpeechToText
                | Capability::LanguageModel
                | Capability::FlowCopilot => {}
            }
        }
        // And the length, so a variant added *and* matched but left out of the array fails here rather
        // than being skipped by every sweep.
        assert_eq!(Capability::ALL.len(), 4);
        let mut words: Vec<&str> = Capability::ALL.iter().map(|one| one.as_str()).collect();
        words.sort_unstable();
        words.dedup();
        assert_eq!(
            words.len(),
            Capability::ALL.len(),
            "a capability is listed twice"
        );
    }

    #[test]
    fn what_the_copilot_sends_reads_differently_from_every_other_capability() {
        let drafting = Capability::FlowCopilot.sends();
        // It has to name the organisation's own data, in the words of the things an administrator can
        // see in the console. "Your configuration" would be true and useless.
        for named in [
            "extension numbers",
            "trunk names",
            "prompt names",
            "schedules",
            "queues",
        ] {
            assert!(drafting.contains(named), "{drafting}");
        }
        // And it has to deny the thing an administrator will assume, having already agreed to a
        // recogniser or a summariser on the same page.
        assert!(drafting.contains("never reads a call"), "{drafting}");

        // Not the prompt sentence: that one promises no phone numbers, which drafting cannot promise.
        let speaking = Capability::TextToSpeech.sends();
        assert!(speaking.contains("No caller's audio"), "{speaking}");
        assert!(
            !drafting.contains("No caller's audio, no call detail and no phone numbers"),
            "the copilot must not borrow the prompt disclosure: {drafting}"
        );
        // Not the summariser's sentence either, although the endpoint and the dialect are the same.
        let summarising = Capability::LanguageModel.sends();
        assert!(summarising.contains("transcript"), "{summarising}");
        assert_ne!(drafting, summarising);
        // "No two capabilities print the same sentence" is deliberately NOT asserted here.
        // `transcribers::tests::no_two_kinds_capabilities_or_roles_share_a_disclosure_sentence` already
        // does it, and over a wider set: every transcriber kind, every transcriber and voice-bot role and
        // every capability, pairwise. A second pairwise loop over a subset of that would be duplicate
        // logic that could also drift, so what stays here is only what is true of *this* capability and of
        // nothing else — the words it must contain, and the two sentences it must not be.

        // The narrower choice exists only where there is something to leave out, and it has to say so
        // in a way the full sentence does not: no directory, and placeholders instead.
        let without = Capability::FlowCopilot
            .sends_without_the_directory()
            .expect("the copilot can work from the flow language alone");
        assert!(without.contains("nothing else"), "{without}");
        assert!(without.contains("placeholders"), "{without}");
        assert_ne!(without, drafting);
        for capability in [
            Capability::TextToSpeech,
            Capability::SpeechToText,
            Capability::LanguageModel,
        ] {
            assert_eq!(
                capability.sends_without_the_directory(),
                None,
                "{capability:?} has nothing to leave out, so offering the choice would be a lie"
            );
        }
    }

    #[test]
    fn every_kind_and_hosting_word_reads_back_as_itself_and_nothing_else_does() {
        for kind in ProviderKind::ALL {
            assert_eq!(
                ProviderKind::from_stored(kind.as_str()).expect("stored"),
                kind
            );
        }
        for hosting in [Hosting::Cloud, Hosting::Local] {
            assert_eq!(
                Hosting::from_stored(hosting.as_str()).expect("stored"),
                hosting
            );
        }
        assert!(ProviderKind::from_stored("something-else").is_err());
        assert!(Hosting::from_stored("elsewhere").is_err());
    }
}
