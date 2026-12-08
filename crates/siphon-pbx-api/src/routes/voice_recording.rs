//! A voice bot's request to stop its call's recording, which is also the one request a token still takes after
//! its transfer went through. Authenticated as every session route in [`super::voice`] is.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use siphon_pbx_core::voice_sessions::{
    SessionToken, StopRecordingAnswer, StopRecordingReply, StopRecordingRequest, VoiceReport,
};

use super::voice::{SessionRoute, answered_elsewhere, authorised, no_store, nothing};
use crate::AppState;

/// The longest a request to stop the recording is held open. The call answers from its own mailbox at once,
/// as a request for a call back does, so this is only ever reached by a call that has stopped answering.
pub const STOP_RECORDING_ANSWER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

fn recording_answer(
    status: StatusCode,
    stopped: bool,
    reason: Option<&'static str>,
    message: Option<String>,
) -> Response {
    let mut body = serde_json::json!({ "stopped": stopped });
    if let Some(fields) = body.as_object_mut() {
        if let Some(reason) = reason {
            fields.insert("reason".to_owned(), reason.into());
        }
        if let Some(message) = message {
            fields.insert("message".to_owned(), message.into());
        }
    }
    (status, no_store(), Json(body)).into_response()
}

/// Stop the recording of the call the bot is on, and answer once it is stopped.
///
/// `POST /voice/sessions/{token}/recording/stop`, no body. Authenticated exactly as a report, a transfer and a
/// request for a call back are: the session token names the call, that session's bot's own secret proves who
/// is asking, and a request that fails either, or whose session is no longer live, is the same bare `404`.
/// Once that has passed:
///
///   * `200 {"stopped": true}`: a recording was running on the call and has been stopped. What it had
///     recorded up to now is kept, imported when the call ends and delivered as the call's recording; nothing
///     starts it again, a later bridge included.
///   * `200 {"stopped": false, "reason": "already_stopped"}`: the bot had already stopped it.
///   * `200 {"stopped": false, "reason": "no_recording"}`: the call is not being recorded.
///   * `503 {"stopped": false, "reason": "engine_refused", "message"}`: the media engine would not stop it,
///     so it may still be running; the bot may ask again.
///   * `503 {"stopped": false, "reason": "not_answered" | "call_moved_on"}`: the call did not answer in time,
///     or ended before it read the request, in which case its recording ended with it.
///
/// After a transfer that completed the token is narrowed to this route alone until the call hangs up: the stop
/// reaches the bridged call that now carries the recording, and every other route on the token is the `404`.
///
/// It stops the call's own recording, the one a Record step or the organisation's default recording asked
/// for, and **not** a voicemail message being left. A consult's session may not ask (`403 not_on_a_consult`).
pub async fn recording_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) =
        answered_elsewhere(&state, &headers, &token, SessionRoute::RecordingStop, &body).await
    {
        return answer;
    }
    let Some(owner) = authorised(&state, &headers, &token).await.map(|a| a.owner) else {
        return nothing();
    };
    let (reply, answer) = StopRecordingReply::new();
    if let Err(error) = state.voice_sessions.report(
        &token,
        &owner,
        VoiceReport::StopRecording(StopRecordingRequest { reply }),
    ) {
        if error == siphon_pbx_core::voice_sessions::ReportError::NotForThisSession {
            return (
                StatusCode::FORBIDDEN,
                no_store(),
                Json(serde_json::json!({
                    "reason": "not_on_a_consult",
                    "message": "a bot consulting a destination has no recording to stop",
                })),
            )
                .into_response();
        }
        tracing::debug!(
            organisation = %owner.tenant,
            bot = %owner.bot,
            %error,
            "a voice bot's request to stop the recording was not delivered"
        );
        return nothing();
    }
    match tokio::time::timeout(STOP_RECORDING_ANSWER_DEADLINE, answer).await {
        Ok(Ok(StopRecordingAnswer::Stopped)) => recording_answer(StatusCode::OK, true, None, None),
        Ok(Ok(StopRecordingAnswer::AlreadyStopped)) => {
            recording_answer(StatusCode::OK, false, Some("already_stopped"), None)
        }
        Ok(Ok(StopRecordingAnswer::NoRecording)) => {
            recording_answer(StatusCode::OK, false, Some("no_recording"), None)
        }
        Ok(Ok(StopRecordingAnswer::Refused { reason })) => recording_answer(
            StatusCode::SERVICE_UNAVAILABLE,
            false,
            Some("engine_refused"),
            Some(reason),
        ),
        Ok(Err(_)) => recording_answer(
            StatusCode::SERVICE_UNAVAILABLE,
            false,
            Some("call_moved_on"),
            Some("the call ended or moved on before the request was read".to_owned()),
        ),
        Err(_) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                "a voice bot's request to stop the recording had no answer within its deadline"
            );
            recording_answer(
                StatusCode::SERVICE_UNAVAILABLE,
                false,
                Some("not_answered"),
                Some("the call did not answer the request in time".to_owned()),
            )
        }
    }
}
