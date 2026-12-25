//! Which agents are logged in to which queue, and which are on a break.
//!
//! A queue's settings say who its members are and which of them log in (`dynamic`). Whether one of those is logged
//! in **now** is kept here, a row per queue and extension: it changes through the day, by the agent's own hand or
//! their desktop's, and must not be undone by an administrator saving the queue's settings meanwhile. A break is kept
//! the same way, for any member: a paused agent is in the queue still and is offered no caller.
//!
//! The live directory reads both ([`logins`], [`pauses`]), so every node's queue engine sees the same logins within the couple of
//! seconds its snapshot is good for. An agent who logs out or pauses during a call keeps the call and is offered no other.

use std::collections::BTreeMap;
use std::time::SystemTime;

use serde::Serialize;
use siphon_pbx_flow::ids::{ExtensionId, QueueId};
use siphon_pbx_flow::queue::{QueueMember, QueueSettings};
use tokio_postgres::GenericClient;

use crate::audit::Author;
use crate::db::Database;
use crate::error::{Error, Result, parse_stored};
use crate::{TenantId, is_uuid, time};

/// The longest reason a break takes, in characters.
pub const REASON_MAX_CHARS: usize = 100;

/// One of a queue's phones, and whether they are logged in and on a break. A queue's voice bots are not here: a bot
/// neither logs in nor rests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentLogin {
    pub extension: ExtensionId,
    /// Whether the member logs in at all. One who does not is always in the queue.
    pub dynamic: bool,
    pub logged_in: bool,
    /// Since when, for a member who logs in and is.
    pub logged_in_at: Option<jiff::Timestamp>,
    /// Whether the member is on a break: still in the queue, and offered no caller.
    pub paused: bool,
    pub paused_at: Option<jiff::Timestamp>,
    /// What was given as the reason of the break, if anything was.
    pub pause_reason: Option<String>,
}

/// A member's break as stored: since when, and why.
type Pause = (SystemTime, Option<String>);

impl AgentLogin {
    fn of(
        member: &QueueMember,
        since: Option<SystemTime>,
        pause: Option<Pause>,
    ) -> Result<Option<Self>> {
        let Some(extension) = member.agent.extension() else {
            return Ok(None);
        };
        // A login left from when the member did log in says nothing of one who no longer does.
        let since = since.filter(|_| member.dynamic);
        let logged_in = !member.dynamic || since.is_some();
        // Nor is one who is not logged in on a break.
        let (paused_at, pause_reason) = pause.filter(|_| logged_in).unzip();
        Ok(Some(Self {
            extension: extension.clone(),
            dynamic: member.dynamic,
            logged_in,
            logged_in_at: since.map(time::timestamp).transpose()?,
            paused: paused_at.is_some(),
            paused_at: paused_at.map(time::timestamp).transpose()?,
            pause_reason: pause_reason.flatten(),
        }))
    }
}

/// What to change of an agent in a queue. What is `None` stays as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentChange {
    pub logged_in: Option<bool>,
    pub paused: Option<bool>,
    /// Why the agent takes a break; only beside `paused: Some(true)`.
    pub reason: Option<String>,
}

impl AgentChange {
    /// The change with its reason trimmed, an empty one being none, or why it asks for nothing that can be done.
    fn checked(mut self) -> Result<Self> {
        let refused = |why: &str| Err(Error::Invalid(why.to_owned()));
        if self.logged_in.is_none() && self.paused.is_none() {
            return refused("say what to change: logged_in, paused or both");
        }
        if self.logged_in == Some(false) && self.paused == Some(true) {
            return refused("an agent who is logged out cannot be on a break");
        }
        if self.reason.is_some() && self.paused != Some(true) {
            return refused("a reason goes with paused: true");
        }
        self.reason = self
            .reason
            .map(|reason| reason.trim().to_owned())
            .filter(|reason| !reason.is_empty());
        if let Some(reason) = &self.reason
            && (reason.chars().count() > REASON_MAX_CHARS || reason.chars().any(char::is_control))
        {
            return Err(Error::Invalid(format!(
                "a reason is one line of at most {REASON_MAX_CHARS} characters"
            )));
        }
        Ok(self)
    }
}

