//! `/trunks`: the organisation's trunks. A trunk's password is write-only: it comes in a body and
//! never goes out in one, and no answer here may be cached.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::TrunkId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::registrations::{self, TrunkRegistration};
use siphon_pbx_core::trunks::{self, TrunkSettings};

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentUser};

/// The header every trunk answer carries: a trunk is the organisation's account with a carrier, not
/// something for a cache to keep.
fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// The organisation's trunks, by name. Whether each has a password, never the password.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<impl IntoResponse> {
    let trunks = trunks::list(&state.database, &user.tenant_id).await?;
    Ok((no_store(), Json(trunks)))
}

pub async fn get(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let trunk = trunks::get(&state.database, &user.tenant_id, &TrunkId::new(id)).await?;
    Ok((no_store(), Json(trunk)))
}

/// The outbound-registration state of the organisation's registering trunks, by trunk. The Trunks
/// page polls this; a trunk not in the answer has reported no state yet.
pub async fn registrations(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<impl IntoResponse> {
    let states: Vec<TrunkRegistration> =
        registrations::list_trunks(&state.database, &user.tenant_id).await?;
    Ok((no_store(), Json(states)))
}

/// Create a trunk. A digest trunk's password is sealed under the master key, so without one the trunk
/// is refused.
pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<TrunkSettings>,
) -> ApiResult<impl IntoResponse> {
    let created = trunks::create(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, no_store(), Json(created)))
}

/// Change a trunk. A digest trunk sent without a password, or with an empty one, keeps the one it has.
pub async fn update(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<TrunkSettings>,
) -> ApiResult<impl IntoResponse> {
    let updated = trunks::update(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        state.master_key.as_deref(),
        &TrunkId::new(id),
        &body,
    )
    .await?;
    Ok((no_store(), Json(updated)))
}

/// Delete a trunk, its password and its source networks with it.
pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    trunks::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &TrunkId::new(id),
    )
    .await?;
    Ok((StatusCode::NO_CONTENT, no_store()))
}
