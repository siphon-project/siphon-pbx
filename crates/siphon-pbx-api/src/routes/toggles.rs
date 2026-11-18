//! `/toggles`

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::toggles::{self, Toggle, ToggleSettings};
use siphon_pbx_flow::ids::ToggleId;

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
) -> ApiResult<Json<Vec<Toggle>>> {
    Ok(Json(
        toggles::list(&state.database, acting.organisation()).await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
    ApiJson(body): ApiJson<ToggleSettings>,
) -> ApiResult<(StatusCode, Json<Toggle>)> {
    let created = toggles::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ToggleSettings>,
) -> ApiResult<Json<Toggle>> {
    Ok(Json(
        toggles::update(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &ToggleId::from(id),
            &body,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Schedules>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    toggles::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &ToggleId::from(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
