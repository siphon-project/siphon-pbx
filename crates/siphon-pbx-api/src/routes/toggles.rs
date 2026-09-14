//! `/toggles`

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::toggles::{self, Toggle, ToggleSettings};
use siphon_pbx_flow::ids::ToggleId;

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentUser};

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Toggle>>> {
    Ok(Json(toggles::list(&state.database, &user.tenant_id).await?))
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<ToggleSettings>,
) -> ApiResult<(StatusCode, Json<Toggle>)> {
    let created =
        toggles::create(&state.database, Actor::User(&user), &user.tenant_id, &body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ToggleSettings>,
) -> ApiResult<Json<Toggle>> {
    Ok(Json(
        toggles::update(
            &state.database,
            Actor::User(&user),
            &user.tenant_id,
            &ToggleId::from(id),
            &body,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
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
