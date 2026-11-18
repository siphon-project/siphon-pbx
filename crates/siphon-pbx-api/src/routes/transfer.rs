//! `/settings/transfer-destinations`: where the organisation's voice bot may hand a caller on, and the
//! operator's read and write of the same, and its deployment-wide policy on any number.
//!
//! Reading and writing are an administrator's (members are kept out by [`Acting`] and [`Destroying`]). A write
//! replaces the whole list, so it removes whatever it leaves out, and takes [`Destroying`]: an operator acting as
//! the organisation does not delete, and sets the list over its own route instead, recorded in the
//! organisation's own audit log as the operator. That route takes an operator token with `organisations:write`,
//! so a provisioning system can set an organisation's destinations from its own records.

use axum::Json;
use axum::extract::{Path, State};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::transfer_destinations::{
    self, TransferPolicy, TransferSettings, TransferSettingsView,
};

use crate::AppState;
use crate::error::ApiResult;
use crate::routes::operator::organisation_id;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

/// The organisation's transfer destinations, whether it allows any number, and whether the operator lets it.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
) -> ApiResult<Json<TransferSettingsView>> {
    Ok(Json(
        transfer_destinations::get(&state.database, acting.organisation()).await?,
    ))
}

/// Replace them. 409 `any_number_not_allowed` when it turns any number on while the operator forbids it, 409
/// `conflict` when it leaves out a destination a flow's voice block still names, and 422 when a destination does
/// not hold up against the organisation's own extensions and queues.
pub async fn put(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Integrations>,
    ApiJson(body): ApiJson<TransferSettings>,
) -> ApiResult<Json<TransferSettingsView>> {
    Ok(Json(
        transfer_destinations::replace(&state.database, Actor::User(&user), &user.tenant_id, &body)
            .await?,
    ))
}

/// An organisation's transfer settings, read from the console or with an `organisations:read` token.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<TransferSettingsView>> {
    let tenant = organisation_id(&id)?;
    Ok(Json(
        transfer_destinations::get(&state.database, &tenant).await?,
    ))
}

/// Replace an organisation's transfer settings from the console or with an `organisations:write` token,
/// recorded in the organisation's own audit log as the operator.
pub async fn operator_put(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<TransferSettings>,
) -> ApiResult<Json<TransferSettingsView>> {
    let tenant = organisation_id(&id)?;
    let written =
        transfer_destinations::replace(&state.database, Actor::Operator(&operator), &tenant, &body)
            .await?;
    tracing::info!(
        organisation = %tenant,
        operator = %operator.operator_id,
        destinations = written.destinations.len(),
        allow_any_number = written.allow_any_number,
        "an organisation's transfer destinations were set by the operator"
    );
    Ok(Json(written))
}

/// Whether organisations may let their voice bot send a caller to any number.
pub async fn operator_policy(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<TransferPolicy>> {
    Ok(Json(transfer_destinations::policy(&state.database).await?))
}

/// Set it, for every organisation at once. Recorded in the deployment's audit log when it changes.
pub async fn operator_set_policy(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<TransferPolicy>,
) -> ApiResult<Json<TransferPolicy>> {
    Ok(Json(
        transfer_destinations::set_policy(&state.database, &operator, body).await?,
    ))
}
