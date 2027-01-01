//! The live-calls view across nodes: asking the other nodes what they carry, and asking the owning node to
//! end a call.
//!
//! Each node's calls live in that node's own call actors ([`siphon_pbx_core::live_call_registry`]), so there
//! is nothing in the database to read them from and nothing stale to filter out: this node asks every other
//! live member, at the cluster address it registered, the way [`siphon_pbx_core::session_forwarding`] hands a
//! bot's request to the node that holds its session. What differs is the trust. A forwarded bot request
//! carries the bot's own credential, so it needs no signature of its own; these carry nothing the receiving
//! node can check, so each is signed under a key only the nodes hold ([`siphon_pbx_core::cluster_request`]).
//! The receiving node then answers for the organisation the signed request names, which the sending node
//! already authenticated.
//!
//! Only a **live member inside the cluster network** is ever sent anything, by the same rule the voice
//! forwarding follows ([`siphon_pbx_core::session_forwarding::Forwarding::target`]). A node that does not
//! answer is reported, not skipped silently.

use std::future::Future;
use std::pin::Pin;
use std::task::Poll;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::call_history::Lookup;
use siphon_pbx_core::cluster_request::{self, RequestKey};
use siphon_pbx_core::https;
use siphon_pbx_core::instances::{self, Instance, NodeId};
use siphon_pbx_core::live_call_registry::{
    EndError, LiveCall, TranslationError, TranslationLanguages, TranslationRefusal,
};
use siphon_pbx_core::transfer_relay::{
    RelayError, RelayFuture, TransferAnswer, TransferAsk, TransferRelay,
};

use crate::AppState;

/// Where a node lists the calls it carries for an organisation.
const LIST_TARGET: &str = "/cluster/calls/live";
/// Where a node is asked for the history of one call it carries.
const HISTORY_TARGET: &str = "/cluster/calls/live/history";
/// Where a node is asked to end one.
const END_TARGET: &str = "/cluster/calls/live/end";
/// Where a node is asked to switch a call's translation on or off.
const TRANSLATE_TARGET: &str = "/cluster/calls/live/translation";

/// Where a node is asked to judge and carry out a transfer a phone on the asking node requested.
const TRANSFER_TARGET: &str = "/cluster/calls/live/transfer";

/// How long one node may take to answer. A list is a read of memory, and an end is one control-plane verb.
const LIST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);
const END_DEADLINE: std::time::Duration = std::time::Duration::from_secs(
    siphon_pbx_core::live_call_registry::END_ANSWER_DEADLINE.as_secs() + 3,
);
const TRANSLATE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(
    siphon_pbx_core::live_call_registry::TRANSLATION_ANSWER_DEADLINE.as_secs() + 3,
);
/// A transfer is answered when it has come to an end: the target's ring is part of it.
const TRANSFER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(
    siphon_pbx_core::live_call_registry::TRANSFER_ANSWER_DEADLINE.as_secs() + 3,
);
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

/// Every node's calls for one organisation.
#[derive(Debug, Default)]
pub struct Gathered {
    pub calls: Vec<LiveCall>,
    /// Members that did not answer.
    pub unreachable: Vec<String>,
}

/// Which call a node is asked the history of.
#[derive(Debug, Serialize, Deserialize)]
struct HistoryBody {
    tenant: TenantId,
    #[serde(default)]
    sip_call_id: Option<String>,
    #[serde(default)]
    call_id: Option<String>,
}

impl HistoryBody {
    fn of(tenant: &TenantId, lookup: &Lookup) -> Self {
        let (sip_call_id, call_id) = match lookup {
            Lookup::SipCallId(id) => (Some(id.clone()), None),
            Lookup::CallId(id) => (None, Some(id.clone())),
        };
        Self {
            tenant: tenant.clone(),
            sip_call_id,
            call_id,
        }
    }

