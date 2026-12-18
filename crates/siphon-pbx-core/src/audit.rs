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
use crate::{TenantId, VoiceBotId, time};

/// Who made a change: a signed-in user of an organisation, or an operator.
#[derive(Debug, Clone, Copy)]
pub enum Actor<'a> {
    User(&'a SessionUser),
    Operator(&'a SessionOperator),
}

/// Which kind of account made a change, or a voice bot acting on a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    User,
    Operator,
    /// A voice bot, the organisation's own or the deployment's, asking for a call to be transferred. Not an
    /// account: it changes no configuration, so it is never an [`Actor`] and has no say in what an account
    /// may change. Written only by [`record_voice_bot_transfer`], and readable only from migration 83 on.
    VoiceBot,
}

impl ActorKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Operator => "operator",
            Self::VoiceBot => "voice_bot",
        }
    }

    fn parse(kind: &str) -> Option<Self> {
        [Self::User, Self::Operator, Self::VoiceBot]
            .into_iter()
            .find(|known| known.as_str() == kind)
    }
}

/// Whether whoever makes a change may set, replace or clear a stored secret, or move a record that holds
/// one. **Decided by the API layer from how the request was authenticated and handed to the core write**,
/// never inferred from the kind of [`Actor`]: an operator is one actor kind and three different authorities.
///
/// A secret decides where it goes, so the record that holds it is the one thing about it that has to be
/// guarded: a trunk's host, port and transport are where its password is sent next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretAuthority {
    /// May do all of it: the organisation's own users, and an operator token that holds the scope for the
    /// secret in question (`trunks:secrets` for a trunk).
    Granted,
    /// An operator acting as the organisation from the console. May change nothing about a record that holds
    /// a secret, and set none ([`Error::HoldsASecret`]): a secret would still work after the session ends.
    ClosedInAView,
    /// An operator token without the scope for the secret. May change a record that holds one so long as the
    /// change neither sets, replaces or clears the secret nor moves the record to where the secret would go
    /// ([`Error::NeedsSecretScope`], naming the scope).
    WithoutTheScope(&'static str),
}

