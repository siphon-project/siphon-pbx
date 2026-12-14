//! The cluster-wide busy view, answered from the live-calls fan-out and the offer claims.
//!
//! [`siphon_pbx_core::cluster_busy::ClusterBusy`] is what the queue engines (and, later, anything that reads
//! an extension's availability) ask; this is the implementation that can reach the other nodes, which only
//! the API has the state for ([`crate::cluster_calls::gather`]). The process builds it once the API's state
//! exists and puts it in the slot the call side reads.

use std::sync::Arc;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::cluster_busy::{BusyFuture, ClusterBusy, ClusterBusyReport, busy_extensions};
use siphon_pbx_core::offer_claims::OfferClaims;

use crate::AppState;
use crate::cluster_calls::{Clock, DeadPeers, gather_remembering, monotonic_clock};

/// Which extensions are on a call or held anywhere in the cluster.
pub struct ClusterBusyView {
    state: AppState,
    claims: Arc<dyn OfferClaims>,
    /// The nodes that failed to answer lately. It lives here, not in the live-calls fan-out, so the listing
    /// people read keeps asking every node, while the queues, which ask before every offer and retry for every
    /// waiting caller, do not wait out a dead node's deadline each time. The offer claim stays the guard.
    dead: DeadPeers,
}

impl ClusterBusyView {
    pub fn new(state: AppState, claims: Arc<dyn OfferClaims>) -> Self {
        Self::with_clock(state, claims, monotonic_clock())
    }

    /// As [`ClusterBusyView::new`], reading time from `clock`.
    pub fn with_clock(state: AppState, claims: Arc<dyn OfferClaims>, clock: Clock) -> Self {
        Self {
            state,
            claims,
            dead: DeadPeers::new(clock),
        }
    }
}

impl ClusterBusy for ClusterBusyView {
    fn busy<'a>(&'a self, tenant: &'a TenantId, extensions: &'a [String]) -> BusyFuture<'a> {
        Box::pin(async move {
            let gathered = gather_remembering(&self.state, tenant, Some(&self.dead)).await;
            let holds = match self.claims.holds(tenant, extensions).await {
                Ok(holds) => holds,
                Err(error) => {
                    // The claim itself is the guard against ringing an agent twice, so a read of holds that
                    // fails costs the wrap-up check only.
                    tracing::error!(
                        organisation = %tenant,
                        %error,
                        "the agents held by other nodes could not be read"
                    );
                    Vec::new()
                }
            };
            ClusterBusyReport {
                busy: busy_extensions(&gathered.calls, &holds, extensions),
                unreachable: gathered.unreachable,
            }
        })
    }
}
