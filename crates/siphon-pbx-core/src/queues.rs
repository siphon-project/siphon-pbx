//! Call queues: their strategy, timings, announcements and members.

use std::collections::BTreeSet;
use std::time::SystemTime;

use serde::Serialize;
use siphon_pbx_flow::ids::QueueId;
use siphon_pbx_flow::model::{MAX_POOL_WEIGHT, Reference};
use siphon_pbx_flow::queue::{QueueAgent, QueueSettings, QueueStrategy};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, parse_stored, to_stored};
use crate::references::ensure_unused;
use crate::{TenantId, clean_name, is_uuid, time};

/// A stored queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueRecord {
    pub id: QueueId,
    #[serde(flatten)]
    pub settings: QueueSettings,
    pub updated_at: jiff::Timestamp,
}

fn check_id(id: &QueueId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("queue"))
    }
}

fn within<T: PartialOrd + std::fmt::Display + Copy>(
    what: &str,
    value: T,
    range: std::ops::RangeInclusive<T>,
) -> Result<()> {
    if range.contains(&value) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "{what} must be between {} and {}",
            range.start(),
            range.end()
        )))
    }
}

/// Check queue settings against the limits and the directory: members are existing extensions,
/// each listed once; prompts are in the announcement library.
async fn checked(
    client: &impl GenericClient,
    tenant: &TenantId,
    settings: &QueueSettings,
) -> Result<QueueSettings> {
    let mut settings = settings.clone();
    settings.name = clean_name("queue", &settings.name)?;
    within("the maximum wait", settings.max_wait_secs, 10..=7200)?;
    within("the agent ring time", settings.agent_ring_secs, 5..=300)?;
    // **A second at the least, and zero is no longer admitted.** The retry pause is how long an agent who
    // did not take an offer is left alone, and the queue offers the caller to whoever is free the moment
    // nobody is resting — so a pause of zero makes an agent who is already on another call free again in
    // the same instant their phone answered busy, and the queue rings them as fast as the refusals come
    // back. It cost nothing while a queue ran only in the simulator; on a live call it is a dial a second
    // at best and a hot loop of them at worst, at a phone whose user is talking to somebody.
    within("the retry pause", settings.agent_retry_secs, 1..=300)?;
    within("the wrap-up time", settings.wrap_up_secs, 0..=3600)?;
    if let Some(announcements) = &settings.announcements {
        within(
            "the announcement interval",
            announcements.every_secs,
            10..=3600,
        )?;
        if !announcements.position && announcements.prompt.is_none() {
            return Err(Error::Invalid(
                "periodic announcements need the caller's position, a prompt, or both".to_owned(),
            ));
        }
    }
    if settings.members.len() > 200 {
        return Err(Error::Invalid(
            "a queue may have at most 200 members".to_owned(),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut members: Vec<&str> = Vec::new();
    let mut bots: Vec<&str> = Vec::new();
    for member in &settings.members {
        within("a member's priority", member.priority, 1..=9)?;
        // A weight is the member's share under By percentage and means nothing to any other strategy, so a
        // weight on one is refused rather than stored and ignored: nothing in the form or the API is a setting
        // that is not read.
        if settings.strategy == QueueStrategy::Weighted {
            within("a member's weight", member.weight, 1..=MAX_POOL_WEIGHT)?;
        } else if member.weight != 1 {
            return Err(Error::Invalid(
                "a member's weight applies only to a queue that offers by percentage".to_owned(),
            ));
        }
        if !seen.insert(&member.agent) {
            return Err(Error::Invalid(match &member.agent {
                QueueAgent::Extension(extension) => {
                    format!("extension {extension} is listed twice")
                }
                QueueAgent::Bot(_) => "a voice bot is listed twice".to_owned(),
            }));
        }
        match &member.agent {
            QueueAgent::Extension(extension) => members.push(extension.as_str()),
            QueueAgent::Bot(bot) => {
                if !is_uuid(bot.as_str()) {
                    return Err(Error::Invalid(format!("voice bot {bot} does not exist")));
                }
                if let Some(most) = member.max_concurrent {
                    within("a voice bot's maximum concurrent calls", most, 1..=1000)?;
                }
                bots.push(bot.as_str());
            }
        }
    }
    let known: BTreeSet<String> = client
        .query(
            "SELECT number FROM extensions WHERE tenant_id = $1::text::uuid AND number = ANY($2)",
            &[&tenant.as_str(), &members],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    if let Some(missing) = members.iter().find(|number| !known.contains(**number)) {
        return Err(Error::Invalid(format!(
            "extension {missing} does not exist"
        )));
    }
    // **A voice bot of this organisation only.** The operator's own bot is not one of the organisation's
    // (it has no id in this table), so it cannot be a queue's agent.
    let known_bots: BTreeSet<String> = client
        .query(
            "SELECT id::text FROM voice_bots WHERE tenant_id = $1::text::uuid AND id::text = ANY($2)",
            &[&tenant.as_str(), &bots],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    if let Some(missing) = bots.iter().find(|bot| !known_bots.contains(**bot)) {
        return Err(Error::Invalid(format!(
            "voice bot {missing} does not exist"
        )));
    }
    for reference in settings.references() {
        if let Reference::Prompt(prompt) = reference {
            let exists = is_uuid(prompt.as_str())
                && client
                    .query_opt(
                        "SELECT 1 FROM prompts WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                        &[&tenant.as_str(), &prompt.as_str()],
                    )
                    .await?
                    .is_some();
            if !exists {
                return Err(Error::Invalid(
                    "a prompt the queue plays is not in the announcement library".to_owned(),
                ));
            }
        }
    }
    Ok(settings)
}

fn from_row(row: &tokio_postgres::Row) -> Result<QueueRecord> {
    Ok(QueueRecord {
        id: QueueId::from(row.get::<_, String>(0)),
        settings: parse_stored("queue", row.get(1))?,
        updated_at: time::timestamp(row.get::<_, SystemTime>(2))?,
    })
}

const COLUMNS: &str = "id::text, settings::text, updated_at";

/// All queues, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<QueueRecord>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!("SELECT {COLUMNS} FROM queues WHERE tenant_id = $1::text::uuid ORDER BY name"),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// One queue.
pub async fn get(database: &Database, tenant: &TenantId, id: &QueueId) -> Result<QueueRecord> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!("SELECT {COLUMNS} FROM queues WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid"),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("queue"))?;
    from_row(&row)
}

/// Create a queue.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &QueueSettings,
) -> Result<QueueRecord> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let settings = checked(&transaction, tenant, settings).await?;
    let json = to_stored("queue", &settings)?;
    let row = transaction
        .query_one(
            &format!(
                "INSERT INTO queues (tenant_id, settings) VALUES ($1::text::uuid, $2::text::jsonb)
                 RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &json],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!(
                "a queue named \u{201c}{}\u{201d} already exists",
                settings.name
            )
        }))?;
    let record = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "queue.created",
        &settings.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(record)
}

/// Replace a queue's settings.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &QueueId,
    settings: &QueueSettings,
) -> Result<QueueRecord> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let settings = checked(&transaction, tenant, settings).await?;
    let json = to_stored("queue", &settings)?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE queues SET settings = $3::text::jsonb, updated_at = now()
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &id.as_str(), &json],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!(
                "a queue named \u{201c}{}\u{201d} already exists",
                settings.name
            )
        }))?
        .ok_or(Error::NotFound("queue"))?;
    let record = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "queue.updated",
        &settings.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(record)
}

/// Delete a queue no flow uses.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &QueueId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(&transaction, tenant, Reference::Queue(id), "queue").await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM queues WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("queue"))?
        .get(0);
    // What the queue answered by percentage goes with it, rather than lingering until the days are pruned.
    transaction
        .execute(
            "DELETE FROM pool_member_taken WHERE tenant_id = $1::text::uuid AND pool = $2",
            &[&tenant.as_str(), &siphon_pbx_flow::queue::count_scope(id)],
        )
        .await?;
    audit::record(&transaction, Some(tenant), by, "queue.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}