/// The settings of `queue`, held against a change until the caller's transaction ends.
async fn settings(
    client: &impl GenericClient,
    tenant: &TenantId,
    queue: &QueueId,
) -> Result<QueueSettings> {
    if !is_uuid(queue.as_str()) {
        return Err(Error::NotFound("queue"));
    }
    let row = client
        .query_opt(
            "SELECT settings::text FROM queues
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR SHARE",
            &[&tenant.as_str(), &queue.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("queue"))?;
    parse_stored("queue", row.get(0))
}

/// The phones of `queue`, in the order its settings list them, each with its login.
pub async fn list(
    database: &Database,
    tenant: &TenantId,
    queue: &QueueId,
) -> Result<Vec<AgentLogin>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let settings = settings(&transaction, tenant, queue).await?;
    let mut since: BTreeMap<String, SystemTime> = transaction
        .query(
            "SELECT extension, logged_in_at FROM queue_agents WHERE queue_id = $1::text::uuid",
            &[&queue.as_str()],
        )
        .await?
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    let mut pauses: BTreeMap<String, Pause> = transaction
        .query(
            "SELECT extension, paused_at, reason FROM queue_agent_pauses WHERE queue_id = $1::text::uuid",
            &[&queue.as_str()],
        )
        .await?
        .iter()
        .map(|row| (row.get(0), (row.get(1), row.get(2))))
        .collect();
    transaction.commit().await?;
    let mut agents = Vec::new();
    for member in &settings.members {
        let extension = member.agent.extension().map(ExtensionId::as_str);
        agents.extend(AgentLogin::of(
            member,
            extension.and_then(|extension| since.remove(extension)),
            extension.and_then(|extension| pauses.remove(extension)),
        )?);
    }
    Ok(agents)
}

/// Log `extension` in to `queue` or out of it, or start or end their break there. Setting what it already is changes
/// and records nothing, so the times are those of the first; a break already on takes the reason given last.
///
/// Logging out ends a break. An extension that is not a member is not found. Logging out one who does not log in is
/// a conflict, since such a member is always in the queue, and so is a break of one who is not logged in.
pub async fn set(
    database: &Database,
    by: impl Into<Author<'_>>,
    tenant: &TenantId,
    queue: &QueueId,
    extension: &ExtensionId,
    change: AgentChange,
) -> Result<AgentLogin> {
    let by: Author<'_> = by.into();
    let change = change.checked()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let settings = settings(&transaction, tenant, queue).await?;
    let member = settings
        .members
        .iter()
        .find(|member| member.agent.extension() == Some(extension))
        .ok_or(Error::NotFound("agent"))?;
    let agent = Agent {
        transaction: &transaction,
        tenant,
        queue,
        extension,
    };
    let mut done = Vec::new();
    match change.logged_in {
        Some(false) if !member.dynamic => {
            return Err(Error::Conflict(format!(
                "extension {extension} does not log in to this queue: it is always in it"
            )));
        }
        Some(true) if member.dynamic && agent.log_in().await? => done.push("queue.agent_logged_in"),
        Some(false) if agent.log_out().await? => done.push("queue.agent_logged_out"),
        _ => {}
    }
    match change.paused {
        Some(true) => {
            if member.dynamic && agent.since().await?.is_none() {
                return Err(Error::Conflict(format!(
                    "extension {extension} is not logged in to this queue, so it has no break to take"
                )));
            }
            if agent.pause(change.reason.as_deref()).await? {
                done.push("queue.agent_paused");
            }
        }
        Some(false) if agent.resume().await? => done.push("queue.agent_resumed"),
        _ => {}
    }
    for action in done {
        let subject = format!("{}: {extension}", settings.name);
        by.record(&transaction, tenant, action, &subject).await?;
    }
    let login = AgentLogin::of(member, agent.since().await?, agent.paused().await?)?
        .ok_or(Error::NotFound("agent"))?;
    transaction.commit().await?;
    Ok(login)
}

/// One agent's rows in one queue, inside the transaction that changes them.
struct Agent<'a, C> {
    transaction: &'a C,
    tenant: &'a TenantId,
    queue: &'a QueueId,
    extension: &'a ExtensionId,
}

