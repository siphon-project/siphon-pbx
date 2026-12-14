//! The System view's registrations, live calls and blocked sources across every node of a cluster.
//!
//! Each node has a siphon-sip of its own, so each holds its own registrar bindings, its own live calls and its
//! own bans. The operator's console is served by whichever node the request lands on; this module is how that
//! node reads the others and acts on them, over the signed operator fan-out ([`crate::cluster_operator`]).
//!
//! # What is merged, and what is not
//!
//! A reading is one list with every row labelled by the node that holds it ([`Labelled`]), plus the nodes that
//! could not be read ([`Clustered::unreachable`]): **a node that did not answer is named, never left as a
//! silent gap**, and a node whose siphon-sip could not be read is named the same way. An action is not merged.
//! It is carried out on the node that holds the target (a dropped registration, an ended call) or on every
//! node (a lifted block), and the answer is one [`NodeResult`] per node, so an operator can see which took it.
//!
//! A deployment of one node has no other node to ask and answers exactly as before, labelled with its own.
//!
//! # The routes other nodes call
//!
//! Six of them, under `/cluster/operator/system/`, signed under the cluster key and answered `404` to anything
//! that is not another live member, as the live-calls routes are. They are operator-scoped: unlike
//! [`crate::cluster_calls`] they name no organisation, because siphon-sip's registrar, calls and bans belong to
//! the machine.

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, Uri};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::system::sip_admin::{Ban, Binding, Done, LiveCall, SipAdminError};

use crate::AppState;
use crate::cluster_operator::{self, Fanout};
use crate::error::ApiError;
use crate::routes::operator_system::Reading;

// The routes' names after [`cluster_operator::PREFIX`], which is what [`cluster_operator::request`] takes.

/// Where a node is asked for the bindings its siphon-sip holds.
const REGISTRATIONS_ROUTE: &str = "system/registrations";
/// Where a node is asked to drop a registration.
const DROP_ROUTE: &str = "system/registrations/drop";
/// Where a node is asked for the calls its siphon-sip carries.
const CALLS_ROUTE: &str = "system/calls";
/// Where a node is asked to end a call.
const HANG_UP_ROUTE: &str = "system/calls/hangup";
/// Where a node is asked for the sources its siphon-sip blocks.
const BANS_ROUTE: &str = "system/bans";
/// Where a node is asked to lift a block.
const LIFT_ROUTE: &str = "system/bans/lift";

/// One row of a reading, and the node that holds it.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Labelled<T> {
    pub node: String,
    #[serde(flatten)]
    pub row: T,
}

/// A node that contributed nothing to a reading, and why.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct NodeProblem {
    pub node: String,
    pub reason: String,
}

/// A reading across the cluster.
///
/// A superset of [`Reading`]'s three fields, so a client that only knows the single-node shape still reads it:
/// `configured` is false only when no node has siphon-sip's admin API configured, `unavailable` is set only
/// when **no** node could be read, and `value` is every readable node's rows together. `nodes` is every node
/// that was asked, this one first, and `unreachable` is each one that contributed nothing.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Clustered<T> {
    pub configured: bool,
    pub unavailable: Option<String>,
    pub value: Option<Vec<Labelled<T>>>,
    pub nodes: Vec<String>,
    pub unreachable: Vec<NodeProblem>,
}

/// What one node answered to a read: its siphon-sip's reading, or why the node could not be asked.
#[derive(Debug)]
pub struct NodeReading<T> {
    pub node: String,
    pub answer: Result<Reading<Vec<T>>, String>,
}

