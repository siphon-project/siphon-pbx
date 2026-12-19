//! A voice block's pool of bots, in Postgres: which bot is next, and how many calls each holds across nodes.
//!
//! The flow engine never reads these numbers. It asks the backend to choose (`Command::ChoosePoolBot`
//! in the flow crate) and this is the live backend's answer: it reads what each member took today and what
//! it holds now, applies [`siphon_pbx_flow::distribution::choose`] (the one rule, the simulator's too) and
//! takes a place on the member it picked, all in one transaction.
//!
//! **Why Postgres, and why no heartbeat of its own.** Nothing in the cluster counts a bot's live calls:
//! each node keeps its calls in memory, and the node-local voice sessions know nothing of a call on
//! another node. A maximum that held per node would be a maximum of N times as many calls. So a call
//! holding a bot is a row ([`bot_places`](Place)) written by the node carrying it, and a row counts only
//! while that node is a live member of the cluster (`instances`, the one membership every node reads), so a
//! node that died takes its places with it and nothing has to notice. This is the way
//! [`crate::offer_claims`] coordinates the nodes of a queue.
//!
//! **A choice is serialised per organisation** by a transaction-scoped advisory lock, so two nodes choosing
//! at once see each other's places and a bot's maximum cannot be passed by a race.
//!
//! **A place is held from the choice, and counted from the take.** The day's count goes up in the
//! transaction that marks the place taken ([`BotPools::take`]), when the bot's session connects, and never at
//! the call's end: a bot allowed several calls would otherwise lag behind its share while its calls run, and
//! keep being picked. A place chosen and not yet taken still counts towards the share, so two calls chosen
//! a moment apart do not both go to the same bot.
//!
//! The day is the organisation's own: the instant a call arrives, read in the time zone stored on its
//! tenant, so no job runs at midnight and a new day simply finds no row. Old days are pruned as the pool is
//! used.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::time::SystemTime;

use siphon_pbx_flow::distribution::{Candidate, choose};
use siphon_pbx_flow::ids::VoiceBotId;
use siphon_pbx_flow::model::BotPool;

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;
use crate::instances::{NodeId, live_nodes};

/// An answer, once it arrives.
pub type PoolFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// How many days of counts are kept: today's, and a few before for anyone reading the trail. Everything
/// older is pruned when a pool is next used.
pub const KEEP_DAYS: i32 = 7;

/// A place a call holds on one bot of a pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// What names the place to the backend.
    pub id: String,
    /// The pool's identity, which its day counts are kept under.
    pub pool: String,
    /// The bot the place is on.
    pub bot: VoiceBotId,
}

/// The pools' counters.
///
/// A trait so the call's actor is tested without a database; [`DatabaseBotPools`] is the real one.
pub trait BotPools: Send + Sync + 'static {
    /// Choose a bot of `pool` for a call arriving at `at` and take a place on it, or `None` when every bot
    /// is in `excluded`, at its maximum, or no longer there.
    fn choose<'a>(
        &'a self,
        tenant: &'a TenantId,
        pool: &'a BotPool,
        excluded: &'a [VoiceBotId],
        at: jiff::Timestamp,
    ) -> PoolFuture<'a, Option<Place>>;

    /// The bot of `place` took the call at `at`: the day's count goes up, once however often this is said.
    fn take<'a>(
        &'a self,
        tenant: &'a TenantId,
        place: &'a Place,
        at: jiff::Timestamp,
    ) -> PoolFuture<'a, ()>;

    /// Let go of `place`. A place already gone is left alone.
    fn release<'a>(&'a self, tenant: &'a TenantId, place: &'a Place) -> PoolFuture<'a, ()>;
}

/// How many calls each of the organisation's voice bots holds now, in whichever flow or queue gave them to it.
///
/// **The one count a bot's maximum is judged by**, read here from the places table the pools write
/// ([`DatabaseBotPools`]) so that a bot in a voice block's pool and the same bot as a queue's agent cannot each
/// believe it has room. A place counts only while the node that wrote it is a live member of the cluster.
/// A bot that holds nothing is absent.
pub async fn active_calls(
    database: &Database,
    tenant: &TenantId,
) -> Result<BTreeMap<VoiceBotId, u32>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT member, count(*) FROM pool_member_places
                 WHERE tenant_id = $1::text::uuid AND node_id IN ({}) GROUP BY member",
                live_nodes()
            ),
            &[&tenant.as_str()],
        )
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let member: String = row.get(0);
            let calls: i64 = row.get(1);
            member.strip_prefix("bot:").map(|bot| {
                (
                    VoiceBotId::from(bot),
                    u32::try_from(calls).unwrap_or(u32::MAX),
                )
            })
        })
        .collect())
}

/// The member name a bot's places and counts are kept under.
fn member(bot: &VoiceBotId) -> String {
    format!("bot:{}", bot.as_str())
}

/// The pools' counters, kept in `pool_member_taken` and `pool_member_places`, written under this process's
/// node id.
#[derive(Clone)]
pub struct DatabaseBotPools {
    database: Database,
    node: NodeId,
}

impl DatabaseBotPools {
    pub fn new(database: Database, node: NodeId) -> Self {
        Self { database, node }
    }
}

/// The organisation-local day of `at`, as the database reads it from the tenant's own time zone.
const LOCAL_DAY: &str = "(($2::timestamptz AT TIME ZONE tenants.time_zone)::date)";

