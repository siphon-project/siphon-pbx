//! Which node runs the engine for an organisation's queue.
//!
//! Every node used to run its own engine for the same queue, so FIFO order and announced positions held
//! per node only. A queue now has **one owner**: the node whose process holds the lease on
//! `(organisation, queue)` here. A caller who reaches another node keeps their call and their hold music
//! there, and that node drives the owner's engine across the cluster.
//!
//! **The lease is taken in one statement**, never a read followed by a write, the way the agent claims are
//! ([`crate::offer_claims`]): the row is inserted, or updated only when its holder is this process, it has
//! expired, or the process holding it has stopped beating. Two nodes racing for one queue cannot both win,
//! because the second one's update is decided against the row the first one wrote. Expiry is the database's
//! own `now()`, so nodes whose clocks disagree still agree on who owns what.
//!
//! **It is held by a process, and numbered.** The holder is the `instances` row of the process, not its node
//! id: a node that restarted is a new process with an engine that remembers nothing, so it is a new owner.
//! `epoch` goes up by one every time the owner changes, and every message between nodes carries it, so a
//! straggler from a previous owner is recognised and refused instead of acted on.
//!
//! **A running engine renews its lease** ([`QueueLeases::renew`]), and the renewal is exact: it succeeds
//! only for the process and epoch that took the lease, even after it lapsed, as long as nobody took it over
//! meanwhile. When it fails the engine has been replaced and must stop. A clean retirement releases the
//! lease ([`QueueLeases::release`]) by expiring it in place, which keeps the epoch counting up for the next
//! owner.
//!
//! **A rolling upgrade is gated on every live member taking part** ([`QueueLeases::every_member_takes_part`]):
//! a release that does not know about leases keeps running its own engine, and while one is live the others
//! do the same, which is the behaviour (and the stopgap guarding it) of the release before this.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use siphon_pbx_flow::ids::QueueId;

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;
use crate::instances::{self, NodeId};

/// An answer, once it arrives.
pub type LeaseFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Who owns a queue, and for which term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    /// The node whose process owns the queue.
    pub owner: NodeId,
    /// The owner's term: higher for every change of owner.
    pub epoch: u64,
    /// Whether the owner is the process that asked.
    pub mine: bool,
}

/// The queue leases.
///
/// A trait so the queue host is tested without a database; [`DatabaseQueueLeases`] is the real one.
pub trait QueueLeases: Send + Sync + 'static {
    /// The owner of `queue` for `tenant`, taking the lease if it is free (never held, lapsed, or held by a
    /// process that stopped beating). `None` only when the lease changed hands between the attempt and the
    /// read that names the owner, which the caller answers by asking again.
    fn acquire<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        ttl: Duration,
    ) -> LeaseFuture<'a, Option<Lease>>;

    /// Extend this process's lease for `epoch` by `ttl`. `false` when the lease is no longer this
    /// process's at that epoch: someone took it over, and the engine that holds it must stop.
    fn renew<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        epoch: u64,
        ttl: Duration,
    ) -> LeaseFuture<'a, bool>;

    /// Let go of this process's lease for `epoch`, so the next caller to arrive anywhere takes it without
    /// waiting for it to lapse. A lease another process holds is left alone.
    fn release<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        epoch: u64,
    ) -> LeaseFuture<'a, ()>;

    /// Who owns `queue` right now, taking nothing: `None` when nobody does (never held, lapsed, released,
    /// or its holder stopped beating).
    fn current<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
    ) -> LeaseFuture<'a, Option<Lease>>;

    /// Whether every live member of the cluster takes part in leases, and there is at least one.
    fn every_member_takes_part(&self) -> LeaseFuture<'_, bool>;
}

/// The leases, kept in `queue_owner_leases` and held by this process.
#[derive(Clone)]
pub struct DatabaseQueueLeases {
    database: Database,
    /// This process's `instances` row.
    instance: String,
    node: NodeId,
}

impl DatabaseQueueLeases {
    pub fn new(database: Database, instance: String, node: NodeId) -> Self {
        Self {
            database,
            instance,
            node,
        }
    }
}

/// The SQL condition that the lease named `lease` is held by a process that is still beating.
fn holder_is_live(lease: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM instances AS member WHERE member.id = {lease}.owner_instance AND {})",
        instances::is_live("member")
    )
}

