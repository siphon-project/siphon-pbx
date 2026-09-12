//! `/simulate`: run a flow document against a scripted call, on the flow crate's simulator.
//!
//! The request speaks the way a person asks the question: a local clock time in the organisation's
//! time zone (or another), who calls, which number they dialled, what they press and when, and how
//! each phone behaves. The response is the simulator's result with every instant also given as an
//! offset from the start of the call, which is what the editor draws.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::{directory, flows, organisation};
use siphon_pbx_flow::executor::{Command, Outcome, TraceEntry};
use siphon_pbx_flow::ids::{ExtensionId, QueueId};
use siphon_pbx_flow::model::Flow;
use siphon_pbx_flow::queue::QueueAction;
use siphon_pbx_flow::schedule::ZoneName;
use siphon_pbx_flow::sim::{DEFAULT_MAX_CALL_MS, KeyPress, Phone, Scenario, simulate as run};
use siphon_pbx_flow::validate::{Validation, validate};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::session::{ApiJson, CurrentUser};

/// The most key presses a scenario may script.
const MAX_KEYS: usize = 200;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulateRequest {
    flow: Flow,
    /// When the call arrives, on the wall clock of `time_zone`.
    local_time: jiff::civil::DateTime,
    /// Defaults to the organisation's time zone.
    #[serde(default)]
    time_zone: Option<ZoneName>,
    caller_number: String,
    #[serde(default)]
    caller_name: String,
    /// Defaults to the flow's first inbound number.
    #[serde(default)]
    dialled_number: Option<String>,
    #[serde(default)]
    keys: Vec<KeyPress>,
    #[serde(default)]
    phones: BTreeMap<ExtensionId, Phone>,
    #[serde(default)]
    caller_hangs_up_at_ms: Option<u64>,
    #[serde(default)]
    queue_logins: Option<BTreeMap<QueueId, BTreeSet<ExtensionId>>>,
}

/// Something that happened, and how long after the call arrived.
#[derive(Serialize)]
pub struct Timed<T> {
    offset_ms: u64,
    #[serde(flatten)]
    item: T,
}

#[derive(Serialize)]
pub struct QueueEntry {
    queue: QueueId,
    #[serde(flatten)]
    action: QueueAction,
}

#[derive(Serialize)]
pub struct SimulateResponse {
    /// The instant the call arrived.
    start: jiff::Timestamp,
    time_zone: ZoneName,
    dialled_number: String,
    outcome: Outcome,
    duration_ms: u64,
    /// The node ids the call entered, in order.
    path: Vec<String>,
    trace: Vec<Timed<TraceEntry>>,
    commands: Vec<Timed<Command>>,
    queue_actions: Vec<Timed<QueueEntry>>,
    validation: Validation,
}

fn offset(start: jiff::Timestamp, at: jiff::Timestamp) -> u64 {
    u64::try_from(at.duration_since(start).as_millis()).unwrap_or(0)
}

pub async fn simulate(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(request): ApiJson<SimulateRequest>,
) -> ApiResult<Json<SimulateResponse>> {
    if request.keys.len() > MAX_KEYS {
        return Err(ApiError::invalid(format!(
            "a scenario may press at most {MAX_KEYS} keys"
        )));
    }
    if request.caller_number.trim().is_empty() {
        return Err(ApiError::invalid("the scenario needs a caller number"));
    }
    let time_zone = match request.time_zone {
        Some(zone) => zone,
        None => {
            organisation::get(&state.database, &user.tenant_id)
                .await?
                .time_zone
        }
    };
    let start = time_zone
        .instant(request.local_time)
        .map_err(|error| ApiError::invalid(format!("the call time is out of range: {error}")))?;
    let dialled_number = match request.dialled_number {
        Some(number) => number,
        None => flows::inbound_numbers(&request.flow)
            .into_iter()
            .next()
            .ok_or_else(|| {
                ApiError::invalid(
                    "the flow has no inbound number; give the scenario a dialled number",
                )
            })?,
    };
    let seen = directory::load(&state.database, &user.tenant_id).await?;
    let validation = validate(&request.flow, &seen);
    let scenario = Scenario {
        start,
        caller_number: request.caller_number,
        caller_name: request.caller_name,
        dialled_number: dialled_number.clone(),
        keys: request.keys,
        phones: request.phones,
        caller_hangs_up_at_ms: request.caller_hangs_up_at_ms,
        queue_logins: request.queue_logins,
        max_call_ms: DEFAULT_MAX_CALL_MS,
    };
    let flow = Arc::new(request.flow);
    let simulation = tokio::task::spawn_blocking(move || run(flow, &seen, &scenario))
        .await
        .map_err(|_| ApiError::invalid("the simulation was interrupted"))?
        .map_err(|error| ApiError::invalid(error.to_string()))?;
    state.metrics.simulated();
    let path = simulation.path().into_iter().map(str::to_owned).collect();
    Ok(Json(SimulateResponse {
        start,
        time_zone,
        dialled_number,
        outcome: simulation.outcome,
        duration_ms: offset(start, simulation.ended_at),
        path,
        trace: simulation
            .trace
            .into_iter()
            .map(|entry| Timed {
                offset_ms: offset(start, entry.at),
                item: entry,
            })
            .collect(),
        commands: simulation
            .commands
            .into_iter()
            .map(|timed| Timed {
                offset_ms: offset(start, timed.at),
                item: timed.command,
            })
            .collect(),
        queue_actions: simulation
            .queue_actions
            .into_iter()
            .map(|timed| Timed {
                offset_ms: offset(start, timed.at),
                item: QueueEntry {
                    queue: timed.queue,
                    action: timed.action,
                },
            })
            .collect(),
        validation,
    }))
}
