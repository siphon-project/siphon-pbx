//! The sessions that name a translated call to its translator, and the brief the translator reads.
//!
//! A translated call has one session, opened by the call's own actor when the Translate step runs and kept
//! until it expires. The media engine dials the translator on an address carrying the session's token; the
//! translator reads its brief over HTTP with the token and its own secret ([`crate::translators::authentication`]).
//!
//! **Why the brief is a row.** The engine's `start` frame names an offerer and an answerer and nothing
//! else, and which of them is the caller is known only to the call's actor, in another process from the one
//! that serves the brief. So the actor writes what it knows as it learns it: the caller when the session is
//! opened, the callee once somebody answers, and the channel mapping from the engine's own `ws_split_started`.
//! The brief endpoint waits for that mapping ([`SessionBrief::channels`]) and answers with it.
//!
//! **What leaves the machine about a call besides its audio** is what [`SessionBrief`] holds, and a translator
//! needs every field of it: who is on which channel and what each of them speaks. No organisation detail, no
//! flow.

use serde::{Deserialize, Serialize};

use crate::TenantId;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::translation_limits::{self, Owner, Reached};
use crate::translators::ProvidedBy;

/// How long a session names its call after it was opened. A bound rather than a target: it has to cover a
/// whole call, and what it stops is a token being replayed indefinitely and the table growing with the
/// call log.
pub const SESSION_LIFETIME: std::time::Duration = std::time::Duration::from_secs(8 * 60 * 60);

/// How many bytes of randomness a session token carries, as in [`crate::transcribers`].
pub const SESSION_TOKEN_BYTES: usize = 32;

/// Which side of the call a party is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Whoever placed the call this PBX answered.
    Caller,
    /// Whoever the call was connected to.
    Callee,
}

/// One party of a translated call, as the translator is told of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Party {
    pub role: Role,
    /// Their name where one is known: a caller's display name, an answering user's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Their number or extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    /// The language they speak, a BCP 47 tag.
    pub language: String,
    /// The SIP Call-ID of their dialog, the id of their channel on the control plane. Absent where this
    /// PBX holds no dialog for the party.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sip_call_id: Option<String>,
}

/// Which party is on which channel of the split's stereo stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    /// `0` or `1`.
    pub channel: u8,
    /// The engine's own name for the side: `offerer` or `answerer`.
    pub party: String,
    /// Whose it is on this call, matched by the SIP Call-ID the engine named. Absent where neither side's
    /// Call-ID is the call's own, which is said as unknown and never guessed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sip_call_id: Option<String>,
}

/// What a translator is told about the call it holds a session for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionBrief {
    /// The SIP Call-ID, so the translator's own logs line up with the PBX's.
    pub call_id: String,
    pub caller: Party,
    /// Absent until somebody has answered, which is before any split.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callee: Option<Party>,
    /// Absent until the engine has started the split; the brief endpoint waits for it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<Vec<Channel>>,
}

/// A session as this process reads it back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub tenant: TenantId,
    pub provided_by: ProvidedBy,
    pub brief: SessionBrief,
}

fn stored<T: Serialize>(what: &'static str, value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|error| Error::Corrupt {
        what,
        reason: error.to_string(),
    })
}

fn parsed<T: serde::de::DeserializeOwned>(what: &'static str, stored: &str) -> Result<T> {
    serde_json::from_str(stored).map_err(|error| Error::Corrupt {
        what,
        reason: error.to_string(),
    })
}

/// What opening a session came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opening {
    /// The session is open and its call holds a translation slot. This is its token.
    Opened(String),
    /// A cap on translated calls is reached, so no session was opened and no slot taken.
    LimitReached(Reached),
}