/// Put every node's answer into one reading, rows labelled, nodes that contributed nothing named.
///
/// Nodes keep the order they are given in. Pure, so every rule of the merge is tested without a network.
pub fn merge<T>(answers: Vec<NodeReading<T>>) -> Clustered<T> {
    let mut nodes = Vec::new();
    let mut rows = Vec::new();
    let mut unreachable = Vec::new();
    let mut any_read = false;
    let mut any_configured = false;
    for NodeReading { node, answer } in answers {
        nodes.push(node.clone());
        match answer {
            Err(reason) => {
                any_configured = true;
                unreachable.push(NodeProblem { node, reason });
            }
            Ok(reading) => match (reading.configured, reading.unavailable, reading.value) {
                (_, _, Some(value)) => {
                    any_configured = true;
                    any_read = true;
                    rows.extend(value.into_iter().map(|row| Labelled {
                        node: node.clone(),
                        row,
                    }));
                }
                (_, Some(reason), None) => {
                    any_configured = true;
                    unreachable.push(NodeProblem {
                        node,
                        reason: format!("its siphon-sip could not be read: {reason}"),
                    });
                }
                (_, None, None) => unreachable.push(NodeProblem {
                    node,
                    reason: "siphon-sip's admin API is not configured on it".to_owned(),
                }),
            },
        }
    }
    let unavailable = (any_configured && !any_read).then(|| {
        unreachable
            .iter()
            .map(|problem| format!("{}: {}", problem.node, problem.reason))
            .collect::<Vec<_>>()
            .join("; ")
    });
    Clustered {
        configured: any_configured,
        unavailable,
        value: any_read.then_some(rows),
        nodes,
        unreachable,
    }
}

/// What an action did on one node.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeOutcome {
    /// siphon-sip on that node carried it out.
    Done,
    /// That node does not hold the target (siphon-sip answered 404): not an error where the target is
    /// somewhere else, and one when it is nowhere.
    NotFound,
    /// The call ended between the list and the button (siphon-sip answered 409).
    Gone,
    /// siphon-sip on that node refused it, or could not be reached by its own node.
    Failed,
    /// The node could not be asked at all.
    NodeUnreachable,
    /// That node has no admin API configured, so it can change nothing on siphon-sip.
    NotConfigured,
}

impl NodeOutcome {
    /// The word the audit entry and the wire use for it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::NotFound => "not_found",
            Self::Gone => "gone",
            Self::Failed => "failed",
            Self::NodeUnreachable => "node_unreachable",
            Self::NotConfigured => "not_configured",
        }
    }
}

/// One node's part of an action.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NodeResult {
    pub node: String,
    pub outcome: NodeOutcome,
    /// What it says, for every outcome but a clean `done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl NodeResult {
    pub fn done(node: &str) -> Self {
        Self {
            node: node.to_owned(),
            outcome: NodeOutcome::Done,
            message: None,
        }
    }

    /// A node that could not be asked.
    pub fn unreachable(node: &str, reason: impl std::fmt::Display) -> Self {
        Self {
            node: node.to_owned(),
            outcome: NodeOutcome::NodeUnreachable,
            message: Some(reason.to_string()),
        }
    }

    /// The same result under another node's name, for the answer a node gave about itself.
    pub fn named(self, node: &str) -> Self {
        Self {
            node: node.to_owned(),
            ..self
        }
    }
}

/// What an action did across the cluster: the action as siphon-sip names it, and one result per node.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ClusterDone {
    #[serde(flatten)]
    pub done: Done,
    pub nodes: Vec<NodeResult>,
}

/// One node's attempt at an action on its own siphon-sip, before it is put into words.
#[derive(Debug)]
pub enum Attempt {
    /// siphon-sip carried it out.
    Done,
    NotConfigured,
    Refused(SipAdminError),
}

impl Attempt {
    /// This attempt as `node`'s result.
    pub fn result(&self, node: &str) -> NodeResult {
        let (outcome, message) = match self {
            Self::Done => return NodeResult::done(node),
            Self::NotConfigured => (
                NodeOutcome::NotConfigured,
                Some("siphon-sip's admin API is not configured on it".to_owned()),
            ),
            Self::Refused(error @ SipAdminError::Refused { status: 404, .. }) => {
                (NodeOutcome::NotFound, Some(error.to_string()))
            }
            Self::Refused(error @ SipAdminError::Refused { status: 409, .. }) => {
                (NodeOutcome::Gone, Some(error.to_string()))
            }
            Self::Refused(error) => (NodeOutcome::Failed, Some(error.to_string())),
        };
        NodeResult {
            node: node.to_owned(),
            outcome,
            message,
        }
    }
}

