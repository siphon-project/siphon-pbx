//! `/simulate`: run a flow document against a scripted call, on the flow crate's simulator.
//!
//! The request speaks the way a person asks the question: a local clock time in the organisation's
//! time zone (or another), who calls, which number they dialled, what they press and when, and how
//! each phone behaves. The response is the simulator's result with every instant also given as an
//! offset from the start of the call, which is what the editor draws.
//!
//! The endpoint and the MCP `simulate_flow` tool both run a scenario through [`run`], within the
//! instance's simulation slots. A simulation is CPU work any signed-in user or token can ask for, so
//! when every slot is taken the request is refused rather than queued.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::{TenantId, directory, flows, organisation};
use siphon_pbx_flow::executor::{Command, Outcome, TraceEntry};
use siphon_pbx_flow::ids::{ExtensionId, QueueId};
use siphon_pbx_flow::model::Flow;
use siphon_pbx_flow::queue::QueueAction;
use siphon_pbx_flow::schedule::ZoneName;
use siphon_pbx_flow::sim::{
    AttachmentAnswer, BotAnswer, CallHandlingAnswer, ConsultAnswer, DEFAULT_MAX_CALL_MS, KeyPress,
    OutsideAnswer, OverrideAnswer, Phone, PickUpAnswer, PrepareAnswer, ReferAnswer,
    RemoteAnnouncementAnswer, Scenario, ScenarioFlow, SimulationError, simulate as simulate_call,
};
use siphon_pbx_flow::validate::{Validation, validate};
use tokio::sync::Semaphore;

use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, ApiJson};
use crate::{AppState, Metrics};

/// The most key presses a scenario may script.
pub(crate) const MAX_KEYS: usize = 200;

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
    /// The caller withheld their identity (`Privacy: id`, an anonymous From). An extension that rejects
    /// anonymous callers refuses such a call with `433 Anonymity Disallowed`.
    #[serde(default)]
    caller_withheld: bool,
    /// Defaults to the flow's first inbound number.
    #[serde(default)]
    dialled_number: Option<String>,
    /// The trunk the call arrives over, by id, and the number it was placed to there: what a dial out set to try
    /// the inbound trunk first, or to present the called number, reads. Left out, the call is a phone's.
    #[serde(default)]
    inbound: Option<siphon_pbx_flow::executor::InboundLeg>,
    #[serde(default)]
    keys: Vec<KeyPress>,
    #[serde(default)]
    phones: BTreeMap<ExtensionId, Phone>,
    #[serde(default)]
    caller_hangs_up_at_ms: Option<u64>,
    /// The caller's voicemail recording ends up empty: they left nothing, or the media engine wrote
    /// no audio for them. Which of the two the flow reads it as depends on how long the recording was
    /// open, so a scenario sets this together with `caller_hangs_up_at_ms`.
    #[serde(default)]
    caller_leaves_no_message: bool,
    /// What the backend says when the flow asks for the call to be transcribed. Nothing said attaches
    /// it, which is the ordinary case; a refusal or silence is how a scenario takes the step's `failed`
    /// port, which is the path an organisation with nothing set up would take on every call.
    #[serde(default)]
    transcription: Option<AttachmentAnswer>,
    /// What the backend says when the flow asks for the call's audio to be streamed to a listener. Nothing
    /// said starts the copy; a refusal or silence is how a scenario takes the Listen step's `failed` port.
    #[serde(default)]
    listening: Option<AttachmentAnswer>,
    /// What the backend says when the flow asks for the call to be translated. Nothing said means the
    /// organisation has a translator; a refusal or silence is how a scenario takes the step's `failed`
    /// port.
    #[serde(default)]
    translation: Option<AttachmentAnswer>,
    #[serde(default)]
    recording: Option<AttachmentAnswer>,
    /// What the backend says when the flow asks for an override to be set. Nothing said writes it, which
    /// is the ordinary case; a refusal or silence is how a scenario takes the block's `failed` port.
    #[serde(default)]
    override_writes: Option<OverrideAnswer>,
    /// What the backend says when the flow asks for the calling extension's call handling to change.
    /// Nothing said changes it; a refusal or silence is how a scenario takes the block's `failed` port.
    #[serde(default)]
    call_handling_writes: Option<CallHandlingAnswer>,
    #[serde(default)]
    queue_logins: Option<BTreeMap<QueueId, BTreeSet<ExtensionId>>>,
    /// Which members are on a break from which queue, by queue id. The organisation's breaks when left out.
    #[serde(default)]
    queue_pauses: Option<BTreeMap<QueueId, BTreeSet<ExtensionId>>>,
    /// Which extensions have a call ringing at them for a Pick up block to take, longest-ringing first.
    /// Nothing said means the office is quiet, so a pickup takes its `nothing_ringing` port — the
    /// honest default, since it is what a code pressed on a quiet afternoon does.
    #[serde(default)]
    ringing_elsewhere: Vec<ExtensionId>,
    /// What happens when a Pick up block tries to take one of those calls over. Nothing said takes it,
    /// which is the ordinary case; a refusal or silence is how a scenario takes the block's `failed`
    /// port.
    #[serde(default)]
    pickups: Option<PickUpAnswer>,
    /// What the carrier does with a call placed out through a trunk.
    #[serde(default)]
    outside: Option<OutsideAnswer>,
    /// What the voice bot does when a voice block hands it the caller: which option it reports, that it
    /// finished without one, that it could not be reached, or nothing at all. Left out, no bot answers —
    /// the shape of an organisation with no endpoint configured, and so what the designer shows by
    /// default rather than a happy path nobody asked for.
    #[serde(default)]
    bot: Option<BotAnswer>,
    /// What the voice bot says when a Prepare bot block tells it about the call: ready after so long,
    /// refusing, or nothing at all. Nothing said is ready at once, which is the ordinary case.
    #[serde(default)]
    prepare: Option<PrepareAnswer>,
    /// What the caller's side does with a REFER a voice bot's transfer sends. Nothing said refuses it.
    #[serde(default)]
    refer: Option<ReferAnswer>,
    /// What the destination of a bot's warm transfer says once it answers the consult. Nothing said never
    /// decides, so the consult's deadline does.
    #[serde(default)]
    consult: Option<ConsultAnswer>,
    /// What an announcement endpoint does when a remote announcement block asks it for audio. Nothing said
    /// is an endpoint that does not answer, so the block takes its `unavailable` port.
    #[serde(default)]
    remote_announcement: Option<RemoteAnnouncementAnswer>,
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

