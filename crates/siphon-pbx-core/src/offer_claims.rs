//! A short-lived claim on an agent, in Postgres, so two nodes never ring one agent twice.
//!
//! Every node runs its own queue engine for an organisation's queue, and the engines share no state: two
//! callers waiting on different nodes were both offered the same free agent. Before a node rings an agent it
//! takes a claim here, and the claim is **one statement**, never a read followed by a write: the row for
//! `(organisation, extension)` is inserted, or updated only when its holder is this node or it has expired,
//! and the statement returns a row only when this node ended up holding it. Two nodes racing for one agent
//! cannot both win, because the second one's update is decided against the row the first one wrote.
//!
//! An expired claim of a holder that died is simply taken over: nothing sweeps a row, and there is at most
//! one per extension.
//!
//! **The same row carries an agent's wrap-up across nodes.** The queue call an agent was on ended on the
//! node that carried it, and only that node's engine knows to leave the agent alone afterwards. That node
//! writes a hold lasting the queue's wrap-up ([`OfferClaims::hold`]); no other node can claim the agent until
//! it passes, and [`OfferClaims::holds`] is how the cluster-wide busy view ([`crate::cluster_busy`]) reads it.
//!
//! Expiry is the database's own `now()`: a claim is compared against one clock, whichever node wrote it.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;
use crate::instances::NodeId;

/// An answer, once it arrives.
pub type ClaimFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// The agents' claims.
///
/// A trait so the queue host is tested without a database; [`DatabaseOfferClaims`] is the real one.
pub trait OfferClaims: Send + Sync + 'static {
    /// Claim `extension` for `ttl`. `true` when this node holds the claim afterwards (it took a free or
    /// expired one, or already held it), `false` when another node holds an unexpired one.
    fn claim<'a>(
        &'a self,
        tenant: &'a TenantId,
        extension: &'a str,
        ttl: Duration,
    ) -> ClaimFuture<'a, bool>;

    /// Let go of this node's claim on `extension`. A claim another node holds is left alone.
    fn release<'a>(&'a self, tenant: &'a TenantId, extension: &'a str) -> ClaimFuture<'a, ()>;

    /// Hold `extension` for `duration` from now: an agent's wrap-up. Never shortens a hold already there.
    fn hold<'a>(
        &'a self,
        tenant: &'a TenantId,
        extension: &'a str,
        duration: Duration,
    ) -> ClaimFuture<'a, ()>;

    /// Which of `extensions` are claimed or held right now by anybody, and until when.
    fn holds<'a>(
        &'a self,
        tenant: &'a TenantId,
        extensions: &'a [String],
    ) -> ClaimFuture<'a, Vec<(String, jiff::Timestamp)>>;
}

/// The claims, kept in `queue_agent_claims` and held under this process's node id.
#[derive(Clone)]
pub struct DatabaseOfferClaims {
    database: Database,
    node: NodeId,
}

impl DatabaseOfferClaims {
    pub fn new(database: Database, node: NodeId) -> Self {
        Self { database, node }
    }
}

impl OfferClaims for DatabaseOfferClaims {
    fn claim<'a>(
        &'a self,
        tenant: &'a TenantId,
        extension: &'a str,
        ttl: Duration,
    ) -> ClaimFuture<'a, bool> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            let row = connection
                .query_opt(
                    "INSERT INTO queue_agent_claims (tenant_id, extension, claimed_by, expires_at)
                     VALUES ($1::text::uuid, $2, $3, now() + make_interval(secs => $4))
                     ON CONFLICT (tenant_id, extension) DO UPDATE
                       SET claimed_by = excluded.claimed_by, expires_at = excluded.expires_at
                       WHERE queue_agent_claims.expires_at <= now()
                          OR queue_agent_claims.claimed_by = excluded.claimed_by
                     RETURNING claimed_by",
                    &[
                        &tenant.as_str(),
                        &extension,
                        &self.node.as_str(),
                        &ttl.as_secs_f64(),
                    ],
                )
                .await?;
            Ok(row.is_some())
        })
    }

    fn release<'a>(&'a self, tenant: &'a TenantId, extension: &'a str) -> ClaimFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            connection
                .execute(
                    "DELETE FROM queue_agent_claims
                     WHERE tenant_id = $1::text::uuid AND extension = $2 AND claimed_by = $3",
                    &[&tenant.as_str(), &extension, &self.node.as_str()],
                )
                .await?;
            Ok(())
        })
    }

    fn hold<'a>(
        &'a self,
        tenant: &'a TenantId,
        extension: &'a str,
        duration: Duration,
    ) -> ClaimFuture<'a, ()> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            connection
                .execute(
                    "INSERT INTO queue_agent_claims (tenant_id, extension, claimed_by, expires_at)
                     VALUES ($1::text::uuid, $2, $3, now() + make_interval(secs => $4))
                     ON CONFLICT (tenant_id, extension) DO UPDATE
                       SET claimed_by = excluded.claimed_by,
                           expires_at = GREATEST(queue_agent_claims.expires_at, excluded.expires_at)",
                    &[
                        &tenant.as_str(),
                        &extension,
                        &self.node.as_str(),
                        &duration.as_secs_f64(),
                    ],
                )
                .await?;
            Ok(())
        })
    }

    fn holds<'a>(
        &'a self,
        tenant: &'a TenantId,
        extensions: &'a [String],
    ) -> ClaimFuture<'a, Vec<(String, jiff::Timestamp)>> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            let rows = connection
                .query(
                    "SELECT extension, expires_at FROM queue_agent_claims
                     WHERE tenant_id = $1::text::uuid AND extension = ANY($2) AND expires_at > now()",
                    &[&tenant.as_str(), &extensions],
                )
                .await?;
            rows.iter()
                .map(|row| {
                    Ok((
                        row.get::<_, String>(0),
                        crate::time::timestamp(row.get::<_, std::time::SystemTime>(1))?,
                    ))
                })
                .collect()
        })
    }
}