fn epoch_of(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl QueueLeases for DatabaseQueueLeases {
    fn acquire<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        ttl: Duration,
    ) -> LeaseFuture<'a, Option<Lease>> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            let taken = connection
                .query_opt(
                    &format!(
                        "INSERT INTO queue_owner_leases AS lease
                             (tenant_id, queue_id, owner_instance, owner_node, epoch, expires_at)
                         VALUES ($1::text::uuid, $2, $3::text::uuid, $4, 1,
                                 now() + make_interval(secs => $5))
                         ON CONFLICT (tenant_id, queue_id) DO UPDATE
                           SET epoch = CASE WHEN lease.owner_instance = excluded.owner_instance
                                                 AND lease.expires_at > now()
                                            THEN lease.epoch ELSE lease.epoch + 1 END,
                               owner_instance = excluded.owner_instance,
                               owner_node = excluded.owner_node,
                               expires_at = excluded.expires_at
                           WHERE lease.owner_instance = excluded.owner_instance
                              OR lease.expires_at <= now()
                              OR NOT {}
                         RETURNING epoch",
                        holder_is_live("lease")
                    ),
                    &[
                        &tenant.as_str(),
                        &queue.as_str(),
                        &self.instance,
                        &self.node.as_str(),
                        &ttl.as_secs_f64(),
                    ],
                )
                .await?;
            if let Some(row) = taken {
                return Ok(Some(Lease {
                    owner: self.node.clone(),
                    epoch: epoch_of(row.get(0)),
                    mine: true,
                }));
            }
            self.current(tenant, queue).await
        })
    }

    fn renew<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        epoch: u64,
        ttl: Duration,
    ) -> LeaseFuture<'a, bool> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            let epoch = i64::try_from(epoch).unwrap_or(i64::MAX);
            let renewed = connection
                .execute(
                    "UPDATE queue_owner_leases
                     SET expires_at = now() + make_interval(secs => $5)
                     WHERE tenant_id = $1::text::uuid AND queue_id = $2
                       AND owner_instance = $3::text::uuid AND epoch = $4",
                    &[
                        &tenant.as_str(),
                        &queue.as_str(),
                        &self.instance,
                        &epoch,
                        &ttl.as_secs_f64(),
                    ],
                )
                .await?;
            Ok(renewed == 1)
        })
    }

    fn release<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        epoch: u64,
    ) -> LeaseFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            let epoch = i64::try_from(epoch).unwrap_or(i64::MAX);
            connection
                .execute(
                    "UPDATE queue_owner_leases SET expires_at = now()
                     WHERE tenant_id = $1::text::uuid AND queue_id = $2
                       AND owner_instance = $3::text::uuid AND epoch = $4",
                    &[&tenant.as_str(), &queue.as_str(), &self.instance, &epoch],
                )
                .await?;
            Ok(())
        })
    }

    fn current<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
    ) -> LeaseFuture<'a, Option<Lease>> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            let row = connection
                .query_opt(
                    &format!(
                        "SELECT lease.owner_node, lease.epoch, lease.owner_instance = $3::text::uuid
                         FROM queue_owner_leases AS lease
                         WHERE lease.tenant_id = $1::text::uuid AND lease.queue_id = $2
                           AND lease.expires_at > now() AND {}",
                        holder_is_live("lease")
                    ),
                    &[&tenant.as_str(), &queue.as_str(), &self.instance],
                )
                .await?;
            row.map(|row| {
                let owner: String = row.get(0);
                Ok(Lease {
                    owner: NodeId::parse(&owner)
                        .map_err(|error| crate::error::Error::Invalid(error.to_string()))?,
                    epoch: epoch_of(row.get(1)),
                    mine: row.get(2),
                })
            })
            .transpose()
        })
    }

    fn every_member_takes_part(&self) -> LeaseFuture<'_, bool> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            let row = connection
                .query_one(
                    &format!(
                        "SELECT count(*) > 0 AND bool_and(instances.queue_owner)
                         FROM instances WHERE {}",
                        instances::is_live("instances")
                    ),
                    &[],
                )
                .await?;
            Ok(row.get::<_, Option<bool>>(0).unwrap_or(false))
        })
    }
}
