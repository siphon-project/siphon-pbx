//! `/internal/arnacon/auth` and `/internal/arnacon/wake`: what siphon-sip's Arnacon app listener asks, as
//! its `auth.url` and `wake.url`. The decisions are `siphon_pbx_core::arnacon_wrapper`'s; this is the HTTP
//! around them. Authenticated like every internal route, with the shared token, which siphon-sip is given as
//! the listener's `bearer_token_file`.

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::arnacon_wrapper::{self, AuthRequest, Reply, WakeRequest};

use super::{authorised, unauthorized};
use crate::AppState;

/// Whose signature an app's request carries, or whether an identity may still call. See
/// `siphon_pbx_core::arnacon_wrapper` for each answer.
pub async fn auth(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let request = match serde_json::from_slice::<AuthRequest>(&body) {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(%error, "siphon-sip sent an Arnacon auth request that is not one");
            return StatusCode::BAD_REQUEST.into_response();
        }
    };
    answered(arnacon_wrapper::authenticate(&state.database, &state.arnacon_wrapper, request).await)
}

/// Wake an app that has no channel up, or stop a wake. See `siphon_pbx_core::arnacon_wrapper`.
pub async fn wake(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let request = match serde_json::from_slice::<WakeRequest>(&body) {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(%error, "siphon-sip sent an Arnacon wake request that is not one");
            return StatusCode::BAD_REQUEST.into_response();
        }
    };
    answered(arnacon_wrapper::wake(&state.database, &state.arnacon_wrapper, request).await)
}

fn answered<T: Serialize>(reply: Reply<T>) -> Response {
    match reply {
        Reply::Answer(answer) => Json(answer).into_response(),
        Reply::Unreadable(what) => {
            tracing::warn!(
                what,
                "siphon-sip sent an Arnacon request missing what it needs"
            );
            StatusCode::BAD_REQUEST.into_response()
        }
        Reply::Unavailable => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        Reply::Failed => StatusCode::BAD_GATEWAY.into_response(),
    }
}
