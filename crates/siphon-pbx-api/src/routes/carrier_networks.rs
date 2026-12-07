//! `/operator/security/carrier-networks`: the wide trunk networks the operator approves as exempt from
//! siphon-sip's abuse controls ([`siphon_pbx_core::carrier_networks`]). The operator's alone, at the console,
//! and never an operator token's: an exemption applies to the whole machine, every organisation's exposure
//! in it.
//!
//! An approval takes effect when siphon-sip's configuration is next rendered and reloaded, at the next
//! `docker compose up -d`, as a trunk's own networks always have.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::carrier_networks::{
    self, Approval, Awaiting, EXEMPT_IPV4_PREFIX, EXEMPT_IPV6_PREFIX,
};
use siphon_pbx_core::trunks::SourceNetwork;

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentOperator};

/// The approvals, the trunk networks still waiting for one, and the prefixes narrower than which no
/// approval is needed.
#[derive(Debug, Serialize)]
pub struct CarrierNetworks {
    approved: Vec<Approval>,
    awaiting: Vec<Awaiting>,
    exempt_ipv4_prefix: u8,
    exempt_ipv6_prefix: u8,
}

/// The network to approve or withdraw, as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkInput {
    network: String,
}

/// The approvals and what is waiting for one.
pub async fn list(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<CarrierNetworks>> {
    Ok(Json(CarrierNetworks {
        approved: carrier_networks::approved(&state.database).await?,
        awaiting: carrier_networks::awaiting(&state.database).await?,
        exempt_ipv4_prefix: EXEMPT_IPV4_PREFIX,
        exempt_ipv6_prefix: EXEMPT_IPV6_PREFIX,
    }))
}

/// Approve a network. 422 for one that is not a network, 409 when it is already approved as written.
pub async fn approve(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(input): ApiJson<NetworkInput>,
) -> ApiResult<(StatusCode, Json<Approval>)> {
    let network = SourceNetwork::parse_deployment_network(&input.network)?;
    let approval =
        carrier_networks::approve(&state.database, Actor::Operator(&operator), &network).await?;
    tracing::info!(operator = %operator.operator_id, %network, "a carrier network was approved as exempt from the SIP abuse controls");
    Ok((StatusCode::CREATED, Json(approval)))
}

/// Withdraw the approval of `?network=`, as written. 404 when there is none.
pub async fn withdraw(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Query(input): Query<NetworkInput>,
) -> ApiResult<StatusCode> {
    let network = SourceNetwork::parse_deployment_network(&input.network)?;
    carrier_networks::withdraw(&state.database, Actor::Operator(&operator), &network).await?;
    tracing::info!(operator = %operator.operator_id, %network, "a carrier network approval was withdrawn");
    Ok(StatusCode::NO_CONTENT)
}
