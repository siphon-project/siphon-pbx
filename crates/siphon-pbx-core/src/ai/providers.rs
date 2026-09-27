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
use crate::{AiProviderId, AiVoiceId, TenantId, clean_name, is_uuid};

/// The longest base URL accepted, matching the column.
const MAX_BASE_URL: usize = 512;
/// The longest key accepted, in characters. Every published key format is far under this.
const MAX_API_KEY_CHARS: usize = 512;
/// The longest model or voice identifier accepted, matching the columns.
const MAX_IDENTIFIER: usize = 128;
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

            fn from_stored(word: &str) -> Result<Self> {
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
        /// The `audio/speech` shape, which the hosted service that defined it serves and which a
        /// self-hosted server implementing the same route serves too.
        OpenAiCompatible = "openai-compatible",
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
    pub const ALL: [Self; 3] = [Self::Cartesia, Self::Deepgram, Self::OpenAiCompatible];

    /// Whether this kind's voice is named by a voice identifier beside the model, or by the model on its
    /// own. One provider's models each *are* a voice, so a voice identifier beside it would be a field
    /// with nowhere to go.
    pub fn needs_a_voice_identifier(self) -> bool {
        match self {
            Self::Cartesia | Self::OpenAiCompatible => true,
            Self::Deepgram => false,
        }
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

    /// The key as a header value is formed from. Only [`crate::ai::speech`] calls this.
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
        }
    }

    /// The path appended to the base URL to turn text into speech. Stated here so the console can show
    /// an administrator the whole URL a generation will use rather than leaving them to guess.
    pub fn speech_path(self) -> &'static str {
        match self {
            Self::Cartesia => "/tts/bytes",
            Self::Deepgram => "/v1/speak",
            Self::OpenAiCompatible => "/v1/audio/speech",
        }
    }
}

/// One kind as the console lists it: everything needed to draw the form for it, with no shape of a
/// request duplicated in the browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindDescription {
    pub kind: ProviderKind,
    pub default_base_url: &'static str,
    /// The path a generation appends to the base URL.
    pub speech_path: &'static str,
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
            speech_path: kind.speech_path(),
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
    ai_providers.created_at, ai_providers.updated_at";

fn provider_from_row(row: &Row) -> Result<Provider> {
    let base_url: String = row.get(4);
    let host = BaseUrl::parse(&base_url)
        .map_or_else(|_| base_url.clone(), |parsed| parsed.host().to_owned());
    let voices: i64 = row.get(6);
    Ok(Provider {
        id: AiProviderId::new(row.get::<_, String>(0)),
        name: row.get(1),
        kind: ProviderKind::from_stored(row.get(2))?,
        hosting: Hosting::from_stored(row.get(3))?,
        base_url,
        endpoint_host: host,
        has_api_key: row.get(5),
        voices: u32::try_from(voices).unwrap_or(u32::MAX),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(7))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(8))?,
    })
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
    let name: String = transaction
        .query_opt(
            "DELETE FROM ai_providers WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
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
    let name: String = transaction
        .query_opt(
            "DELETE FROM ai_voices WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "ai_voice.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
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
    let api_key = match sealed {
        None => None,
        Some(sealed) => {
            let master = sealing_key(key)?;
            let opened = seal::open(
                master,
                &Context::new(SEALED_TABLE, SEALED_COLUMN, voice.provider_id.as_str()),
                &sealed,
            )
            .map_err(|error| Error::Corrupt {
                what: "provider key",
                reason: format!("it will not open: {error}"),
            })?;
            Some(ApiKey::new(String::from_utf8(opened).map_err(|_| {
                Error::Corrupt {
                    what: "provider key",
                    reason: "it is not text".to_owned(),
                }
            })?))
        }
    };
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
    fn every_kind_is_in_the_catalogue_with_the_path_a_generation_appends() {
        let catalogue = kinds();
        assert_eq!(catalogue.len(), ProviderKind::ALL.len());
        for description in &catalogue {
            // A base URL the console offers must be one it would accept back.
            let parsed = BaseUrl::parse(description.default_base_url).expect("a base URL");
            assert_eq!(parsed.as_str(), description.default_base_url);
            assert!(parsed.may_carry_a_credential(), "{description:?}");
            // The path is absolute and has nothing to join wrongly.
            assert!(description.speech_path.starts_with('/'), "{description:?}");
            assert!(!description.speech_path.ends_with('/'), "{description:?}");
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
