//! An organisation's own view of the calls that are up right now, and ending one.
//!
//! The list is read from the call actors themselves ([`siphon_pbx_core::live_call_registry`]), which know
//! the organisation, the flow and its version, the block the call is in and who it is ringing or connected
//! to. That is not siphon-sip's call list, which the System view reads and which knows nothing of an
//! organisation.
//!
//! **Every node's calls, and the hang-up reaches the owning node.** Calls of one organisation may be on
//! several nodes sharing a database. This node lists its own registry and asks every other live member over
//! the cluster network ([`crate::cluster_calls`]); an end request is sent to the node the call is on and
//! answered only once that node's actor has carried the hang-up out. A node that cannot be reached is named
//! in the answer rather than silently missing from it.
//!
//! **A member sees and may end only the calls on their own extensions** — the ones they placed, or whose
//! phone is ringing or connected — unless a permission group grants them the `calls` section, as for the call
//! log. A call that is not theirs is answered "not found", exactly as one that does not exist, so the answer
//! does not say that a call is up.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Serialize;
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::audit;
use siphon_pbx_core::extensions;
use siphon_pbx_core::live_call_registry::{EndError, LiveCall};

use crate::AppState;
use crate::cluster_calls;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, MembersToo};

/// A call that is up, as the API says it: the registry's snapshot without the organisation, which every
/// reader of it already is.
#[derive(Debug, Serialize)]
pub struct LiveCallView {
    pub id: String,
    /// The node carrying the call.
    pub node: String,
    pub caller_number: String,
    pub caller_name: String,
    pub dialled_number: String,
    pub caller_extension: Option<String>,
    pub direction: String,
    pub flow_id: Option<String>,
    pub flow_name: String,
    pub flow_version: i32,
    pub block: Option<String>,
    pub ringing: Vec<String>,
    pub connected_to: Option<String>,
    pub started_at: jiff::Timestamp,
    pub answered_at: Option<jiff::Timestamp>,
}

impl From<LiveCall> for LiveCallView {
    fn from(call: LiveCall) -> Self {
        // Every field named, no `..`: a field added to the snapshot has to be answered here, either shown or
        // left out on purpose, as the organisation is.
        let LiveCall {
            id,
            tenant: _,
            node,
            caller_number,
            caller_name,
            dialled_number,
            caller_extension,
            direction,
            flow_id,
            flow_name,
            flow_version,
            block,
            ringing,
            connected_to,
            started_at,
            answered_at,
        } = call;
        Self {
            id,
            node,
            caller_number,
            caller_name,
            dialled_number,
            caller_extension,
            direction,
            flow_id,
            flow_name,
            flow_version,
            block,
            ringing,
            connected_to,
            started_at,
            answered_at,
        }
    }
}

/// The calls that are up, and the nodes that could not be asked.
#[derive(Debug, Serialize)]
pub struct LiveCalls {
    /// Oldest first.
    pub calls: Vec<LiveCallView>,
    /// Nodes that are members but did not answer, so their calls may be missing from `calls`. Empty on a
    /// single node.
    pub unreachable_nodes: Vec<String>,
}

/// The calls of the organisation that `viewer` may see.
async fn visible(state: &AppState, viewer: &Viewer) -> ApiResult<LiveCalls> {
    let gathered = cluster_calls::gather(state, viewer.tenant()).await;
    let calls = match viewer {
        Viewer::Everything(_) => gathered.calls,
        Viewer::Own { .. } => {
            let held: Vec<String> = extensions::list_visible(&state.database, viewer)
                .await?
                .into_iter()
                .map(|extension| extension.number.as_str().to_owned())
                .collect();
            gathered
                .calls
                .into_iter()
                .filter(|call| call.involves(&held))
                .collect()
        }
    };
    Ok(LiveCalls {
        calls: calls.into_iter().map(LiveCallView::from).collect(),
        unreachable_nodes: gathered.unreachable,
    })
}

/// The organisation's calls that are up now: who called, what was dialled, the flow and its version, the
/// block the call is in, who it is ringing or connected to, its direction and when it started.
pub async fn list(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Calls>>,
) -> ApiResult<Json<LiveCalls>> {
    Ok(Json(visible(&state, &acting.viewer()).await?))
}

/// End a call that is up: every leg is told with a BYE (or, for a call not yet answered, a final response)
/// carrying a reason, the call's record says who ended it, and the audit log records it.
///
/// Answered `204` once the call's own actor has carried the hang-up out, `404` for a call that is not up or
/// not the caller's to end, `410` for one that was over before the actor could end it, `502` when
/// siphon-sip refused or the owning node could not be reached.
pub async fn hang_up(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Calls>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let viewer = acting.viewer();
    let tenant = viewer.tenant().clone();
    let seen = visible(&state, &viewer).await?;
    let Some(call) = seen.calls.into_iter().find(|call| call.id == id) else {
        // Not up, not theirs, or on a node that cannot be asked: the first two say nothing, the last is
        // said by what the list names.
        if !seen.unreachable_nodes.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "node_unreachable",
                format!(
                    "the call may be on a node that did not answer: {}",
                    seen.unreachable_nodes.join(", ")
                ),
            ));
        }
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such call is up",
        ));
    };
    let by = acting.audit_actor().name().to_owned();
    let ended = if call.node == state.node.as_str() {
        state.live_call_registry.end(&tenant, &id, &by).await
    } else {
        cluster_calls::end_on(&state, &call.node, &tenant, &id, &by).await
    };
    match ended {
        Ok(()) => {
            // The call is over by now, so a failure to write the entry is logged rather than failing a
            // request that has done what it was asked.
            if let Err(error) =
                audit::record_call_ended(&state.database, &tenant, acting.audit_actor(), &id).await
            {
                tracing::error!(call = %id, %error, "a call was ended from the console and the audit log could not record it");
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Err(EndError::NotFound) => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such call is up",
        )),
        Err(EndError::Gone) => Err(ApiError::new(
            StatusCode::GONE,
            "call_over",
            "the call was over before it could be ended",
        )),
        Err(error @ (EndError::Failed(_) | EndError::TimedOut)) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "hang_up_failed",
            error.to_string(),
        )),
    }
}