impl SecretAuthority {
    /// Refuse a write to a record that may hold a secret, by what the write does.
    ///
    /// `holds_one`: the record holds a secret now. `sets_one`: the write sets, replaces or clears one.
    /// `moves_it`: the write would send the stored secret somewhere else (a new host, port or transport).
    /// Decided in the core write against the row it has locked, so a secret stored while a change is in
    /// flight cannot slip through between a check and the write.
    pub(crate) fn may_write(
        self,
        what: &'static str,
        holds_one: bool,
        sets_one: bool,
        moves_it: bool,
    ) -> Result<()> {
        match self {
            Self::Granted => Ok(()),
            Self::ClosedInAView if holds_one || sets_one => Err(Error::HoldsASecret(what)),
            Self::WithoutTheScope(scope) if sets_one || moves_it => {
                Err(Error::NeedsSecretScope(scope))
            }
            Self::ClosedInAView | Self::WithoutTheScope(_) => Ok(()),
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

    /// The account's name, as it is recorded and as a call it ended says who ended it.
    pub fn name(&self) -> &str {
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

/// Who is recorded as having made a change that happens with nobody acting: the account that set it going,
/// kept with the thing it set going, as the audit log has no actor for the system itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attribution {
    pub kind: &'static str,
    pub id: String,
    pub name: String,
}

impl Attribution {
    /// The account behind `actor`, as it is now.
    pub(crate) fn of(actor: Actor<'_>) -> Self {
        Self {
            kind: actor.kind().as_str(),
            id: actor.id().to_owned(),
            name: actor.name().to_owned(),
        }
    }
}

/// Record a change made with nobody acting, under the account a stored [`Attribution`] names, in the
/// transaction that makes it. A kind the log does not know is refused rather than written as a corrupt entry.
pub(crate) async fn record_attributed(
    client: &impl GenericClient,
    tenant: &TenantId,
    kind: &str,
    id: &str,
    name: &str,
    action: &str,
    subject: &str,
) -> Result<()> {
    let Some(kind) = ActorKind::parse(kind) else {
        return Err(Error::Corrupt {
            what: "audit attribution",
            reason: format!("{kind} is not a kind of actor"),
        });
    };
    client
        .execute(
            "INSERT INTO audit_log (tenant_id, actor_kind, actor_id, actor_name, action, subject)
             VALUES ($1::text::uuid, $2, $3::text::uuid, $4, $5, $6)",
            &[
                &tenant.as_str(),
                &kind.as_str(),
                &id,
                &name,
                &action,
                &subject,
            ],
        )
        .await?;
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

/// Record something `actor` did to `tenant`, by an action name and a subject: for a change that is written
/// outside a transaction of its own, as [`record_call_ended`] is.
pub async fn record_action(
    database: &Database,
    tenant: &TenantId,
    actor: Actor<'_>,
    action: &str,
    subject: &str,
) -> Result<()> {
    let connection = database.get().await?;
    record(&*connection, Some(tenant), actor, action, subject).await
}

/// Record that an account ended one of `tenant`'s live calls, by the call's SIP Call-ID.
///
/// Written once the call's own actor has carried the hang-up out, so the log never says a call was ended that
/// still stands. Not in a transaction of its own making: the call is over on siphon-sip by the time this is
/// written, so a failure to write leaves it ended and unrecorded, which the caller logs loudly rather than
/// failing the request that already succeeded.
pub async fn record_call_ended(
    database: &Database,
    tenant: &TenantId,
    actor: Actor<'_>,
    sip_call_id: &str,
) -> Result<()> {
    let connection = database.get().await?;
    record(&*connection, Some(tenant), actor, "call.ended", sip_call_id).await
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
    record_token(&*connection, tenant, token, action, subject).await
}

/// [`record_token_action`] inside the transaction that makes the change.
pub(crate) async fn record_token(
    client: &impl GenericClient,
    tenant: &TenantId,
    token: &crate::api_tokens::TokenGrant,
    action: &str,
    subject: &str,
) -> Result<()> {
    let written = client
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

/// Who a change to an organisation's configuration is made by: an account ([`Actor`]), or one of the
/// organisation's API tokens, recorded as [`record_token_action`] does.
#[derive(Debug, Clone, Copy)]
pub enum Author<'a> {
    Account(Actor<'a>),
    Token(&'a crate::api_tokens::TokenGrant),
}

impl<'a> From<Actor<'a>> for Author<'a> {
    fn from(actor: Actor<'a>) -> Self {
        Self::Account(actor)
    }
}

impl<'a> From<&'a crate::api_tokens::TokenGrant> for Author<'a> {
    fn from(token: &'a crate::api_tokens::TokenGrant) -> Self {
        Self::Token(token)
    }
}

impl Author<'_> {
    /// Record a change by this author, in the transaction that makes it.
    pub(crate) async fn record(
        self,
        client: &impl GenericClient,
        tenant: &TenantId,
        action: &str,
        subject: &str,
    ) -> Result<()> {
        match self {
            Self::Account(actor) => record(client, Some(tenant), actor, action, subject).await,
            Self::Token(token) => record_token(client, tenant, token, action, subject).await,
        }
    }
}

/// A transfer a voice bot asked for on one of an organisation's calls, and what came of it: what the
/// organisation's audit log records about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceBotTransfer<'a> {
    /// The bot that asked: one of the organisation's own, or the deployment's. Its name is read when the
    /// entry is written, so the entry keeps the name it had then.
    pub bot: &'a VoiceBotId,
    /// The call's SIP Call-ID, which its record in the call log carries too.
    pub sip_call_id: &'a str,
    /// The destination's name or the number the bot asked for. **Never where a named destination leads**:
    /// that is the organisation's own setting, and the log says which of its destinations was used.
    pub to: &'a str,
    /// `cold`, `warm` or `refer`.
    pub mode: &'a str,
    /// What came of it: `refused` for one that was not allowed, otherwise the verdict the bot was told
    /// (`completed`, `declined`, `busy`, `no_answer`, `failed`).
    pub verdict: &'a str,
    /// Why, when it did not complete.
    pub reason: Option<&'a str>,
}

/// The longest a bot-supplied part of an entry is kept to: what it asked for, and a consult's reason, which
/// the consulting bot wrote.
const MOST_OF_WHAT_A_BOT_SAID: usize = 160;

/// What a bot said, fit to be read in a log: control characters out, at most
/// [`MOST_OF_WHAT_A_BOT_SAID`] characters.
fn fit(said: &str) -> String {
    let clean: String = said
        .trim()
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    if clean.chars().count() <= MOST_OF_WHAT_A_BOT_SAID {
        clean
    } else {
        let mut cut: String = clean.chars().take(MOST_OF_WHAT_A_BOT_SAID).collect();
        cut.push_str("...");
        cut
    }
}

impl VoiceBotTransfer<'_> {
    /// The entry's action: `transfer.` and the verdict, so one entry says both that a transfer was asked
    /// for and what came of it.
    pub fn action(&self) -> String {
        format!("transfer.{}", self.verdict)
    }

    /// The entry's subject: where to, how, on which call, and why when it did not complete.
    pub fn subject(&self) -> String {
        let mut subject = format!(
            "{} ({}) on call {}",
            fit(self.to),
            self.mode,
            fit(self.sip_call_id)
        );
        if let Some(reason) = self.reason.filter(|reason| !reason.trim().is_empty()) {
            subject.push_str(": ");
            subject.push_str(&fit(reason));
        }
        subject
    }
}

/// Record a voice bot's transfer in `tenant`'s audit log, the bot as the actor.
///
/// **One entry per attempt, written once its verdict is known**, a refused one included, rather than one
/// when it is asked for and another when it settles: an attempt is a single thing the organisation asks
/// about ("where did the bot send that caller, and did it work?"), and a pair could be left half-written by
/// a call that ended between the two.
///
/// Not in a transaction with anything: a transfer changes no row. The bot's name is read in the same
/// statement, from the organisation's own bots or the deployment's (whose id is unique among them), so a
/// bot of another organisation cannot lend its name; a bot deleted since is named as one.
pub async fn record_voice_bot_transfer(
    database: &Database,
    tenant: &TenantId,
    transfer: &VoiceBotTransfer<'_>,
) -> Result<()> {
    let connection = database.get().await?;
    let (action, subject) = (transfer.action(), transfer.subject());
    connection
        .execute(
            "INSERT INTO audit_log (tenant_id, actor_kind, actor_id, actor_name, action, subject)
             SELECT $1::text::uuid, $2, $3::text::uuid,
                    coalesce(
                        (SELECT name FROM voice_bots
                         WHERE tenant_id = $1::text::uuid AND id = $3::text::uuid),
                        (SELECT name FROM deployment_voice_bot WHERE id = $3::text::uuid),
                        'a voice bot'
                    ),
                    $4, $5",
            &[
                &tenant.as_str(),
                &ActorKind::VoiceBot.as_str(),
                &transfer.bot.as_str(),
                &action,
                &subject,
            ],
        )
        .await?;
    Ok(())
}

/// A call a voice bot asked this PBX to place while it was on another, and whether it was: what the
/// organisation's audit log records about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceBotOriginate<'a> {
    /// The bot that asked: one of the organisation's own, or the deployment's.
    pub bot: &'a VoiceBotId,
    /// The Call-ID of the call the bot asked from, which its record in the call log carries too.
    pub sip_call_id: &'a str,
    /// The destination's name or the number the bot asked for. **Never where a named destination leads.**
    pub to: &'a str,
    /// Why it was not placed, for one that was not.
    pub refused: Option<&'a str>,
}

