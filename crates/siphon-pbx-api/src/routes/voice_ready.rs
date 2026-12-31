//! A voice bot saying it is ready for a call a Prepare bot block told it about, and the number it may give the
//! flow to dial instead of taking that call.
//!
//! **A number is checked as a bot's transfer to one is.** Here, as `bot_transfer::authorise` does in the control
//! crate: the organisation, and the operator over it, must allow its bot any number, and what is named must be
//! one. Then by the call's actor, as `bot_transfer::route_a_number_out` does for a transfer: a number that is
//! not one of the organisation's own extensions must be one the organisation's outbound flow places, so the
//! outbound flow's rules (premium, international, whatever its author refuses) hold for it as for a phone or
//! a transfer, although the call then leaves by the inbound flow's own Dial out. One check is stricter than a
//! transfer's: the emergency services are refused whatever the outbound flow says, here and again by the
//! actor, as they are for a call a bot places.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use siphon_pbx_core::voice_sessions::{
    DialAnswer, DialAsked, DialReply, Readied, SessionOwner, SessionToken,
};
use siphon_pbx_core::{organisation, transfer_destinations};
use siphon_pbx_flow::validate::is_dialable;

use super::voice::{
    ORIGINATE_ANSWER_DEADLINE, SessionRoute, answered_elsewhere, authorised, nothing,
    transfer_refused,
};
use super::voice_connect::checked_connect;
use crate::AppState;

/// What a bot says when it is ready for a call it was told about before the call was answered.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadyBody {
    /// The instance that is to take the media connection, when the bot sits behind a load balancer and
    /// wants this call to reach the instance that was prepared. A `ws://` or `wss://` address.
    #[serde(default)]
    connect: Option<String>,
    /// The bot asks for the call to be recorded. Absent or `false` asks for nothing, so a bot written before
    /// this existed is unchanged; the Prepare bot block leaves by `ready_record` for `true` when the flow
    /// connected that port, and by `ready` otherwise.
    #[serde(default)]
    record: bool,
    /// A number the flow is to dial, instead of the bot taking the call. See `checked_dial`.
    #[serde(default)]
    dial: Option<String>,
}

/// A bot says it is ready for the call a Prepare bot block told it about.
///
/// Authenticated as a report is, and answered as one is: the same bare `404` for an unknown token, another
/// bot's, a wrong or missing secret, a call that is not being prepared (one already handed to a voice
/// block, or released) and a body that cannot be read. Past that the bot has proved the session, so a
/// refused `connect` is told why, `422`, and the bot may retry within the wait.
///
/// `connect` is the address of the instance that is to take the media connection. It must read as a bot
/// address, pass the same transport rule every bot address does (`wss://`, or `ws://` to loopback or a
/// private network the operator named), and be a name **under the bot's own instance domain** or an IP
/// address **inside the bot's own instance network**: the bot may steer a call among its own instances and
/// nowhere else. A bot with neither may name none.
/// Said twice, the second is accepted and tells the call nothing more.
///
/// `dial` is a number for the flow to dial, and the bot not taking the call at all: `422 {reason, message}`
/// when the flow has no way out for one, the organisation does not allow it, or the call refuses it because
/// the organisation's outbound flow would not place it. Answered once the call has decided.
pub async fn ready(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) =
        answered_elsewhere(&state, &headers, &token, SessionRoute::Ready, &body).await
    {
        return answer;
    }
    let Some(authorised) = authorised(&state, &headers, &token).await else {
        return nothing();
    };
    let owner = authorised.owner;
    // A hosted bot is told everything when the media connection opens and has no prepare step, so it has
    // nothing to say here.
    if authorised.is_the_runtime || !state.voice_sessions.is_preparing(&token) {
        return nothing();
    }
    let said = if body.iter().all(u8::is_ascii_whitespace) {
        ReadyBody::default()
    } else {
        match serde_json::from_slice::<ReadyBody>(&body) {
            Ok(said) => said,
            Err(_) => return nothing(),
        }
    };
    let connect = match said.connect.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(address) => match checked_connect(&state, &owner, address).await {
            Ok(address) => Some(address),
            Err(answer) => return *answer,
        },
    };
    let dial = match said.dial.as_deref().map(str::trim) {
        None => None,
        Some(number) => {
            match checked_dial(
                &state,
                &owner,
                &token,
                number,
                said.record,
                connect.is_some(),
            )
            .await
            {
                Ok(number) => Some(number),
                Err(answer) => return *answer,
            }
        }
    };
    let (dial, answer) = match dial {
        Some(number) => {
            let (reply, answer) = DialReply::new();
            (Some(DialAsked { number, reply }), Some(answer))
        }
        None => (None, None),
    };
    match state
        .voice_sessions
        .ready(&token, &owner, connect, said.record, dial)
    {
        Ok(Readied::Asked) => match answer {
            Some(answer) => dial_answered(&owner, answer).await,
            None => StatusCode::NO_CONTENT.into_response(),
        },
        Ok(Readied::First | Readied::Again) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => {
            tracing::debug!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                %error,
                "a voice bot's ready callback was not delivered"
            );
            nothing()
        }
    }
}

