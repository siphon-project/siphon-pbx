//! The audit log: every change to how the system or an organisation is set up, who made it and when.
//! A change writes its entry in the same transaction that makes the change, so a refused change leaves
//! no entry and every entry describes a change that happened.

use std::time::SystemTime;

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::{SessionOperator, ViaToken};
use crate::sessions::SessionUser;
use crate::{TenantId, time};

/// Who made a change: a signed-in user of an organisation, or an operator.
#[derive(Debug, Clone, Copy)]
pub enum Actor<'a> {
    User(&'a SessionUser),
    Operator(&'a SessionOperator),
}

/// Which kind of account made a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    User,
    Operator,
}

impl ActorKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Operator => "operator",
        }
    }
}

impl Actor<'_> {
    fn kind(self) -> ActorKind {
        match self {
            Self::User(_) => ActorKind::User,
            Self::Operator(_) => ActorKind::Operator,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::User(user) => &user.name,
            Self::Operator(operator) => &operator.name,
        }
    }

    /// Refuse an operator's change to a `what` that holds a sealed secret, whatever the change is.
    ///
    /// A record holding a secret decides where that secret goes: a trunk's host, port and transport are
    /// where its password is sent, a provider's base URL and kind are where its key is sent. Carving out only
    /// the secret itself, as setting or clearing one is, would leave an operator acting as the organisation
    /// free to keep the secret and move it to a host of their choosing, so the next registration or
    /// generation hands it over. The whole record is closed rather than a list of the fields that move it,
    /// so no field added later can reopen the path by being left off such a list.
    ///
    /// It is decided here, against the row the write has already locked, rather than in the API before the
    /// write, so an administrator storing a secret while an operator's change is in flight cannot slip it
    /// through between a check and the write. A record with no secret stays an operator's to change.
    pub(crate) fn may_change_what_holds_a_secret(
        self,
        what: &'static str,
        holds_one: bool,
    ) -> Result<()> {
        match (self, holds_one) {
            (Self::Operator(_), true) => Err(Error::HoldsASecret(what)),
            (Self::User(_) | Self::Operator(_), _) => Ok(()),
        }
    }

    /// Refuse an operator's change to what a voice bot of the organisation is told about its calls.
    ///
    /// `changes` is whether the write would leave the bot's `context` different from what it is (from
    /// [`crate::call_context::BotContext::None`] for a bot being created). Widening it hands a third party
    /// the numbers of the organisation's callers, and narrowing it takes away something the organisation's
    /// own bot was built to rely on; either is the organisation's decision about its callers' data, made by
    /// its own administrator. An operator may still change everything else about a bot it may change at all,
    /// and may write a bot whose `context` it leaves as it found it.
    ///
    /// Decided in the core write against the row it has locked, for the reason
    /// [`Self::may_change_what_holds_a_secret`] is.
    pub(crate) fn may_change_a_disclosure(self, changes: bool) -> Result<()> {
        match (self, changes) {
            (Self::Operator(_), true) => Err(Error::DisclosureInAView),
            (Self::User(_) | Self::Operator(_), _) => Ok(()),
        }
    }
}

impl<'a> Actor<'a> {
    /// The account's id: a user's or an operator's.
    pub(crate) fn id(self) -> &'a str {
        match self {
            Self::User(user) => user.user_id.as_str(),
            Self::Operator(operator) => operator.operator_id.as_str(),
        }
    }

    /// The account's e-mail address.
    pub(crate) fn email(self) -> &'a str {
        match self {
            Self::User(user) => &user.email,
            Self::Operator(operator) => &operator.email,
        }
    }

    /// The organisation the account's changes are recorded for: a user's own, none for an operator.
    pub(crate) fn organisation(self) -> Option<&'a TenantId> {
        match self {
            Self::User(user) => Some(&user.tenant_id),
            Self::Operator(_) => None,
        }
    }

    /// The operator token the change is being made with, if it is: an operator's request authenticated by
    /// one of their tokens rather than by their session.
    fn token(self) -> Option<&'a ViaToken> {
        match self {
            Self::User(_) => None,
            Self::Operator(operator) => operator.via_token.as_ref(),
        }
    }
}

/// One change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// Entries are numbered in the order they were written; a page of older ones starts before an id.
    pub id: i64,
    pub at: jiff::Timestamp,
    /// The organisation the change belongs to, and its name now; none for a change to the system.
    pub organisation_id: Option<TenantId>,
    pub organisation: Option<String>,
    pub actor_kind: ActorKind,
    /// The name of whoever made the change, as it was then.
    pub actor: String,
    /// The name of the API token the change was made with, as it was then — an operator's, or an
    /// organisation's placing a call; none for a change made in a session. The actor is still the account the
    /// token acts as.
    pub token: Option<String>,
    /// What happened, such as `hostname.added`.
    pub action: String,
    /// What it happened to, such as the hostname.
    pub subject: String,
}

/// Whose changes a read sees.
#[derive(Debug, Clone, Copy)]
pub enum AuditScope<'a> {
    /// One organisation's.
    Tenant(&'a TenantId),
    /// Every change, the system's own included: the operator's view.
    Everything,
}