    fn lookup(&self) -> Option<Lookup> {
        match (&self.sip_call_id, &self.call_id) {
            (Some(id), None) => Some(Lookup::SipCallId(id.clone())),
            (None, Some(id)) => Some(Lookup::CallId(id.clone())),
            _ => None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct EndBody {
    tenant: TenantId,
    id: String,
    by: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct TranslateBody {
    tenant: TenantId,
    id: String,
    by: String,
    on: bool,
    #[serde(default)]
    languages: TranslationLanguages,
}

/// What a node answers when it refused to switch a translation: the refusal itself, so the node that was asked
/// can answer its own caller exactly as the owning node would have.
#[derive(Debug, Serialize, Deserialize)]
struct RefusedBody {
    refusal: TranslationRefusal,
}

#[derive(Debug, Serialize, Deserialize)]
struct FailedBody {
    reason: String,
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

/// What reaching the other nodes takes, when this node is one of several: its forwarding rules, the key
/// requests are signed under, and who the live members are. `None` on a node with no cluster address, which
/// asks nobody.
pub(crate) struct Peers {
    key: RequestKey,
    members: Vec<Instance>,
}

pub(crate) async fn peers(state: &AppState) -> Option<Peers> {
    try_peers(state).await.ok().flatten()
}

/// [`peers`], telling a node that has nobody to ask (`Ok(None)`: no cluster address or no key, a single node)
/// from one that could not find out who the live members are (`Err`), so a caller that reports completeness
/// can say it did not hear from everyone.
pub(crate) async fn try_peers(state: &AppState) -> Result<Option<Peers>, MembersUnreadable> {
    if state.voice_forwarding.as_deref().is_none() {
        return Ok(None);
    }
    let Some(master) = state.master_key.as_deref() else {
        return Ok(None);
    };
    match instances::live(&state.database).await {
        Ok(members) => Ok(Some(Peers {
            key: RequestKey::derive(master),
            members,
        })),
        Err(error) => {
            tracing::error!(%error, "the live members could not be read, so only this node's calls are listed");
            Err(MembersUnreadable)
        }
    }
}

/// The live members of the cluster could not be read, so the other nodes were not asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MembersUnreadable;

/// Ask `node` for something and return what it answered, or why it could not be asked.
pub(crate) async fn ask(
    state: &AppState,
    peers: &Peers,
    node: &NodeId,
    method: &'static str,
    target: &str,
    body: Vec<u8>,
    deadline: std::time::Duration,
) -> Result<https::Response, String> {
    ask_up_to(
        state,
        peers,
        node,
        method,
        target,
        body,
        deadline,
        MAX_RESPONSE_BYTES,
    )
    .await
}

/// [`ask`], reading up to `max_response_bytes` of the answer for a caller whose answers are larger than a
/// list of calls.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn ask_up_to(
    state: &AppState,
    peers: &Peers,
    node: &NodeId,
    method: &'static str,
    target: &str,
    body: Vec<u8>,
    deadline: std::time::Duration,
    max_response_bytes: usize,
) -> Result<https::Response, String> {
    let forwarding = state
        .voice_forwarding
        .as_deref()
        .ok_or_else(|| "this node has no cluster address".to_owned())?;
    let address = forwarding
        .target(node, &peers.members)
        .map_err(|reason| reason.to_string())?;
    let signature = peers
        .key
        .sign(forwarding.node(), method, target, &body, now())
        .map_err(|error| error.to_string())?;
    let url = format!("http://{address}{target}");
    let request = match method {
        "GET" => https::Request::get(&url),
        _ => https::Request::post(&url, "application/json", body),
    }
    .and_then(|request| request.secret_header("x-siphon-cluster-request", &signature))
    .map(https::Request::on_the_cluster_network)
    .map_err(|error| error.to_string())?;
    https::send(
        request,
        https::Limits {
            deadline,
            max_response_bytes,
        },
    )
    .await
    .map_err(|error| error.to_string())
}

/// The other live members' node ids, each once.
pub(crate) fn others(state: &AppState, peers: &Peers) -> Vec<NodeId> {
    let mut nodes: Vec<NodeId> = Vec::new();
    for member in &peers.members {
        let Ok(node) = NodeId::parse(&member.node_id) else {
            continue;
        };
        if node != state.node && !nodes.contains(&node) {
            nodes.push(node);
        }
    }
    nodes
}

/// How long a node that failed to answer is left unasked by a caller that remembers it.
pub const DEAD_PEER_WINDOW: std::time::Duration = std::time::Duration::from_secs(15);

/// A reading of time as the length since some fixed start, which a test moves by hand.
pub type Clock = std::sync::Arc<dyn Fn() -> std::time::Duration + Send + Sync>;

/// A clock that starts at zero when it is made and follows the machine's monotonic time.
pub fn monotonic_clock() -> Clock {
    let start = std::time::Instant::now();
    std::sync::Arc::new(move || start.elapsed())
}

/// The nodes that failed to answer a list lately, so a caller that asks on every offer does not wait out the
/// deadline for the same dead node each time.
///
/// A node is remembered for `DEAD_PEER_WINDOW` after it fails (timeout, connection error, a status other than
/// 200, a body that cannot be read) and forgotten the moment it answers. The memory belongs to the caller, not
/// to `gather`: the live-calls listing that people read keeps asking every node and naming the ones that do
/// not answer.
pub struct DeadPeers {
    clock: Clock,
    failed_at: std::sync::Mutex<std::collections::HashMap<String, std::time::Duration>>,
}

impl DeadPeers {
    pub fn new(clock: Clock) -> Self {
        Self {
            clock,
            failed_at: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Whether `node` failed within the window, and so is not to be asked now.
    fn is_remembered(&self, node: &str) -> bool {
        let now = (self.clock)();
        let Ok(mut failed_at) = self.failed_at.lock() else {
            return false;
        };
        match failed_at.get(node) {
            Some(at) if now.saturating_sub(*at) < DEAD_PEER_WINDOW => true,
            Some(_) => {
                let _ = failed_at.remove(node);
                false
            }
            None => false,
        }
    }

    fn remember(&self, node: &str) {
        let now = (self.clock)();
        if let Ok(mut failed_at) = self.failed_at.lock() {
            let _ = failed_at.insert(node.to_owned(), now);
        }
    }

    fn forget(&self, node: &str) {
        if let Ok(mut failed_at) = self.failed_at.lock() {
            let _ = failed_at.remove(node);
        }
    }
}

/// `tenant`'s calls on this node and on every other live member.
pub async fn gather(state: &AppState, tenant: &TenantId) -> Gathered {
    gather_remembering(state, tenant, None).await
}

/// One request to one peer: what [`ask_others`] sends it.
pub(crate) struct PeerRequest {
    /// `GET` or `POST`; the signature covers it.
    pub method: &'static str,
    /// Path and query, exactly as signed and sent.
    pub target: String,
    /// The JSON body, empty for a `GET`; the signature covers it too.
    pub body: Vec<u8>,
}

impl PeerRequest {
    pub(crate) fn get(target: String) -> Self {
        Self {
            method: "GET",
            target,
            body: Vec::new(),
        }
    }
}

/// What asking the other live members one request produced: each answer, decoded, under the node that gave
/// it, and the members that gave none, each with why.
pub(crate) struct FromOthers<T> {
    pub answers: Vec<(NodeId, T)>,
    pub unreachable: Vec<(String, String)>,
}

/// Ask every other live member the request `request_for` names for it (a member it names none for is not asked,
/// which is how a reader narrows to one node), leaving unasked the nodes `dead` remembers (they are still named in `unreachable`) and updating `dead` with who
/// answered and who did not.
///
/// A member answers when it says `200` and `decode` can read the body; anything else (no address inside the
/// cluster network, a timeout, another status, a body that does not decode) is a member that did not answer,
/// and is named rather than skipped. One implementation of this for every fan-out: the live-calls listing
/// and the operator's logs ask through it.
pub(crate) async fn ask_others<T>(
    state: &AppState,
    peers: &Peers,
    dead: Option<&DeadPeers>,
    request_for: impl Fn(&NodeId) -> Option<PeerRequest>,
    deadline: std::time::Duration,
    max_response_bytes: usize,
    decode: impl Fn(&[u8]) -> Result<T, String>,
) -> FromOthers<T> {
    let mut gathered = FromOthers {
        answers: Vec::new(),
        unreachable: Vec::new(),
    };
    // Every node is asked at once, so a cluster with dead members costs one deadline, not one per dead member.
    let mut asking: Vec<Asking<'_>> = Vec::new();
    for node in others(state, peers) {
        let Some(PeerRequest {
            method,
            target,
            body,
        }) = request_for(&node)
        else {
            continue;
        };
        if dead.is_some_and(|dead| dead.is_remembered(node.as_str())) {
            tracing::debug!(%node, "a node that failed to answer lately is not asked again yet");
            gathered.unreachable.push((
                node.to_string(),
                "it did not answer a moment ago, so it was not asked again yet".to_owned(),
            ));
            continue;
        }
        asking.push(Box::pin(async move {
            let answer = ask_up_to(
                state,
                peers,
                &node,
                method,
                &target,
                body,
                deadline,
                max_response_bytes,
            )
            .await;
            (node, target, answer)
        }));
    }
    for (node, target, answer) in all_of(asking).await {
        let decoded = match answer {
            Ok(response) if response.status == 200 => decode(&response.body),
            Ok(response) => Err(format!("it answered {}", response.status)),
            Err(reason) => Err(reason),
        };
        match decoded {
            Ok(answer) => {
                if let Some(dead) = dead {
                    dead.forget(node.as_str());
                }
                gathered.answers.push((node, answer));
            }
            Err(reason) => {
                tracing::warn!(%node, %reason, %target, "a node could not be asked");
                if let Some(dead) = dead {
                    dead.remember(node.as_str());
                }
                gathered.unreachable.push((node.to_string(), reason));
            }
        }
    }
    gathered
}

/// A request to one peer in flight: the node, the target it was sent and what came of it.
type Asking<'a> = Running<'a, (NodeId, String, Result<https::Response, String>)>;

/// A future being driven by [`all_of`].
type Running<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Drive every future to completion together and return their outputs in the order given.
async fn all_of<'a, T: Send>(futures: Vec<Running<'a, T>>) -> Vec<T> {
    let mut running: Vec<(Running<'a, T>, Option<T>)> =
        futures.into_iter().map(|future| (future, None)).collect();
    std::future::poll_fn(|context| {
        let mut finished = true;
        for (future, output) in &mut running {
            if output.is_none() {
                match future.as_mut().poll(context) {
                    Poll::Ready(value) => *output = Some(value),
                    Poll::Pending => finished = false,
                }
            }
        }
        if finished {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    running
        .into_iter()
        .filter_map(|(_, output)| output)
        .collect()
}

/// [`gather`], leaving unasked the nodes `dead` remembers (they are still named in `unreachable`) and
/// updating `dead` with who answered and who did not.
pub async fn gather_remembering(
    state: &AppState,
    tenant: &TenantId,
    dead: Option<&DeadPeers>,
) -> Gathered {
    let mut gathered = Gathered {
        calls: state.live_call_registry.list(tenant),
        unreachable: Vec::new(),
    };
    let Some(peers) = peers(state).await else {
        return gathered;
    };
    let target = format!("{LIST_TARGET}?tenant={tenant}");
    let from_others = ask_others(
        state,
        &peers,
        dead,
        |_| Some(PeerRequest::get(target.clone())),
        LIST_DEADLINE,
        MAX_RESPONSE_BYTES,
        |body| serde_json::from_slice::<Vec<LiveCall>>(body).map_err(|error| error.to_string()),
    )
    .await;
    for (_, calls) in from_others.answers {
        // Only what the node says is the organisation's: the request named it, and a node that answered with
        // another's calls is not believed.
        gathered
            .calls
            .extend(calls.into_iter().filter(|call| &call.tenant == tenant));
    }
    gathered.unreachable = from_others
        .unreachable
        .into_iter()
        .map(|(node, _)| node)
        .collect();
    gathered.calls.sort_by(|first, second| {
        first
            .started_at
            .cmp(&second.started_at)
            .then_with(|| first.id.cmp(&second.id))
    });
    gathered
}

/// Ask `node`, which carries the call, to end it, `by` being who asked. The answer is the owning node's actor's.
pub async fn end_on(
    state: &AppState,
    node: &str,
    tenant: &TenantId,
    id: &str,
    by: &str,
) -> Result<(), EndError> {
    let node = NodeId::parse(node).map_err(|_| EndError::NotFound)?;
    let Some(peers) = peers(state).await else {
        return Err(EndError::Failed(
            "the node that carries the call cannot be reached from here".to_owned(),
        ));
    };
    let body = serde_json::to_vec(&EndBody {
        tenant: tenant.clone(),
        id: id.to_owned(),
        by: by.to_owned(),
    })
    .map_err(|error| EndError::Failed(error.to_string()))?;
    let response = ask(state, &peers, &node, "POST", END_TARGET, body, END_DEADLINE)
        .await
        .map_err(|reason| {
            tracing::warn!(%node, %reason, "the node carrying a call could not be asked to end it");
            EndError::Failed(format!("node {node} could not be reached"))
        })?;
    match response.status {
        204 => Ok(()),
        404 => Err(EndError::NotFound),
        410 => Err(EndError::Gone),
        _ => {
            let reason = serde_json::from_slice::<FailedBody>(&response.body)
                .map(|body| body.reason)
                .unwrap_or_else(|_| format!("node {node} answered {}", response.status));
            Err(EndError::Failed(reason))
        }
    }
}

/// Ask `node`, which carries the call, to switch its translation on or off, `by` being who asked. The answer is the
/// owning node's actor's, refusals included.
pub async fn translate_on(
    state: &AppState,
    node: &str,
    tenant: &TenantId,
    id: &str,
    on: bool,
    languages: TranslationLanguages,
    by: &str,
) -> Result<(), TranslationError> {
    let unreachable =
        |reason: String| TranslationError::Refused(TranslationRefusal::Failed { reason });
    let node = NodeId::parse(node).map_err(|_| TranslationError::NotFound)?;
    let Some(peers) = peers(state).await else {
        return Err(unreachable(
            "the node that carries the call cannot be reached from here".to_owned(),
        ));
    };
    let body = serde_json::to_vec(&TranslateBody {
        tenant: tenant.clone(),
        id: id.to_owned(),
        by: by.to_owned(),
        on,
        languages,
    })
    .map_err(|error| unreachable(error.to_string()))?;
    let response = ask(
        state,
        &peers,
        &node,
        "POST",
        TRANSLATE_TARGET,
        body,
        TRANSLATE_DEADLINE,
    )
    .await
    .map_err(|reason| {
        tracing::warn!(%node, %reason, "the node carrying a call could not be asked to switch its translation");
        unreachable(format!("node {node} could not be reached"))
    })?;
    match response.status {
        204 => Ok(()),
        404 => Err(TranslationError::NotFound),
        410 => Err(TranslationError::Gone),
        status => {
            if let Ok(RefusedBody { refusal }) = serde_json::from_slice(&response.body) {
                return Err(TranslationError::Refused(refusal));
            }
            let reason = serde_json::from_slice::<FailedBody>(&response.body)
                .map(|body| body.reason)
                .unwrap_or_else(|_| format!("node {node} answered {status}"));
            Err(unreachable(reason))
        }
    }
}

/// The node that signed `headers`' request, when it is a live member other than this one and the
/// signature covers exactly this request. Everything else is answered `404`, as a route that is not there.
pub(crate) async fn from_a_node(
    state: &AppState,
    headers: &HeaderMap,
    method: &str,
    target: &str,
    body: &[u8],
) -> Result<NodeId, StatusCode> {
    let master = state.master_key.as_deref().ok_or(StatusCode::NOT_FOUND)?;
    let header = headers
        .get(cluster_request::HEADER)
        .and_then(|value| value.to_str().ok())
        .ok_or(StatusCode::NOT_FOUND)?;
    let from = match RequestKey::derive(master).verify(header, method, target, body, now()) {
        Ok(from) => from,
        Err(reason) => {
            tracing::warn!(%reason, "a request to a cluster route was not a node's");
            return Err(StatusCode::NOT_FOUND);
        }
    };
    let members = instances::live(&state.database).await.map_err(|error| {
        tracing::error!(%error, "the live members could not be read to check a cluster request");
        StatusCode::SERVICE_UNAVAILABLE
    })?;
    if from == state.node || !members.iter().any(|member| member.node_id == from.as_str()) {
        tracing::warn!(%from, "a cluster request named a node that is not another live member");
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(from)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TenantQuery {
    tenant: TenantId,
}

/// The call `lookup` names among `tenant`'s calls, on this node or whichever other live member carries it, with
/// the steps it has been through; and the members that did not answer, which is why `None` may not be the
/// whole truth.
///
/// A separate read from [`gather`], which leaves the steps out: a list of every call of an organisation is
/// asked for often and a call's history only for the one call.
pub async fn live_history(
    state: &AppState,
    tenant: &TenantId,
    lookup: &Lookup,
) -> (Option<LiveCall>, Vec<String>) {
    if let Some(call) = state
        .live_call_registry
        .list(tenant)
        .into_iter()
        .find(|call| call.is(lookup))
    {
        return (Some(call), Vec::new());
    }
    let Some(peers) = peers(state).await else {
        return (None, Vec::new());
    };
    let Ok(body) = serde_json::to_vec(&HistoryBody::of(tenant, lookup)) else {
        return (None, Vec::new());
    };
    let from_others = ask_others(
        state,
        &peers,
        None,
        |_| {
            Some(PeerRequest {
                method: "POST",
                target: HISTORY_TARGET.to_owned(),
                body: body.clone(),
            })
        },
        LIST_DEADLINE,
        MAX_RESPONSE_BYTES,
        |body| serde_json::from_slice::<Option<LiveCall>>(body).map_err(|error| error.to_string()),
    )
    .await;
    // Only what the node says is the organisation's, as for the list.
    let found = from_others
        .answers
        .into_iter()
        .find_map(|(_, call)| call.filter(|call| &call.tenant == tenant && call.is(lookup)));
    let unreachable = from_others
        .unreachable
        .into_iter()
        .map(|(node, _)| node)
        .collect();
    (found, unreachable)
}

/// Another node asks for the history of a call this one may carry.
pub async fn history_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Option<LiveCall>>, StatusCode> {
    from_a_node(&state, &headers, "POST", HISTORY_TARGET, &body).await?;
    let request: HistoryBody =
        serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let lookup = request.lookup().ok_or(StatusCode::BAD_REQUEST)?;
    Ok(Json(
        state
            .live_call_registry
            .list(&request.tenant)
            .into_iter()
            .find(|call| call.is(&lookup)),
    ))
}

/// Another node asks what this one carries for an organisation.
pub async fn list_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<TenantQuery>,
) -> Result<Json<Vec<LiveCall>>, StatusCode> {
    let target = uri
        .path_and_query()
        .map_or(LIST_TARGET, |target| target.as_str());
    from_a_node(&state, &headers, "GET", target, &[]).await?;
    // Without the steps: a list is asked for on every poll of every call view, and the history of the one call
    // that wants it is its own request ([`history_here`]).
    Ok(Json(
        state
            .live_call_registry
            .list(&query.tenant)
            .into_iter()
            .map(LiveCall::without_steps)
            .collect(),
    ))
}

/// Another node asks this one's actor to end a call it carries.
pub async fn end_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, (StatusCode, Json<FailedBodyOut>)> {
    let refuse = |status: StatusCode| (status, Json(FailedBodyOut::default()));
    from_a_node(&state, &headers, "POST", END_TARGET, &body)
        .await
        .map_err(refuse)?;
    let request: EndBody =
        serde_json::from_slice(&body).map_err(|_| refuse(StatusCode::BAD_REQUEST))?;
    match state
        .live_call_registry
        .end(&request.tenant, &request.id, &request.by)
        .await
    {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(EndError::NotFound) => Err(refuse(StatusCode::NOT_FOUND)),
        Err(EndError::Gone) => Err(refuse(StatusCode::GONE)),
        Err(error) => Err((
            StatusCode::BAD_GATEWAY,
            Json(FailedBodyOut {
                reason: error.to_string(),
            }),
        )),
    }
}

/// Another node asks this one's actor to switch a call's translation.
pub async fn translate_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, (StatusCode, Json<TranslateRefusalOut>)> {
    let refuse = |status: StatusCode| (status, Json(TranslateRefusalOut::default()));
    from_a_node(&state, &headers, "POST", TRANSLATE_TARGET, &body)
        .await
        .map_err(refuse)?;
    let request: TranslateBody =
        serde_json::from_slice(&body).map_err(|_| refuse(StatusCode::BAD_REQUEST))?;
    match state
        .live_call_registry
        .translate(
            &request.tenant,
            &request.id,
            request.on,
            request.languages,
            &request.by,
        )
        .await
    {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(TranslationError::NotFound) => Err(refuse(StatusCode::NOT_FOUND)),
        Err(TranslationError::Gone) => Err(refuse(StatusCode::GONE)),
        Err(TranslationError::Refused(refusal)) => Err((
            crate::routes::live_calls::refusal_status(&refusal),
            Json(TranslateRefusalOut {
                refusal: Some(refusal),
            }),
        )),
        Err(error @ TranslationError::TimedOut) => Err((
            StatusCode::BAD_GATEWAY,
            Json(TranslateRefusalOut {
                refusal: Some(TranslationRefusal::Failed {
                    reason: error.to_string(),
                }),
            }),
        )),
    }
}

/// Another node asks this one to judge and carry out a transfer that a phone it rang for one of this node's
/// calls asked for. Answered `200` with how it came out, `410` for a leg no call here sent, `504` for a call
/// that did not answer in time.
pub async fn transfer_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<TransferAnswer>, StatusCode> {
    let from = from_a_node(&state, &headers, "POST", TRANSFER_TARGET, &body).await?;
    let ask: TransferAsk = serde_json::from_slice(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    match state.live_call_registry.transfer_from_leg(ask, &from).await {
        Ok(answer) => Ok(Json(answer)),
        Err(RelayError::NoSuchCall) => Err(StatusCode::GONE),
        Err(RelayError::Unreachable(reason)) => {
            tracing::warn!(%from, reason, "a call did not answer a transfer another node asked about");
            Err(StatusCode::GATEWAY_TIMEOUT)
        }
    }
}

/// What a phone's node asks the owner of the call with: the signed request to the owner's cluster address.
#[derive(Clone)]
pub struct ClusterTransferRelay {
    state: AppState,
}

impl ClusterTransferRelay {
    pub fn new(state: AppState) -> Self {
        Self { state }
    }
}

impl TransferRelay for ClusterTransferRelay {
    fn relay<'a>(
        &'a self,
        owner: &'a NodeId,
        about: TransferAsk,
    ) -> RelayFuture<'a, TransferAnswer> {
        Box::pin(async move {
            let unreachable = |reason: String| RelayError::Unreachable(reason);
            let Some(peers) = peers(&self.state).await else {
                return Err(unreachable(
                    "this node has no cluster address, or the members could not be read".to_owned(),
                ));
            };
            let body = serde_json::to_vec(&about)
                .map_err(|error| unreachable(format!("the ask could not be written: {error}")))?;
            let response = ask(
                &self.state,
                &peers,
                owner,
                "POST",
                TRANSFER_TARGET,
                body,
                TRANSFER_DEADLINE,
            )
            .await
            .map_err(unreachable)?;
            match response.status {
                200 => serde_json::from_slice(&response.body).map_err(|error| {
                    unreachable(format!("the owner's answer could not be read: {error}"))
                }),
                410 => Err(RelayError::NoSuchCall),
                status => Err(unreachable(format!("node {owner} answered {status}"))),
            }
        })
    }
}

/// The refusal a node gives for a translation it did not switch; empty for a status that says it all.
#[derive(Debug, Default, Serialize)]
pub struct TranslateRefusalOut {
    #[serde(skip_serializing_if = "Option::is_none")]
    refusal: Option<TranslationRefusal>,
}

/// The reason a node gives for an end it could not carry out.
#[derive(Debug, Default, Serialize)]
pub struct FailedBodyOut {
    reason: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn every_future_is_driven_together_and_answers_come_back_in_the_order_given() {
        // The first waits for what the second sends, so run one after the other it would never finish.
        let (sender, receiver) = tokio::sync::oneshot::channel::<u32>();
        let waiting: Running<'_, u32> = Box::pin(async move { receiver.await.unwrap_or(0) });
        let sending: Running<'_, u32> = Box::pin(async move {
            let _ = sender.send(7);
            1
        });
        let outputs = tokio::time::timeout(Duration::from_secs(5), all_of(vec![waiting, sending]))
            .await
            .expect("both futures finish when driven together");
        assert_eq!(outputs, vec![7, 1]);
        assert!(all_of::<u32>(Vec::new()).await.is_empty());
    }

    fn a_clock_at(seconds: &Arc<AtomicU64>) -> Clock {
        let seconds = Arc::clone(seconds);
        Arc::new(move || Duration::from_secs(seconds.load(Ordering::SeqCst)))
    }

    #[test]
    fn a_failed_node_is_remembered_for_the_window_and_then_asked_again() {
        let seconds = Arc::new(AtomicU64::new(100));
        let dead = DeadPeers::new(a_clock_at(&seconds));
        assert!(!dead.is_remembered("node-b"), "nothing failed yet");
        dead.remember("node-b");
        assert!(dead.is_remembered("node-b"));
        assert!(!dead.is_remembered("node-c"), "only the failed node");
        seconds.store(114, Ordering::SeqCst);
        assert!(dead.is_remembered("node-b"), "still inside the window");
        seconds.store(115, Ordering::SeqCst);
        assert!(!dead.is_remembered("node-b"), "the window is over");
    }

    #[test]
    fn a_node_that_answers_again_is_forgotten_at_once() {
        let seconds = Arc::new(AtomicU64::new(0));
        let dead = DeadPeers::new(a_clock_at(&seconds));
        dead.remember("node-b");
        dead.forget("node-b");
        assert!(!dead.is_remembered("node-b"));
    }
}
