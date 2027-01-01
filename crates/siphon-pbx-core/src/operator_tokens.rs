//! Operator tokens: how a program works with the operator address without a browser session, such as a
//! provisioning system that creates organisations. A token acts as the operator who issued it, within the
//! scopes it was issued with, and expires.
//!
//! Made exactly as an organisation's API tokens are ([`crate::api_tokens`]): shown once, when it is issued;
//! what is kept is its SHA-256 and its last four characters, so tokens can be told apart. It starts with
//! [`PREFIX`] rather than an organisation token's prefix, so one pasted in the wrong place is recognisable,
//! and it is never an organisation token: the two are looked up in different tables, by different routes.
//!
//! Unlike an organisation's token, a revoked one is kept, marked, rather than deleted. A use of it after
//! revocation is then recorded in the audit log as that token's, naming the operator it belonged to, rather
//! than as an anonymous unknown one, which is what an operator looking into a leaked token needs to see.
//!
//! Every change a token makes is recorded against the operator it acts as **and** the token
//! ([`crate::operators::ViaToken`]); every refusal of a token that exists is recorded too
//! ([`record_refusal`]). A read changes nothing and is not an audit entry; it is stamped on the token as
//! its last use.

use std::collections::BTreeSet;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::api_tokens::{generate_prefixed, hint, lifetime_hours};
use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::operators::{SessionOperator, ViaToken};
use crate::{OperatorId, OperatorTokenId, clean_name, is_uuid, password, time};

/// What every operator token starts with.
pub const PREFIX: &str = "spbx_op_";

/// What an operator token may do. Each is a set of routes at the operator address; which route needs which
/// is decided in one table in the API, which a test walks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// Read the organisations: the list, one organisation, its IMS lines.
    #[serde(rename = "organisations:read")]
    OrganisationsRead,
    /// Create organisations and change how the operator has set them up: name, time zone, hostnames, SIP
    /// domain, external reference, IMS domain, P-CSCF and lines, and the invite for the first administrator.
    #[serde(rename = "organisations:write")]
    OrganisationsWrite,
    /// Set, read and remove the voice bot and the translator the deployment provides for every organisation.
    #[serde(rename = "voice-bot:write")]
    VoiceBotWrite,
    /// Read, set and remove an organisation's OWN voice bots, by name: their address, their secret (write-only)
    /// and the settings that decide what a bot is told and how its audio is treated. A secret-bearing scope:
    /// it sets the secret and the address the audio goes to, so there is no separate secrets scope beside it.
    /// It reaches neither the bot the deployment provides ([`Self::VoiceBotWrite`]) nor any flow.
    #[serde(rename = "organisations:bots")]
    OrganisationsBots,
    /// Read an organisation's trunks: the list and one trunk, never a password.
    #[serde(rename = "trunks:read")]
    TrunksRead,
    /// Create, change and delete an organisation's trunks, as long as no password is set and no trunk
    /// holding one is moved: that is [`Self::TrunksSecrets`].
    #[serde(rename = "trunks:write")]
    TrunksWrite,
    /// Set, replace or clear a trunk's password, and move a trunk that holds one to another host, port or
    /// transport, which would send the stored password there. Only ever checked beside
    /// [`Self::TrunksWrite`]; it grants no route of its own.
    #[serde(rename = "trunks:secrets")]
    TrunksSecrets,
    /// Read an organisation's extensions: the list and one extension. Never a credential.
    #[serde(rename = "extensions:read")]
    ExtensionsRead,
    /// Create, rename, change the settings of and delete an organisation's extensions, and give one its
    /// mailbox. It reaches no credential: a token with only this scope cannot issue, rotate, revoke or read
    /// one, which is [`Self::ExtensionsCredentials`].
    #[serde(rename = "extensions:write")]
    ExtensionsWrite,
    /// Issue, rotate and revoke the SIP credential an extension's phone registers with. The password is in
    /// the answer to the issue and nowhere else. A secret scope, and the one that opens its own routes.
    #[serde(rename = "extensions:credentials")]
    ExtensionsCredentials,
    /// Read an organisation's numbers: every number, block of numbers and catch-all its live flows claim, and
    /// the flow each leads to.
    #[serde(rename = "numbers:read")]
    NumbersRead,
    /// Attach a number or a block of numbers to one of an organisation's flows, and detach it, as a new
    /// published version of that flow. It reads no flow's blocks and edits nothing else of one.
    #[serde(rename = "numbers:write")]
    NumbersWrite,
    /// Apply the default flow to an organisation: the flow that hands every call to the deployment's voice
    /// bot. It writes no other flow.
    #[serde(rename = "flows:write")]
    FlowsWrite,
    /// Ask for web-call tokens for an organisation, and read back what became of one: what lets a browser
    /// call into one of the organisation's flows or numbers without registering.
    #[serde(rename = "calls:web")]
    CallsWeb,
    /// Place a call for an organisation and read back what became of it: the operator's
    /// `POST /operator/organisations/{id}/calls`, as an organisation's `calls:originate` is for its own
    /// backend. Each call is paid for by the organisation, so no other scope implies it.
    #[serde(rename = "calls:originate")]
    CallsOriginate,
    /// Pull every organisation's call detail records by cursor, or one organisation's. They are billing data of
    /// every organisation at once, so no other scope implies it.
    #[serde(rename = "cdrs:read")]
    CdrsRead,
    /// List an organisation's voice prompts and download their audio. What a prompt holds is what callers
    /// are played, so no other scope implies it.
    #[serde(rename = "prompts:read")]
    PromptsRead,
    /// Upload, replace and delete an organisation's voice prompts: what a flow, a hold prompt or a transfer
    /// plays to a caller. No other scope implies it.
    #[serde(rename = "prompts:write")]
    PromptsWrite,
    /// Read how an organisation's queues are doing right now: callers waiting, the longest wait and the agents
    /// free, as counts. No other scope implies it.
    #[serde(rename = "queues:read")]
    QueuesRead,
    /// Read which agents are logged in to an organisation's queues, and log them in and out. It changes nothing
    /// else of a queue, and no other scope implies it.
    #[serde(rename = "queues:agents")]
    QueuesAgents,
    /// Read what happened to one call of an organisation, while it is up and after it: who was rung, which
    /// queue held the caller, which bot took them, and how each ended. It names callers and colleagues, so no
    /// other scope implies it, and it changes no call.
    #[serde(rename = "calls:history")]
    CallsHistory,
}

