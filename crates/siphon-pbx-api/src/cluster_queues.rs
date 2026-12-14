//! How long an organisation's queue lines are across the nodes, asked the way [`crate::cluster_calls`] asks
//! for live calls.
//!
//! Each node runs its own queue engine per (organisation, queue) until one node owns a queue, so one node's
//! engine knows only the callers that joined through it. This node reads its own line from the engine and asks
//! every other live member for theirs, signed under the cluster key, then adds them up: the callers sum, and
//! the longest wait is the longest of them ([`QueueLine::combined`]). The same rules as the live-calls fan-out
//! hold: only a live member inside the cluster network is asked, a node's answer is believed only for the
//! organisation and the queues the request named, and a node that does not answer is **reported**, so the
//! caller can say its numbers are partial.
//!
//! Counts and durations only; nothing here names a caller.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::queue_lines::QueueLine;
use siphon_pbx_flow::ids::QueueId;

use crate::AppState;
use crate::cluster_calls::{ask, from_a_node, others, peers};

/// Where a node lists the lines of the queues it runs for an organisation.
const LINES_TARGET: &str = "/cluster/queues/lines";

/// How long one node may take to answer. A line is a read of memory.
const LINES_DEADLINE: std::time::Duration = std::time::Duration::from_secs(3);

/// Every node's lines for some of one organisation's queues.
#[derive(Debug, Default)]
pub struct GatheredLines {
    /// Each queue asked about, its line summed over the nodes that answered.
    pub lines: BTreeMap<QueueId, QueueLine>,
    /// Members that did not answer, so what they carry is not in `lines`.
    pub unreachable: Vec<String>,
}

/// One queue's line on one node, as a node answers another.
#[derive(Debug, Serialize, Deserialize)]
pub struct NodeLine {
    queue: String,
    #[serde(flatten)]
    line: QueueLine,
}

/// `tenant`'s `queues`, summed across this node and every other live member.
pub async fn gather(state: &AppState, tenant: &TenantId, queues: &[QueueId]) -> GatheredLines {
    let mut gathered = GatheredLines::default();
    for queue in queues {
        let local = state.queue_lines.line(tenant, queue).await;
        gathered.lines.insert(queue.clone(), local);
    }
    if queues.is_empty() {
        return gathered;
    }
    let Some(peers) = peers(state).await else {
        return gathered;
    };
    let names: Vec<&str> = queues.iter().map(QueueId::as_str).collect();
    let target = format!("{LINES_TARGET}?tenant={tenant}&queues={}", names.join(","));
    for node in others(state, &peers) {
        let answer = ask(
            state,
            &peers,
            &node,
            "GET",
            &target,
            Vec::new(),
            LINES_DEADLINE,
        )
        .await;
        match answer {
            Ok(response) if response.status == 200 => {
                match serde_json::from_slice::<Vec<NodeLine>>(&response.body) {
                    Ok(lines) => {
                        for NodeLine { queue, line } in lines {
                            // Only the queues the request named: a node that answers for another is not
                            // believed about it.
                            let queue = QueueId::from(queue);
                            if let Some(total) = gathered.lines.get_mut(&queue) {
                                *total = total.combined(line);
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%node, %error, "a node's queue lines could not be read");
                        gathered.unreachable.push(node.to_string());
                    }
                }
            }
            Ok(response) => {
                tracing::warn!(%node, status = response.status, "a node refused to give its queue lines");
                gathered.unreachable.push(node.to_string());
            }
            Err(reason) => {
                tracing::warn!(%node, %reason, "a node could not be asked for its queue lines");
                gathered.unreachable.push(node.to_string());
            }
        }
    }
    gathered
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinesQuery {
    tenant: TenantId,
    /// The queue ids, separated by commas.
    queues: String,
}

/// Another node asks how long the lines of some of an organisation's queues are here.
pub async fn lines_here(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<LinesQuery>,
) -> Result<Json<Vec<NodeLine>>, StatusCode> {
    let target = uri
        .path_and_query()
        .map_or(LINES_TARGET, |target| target.as_str());
    from_a_node(&state, &headers, "GET", target, &[]).await?;
    let mut lines = Vec::new();
    for queue in query.queues.split(',').filter(|queue| !queue.is_empty()) {
        let line = state
            .queue_lines
            .line(&query.tenant, &QueueId::from(queue))
            .await;
        lines.push(NodeLine {
            queue: queue.to_owned(),
            line,
        });
    }
    Ok(Json(lines))
}
