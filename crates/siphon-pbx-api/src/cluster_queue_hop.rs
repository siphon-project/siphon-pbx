//! The signed requests between the owner of a queue and the nodes whose callers wait in it.
//!
//! The queue host in the control crate speaks [`QueueTransport`] and [`QueueEndpoint`] and knows nothing of
//! HTTP; this is the wire under them. It goes over the same signed cluster request the live-calls fan-out
//! uses ([`crate::cluster_calls`]): every message is a `POST` whose MAC covers the method, the target and the
//! body, from a live member other than this one, so nothing here trusts an address.
//!
//! Two routes, one per direction. `/cluster/queues/owner` is a node asking the owner of a queue something
//! ([`OwnerRequest`]); a join is answered `200` with the caller's place, anything else `204`.
//! `/cluster/queues/caller` is the owner asking a node to do something for one of its callers
//! ([`CallerPush`]), answered `204`. **`409` says the receiver is not the one the message was for** (not the
//! owner in that term, or no caller of that name waiting here), which the sender reads as "ask again where
//! the queue is owned now".

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde::Serialize;
use siphon_pbx_core::TenantId;
use siphon_pbx_core::instances::NodeId;
use siphon_pbx_core::queue_hop::{
    CallerPush, Envelope, HopError, HopFuture, JoinGranted, OwnerRequest, QueueTransport,
};
use siphon_pbx_flow::ids::QueueId;

use crate::AppState;
use crate::cluster_calls::{ask, from_a_node, peers};

/// Where a node asks the owner of a queue something.
const OWNER_TARGET: &str = "/cluster/queues/owner";
/// Where the owner asks a node to do something for one of its callers.
const CALLER_TARGET: &str = "/cluster/queues/caller";

/// How long one node may take to answer. Each is handed to a task's mailbox and answered.
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// The most one message may weigh: an offer to a long list of agents is the largest, and is far below this.
const MAX_BODY_BYTES: usize = 64 * 1024;

/// What the queue host sends other nodes through: the signed request, to the node's cluster address.
#[derive(Clone)]
pub struct ClusterQueueTransport {
    state: AppState,
}

impl ClusterQueueTransport {
    pub fn new(state: AppState) -> Self {
        Self { state }
    }

    async fn post<T: Serialize + Sync>(
        &self,
        node: &NodeId,
        target: &str,
        message: &T,
    ) -> Result<siphon_pbx_core::https::Response, HopError> {
        let Some(peers) = peers(&self.state).await else {
            return Err(HopError::Unreachable(
                "this node has no cluster address, or the members could not be read".to_owned(),
            ));
        };
        let body = serde_json::to_vec(message).map_err(|error| {
            HopError::Unreachable(format!("the message could not be written: {error}"))
        })?;
        ask(&self.state, &peers, node, "POST", target, body, DEADLINE)
            .await
            .map_err(HopError::Unreachable)
    }
}

impl QueueTransport for ClusterQueueTransport {
    fn ask_owner<'a>(
        &'a self,
        node: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        request: OwnerRequest,
    ) -> HopFuture<'a, Option<JoinGranted>> {
        Box::pin(async move {
            let response = self
                .post(
                    node,
                    OWNER_TARGET,
                    &Envelope {
                        tenant: tenant.clone(),
                        queue: queue.clone(),
                        body: request,
                    },
                )
                .await?;
            match response.status {
                200 => serde_json::from_slice::<JoinGranted>(&response.body)
                    .map(Some)
                    .map_err(|error| {
                        HopError::Unreachable(format!("the owner's answer is not a place: {error}"))
                    }),
                204 => Ok(None),
                409 => Err(HopError::NotOwner),
                status => Err(HopError::Unreachable(format!(
                    "node {node} answered {status}"
                ))),
            }
        })
    }

    fn push_to_caller<'a>(
        &'a self,
        node: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        push: CallerPush,
    ) -> HopFuture<'a, ()> {
        Box::pin(async move {
            let response = self
                .post(
                    node,
                    CALLER_TARGET,
                    &Envelope {
                        tenant: tenant.clone(),
                        queue: queue.clone(),
                        body: push,
                    },
                )
                .await?;
            match response.status {
                204 => Ok(()),
                409 => Err(HopError::NotOwner),
                status => Err(HopError::Unreachable(format!(
                    "node {node} answered {status}"
                ))),
            }
        })
    }
}

/// The two routes, with a body limit that fits a queue message rather than the small one of the others.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(OWNER_TARGET, post(owner_here))
        .route(CALLER_TARGET, post(caller_here))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// Another node asks this one, as the owner of a queue, something about it.
async fn owner_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, StatusCode> {
    let from = from_a_node(&state, &headers, "POST", OWNER_TARGET, &body).await?;
    let envelope: Envelope<OwnerRequest> =
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    match state
        .queue_endpoint
        .owner_request(&from, &envelope.tenant, &envelope.queue, envelope.body)
        .await
    {
        Ok(Some(granted)) => Ok(axum::Json(granted).into_response()),
        Ok(None) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(error) => Err(refusal(&from, &error)),
    }
}

/// The owner of a queue, which is another node, asks this one to do something for one of its callers.
async fn caller_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    let from = from_a_node(&state, &headers, "POST", CALLER_TARGET, &body).await?;
    let envelope: Envelope<CallerPush> =
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    state
        .queue_endpoint
        .caller_push(&from, &envelope.tenant, &envelope.queue, envelope.body)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|error| refusal(&from, &error))
}

/// What a refused message is answered with. `409` is "not for me", which the sender acts on; anything else
/// is this node's own trouble.
fn refusal(from: &NodeId, error: &HopError) -> StatusCode {
    match error {
        HopError::NotOwner => StatusCode::CONFLICT,
        HopError::Unreachable(reason) => {
            tracing::error!(%from, %reason, "a message about a queue could not be handled here");
            StatusCode::BAD_GATEWAY
        }
    }
}
