//! API tokens: how a program works with an organisation's setup without a browser session. A token is
//! shown once, when it is issued; what is kept is its SHA-256, and its last four characters so an
//! administrator can tell tokens apart. A token belongs to one organisation, carries the scopes it was
//! issued with, and expires.

use std::collections::BTreeSet;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::{ApiTokenId, TenantId, clean_name, is_uuid, password, time};

/// What every token starts with, so one pasted where it should not be is easy to recognise.
pub const PREFIX: &str = "spbx_";
/// How long a token lasts unless the administrator says otherwise.
pub const DEFAULT_LIFETIME_DAYS: u32 = 90;
/// The shortest and longest lifetime a token may be given, in days.
pub const LIFETIME_DAYS: std::ops::RangeInclusive<u32> = 1..=365;
/// How many of a token's last characters are kept to tell it apart.
const HINT_CHARS: usize = 4;
/// The random bytes in a token, written as hex after the prefix.
const TOKEN_BYTES: usize = 32;

/// What a token may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Scope {
    /// Read flows, their versions, and what a flow can name.
    #[serde(rename = "flows:read")]
    FlowsRead,
    /// Place a call: ask the PBX to call a number and hand it, once answered, to one of the
    /// organisation's voice bots or extensions. The one scope that costs the organisation money, so no
    /// other scope implies it.
    #[serde(rename = "calls:originate")]
    CallsOriginate,
    /// List the organisation's recordings and download their audio: what a program that takes recordings
    /// off the PBX needs, and nothing else. It reads what callers said, so no other scope implies it.
    #[serde(rename = "recordings:read")]
    RecordingsRead,
    /// Ask for web-call tokens: single-use tokens that let a browser call into one flow or number of the
    /// organisation without registering. It opens the organisation's flows to whoever holds a token the
    /// backend hands out, so no other scope implies it.
    #[serde(rename = "calls:web")]
    CallsWeb,
    /// Switch a live call's translation on and off. It puts both parties' voices in front of the
    /// organisation's translator, so no other scope implies it.
    #[serde(rename = "calls:translate")]
    CallsTranslate,
    /// Pull the organisation's call detail records by cursor. They are the organisation's billing data
    /// (who called whom, when and for how long), so no other scope implies it.
    #[serde(rename = "cdrs:read")]
    CdrsRead,
    /// List the organisation's voice prompts and download their audio. What a prompt holds is what callers
    /// are played, so no other scope implies it.
    #[serde(rename = "prompts:read")]
    PromptsRead,
    /// Upload, replace and delete the organisation's voice prompts: what a flow, a hold prompt or a transfer
    /// plays to a caller. No other scope implies it.
    #[serde(rename = "prompts:write")]
    PromptsWrite,
    /// Read the organisation's transfer settings: where its voice bots may hand a caller on, by name,
    /// description and target. No other scope implies it.
    #[serde(rename = "transfers:read")]
    TransfersRead,
    /// Replace the organisation's transfer settings: the numbers and extensions a voice bot may send a
    /// caller to, and what each presents. It decides where calls can be sent, so no other scope implies it.
    #[serde(rename = "transfers:write")]
    TransfersWrite,
    /// Read how the organisation's queues are doing right now: callers waiting, the longest wait and the agents
    /// free, as counts. It names no caller and no agent. No other scope implies it.
    #[serde(rename = "queues:read")]
    QueuesRead,
    /// Read the organisation's calls that are up right now: who calls, what was dialled, whose phone rings and
    /// who is connected. It names callers, so no other scope implies it, and it ends or changes no call.
    #[serde(rename = "calls:live")]
    CallsLive,
    /// Read which agents are logged in to a queue, and log them in and out. It decides who is offered callers,
    /// so no other scope implies it, and it changes nothing else of a queue.
    #[serde(rename = "queues:agents")]
    QueuesAgents,
    /// Follow the organisation's calls and queues as they happen: who calls, whose phone rings, who answers and
    /// which queue holds a caller. It names callers, so no other scope implies it, and it changes no call.
    #[serde(rename = "calls:events")]
    CallsEvents,
    /// Read what happened to one call, while it is up and after it: who was rung, which queue held the caller,
    /// which bot took them, and how each of those ended. It names callers and colleagues, so no other scope
    /// implies it, and it changes no call.
    #[serde(rename = "calls:history")]
    CallsHistory,
}