/// Why a scenario was not simulated.
#[derive(Debug)]
pub(crate) enum SimulationFailure {
    /// Something the caller can put right: the scenario, or the flow it runs.
    Refused(String),
    /// Every simulation slot of this instance is in use.
    Busy,
    /// The database could not answer.
    Server(siphon_pbx_core::Error),
    /// The simulation broke off; the cause is logged where it happened.
    Internal,
}

fn offset(start: jiff::Timestamp, at: jiff::Timestamp) -> u64 {
    u64::try_from(at.duration_since(start).as_millis()).unwrap_or(0)
}

/// Run `request` for the organisation, within the instance's simulation `slots`.
pub(crate) async fn run(
    database: &Database,
    tenant: &TenantId,
    slots: &Arc<Semaphore>,
    metrics: &Metrics,
    request: SimulateRequest,
) -> Result<SimulateResponse, SimulationFailure> {
    if request.keys.len() > MAX_KEYS {
        return Err(SimulationFailure::Refused(format!(
            "a scenario may press at most {MAX_KEYS} keys"
        )));
    }
    if request.caller_number.trim().is_empty() {
        return Err(SimulationFailure::Refused(
            "the scenario needs a caller number".to_owned(),
        ));
    }
    // Held until the simulator returns, even if the caller has gone by then.
    let slot = Arc::clone(slots)
        .try_acquire_owned()
        .map_err(|_| SimulationFailure::Busy)?;
    let time_zone = match request.time_zone {
        Some(zone) => zone,
        None => {
            organisation::get(database, tenant)
                .await
                .map_err(SimulationFailure::Server)?
                .time_zone
        }
    };
    let start = time_zone.instant(request.local_time).map_err(|error| {
        SimulationFailure::Refused(format!("the call time is out of range: {error}"))
    })?;
    let dialled_number = match request.dialled_number {
        Some(number) => number,
        None => flows::first_claimed_number(&request.flow).ok_or_else(|| {
            SimulationFailure::Refused(
                "the flow has no inbound number; give the scenario a dialled number".to_owned(),
            )
        })?,
    };
    // The directory as it stands now, not at the scenario's time: a read clears only an override that
    // has really lapsed, and one that lapses by the scenario's time is ended there by the executor.
    let seen = directory::load(database, tenant, jiff::Timestamp::now())
        .await
        .map_err(SimulationFailure::Server)?;
    let validation = validate(&request.flow, &seen);
    // The flows a go-to-flow block can hand the call to, as they are live now: the ones this flow names and,
    // transitively, the ones those name. Only those, so a simulation costs what the flow reaches.
    let live_flows = live_flows_reached(database, tenant, &request.flow)
        .await
        .map_err(SimulationFailure::Server)?;
    let scenario = Scenario {
        start,
        caller_number: request.caller_number,
        caller_name: request.caller_name,
        caller_withheld: request.caller_withheld,
        dialled_number: dialled_number.clone(),
        inbound: request.inbound,
        keys: request.keys,
        phones: request.phones,
        caller_hangs_up_at_ms: request.caller_hangs_up_at_ms,
        caller_leaves_no_message: request.caller_leaves_no_message,
        transcription: request.transcription,
        listening: request.listening,
        translation: request.translation,
        recording: request.recording,
        override_writes: request.override_writes,
        call_handling_writes: request.call_handling_writes,
        queue_logins: request.queue_logins,
        queue_pauses: request.queue_pauses,
        ringing_elsewhere: request.ringing_elsewhere,
        pickups: request.pickups,
        outside: request.outside,
        bot: request.bot,
        prepare: request.prepare,
        refer: request.refer,
        consult: request.consult,
        remote_announcement: request.remote_announcement,
        flows: live_flows,
        max_call_ms: DEFAULT_MAX_CALL_MS,
        // The simulator of a flow in the editor starts a call that is ringing: a placed call is run by tests.
        answered_on_arrival: false,
        // A simulation is one call over an empty ledger, so a pool picks its first bot and no bot is unreachable;
        // the organisation's zone only names the day its shares are counted on.
        unreachable_bots: BTreeSet::new(),
        // Nor is any trunk at its limit: a simulation holds no slot on a carrier.
        trunks_at_limit: BTreeSet::new(),
        bot_calls: BTreeMap::new(),
        bot_agent_answers_after_ms: 0,
        time_zone: Some(time_zone.as_str().to_owned()),
    };
    let flow = Arc::new(request.flow);
    let simulation = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        simulate_call(flow, &seen, &scenario)
    })
    .await
    .map_err(|error| {
        tracing::error!(%error, "a simulation was interrupted");
        SimulationFailure::Internal
    })?
    .map_err(|error| match error {
        SimulationError::Stalled => {
            tracing::error!(%error, %dialled_number, "a simulation stalled");
            SimulationFailure::Internal
        }
        SimulationError::UnknownPrompt(_) | SimulationError::TimeOutOfRange => {
            SimulationFailure::Refused(error.to_string())
        }
    })?;
    metrics.simulated();
    let path = simulation.path().into_iter().map(str::to_owned).collect();
    Ok(SimulateResponse {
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
    })
}

