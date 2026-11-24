//! How long data is kept, and legal hold.
//!
//! Two layers, as `siphon_pbx_core::retention` has them: the operator's policy (a default and a range per
//! kind, and whether organisations may choose), and an organisation's own value within it. The operator may
//! also set one organisation's value, which applies even where organisations may not change the kind.
//!
//! **Only kinds a sweep enforces are accepted**: a policy for data nothing deletes would be a setting that
//! does nothing, so the others are 422. A write is 409 while a node that does not know retention is live.
//!
//! Legal hold: the operator holds a whole organisation (the console only, never a token); an organisation
//! holds a single call, and cannot lift one the operator placed.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::error::Error;
use siphon_pbx_core::retention::{
    self, Hold, Kind, OrganisationEntry, OrganisationView, PolicyView,
};

use crate::AppState;
use crate::error::ApiResult;
use crate::routes::operator::organisation_id;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

/// A value for one kind, in days.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Days {
    pub days: i32,
}

/// A call's hold as it now stands.
#[derive(Debug, Serialize)]
pub struct CallHold {
    pub legal_hold: Hold,
}

/// An organisation's hold as it now stands.
#[derive(Debug, Serialize)]
pub struct OrganisationHold {
    pub held: bool,
}

fn kind_named(name: &str) -> ApiResult<Kind> {
    Ok(Kind::parse(name).ok_or(Error::NotFound("kind of data"))?)
}

async fn organisation_view(
    state: &AppState,
    tenant: &siphon_pbx_core::TenantId,
) -> ApiResult<OrganisationView> {
    let connection = state.database.get().await?;
    Ok(retention::organisation(&*connection, tenant, state.retention_fallbacks).await?)
}

// ── the organisation's ───────────────────────────────────────────────────────────────────────────────

/// What the operator bounded for this organisation, its own values and what each kind is kept for now.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
) -> ApiResult<Json<OrganisationView>> {
    Ok(Json(
        organisation_view(&state, acting.organisation()).await?,
    ))
}

/// Set how long `kind` is kept. 409 while the operator does not let organisations change it, 422 for a value
/// outside the operator's range and for a kind that is not swept.
///
/// [`Destroying`]: a shorter window deletes data nobody can bring back.
pub async fn put(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Settings>,
    Path(kind): Path<String>,
    ApiJson(body): ApiJson<Days>,
) -> ApiResult<Json<OrganisationView>> {
    let kind = kind_named(&kind)?;
    retention::set_choice(
        &state.database,
        siphon_pbx_core::audit::Actor::User(&user),
        &user.tenant_id,
        kind,
        body.days,
    )
    .await?;
    Ok(Json(organisation_view(&state, &user.tenant_id).await?))
}

/// Go back to the operator's default for `kind`.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Settings>,
    Path(kind): Path<String>,
) -> ApiResult<StatusCode> {
    let kind = kind_named(&kind)?;
    retention::clear_choice(
        &state.database,
        siphon_pbx_core::audit::Actor::User(&user),
        &user.tenant_id,
        kind,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Hold one call: nothing about it is deleted by age until it is released. A hold an operator in the
/// organisation's view places is the operator's.
pub async fn hold_call(
    State(state): State<AppState>,
    acting: Acting<section::Calls>,
    Path(id): Path<String>,
) -> ApiResult<Json<CallHold>> {
    let legal_hold = retention::hold_call(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &id,
    )
    .await?;
    Ok(Json(CallHold { legal_hold }))
}

/// Release a call the organisation held. 409 for one the operator holds.
///
/// [`Destroying`]: releasing a hold lets the call's data be deleted.
pub async fn release_call(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Calls>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    retention::release_call(
        &state.database,
        siphon_pbx_core::audit::Actor::User(&user),
        &user.tenant_id,
        &id,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── the operator's ───────────────────────────────────────────────────────────────────────────────────

/// The deployment's policy: every kind, with its rule where it has one, and the limits.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<PolicyView>> {
    let connection = state.database.get().await?;
    Ok(Json(
        retention::policy_view(&*connection, state.retention_fallbacks).await?,
    ))
}

/// Replace the whole policy: a kind left out has its rule removed. 422 for a range that is not one, a kind
/// that is not swept or a limit that is not honoured.
pub async fn operator_put(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<retention::Policy>,
) -> ApiResult<Json<PolicyView>> {
    retention::apply_policy(&state.database, &operator, &body, true).await?;
    let connection = state.database.get().await?;
    Ok(Json(
        retention::policy_view(&*connection, state.retention_fallbacks).await?,
    ))
}

/// Every organisation with what its kinds are kept for and whether it is held.
pub async fn operator_organisations(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<Vec<OrganisationEntry>>> {
    let connection = state.database.get().await?;
    Ok(Json(
        retention::organisations(&*connection, state.retention_fallbacks).await?,
    ))
}

/// Set one organisation's value for `kind`, from the console or with an `organisations:write` token. It
/// applies even where organisations may not change the kind.
pub async fn operator_put_value(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, kind)): Path<(String, String)>,
    ApiJson(body): ApiJson<Days>,
) -> ApiResult<Json<OrganisationView>> {
    let tenant = organisation_id(&id)?;
    let kind = kind_named(&kind)?;
    retention::set_choice(
        &state.database,
        siphon_pbx_core::audit::Actor::Operator(&operator),
        &tenant,
        kind,
        body.days,
    )
    .await?;
    Ok(Json(organisation_view(&state, &tenant).await?))
}

/// Remove an organisation's value for `kind`, whoever set it.
pub async fn operator_delete_value(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, kind)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let tenant = organisation_id(&id)?;
    let kind = kind_named(&kind)?;
    retention::clear_choice(
        &state.database,
        siphon_pbx_core::audit::Actor::Operator(&operator),
        &tenant,
        kind,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Hold a whole organisation: nothing of it is deleted by age until it is released. The console only.
pub async fn operator_hold(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<OrganisationHold>> {
    let tenant = organisation_id(&id)?;
    let held = retention::set_organisation_hold(&state.database, &operator, &tenant, true).await?;
    Ok(Json(OrganisationHold { held }))
}

/// Release an organisation. The console only.
pub async fn operator_release(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<OrganisationHold>> {
    let tenant = organisation_id(&id)?;
    let held = retention::set_organisation_hold(&state.database, &operator, &tenant, false).await?;
    Ok(Json(OrganisationHold { held }))
}

/// Release a call of an organisation, whoever held it: the operator's to lift where the organisation's cannot.
pub async fn operator_release_call(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, call_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let tenant = organisation_id(&id)?;
    retention::release_call(
        &state.database,
        siphon_pbx_core::audit::Actor::Operator(&operator),
        &tenant,
        &call_id,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
