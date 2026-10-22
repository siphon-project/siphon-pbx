//! `/trunks`: the organisation's trunks. A trunk's password is write-only: it comes in a body and
//! never goes out in one, and no answer here may be cached.
//!
//! Creating, changing and deleting one all ask for the trunk hosts to be resolved again
//! ([`siphon_pbx_core::trunk_hosts`]), and asks siphon-sip to re-read the trunks and carriers siphon-pbx
//! serves it ([`siphon_pbx_core::system::refresh`]), so a saved trunk is live at once rather than on the
//! next poll, and asks this node to decide again which trunks it registers
//! ([`siphon_pbx_core::trunk_ownership`]). None of them can fail the write.
//! A trunk whose host is a DNS name is recognised as a configured
//! peer only once that name's addresses are known, and editing the trunk is the first thing an operator
//! reaches for, so making them wait out the interval is the one delay they would notice. It is a nudge,
//! not a lookup: nothing resolves in a request's path either.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::TrunkId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::registrations::{self, TrunkRegistration};
use siphon_pbx_core::trunks::{self, Authentication, TrunkSettings};

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{Acting, ApiJson, Destroying};

/// The header every trunk answer carries: a trunk is the organisation's account with a carrier, not
/// something for a cache to keep.
fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// The organisation's trunks, by name. Whether each has a password, never the password.
pub async fn list(State(state): State<AppState>, acting: Acting) -> ApiResult<impl IntoResponse> {
    let trunks = trunks::list(&state.database, acting.organisation()).await?;
    Ok((no_store(), Json(trunks)))
}

pub async fn get(
    State(state): State<AppState>,
    acting: Acting,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let trunk = trunks::get(&state.database, acting.organisation(), &TrunkId::new(id)).await?;
    Ok((no_store(), Json(trunk)))
}

/// The outbound-registration state of the organisation's registering trunks, by trunk. The Trunks
/// page polls this; a trunk not in the answer has reported no state yet.
pub async fn registrations(
    State(state): State<AppState>,
    acting: Acting,
) -> ApiResult<impl IntoResponse> {
    let states: Vec<TrunkRegistration> =
        registrations::list_trunks(&state.database, acting.organisation()).await?;
    Ok((no_store(), Json(states)))
}

/// Create a trunk. A digest trunk's password is sealed under the master key, so without one the trunk
/// is refused.
pub async fn create(
    State(state): State<AppState>,
    acting: Acting,
    ApiJson(body): ApiJson<TrunkSettings>,
) -> ApiResult<impl IntoResponse> {
    // A digest trunk is created with a password, so an operator acting as the organisation can add one
    // recognised by its source network and not one that authenticates.
    if body.authentication == Authentication::Digest {
        acting.may_set_a_secret()?;
    }
    let created = trunks::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    state.trunk_hosts.resolve_soon();
    // And siphon-sip re-reads the trunks and carriers siphon-pbx serves it, rather than waiting out its
    // poll. A nudge, so this cannot block the save or fail it: see `system::refresh`.
    state.provisioning_refresh.refresh_soon();
    // And this node decides again now which trunks it registers, so a trunk that started registering is
    // taken at once rather than at the next heartbeat; that beat refreshes siphon-sip again if it changed
    // what this node serves.
    state.trunk_ownership.beat_soon();
    Ok((StatusCode::CREATED, no_store(), Json(created)))
}

/// Change a trunk. A digest trunk sent without a password, or with an empty one, keeps the one it has.
pub async fn update(
    State(state): State<AppState>,
    acting: Acting,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<TrunkSettings>,
) -> ApiResult<impl IntoResponse> {
    let id = TrunkId::new(id);
    // Sending a password is refused to an operator here, from the body alone. A trunk that already holds
    // one is refused to an operator as a whole by the core write, against the row it locks: its host, port
    // and transport are where that password is sent, and clearing it by moving to authentication by IP is
    // a change to it like any other. A trunk holding no password stays fixable from inside the
    // organisation.
    if body.password.is_some() {
        acting.may_set_a_secret()?;
    }
    let updated = trunks::update(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        &id,
        &body,
    )
    .await?;
    state.trunk_hosts.resolve_soon();
    // And siphon-sip re-reads the trunks and carriers siphon-pbx serves it, rather than waiting out its
    // poll. A nudge, so this cannot block the save or fail it: see `system::refresh`.
    state.provisioning_refresh.refresh_soon();
    // And this node decides again now which trunks it registers, so a trunk that started registering is
    // taken at once rather than at the next heartbeat; that beat refreshes siphon-sip again if it changed
    // what this node serves.
    state.trunk_ownership.beat_soon();
    Ok((no_store(), Json(updated)))
}

/// Delete a trunk, its password and its source networks with it.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user): Destroying,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    trunks::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &TrunkId::new(id),
    )
    .await?;
    state.trunk_hosts.resolve_soon();
    // And siphon-sip re-reads the trunks and carriers siphon-pbx serves it, rather than waiting out its
    // poll. A nudge, so this cannot block the save or fail it: see `system::refresh`.
    state.provisioning_refresh.refresh_soon();
    // And this node decides again now which trunks it registers, so a trunk that started registering is
    // taken at once rather than at the next heartbeat; that beat refreshes siphon-sip again if it changed
    // what this node serves.
    state.trunk_ownership.beat_soon();
    Ok((StatusCode::NO_CONTENT, no_store()))
}
