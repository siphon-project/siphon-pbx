//! `/tokens`: the organisation's API tokens.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::ApiTokenId;
use siphon_pbx_core::api_tokens::{self, ApiToken, NewToken};
use siphon_pbx_core::audit::Actor;

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, HandlingASecret};

/// The organisation's tokens, by name. Never a token itself.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
) -> ApiResult<Json<Vec<ApiToken>>> {
    Ok(Json(
        api_tokens::list(&state.database, acting.organisation()).await?,
    ))
}

/// Issue a token. It is in this answer and nowhere else, so the answer must not be cached.
pub async fn issue(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::AdminOnly>,
    ApiJson(body): ApiJson<NewToken>,
) -> ApiResult<impl IntoResponse> {
    let issued =
        api_tokens::issue(&state.database, Actor::User(&user), &user.tenant_id, &body).await?;
    tracing::info!(organisation = %user.tenant_id, token = %issued.details.id, "API token issued");
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(issued),
    ))
}

/// Revoke a token: it stops working at once.
pub async fn revoke(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::AdminOnly>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let id = ApiTokenId::new(id);
    api_tokens::revoke(&state.database, Actor::User(&user), &user.tenant_id, &id).await?;
    tracing::info!(organisation = %user.tenant_id, token = %id, "API token revoked");
    Ok(StatusCode::NO_CONTENT)
}