impl BotPools for DatabaseBotPools {
    fn choose<'a>(
        &'a self,
        tenant: &'a TenantId,
        pool: &'a BotPool,
        excluded: &'a [VoiceBotId],
        at: jiff::Timestamp,
    ) -> PoolFuture<'a, Option<Place>> {
        Box::pin(async move {
            let identity = pool.identity();
            let at = SystemTime::from(at);
            let mut connection = self.database.get().await?;
            let transaction = connection.transaction().await?;
            // One choice at a time per organisation, across every node, until this transaction ends.
            transaction
                .execute(
                    "SELECT pg_advisory_xact_lock(hashtext('bot_pools'), hashtext($1))",
                    &[&tenant.as_str()],
                )
                .await?;
            // What a node that is no longer a member held is gone with it.
            transaction
                .execute(
                    &format!(
                        "DELETE FROM pool_member_places WHERE node_id NOT IN ({})",
                        live_nodes()
                    ),
                    &[],
                )
                .await?;
            let day: String = transaction
                .query_one(
                    &format!(
                        "SELECT {LOCAL_DAY}::text FROM tenants WHERE tenants.id = $1::text::uuid"
                    ),
                    &[&tenant.as_str(), &at],
                )
                .await?
                .get(0);
            transaction
                .execute(
                    "DELETE FROM pool_member_taken
                     WHERE tenant_id = $1::text::uuid AND local_day < $2::text::date - $3::int",
                    &[&tenant.as_str(), &day, &KEEP_DAYS],
                )
                .await?;
            let mut candidates = Vec::with_capacity(pool.members.len());
            for pooled in &pool.members {
                let name = member(&pooled.bot);
                let taken: i64 = transaction
                    .query_opt(
                        "SELECT taken FROM pool_member_taken
                         WHERE tenant_id = $1::text::uuid AND pool = $2 AND member = $3
                           AND local_day = $4::text::date",
                        &[&tenant.as_str(), &identity, &name, &day],
                    )
                    .await?
                    .map_or(0, |row| row.get(0));
                // Places chosen and not yet taken count towards the share, so a second call chosen a moment
                // after the first does not see the same standing and go to the same bot.
                let pending: i64 = transaction
                    .query_one(
                        &format!(
                            "SELECT count(*) FROM pool_member_places
                             WHERE tenant_id = $1::text::uuid AND pool = $2 AND member = $3
                               AND NOT taken AND node_id IN ({})",
                            live_nodes()
                        ),
                        &[&tenant.as_str(), &identity, &name],
                    )
                    .await?
                    .get(0);
                // A bot's calls are counted whichever flow or pool they came through: its maximum is its own.
                let active: i64 = transaction
                    .query_one(
                        &format!(
                            "SELECT count(*) FROM pool_member_places
                             WHERE tenant_id = $1::text::uuid AND member = $2 AND node_id IN ({})",
                            live_nodes()
                        ),
                        &[&tenant.as_str(), &name],
                    )
                    .await?
                    .get(0);
                let active = u32::try_from(active).unwrap_or(u32::MAX);
                candidates.push(Candidate {
                    weight: pooled.weight,
                    taken: u64::try_from(taken.saturating_add(pending)).unwrap_or(0),
                    active,
                    eligible: !excluded.contains(&pooled.bot)
                        && pooled.max_concurrent.is_none_or(|most| active < most),
                });
            }
            let Some(chosen) =
                choose(pool.rule, &candidates).and_then(|index| pool.members.get(index))
            else {
                transaction.commit().await?;
                return Ok(None);
            };
            let id: String = transaction
                .query_one(
                    "INSERT INTO pool_member_places (tenant_id, pool, member, node_id)
                     VALUES ($1::text::uuid, $2, $3, $4)
                     RETURNING id::text",
                    &[
                        &tenant.as_str(),
                        &identity,
                        &member(&chosen.bot),
                        &self.node.as_str(),
                    ],
                )
                .await?
                .get(0);
            transaction.commit().await?;
            Ok(Some(Place {
                id,
                pool: identity,
                bot: chosen.bot.clone(),
            }))
        })
    }

    fn take<'a>(
        &'a self,
        tenant: &'a TenantId,
        place: &'a Place,
        at: jiff::Timestamp,
    ) -> PoolFuture<'a, ()> {
        Box::pin(async move {
            let at = SystemTime::from(at);
            let mut connection = self.database.get().await?;
            let transaction = connection.transaction().await?;
            // Marked taken and counted in the one transaction, and only the first time: a place that is
            // already taken, or one that was let go of meanwhile, adds nothing.
            let marked = transaction
                .execute(
                    "UPDATE pool_member_places SET taken = true
                     WHERE id = $1::text::uuid AND tenant_id = $2::text::uuid AND NOT taken",
                    &[&place.id, &tenant.as_str()],
                )
                .await?;
            if marked == 1 {
                transaction
                    .execute(
                        &format!(
                            "INSERT INTO pool_member_taken (tenant_id, pool, member, local_day, taken)
                             SELECT tenants.id, $3, $4, {LOCAL_DAY}, 1 FROM tenants
                             WHERE tenants.id = $1::text::uuid
                             ON CONFLICT (tenant_id, pool, member, local_day)
                             DO UPDATE SET taken = pool_member_taken.taken + 1"
                        ),
                        &[&tenant.as_str(), &at, &place.pool, &member(&place.bot)],
                    )
                    .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    fn release<'a>(&'a self, tenant: &'a TenantId, place: &'a Place) -> PoolFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            connection
                .execute(
                    "DELETE FROM pool_member_places
                     WHERE id = $1::text::uuid AND tenant_id = $2::text::uuid",
                    &[&place.id, &tenant.as_str()],
                )
                .await?;
            Ok(())
        })
    }
}
