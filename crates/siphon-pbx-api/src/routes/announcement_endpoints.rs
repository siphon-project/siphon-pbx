//! `/announcement-endpoints`: where an organisation's remote announcements ask for their audio.
//!
//! An administrator's settings, behind the organisation's session like every other setting. Requests to an
//! endpoint are signed. The signing secret is made here and comes back **once**, as `signing_secret`, in the
//! answer to the create or the rotation that made it, and never again, so nothing here may be cached.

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

/// Add an endpoint. The answer carries the signing secret that was made for it, once.
pub async fn create(
    State(state): State<AppState>,
    acting: Acting,
    ApiJson(body): ApiJson<AnnouncementEndpointSettings>,
) -> ApiResult<impl IntoResponse> {
    // As for a provider's key: an operator may not be handed the secret, and creating one makes one.
    acting.may_set_a_secret()?;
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

/// Change an endpoint's name, address or context. An endpoint that holds a signing secret is refused to an
/// operator as a whole by the core write, and the secret itself is never touched here: see [`rotate`].
pub async fn update(
    State(state): State<AppState>,
    acting: Acting,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<AnnouncementEndpointSettings>,
) -> ApiResult<impl IntoResponse> {
    let endpoint = announcement_endpoints::update(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &AnnouncementEndpointId::new(id),
        &body,
    )
    .await?;
    Ok((no_store(), Json(endpoint)))
}

/// Make the endpoint's signing secret anew; the answer carries it, once. The old one stops verifying at the
/// receiver, and an endpoint that had none is called again from now on.
pub async fn rotate(
    State(state): State<AppState>,
    acting: Acting,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    acting.may_set_a_secret()?;
    let written = announcement_endpoints::rotate_signing_secret(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        &AnnouncementEndpointId::new(id),
    )
    .await?;
    Ok((no_store(), Json(written)))
}

/// Remove an endpoint and its signing secret.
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