/// Settle an action's per-node results into one answer: the results when at least one node took it, and an
/// error that names every node's part when none did.
///
/// A target held nowhere is `404` (so it is the same refusal a single node gives), a call that ended
/// meanwhile `409`, a node that could not be asked or refused `502`, and nothing configured `503`. The message
/// carries each node's own words, because "it failed" without the node is the silent gap this exists to avoid.
pub fn settle(done: Done, results: Vec<NodeResult>) -> Result<ClusterDone, ApiError> {
    if results
        .iter()
        .any(|result| result.outcome == NodeOutcome::Done)
    {
        return Ok(ClusterDone {
            done,
            nodes: results,
        });
    }
    let described = results
        .iter()
        .map(|result| match &result.message {
            Some(message) => format!("{}: {message}", result.node),
            None => format!("{}: nothing happened", result.node),
        })
        .collect::<Vec<_>>()
        .join("; ");
    let every = |outcome: NodeOutcome| results.iter().all(|result| result.outcome == outcome);
    let some = |outcome: NodeOutcome| results.iter().any(|result| result.outcome == outcome);
    let (status, code) = if results.is_empty() || every(NodeOutcome::NotConfigured) {
        (StatusCode::SERVICE_UNAVAILABLE, "sip_admin_not_configured")
    } else if some(NodeOutcome::NodeUnreachable) {
        (StatusCode::BAD_GATEWAY, "node_unreachable")
    } else if some(NodeOutcome::Failed) {
        (StatusCode::BAD_GATEWAY, "sip_admin")
    } else if some(NodeOutcome::Gone) {
        (StatusCode::CONFLICT, "gone")
    } else {
        (StatusCode::NOT_FOUND, "not_found")
    };
    Err(ApiError::new(status, code, described))
}

/// The subject of an audit entry for an action that went to several nodes: the target, then what each did, so
/// the one entry says which nodes took it. An action on one node is recorded as its target alone.
pub fn audited_subject(target: &str, results: &[NodeResult]) -> String {
    if results.len() < 2 {
        return target.to_owned();
    }
    let parts: Vec<String> = results
        .iter()
        .map(|result| format!("{}: {}", result.node, result.outcome.as_str()))
        .collect();
    format!("{target} [{}]", parts.join(", "))
}