impl Scope {
    /// Every scope this release issues. `ordinal` is an exhaustive match, so a scope added to the enum without
    /// a place here fails to compile, and the test beside it fails until the list holds it; the database test
    /// then checks that the latest `api_tokens_scopes_check` admits every one of them, so a migration that
    /// rewrites the constraint with only its own scope fails CI instead of refusing the others' tokens.
    pub const ALL: [Self; 15] = [
        Self::FlowsRead,
        Self::CallsOriginate,
        Self::RecordingsRead,
        Self::CallsWeb,
        Self::CallsTranslate,
        Self::CdrsRead,
        Self::PromptsRead,
        Self::PromptsWrite,
        Self::TransfersRead,
        Self::TransfersWrite,
        Self::QueuesRead,
        Self::CallsLive,
        Self::QueuesAgents,
        Self::CallsEvents,
        Self::CallsHistory,
    ];

    /// The scope's place in [`Self::ALL`].
    #[cfg(test)]
    const fn ordinal(self) -> usize {
        match self {
            Self::FlowsRead => 0,
            Self::CallsOriginate => 1,
            Self::RecordingsRead => 2,
            Self::CallsWeb => 3,
            Self::CallsTranslate => 4,
            Self::CdrsRead => 5,
            Self::PromptsRead => 6,
            Self::PromptsWrite => 7,
            Self::TransfersRead => 8,
            Self::TransfersWrite => 9,
            Self::QueuesRead => 10,
            Self::CallsLive => 11,
            Self::QueuesAgents => 12,
            Self::CallsEvents => 13,
            Self::CallsHistory => 14,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::FlowsRead => "flows:read",
            Self::CallsOriginate => "calls:originate",
            Self::RecordingsRead => "recordings:read",
            Self::CallsWeb => "calls:web",
            Self::CallsTranslate => "calls:translate",
            Self::CdrsRead => "cdrs:read",
            Self::PromptsRead => "prompts:read",
            Self::PromptsWrite => "prompts:write",
            Self::TransfersRead => "transfers:read",
            Self::TransfersWrite => "transfers:write",
            Self::QueuesRead => "queues:read",
            Self::CallsLive => "calls:live",
            Self::QueuesAgents => "queues:agents",
            Self::CallsEvents => "calls:events",
            Self::CallsHistory => "calls:history",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "flows:read" => Some(Self::FlowsRead),
            "calls:originate" => Some(Self::CallsOriginate),
            "recordings:read" => Some(Self::RecordingsRead),
            "calls:web" => Some(Self::CallsWeb),
            "calls:translate" => Some(Self::CallsTranslate),
            "cdrs:read" => Some(Self::CdrsRead),
            "prompts:read" => Some(Self::PromptsRead),
            "prompts:write" => Some(Self::PromptsWrite),
            "transfers:read" => Some(Self::TransfersRead),
            "transfers:write" => Some(Self::TransfersWrite),
            "queues:read" => Some(Self::QueuesRead),
            "calls:live" => Some(Self::CallsLive),
            "queues:agents" => Some(Self::QueuesAgents),
            "calls:events" => Some(Self::CallsEvents),
            "calls:history" => Some(Self::CallsHistory),
            _ => None,
        }
    }
}

/// A token as the list shows it: never the token itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApiToken {
    pub id: ApiTokenId,
    pub name: String,
    /// The token's last characters.
    pub hint: String,
    pub scopes: Vec<Scope>,
    /// The name of whoever issued it, if their account still exists.
    pub created_by: Option<String>,
    pub created_at: jiff::Timestamp,
    pub expires_at: jiff::Timestamp,
    pub last_used_at: Option<jiff::Timestamp>,
}

