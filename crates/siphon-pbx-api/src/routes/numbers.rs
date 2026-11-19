//! `/trunks/numbers`: the numbers the organisation owns, and which trunk each is assigned to; and a trunk's
//! own number to present. All of it is the Trunks section's, since what a number is for is decided there.
//!
//! The list is what a flow may claim ([`siphon_pbx_core::numbers`]), what an extension's outbound caller ID is
//! chosen from, and what a trunk presents one of.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Deserialize;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::numbers::{self, NumberEntry, OrganisationNumber};
use siphon_pbx_core::{OrganisationNumberId, TrunkId};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

/// The organisation's numbers and blocks, in number order, assigned or not.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
) -> ApiResult<Json<Vec<OrganisationNumber>>> {
    let connection = state.database.get().await?;
    Ok(Json(
        numbers::list(&*connection, acting.organisation()).await?,
    ))
}

/// Add a number, or a block of consecutive numbers, optionally assigned to one of the organisation's trunks.
pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    ApiJson(body): ApiJson<NumberEntry>,
) -> ApiResult<(StatusCode, Json<OrganisationNumber>)> {
    let added = numbers::add(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(added)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignBody {
    /// The trunk to assign the entry to, or null to leave it with none.
    trunk: Option<TrunkId>,
}

/// Assign an entry to a trunk, or to none. A trunk that loses a number it presented stops presenting it.
pub async fn assign(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<AssignBody>,
) -> ApiResult<Json<OrganisationNumber>> {
    Ok(Json(
        numbers::assign(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &OrganisationNumberId::new(id),
            body.trunk.as_ref(),
        )
        .await?,
    ))
}

/// Remove an entry. Refused while a live flow claims a number in it or an extension presents one.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Trunks>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    numbers::remove(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &OrganisationNumberId::new(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentedNumberBody {
    /// One of the trunk's own numbers, or null to leave the number to the carrier.
    presented_number: Option<String>,
}

/// Say which of the trunk's own numbers a call out over it shows, or with null that the carrier picks.
pub async fn set_presented_number(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PresentedNumberBody>,
) -> ApiResult<impl IntoResponse> {
    let trunk = numbers::set_presented_number(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &TrunkId::new(id),
        body.presented_number.as_deref(),
    )
    .await?;
    Ok(Json(trunk))
}
