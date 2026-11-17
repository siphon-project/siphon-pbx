//! `/announcement-endpoints`: where an organisation's remote announcements ask for their audio.
//!
//! An administrator's settings, behind the organisation's session like every other setting. The token is
//! write-only: it goes in a body and never comes back out, so nothing here may be cached.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::AnnouncementEndpointId;
use siphon_pbx_core::announcement_endpoints::{
    self, AnnouncementEndpoint, AnnouncementEndpointSettings, TestOutcome,
};
use siphon_pbx_core::audit::Actor;

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{Acting, ApiJson, Destroying};

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// The organisation's endpoints, by name.
pub async fn list(State(state): State<AppState>, acting: Acting) -> ApiResult<impl IntoResponse> {
    let endpoints = announcement_endpoints::list(&state.database, acting.organisation()).await?;
    Ok((no_store(), Json::<Vec<AnnouncementEndpoint>>(endpoints)))
}

/// One of the organisation's endpoints.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let endpoint = announcement_endpoints::get(
        &state.database,
        acting.organisation(),
        &AnnouncementEndpointId::new(id),
    )
    .await?;
    Ok((no_store(), Json(endpoint)))
}

/// Add an endpoint.
pub async fn create(
    State(state): State<AppState>,
    acting: Acting,
    ApiJson(body): ApiJson<AnnouncementEndpointSettings>,
) -> ApiResult<impl IntoResponse> {
    // As for a provider's key: an operator may not set the token.
    if body.bearer_token.is_some() {
        acting.may_set_a_secret()?;
    }
    let endpoint = announcement_endpoints::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    Ok((no_store(), Json(endpoint)))
}

/// Change an endpoint. A token left out is kept, null removes it, a value replaces it.
pub async fn update(
    State(state): State<AppState>,
    acting: Acting,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<AnnouncementEndpointSettings>,
) -> ApiResult<impl IntoResponse> {
    // As for a provider's key: an operator may not set or clear the token, and an endpoint that already
    // holds one is refused to them as a whole by the core write. An endpoint holding no token may still
    // be moved.
    if body.bearer_token.is_some() {
        acting.may_set_a_secret()?;
    }
    let endpoint = announcement_endpoints::update(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        &AnnouncementEndpointId::new(id),
        &body,
    )
    .await?;
    Ok((no_store(), Json(endpoint)))
}

/// Remove an endpoint and its token.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user): Destroying,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    announcement_endpoints::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &AnnouncementEndpointId::new(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Ask the endpoint for audio once, as a call would, and say whether what came back plays.
///
/// Always answers `200` for an endpoint that exists: whether the endpoint itself was reachable and gave a
/// WAV is the answer, in `ok` and `error`, not a failure of this route. The request goes out under the
/// operator's `remote_announcements` policy, so an endpoint on a private network is refused here exactly
/// as it would be on a call, unless the operator allowed it.
pub async fn test(
    State(state): State<AppState>,
    acting: Acting,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let outcome = announcement_endpoints::try_out(
        &state.database,
        state.master_key.as_deref(),
        acting.organisation(),
        &AnnouncementEndpointId::new(id),
        &state.announcement_destinations,
    )
    .await?;
    Ok((no_store(), Json::<TestOutcome>(outcome)))
}