/// A token to issue.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewToken {
    pub name: String,
    pub scopes: Vec<Scope>,
    /// Days until it expires; [`DEFAULT_LIFETIME_DAYS`] if not given.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
}

/// A token just issued. The token is in this and nowhere else; no `Debug`, so it cannot end up in a
/// log.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct IssuedToken {
    pub token: String,
    #[serde(flatten)]
    pub details: ApiToken,
}

/// A new token and the hash to keep of it.
fn generate() -> Result<(String, Vec<u8>)> {
    generate_prefixed(PREFIX)
}

/// A new token starting with `prefix`, and the hash to keep of it. Shared with the operator's tokens
/// (`crate::operator_tokens`), which differ from an organisation's in their prefix and nothing about how
/// they are made.
pub(crate) fn generate_prefixed(prefix: &str) -> Result<(String, Vec<u8>)> {
    let token = format!("{prefix}{}", password::random_hex(TOKEN_BYTES)?);
    let hash = password::token_hash(&token);
    Ok((token, hash))
}

/// The last characters of a token, kept to tell it apart.
pub(crate) fn hint(token: &str) -> &str {
    token
        .get(token.len().saturating_sub(HINT_CHARS)..)
        .unwrap_or_default()
}

/// The cleaned name, the scopes (each once) and the lifetime in hours, or why the token is refused.
fn checked(new: &NewToken) -> Result<(String, Vec<&'static str>, i32)> {
    let name = clean_name("token", &new.name)?;
    if new.scopes.is_empty() {
        return Err(Error::Invalid(
            "a token needs at least one scope".to_owned(),
        ));
    }
    let hours = lifetime_hours(new.expires_in_days)?;
    let scopes = new
        .scopes
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(Scope::as_str)
        .collect();
    Ok((name, scopes, hours))
}

/// A token's lifetime in hours, from the days it was asked for ([`DEFAULT_LIFETIME_DAYS`] when none), or
/// why it is refused. Shared with the operator's tokens, so both kinds last within the same bounds.
pub(crate) fn lifetime_hours(days: Option<u32>) -> Result<i32> {
    let days = days.unwrap_or(DEFAULT_LIFETIME_DAYS);
    if !LIFETIME_DAYS.contains(&days) {
        return Err(Error::Invalid(format!(
            "a token lasts between {} and {} days",
            LIFETIME_DAYS.start(),
            LIFETIME_DAYS.end()
        )));
    }
    // Hours rather than days: a day in timestamp arithmetic follows the session's time zone, and an
    // expiry should not move by an hour because a daylight saving change falls in between.
    i32::try_from(days.saturating_mul(24))
        .map_err(|_| Error::Invalid("the lifetime is out of range".to_owned()))
}

const COLUMNS: &str = "api_tokens.id::text, api_tokens.name, api_tokens.hint, api_tokens.scopes,
    users.name, api_tokens.created_at, api_tokens.expires_at, api_tokens.last_used_at";

const FROM: &str = "FROM api_tokens LEFT JOIN users ON users.id = api_tokens.created_by";

/// The scopes a token was stored with.
fn stored_scopes(stored: &[String]) -> Result<Vec<Scope>> {
    stored
        .iter()
        .map(|scope| {
            Scope::parse(scope).ok_or_else(|| Error::Corrupt {
                what: "API token",
                reason: format!("{scope} is not a scope this release knows"),
            })
        })
        .collect()
}

fn from_row(row: &tokio_postgres::Row) -> Result<ApiToken> {
    let scopes = stored_scopes(&row.get::<_, Vec<String>>(3))?;
    Ok(ApiToken {
        id: ApiTokenId::new(row.get::<_, String>(0)),
        name: row.get(1),
        hint: row.get(2),
        scopes,
        created_by: row.get(4),
        created_at: time::timestamp(row.get::<_, SystemTime>(5))?,
        expires_at: time::timestamp(row.get::<_, SystemTime>(6))?,
        last_used_at: row
            .get::<_, Option<SystemTime>>(7)
            .map(time::timestamp)
            .transpose()?,
    })
}

