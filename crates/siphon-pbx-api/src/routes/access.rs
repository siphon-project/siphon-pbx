//! `/settings/access`: the organisation's own rules about which addresses may use its web interface, and the
//! operator's read of them and way to clear them.
//!
//! The rules are enforced by the site middleware ([`crate::site::resolve`]) on the organisation's own
//! hostnames and nowhere else. A change here forgets this process's copy of the organisation's rules at
//! once, so the next request is decided by the rules as they now stand.
//!
//! Adding and removing are an administrator's (members are kept out by [`Acting`] and [`Destroying`]), and
//! an operator acting as the organisation may add one too but, as with every deletion, not remove one. Both
//! refuse a change that would shut out the address it was made from.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use siphon_pbx_core::AccessRuleId;
use siphon_pbx_core::access_rules::{self, AccessRule, NewAccessRule};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::tenants;

use crate::AppState;
use crate::client_address::ClientAddress;
use crate::error::ApiResult;
use crate::routes::operator::organisation_id;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

/// The organisation's rules: deny rules first, then allow rules.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
) -> ApiResult<Json<Vec<AccessRule>>> {
    Ok(Json(
        access_rules::list(&state.database, acting.organisation()).await?,
    ))
}

/// Add a rule. 409 `access_would_refuse_you` when the rules with it would refuse the address this request
/// came from.
pub async fn add(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    ClientAddress(address): ClientAddress,
    ApiJson(body): ApiJson<NewAccessRule>,
) -> ApiResult<impl IntoResponse> {
    let tenant = acting.organisation().clone();
    let added = access_rules::add(
        &state.database,
        acting.audit_actor(),
        &tenant,
        &body,
        address,
    )
    .await?;
    state.access_rules.forget(&tenant);
    Ok((StatusCode::CREATED, Json(added)))
}

/// Remove a rule. 409 `access_would_refuse_you` when the rules without it would refuse the address this
/// request came from.
pub async fn remove(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::AdminOnly>,
    ClientAddress(address): ClientAddress,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    access_rules::remove(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &AccessRuleId::new(id),
        address,
    )
    .await?;
    state.access_rules.forget(&user.tenant_id);
    Ok(StatusCode::NO_CONTENT)
}

/// An organisation's rules, read from the console.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<AccessRule>>> {
    let tenant = organisation_id(&id)?;
    // 404 for an organisation that does not exist, rather than an empty list that reads as "open".
    tenants::get(&state.database, &tenant).await?;
    Ok(Json(access_rules::list(&state.database, &tenant).await?))
}

/// Remove every rule of an organisation from the console, which leaves it open to every address: the way back
/// for an organisation that has shut itself out. Recorded in the organisation's own audit log as the
/// operator.
pub async fn operator_clear(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let tenant = organisation_id(&id)?;
    let removed = access_rules::clear(&state.database, Actor::Operator(&operator), &tenant).await?;
    state.access_rules.forget(&tenant);
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, removed, "an organisation's access rules were cleared from the console");
    Ok(StatusCode::NO_CONTENT)
}
