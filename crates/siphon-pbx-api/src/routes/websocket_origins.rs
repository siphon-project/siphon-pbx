//! `/organisation/websocket-origins`: the origins that may open the organisation's WebSocket SIP (`/sip`) from
//! a browser, and the operator's read and write of the same.
//!
//! The list is the organisation's own security setting, an administrator's (or an operator acting as the
//! organisation, who may read it; a write replaces the whole list and so removes whatever it leaves out, which
//! takes [`Destroying`]). An operator sets it from their own route, recorded in the organisation's audit log as
//! the operator, so a provisioning system can set an organisation up with its own site's origin. An empty list
//! enforces nothing. See `siphon_pbx_core::websocket_origins` for what it does and does not protect.

use axum::Json;
use axum::extract::{Path, State};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::websocket_origins::{self, Origins};

use crate::AppState;
use crate::error::ApiResult;
use crate::routes::operator::organisation_id;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

/// The organisation's list.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
) -> ApiResult<Json<Origins>> {
    Ok(Json(
        websocket_origins::list(&state.database, acting.organisation()).await?,
    ))
}

/// Replace it. 422 for an entry that is not an origin the list takes, a list over the cap or one that names an
/// origin twice.
pub async fn put(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Settings>,
    ApiJson(body): ApiJson<Origins>,
) -> ApiResult<Json<Origins>> {
    Ok(Json(
        websocket_origins::replace(&state.database, Actor::User(&user), &user.tenant_id, &body)
            .await?,
    ))
}

/// An organisation's list, from the console or with an `organisations:read` token.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Origins>> {
    let tenant = organisation_id(&id)?;
    Ok(Json(
        websocket_origins::list(&state.database, &tenant).await?,
    ))
}

/// Replace an organisation's list from the console or with an `organisations:write` token, recorded in the
/// organisation's own audit log as the operator.
pub async fn operator_put(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Origins>,
) -> ApiResult<Json<Origins>> {
    let tenant = organisation_id(&id)?;
    let written =
        websocket_origins::replace(&state.database, Actor::Operator(&operator), &tenant, &body)
            .await?;
    tracing::info!(
        organisation = %tenant,
        operator = %operator.operator_id,
        origins = written.origins.len(),
        "an organisation's websocket origins were set by the operator"
    );
    Ok(Json(written))
}
