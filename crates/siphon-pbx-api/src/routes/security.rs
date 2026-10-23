//! `/operator/security/geo`: the deployment's own country and network rules, and the state of the databases
//! they place addresses by. The operator's alone, at the console, and never an operator token's: a rule
//! applies to every organisation, every call and every phone at once.
//!
//! The rules are enforced by the site middleware ([`crate::site::resolve`]) on every site, by the call
//! resolver and by the registration check (`/internal/registration-access`). A change here forgets this
//! process's copy at once, which all three share.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::geo::{self, GeoRules, GeoStatus};

use crate::AppState;
use crate::client_address::ClientAddress;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentOperator};

/// The databases, the rules, and which rules are being ignored for want of their database.
pub async fn geo_status(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<GeoStatus>> {
    Ok(Json(state.geo.status(&state.database).await?))
}

/// Replace the rules. 409 `geo_database_missing` for a rule whose database is not loaded, 409
/// `access_would_refuse_you` when the rules would refuse the address this request came from.
pub async fn set_geo_rules(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ClientAddress(address): ClientAddress,
    ApiJson(rules): ApiJson<GeoRules>,
) -> ApiResult<Json<GeoStatus>> {
    geo::set(
        &state.database,
        Actor::Operator(&operator),
        state.geo.databases(),
        rules,
        address,
    )
    .await?;
    state.geo.forget();
    tracing::info!(operator = %operator.operator_id, "the deployment's country and network rules were changed");
    Ok(Json(state.geo.status(&state.database).await?))
}

/// Remove every rule, which opens the deployment to every place again.
pub async fn clear_geo_rules(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<StatusCode> {
    let removed = geo::clear(&state.database, Actor::Operator(&operator)).await?;
    state.geo.forget();
    tracing::info!(operator = %operator.operator_id, removed, "the deployment's country and network rules were cleared");
    Ok(StatusCode::NO_CONTENT)
}