impl Scope {
    /// Every scope, in the order a list shows them.
    pub const ALL: [Self; 21] = [
        Self::OrganisationsRead,
        Self::OrganisationsWrite,
        Self::VoiceBotWrite,
        Self::OrganisationsBots,
        Self::TrunksRead,
        Self::TrunksWrite,
        Self::TrunksSecrets,
        Self::ExtensionsRead,
        Self::ExtensionsWrite,
        Self::ExtensionsCredentials,
        Self::NumbersRead,
        Self::NumbersWrite,
        Self::FlowsWrite,
        Self::CallsWeb,
        Self::CallsOriginate,
        Self::CdrsRead,
        Self::PromptsRead,
        Self::PromptsWrite,
        Self::QueuesRead,
        Self::QueuesAgents,
        Self::CallsHistory,
    ];

    /// The scope as the API and the database name it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OrganisationsRead => "organisations:read",
            Self::OrganisationsWrite => "organisations:write",
            Self::VoiceBotWrite => "voice-bot:write",
            Self::OrganisationsBots => "organisations:bots",
            Self::TrunksRead => "trunks:read",
            Self::TrunksWrite => "trunks:write",
            Self::TrunksSecrets => "trunks:secrets",
            Self::ExtensionsRead => "extensions:read",
            Self::ExtensionsWrite => "extensions:write",
            Self::ExtensionsCredentials => "extensions:credentials",
            Self::NumbersRead => "numbers:read",
            Self::NumbersWrite => "numbers:write",
            Self::FlowsWrite => "flows:write",
            Self::CallsWeb => "calls:web",
            Self::CallsOriginate => "calls:originate",
            Self::CdrsRead => "cdrs:read",
            Self::PromptsRead => "prompts:read",
            Self::PromptsWrite => "prompts:write",
            Self::QueuesRead => "queues:read",
            Self::QueuesAgents => "queues:agents",
            Self::CallsHistory => "calls:history",
        }
    }

    /// The scope named `text`, if this release knows it.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.as_str() == text)
    }
}