impl<C: GenericClient> Agent<'_, C> {
    async fn execute(&self, statement: &str) -> Result<bool> {
        let changed = self
            .transaction
            .execute(
                statement,
                &[
                    &self.tenant.as_str(),
                    &self.queue.as_str(),
                    &self.extension.as_str(),
                ],
            )
            .await?;
        Ok(changed > 0)
    }

    /// Whether they were not logged in yet. A break left from an earlier membership does not come back with it.
    async fn log_in(&self) -> Result<bool> {
        let new = self
            .execute(
                "INSERT INTO queue_agents (tenant_id, queue_id, extension)
                 VALUES ($1::text::uuid, $2::text::uuid, $3) ON CONFLICT DO NOTHING",
            )
            .await?;
        if new {
            self.resume().await?;
        }
        Ok(new)
    }

    /// Whether they were logged in. A break ends with it, and is not recorded apart.
    async fn log_out(&self) -> Result<bool> {
        self.resume().await?;
        self.execute(
            "DELETE FROM queue_agents
             WHERE tenant_id = $1::text::uuid AND queue_id = $2::text::uuid AND extension = $3",
        )
        .await
    }

    /// Whether they were not on a break yet.
    async fn pause(&self, reason: Option<&str>) -> Result<bool> {
        let row = self
            .transaction
            .query_one(
                "INSERT INTO queue_agent_pauses (tenant_id, queue_id, extension, reason)
                 VALUES ($1::text::uuid, $2::text::uuid, $3, $4)
                 ON CONFLICT (queue_id, extension) DO UPDATE SET reason = excluded.reason
                 RETURNING xmax = 0",
                &[
                    &self.tenant.as_str(),
                    &self.queue.as_str(),
                    &self.extension.as_str(),
                    &reason,
                ],
            )
            .await?;
        Ok(row.get(0))
    }

    /// Whether they were on a break.
    async fn resume(&self) -> Result<bool> {
        self.execute(
            "DELETE FROM queue_agent_pauses
             WHERE tenant_id = $1::text::uuid AND queue_id = $2::text::uuid AND extension = $3",
        )
        .await
    }

    async fn since(&self) -> Result<Option<SystemTime>> {
        Ok(self
            .transaction
            .query_opt(
                "SELECT logged_in_at FROM queue_agents
                 WHERE queue_id = $1::text::uuid AND extension = $2",
                &[&self.queue.as_str(), &self.extension.as_str()],
            )
            .await?
            .map(|row| row.get(0)))
    }

    async fn paused(&self) -> Result<Option<Pause>> {
        Ok(self
            .transaction
            .query_opt(
                "SELECT paused_at, reason FROM queue_agent_pauses
                 WHERE queue_id = $1::text::uuid AND extension = $2",
                &[&self.queue.as_str(), &self.extension.as_str()],
            )
            .await?
            .map(|row| (row.get(0), row.get(1))))
    }
}

/// A queue and one of its phones.
type QueueAgentKey = (QueueId, ExtensionId);

/// Every login of the organisation, for the directory its queues judge their agents by.
pub async fn logins(client: &impl GenericClient, tenant: &TenantId) -> Result<Vec<QueueAgentKey>> {
    keys(
        client,
        tenant,
        "SELECT queue_id::text, extension FROM queue_agents WHERE tenant_id = $1::text::uuid",
    )
    .await
}

/// Every break of the organisation's agents, for the same.
pub async fn pauses(client: &impl GenericClient, tenant: &TenantId) -> Result<Vec<QueueAgentKey>> {
    keys(
        client,
        tenant,
        "SELECT queue_id::text, extension FROM queue_agent_pauses WHERE tenant_id = $1::text::uuid",
    )
    .await
}

async fn keys(
    client: &impl GenericClient,
    tenant: &TenantId,
    query: &str,
) -> Result<Vec<QueueAgentKey>> {
    Ok(client
        .query(query, &[&tenant.as_str()])
        .await?
        .iter()
        .map(|row| {
            (
                QueueId::from(row.get::<_, String>(0)),
                ExtensionId::from(row.get::<_, String>(1)),
            )
        })
        .collect())
}