/// Open a session naming `sip_call_id` and `caller` to `tenant`'s translator, holding a translation slot for
/// the process `owner` names, and answer the token. A cap on translated calls that is already reached opens
/// nothing ([`Opening::LimitReached`]); see [`crate::translation_limits`] for why the check and the insert
/// cannot race past it.
///
/// Expired rows are swept in the same statement, the housekeeping every session table here has.
pub async fn open(
    database: &Database,
    tenant: &TenantId,
    sip_call_id: &str,
    provided_by: ProvidedBy,
    caller: &Party,
    owner: Owner<'_>,
    now: jiff::Timestamp,
) -> Result<Opening> {
    let token = crate::password::random_hex(SESSION_TOKEN_BYTES)?;
    let expires_at = now
        .checked_add(
            jiff::SignedDuration::try_from(SESSION_LIFETIME).map_err(|_| Error::Corrupt {
                what: "translation session",
                reason: "its lifetime is not a duration".to_owned(),
            })?,
        )
        .map_err(|_| Error::Corrupt {
            what: "translation session",
            reason: "its expiry is out of range".to_owned(),
        })?;
    let caller = stored("translation session caller", caller)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let swept = transaction
        .execute(
            "DELETE FROM translation_sessions WHERE expires_at <= $1::text::timestamptz",
            &[&now.to_string()],
        )
        .await?;
    if let Some(reached) = translation_limits::check_and_hold(&transaction, tenant, now).await? {
        // Nothing was written but the sweep, which is harmless to keep.
        transaction.commit().await?;
        return Ok(Opening::LimitReached(reached));
    }
    transaction
        .execute(
            "INSERT INTO translation_sessions
                 (token, tenant_id, sip_call_id, provided_by, caller, expires_at, node_id, instance_id)
             VALUES ($1, $2::text::uuid, $3, $4, $5::text::jsonb, $6::text::timestamptz, $7,
                     $8::text::uuid)",
            &[
                &token,
                &tenant.as_str(),
                &sip_call_id,
                &provided_by.as_str(),
                &caller,
                &expires_at.to_string(),
                &owner.node.as_str(),
                &owner.instance,
            ],
        )
        .await?;
    transaction.commit().await?;
    if swept > 0 {
        tracing::debug!(swept, "expired translation sessions were swept");
    }
    Ok(Opening::Opened(token))
}

/// Record who answered, replacing whoever was recorded before (a transfer changes it).
pub async fn set_callee(database: &Database, token: &str, callee: &Party) -> Result<()> {
    let callee = stored("translation session callee", callee)?;
    let connection = database.get().await?;
    connection
        .execute(
            "UPDATE translation_sessions SET callee = $2::text::jsonb WHERE token = $1",
            &[&token, &callee],
        )
        .await?;
    Ok(())
}

/// Record which party is on which channel, or clear it (`None`) when a split is about to be asked for
/// again so a brief read next waits for the new mapping rather than answering with the old one.
pub async fn set_channels(
    database: &Database,
    token: &str,
    channels: Option<&[Channel]>,
) -> Result<()> {
    let channels = channels
        .map(|channels| stored("translation session channels", &channels))
        .transpose()?;
    let connection = database.get().await?;
    connection
        .execute(
            "UPDATE translation_sessions SET channels = $2::text::jsonb WHERE token = $1",
            &[&token, &channels],
        )
        .await?;
    Ok(())
}

/// The session `token` names, or `None` where it names none: never minted or past its expiry. One answer
/// for both, so a presented token reveals nothing about which exist.
pub async fn session(
    database: &Database,
    token: &str,
    now: jiff::Timestamp,
) -> Result<Option<Session>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT tenant_id::text, sip_call_id, provided_by, caller::text, callee::text,
                    channels::text
             FROM translation_sessions WHERE token = $1 AND expires_at > $2::text::timestamptz",
            &[&token, &now.to_string()],
        )
        .await?
    else {
        return Ok(None);
    };
    let provided_by: String = row.get(2);
    let provided_by = ProvidedBy::parse(&provided_by).ok_or_else(|| Error::Corrupt {
        what: "translation session",
        reason: format!("{provided_by} is not whose translator it was"),
    })?;
    Ok(Some(Session {
        tenant: TenantId::new(row.get::<_, String>(0)),
        provided_by,
        brief: SessionBrief {
            call_id: row.get(1),
            caller: parsed("translation session caller", &row.get::<_, String>(3))?,
            callee: row
                .get::<_, Option<String>>(4)
                .map(|stored| parsed("translation session callee", &stored))
                .transpose()?,
            channels: row
                .get::<_, Option<String>>(5)
                .map(|stored| parsed("translation session channels", &stored))
                .transpose()?,
        },
    }))
}

/// How many sessions `tenant` has open, for the steady-state leak test every store here carries.
pub async fn open_sessions(database: &Database, tenant: &TenantId) -> Result<i64> {
    let connection = database.get().await?;
    Ok(connection
        .query_one(
            "SELECT count(*) FROM translation_sessions WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .get(0))
}

/// Who holds an extension and what they speak, as far as the organisation has recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    /// The user's name.
    pub name: String,
    /// The language they speak, or `None` where they have not said.
    pub language: Option<String>,
}

/// The user who holds extension `number` of `tenant`, or `None` where it is held by nobody (an extension
/// no user was given), which is the ordinary state of a shared phone.
pub async fn holder_of(
    database: &Database,
    tenant: &TenantId,
    number: &str,
) -> Result<Option<Holder>> {
    let connection = database.get().await?;
    Ok(connection
        .query_opt(
            "SELECT users.name, users.spoken_language
             FROM extensions
             JOIN users ON users.tenant_id = extensions.tenant_id AND users.id = extensions.user_id
             WHERE extensions.tenant_id = $1::text::uuid AND extensions.number = $2",
            &[&tenant.as_str(), &number],
        )
        .await?
        .map(|row| Holder {
            name: row.get(0),
            language: row.get(1),
        }))
}
