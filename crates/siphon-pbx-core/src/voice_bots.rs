//! The voice-bot endpoint an organisation configures, and the secret a bot proves itself with.
//!
//! A voice bot is a service the organisation runs beside the PBX: the media engine dials its WebSocket
//! and becomes the bot's client, so the bot hears the caller as linear PCM and speaks back the same way
//! without ever touching RTP, a codec or SIP. What is stored here is where to dial it and how to tell
//! its reports apart from a stranger's — nothing else.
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
//!     column and the organisation bound to it.
//!
//! **The secret never travels in a URL.** It goes from the bot to us, in an `Authorization` header over
//! HTTPS. What does travel in the URL the engine dials is the call's own session token, and that is not
//! a credential: it names one live call, grants nothing beyond it, is minted per call and dies with the
//! call. See [`crate::voice_sessions`].

use std::fmt;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::Row;

use crate::TenantId;
use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::seal::{self, Context, MasterKey, SealError};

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

/// The organisation's bot as read back: whether it has a secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceBot {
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

/// The organisation's bot as configured.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceBotSettings {
    pub endpoint: String,
    /// Write-only. On a change, none (or an empty one) keeps the stored secret.
    #[serde(default)]
    pub secret: Option<BotSecret>,
}

const COLUMNS: &str = "endpoint, secret IS NOT NULL, created_at, updated_at";

fn from_row(row: &Row) -> Result<VoiceBot> {
    let endpoint: String = row.get(0);
    let parsed = Endpoint::parse(&endpoint);
    Ok(VoiceBot {
        endpoint_host: parsed
            .as_ref()
            .map_or_else(|_| endpoint.clone(), |parsed| parsed.host().to_owned()),
        is_protected: parsed.as_ref().is_ok_and(Endpoint::is_protected),
        endpoint,
        has_secret: row.get(1),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(2))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(3))?,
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

fn seal_secret(key: &MasterKey, tenant: &TenantId, secret: &BotSecret) -> Result<Vec<u8>> {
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

/// Check the endpoint and the secret on their own, then that they fit together.
fn checked(settings: &VoiceBotSettings) -> Result<(Endpoint, Option<BotSecret>)> {
    let endpoint = Endpoint::parse(&settings.endpoint)?;
    let secret = checked_secret(settings.secret.as_ref())?;
    if !endpoint.is_protected() {
        return Err(Error::Invalid(format!(
            "{} is plain ws:// to a host that is not loopback, so every caller's voice would cross the network in clear text: serve the bot over wss://, or run it on this machine and reach it over loopback",
            endpoint.as_str()
        )));
    }
    Ok((endpoint, secret))
}

/// The organisation's bot, or `None` while it has none.
pub async fn get(database: &Database, tenant: &TenantId) -> Result<Option<VoiceBot>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!("SELECT {COLUMNS} FROM voice_bots WHERE tenant_id = $1::text::uuid"),
            &[&tenant.as_str()],
        )
        .await?;
    row.as_ref().map(from_row).transpose()
}

/// Whether the organisation has an endpoint at all: what the flow validator asks so the editor can say
/// on the canvas that a voice block has nowhere to send the call.
pub async fn configured(database: &Database, tenant: &TenantId) -> Result<bool> {
    let connection = database.get().await?;
    Ok(connection
        .query_opt(
            "SELECT 1 FROM voice_bots WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .is_some())
}

/// Configure the organisation's bot, or change it. Given no secret it keeps the one stored.
pub async fn set(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    settings: &VoiceBotSettings,
) -> Result<VoiceBot> {
    let (endpoint, secret) = checked(settings)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored: Option<bool> = transaction
        .query_opt(
            "SELECT secret IS NOT NULL FROM voice_bots
             WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .map(|row| row.get(0));
    // The secret travels the other way, from the bot to us, so moving the endpoint hands it to nobody.
    // But the endpoint is where the audio of every call the bot serves is streamed, and one rule for every
    // record holding a secret is one rule nobody has to reason about per record: a bot holding one is the
    // organisation's alone to change.
    by.may_change_what_holds_a_secret("the voice bot", stored == Some(true))?;
    // Whether the stored secret stays, and what replaces it otherwise.
    let (keep, sealed) = match (secret.as_ref(), stored) {
        (Some(secret), _) => (false, Some(seal_secret(sealing_key(key)?, tenant, secret)?)),
        (None, Some(true)) => (true, None),
        (None, _) => (false, None),
    };
    transaction
        .execute(
            "INSERT INTO voice_bots (tenant_id, endpoint, secret)
             VALUES ($1::text::uuid, $2, $4::bytea)
             ON CONFLICT (tenant_id) DO UPDATE SET endpoint = $2,
                 secret = CASE WHEN $3::boolean THEN voice_bots.secret ELSE $4::bytea END,
                 updated_at = now()",
            &[&tenant.as_str(), &endpoint.as_str(), &keep, &sealed],
        )
        .await?;
    let bot = from_row(
        &transaction
            .query_one(
                &format!("SELECT {COLUMNS} FROM voice_bots WHERE tenant_id = $1::text::uuid"),
                &[&tenant.as_str()],
            )
            .await?,
    )?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "voice_bot.set",
        &bot.endpoint_host,
    )
    .await?;
    transaction.commit().await?;
    Ok(bot)
}

/// Remove the organisation's bot and its secret. Flows that name a voice block keep it: they take the
/// block's unavailable port, which is what an endpoint that is not there means.
pub async fn delete(database: &Database, by: Actor<'_>, tenant: &TenantId) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let endpoint: String = transaction
        .query_opt(
            "DELETE FROM voice_bots WHERE tenant_id = $1::text::uuid RETURNING endpoint",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice bot"))?
        .get(0);
    let host = Endpoint::parse(&endpoint).map_or(endpoint, |parsed| parsed.host().to_owned());
    audit::record(&transaction, Some(tenant), by, "voice_bot.deleted", &host).await?;
    transaction.commit().await?;
    Ok(())
}

/// Where the organisation's bot is, for the handover that dials it. On the call's path, so it is one
/// query and no more.
///
/// The secret is deliberately **not** read here. Only [`secret`] opens it, and its only caller is the
/// route a bot's own report arrives on — so the master key is touched where a credential is being
/// checked and nowhere near the code that answers a call.
pub async fn endpoint(database: &Database, tenant: &TenantId) -> Result<Option<Endpoint>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT endpoint FROM voice_bots WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    Endpoint::parse(&row.get::<_, String>(0)).map(Some)
}

/// The secret the organisation's bot proves itself with, opened under the master key. `None` where the
/// organisation has no bot, or its bot has no secret — which the caller must read as "nothing
/// authenticates a report", never as "every report is authentic".
pub async fn secret(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
) -> Result<Option<BotSecret>> {
    let connection = database.get().await?;
    let Some(sealed) = connection
        .query_opt(
            "SELECT secret FROM voice_bots WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .and_then(|row| row.get::<_, Option<Vec<u8>>>(0))
    else {
        return Ok(None);
    };
    let opened = seal::open(
        sealing_key(key)?,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, tenant.as_str()),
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