/// A token as the list shows it: never the token itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperatorToken {
    pub id: OperatorTokenId,
    pub name: String,
    /// The token's last characters.
    pub hint: String,
    pub scopes: Vec<Scope>,
    /// The operator who issued it, whom it acts as.
    pub operator_id: OperatorId,
    pub created_by: String,
    pub created_at: jiff::Timestamp,
    pub expires_at: jiff::Timestamp,
    pub last_used_at: Option<jiff::Timestamp>,
    /// When it was revoked; it has not worked since.
    pub revoked_at: Option<jiff::Timestamp>,
}

/// A token to issue.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewOperatorToken {
    pub name: String,
    pub scopes: Vec<Scope>,
    /// Days until it expires; [`crate::api_tokens::DEFAULT_LIFETIME_DAYS`] if not given, and within
    /// [`crate::api_tokens::LIFETIME_DAYS`], as an organisation's token.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
}

/// A token just issued. The token is in this and nowhere else; no `Debug`, so it cannot end up in a log.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct IssuedOperatorToken {
    pub token: String,
    #[serde(flatten)]
    pub details: OperatorToken,
}

/// The cleaned name, the scopes (each once) and the lifetime in hours, or why the token is refused.
fn checked(new: &NewOperatorToken) -> Result<(String, Vec<&'static str>, i32)> {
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

const COLUMNS: &str = "operator_tokens.id::text, operator_tokens.name, operator_tokens.hint,
    operator_tokens.scopes, operators.id::text, operators.name, operator_tokens.created_at,
    operator_tokens.expires_at, operator_tokens.last_used_at, operator_tokens.revoked_at";

const FROM: &str =
    "FROM operator_tokens JOIN operators ON operators.id = operator_tokens.operator_id";

/// The scopes a token was stored with.
fn stored_scopes(stored: &[String]) -> Result<Vec<Scope>> {
    stored
        .iter()
        .map(|scope| {
            Scope::parse(scope).ok_or_else(|| Error::Corrupt {
                what: "operator token",
                reason: format!("{scope} is not a scope this release knows"),
            })
        })
        .collect()
}

fn optional_timestamp(value: Option<SystemTime>) -> Result<Option<jiff::Timestamp>> {
    value.map(time::timestamp).transpose()
}

fn from_row(row: &tokio_postgres::Row) -> Result<OperatorToken> {
    Ok(OperatorToken {
        id: OperatorTokenId::new(row.get::<_, String>(0)),
        name: row.get(1),
        hint: row.get(2),
        scopes: stored_scopes(&row.get::<_, Vec<String>>(3))?,
        operator_id: OperatorId::new(row.get::<_, String>(4)),
        created_by: row.get(5),
        created_at: time::timestamp(row.get::<_, SystemTime>(6))?,
        expires_at: time::timestamp(row.get::<_, SystemTime>(7))?,
        last_used_at: optional_timestamp(row.get(8))?,
        revoked_at: optional_timestamp(row.get(9))?,
    })
}

/// Every operator's tokens: the ones that still might work first, by name, then the revoked ones, newest
/// revocation first. All operators are equal, so each sees and may revoke every one.
pub async fn list(database: &Database) -> Result<Vec<OperatorToken>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} {FROM}
                 ORDER BY operator_tokens.revoked_at IS NOT NULL, operator_tokens.revoked_at DESC,
                          operator_tokens.name, operator_tokens.created_at"
            ),
            &[],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

async fn fetch(client: &impl GenericClient, id: &OperatorTokenId) -> Result<OperatorToken> {
    let row = client
        .query_opt(
            &format!("SELECT {COLUMNS} {FROM} WHERE operator_tokens.id = $1::text::uuid"),
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("operator token"))?;
    from_row(&row)
}

/// Refuse a change about tokens made **with** a token. The routes that issue and revoke them take a session
/// only, which is the enforcement; this is the core write saying the same, so no route added later can hand
/// a token the power to mint another that outlives it.
fn in_a_session(by: &SessionOperator) -> Result<()> {
    match by.via_token {
        None => Ok(()),
        Some(_) => Err(Error::Invalid(
            "an operator token cannot issue or revoke operator tokens; sign in at the operator console"
                .to_owned(),
        )),
    }
}

