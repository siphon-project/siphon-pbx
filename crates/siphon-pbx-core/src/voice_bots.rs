//! An organisation's voice bots, and the secret each proves itself with.
//!
//! A voice bot is the thing that talks to the caller. It has a name of its own because a flow's voice
//! block says which bot it wants, and an organisation may have several: a receptionist, an out-of-hours
//! assistant, one per language. A bot is reached at an endpoint — the media engine dials its WebSocket and
//! becomes its client, so the bot hears the caller as linear PCM and speaks back the same way without ever
//! touching RTP, a codec or SIP. What is stored here is a bot's name, where to dial it, and how to tell its
//! reports apart from a stranger's — nothing else.
//!
//! **A flow names a bot by [`crate::VoiceBotId`], never by its name**, so renaming one leaves every
//! published flow version pointing at the same bot. The rule for a version published before a flow could
//! name one lives in the flow crate, in `siphon_pbx_flow::directory::choose_voice_bot`, because the
//! validator and the executor both have to give it the same answer.
//!
//! **Deliberately not stored here: anything about recognition, language models or synthesis.** The bot
//! runs all three itself and holds its own credentials for them. Copying an organisation's provider keys
//! through the PBX on every call would multiply the places one can leak and make rotating one
//! meaningless, and it would put the PBX in the business of a chain it does not run. What a bot is
//! handed per call is only what it cannot work out for itself: what the block is for, which options it
//! may report, and which call it is on. So the disclosure an operator is owed is short and exact — the
//! caller's audio and the block's instructions leave the machine for the bot, and where the bot sends
//! them next is the bot's configuration, not the PBX's.
//!
//! Two rules about the credential, enforced rather than advised, and the same two [`crate::ai`]'s
//! providers keep:
//!
//!   * plain `ws://` is only ever allowed to a loopback address written out — the shape of a bot on the
//!     same host. A caller's voice crossing a network in clear is worse than no feature at all, and so
//!     is a URL from which a bot's reply could be forged;
//!   * the secret goes in and never comes back out, sealed under the master key with the table, the
//!     column and **the bot's own row** bound to it, so a sealed value lifted into another bot's row does
//!     not open there either.
//!
//! **The secret never travels in a URL.** It goes from the bot to us, in an `Authorization` header over
//! HTTPS. What does travel in the URL the engine dials is the call's own session token, and that is not
//! a credential: it names one live call, grants nothing beyond it, is minted per call and dies with the
//! call. See [`crate::voice_sessions`].

use std::fmt;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Row};

use siphon_pbx_flow::model::Reference;

use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::references::ensure_unused;
use crate::seal::{self, Context, MasterKey, SealError};
use crate::{TenantId, VoiceBotId, clean_name, is_uuid};

/// The longest endpoint accepted, matching the column.
const MAX_ENDPOINT: usize = 512;
/// The longest secret accepted, in characters.
const MAX_SECRET_CHARS: usize = 512;
/// The shortest secret accepted. It authenticates every report a bot makes, so a short one is worse
/// than none: none at least fails closed on a deployment that has to keep the endpoint on loopback.
const MIN_SECRET_CHARS: usize = 16;
/// Where the secret is sealed: the table and column, with the organisation as the row.
const SEALED_TABLE: &str = "voice_bots";
const SEALED_COLUMN: &str = "secret";

/// A bot's shared secret as submitted. Never shown: its `Debug` says nothing of it, and it cannot be
/// serialized.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct BotSecret(String);

impl BotSecret {
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Whether `presented` is this secret. Compared in constant time, so a wrong guess tells a caller
    /// nothing about how much of it was right.
    pub fn matches(&self, presented: &str) -> bool {
        let stored = self.0.as_bytes();
        let presented = presented.as_bytes();
        stored.len() == presented.len()
            && stored
                .iter()
                .zip(presented)
                .fold(0u8, |difference, (left, right)| difference | (left ^ right))
                == 0
    }
}

impl fmt::Debug for BotSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BotSecret(..)")
    }
}