impl VoiceBotOriginate<'_> {
    /// `call.originated` for one that was placed, as a call placed with an API token is recorded, and
    /// `call.originate_refused` for one that was not.
    pub fn action(&self) -> &'static str {
        if self.refused.is_some() {
            "call.originate_refused"
        } else {
            "call.originated"
        }
    }

    /// The entry's subject: where to, which call asked, and why when it was refused.
    pub fn subject(&self) -> String {
        let mut subject = format!(
            "{} asked by the voice bot on call {}",
            fit(self.to),
            fit(self.sip_call_id)
        );
        if let Some(reason) = self.refused.filter(|reason| !reason.trim().is_empty()) {
            subject.push_str(": ");
            subject.push_str(&fit(reason));
        }
        subject
    }
}

/// Record a call a voice bot asked for in `tenant`'s audit log, the bot as the actor, as
/// [`record_voice_bot_transfer`] does for a transfer: one entry per request, written once it is answered,
/// a refused one included.
pub async fn record_voice_bot_originate(
    database: &Database,
    tenant: &TenantId,
    originate: &VoiceBotOriginate<'_>,
) -> Result<()> {
    let connection = database.get().await?;
    let subject = originate.subject();
    connection
        .execute(
            "INSERT INTO audit_log (tenant_id, actor_kind, actor_id, actor_name, action, subject)
             SELECT $1::text::uuid, $2, $3::text::uuid,
                    coalesce(
                        (SELECT name FROM voice_bots
                         WHERE tenant_id = $1::text::uuid AND id = $3::text::uuid),
                        (SELECT name FROM deployment_voice_bot WHERE id = $3::text::uuid),
                        'a voice bot'
                    ),
                    $4, $5",
            &[
                &tenant.as_str(),
                &ActorKind::VoiceBot.as_str(),
                &originate.bot.as_str(),
                &originate.action(),
                &subject,
            ],
        )
        .await?;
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
            let kind = row.get::<_, &str>(4);
            let Some(actor_kind) = ActorKind::parse(kind) else {
                return Err(Error::Corrupt {
                    what: "audit entry",
                    reason: format!("{kind} is not a kind of actor"),
                });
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

#[cfg(test)]
mod secret_authority_tests {
    use super::*;

    const SCOPE: &str = "trunks:secrets";

    fn refusal(result: Result<()>) -> &'static str {
        match result {
            Ok(()) => "allowed",
            Err(Error::HoldsASecret(_)) => "closed in a view",
            Err(Error::NeedsSecretScope(scope)) if scope == SCOPE => "needs the scope",
            Err(other) => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_granted_authority_may_do_everything_to_a_record_holding_a_secret() {
        for (holds, sets, moves) in [
            (true, true, true),
            (true, false, true),
            (false, true, false),
        ] {
            assert_eq!(
                refusal(SecretAuthority::Granted.may_write("the trunk", holds, sets, moves)),
                "allowed"
            );
        }
    }

    #[test]
    fn an_operator_in_a_view_is_refused_anything_to_a_record_that_holds_a_secret_or_sets_one() {
        let view = SecretAuthority::ClosedInAView;
        // Holding one is enough, however small the change: the whole record is closed.
        assert_eq!(
            refusal(view.may_write("the trunk", true, false, false)),
            "closed in a view"
        );
        assert_eq!(
            refusal(view.may_write("the trunk", false, true, false)),
            "closed in a view"
        );
        // The positive control: a record with no secret and a change that sets none stays the operator's.
        assert_eq!(
            refusal(view.may_write("the trunk", false, false, false)),
            "allowed"
        );
    }

    #[test]
    fn a_token_without_the_scope_may_change_a_record_holding_a_secret_unless_it_sets_or_moves_it() {
        let token = SecretAuthority::WithoutTheScope(SCOPE);
        assert_eq!(
            refusal(token.may_write("the trunk", true, true, false)),
            "needs the scope"
        );
        assert_eq!(
            refusal(token.may_write("the trunk", true, false, true)),
            "needs the scope"
        );
        assert_eq!(
            refusal(token.may_write("the trunk", false, true, false)),
            "needs the scope"
        );
        // The positive control: the same record, changed in a way that neither sets nor moves the secret.
        assert_eq!(
            refusal(token.may_write("the trunk", true, false, false)),
            "allowed"
        );
        assert_eq!(
            refusal(token.may_write("the trunk", false, false, false)),
            "allowed"
        );
    }
}
