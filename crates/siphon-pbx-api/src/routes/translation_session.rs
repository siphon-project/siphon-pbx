//! What a translator reads about the call it holds a session for.
//!
//! The one route a translator itself uses, kept apart from [`super::translators`] (the console's) for the
//! reason [`super::transcription`] keeps its two audiences apart: the thing calling this is a service the
//! organisation, or the deployment's operator, runs, outside `/api/v1` and outside the `X-Requested-With`
//! gate. It is authenticated by the translator's own secret and names the call by the session token the
//! media engine carried in the address it dialled.

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use siphon_pbx_core::translation_sessions;
use siphon_pbx_core::translators;
use tokio::time::Instant;

use super::transcription::{bearer, from_a_browser, no_store, nothing};
use crate::AppState;

/// How long a brief waits for the engine to say which party is on which channel.
///
/// The engine's `start` frame names only an offerer and an answerer, and the translator reads this the
/// moment its socket opens, which can be before the call's own actor has been told of the split. Two seconds
/// is far past the gap and short enough that a translator is never held for a split that is not coming; past
/// it the brief is answered without the mapping rather than not at all.
pub const WAIT_FOR_THE_MAPPING: Duration = Duration::from_secs(2);

/// How often the session is read again while waiting.
const POLL: Duration = Duration::from_millis(100);

/// The session `token` names, once the secret of **that session's own translator** has been presented.
///
/// The token says whose translator to ask about (the organisation's own or the deployment's, as it was when
/// the session opened), that secret is opened, and the credential is compared against it in constant time.
/// One answer for every failure, so a service learns nothing about which tokens or organisations exist: an
/// unknown or expired token, a missing or wrong secret, a translator with no secret stored (which
/// authenticates nothing and is refused), a request from a browser.
async fn authorised(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
) -> Option<translation_sessions::Session> {
    if from_a_browser(headers) {
        return None;
    }
    let presented = bearer(headers)?;
    let session =
        match translation_sessions::session(&state.database, token, jiff::Timestamp::now()).await {
            Ok(Some(session)) => session,
            Ok(None) => return None,
            Err(error) => {
                tracing::error!(%error, "a translation session could not be read");
                return None;
            }
        };
    let secret = match translators::authentication(
        &state.database,
        state.master_key.as_deref(),
        &session.tenant,
        session.provided_by,
    )
    .await
    {
        Ok(Some(secret)) => secret,
        Ok(None) => {
            tracing::warn!(
                organisation = %session.tenant,
                "a translator asked about a call but has no secret stored to prove itself with; refusing it"
            );
            return None;
        }
        Err(error) => {
            tracing::error!(
                organisation = %session.tenant,
                %error,
                "a translator's credential could not be read"
            );
            return None;
        }
    };
    secret.matches(presented).then_some(session)
}

/// Who is on the call and which of them is on which channel, once the engine has said.
///
/// Waits up to [`WAIT_FOR_THE_MAPPING`] for the mapping, then answers with whatever is known.
pub async fn brief(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    let Some(mut session) = authorised(&state, &headers, &token).await else {
        return nothing();
    };
    let deadline = Instant::now() + WAIT_FOR_THE_MAPPING;
    while session.brief.channels.is_none() && Instant::now() < deadline {
        tokio::time::sleep(POLL).await;
        match translation_sessions::session(&state.database, &token, jiff::Timestamp::now()).await {
            Ok(Some(read)) => session = read,
            // The session went (expired, swept) while it was being waited for: nothing names the call now.
            Ok(None) => return nothing(),
            Err(error) => {
                tracing::error!(%error, "a translation session could not be read again");
                return nothing();
            }
        }
    }
    if session.brief.channels.is_none() {
        tracing::warn!(
            organisation = %session.tenant,
            call_id = session.brief.call_id,
            "a translator read its brief and the engine had not said which party is on which channel"
        );
    }
    (no_store(), Json(session.brief)).into_response()
}
