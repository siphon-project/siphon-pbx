//! `/flows/copilot` and `/flows/draft`: the flow copilot.
//!
//! An administrator describes what the calls should do, and this drafts a flow they review, simulate and
//! publish themselves. The drafting loop is [`siphon_pbx_core::ai::copilot`], which is sans-IO; this
//! module is the driver that carries each turn to the provider and, once a draft settles, runs the call
//! the model proposed through the **same simulator the simulate endpoint uses**.
//!
//! **Nothing here publishes, and nothing here saves.** The answer is a document. Publishing stays a
//! human action through `/flows/{id}/publish`, and the editor saves the draft through
//! `/flows/{id}/draft` exactly as it saves one somebody drew by hand, so the revision check, the
//! validation and the immutability of a published version are all untouched. There is no write to
//! `flows` on this path at all — a test asserts the flow list is unchanged by a drafting.
//!
//! **Why this is a route and not an MCP tool.** The MCP surface is read-only, and an external model can
//! already fetch the schema, draft a flow, validate it and simulate it through it — what it cannot do is
//! save one. Giving it a write path is a separate decision about letting an external client mutate an
//! organisation's flows, and it is not needed for this feature: the copilot is the *product*, so the
//! provider's key stays sealed on the server where the organisation put it, the brief never leaves the
//! organisation's own session, and the editor consumes one documented endpoint. The PR says this at
//! greater length.
//!
//! **The disclosure travels with the answer, and with the empty form.** `sends` comes from
//! [`Capability::FlowCopilot`] in Rust, so a console cannot show the copilot without showing what using
//! it sends; the availability route carries it even when no model is configured, so the page that offers
//! to set one up says what that would mean.

use axum::Json;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use siphon_pbx_core::ai::copilot::{
    self, ATTEMPTS, Context, CopilotError, Draft, Drafting, MAX_BRIEF_CHARS, Progress, Sharing,
};
use siphon_pbx_core::ai::providers::{self, Capability};
use siphon_pbx_core::directory;
use siphon_pbx_flow::model::Flow;
use siphon_pbx_flow::validate::Validation;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, ApiJson};
use crate::simulation::{self, SimulateRequest, SimulateResponse, SimulationFailure};

/// A drafting is an organisation's account with somebody else's service being spent, not something for a
/// cache to keep, and its answer carries the brief back in the model's own words.
fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// What the console needs to decide whether to offer the copilot at all, and what to say about it.
///
/// **Absent rather than broken is the point.** An organisation with no model set up is the ordinary
/// state: `model` is `null`, `available` is false, and the two disclosure sentences are still here so the
/// page can explain what setting one up would mean. Nothing else about the editor changes.
#[derive(Debug, Serialize)]
pub struct Availability {
    /// Whether a drafting would get as far as a provider.
    available: bool,
    /// Why not, where it is not: in a sentence an administrator can act on.
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable_because: Option<String>,
    /// The model that would be used, by the organisation's own name for it, with the host it is reached
    /// at. Never a key, and never a base URL with a credential in it.
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<NamedModel>,
    /// What a drafting sends off this machine, sharing the directory. Printed as it stands.
    sends: &'static str,
    /// What it sends instead when asked to work from the flow language alone.
    sends_without_the_directory: &'static str,
    /// The bound on how many times one drafting asks the model, so the console can say so rather than
    /// implying it will keep trying.
    attempts: u8,
    /// The longest brief the server will take, restated so the browser can count characters.
    max_brief_characters: usize,
}

#[derive(Debug, Serialize)]
pub struct NamedModel {
    name: String,
    endpoint_host: String,
}

