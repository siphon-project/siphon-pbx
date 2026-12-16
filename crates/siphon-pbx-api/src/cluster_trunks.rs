//! Telling every node that a trunk changed.
//!
//! A trunk saved through one node's API is pushed to that node's siphon-sip at once (see `changed` in
//! `routes/trunks.rs`). Every other node's siphon-sip would otherwise load it only at that node's next
//! heartbeat, about ten seconds later, and in that window a call there cannot use the trunk: a challenge
//! to an in-dialog request from the carrier is refused because the peer is no gateway with credentials yet.
//!
//! So the saving node also asks every other live member, over the signed operator route
//! ([`crate::cluster_operator`]), to take the same three nudges it takes itself. What travels is only "a
//! trunk changed": each node reads the trunks from the shared database, so there is nothing in the request
//! to trust beyond the signature that it came from a member. A node that cannot be reached is logged and
//! catches up at its own next heartbeat, as it did before; the save never waits for the others.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use tracing::warn;

use crate::AppState;
use crate::cluster_operator;

/// The route under [`cluster_operator::PREFIX`] each node answers.
const ROUTE: &str = "trunks/changed";

/// The nudges a trunk write asks of one node: its trunk hosts resolved again, its siphon-sip to re-read the
/// trunks and carriers, and its trunk ownership decided again now. Nudges, so none of them blocks or fails.
pub(crate) fn nudge_here(state: &AppState) {
    state.trunk_hosts.resolve_soon();
    state.provisioning_refresh.refresh_soon();
    state.trunk_ownership.beat_soon();
}

/// Ask every other live member to take the nudges too. Runs in the background, so the write that called it
/// answers without waiting for any node; a node that does not answer is logged by name.
pub(crate) fn announce(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let asked = cluster_operator::fan_out(
            &state,
            |_| Some(cluster_operator::request("POST", ROUTE, "", Vec::new())),
            |_| Ok(()),
        )
        .await;
        for missing in asked.unreachable {
            warn!(
                node = %missing.node,
                reason = %missing.reason,
                "a trunk changed and this node could not tell it; it reads the change at its next heartbeat"
            );
        }
    });
}

/// `POST /cluster/operator/trunks/changed`: another node saved a trunk. Takes the local nudges only, never
/// announces onward, so one write is one round of requests however many nodes there are.
pub async fn changed_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<StatusCode, StatusCode> {
    cluster_operator::verify(&state, &headers, "POST", &uri, &body).await?;
    nudge_here(&state);
    Ok(StatusCode::OK)
}