/// Record a change, in the transaction that makes it.
pub(crate) async fn record(
    client: &impl GenericClient,
    tenant: Option<&TenantId>,
    actor: Actor<'_>,
    action: &str,
    subject: &str,
) -> Result<()> {
    let tenant = tenant.map(TenantId::as_str);
    let kind = actor.kind().as_str();
    let (id, name) = (actor.id(), actor.name());
    // A change made in a session names no token and writes exactly the row it always wrote, so nothing but
    // a token's own change depends on the columns migration 0059 added.
    match actor.token() {
        None => {
            client
                .execute(
                    "INSERT INTO audit_log (tenant_id, actor_kind, actor_id, actor_name, action, subject)
                     VALUES ($1::text::uuid, $2, $3::text::uuid, $4, $5, $6)",
                    &[&tenant, &kind, &id, &name, &action, &subject],
                )
                .await?;
        }
        Some(token) => {
            client
                .execute(
                    "INSERT INTO audit_log
                         (tenant_id, actor_kind, actor_id, actor_name, action, subject, token_id, token_name)
                     VALUES ($1::text::uuid, $2, $3::text::uuid, $4, $5, $6, $7::text::uuid, $8)",
                    &[
                        &tenant,
                        &kind,
                        &id,
                        &name,
                        &action,
                        &subject,
                        &token.id.as_str(),
                        &token.name.as_str(),
                    ],
                )
                .await?;
        }
    }
    Ok(())
}

/// Record a change an operator made to the running stack rather than to an organisation's configuration.
///
/// `tenant` is `None`, which is what makes it the machine's own entry: dropping a registration, lifting a
/// blocked source or ending a live call reaches siphon-sip, which holds one registrar, one call store and
/// one ban store for every organisation. There is no organisation to file it under, and filing it under a
/// guess would put one organisation's audit log in front of an act that touched all of them.
///
/// It is a separate entry point because the recorder above is crate-private on purpose: an entry belongs in
/// the transaction that makes the change, and these changes are made by another process over HTTP, so there
/// is no transaction to join. The consequence is stated rather than hidden — siphon-sip has already acted
/// by the time this is written, so a failure to write leaves the change made and unrecorded, which is why
/// the caller logs it loudly rather than failing the request the operator already saw succeed.
pub async fn record_stack_change(
    database: &Database,
    operator: &SessionOperator,
    action: &str,
    subject: &str,
) -> Result<()> {
    let connection = database.get().await?;
    record(
        &*connection,
        None,
        Actor::Operator(operator),
        action,
        subject,
    )
    .await
}

/// Record something an organisation's API token did: in the token columns an operator token's change is
/// recorded in, under the organisation's account that issued the token.
///
/// **One way of recording a token**, the operator's: the entry's actor is an account and its kind one the
/// log has always known, and the token rides beside it in `token_id` / `token_name`. A third kind of actor
/// would be read by an older release as a corrupt entry, and its whole audit page would fail on one row.
///
/// The actor is the user who issued the token, as an operator token's actor is the operator who issued it.
/// A token no account of the organisation issued now — an operator issued it while acting as the
/// organisation, or its issuer has since been removed — is recorded with the token itself as the actor, by
/// its own id and name, so the entry still names who asked.
pub async fn record_token_action(
    database: &Database,
    tenant: &TenantId,
    token: &crate::api_tokens::TokenGrant,
    action: &str,
    subject: &str,
) -> Result<()> {
    let connection = database.get().await?;
    let written = connection
        .execute(
            "INSERT INTO audit_log
                 (tenant_id, actor_kind, actor_id, actor_name, action, subject, token_id, token_name)
             SELECT api_tokens.tenant_id, $3, coalesce(users.id, api_tokens.id),
                    coalesce(users.name, api_tokens.name), $4, $5, api_tokens.id, api_tokens.name
             FROM api_tokens
             LEFT JOIN users ON users.tenant_id = api_tokens.tenant_id AND users.id = api_tokens.created_by
             WHERE api_tokens.tenant_id = $1::text::uuid AND api_tokens.id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &token.id.as_str(),
                &ActorKind::User.as_str(),
                &action,
                &subject,
            ],
        )
        .await?;
    if written == 0 {
        return Err(Error::NotFound("API token"));
    }
    Ok(())
}

/// The changes a scope may see, newest first; with `before`, only those written before that entry.
pub async fn list(
    database: &Database,
    scope: AuditScope<'_>,
    before: Option<i64>,
    limit: i64,
) -> Result<Vec<Entry>> {
    let tenant = match scope {
        AuditScope::Tenant(tenant) => Some(tenant.as_str()),
        AuditScope::Everything => None,
    };
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT audit_log.id, audit_log.at, audit_log.tenant_id::text, tenants.name,
                    audit_log.actor_kind, audit_log.actor_name, audit_log.action, audit_log.subject,
                    audit_log.token_name
             FROM audit_log LEFT JOIN tenants ON tenants.id = audit_log.tenant_id
             WHERE ($1::text IS NULL OR audit_log.tenant_id = $1::text::uuid)
               AND ($2::bigint IS NULL OR audit_log.id < $2)
             ORDER BY audit_log.id DESC
             LIMIT $3",
            &[&tenant, &before, &limit],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let actor_kind = match row.get::<_, &str>(4) {
                "user" => ActorKind::User,
                "operator" => ActorKind::Operator,
                other => {
                    return Err(Error::Corrupt {
                        what: "audit entry",
                        reason: format!("{other} is not a kind of account"),
                    });
                }
            };
            Ok(Entry {
                id: row.get(0),
                at: time::timestamp(row.get::<_, SystemTime>(1))?,
                organisation_id: row.get::<_, Option<String>>(2).map(TenantId::new),
                organisation: row.get(3),
                actor_kind,
                actor: row.get(5),
                token: row.get(8),
                action: row.get(6),
                subject: row.get(7),
            })
        })
        .collect()
}
