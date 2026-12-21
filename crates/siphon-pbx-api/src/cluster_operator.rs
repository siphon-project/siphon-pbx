//! Asking the other nodes about something that belongs to the operator, not to an organisation.
//!
//! [`crate::cluster_calls`] and [`crate::cluster_queues`] ask on behalf of one organisation: every request
//! names it, and the node that answers answers for it. The operator's System pages are machine-wide, so
//! there is no organisation to name. This is the same mechanism with that left out, built once so every
//! operator page that has to cover the whole cluster asks the same way and is refused the same way:
//!
//! * **Asking** ([`fan_out`]): the request is signed under the cluster key
//!   ([`siphon_pbx_core::cluster_request`]) over exactly its method, path and query, and body, and sent to
//!   every other live member inside the cluster network at the address it registered, so a member without
//!   one is reported and not sent anything. It is the [`crate::cluster_calls::ask_others`] fan-out: a node
//!   that failed to answer lately is remembered for [`crate::cluster_calls::DEAD_PEER_WINDOW`] and not asked
//!   again, and is still **named**.
//! * **Answering** ([`verify`]): every route under [`PREFIX`] begins by calling it. Anything that is not a
//!   signature by another live member over exactly this request is answered `404`, as a route that is not
//!   there, so a browser, a scanner or this node's own key cannot read or change what these routes serve.
//!
//! The routes live outside `/api/v1` and every session gate, on the cluster listener and the main one
//! alike (see `cluster_calls_router` in `lib.rs`): what calls them is a node, not a browser.

use axum::http::{HeaderMap, StatusCode, Uri};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::instances::NodeId;

use crate::AppState;
use crate::cluster_calls::{DeadPeers, PeerRequest, ask_others, peers};

/// Where every operator-scoped cluster route is mounted. A handler's route is `{PREFIX}/<name>`.
pub(crate) const PREFIX: &str = "/cluster/operator";

/// How long one node may take to answer, unless a caller says otherwise: a read of memory or of a loopback
/// admin API.
pub(crate) const DEADLINE: std::time::Duration = std::time::Duration::from_secs(4);

/// The most of an answer read from one node, unless a caller says otherwise.
pub(crate) const MAX_ANSWER_BYTES: usize = 8 * 1024 * 1024;

/// A node that could not be asked, or did not answer, and why. Shown to the operator rather than left as a
/// gap: a page that covers the cluster and silently covers less is worse than one that says so.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Unreachable {
    pub node: String,
    pub reason: String,
}

/// What asking the other live members produced.
pub(crate) struct Fanout<T> {
    /// Each member that answered, with its answer decoded.
    pub answers: Vec<(NodeId, T)>,
    /// Each that did not.
    pub unreachable: Vec<Unreachable>,
}

/// A request a node answers under [`PREFIX`]: `method` (`GET` or `POST`), `route` the handler's name,
/// `query` already encoded (no leading `?`, may be empty), and the JSON `body` (empty for a `GET`).
pub(crate) fn request(
    method: &'static str,
    route: &str,
    query: &str,
    body: Vec<u8>,
) -> PeerRequest {
    let target = if query.is_empty() {
        format!("{PREFIX}/{route}")
    } else {
        format!("{PREFIX}/{route}?{query}")
    };
    PeerRequest {
        method,
        target,
        body,
    }
}

/// Ask every other live member `request_for(node)` and decode each `200` body with `decode`.
///
/// Empty on a node with no cluster address (a single node asks nobody). `dead` is the caller's memory of
/// nodes that failed lately; pass [`AppState::operator_dead_peers`] so every operator page shares it.
/// Sequential, one deadline per node at most.
pub(crate) async fn fan_out<T>(
    state: &AppState,
    request_for: impl Fn(&NodeId) -> Option<PeerRequest>,
    decode: impl Fn(&[u8]) -> Result<T, String>,
) -> Fanout<T> {
    fan_out_within(state, request_for, DEADLINE, MAX_ANSWER_BYTES, decode).await
}

/// [`fan_out`] with the deadline and answer ceiling the caller needs.
pub(crate) async fn fan_out_within<T>(
    state: &AppState,
    request_for: impl Fn(&NodeId) -> Option<PeerRequest>,
    deadline: std::time::Duration,
    max_answer_bytes: usize,
    decode: impl Fn(&[u8]) -> Result<T, String>,
) -> Fanout<T> {
    let Some(peers) = peers(state).await else {
        return Fanout {
            answers: Vec::new(),
            unreachable: Vec::new(),
        };
    };
    let dead: &DeadPeers = &state.operator_dead_peers;
    let asked = ask_others(
        state,
        &peers,
        Some(dead),
        request_for,
        deadline,
        max_answer_bytes,
        decode,
    )
    .await;
    Fanout {
        answers: asked.answers,
        unreachable: asked
            .unreachable
            .into_iter()
            .map(|(node, reason)| Unreachable { node, reason })
            .collect(),
    }
}

/// The unreachable entry for a node a reader named that is not a live member at all.
pub(crate) fn not_a_live_member(node: &str) -> Unreachable {
    Unreachable {
        node: node.to_owned(),
        reason: "it is not a live member of the cluster".to_owned(),
    }
}

/// Whether a request under [`PREFIX`] came from another live member and is signed over exactly this method,
/// path and query, and body. `Err` is the status to answer with: `404` for everything that is not a node's
/// request, `503` when the member list could not be read to check.
pub(crate) async fn verify(
    state: &AppState,
    headers: &HeaderMap,
    method: &str,
    uri: &Uri,
    body: &[u8],
) -> Result<(), StatusCode> {
    let target = uri
        .path_and_query()
        .map_or_else(|| uri.path(), |target| target.as_str());
    crate::cluster_calls::from_a_node(state, headers, method, target, body)
        .await
        .map(|_| ())
}
