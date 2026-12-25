//! `/queues/status`: how an organisation's queues are doing right now, for a wallboard or a supervisor's screen.
//!
//! Counts and durations only; no caller and no agent is named. The line comes from every node that runs the queue
//! ([`crate::cluster_queues`]), and who is free from the same directory a call's own queue is run against, so a
//! phone on do-not-disturb, an agent on a break or one who is not logged in does not count as available here
//! either.

use axum::Json;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::header;
use axum::http::request::Parts;
use axum::response::IntoResponse;
use serde::Serialize;
use siphon_pbx_core::api_tokens::Scope;
use siphon_pbx_core::{TenantId, directory, queues, tenants};
use siphon_pbx_flow::ids::QueueId;
use siphon_pbx_flow::queue::member_available;

use crate::AppState;
use crate::cluster_queues;
use crate::error::{ApiError, ApiResult};
use crate::routes::operator::organisation_id;
use crate::routes::placed_calls::token_with;
use crate::routes::voice::no_store;
use crate::section;
use crate::session::{Acting, CurrentOperator};
use crate::site::TenantSite;

/// The organisation of whoever may read its queues' status: a session in the queues section, or a token with
/// `queues:read`. A request presenting `Authorization` is decided by the token alone.
pub struct ReadingQueues(TenantId);

impl FromRequestParts<AppState> for ReadingQueues {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if parts.headers.contains_key(header::AUTHORIZATION) {
            let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
            token_with(
                state,
                &tenant,
                &parts.headers,
                Scope::QueuesRead,
                "read queue status",
            )
            .await?;
            return Ok(Self(tenant));
        }
        let acting = Acting::<section::Queues>::from_request_parts(parts, state).await?;
        Ok(Self(acting.organisation().clone()))
    }
}

/// How many agents a queue has and how many of them could take a call now.
///
/// `total` counts every member the queue is configured with, a dynamic agent who is not logged in included.
/// `available` is who is free right now: not on do-not-disturb, not on a break, not on a call, logged in where the
/// queue asks for it. It does not yet leave out an agent in wrap-up or in the rest after an unanswered offer.
#[derive(Debug, Serialize)]
struct Agents {
    total: usize,
    available: usize,
}

/// One queue as it stands now.
#[derive(Debug, Serialize)]
struct QueueStatus {
    id: QueueId,
    name: String,
    /// Callers in line.
    waiting: u32,
    /// How long the caller who has waited longest has waited; zero when nobody waits.
    longest_wait_secs: u64,
    agents: Agents,
}

/// Every queue of an organisation, by name.
#[derive(Debug, Serialize)]
struct QueuesStatus {
    queues: Vec<QueueStatus>,
    /// `true` when a live node of the cluster did not answer, so what only it knows is not counted.
    partial: bool,
}

/// `GET /queues/status`: the organisation's own queues.
pub async fn get(
    State(state): State<AppState>,
    ReadingQueues(tenant): ReadingQueues,
) -> ApiResult<impl IntoResponse> {
    Ok((no_store(), Json(read(&state, &tenant).await?)))
}

/// `GET /operator/organisations/{id}/queues/status`: an organisation's queues, for the operator.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    Ok((no_store(), Json(read(&state, &tenant).await?)))
}

async fn read(state: &AppState, tenant: &TenantId) -> ApiResult<QueuesStatus> {
    let records = queues::list(&state.database, tenant).await?;
    if records.is_empty() {
        return Ok(QueuesStatus {
            queues: Vec::new(),
            partial: false,
        });
    }
    let directory = directory::load(&state.database, tenant, jiff::Timestamp::now()).await?;
    let mut extensions: Vec<String> = records
        .iter()
        .flat_map(|record| &record.settings.members)
        .filter_map(|member| member.agent.extension())
        .map(ToString::to_string)
        .collect();
    extensions.sort_unstable();
    extensions.dedup();
    let ids: Vec<QueueId> = records.iter().map(|record| record.id.clone()).collect();
    // Every agent is asked about, not only those with a phone registered: one reached through Teams or an app is
    // available without one, and only the cluster's calls say they are on a call.
    let (busy, gathered) = tokio::join!(
        state.cluster_busy.busy(tenant, &extensions),
        cluster_queues::gather(state, tenant, &ids),
    );
    let partial = !busy.unreachable.is_empty()
        || !gathered.unreachable.is_empty()
        || gathered.members_unreadable;
    if partial {
        tracing::warn!(
            organisation = %tenant,
            busy = ?busy.unreachable,
            lines = ?gathered.unreachable,
            members_unreadable = gathered.members_unreadable,
            "the status of the queues was read without every node of the cluster; answering that it is partial"
        );
    }
    let queues = records
        .into_iter()
        .map(|record| {
            let line = gathered.lines.get(&record.id).copied().unwrap_or_default();
            let available = record
                .settings
                .members
                .iter()
                .filter(|member| {
                    member_available(&record.id, member, &directory)
                        && member
                            .agent
                            .extension()
                            .is_none_or(|extension| !busy.busy.contains_key(extension.as_str()))
                })
                .count();
            QueueStatus {
                agents: Agents {
                    total: record.settings.members.len(),
                    available,
                },
                id: record.id,
                name: record.settings.name,
                waiting: line.waiting,
                longest_wait_secs: line.longest_wait_secs,
            }
        })
        .collect();
    Ok(QueuesStatus { queues, partial })
}
