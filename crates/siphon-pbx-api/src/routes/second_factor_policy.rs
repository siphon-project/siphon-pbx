//! Whether the organisation's users must have a second factor, which an administrator turns on for their
//! organisation. The deployment's own switch sits above it and cannot be turned off from here.

use axum::Json;
use axum::extract::State;
use serde::Deserialize;
use siphon_pbx_core::second_factor_policy::{self, OrganisationPolicy};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, HandlingASecret};

/// The requirement on the organisation: whether it applies, whether the deployment is what makes it
/// apply, and the days an account has to enrol.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
) -> ApiResult<Json<OrganisationPolicy>> {
    Ok(Json(
        second_factor_policy::organisation_policy(&state.database, acting.organisation()).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyBody {
    required: bool,
}

/// Require a second factor of the organisation's users, or stop requiring it. The administrator's own
/// account takes the same footing: turning it on needs them to have a factor first (409 `enrol_first`), and
/// it cannot be turned off while the deployment requires it (409 `second_factor_required`). An operator
/// acting as the organisation is refused: whether its people need a second factor is the organisation's.
pub async fn put(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::AdminOnly>,
    ApiJson(body): ApiJson<PolicyBody>,
) -> ApiResult<Json<OrganisationPolicy>> {
    let saved = second_factor_policy::set_organisation_requirement(
        &state.database,
        &user,
        &user.tenant_id,
        body.required,
    )
    .await?;
    tracing::info!(
        organisation = %user.tenant_id,
        user = %user.user_id,
        required = body.required,
        "the organisation's second factor requirement was set"
    );
    Ok(Json(saved))
}