/// The live version of every flow `flow` hands a call to, and of every flow those hand it to in turn.
///
/// A flow that does not exist or has no live version is left out, which is what makes the block take its
/// `unavailable` port in the simulation as it does on a call. Each flow is read once however many blocks
/// name it, and a loop between flows ends because a flow already read is not read again.
async fn live_flows_reached(
    database: &Database,
    tenant: &TenantId,
    flow: &siphon_pbx_flow::model::Flow,
) -> Result<BTreeMap<siphon_pbx_flow::ids::FlowId, ScenarioFlow>, siphon_pbx_core::Error> {
    let mut found = BTreeMap::new();
    let mut asked: BTreeSet<siphon_pbx_flow::ids::FlowId> = BTreeSet::new();
    let mut pending = named_flows(flow);
    while let Some(id) = pending.pop() {
        if !asked.insert(id.clone()) {
            continue;
        }
        let stored = siphon_pbx_core::FlowId::from(&id);
        match flows::live_by_id(database, tenant, &stored).await {
            Ok(Some(live)) => {
                pending.extend(named_flows(&live.document));
                found.insert(
                    id,
                    ScenarioFlow {
                        version: live.version,
                        flow: live.document,
                    },
                );
            }
            // Not live, not this organisation's, or not an identifier at all: none of them can be entered.
            Ok(None) | Err(siphon_pbx_core::Error::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(found)
}

fn named_flows(flow: &siphon_pbx_flow::model::Flow) -> Vec<siphon_pbx_flow::ids::FlowId> {
    flow.references()
        .into_iter()
        .filter_map(|reference| match reference {
            siphon_pbx_flow::model::Reference::Flow(id) => Some(id.clone()),
            _ => None,
        })
        .collect()
}

pub async fn simulate(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    ApiJson(request): ApiJson<SimulateRequest>,
) -> ApiResult<Json<SimulateResponse>> {
    run(
        &state.database,
        acting.organisation(),
        &state.simulations,
        &state.metrics,
        request,
    )
    .await
    .map(Json)
    .map_err(|failure| match failure {
        SimulationFailure::Refused(message) => ApiError::invalid(message),
        SimulationFailure::Busy => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "busy",
            "every simulation slot is in use; try again in a moment",
        ),
        SimulationFailure::Server(error) => ApiError::from(error),
        SimulationFailure::Internal => ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the simulation could not be completed",
        ),
    })
}