/// What the call's actor said about a number the bot gave: `204` when the flow dials it, `422 {reason, message}`
/// when it does not (the block still waits, and the bot may post again), and the bare `404` of a late callback
/// when the call ended or left the block before it was read. The actor reads the organisation's outbound flow
/// and runs it, and never waits on anything a far end does, so the deadline only meets a call that has stopped
/// answering for itself, as a bot's request for a call does.
async fn dial_answered(
    owner: &SessionOwner,
    answer: tokio::sync::oneshot::Receiver<DialAnswer>,
) -> Response {
    match tokio::time::timeout(ORIGINATE_ANSWER_DEADLINE, answer).await {
        Ok(Ok(DialAnswer::Accepted)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Ok(DialAnswer::Refused { code, message })) => {
            tracing::info!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                reason = code,
                "the call refused a number a voice bot gave for a call it was told about"
            );
            transfer_refused(StatusCode::UNPROCESSABLE_ENTITY, code, message)
        }
        Ok(Err(_)) => nothing(),
        Err(_) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                "a call did not answer about a number its voice bot gave in time; refusing it"
            );
            nothing()
        }
    }
}

/// `number`, if the call `token` names may be sent to it.
///
/// `Err` is the answer to give: `422 {"reason", "message"}` for a number that is refused, after which the bot
/// may post again within the wait, and the bare `404` when the settings could not be read, so a number nobody
/// checked is never dialled.
async fn checked_dial(
    state: &AppState,
    owner: &SessionOwner,
    token: &SessionToken,
    number: &str,
    record: bool,
    connect: bool,
) -> Result<String, Box<Response>> {
    let refused = |reason: &'static str, message: &'static str| {
        tracing::info!(
            organisation = %owner.tenant,
            bot = %owner.bot,
            reason,
            "a number a voice bot gave for a call it was told about was refused"
        );
        Err(Box::new(transfer_refused(
            StatusCode::UNPROCESSABLE_ENTITY,
            reason,
            message,
        )))
    };
    if connect {
        return refused(
            "dial_beside_connect",
            "connect names where the bot takes the call, and dial says it does not: send one",
        );
    }
    let Some(ports) = state.voice_sessions.dial_ports(token) else {
        return Err(Box::new(nothing()));
    };
    if ports.exit(record).is_none() {
        return refused(
            "dial_not_connected",
            "the flow has no way out for a number: connect the Prepare bot block's dial port",
        );
    }
    let settings = transfer_destinations::for_a_transfer(&state.database, &owner.tenant).await;
    let plan = organisation::dialling_plan(&state.database, &owner.tenant).await;
    let (settings, plan) = match (settings, plan) {
        (Ok(settings), Ok(plan)) => (settings, plan),
        (Err(error), _) | (_, Err(error)) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                %error,
                "whether a voice bot's number may be dialled could not be read; refusing it"
            );
            return Err(Box::new(nothing()));
        }
    };
    if !settings.any_number {
        return refused(
            "any_number_not_allowed",
            "this organisation does not let its bot send a caller to a number it names",
        );
    }
    if !is_dialable(number) {
        return refused(
            "not_a_number",
            "a number is digits, with an optional leading +",
        );
    }
    if plan.is_some_and(|plan| plan.is_an_emergency_number(number)) {
        return refused(
            "emergency_number",
            "a voice bot may not send a caller to the emergency services",
        );
    }
    Ok(number.to_owned())
}
