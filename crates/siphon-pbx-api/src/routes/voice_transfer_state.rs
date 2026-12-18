//! A voice bot's read of how its latest transfer stands. Authenticated as every session route in
//! [`super::voice`] is.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::voice_sessions::{
    SessionToken, TransferAsked, TransferStateReply, TransferStateRequest, VoiceReport,
};

use super::voice::{
    SessionRoute, answered_elsewhere, authorised, no_store, nothing, transfer_refused,
};
use crate::AppState;

/// The longest a read of the transfer's state is held open. The call answers from its own mailbox at once and
/// from memory, so this is only ever reached by a call that has stopped answering for itself.
pub const TRANSFER_STATE_ANSWER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// How a bot's latest transfer stands, as it is read.
#[derive(Debug, Serialize)]
struct TransferStateBody {
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    mode: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<String>,
}

/// Read how the latest transfer the bot asked for stands.
///
/// `GET /voice/sessions/{token}/transfer`, authenticated exactly as the transfer it reads is: the session
/// token names the call, that session's bot's own secret proves who is asking, and a request that fails either,
/// or whose session is no longer live, is the same bare `404`. So is a session that has asked for no transfer.
/// Once that has passed:
///
///   * `200 {"state", "mode", "destination" | "number", "reason"?}`: `state` is `pending` (a warm consult is
///     still running, or a queue join is not answered yet), `queued` (the caller waits in a queue), `completed`,
///     `failover` (the queue's wait ran out or its failover fired), or what the transfer request answers with
///     for a transfer that did not go through: `declined`, `no_answer`, `busy`, `refused`, `failed`.
///
/// **Of the latest request**, the one the bot made last, except that a request refused for another transfer
/// being under way does not replace it. It is the call's own state, read through its mailbox: one cheap read
/// that waits on nothing, so a bot may poll it a few seconds apart.
///
/// A session whose transfer completed still answers it (`completed`), as does one whose queued transfer ended by
/// the queue's failover (`failover`): every other route on those tokens is the `404`, but a bot that was told
/// `queued` and waited has to be able to learn how that ended.
pub async fn transfer_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) = answered_elsewhere(
        &state,
        &headers,
        &token,
        SessionRoute::TransferState,
        &Bytes::new(),
    )
    .await
    {
        return answer;
    }
    let Some(owner) = authorised(&state, &headers, &token).await.map(|a| a.owner) else {
        return nothing();
    };
    let (reply, answer) = TransferStateReply::new();
    if let Err(error) = state.voice_sessions.report(
        &token,
        &owner,
        VoiceReport::ReadTransfer(TransferStateRequest { reply }),
    ) {
        tracing::debug!(
            organisation = %owner.tenant,
            bot = %owner.bot,
            %error,
            "a voice bot's read of its transfer was not delivered"
        );
        return nothing();
    }
    match tokio::time::timeout(TRANSFER_STATE_ANSWER_DEADLINE, answer).await {
        Ok(Ok(Some(status))) => {
            let (destination, number) = match status.to {
                TransferAsked::Destination(name) => (Some(name.as_str().to_owned()), None),
                TransferAsked::Number(number) => (None, Some(number)),
            };
            (
                StatusCode::OK,
                no_store(),
                Json(TransferStateBody {
                    state: status.state.as_str(),
                    reason: status.reason,
                    mode: status.mode,
                    destination,
                    number,
                }),
            )
                .into_response()
        }
        Ok(Ok(None)) => nothing(),
        // The call ended before it read the request.
        Ok(Err(_)) => nothing(),
        Err(_) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                "a voice bot's read of its transfer had no answer within its deadline"
            );
            transfer_refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "not_answered",
                "the call did not answer the request in time",
            )
        }
    }
}
