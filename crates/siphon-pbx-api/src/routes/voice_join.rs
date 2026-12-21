//! A listener's request to bring a voice bot into the call it is listening to.
//!
//! `POST /voice/sessions/{token}/join`, on the session token a Listen step gave the listener. Authenticated as
//! every session route in [`super::voice`] is. The call's actor carries it out (see
//! `siphon_pbx_control::actor::listener_join`); this route reads the request, checks what can be checked
//! without the call, hands it on and answers with what the call said.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use siphon_pbx_core::call_join::{
    JoinAnswer, JoinMode, JoinParty, JoinPlan, JoinRefusal, JoinReply, JoinRequest,
    MAX_JOIN_REASON, OtherParty,
};
use siphon_pbx_core::voice_sessions::{ReportError, SessionToken, VoiceReport};

use super::voice::{SessionRoute, answered_elsewhere, authorised, no_store, nothing};
use crate::AppState;

/// The longest a join request is held open. The call answers from its own mailbox once the media engine has
/// said yes or no to bringing the bot in, which is one verb, so this is only ever reached by a call that has
/// stopped answering for itself.
pub const JOIN_ANSWER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// The longest bot id a request may name, in characters. Far over any real one.
const MAX_BOT_ID: usize = 128;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinBody {
    /// One of the organisation's voice bots by id, or `operator` for the bot the deployment provides.
    bot: String,
    mode: JoinMode,
    /// The party a `take_over` replaces (required) or a `whisper` speaks to (the callee when absent); not
    /// allowed for a `join`.
    #[serde(default)]
    party: Option<JoinParty>,
    /// What the party a `take_over` leaves behind hears: `hold` (the default) or `silence`. Only for a
    /// `take_over`.
    #[serde(default)]
    other_party: Option<OtherParty>,
    /// What the join is for, in words the bot is told it was brought in for.
    #[serde(default)]
    reason: Option<String>,
}

fn refusal(status: StatusCode, reason: &'static str, message: impl Into<String>) -> Response {
    (
        status,
        no_store(),
        Json(serde_json::json!({
            "outcome": "refused",
            "reason": reason,
            "message": message.into(),
        })),
    )
        .into_response()
}

