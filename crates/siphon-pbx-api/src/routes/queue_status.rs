//! `/queues/status`: how an organisation's queues are doing right now, for a wallboard or a supervisor's screen.
//!
//! Counts and durations only; no caller and no agent is named. The line comes from every node that runs the queue
//! ([`crate::cluster_queues`]), and who is free from the same directory a call's own queue is run against, so a
//! phone on do-not-disturb, an agent on a break or one who is not logged in does not count as available here
//! either. Each agent is counted in one state ([`member_state`]), from that directory and from what the cluster
//! says they are doing: on a call, offered a caller or wrapping up ([`siphon_pbx_core::cluster_busy::Busy`]).
//!
//! The day's counts are added up from the call detail records ([`queue_counts::waits_today`]), so they are the
//! numbers a mediation system reading the same records gets.

use axum::Json;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::header;
use axum::http::request::Parts;
use axum::response::IntoResponse;
use serde::Serialize;
use siphon_pbx_core::api_tokens::Scope;
use siphon_pbx_core::cluster_busy::Busy;
use siphon_pbx_core::queue_counts::{self, QueueDay};
use siphon_pbx_core::{TenantId, directory, queues, tenants};
use siphon_pbx_flow::ids::QueueId;
use siphon_pbx_flow::queue::{Engaged, MemberState, member_state};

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

/// How many agents a queue has and where each of them stands.
///
/// `total` counts every member the queue is configured with, a dynamic agent who is not logged in included, and
/// every member is in exactly one of the other counts, so they add up to it. `available` is who could take a
/// call now; it does not leave out an agent resting after an unanswered offer, which only the node running that
/// queue knows.
#[derive(Debug, Default, Serialize)]
struct Agents {
    total: usize,
    available: usize,
    ringing: usize,
    on_call: usize,
    wrap_up: usize,
    away: usize,
    logged_out: usize,
}

impl Agents {
    fn count(&mut self, state: MemberState) {
        self.total += 1;
        let count = match state {
            MemberState::Available => &mut self.available,
            MemberState::Ringing => &mut self.ringing,
            MemberState::OnCall => &mut self.on_call,
            MemberState::WrapUp => &mut self.wrap_up,
            MemberState::Away => &mut self.away,
            MemberState::LoggedOut => &mut self.logged_out,
        };
        *count += 1;
    }
}

/// How the waits in a queue ended today, from the call detail records of calls that ended today in the
/// organisation's time zone.
#[derive(Debug, Default, Serialize)]
struct Today {
    entered: u64,
    answered: u64,
    abandoned: u64,
    failed_over: u64,
}

impl From<QueueDay> for Today {
    fn from(day: QueueDay) -> Self {
        Self {
            entered: day.entered,
            answered: day.answered,
            abandoned: day.abandoned,
            failed_over: day.failed_over,
        }
    }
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
    today: Today,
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
    let now = jiff::Timestamp::now();
    let directory = directory::load(&state.database, tenant, now).await?;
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
    let (busy, gathered, today) = tokio::join!(
        state.cluster_busy.busy(tenant, &extensions),
        cluster_queues::gather(state, tenant, &ids),
        queue_counts::waits_today(&state.database, tenant, now),
    );
    // A count that could not be read is an error, never a zero a wallboard would show as the day's number.
    let mut today: std::collections::HashMap<QueueId, QueueDay> = today?.into_iter().collect();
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
            let mut agents = Agents::default();
            for member in &record.settings.members {
                let engaged = member
                    .agent
                    .extension()
                    .and_then(|extension| busy.busy.get(extension.as_str()))
                    .map(|busy| match busy {
                        Busy::OnCall { .. } => Engaged::OnCall,
                        Busy::Offered(_) => Engaged::Ringing,
                        Busy::WrapUp(_) => Engaged::WrappingUp,
                    });
                agents.count(member_state(&record.id, member, &directory, engaged));
            }
            QueueStatus {
                agents,
                today: today
                    .remove(&record.id)
                    .map(Today::from)
                    .unwrap_or_default(),
                id: record.id,
                name: record.settings.name,
                waiting: line.waiting,
                longest_wait_secs: line.longest_wait_secs,
            }
        })
        .collect();
    Ok(QueuesStatus { queues, partial })
}
