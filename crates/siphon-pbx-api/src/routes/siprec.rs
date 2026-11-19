//! Recording calls another PBX sends us (SIPREC): whether an organisation takes them, and from which networks.
//!
//! The settings are an organisation's (see `siphon_pbx_core::siprec`), but who may change them is the
//! operator's call: the operator can always set them, from the console or with an `organisations:write`
//! token, and an organisation's administrators only while the operator lets organisations manage their own.
//! An organisation's write while it may not is 409.

use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::siprec::{self, DeploymentView, OrganisationSettings, OrganisationView};

use crate::AppState;
use crate::error::ApiResult;
use crate::routes::operator::organisation_id;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

/// The operator's switch, as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentSettings {
    pub organisations_may_manage_their_own: bool,
}

// ── the organisation's own ───────────────────────────────────────────────────────────────────────────

/// The organisation's SIPREC settings, and whether the operator lets it change them.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
) -> ApiResult<Json<OrganisationView>> {
    let connection = state.database.get().await?;
    Ok(Json(
        siprec::organisation(&*connection, acting.organisation()).await?,
    ))
}

/// Replace them. 409 while the operator does not let organisations manage their own, 422 for a network that
/// is not one, is too wide or is listed twice.
pub async fn put(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::DataSharing>,
    ApiJson(body): ApiJson<OrganisationSettings>,
) -> ApiResult<Json<OrganisationView>> {
    Ok(Json(
        siprec::set_organisation(&state.database, Actor::User(&user), &user.tenant_id, &body)
            .await?,
    ))
}

// ── the operator's ───────────────────────────────────────────────────────────────────────────────────

/// Whether organisations may manage their own SIPREC settings.
pub async fn operator_policy(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<DeploymentView>> {
    let connection = state.database.get().await?;
    Ok(Json(siprec::deployment(&*connection).await?))
}

/// Let organisations manage their own, or stop them. What they set stays in force either way.
pub async fn operator_set_policy(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<DeploymentSettings>,
) -> ApiResult<Json<DeploymentView>> {
    Ok(Json(
        siprec::set_deployment(
            &state.database,
            &operator,
            body.organisations_may_manage_their_own,
        )
        .await?,
    ))
}

/// An organisation's SIPREC settings, from the console or with an `organisations:read` token.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<OrganisationView>> {
    let tenant = organisation_id(&id)?;
    let connection = state.database.get().await?;
    Ok(Json(siprec::organisation(&*connection, &tenant).await?))
}

/// Replace an organisation's SIPREC settings from the console or with an `organisations:write` token,
/// recorded in the organisation's own audit log as the operator. Never refused for the operator's switch.
pub async fn operator_put(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<OrganisationSettings>,
) -> ApiResult<Json<OrganisationView>> {
    let tenant = organisation_id(&id)?;
    let written =
        siprec::set_organisation(&state.database, Actor::Operator(&operator), &tenant, &body)
            .await?;
    tracing::info!(
        organisation = %tenant,
        operator = %operator.operator_id,
        enabled = written.enabled,
        sources = written.sources.len(),
        "an organisation's SIPREC recording settings were set by the operator"
    );
    Ok(Json(written))
}