/// Issue a token acting as `by`.
pub async fn issue(
    database: &Database,
    by: &SessionOperator,
    new: &NewOperatorToken,
) -> Result<IssuedOperatorToken> {
    in_a_session(by)?;
    let (name, scopes, hours) = checked(new)?;
    let (token, token_hash) = generate_prefixed(PREFIX)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let id: String = transaction
        .query_one(
            "INSERT INTO operator_tokens (operator_id, name, token_hash, hint, scopes, expires_at)
             VALUES ($1::text::uuid, $2, $3, $4, $5, now() + make_interval(hours => $6))
             RETURNING id::text",
            &[
                &by.operator_id.as_str(),
                &name,
                &token_hash,
                &hint(&token),
                &scopes,
                &hours,
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("an operator token named \u{201c}{name}\u{201d} already works")
        }))?
        .get(0);
    let details = fetch(&transaction, &OperatorTokenId::new(id)).await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "operator_token.issued",
        &details.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(IssuedOperatorToken { token, details })
}

/// Revoke a token: it stops working at once, and stays listed as revoked.
pub async fn revoke(database: &Database, by: &SessionOperator, id: &OperatorTokenId) -> Result<()> {
    in_a_session(by)?;
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("operator token"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let name: String = transaction
        .query_opt(
            "UPDATE operator_tokens SET revoked_at = now()
             WHERE id = $1::text::uuid AND revoked_at IS NULL
             RETURNING name",
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("operator token"))?
        .get(0);
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "operator_token.revoked",
        &name,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// A token that works: the operator it acts as, with the token named on it, and what it may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub operator: SessionOperator,
    pub scopes: Vec<Scope>,
}

impl Grant {
    /// Whether the token was issued with `scope`.
    pub fn allows(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }
}

/// What a presented token turned out to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Presented {
    /// One that works, its use stamped on it.
    Valid(Grant),
    /// One that was revoked: the operator it acted as, with the token named on it, for the audit log.
    Revoked(SessionOperator),
    /// One past its expiry, likewise.
    Expired(SessionOperator),
    /// Nothing this deployment issued.
    Unknown,
}

/// What `presented` is. A token that works has its use recorded on it as its last use.
pub async fn authenticate(database: &Database, presented: &str) -> Result<Presented> {
    if !presented.starts_with(PREFIX) {
        return Ok(Presented::Unknown);
    }
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT operator_tokens.id::text, operator_tokens.name, operator_tokens.scopes,
                    operator_tokens.revoked_at IS NOT NULL, operator_tokens.expires_at <= now(),
                    operators.id::text, operators.name, operators.email
             FROM operator_tokens JOIN operators ON operators.id = operator_tokens.operator_id
             WHERE operator_tokens.token_hash = $1",
            &[&password::token_hash(presented)],
        )
        .await?
    else {
        return Ok(Presented::Unknown);
    };
    let id = OperatorTokenId::new(row.get::<_, String>(0));
    let operator = SessionOperator {
        operator_id: OperatorId::new(row.get::<_, String>(5)),
        name: row.get(6),
        email: row.get(7),
        via_token: Some(ViaToken {
            id: id.clone(),
            name: row.get(1),
            scopes: Vec::new(),
        }),
    };
    if row.get::<_, bool>(3) {
        return Ok(Presented::Revoked(operator));
    }
    if row.get::<_, bool>(4) {
        return Ok(Presented::Expired(operator));
    }
    let scopes = stored_scopes(&row.get::<_, Vec<String>>(2))?;
    let mut operator = operator;
    if let Some(token) = operator.via_token.as_mut() {
        token.scopes.clone_from(&scopes);
    }
    // The use is stamped only if the token still works at this instant, so a revocation landing between
    // the read above and this write is not undone by it and the use is answered as revoked.
    let stamped = connection
        .execute(
            "UPDATE operator_tokens SET last_used_at = now()
             WHERE id = $1::text::uuid AND revoked_at IS NULL AND expires_at > now()",
            &[&id.as_str()],
        )
        .await?;
    if stamped == 0 {
        return Ok(Presented::Revoked(operator));
    }
    Ok(Presented::Valid(Grant { operator, scopes }))
}

