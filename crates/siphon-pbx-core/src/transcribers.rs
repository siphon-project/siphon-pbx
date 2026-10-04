//! The service a call's audio is transcribed by, and the per-call sessions it works through.
//!
//! **What a transcriber is.** A WebSocket server the media engine streams a copy of a call's audio to,
//! two channels interleaved — channel 0 the caller, channel 1 the callee
//! ([`crate::ai::transcript::Speaker`]) — which recognises both sides and posts the finished transcript
//! back to siphon-pbx when the call is over. Everything about *how* it recognises is its own business: it
//! holds its own provider credentials, the same division [`crate::voice_bots`] settled for a bot. What the
//! PBX hands it per call is only what it cannot know — which call it is on, and whether that call's flow
//! asked for a summary as well.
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

use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::voice_bots::Endpoint;
use crate::{TenantId, time};

/// How long a session names its call after the step opened it.
///
/// It has to cover a whole call plus however long the transcriber takes to finish recognising it, which is
/// seconds for a streaming recogniser and minutes for one that works on the finished audio. Four hours is
/// far past both and is a bound rather than a target: what it stops is a token being replayed
/// indefinitely, and it is also what makes the table drain instead of growing with the call log.
pub const SESSION_LIFETIME: std::time::Duration = std::time::Duration::from_secs(4 * 60 * 60);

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

/// What an administrator submits.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriberSettings {
    pub endpoint: String,
    /// Absent, or empty, keeps the secret already stored. There is no way to read one back.
    #[serde(default)]
    pub secret: Option<TranscriberSecret>,
}

/// The organisation's transcriber as it is read back: whether it has a secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Transcriber {
    /// Where the media engine dials it.
    pub endpoint: String,
    /// The host on its own: where a caller's voice goes, said as a fact rather than as a setting. What the
    /// console prints in its disclosure sentence.
    pub host: String,
    /// Whether a caller's audio and a session token may cross this address: over TLS, or to a loopback
    /// address written out.
    pub protected: bool,
    /// Whether a secret is stored. Without one nothing can tell this transcriber's posts from a
    /// stranger's, so a transcript posted for one of its sessions is refused.
    pub has_secret: bool,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// Which credential authorises reading a brief and posting a transcript for this organisation's sessions.
#[derive(Debug)]
pub enum TranscriberAuthentication {
    /// A secret is stored: the credential presented must be it.
    Secret(TranscriberSecret),
    /// None is stored, which authenticates nothing. Refused, for the reason in this module's own notes.
    NoSecret,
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

const COLUMNS: &str = "transcribers.endpoint, transcribers.secret IS NOT NULL,
    transcribers.created_at, transcribers.updated_at";

fn from_row(row: &tokio_postgres::Row) -> Result<Transcriber> {
    let stored: String = row.get(0);
    // Parsed rather than split by hand, so what the console shows as the host is the host the engine
    // dials. A stored row that will not parse is corrupt rather than invalid: nothing but this module
    // writes one, and the writer checked it.
    let endpoint = Endpoint::parse(&stored).map_err(|error| Error::Corrupt {
        what: "transcriber",
        reason: error.to_string(),
    })?;
    Ok(Transcriber {
        endpoint: endpoint.as_str().to_owned(),
        host: endpoint.host().to_owned(),
        protected: endpoint.is_protected(),
        has_secret: row.get(1),
        created_at: time::timestamp(row.get::<_, SystemTime>(2))?,
        updated_at: time::timestamp(row.get::<_, SystemTime>(3))?,
    })
}

/// The organisation's transcriber, or `None` where it has configured none — which is the ordinary state.
pub async fn get(database: &Database, tenant: &TenantId) -> Result<Option<Transcriber>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!("SELECT {COLUMNS} FROM transcribers WHERE tenant_id = $1::text::uuid"),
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
    settings: &TranscriberSettings,
) -> Result<Transcriber> {
    let endpoint = checked_endpoint(&settings.endpoint)?;
    let secret = checked_secret(settings.secret.as_ref())?;
    let sealed = secret
        .as_ref()
        .map(|secret| seal_secret(sealing_key(key)?, tenant, secret))
        .transpose()?;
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
    transaction
        .execute(
            "INSERT INTO transcribers (tenant_id, endpoint, secret)
             VALUES ($1::text::uuid, $2, $3::bytea)
             ON CONFLICT (tenant_id) DO UPDATE SET
                 endpoint = excluded.endpoint,
                 -- Null keeps what is stored, which is what makes a save without a secret a change of
                 -- address and not a removal of the credential.
                 secret = coalesce(excluded.secret, transcribers.secret),
                 updated_at = now()",
            &[&tenant.as_str(), &endpoint.as_str(), &sealed],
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
        // there. The host is the disclosure: it is where a caller's voice goes.
        &transcriber.host,
    )
    .await?;
    transaction.commit().await?;
    tracing::info!(
        organisation = %tenant,
        host = transcriber.host,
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

async fn fetch(
    client: &impl tokio_postgres::GenericClient,
    tenant: &TenantId,
) -> Result<Transcriber> {
    let row = client
        .query_opt(
            &format!("SELECT {COLUMNS} FROM transcribers WHERE tenant_id = $1::text::uuid"),
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("transcriber"))?;
    from_row(&row)
}

/// Where the organisation's transcriber is, for a Transcribe step to point the media engine at.
///
/// The address only — never the secret. That is read on the route a transcript arrives on, which is the one
/// place a credential is being checked; nothing on the path that starts a transcription needs it, so
/// nothing on that path opens it.
pub async fn endpoint(database: &Database, tenant: &TenantId) -> Result<Option<Endpoint>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT endpoint FROM transcribers WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let stored: String = row.get(0);
    Endpoint::parse(&stored)
        .map(Some)
        .map_err(|error| Error::Corrupt {
            what: "transcriber",
            reason: error.to_string(),
        })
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
            "SELECT secret FROM transcribers WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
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
