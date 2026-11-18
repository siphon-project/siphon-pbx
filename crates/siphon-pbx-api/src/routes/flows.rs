//! `/flows` and `/validate`.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::flows::{self, FlowRecord, FlowSummary, FlowVersion, PublishOutcome};
use siphon_pbx_core::{FlowId, TenantId, directory};
use siphon_pbx_flow::model::{Flow, FlowDirection};
use siphon_pbx_flow::validate::{Validation, validate_as as validate_flow};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
) -> ApiResult<Json<Vec<FlowSummary>>> {
    Ok(Json(
        flows::list(&state.database, acting.organisation()).await?,
    ))
}

/// A flow and what the validator says about its draft right now.
#[derive(Serialize)]
pub struct FlowWithValidation {
    #[serde(flatten)]
    flow: FlowRecord,
    validation: Validation,
}

/// What the validator says about `flow` against the organisation's directory as it is now. The validate
/// endpoint, the flow routes and the MCP tools all ask through this.
///
/// `own` is which of the organisation's flows `flow` is, when it is one: the validator needs it to refuse a
/// go-to-flow block that names the flow it is in.
pub(crate) async fn validation(
    database: &Database,
    tenant: &TenantId,
    own: Option<&FlowId>,
    flow: &Flow,
) -> siphon_pbx_core::Result<Validation> {
    let seen = directory::load(database, tenant, jiff::Timestamp::now()).await?;
    let own = own.map(siphon_pbx_flow::ids::FlowId::from);
    Ok(validate_flow(flow, own.as_ref(), &seen))
}

/// `flow` with what the validator says about its draft. The flow routes and the MCP tools answer with
/// this.
pub(crate) async fn with_validation(
    database: &Database,
    tenant: &TenantId,
    flow: FlowRecord,
) -> siphon_pbx_core::Result<FlowWithValidation> {
    let validation = validation(database, tenant, Some(&flow.summary.id), &flow.draft).await?;
    Ok(FlowWithValidation { flow, validation })
}

pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    Path(id): Path<String>,
) -> ApiResult<Json<FlowWithValidation>> {
    let flow = flows::get(&state.database, acting.organisation(), &FlowId::new(id)).await?;
    Ok(Json(
        with_validation(&state.database, acting.organisation(), flow).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewFlow {
    name: String,
    /// Which way its calls go. Inbound when a client does not say, so a client written before
    /// outbound flows existed keeps making the flows it meant to.
    #[serde(default = "inbound")]
    direction: FlowDirection,
}

fn inbound() -> FlowDirection {
    FlowDirection::Inbound
}

pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    ApiJson(body): ApiJson<NewFlow>,
) -> ApiResult<(StatusCode, Json<FlowWithValidation>)> {
    let flow = flows::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &body.name,
        body.direction,
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(with_validation(&state.database, acting.organisation(), flow).await?),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftBody {
    /// The revision the edit started from.
    revision: i32,
    flow: Flow,
}

pub async fn save_draft(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<DraftBody>,
) -> ApiResult<Json<FlowWithValidation>> {
    let flow = flows::save_draft(
        &state.database,
        acting.organisation(),
        &FlowId::new(id),
        body.revision,
        &body.flow,
    )
    .await?;
    Ok(Json(
        with_validation(&state.database, acting.organisation(), flow).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishBody {
    revision: i32,
}

/// Publish the draft. A draft with errors is answered 422 with the validation.
pub async fn publish(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PublishBody>,
) -> ApiResult<Response> {
    let seen = directory::load(
        &state.database,
        acting.organisation(),
        jiff::Timestamp::now(),
    )
    .await?;
    let outcome = flows::publish(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &FlowId::new(id),
        body.revision,
        &seen,
    )
    .await?;
    let status = match outcome {
        PublishOutcome::Published { .. } => {
            state.metrics.flow_published();
            StatusCode::OK
        }
        PublishOutcome::Refused { .. } => StatusCode::UNPROCESSABLE_ENTITY,
    };
    Ok((status, Json(outcome)).into_response())
}

pub async fn versions(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<FlowVersion>>> {
    Ok(Json(
        flows::versions(&state.database, acting.organisation(), &FlowId::new(id)).await?,
    ))
}

pub async fn version(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    Path((id, version)): Path<(String, i32)>,
) -> ApiResult<Json<Flow>> {
    Ok(Json(
        flows::version(
            &state.database,
            acting.organisation(),
            &FlowId::new(id),
            version,
        )
        .await?,
    ))
}

#[derive(Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum MakeLive {
    Live {
        #[serde(flatten)]
        flow: FlowRecord,
    },
    Refused {
        validation: Validation,
    },
}

/// Make a published version live again. One that no longer validates is answered 422.
pub async fn make_live(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    Path((id, version)): Path<(String, i32)>,
) -> ApiResult<Response> {
    let seen = directory::load(
        &state.database,
        acting.organisation(),
        jiff::Timestamp::now(),
    )
    .await?;
    let result = flows::make_live(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &FlowId::new(id),
        version,
        &seen,
    )
    .await?;
    Ok(match result {
        Ok(flow) => (StatusCode::OK, Json(MakeLive::Live { flow })).into_response(),
        Err(validation) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(MakeLive::Refused { validation }),
        )
            .into_response(),
    })
}

pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Flows>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    flows::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &FlowId::new(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidateBody {
    flow: Flow,
    /// Which of the organisation's flows the document is the unsaved state of, when it is one. Without it a
    /// go-to-flow block naming the flow it is in cannot be told from one naming another.
    #[serde(default)]
    flow_id: Option<FlowId>,
}

/// Validate a flow document (usually the editor's unsaved state) against the directory.
pub async fn validate(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
    ApiJson(body): ApiJson<ValidateBody>,
) -> ApiResult<Json<Validation>> {
    Ok(Json(
        validation(
            &state.database,
            acting.organisation(),
            body.flow_id.as_ref(),
            &body.flow,
        )
        .await?,
    ))
}