/// A WebSocket endpoint as it will be stored: trimmed, without a trailing slash, and checkable.
///
/// Parsed by hand rather than through a URL type, as [`crate::ai::providers::BaseUrl`] is and for the
/// same reasons: the column holds a text form this has to agree with exactly, and the rule about what
/// may carry a caller's voice is about the host, which is the part worth being explicit over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    uri: String,
    host: String,
    secure: bool,
}

impl Endpoint {
    /// Parse an endpoint, or say what is wrong with it.
    pub fn parse(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        let refused = |reason: &str| {
            Error::Invalid(format!(
                "{trimmed:?} is not a bot address: {reason}. Give one such as wss://bot.example.com/stream, or ws://127.0.0.1:9001/stream for a bot on this machine"
            ))
        };
        if trimmed.len() > MAX_ENDPOINT {
            return Err(Error::Invalid(format!(
                "a bot address may have at most {MAX_ENDPOINT} characters"
            )));
        }
        let (secure, rest) = match trimmed.split_once("://") {
            Some(("wss", rest)) => (true, rest),
            Some(("ws", rest)) => (false, rest),
            _ => return Err(refused("it must begin ws:// or wss://")),
        };
        // Trailing slashes go: the call's own parameters are appended with a `?`, and a path ending in
        // two slashes is a different path on some servers.
        let rest = rest.trim_end_matches('/');
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(authority, _)| {
            (authority, &rest[authority.len()..])
        });
        if authority.is_empty() {
            return Err(refused("it names no host"));
        }
        if authority.contains('@') {
            return Err(refused(
                "it must not carry a user name or a password; the secret is a setting of its own",
            ));
        }
        if rest.contains('?') || rest.contains('#') {
            return Err(refused(
                "it must have no query string and no fragment: the call's own parameters are added to it",
            ));
        }
        // The media engine expands `{call_id}` and three other placeholders in the address it dials,
        // and refuses the whole call rather than passing an unknown one through — so a stray brace here
        // would not be a cosmetic problem, it would be every call to this bot failing to be answered.
        if rest.contains('{') || rest.contains('}') {
            return Err(refused(
                "it must have no braces in it: the media engine reads those as placeholders and refuses an address with one it does not know",
            ));
        }
        if rest.chars().any(char::is_whitespace) || rest.chars().any(char::is_control) {
            return Err(refused("it must have no spaces in it"));
        }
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
            uri: format!("{}://{authority}{path}", if secure { "wss" } else { "ws" }),
            host,
            secure,
        })
    }

    /// The endpoint as it is stored.
    pub fn as_str(&self) -> &str {
        &self.uri
    }

    /// The host on its own: where a caller's voice goes, said as a fact rather than a setting.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Whether a caller's audio and a session token may cross this endpoint: over TLS, or to a loopback
    /// address written out. A name is not a loopback address, however it usually resolves.
    pub fn is_protected(&self) -> bool {
        self.secure || is_loopback(&self.host)
    }

    /// The address the media engine dials for one call: this endpoint, the engine's own `{call_id}`
    /// placeholder, and the call's session token.
    ///
    /// `{call_id}` is left for siphon-sip to expand, which it does against the A-leg's SIP Call-ID —
    /// the same identifier every call record, capture and CDR row is keyed on, so the bot and the PBX
    /// join on it with nothing to agree beforehand. The token is substituted here, because only this
    /// process knows it.
    pub fn for_call(&self, session: &crate::voice_sessions::SessionToken) -> String {
        format!("{}?call={{call_id}}&session={}", self.uri, session.as_str())
    }
}