/// Whether the organisation can draft, and what doing so would send.
///
/// The "exactly one" rule is the same one [`providers::configured_model_for`] applies on the drafting
/// path, read here from the same rows, so the console never offers a button that the next request
/// refuses as ambiguous.
pub async fn availability(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
) -> ApiResult<impl IntoResponse> {
    let models: Vec<_> = providers::list_models(&state.database, acting.organisation())
        .await?
        .into_iter()
        .filter(|model| model.capability == Capability::FlowCopilot)
        .collect();
    let (available, unavailable_because, model) = match models.as_slice() {
        [] => (
            false,
            Some(
                "No model is set up for drafting call flows. Add one under AI providers, and this page will say what using it sends."
                    .to_owned(),
            ),
            None,
        ),
        [one] => (
            true,
            None,
            Some(NamedModel {
                name: one.name.clone(),
                endpoint_host: one.endpoint_host.clone(),
            }),
        ),
        several => (
            false,
            Some(format!(
                "{} models are set up for drafting call flows, so which one to use is ambiguous. Leave one.",
                several.len()
            )),
            None,
        ),
    };
    Ok((
        no_store(),
        Json(Availability {
            available,
            unavailable_because,
            model,
            sends: Sharing::TheDirectory.sends(),
            sends_without_the_directory: Sharing::TheFlowLanguageOnly.sends(),
            attempts: ATTEMPTS,
            max_brief_characters: MAX_BRIEF_CHARS,
        }),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftRequest {
    /// What the administrator typed.
    brief: String,
    /// How much of the organisation's own data may go with it. Sharing the directory when a client does
    /// not say, which is what a client written before the choice existed meant and is what makes a
    /// publishable draft — and the answer says which applied, so nothing is assumed silently.
    #[serde(default = "share_the_directory")]
    sharing: Sharing,
}

fn share_the_directory() -> Sharing {
    Sharing::TheDirectory
}

/// A drafted flow, everything the validator says about it, and the call that shows it working.
#[derive(Serialize)]
pub struct DraftResponse {
    /// The document, as the editor saves one and the executor runs one.
    flow: Flow,
    /// What the validator says about it against the organisation's directory as it is now. The console
    /// reads publishability from this and from nothing else.
    validation: Validation,
    /// The model's own explanation, for a person to read. Untrusted text: bounded in core, and never
    /// interpreted here.
    notes: String,
    /// How many times the model was asked.
    asked: u8,
    /// Whether the copilot finished, or ran out of attempts with this as the best it had. A draft is
    /// answered either way — it is useful work and the issues are listed — but the two are not the same
    /// thing to show a person, so they are not collapsed into one field.
    settled: bool,
    /// What this drafting sent off the machine, in the sentence the console prints.
    sends: &'static str,
    /// The call the model proposed, run through the simulator. `null` where there was none to run or it
    /// could not be run, and then `demonstration_problem` says which.
    #[serde(skip_serializing_if = "Option::is_none")]
    demonstration: Option<SimulateResponse>,
    /// Why there is no demonstration. Never a reason to withhold the draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    demonstration_problem: Option<String>,
}

/// Draft a flow from a description.
///
/// The loop is: build the conversation from the brief, the flow language and (unless the narrower
/// sharing was asked for) the organisation's directory; ask the model; grade the answer with the one
/// validator; feed the errors back; stop at [`ATTEMPTS`]. Then simulate the call the model proposed.
pub async fn draft(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    ApiJson(body): ApiJson<DraftRequest>,
) -> ApiResult<impl IntoResponse> {
    let tenant = acting.organisation();
    // Refused before the key is opened and before anything is loaded: a brief that cannot be worked
    // from needs no credential and no round trip.
    copilot::checked_brief(&body.brief).map_err(ApiError::from)?;
    let model = providers::configured_model_for(
        &state.database,
        state.master_key.as_deref(),
        tenant,
        Capability::FlowCopilot,
    )
    .await?;
    // Loaded only for the sharing that discloses it. There is no flag to read the wrong way round: under
    // the narrower setting there is nothing in hand to send, and `Drafting::new` refuses the mismatch.
    let context = match body.sharing {
        Sharing::TheDirectory => {
            Some(Context::load(&state.database, tenant, jiff::Timestamp::now()).await?)
        }
        Sharing::TheFlowLanguageOnly => None,
    };
    let seen = directory::load(&state.database, tenant, jiff::Timestamp::now()).await?;
    let mut drafting =
        Drafting::new(&body.brief, body.sharing, context.as_ref()).map_err(ApiError::from)?;

    let (draft, settled) = loop {
        let answer = copilot::ask(&model, drafting.conversation())
            .await
            .map_err(ApiError::from)?;
        match drafting.read(&answer, &seen) {
            Progress::Drafted(draft) => break (draft, true),
            Progress::AskAgain { why } => {
                tracing::info!(
                    attempt = drafting.asked(),
                    attempts = ATTEMPTS,
                    %why,
                    "the copilot is asking the model to correct its draft"
                );
            }
            Progress::GaveUp { why, last } => match last {
                Some(draft) => {
                    tracing::info!(
                        attempts = ATTEMPTS,
                        %why,
                        "the copilot ran out of attempts and is answering with the draft it had"
                    );
                    break (*draft, false);
                }
                // Never a document at all, so there is nothing to show. Said as what it is rather than
                // as an empty draft, which would read as a copilot that drew nothing on purpose.
                None => {
                    return Err(ApiError::from(CopilotError::NeverADocument {
                        asked: drafting.asked(),
                        reason: why,
                    }));
                }
            },
        }
    };

    tracing::info!(
        model = %model.model_name,
        provider = %model.provider_name,
        asked = draft.asked,
        settled,
        publishable = draft.validation.is_publishable(),
        issues = draft.validation.issues.len(),
        sharing = ?body.sharing,
        nodes = draft.flow.nodes.len(),
        "a flow was drafted"
    );

    let (demonstration, demonstration_problem) = demonstrate(&state, tenant, &draft).await;
    Ok((
        no_store(),
        Json(DraftResponse {
            flow: draft.flow,
            validation: draft.validation,
            notes: draft.notes,
            asked: draft.asked,
            settled,
            sends: body.sharing.sends(),
            demonstration,
            demonstration_problem,
        }),
    ))
}

/// Run the call the model proposed, on the draft it proposed it for.
///
/// Through [`simulation::run`], which is the same function the simulate endpoint and the MCP tool call,
/// so the demonstration is the product's own simulator and not a second one. The scenario is assembled
/// as JSON and read back as a [`SimulateRequest`] deliberately: that is the one reader of a scenario, so
/// a field the endpoint would refuse is refused here too.
///
/// A demonstration that cannot be run never withholds the draft. The draft is the work; the
/// demonstration is the evidence beside it, and saying it is missing is better than discarding both.
async fn demonstrate(
    state: &AppState,
    tenant: &siphon_pbx_core::TenantId,
    draft: &Draft,
) -> (Option<SimulateResponse>, Option<String>) {
    let Some(proposed) = draft.demonstration.clone() else {
        return (
            None,
            Some("The model proposed no call to show the flow with.".to_owned()),
        );
    };
    // A draft with errors in it cannot be run: the simulator would be acting out a flow nobody can
    // publish, and a path through a broken flow is not evidence of anything.
    if !draft.validation.is_publishable() {
        return (
            None,
            Some(
                "The draft has errors, so there is nothing to demonstrate yet. Put them right in the editor and run the simulator from there."
                    .to_owned(),
            ),
        );
    }
    let Value::Object(mut fields) = proposed else {
        return (
            None,
            Some("The call the model proposed is not a scenario.".to_owned()),
        );
    };
    // The flow is the draft's, and it cannot be anything else for two reasons that do not overlap:
    // `copilot::parse` refuses an answer whose demonstration names a flow of its own (its test is
    // `a_demonstration_may_not_name_a_flow_of_its_own`), and the insert below is last, so whatever a
    // scenario held under that key is replaced rather than merged. A `remove` in between would read as
    // the protection while being incapable of ever firing, which is worse than not being there.
    let flow = match serde_json::to_value(&draft.flow) {
        Ok(flow) => flow,
        Err(error) => {
            tracing::error!(%error, "a drafted flow could not be serialised for its demonstration");
            return (
                None,
                Some("The draft could not be prepared for the simulator.".to_owned()),
            );
        }
    };
    fields.insert("flow".to_owned(), flow);
    let request: SimulateRequest = match serde_json::from_value(Value::Object(
        fields.into_iter().collect::<Map<String, Value>>(),
    )) {
        Ok(request) => request,
        Err(error) => {
            return (
                None,
                Some(format!(
                    "The call the model proposed is not one the simulator takes: {error}"
                )),
            );
        }
    };
    match simulation::run(
        &state.database,
        tenant,
        &state.simulations,
        &state.metrics,
        request,
    )
    .await
    {
        Ok(simulation) => (Some(simulation), None),
        Err(SimulationFailure::Refused(message)) => (
            None,
            Some(format!("The call the model proposed could not be run: {message}")),
        ),
        Err(SimulationFailure::Busy) => (
            None,
            Some(
                "Every simulation slot is in use, so the draft is not shown running. Try the simulator in a moment."
                    .to_owned(),
            ),
        ),
        Err(SimulationFailure::Server(error)) => {
            tracing::error!(%error, "a copilot demonstration could not be run");
            (
                None,
                Some("The draft could not be run just now.".to_owned()),
            )
        }
        Err(SimulationFailure::Internal) => (
            None,
            Some("The draft could not be run just now.".to_owned()),
        ),
    }
}