/// The status a call's refusal is answered with: a state the call is in is a conflict, a deployment that
/// cannot serve it is unavailable, and a request this call cannot take as asked is unprocessable.
fn status_of(reason: JoinRefusal) -> StatusCode {
    match reason {
        JoinRefusal::NotAnswered
        | JoinRefusal::NoAnswerer
        | JoinRefusal::BotOnTheCall
        | JoinRefusal::AlreadyJoined
        | JoinRefusal::CallBusy
        | JoinRefusal::InvalidState => StatusCode::CONFLICT,
        JoinRefusal::BotUnavailable | JoinRefusal::BadRequest => StatusCode::UNPROCESSABLE_ENTITY,
        JoinRefusal::Unsupported | JoinRefusal::NotServed => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// Bring a voice bot into the call the listener is listening to, and answer once it is on the call or the
/// reason it is not is known.
///
/// Authenticated exactly as a report is: the session token names the call, that session's bot's own secret
/// proves who is asking, and a request that fails either, or whose session is no longer live, is the same
/// bare `404`. **Only a listener's token takes it**: the session of a bot serving the call, a consult's, or a
/// bot that was itself brought in is answered `403 {"outcome":"refused","reason":"not_a_listener"}`, and
/// nothing is sent to the call. Once that has passed:
///
///   * `200 {"outcome":"started","mode","party"?}`: the bot is on the call. `party` is the one replaced or
///     whispered to, and absent for a three-way `join`.
///   * `409 {"outcome":"refused","reason"}`, the call is in a state that cannot take it, and **is exactly as
///     it was**: `not_answered`, `no_answerer` (answered but not connected to a second party), `bot_on_the_call`,
///     `already_joined`, `call_busy` (a queue, a transfer, a translation or a pickup owns its media), or
///     `invalid_state` (the media engine refused for the state of the call's media).
///   * `422`, `bad_request` (a `party` that does not go with the `mode`, an `other_party` on anything but a
///     `take_over`, a body this cannot read) or `bot_unavailable` (the bot is gone, or is not one the
///     organisation can reach).
///   * `503`, `unsupported` (this deployment's media engine does not offer joining) or `not_served`.
///   * `410 {"outcome":"call_ended"}`: the call ended before the request was read, or while the bot was being
///     brought in.
///
/// **What leaves the machine**: the audio of the party or parties the bot is given, to the endpoint the
/// organisation configured for that bot, and the bot's brief (call id, what its `context` setting allows,
/// and the `reason` given here). Nothing else, and nowhere else.
pub async fn join(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) =
        answered_elsewhere(&state, &headers, &token, SessionRoute::Join, &body).await
    {
        return answer;
    }
    let Some(owner) = authorised(&state, &headers, &token).await.map(|a| a.owner) else {
        return nothing();
    };
    let asked = match serde_json::from_slice::<JoinBody>(&body) {
        Ok(asked) => asked,
        Err(error) => {
            return refusal(
                StatusCode::UNPROCESSABLE_ENTITY,
                JoinRefusal::BadRequest.as_str(),
                format!("the join request could not be read: {error}"),
            );
        }
    };
    let bot = asked.bot.trim();
    if bot.is_empty() || bot.chars().count() > MAX_BOT_ID {
        return refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            JoinRefusal::BadRequest.as_str(),
            "name one of the organisation's voice bots, or operator",
        );
    }
    if let Err(error) = JoinPlan::settle(asked.mode, asked.party) {
        return refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            JoinRefusal::BadRequest.as_str(),
            error.to_string(),
        );
    }
    if asked.other_party.is_some() && asked.mode != JoinMode::TakeOver {
        return refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            JoinRefusal::BadRequest.as_str(),
            "other_party is for a take_over: a join and a whisper leave nobody behind",
        );
    }
    let (reply, answer) = JoinReply::new();
    let request = JoinRequest {
        bot: bot.to_owned(),
        mode: asked.mode,
        party: asked.party,
        other_party: asked.other_party.unwrap_or_default(),
        reason: asked
            .reason
            .unwrap_or_default()
            .trim()
            .chars()
            .take(MAX_JOIN_REASON)
            .collect(),
        reply,
    };
    if let Err(error) = state
        .voice_sessions
        .report(&token, &owner, VoiceReport::Join(request))
    {
        return match error {
            // The session is proven, so saying what it is is no disclosure: a bot is not a listener.
            ReportError::NotForThisSession => refusal(
                StatusCode::FORBIDDEN,
                "not_a_listener",
                "only the listener a Listen step opened a session for may bring a bot into the call",
            ),
            ReportError::NotWaiting => {
                tracing::warn!(
                    organisation = %owner.tenant,
                    bot = %owner.bot,
                    "a listener's request to join found the call's mailbox full"
                );
                refusal(
                    StatusCode::SERVICE_UNAVAILABLE,
                    JoinRefusal::NotServed.as_str(),
                    "the call is busy; ask again",
                )
            }
            ReportError::NoSuchSession | ReportError::WrongBot => {
                tracing::debug!(
                    organisation = %owner.tenant,
                    bot = %owner.bot,
                    %error,
                    "a listener's request to join was not delivered"
                );
                nothing()
            }
        };
    }
    match tokio::time::timeout(JOIN_ANSWER_DEADLINE, answer).await {
        Ok(Ok(JoinAnswer::Started { mode, party })) => {
            let mut body = serde_json::json!({ "outcome": "started", "mode": mode.as_str() });
            if let (Some(party), Some(fields)) = (party, body.as_object_mut()) {
                fields.insert("party".to_owned(), party.as_str().into());
            }
            (StatusCode::OK, no_store(), Json(body)).into_response()
        }
        Ok(Ok(JoinAnswer::Refused { reason, message })) => {
            refusal(status_of(reason), reason.as_str(), message)
        }
        // The call ended, or left the state it could answer from, before the request was read.
        Ok(Err(_)) => (
            StatusCode::GONE,
            no_store(),
            Json(serde_json::json!({
                "outcome": "call_ended",
                "message": "the call ended before the bot could be brought in",
            })),
        )
            .into_response(),
        Err(_) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                "a listener's request to join had no answer within its deadline"
            );
            refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                JoinRefusal::NotServed.as_str(),
                "the call did not answer the request in time",
            )
        }
    }
}