/// Whether `host` is a loopback address written out.
fn is_loopback(host: &str) -> bool {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

/// One of the organisation's bots as read back: whether it has a secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceBot {
    pub id: VoiceBotId,
    /// What an author picks it out by. Unique within the organisation, and never what a flow stores.
    pub name: String,
    pub endpoint: String,
    /// The host of `endpoint`: where a caller's voice goes, said as a fact rather than a setting.
    pub endpoint_host: String,
    /// Whether a caller's audio crosses a network in the clear to reach this bot. False for `wss` and
    /// for a bot on loopback; there is no third case, because the other addresses are refused.
    pub is_protected: bool,
    pub has_secret: bool,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// A bot as configured.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceBotSettings {
    pub name: String,
    pub endpoint: String,
    /// Write-only. On a change, none (or an empty one) keeps the stored secret.
    #[serde(default)]
    pub secret: Option<BotSecret>,
}

const COLUMNS: &str = "id::text, name, endpoint, secret IS NOT NULL, created_at, updated_at";

fn from_row(row: &Row) -> Result<VoiceBot> {
    let endpoint: String = row.get(2);
    let parsed = Endpoint::parse(&endpoint);
    Ok(VoiceBot {
        id: VoiceBotId::new(row.get::<_, String>(0)),
        name: row.get(1),
        endpoint_host: parsed
            .as_ref()
            .map_or_else(|_| endpoint.clone(), |parsed| parsed.host().to_owned()),
        is_protected: parsed.as_ref().is_ok_and(Endpoint::is_protected),
        endpoint,
        has_secret: row.get(3),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(4))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(5))?,
    })
}

/// A bot's id as it arrives from a URL: anything but a UUID names no bot of anybody's.
fn check_id(id: &VoiceBotId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("voice bot"))
    }
}

fn name_taken(name: &str) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let name = name.to_owned();
    conflict_on_duplicate(move || {
        format!("a voice bot named \u{201c}{name}\u{201d} already exists")
    })
}

/// The key the secret is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a bot secret cannot be stored: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

/// Seal a bot's secret to the row it is stored in.
///
/// **The row, not the organisation** — the binding `Context` is documented to take. It was the
/// organisation's id while the organisation *was* the row, and the one bot each organisation already had
/// keeps an id equal to it (migration 0041), so that bot's stored secret still opens under this.
fn seal_secret(key: &MasterKey, id: &VoiceBotId, secret: &BotSecret) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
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
fn checked_secret(secret: Option<&BotSecret>) -> Result<Option<BotSecret>> {
    let Some(trimmed) = secret
        .map(|secret| secret.0.trim())
        .filter(|trimmed| !trimmed.is_empty())
    else {
        return Ok(None);
    };
    let length = trimmed.chars().count();
    if length > MAX_SECRET_CHARS {
        return Err(Error::Invalid(format!(
            "a bot secret may have at most {MAX_SECRET_CHARS} characters"
        )));
    }
    if length < MIN_SECRET_CHARS {
        return Err(Error::Invalid(format!(
            "a bot secret needs at least {MIN_SECRET_CHARS} characters: it is the whole of what tells this bot's reports from a stranger's"
        )));
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::Invalid(
            "a bot secret cannot hold spaces, line breaks or characters outside printable ASCII; check what was pasted"
                .to_owned(),
        ));
    }
    Ok(Some(BotSecret::new(trimmed)))
}

/// Settings that passed every check. Its `Debug` is safe: [`BotSecret`]'s shows nothing of the secret.
#[derive(Debug)]
struct Checked {
    name: String,
    endpoint: Endpoint,
    secret: Option<BotSecret>,
}

/// Check the name, the endpoint and the secret on their own, then that they fit together.
fn checked(settings: &VoiceBotSettings) -> Result<Checked> {
    let name = clean_name("voice bot", &settings.name)?;
    let endpoint = Endpoint::parse(&settings.endpoint)?;
    let secret = checked_secret(settings.secret.as_ref())?;
    if !endpoint.is_protected() {
        return Err(Error::Invalid(format!(
            "{} is plain ws:// to a host that is not loopback, so every caller's voice would cross the network in clear text: serve the bot over wss://, or run it on this machine and reach it over loopback",
            endpoint.as_str()
        )));
    }
    Ok(Checked {
        name,
        endpoint,
        secret,
    })
}