async fn fetch(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &ApiTokenId,
) -> Result<ApiToken> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} {FROM}
                 WHERE api_tokens.tenant_id = $1::text::uuid AND api_tokens.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("API token"))?;
    from_row(&row)
}

/// The organisation's tokens, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<ApiToken>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} {FROM} WHERE api_tokens.tenant_id = $1::text::uuid
                 ORDER BY api_tokens.name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// Issue a token for the organisation.
pub async fn issue(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    new: &NewToken,
) -> Result<IssuedToken> {
    let (name, scopes, hours) = checked(new)?;
    let (token, token_hash) = generate()?;
    // A token names the organisation's account that issued it; an operator has none there.
    let created_by = match by {
        Actor::User(user) => Some(user.user_id.as_str()),
        Actor::Operator(_) => None,
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let id: String = transaction
        .query_one(
            "INSERT INTO api_tokens (tenant_id, name, token_hash, hint, scopes, created_by, expires_at)
             VALUES ($1::text::uuid, $2, $3, $4, $5, $6::text::uuid, now() + make_interval(hours => $7))
             RETURNING id::text",
            &[
                &tenant.as_str(),
                &name,
                &token_hash,
                &hint(&token),
                &scopes,
                &created_by,
                &hours,
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a token named \u{201c}{name}\u{201d} already exists")
        }))?
        .get(0);
    let details = fetch(&transaction, tenant, &ApiTokenId::new(id)).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "token.issued",
        &details.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(IssuedToken { token, details })
}

/// Revoke a token: it stops working at once.
pub async fn revoke(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &ApiTokenId,
) -> Result<()> {
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("API token"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM api_tokens WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("API token"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "token.revoked", &name).await?;
    transaction.commit().await?;
    Ok(())
}

/// What a presented token may do, once it is known to be one of the organisation's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenGrant {
    pub id: ApiTokenId,
    pub name: String,
    pub scopes: Vec<Scope>,
}

