//! What a queue that offers by percentage has answered today, in Postgres.
//!
//! The queue engine never reads these numbers. A weighted queue's choice ([`siphon_pbx_flow::distribution::choose`],
//! the rule a voice bot pool splits by) is handed the day's answers through the directory it reads
//! ([`siphon_pbx_flow::directory::Directory::queue_answered_today`]), and the live host writes one more when an
//! agent answers ([`record_answer`]).
//!
//! **The counters are the pools' own table, under a scope of their own.** `pool_member_taken` keys a count by
//! (organisation, pool, member, local day), and a pool's identity is an opaque name: a queue is the pool
//! `queue:<id>` ([`siphon_pbx_flow::queue::count_scope`]) and an agent is the member `ext:<number>` or
//! `bot:<id>` ([`siphon_pbx_flow::queue::QueueAgent::count_name`]), so a queue and a voice bot pool never count
//! into each other and nothing new is stored. The day is the organisation's own, read in the time zone stored on
//! its tenant: a row is made the first time an agent answers that day, so midnight is the date changing under
//! the counter and no job runs, and the days nobody will read again are pruned as answers are recorded.
//!
//! **A count is in answer units** ([`siphon_pbx_flow::queue::ANSWER_UNIT`] to an answer) so that an agent who is
//! away can be credited its share of an answer it was not there for; see
//! [`siphon_pbx_flow::queue::QueueEngine::answer_credits`].
//!
//! **An answer is counted when the agent answers**, for a phone and a bot alike, and never when the call ends: a
//! bot allowed several calls would otherwise lag behind its share while its calls run and keep being picked, and
//! a bot has no wrap-up to count at.

use std::time::SystemTime;

use siphon_pbx_flow::ids::QueueId;
use siphon_pbx_flow::queue::{QueueAgent, count_scope};

use crate::TenantId;
use crate::bot_pools::KEEP_DAYS;
use crate::db::Database;
use crate::error::Result;

/// The organisation-local day of `$2`, as the database reads it from the tenant's own time zone.
const LOCAL_DAY: &str = "(($2::timestamptz AT TIME ZONE tenants.time_zone)::date)";

/// An answer in `queue` at `at`: each of `credits` is added to its agent's count for the day, all in one
/// transaction, and counts older than [`KEEP_DAYS`] days are dropped. The credits are
/// [`siphon_pbx_flow::queue::QueueEngine::answer_credits`]: the answering agent a whole answer and each agent
/// who is away its share of one, in units of [`siphon_pbx_flow::queue::ANSWER_UNIT`] to an answer.
pub async fn record_answer(
    database: &Database,
    tenant: &TenantId,
    queue: &QueueId,
    credits: &[(QueueAgent, u64)],
    at: jiff::Timestamp,
) -> Result<()> {
    let at = SystemTime::from(at);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    for (agent, added) in credits {
        let added = i64::try_from(*added).unwrap_or(i64::MAX);
        transaction
            .execute(
                &format!(
                    "INSERT INTO pool_member_taken (tenant_id, pool, member, local_day, taken)
                     SELECT tenants.id, $3, $4, {LOCAL_DAY}, $5 FROM tenants
                     WHERE tenants.id = $1::text::uuid
                     ON CONFLICT (tenant_id, pool, member, local_day)
                     DO UPDATE SET taken = pool_member_taken.taken + $5"
                ),
                &[
                    &tenant.as_str(),
                    &at,
                    &count_scope(queue),
                    &agent.count_name(),
                    &added,
                ],
            )
            .await?;
    }
    transaction
        .execute(
            &format!(
                "DELETE FROM pool_member_taken
                 USING tenants
                 WHERE tenants.id = pool_member_taken.tenant_id AND tenants.id = $1::text::uuid
                   AND pool_member_taken.local_day < {LOCAL_DAY} - $3::int"
            ),
            &[&tenant.as_str(), &at, &KEEP_DAYS],
        )
        .await?;
    transaction.commit().await?;
    Ok(())
}

/// Everything the organisation's queues have answered on the day `at` falls on in its time zone: the queue,
/// the agent and how many. A row whose member name is not one an agent writes is not an answer to anyone and
/// is left out.
pub async fn answered_today(
    database: &Database,
    tenant: &TenantId,
    at: jiff::Timestamp,
) -> Result<Vec<(QueueId, QueueAgent, u64)>> {
    let at = SystemTime::from(at);
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT pool_member_taken.pool, pool_member_taken.member, pool_member_taken.taken
                 FROM pool_member_taken JOIN tenants ON tenants.id = pool_member_taken.tenant_id
                 WHERE tenants.id = $1::text::uuid AND pool_member_taken.pool LIKE 'queue:%'
                   AND pool_member_taken.local_day = {LOCAL_DAY}"
            ),
            &[&tenant.as_str(), &at],
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let pool: String = row.get(0);
            let taken: i64 = row.get(2);
            let queue = pool.strip_prefix("queue:")?;
            let agent = QueueAgent::from_count_name(&row.get::<_, String>(1))?;
            Some((
                QueueId::from(queue),
                agent,
                u64::try_from(taken).unwrap_or(0),
            ))
        })
        .collect())
}