/// The body of an action sent to another node.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DropBody {
    pub aor: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HangUpBody {
    pub call_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiftBody {
    pub ip: std::net::IpAddr,
}

// What this node does to its own siphon-sip. The same functions answer the operator's request about this node
// and another node's request about it, so the two cannot disagree.

/// The bindings this node's siphon-sip holds.
pub(crate) async fn bindings_here(state: &AppState) -> Reading<Vec<Binding>> {
    match &state.sip_admin {
        Some(admin) => Reading::from(admin.registrations().await),
        None => Reading::not_configured(),
    }
}

/// The calls this node's siphon-sip carries.
pub(crate) async fn calls_here(state: &AppState) -> Reading<Vec<LiveCall>> {
    match &state.sip_admin {
        Some(admin) => Reading::from(admin.calls().await),
        None => Reading::not_configured(),
    }
}

/// The sources this node's siphon-sip blocks.
pub(crate) async fn bans_here(state: &AppState) -> Reading<Vec<Ban>> {
    match &state.sip_admin {
        Some(admin) => Reading::from(admin.bans().await.map(|bans| bans.banned)),
        None => Reading::not_configured(),
    }
}

/// Drop `aor` on this node's siphon-sip.
pub(crate) async fn drop_here(state: &AppState, aor: &str) -> Attempt {
    match &state.sip_admin {
        Some(admin) => match admin.drop_registration(aor).await {
            Ok(_) => Attempt::Done,
            Err(error) => Attempt::Refused(error),
        },
        None => Attempt::NotConfigured,
    }
}

/// End `call_id` on this node's siphon-sip.
pub(crate) async fn hang_up_here(state: &AppState, call_id: &str) -> Attempt {
    match &state.sip_admin {
        Some(admin) => match admin.hang_up(call_id).await {
            Ok(_) => Attempt::Done,
            Err(error) => Attempt::Refused(error),
        },
        None => Attempt::NotConfigured,
    }
}

/// Lift the block on `address` on this node's siphon-sip.
pub(crate) async fn lift_here(state: &AppState, address: std::net::IpAddr) -> Attempt {
    match &state.sip_admin {
        Some(admin) => match admin.unban(address).await {
            Ok(_) => Attempt::Done,
            Err(error) => Attempt::Refused(error),
        },
        None => Attempt::NotConfigured,
    }
}

// The routes another node calls. Each is answered 404 unless another live member signed exactly this request,
// so that to anything else they are routes that are not there.

/// Another node asks for the bindings this one's siphon-sip holds.
pub async fn registrations_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Reading<Vec<Binding>>>, StatusCode> {
    cluster_operator::verify(&state, &headers, "GET", &uri, &[]).await?;
    Ok(Json(bindings_here(&state).await))
}

/// Another node asks this one to drop a registration.
pub async fn drop_registration_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Json<NodeResult>, StatusCode> {
    cluster_operator::verify(&state, &headers, "POST", &uri, &body).await?;
    let request: DropBody = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let node = state.node.to_string();
    Ok(Json(
        drop_here(&state, request.aor.trim()).await.result(&node),
    ))
}

/// Another node asks for the calls this one's siphon-sip carries.
pub async fn calls_listed_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Reading<Vec<LiveCall>>>, StatusCode> {
    cluster_operator::verify(&state, &headers, "GET", &uri, &[]).await?;
    Ok(Json(calls_here(&state).await))
}

/// Another node asks this one to end a call.
pub async fn hang_up_call_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Json<NodeResult>, StatusCode> {
    cluster_operator::verify(&state, &headers, "POST", &uri, &body).await?;
    let request: HangUpBody = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let node = state.node.to_string();
    Ok(Json(
        hang_up_here(&state, request.call_id.trim())
            .await
            .result(&node),
    ))
}

/// Another node asks for the sources this one's siphon-sip blocks.
pub async fn bans_listed_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Json<Reading<Vec<Ban>>>, StatusCode> {
    cluster_operator::verify(&state, &headers, "GET", &uri, &[]).await?;
    Ok(Json(bans_here(&state).await))
}

/// Another node asks this one to lift a block.
pub async fn lift_ban_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> Result<Json<NodeResult>, StatusCode> {
    cluster_operator::verify(&state, &headers, "POST", &uri, &body).await?;
    let request: LiftBody = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let node = state.node.to_string();
    Ok(Json(lift_here(&state, request.ip).await.result(&node)))
}

// Reading and acting across the nodes: this node's own siphon-sip directly, every other live member over the
// operator fan-out.

/// Read one thing from every node: `here` is this node's own reading, and `route` is what the others are asked
/// for. The others are labelled with the node id the fan-out asked, never with a name a node gave itself.
async fn gather<T: DeserializeOwned>(
    state: &AppState,
    route: &'static str,
    here: Reading<Vec<T>>,
) -> Clustered<T> {
    let asked: Fanout<Reading<Vec<T>>> = cluster_operator::fan_out(
        state,
        |_| Some(cluster_operator::request("GET", route, "", Vec::new())),
        |body| serde_json::from_slice(body).map_err(|error| error.to_string()),
    )
    .await;
    let mut others: Vec<NodeReading<T>> = asked
        .answers
        .into_iter()
        .map(|(node, reading)| NodeReading {
            node: node.to_string(),
            answer: Ok(reading),
        })
        .chain(asked.unreachable.into_iter().map(|missing| NodeReading {
            node: missing.node,
            answer: Err(missing.reason),
        }))
        .collect();
    others.sort_by(|first, second| first.node.cmp(&second.node));
    let mut all = vec![NodeReading {
        node: state.node.to_string(),
        answer: Ok(here),
    }];
    all.extend(others);
    merge(all)
}

/// The bindings every node's siphon-sip holds.
pub(crate) async fn registrations(state: &AppState) -> Clustered<Binding> {
    gather(state, REGISTRATIONS_ROUTE, bindings_here(state).await).await
}

/// The calls every node's siphon-sip carries.
pub(crate) async fn calls(state: &AppState) -> Clustered<LiveCall> {
    gather(state, CALLS_ROUTE, calls_here(state).await).await
}

/// The sources every node's siphon-sip blocks.
pub(crate) async fn bans(state: &AppState) -> Clustered<Ban> {
    gather(state, BANS_ROUTE, bans_here(state).await).await
}

/// What an action did: one result per node it was sent to, and this node's own attempt when it was one of them.
pub(crate) struct Acted {
    pub results: Vec<NodeResult>,
    pub local: Option<Attempt>,
}

/// Carry out an action on this node, on another one, or on every one.
///
/// `only` names the node that holds the target. When it is given, only that node is asked, and a name that is
/// not a live member is reported as a node that could not be asked rather than quietly doing nothing. When it
/// is absent the action goes to every node, and each says whether the target was its own.
async fn act<B: Serialize>(
    state: &AppState,
    route: &'static str,
    only: Option<&str>,
    body: &B,
    here: impl std::future::Future<Output = Attempt>,
) -> Acted {
    let own = state.node.to_string();
    let mut results = Vec::new();
    let mut local = None;
    if only.is_none_or(|node| node == own) {
        let attempt = here.await;
        results.push(attempt.result(&own));
        local = Some(attempt);
    }
    if only.is_some_and(|node| node == own) {
        return Acted { results, local };
    }
    let payload = match serde_json::to_vec(body) {
        Ok(payload) => payload,
        Err(error) => {
            tracing::error!(%error, route, "an operator action could not be put on the wire");
            results.push(NodeResult::unreachable(
                only.unwrap_or("the other nodes"),
                "the request could not be encoded",
            ));
            return Acted { results, local };
        }
    };
    let asked: Fanout<NodeResult> = cluster_operator::fan_out(
        state,
        |node| {
            only.is_none_or(|wanted| wanted == node.as_str())
                .then(|| cluster_operator::request("POST", route, "", payload.clone()))
        },
        |answer| serde_json::from_slice(answer).map_err(|error| error.to_string()),
    )
    .await;
    let mut others: Vec<NodeResult> = asked
        .answers
        .into_iter()
        .map(|(node, result)| result.named(node.as_str()))
        .chain(
            asked
                .unreachable
                .iter()
                .filter(|missing| only.is_none_or(|wanted| wanted == missing.node))
                .map(|missing| NodeResult::unreachable(&missing.node, &missing.reason)),
        )
        .collect();
    others.sort_by(|first, second| first.node.cmp(&second.node));
    if let Some(wanted) = only
        && !others.iter().any(|result| result.node == wanted)
    {
        let missing = cluster_operator::not_a_live_member(wanted);
        others.push(NodeResult::unreachable(&missing.node, missing.reason));
    }
    results.extend(others);
    Acted { results, local }
}

/// Drop `aor` on the node that holds it, or on every node when `only` is absent.
pub(crate) async fn drop_registration(state: &AppState, aor: &str, only: Option<&str>) -> Acted {
    act(
        state,
        DROP_ROUTE,
        only,
        &DropBody {
            aor: aor.to_owned(),
        },
        drop_here(state, aor),
    )
    .await
}

/// End `call_id` on the node that carries it, or on every node when `only` is absent.
pub(crate) async fn hang_up(state: &AppState, call_id: &str, only: Option<&str>) -> Acted {
    act(
        state,
        HANG_UP_ROUTE,
        only,
        &HangUpBody {
            call_id: call_id.to_owned(),
        },
        hang_up_here(state, call_id),
    )
    .await
}

/// Lift the block on `address` on every node.
pub(crate) async fn lift(state: &AppState, address: std::net::IpAddr) -> Acted {
    act(
        state,
        LIFT_ROUTE,
        None,
        &LiftBody { ip: address },
        lift_here(state, address),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(aor: &str) -> Binding {
        Binding {
            aor: aor.to_owned(),
            uri: format!("sip:{aor}"),
            expires_remaining: 60,
            transport: None,
            source_addr: None,
            nated: false,
            call_id: None,
        }
    }

    fn read(node: &str, aors: &[&str]) -> NodeReading<Binding> {
        NodeReading {
            node: node.to_owned(),
            answer: Ok(Reading::read(aors.iter().map(|aor| binding(aor)).collect())),
        }
    }

    #[test]
    fn rows_from_every_node_are_merged_and_each_is_labelled_with_its_node() {
        let merged = merge(vec![
            read("node-a", &["sip:201@example.com"]),
            read("node-b", &["sip:202@example.com", "sip:203@example.com"]),
        ]);
        assert!(merged.configured);
        assert_eq!(merged.unavailable, None);
        assert!(merged.unreachable.is_empty());
        assert_eq!(merged.nodes, vec!["node-a", "node-b"]);
        let rows: Vec<(&str, &str)> = merged
            .value
            .as_ref()
            .expect("a value")
            .iter()
            .map(|labelled| (labelled.node.as_str(), labelled.row.aor.as_str()))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("node-a", "sip:201@example.com"),
                ("node-b", "sip:202@example.com"),
                ("node-b", "sip:203@example.com"),
            ]
        );
    }

    #[test]
    fn a_node_that_did_not_answer_is_named_and_the_others_rows_are_still_listed() {
        let merged = merge(vec![
            read("node-a", &["sip:201@example.com"]),
            NodeReading {
                node: "node-b".to_owned(),
                answer: Err("timed out".to_owned()),
            },
        ]);
        assert_eq!(merged.value.as_ref().expect("a value").len(), 1);
        assert_eq!(
            merged.unreachable,
            vec![NodeProblem {
                node: "node-b".to_owned(),
                reason: "timed out".to_owned()
            }]
        );
        assert_eq!(merged.unavailable, None, "one node was read");
    }

    #[test]
    fn a_node_whose_siphon_sip_could_not_be_read_is_named_too() {
        let merged = merge(vec![
            read("node-a", &[]),
            NodeReading {
                node: "node-b".to_owned(),
                answer: Ok(Reading::unavailable("connection refused")),
            },
            NodeReading {
                node: "node-c".to_owned(),
                answer: Ok(Reading::not_configured()),
            },
        ]);
        assert_eq!(
            merged.value,
            Some(Vec::new()),
            "an empty list is a reading, not an absence"
        );
        let named: Vec<&str> = merged
            .unreachable
            .iter()
            .map(|problem| problem.node.as_str())
            .collect();
        assert_eq!(named, vec!["node-b", "node-c"]);
        assert!(merged.unreachable[0].reason.contains("connection refused"));
    }

    #[test]
    fn nothing_readable_is_unavailable_with_every_reason_and_not_an_empty_list() {
        let merged: Clustered<Binding> = merge(vec![NodeReading {
            node: "node-a".to_owned(),
            answer: Err("no route".to_owned()),
        }]);
        assert!(merged.configured);
        assert_eq!(merged.value, None);
        assert_eq!(merged.unavailable.as_deref(), Some("node-a: no route"));
    }

    #[test]
    fn a_cluster_with_no_admin_api_anywhere_reads_as_not_configured() {
        let merged: Clustered<Binding> = merge(vec![NodeReading {
            node: "node-a".to_owned(),
            answer: Ok(Reading::not_configured()),
        }]);
        assert!(!merged.configured);
        assert_eq!(merged.value, None);
        assert_eq!(merged.unavailable, None);
    }

    fn result(node: &str, outcome: NodeOutcome) -> NodeResult {
        NodeResult {
            node: node.to_owned(),
            outcome,
            message: Some(format!("{node} says {outcome:?}")),
        }
    }

    fn ended() -> Done {
        Done::CallEnded {
            call_id: "c1".to_owned(),
        }
    }

    #[test]
    fn an_action_one_node_took_succeeds_and_reports_every_nodes_part() {
        let settled = settle(
            ended(),
            vec![
                result("node-a", NodeOutcome::NotFound),
                NodeResult::done("node-b"),
            ],
        )
        .expect("one node took it");
        assert_eq!(settled.nodes.len(), 2);
        assert_eq!(settled.nodes[1].outcome, NodeOutcome::Done);
    }

    #[test]
    fn an_action_no_node_took_is_an_error_that_names_every_node() {
        for (results, status, code) in [
            (
                vec![
                    result("node-a", NodeOutcome::NotFound),
                    result("node-b", NodeOutcome::NodeUnreachable),
                ],
                StatusCode::BAD_GATEWAY,
                "node_unreachable",
            ),
            (
                vec![
                    result("node-a", NodeOutcome::NotFound),
                    result("node-b", NodeOutcome::NotFound),
                ],
                StatusCode::NOT_FOUND,
                "not_found",
            ),
            (
                vec![
                    result("node-a", NodeOutcome::NotFound),
                    result("node-b", NodeOutcome::Gone),
                ],
                StatusCode::CONFLICT,
                "gone",
            ),
            (
                vec![result("node-a", NodeOutcome::Failed)],
                StatusCode::BAD_GATEWAY,
                "sip_admin",
            ),
            (
                vec![result("node-a", NodeOutcome::NotConfigured)],
                StatusCode::SERVICE_UNAVAILABLE,
                "sip_admin_not_configured",
            ),
        ] {
            let error = settle(ended(), results.clone()).expect_err("nothing took it");
            assert_eq!(error.status(), status);
            assert_eq!(error.code(), code);
            for result in &results {
                assert!(
                    format!("{error:?}").contains(&result.node),
                    "{}: {error:?}",
                    result.node
                );
            }
        }
    }
}