/// The organisation's token `presented`, if it is one and has not expired, with its use recorded. A
/// revoked token no longer exists, so it is not found either; `None` never says which it was.
pub async fn authenticate(
    database: &Database,
    tenant: &TenantId,
    presented: &str,
) -> Result<Option<TokenGrant>> {
    if !presented.starts_with(PREFIX) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "UPDATE api_tokens SET last_used_at = now()
             WHERE token_hash = $1 AND tenant_id = $2::text::uuid AND expires_at > now()
             RETURNING id::text, name, scopes",
            &[&password::token_hash(presented), &tenant.as_str()],
        )
        .await?;
    row.map(|row| {
        Ok(TokenGrant {
            id: ApiTokenId::new(row.get::<_, String>(0)),
            name: row.get(1),
            scopes: stored_scopes(&row.get::<_, Vec<String>>(2))?,
        })
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(scopes: Vec<Scope>, expires_in_days: Option<u32>) -> NewToken {
        NewToken {
            name: " Flow builder ".to_owned(),
            scopes,
            expires_in_days,
        }
    }

    #[test]
    fn a_token_is_the_prefix_and_random_hex_and_its_whole_text_is_hashed() {
        let (token, hash) = generate().expect("token");
        let (other, _) = generate().expect("token");
        assert_ne!(token, other);
        let random = token.strip_prefix(PREFIX).expect("prefix");
        assert_eq!(random.len(), 2 * TOKEN_BYTES);
        assert!(random.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(hash, password::token_hash(&token));
        assert_eq!(hint(&token).len(), HINT_CHARS);
        assert!(token.ends_with(hint(&token)));
        assert_eq!(hint("abc"), "abc");
    }

    #[test]
    fn a_token_needs_a_name_a_scope_and_a_lifetime_within_bounds() {
        let (name, scopes, hours) =
            checked(&new(vec![Scope::FlowsRead, Scope::FlowsRead], None)).expect("valid");
        assert_eq!(name, "Flow builder");
        assert_eq!(scopes, vec!["flows:read"], "each scope once");
        assert_eq!(hours, 90 * 24);
        assert_eq!(
            checked(&new(vec![Scope::FlowsRead], Some(365)))
                .expect("valid")
                .2,
            365 * 24
        );
        assert!(checked(&new(vec![], None)).is_err());
        assert!(checked(&new(vec![Scope::FlowsRead], Some(0))).is_err());
        assert!(checked(&new(vec![Scope::FlowsRead], Some(366))).is_err());
        let mut unnamed = new(vec![Scope::FlowsRead], None);
        unnamed.name = "  ".to_owned();
        assert!(checked(&unnamed).is_err());
    }

    #[test]
    fn scopes_are_written_as_the_api_names_them_and_unknown_ones_are_refused() {
        assert_eq!(
            serde_json::to_string(&Scope::FlowsRead).expect("json"),
            "\"flows:read\""
        );
        assert_eq!(
            serde_json::from_str::<Scope>("\"flows:read\"").expect("scope"),
            Scope::FlowsRead
        );
        assert!(serde_json::from_str::<Scope>("\"flows:write\"").is_err());
        assert_eq!(
            Scope::parse(Scope::FlowsRead.as_str()),
            Some(Scope::FlowsRead)
        );
        assert_eq!(Scope::parse("flows:write"), None);
        assert_eq!(
            serde_json::from_str::<Scope>("\"calls:originate\"").expect("scope"),
            Scope::CallsOriginate
        );
        assert_eq!(
            Scope::parse(Scope::CallsOriginate.as_str()),
            Some(Scope::CallsOriginate)
        );
        // Every scope's database name and its API name are one string, and it reads back as itself.
        for scope in [
            Scope::FlowsRead,
            Scope::CallsOriginate,
            Scope::RecordingsRead,
            Scope::CallsWeb,
            Scope::CallsTranslate,
            Scope::CdrsRead,
            Scope::PromptsRead,
            Scope::PromptsWrite,
            Scope::TransfersRead,
            Scope::TransfersWrite,
            Scope::QueuesRead,
            Scope::CallsLive,
            Scope::QueuesAgents,
            Scope::CallsEvents,
            Scope::CallsHistory,
        ] {
            assert_eq!(
                serde_json::to_string(&scope).expect("json"),
                format!("\"{}\"", scope.as_str())
            );
            assert_eq!(Scope::parse(scope.as_str()), Some(scope));
        }
        assert_eq!(Scope::RecordingsRead.as_str(), "recordings:read");
    }

    #[test]
    fn the_list_of_every_scope_holds_each_scope_once_in_its_place() {
        for (place, scope) in Scope::ALL.iter().enumerate() {
            assert_eq!(scope.ordinal(), place, "{scope:?}");
        }
        // `ordinal` is exhaustive, so its largest value is the last scope: the list is exactly that long.
        let last = Scope::ALL.iter().map(|scope| scope.ordinal()).max();
        assert_eq!(last, Some(Scope::ALL.len() - 1));
    }

    #[test]
    fn every_scope_this_release_issues_is_one_the_database_allows() {
        // The column's CHECK lists them; a scope added here and not there is a token that fails to be
        // issued, with a constraint violation in place of the reason.
        let allowed = include_str!("../migrations/0173_calls_history_scope.sql");
        for scope in [
            Scope::FlowsRead,
            Scope::CallsOriginate,
            Scope::RecordingsRead,
            Scope::CallsWeb,
            Scope::CallsTranslate,
            Scope::CdrsRead,
            Scope::PromptsRead,
            Scope::PromptsWrite,
            Scope::TransfersRead,
            Scope::TransfersWrite,
            Scope::QueuesRead,
            Scope::CallsLive,
            Scope::QueuesAgents,
            Scope::CallsEvents,
            Scope::CallsHistory,
        ] {
            assert!(
                allowed.contains(&format!("'{}'", scope.as_str())),
                "the api_tokens scopes check does not allow {scope:?}"
            );
        }
    }
}
