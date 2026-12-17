//! What a browser phone needs to set a call up that its network would otherwise block: the ICE servers.
//!
//! `GET /webrtc/ice-servers` answers a signed-in user, of either role, with the TURN relays of every live
//! node, each under a credential minted for that user and good for the configured lifetime. The credential
//! is tagged `m-<user id>`, so siphon-rtp's logs say whose allocation a relay is without holding anything
//! about them. Without a configured relay the list is empty and the browser carries on with host and
//! reflexive candidates, as it always did.
//!
//! Never cached: a credential is a bearer secret until it expires.

use axum::Json;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue};
use axum::response::IntoResponse;
use serde::Serialize;
use siphon_pbx_core::instances;
use siphon_pbx_core::turn_credentials::IceServer;

use crate::AppState;
use crate::error::ApiResult;
use crate::session::SignedIn;
use crate::site::RequestHost;

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// The answer: the entries of a browser's `iceServers`.
#[derive(Debug, Default, Serialize)]
pub struct IceServers {
    pub ice_servers: Vec<IceServer>,
}

/// The ICE servers a credential tagged `tag` reaches: one entry per distinct set of URIs among the live
/// nodes, with `turns:` URIs on `host`. Empty without a configured relay. The one place a TURN credential is
/// minted for an answer, shared by the signed-in user's route, a web call's token and an extension's.
pub(crate) async fn relay_ice_servers(
    state: &AppState,
    tag: &str,
    host: &str,
    now: jiff::Timestamp,
) -> ApiResult<Vec<IceServer>> {
    let Some(turn) = state.turn.as_deref() else {
        return Ok(Vec::new());
    };
    let node_uris = instances::live_turn_uris(&state.database).await?;
    Ok(turn.ice_servers(
        &node_uris,
        tag,
        now,
        (host, state.public_address.effective_port()),
    ))
}

/// The ICE servers for the signed-in user: one entry per distinct set of URIs among the live nodes.
pub async fn ice_servers(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    RequestHost(host): RequestHost,
) -> ApiResult<impl IntoResponse> {
    let ice_servers = relay_ice_servers(
        &state,
        &format!("m-{}", user.user_id),
        host.as_str(),
        jiff::Timestamp::now(),
    )
    .await?;
    Ok((no_store(), Json(IceServers { ice_servers })))
}