/// Forget the logins of `queue` whose member is gone from `settings` or no longer logs in, and the breaks of those
/// who are gone, so that adding them again later does not find them logged in or on a break.
pub(crate) async fn keep_members(
    client: &impl GenericClient,
    queue: &QueueId,
    settings: &QueueSettings,
) -> Result<()> {
    let phones = |only_dynamic: bool| -> Vec<&str> {
        settings
            .members
            .iter()
            .filter(|member| member.dynamic || !only_dynamic)
            .filter_map(|member| member.agent.extension())
            .map(ExtensionId::as_str)
            .collect()
    };
    client
        .execute(
            "DELETE FROM queue_agents WHERE queue_id = $1::text::uuid AND extension <> ALL($2)",
            &[&queue.as_str(), &phones(true)],
        )
        .await?;
    client
        .execute(
            "DELETE FROM queue_agent_pauses WHERE queue_id = $1::text::uuid AND extension <> ALL($2)",
            &[&queue.as_str(), &phones(false)],
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use siphon_pbx_flow::ids::VoiceBotId;
    use siphon_pbx_flow::queue::QueueAgent;

    use super::*;

    fn phone(number: &str, dynamic: bool) -> QueueMember {
        QueueMember {
            dynamic,
            ..QueueMember::extension(number, 1)
        }
    }

    fn a_login_since(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
    }

    #[test]
    fn a_voice_bot_has_no_login_to_report() {
        let bot = QueueMember {
            agent: QueueAgent::Bot(VoiceBotId::from("assistant")),
            ..phone("201", false)
        };
        assert_eq!(AgentLogin::of(&bot, None, None).expect("login"), None);
        // Even with a login row that cannot belong to it.
        assert_eq!(
            AgentLogin::of(&bot, Some(a_login_since(5)), Some((a_login_since(6), None)))
                .expect("login"),
            None
        );
    }

    #[test]
    fn a_member_who_logs_in_is_out_until_there_is_a_login_and_in_with_its_time_after() {
        let member = phone("201", true);
        let out = AgentLogin::of(&member, None, None)
            .expect("login")
            .expect("a phone");
        assert_eq!(
            (out.extension.as_str(), out.dynamic, out.logged_in),
            ("201", true, false)
        );
        assert_eq!(out.logged_in_at, None);
        let logged_in = AgentLogin::of(&member, Some(a_login_since(1_700_000_000)), None)
            .expect("login")
            .expect("a phone");
        assert!(logged_in.logged_in && logged_in.dynamic);
        assert_eq!(
            logged_in.logged_in_at,
            Some(jiff::Timestamp::from_second(1_700_000_000).expect("a timestamp"))
        );
    }

    #[test]
    fn a_member_who_does_not_log_in_is_always_in_and_a_stale_login_row_says_nothing_of_them() {
        let member = phone("202", false);
        for since in [None, Some(a_login_since(1_700_000_000))] {
            let login = AgentLogin::of(&member, since, None)
                .expect("login")
                .expect("a phone");
            assert!(login.logged_in && !login.dynamic, "{login:?}");
            assert_eq!(login.logged_in_at, None, "{login:?}");
        }
    }

    #[test]
    fn a_break_is_reported_for_a_member_who_is_in_and_with_its_reason_and_never_for_one_who_is_out()
    {
        let break_since = a_login_since(1_700_000_100);
        let on_a_break = Some((break_since, Some("lunch".to_owned())));
        // A member who logs in and is, is on a break with its reason and time.
        let logged_in = AgentLogin::of(
            &phone("201", true),
            Some(a_login_since(1_700_000_000)),
            on_a_break.clone(),
        )
        .expect("login")
        .expect("a phone");
        assert!(logged_in.paused, "{logged_in:?}");
        assert_eq!(logged_in.pause_reason.as_deref(), Some("lunch"));
        assert_eq!(
            logged_in.paused_at,
            Some(jiff::Timestamp::from_second(1_700_000_100).expect("a timestamp"))
        );
        // A member who does not log in takes a break too.
        let always_in = AgentLogin::of(&phone("202", false), None, on_a_break.clone())
            .expect("login")
            .expect("a phone");
        assert!(always_in.paused && always_in.logged_in, "{always_in:?}");
        // A break left behind by one who is logged out says nothing.
        let logged_out = AgentLogin::of(&phone("203", true), None, on_a_break)
            .expect("login")
            .expect("a phone");
        assert!(!logged_out.paused, "{logged_out:?}");
        assert_eq!(
            (logged_out.paused_at, logged_out.pause_reason),
            (None, None)
        );
        // The control: no break stored, none reported.
        let working = AgentLogin::of(&phone("204", false), None, None)
            .expect("login")
            .expect("a phone");
        assert!(!working.paused, "{working:?}");
    }
}
