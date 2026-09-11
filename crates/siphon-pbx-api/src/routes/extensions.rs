//! `/extensions`

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use siphon_pbx_core::extensions::{self, Extension, ExtensionUpdate};
use siphon_pbx_flow::ids::ExtensionId;

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentUser};

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Extension>>> {
    Ok(Json(
        extensions::list(&state.database, &user.tenant_id).await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<Extension>,
) -> ApiResult<(StatusCode, Json<Extension>)> {
    let created = extensions::create(&state.database, &user.tenant_id, &body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<ExtensionUpdate>,
) -> ApiResult<Json<Extension>> {
    let number = ExtensionId::from(number);
    Ok(Json(
        extensions::update(&state.database, &user.tenant_id, &number, &body).await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(number): Path<String>,
) -> ApiResult<StatusCode> {
    extensions::delete(&state.database, &user.tenant_id, &ExtensionId::from(number)).await?;
    Ok(StatusCode::NO_CONTENT)
}