/// Record that a token which exists was refused: revoked, expired, without the scope a route needs, or on a
/// route no token may use. In the deployment's own log, against the operator the token acts as and the
/// token, so a leaked or misused token shows there. `subject` says what was asked and why it was refused.
pub async fn record_refusal(
    database: &Database,
    operator: &SessionOperator,
    subject: &str,
) -> Result<()> {
    let connection = database.get().await?;
    audit::record(
        &*connection,
        None,
        Actor::Operator(operator),
        "operator_token.refused",
        subject,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new(scopes: Vec<Scope>, expires_in_days: Option<u32>) -> NewOperatorToken {
        NewOperatorToken {
            name: " Provisioning ".to_owned(),
            scopes,
            expires_in_days,
        }
    }

    #[test]
    fn an_operator_token_is_its_own_prefix_and_never_an_organisation_tokens() {
        let (token, hash) = generate_prefixed(PREFIX).expect("token");
        assert!(token.starts_with("spbx_op_"), "{token}");
        assert_eq!(hash, password::token_hash(&token));
        // An organisation's token starts with `spbx_` too, so the operator's prefix is the longer one and is
        // what tells them apart; an organisation token never starts with it.
        let (organisation, _) = generate_prefixed(crate::api_tokens::PREFIX).expect("token");
        assert!(!organisation.starts_with(PREFIX), "{organisation}");
    }

    #[test]
    fn an_operator_token_needs_a_name_a_scope_and_a_lifetime_within_bounds() {
        let (name, scopes, hours) = checked(&new(
            vec![
                Scope::VoiceBotWrite,
                Scope::OrganisationsWrite,
                Scope::VoiceBotWrite,
            ],
            None,
        ))
        .expect("valid");
        assert_eq!(name, "Provisioning");
        assert_eq!(
            scopes,
            vec!["organisations:write", "voice-bot:write"],
            "each scope once"
        );
        assert_eq!(hours, 90 * 24);
        assert!(checked(&new(vec![], None)).is_err());
        assert!(checked(&new(vec![Scope::OrganisationsRead], Some(0))).is_err());
        assert!(checked(&new(vec![Scope::OrganisationsRead], Some(366))).is_err());
    }

    #[test]
    fn every_scope_this_release_issues_is_one_the_database_allows() {
        // The column's CHECK lists them; a scope added here and not there is a token that fails to be issued,
        // with a constraint violation in place of the reason.
        let allowed = include_str!("../migrations/0173_calls_history_scope.sql");
        for scope in Scope::ALL {
            assert!(
                allowed.contains(&format!("'{}'", scope.as_str())),
                "the operator_tokens scopes check does not allow {scope:?}"
            );
        }
    }

    #[test]
    fn scopes_are_written_as_the_api_names_them_and_unknown_ones_are_refused() {
        for scope in Scope::ALL {
            let json = serde_json::to_string(&scope).expect("json");
            assert_eq!(json, format!("\"{}\"", scope.as_str()));
            assert_eq!(serde_json::from_str::<Scope>(&json).expect("scope"), scope);
            assert_eq!(Scope::parse(scope.as_str()), Some(scope));
        }
        // An operator token reads no flow's blocks, so `flows:read` names nothing; and an organisation
        // token's scope is not an operator's.
        for refused in [
            "flows:read",
            "flows:publish",
            "numbers:*",
            "numbers:delete",
            "extensions:*",
            "extensions:secrets",
            "trunks:*",
            "trunks:delete",
            "organisations:*",
            "",
        ] {
            assert_eq!(Scope::parse(refused), None, "{refused}");
            assert!(serde_json::from_str::<Scope>(&format!("\"{refused}\"")).is_err());
        }
    }

    #[test]
    fn a_change_about_tokens_is_refused_when_it_is_made_with_a_token() {
        let mut operator = SessionOperator {
            operator_id: OperatorId::new("00000000-0000-4000-8000-000000000001"),
            name: "Robin Hale".to_owned(),
            email: "operator@example.com".to_owned(),
            via_token: None,
        };
        assert!(in_a_session(&operator).is_ok());
        operator.via_token = Some(ViaToken {
            id: OperatorTokenId::new("00000000-0000-4000-8000-000000000002"),
            name: "Provisioning".to_owned(),
            scopes: vec![Scope::OrganisationsWrite],
        });
        assert!(matches!(in_a_session(&operator), Err(Error::Invalid(_))));
    }
}
