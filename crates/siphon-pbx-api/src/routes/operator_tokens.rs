//! `/operator/tokens`: the operator's API tokens. Every route here is a session's only
//! ([`crate::operator_access::ROUTES`]), so a token can neither list, issue nor revoke one.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::OperatorTokenId;
use siphon_pbx_core::operator_tokens::{self, NewOperatorToken, OperatorToken};

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentOperator};

/// Every operator's tokens. Never a token itself.
pub async fn list(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<Vec<OperatorToken>>> {
    Ok(Json(operator_tokens::list(&state.database).await?))
}

/// Issue a token acting as the signed-in operator. It is in this answer and nowhere else, so the answer must
/// not be cached.
pub async fn issue(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<NewOperatorToken>,
) -> ApiResult<impl IntoResponse> {
    let issued = operator_tokens::issue(&state.database, &operator, &body).await?;
    tracing::info!(operator = %operator.operator_id, token = %issued.details.id, "operator token issued");
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(issued),
    ))
}

/// Revoke a token, whichever operator issued it: it stops working at once.
pub async fn revoke(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let id = OperatorTokenId::new(id);
    operator_tokens::revoke(&state.database, &operator, &id).await?;
    tracing::info!(operator = %operator.operator_id, token = %id, "operator token revoked");
    Ok(StatusCode::NO_CONTENT)
}
