//! `/queues`

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::queues::{self, QueueRecord};
use siphon_pbx_flow::ids::QueueId;
use siphon_pbx_flow::queue::QueueSettings;

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentUser};

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<QueueRecord>>> {
    Ok(Json(queues::list(&state.database, &user.tenant_id).await?))
}

pub async fn get(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<QueueRecord>> {
    Ok(Json(
        queues::get(&state.database, &user.tenant_id, &QueueId::from(id)).await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<QueueSettings>,
) -> ApiResult<(StatusCode, Json<QueueRecord>)> {
    let created =
        queues::create(&state.database, Actor::User(&user), &user.tenant_id, &body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<QueueSettings>,
) -> ApiResult<Json<QueueRecord>> {
    Ok(Json(
        queues::update(
            &state.database,
            Actor::User(&user),
            &user.tenant_id,
            &QueueId::from(id),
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
    queues::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &QueueId::from(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