/// The organisation's bots, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<VoiceBot>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM voice_bots WHERE tenant_id = $1::text::uuid ORDER BY name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// One of the organisation's bots.
pub async fn get(database: &Database, tenant: &TenantId, id: &VoiceBotId) -> Result<VoiceBot> {
    check_id(id)?;
    let connection = database.get().await?;
    fetch(&*connection, tenant, id).await
}

async fn fetch(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<VoiceBot> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM voice_bots
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice bot"))?;
    from_row(&row)
}

/// Every bot the organisation has, as the flow directory names them: which bots exist, and nothing about
/// where any of them is. That is all the validator and the executor need to decide which bot a voice block
/// resolves to, so the endpoint stays out of the snapshot a simulation runs against.
pub async fn ids(database: &Database, tenant: &TenantId) -> Result<Vec<VoiceBotId>> {
    let connection = database.get().await?;
    Ok(connection
        .query(
            "SELECT id::text FROM voice_bots WHERE tenant_id = $1::text::uuid ORDER BY name",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| VoiceBotId::new(row.get::<_, String>(0)))
        .collect())
}

/// Add a bot. A secret needs the master key to seal it under.
///
/// **Refused while a live flow version leaves a voice block unnamed and this would be the second bot.**
/// Such a version resolves to the organisation's bot only while there is exactly one, so adding a second
/// would take every call reaching that block to the block's unavailable port, with nothing having said so.
/// Publishing those flows with a bot chosen is one action and it is the author's to take; breaking calls
/// they are not watching is not something to do on their behalf.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    settings: &VoiceBotSettings,
) -> Result<VoiceBot> {
    let checked = checked(settings)?;
    let sealing = match checked.secret.as_ref() {
        Some(secret) => Some((sealing_key(key)?, secret)),
        None => None,
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Serialised per organisation before the count is read. The count is the whole of the second-bot guard,
    // and a guard decided on a count read outside a lock holds only while nobody is racing it: two
    // administrators adding a bot at the same moment would both see "none" and both insert, and a live flow
    // that named no bot would quietly stop resolving to one. The organisation's own row is the thing both
    // transactions have in common, so it is what they queue on.
    transaction
        .execute(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?;
    let existing: i64 = transaction
        .query_one(
            "SELECT count(*) FROM voice_bots WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .get(0);
    if existing == 1 {
        refuse_a_second_bot_while_a_live_flow_names_none(&transaction, tenant).await?;
    }
    // The id comes first: the secret is sealed to the row it is stored in.
    let id = VoiceBotId::new(
        transaction
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await?
            .get::<_, String>(0),
    );
    let sealed = sealing
        .map(|(master, secret)| seal_secret(master, &id, secret))
        .transpose()?;
    transaction
        .execute(
            "INSERT INTO voice_bots (id, tenant_id, name, endpoint, secret)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5::bytea)",
            &[
                &id.as_str(),
                &tenant.as_str(),
                &checked.name,
                &checked.endpoint.as_str(),
                &sealed,
            ],
        )
        .await
        .map_err(name_taken(&checked.name))?;
    let bot = fetch(&transaction, tenant, &id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "voice_bot.created",
        &bot.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(bot)
}

/// The live flow versions whose voice blocks name no bot, refused as a conflict naming them.
///
/// Read off the stored documents rather than remembered anywhere: a published version is immutable, so
/// what it says is the only thing that can answer this.
async fn refuse_a_second_bot_while_a_live_flow_names_none(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<()> {
    let flows = client
        .query(
            "SELECT flows.name, flow_versions.document::text
             FROM flows JOIN flow_versions
               ON flow_versions.flow_id = flows.id AND flow_versions.version = flows.live_version
             WHERE flows.tenant_id = $1::text::uuid
             ORDER BY flows.name",
            &[&tenant.as_str()],
        )
        .await?;
    let mut unnamed = Vec::new();
    for row in &flows {
        let flow: siphon_pbx_flow::model::Flow =
            crate::error::parse_stored("flow version", row.get(1))?;
        if flow
            .nodes
            .iter()
            .any(|node| voice_block_naming_no_bot(&node.block))
        {
            unnamed.push(format!("\u{201c}{}\u{201d}", row.get::<_, String>(0)));
        }
    }
    if unnamed.is_empty() {
        return Ok(());
    }
    Err(Error::Conflict(format!(
        "the live version of flow {} has a voice block that does not say which bot, which works only \
         while there is one bot to mean: publish {} with a bot chosen first, then add this one",
        unnamed.join(", "),
        if unnamed.len() == 1 { "it" } else { "them" }
    )))
}

/// Whether this block hands the caller to a bot without saying which.
fn voice_block_naming_no_bot(block: &siphon_pbx_flow::model::Block) -> bool {
    use siphon_pbx_flow::model::Block;
    match block {
        Block::VoiceBot(block) => block.bot.is_none(),
        Block::VoiceMenu(block) => block.bot.is_none(),
        _ => false,
    }
}

/// Change a bot. Given no secret it keeps the one stored.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    id: &VoiceBotId,
    settings: &VoiceBotSettings,
) -> Result<VoiceBot> {
    check_id(id)?;
    let checked = checked(settings)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let has_secret: bool = transaction
        .query_opt(
            "SELECT secret IS NOT NULL FROM voice_bots
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice bot"))?
        .get(0);
    // The secret travels the other way, from the bot to us, so moving the endpoint hands it to nobody.
    // But the endpoint is where the audio of every call the bot serves is streamed, and one rule for every
    // record holding a secret is one rule nobody has to reason about per record: a bot holding one is the
    // organisation's alone to change.
    by.may_change_what_holds_a_secret("the voice bot", has_secret)?;
    // Whether the stored secret stays, and what replaces it otherwise.
    let (keep, sealed) = match (checked.secret.as_ref(), has_secret) {
        (Some(secret), _) => (false, Some(seal_secret(sealing_key(key)?, id, secret)?)),
        (None, true) => (true, None),
        (None, false) => (false, None),
    };
    transaction
        .execute(
            "UPDATE voice_bots SET name = $3, endpoint = $4,
                 secret = CASE WHEN $5::boolean THEN secret ELSE $6::bytea END,
                 updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &checked.name,
                &checked.endpoint.as_str(),
                &keep,
                &sealed,
            ],
        )
        .await
        .map_err(name_taken(&checked.name))?;
    let bot = fetch(&transaction, tenant, id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "voice_bot.updated",
        &bot.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(bot)
}

/// Remove a bot and its secret.
///
/// **Refused while any flow names it**, draft or live version, and the refusal says which — the same guard a
/// prompt, a queue and a schedule have. A published version is immutable, so a bot deleted out from under
/// one could never be put back into it, and every call reaching that block would take its unavailable port
/// with nothing on the canvas saying why. Resolving it to another bot instead is the one answer that is not
/// defensible: the flow says which bot, and a call that reached a different one would be worse than a call
/// that reached none.
///
/// A voice block that names **no** bot holds no reference, so it does not stand in the way. Deleting the
/// last bot an organisation has therefore leaves such a block taking its unavailable port, which is exactly
/// what removing the bot has always meant and what the validator warns about.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(
        &transaction,
        tenant,
        Reference::VoiceBot(&siphon_pbx_flow::ids::VoiceBotId::from(id.as_str())),
        "voice bot",
    )
    .await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM voice_bots WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice bot"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "voice_bot.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}

/// Where one of the organisation's bots is, for the handover that dials it. On the call's path, so it is
/// one query and no more.
///
/// The secret is deliberately **not** read here. Only [`secret`] opens it, and its only caller is the
/// route a bot's own report arrives on — so the master key is touched where a credential is being
/// checked and nowhere near the code that answers a call.
///
/// `None` where the organisation has no such bot. Which bot to ask for is settled before this is called,
/// by `siphon_pbx_flow::directory::choose_voice_bot`, so a `None` here is a bot deleted between the call
/// starting and reaching its voice block rather than a question this function answers.
pub async fn endpoint(
    database: &Database,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<Option<Endpoint>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT endpoint FROM voice_bots
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    Endpoint::parse(&row.get::<_, String>(0)).map(Some)
}

/// The secret one bot proves itself with, opened under the master key.
///
/// **Which bot is asked for is the whole of the cross-bot refusal.** A session is minted for one bot, and
/// this is called with that bot's id, so another bot's secret is compared against a value it does not
/// equal and the report is refused. Nothing widens to "any secret of this organisation".
///
/// `None` where the organisation has no such bot, or that bot has no secret — which the caller must read
/// as "nothing authenticates a report", never as "every report is authentic".
pub async fn secret(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<Option<BotSecret>> {
    let connection = database.get().await?;
    let Some(sealed) = connection
        .query_opt(
            "SELECT secret FROM voice_bots
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .and_then(|row| row.get::<_, Option<Vec<u8>>>(0))
    else {
        return Ok(None);
    };
    let opened = seal::open(
        sealing_key(key)?,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
        &sealed,
    )
    .map_err(|error| Error::Corrupt {
        what: "bot secret",
        reason: format!("it will not open: {error}"),
    })?;
    Ok(Some(BotSecret::new(String::from_utf8(opened).map_err(
        |_| Error::Corrupt {
            what: "bot secret",
            reason: "it is not text".to_owned(),
        },
    )?)))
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

    fn settings(endpoint: &str, secret: Option<&str>) -> VoiceBotSettings {
        VoiceBotSettings {
            name: "Assistant".to_owned(),
            endpoint: endpoint.to_owned(),
            secret: secret.map(BotSecret::new),
        }
    }

    #[test]
    fn an_endpoint_keeps_its_port_and_path_and_loses_its_trailing_slashes() {
        let parsed = Endpoint::parse("  wss://bot.example.com/stream/  ").expect("an endpoint");
        assert_eq!(parsed.as_str(), "wss://bot.example.com/stream");
        assert_eq!(parsed.host(), "bot.example.com");
        let loopback = Endpoint::parse("ws://127.0.0.1:9001/stream").expect("an endpoint");
        assert_eq!(loopback.as_str(), "ws://127.0.0.1:9001/stream");
        assert_eq!(loopback.host(), "127.0.0.1");
        let ipv6 = Endpoint::parse("ws://[::1]:9001").expect("an endpoint");
        assert_eq!(ipv6.as_str(), "ws://[::1]:9001");
        assert_eq!(ipv6.host(), "[::1]");
    }

    #[test]
    fn an_endpoint_that_is_not_one_is_refused_and_the_refusal_says_what_to_give() {
        for refused in [
            "",
            "bot.example.com",
            "http://bot.example.com",
            "https://bot.example.com",
            "wss://",
            "wss:///stream",
            "wss://bot.example.com/stream?call=1",
            "wss://bot.example.com/stream#part",
            "wss://bot example.com",
            "wss://user:secret@bot.example.com",
        ] {
            assert!(
                Endpoint::parse(refused).is_err(),
                "{refused:?} was accepted"
            );
        }
        let message = invalid_message(Endpoint::parse("bot.example.com"));
        assert!(message.contains("wss://"), "{message}");
    }

    #[test]
    fn an_endpoint_with_a_brace_is_refused_because_the_engine_reads_it_as_a_placeholder() {
        // Not cosmetic: siphon-sip expands {call_id} and three others in the address it dials and
        // refuses the whole call on one it does not know, so a typo here is every call unanswered.
        let message = invalid_message(Endpoint::parse("ws://127.0.0.1:9001/{callid}"));
        assert!(message.contains("placeholder"), "{message}");
        assert!(Endpoint::parse("ws://127.0.0.1:9001/callid").is_ok());
    }

    #[test]
    fn a_callers_voice_may_cross_tls_or_loopback_and_nothing_else() {
        let protected = |uri: &str| Endpoint::parse(uri).expect("an endpoint").is_protected();
        assert!(protected("wss://bot.example.com/stream"));
        assert!(protected("ws://127.0.0.1:9001"));
        assert!(protected("ws://127.1.2.3:9001"));
        assert!(protected("ws://[::1]:9001"));
        assert!(!protected("ws://bot.example.com/stream"));
        assert!(!protected("ws://192.0.2.7:9001"));
        // A name that usually resolves to loopback is still a name.
        assert!(!protected("ws://localhost:9001"));
    }

    #[test]
    fn a_plain_endpoint_that_is_not_loopback_is_refused_whether_or_not_there_is_a_secret() {
        // The refusal is about the caller's audio, not about the credential: a bot reached in the clear
        // is refused even with no secret at all, which is what tells this rule from the provider one.
        for secret in [None, Some("a-long-enough-secret")] {
            let message = invalid_message(checked(&settings("ws://bot.example.com/s", secret)));
            assert!(message.contains("clear text"), "{message}");
            assert!(
                !message.contains("a-long-enough-secret"),
                "the secret leaks into {message}"
            );
        }
        // The control: the same shapes that are allowed.
        assert!(
            checked(&settings(
                "wss://bot.example.com/s",
                Some("a-long-enough-secret")
            ))
            .is_ok()
        );
        assert!(
            checked(&settings(
                "ws://127.0.0.1:9001/s",
                Some("a-long-enough-secret")
            ))
            .is_ok()
        );
        assert!(checked(&settings("ws://127.0.0.1:9001/s", None)).is_ok());
    }

    #[test]
    fn a_secret_is_long_printable_and_never_repeated_in_a_refusal() {
        assert!(checked_secret(None).expect("checked").is_none());
        assert!(
            checked_secret(Some(&BotSecret::new("")))
                .expect("checked")
                .is_none()
        );
        let short = invalid_message(checked_secret(Some(&BotSecret::new("tooshort"))));
        assert!(short.contains("at least"), "{short}");
        assert!(!short.contains("tooshort"), "the secret leaks into {short}");
        let spaced = invalid_message(checked_secret(Some(&BotSecret::new(
            "two secrets pasted together",
        ))));
        assert!(spaced.contains("check what was pasted"), "{spaced}");
        // A line ending from a copy is trimmed off; everything else is kept.
        let pasted = checked_secret(Some(&BotSecret::new("  a-long-enough-secret\n")))
            .expect("checked")
            .expect("a secret");
        assert!(pasted.matches("a-long-enough-secret"));
        let long = "s".repeat(MAX_SECRET_CHARS + 1);
        assert!(checked_secret(Some(&BotSecret::new(long))).is_err());
    }

    #[test]
    fn a_secret_matches_only_itself_and_its_debug_says_nothing_of_it() {
        let secret = BotSecret::new("do-not-print-me-either");
        assert!(secret.matches("do-not-print-me-either"));
        assert!(!secret.matches("do-not-print-me-eithe"));
        assert!(!secret.matches("do-not-print-me-eitherr"));
        assert!(!secret.matches(""));
        assert_eq!(format!("{secret:?}"), "BotSecret(..)");
        let debug = format!(
            "{:?}",
            settings("wss://bot.example.com", Some("do-not-print-me-either"))
        );
        assert!(
            !debug.contains("do-not-print-me-either"),
            "the secret leaks into {debug}"
        );
    }

    #[test]
    fn the_address_the_engine_dials_carries_the_engines_own_placeholder_and_the_calls_token() {
        let endpoint = Endpoint::parse("wss://bot.example.com/stream").expect("an endpoint");
        let session = crate::voice_sessions::SessionToken::new("0123456789abcdef");
        let dialled = endpoint.for_call(&session);
        assert_eq!(
            dialled,
            "wss://bot.example.com/stream?call={call_id}&session=0123456789abcdef"
        );
        // `{call_id}` is left for siphon-sip: it expands it against the A-leg's SIP Call-ID, which is
        // what every call record and capture is keyed on, so the two sides join with nothing agreed.
        assert!(dialled.contains("{call_id}"));
    }
}
