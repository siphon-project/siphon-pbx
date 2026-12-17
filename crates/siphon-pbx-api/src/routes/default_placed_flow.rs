//! `/operator/organisations/{id}/default-placed-flow`: the flow an organisation's placed calls run, from the
//! console or with a `flows:write` token. What the flow is, and how it is checked, made and amended, is
//! [`siphon_pbx_core::default_placed_flow`]; these handlers only say which organisation and which answer.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use serde::Serialize;
use siphon_pbx_core::FlowId;
use siphon_pbx_core::default_placed_flow::{self, PlacedFlowRequest};
use siphon_pbx_core::flows::Amended;

use super::extensions::organisation;
use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentOperator};

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// What making the flow answers.
#[derive(Serialize)]
struct PlacedFlowMade {
    flow_id: FlowId,
    flow_name: String,
}

/// Give an organisation the flow its placed calls run (an announcement when one is chosen, the recording, then
/// a voice bot), published: 201 with its id and name. The body is [`PlacedFlowRequest`].
///
/// 409 `flow_exists`, with the id, when the organisation has a flow of that name, so a retry recognises it and
/// a second flow is made by giving another `name`; 409 `no_deployment_voice_bot` when `operator` is asked for
/// and the deployment has none; 422 `invalid`, the message beginning with the field, for a `voice_bot`,
/// `announcement`, `max_secs` or `name` that is wrong.
pub async fn operator_apply(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PlacedFlowRequest>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let made = default_placed_flow::apply(&state.database, &operator, &tenant, &body).await?;
    state.metrics.flow_published();
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, flow = %made.id, "the default placed-call flow was made by the operator");
    Ok((
        StatusCode::CREATED,
        no_store(),
        Json(PlacedFlowMade {
            flow_id: made.id,
            flow_name: made.name,
        }),
    ))
}

/// What amending the flow answers.
#[derive(Serialize)]
struct PlacedFlowAmended {
    flow_id: FlowId,
    flow_name: String,
    live_version: i32,
}

/// Set the organisation's flow of the body's name (the default name when it names none) to the body, as a new
/// published version: 201; or 200, writing nothing, when the live version already is that. 404 `not_found`
/// when the organisation has no flow of that name; the refusals of [`operator_apply`] otherwise.
pub async fn operator_amend(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PlacedFlowRequest>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let (flow, amended) =
        default_placed_flow::amend(&state.database, &operator, &tenant, &body).await?;
    let (status, version) = match amended {
        Amended::Published { version } => {
            state.metrics.flow_published();
            tracing::info!(organisation = %tenant, operator = %operator.operator_id, flow = %flow.id, version, "the default placed-call flow was amended by the operator");
            (StatusCode::CREATED, version)
        }
        Amended::Unchanged { version } => (StatusCode::OK, version),
    };
    Ok((
        status,
        no_store(),
        Json(PlacedFlowAmended {
            flow_id: flow.id,
            flow_name: flow.name,
            live_version: version,
        }),
    ))
}
