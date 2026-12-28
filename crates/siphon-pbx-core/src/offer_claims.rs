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
//!
//! **A row says what it is for** ([`ClaimKind`]): an offer ([`OfferClaims::claim`]) or a wrap-up
//! ([`OfferClaims::hold`]). Whether an agent may be claimed does not depend on it; the queue status reads it to
//! tell an agent who is ringing from one who is wrapping up.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;
use crate::instances::NodeId;

/// What a claim on an agent is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimKind {
    /// The agent is being offered a queue caller.
    Offered,
    /// The agent is wrapping up after a queue call.
    WrapUp,
}

impl ClaimKind {
    /// The value kept in `queue_agent_claims.kind`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offered => "offered",
            Self::WrapUp => "wrap_up",
        }
    }

    /// Read back what [`ClaimKind::as_str`] wrote. The column's check admits nothing else.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "offered" => Some(Self::Offered),
            "wrap_up" => Some(Self::WrapUp),
            _ => None,
        }
    }
}

/// An unexpired claim on an agent, by anybody.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub extension: String,
    pub kind: ClaimKind,
    pub until: jiff::Timestamp,
}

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

    /// Which of `extensions` are claimed or held right now by anybody, what for, and until when.
    fn holds<'a>(
        &'a self,
        tenant: &'a TenantId,
        extensions: &'a [String],
    ) -> ClaimFuture<'a, Vec<Hold>>;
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
                    "INSERT INTO queue_agent_claims (tenant_id, extension, claimed_by, expires_at, kind)
                     VALUES ($1::text::uuid, $2, $3, now() + make_interval(secs => $4), 'offered')
                     ON CONFLICT (tenant_id, extension) DO UPDATE
                       SET claimed_by = excluded.claimed_by, expires_at = excluded.expires_at,
                           kind = excluded.kind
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
                    // A hold that does not outlast the claim already there leaves that claim's kind: the row
                    // still ends when that claim does, so it still is what that claim was.
                    "INSERT INTO queue_agent_claims (tenant_id, extension, claimed_by, expires_at, kind)
                     VALUES ($1::text::uuid, $2, $3, now() + make_interval(secs => $4), 'wrap_up')
                     ON CONFLICT (tenant_id, extension) DO UPDATE
                       SET claimed_by = excluded.claimed_by,
                           kind = CASE WHEN excluded.expires_at >= queue_agent_claims.expires_at
                                       THEN excluded.kind ELSE queue_agent_claims.kind END,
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
    ) -> ClaimFuture<'a, Vec<Hold>> {
        Box::pin(async move {
            let connection = self.database.get().await?;
            let rows = connection
                .query(
                    "SELECT extension, expires_at, kind FROM queue_agent_claims
                     WHERE tenant_id = $1::text::uuid AND extension = ANY($2) AND expires_at > now()",
                    &[&tenant.as_str(), &extensions],
                )
                .await?;
            rows.iter()
                .map(|row| {
                    let extension: String = row.get(0);
                    let kind: String = row.get(2);
                    // The column's check admits only the two; anything else is a schema this release does
                    // not know. The agent is still held (the claim is what keeps them from being rung), and
                    // only what the hold is for is guessed.
                    let kind = ClaimKind::parse(&kind).unwrap_or_else(|| {
                        tracing::error!(
                            organisation = %tenant,
                            extension,
                            kind,
                            "an agent's claim is of a kind this release does not know; read as an offer"
                        );
                        ClaimKind::Offered
                    });
                    Ok(Hold {
                        extension,
                        kind,
                        until: crate::time::timestamp(row.get::<_, std::time::SystemTime>(1))?,
                    })
                })
                .collect()
        })
    }
}
