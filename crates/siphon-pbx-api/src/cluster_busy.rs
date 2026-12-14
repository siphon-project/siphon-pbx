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
use crate::cluster_calls::gather;

/// Which extensions are on a call or held anywhere in the cluster.
pub struct ClusterBusyView {
    state: AppState,
    claims: Arc<dyn OfferClaims>,
}

impl ClusterBusyView {
    pub fn new(state: AppState, claims: Arc<dyn OfferClaims>) -> Self {
        Self { state, claims }
    }
}

impl ClusterBusy for ClusterBusyView {
    fn busy<'a>(&'a self, tenant: &'a TenantId, extensions: &'a [String]) -> BusyFuture<'a> {
        Box::pin(async move {
            let gathered = gather(&self.state, tenant).await;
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
