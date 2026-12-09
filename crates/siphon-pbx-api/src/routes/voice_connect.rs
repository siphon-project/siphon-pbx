//! The instance a voice bot names for a call's media connection, checked once for every route that takes one:
//! the ready callback of a Prepare bot block and a warm transfer's request. A bot behind a load balancer names
//! the instance that holds its per-call state, and **the one rule here is what stops it naming anywhere else**.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use siphon_pbx_core::voice_bots;
use siphon_pbx_core::voice_sessions::SessionOwner;

use super::voice::{no_store, nothing};
use crate::AppState;

/// A refused `connect`, with a reason short enough for a log line. Never names the deployment's networks or
/// the bot's configured domain beyond what the bot itself set.
pub(super) fn connect_refused(reason: &'static str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        no_store(),
        Json(serde_json::json!({ "reason": reason })),
    )
        .into_response()
}

/// `address`, if the bot may name it: it reads as a bot address, passes the same transport rule every bot
/// address does (`wss://`, or `ws://` to loopback or a private network the operator named), and is a name
/// **under the bot's own instance domain**. A bot with no instance domain may name none.
///
/// `Err` is the answer to give: `422 {"reason"}` for an address that is refused, and the bare `404` for a bot
/// that is gone or whose settings could not be read, as a session route answers for anything it cannot place.
pub(super) async fn checked_connect(
    state: &AppState,
    owner: &SessionOwner,
    address: &str,
) -> Result<String, Box<Response>> {
    let Ok(endpoint) = voice_bots::Endpoint::parse(address) else {
        return Err(Box::new(connect_refused(
            "connect is not a ws:// or wss:// address",
        )));
    };
    if voice_bots::check_bot_endpoint(&endpoint, &state.voice_bot_private_networks).is_err() {
        return Err(Box::new(connect_refused(
            "connect must be wss://, or ws:// to a private address this deployment allows",
        )));
    }
    let domain = match voice_bots::prepare_settings(
        &state.database,
        state.master_key.as_deref(),
        &owner.tenant,
        &owner.bot,
    )
    .await
    {
        Ok(Some(settings)) => settings.instance_domain,
        Ok(None) => return Err(Box::new(nothing())),
        Err(error) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                %error,
                "a voice bot's instance domain could not be read"
            );
            return Err(Box::new(nothing()));
        }
    };
    match domain {
        Some(domain) if domain.covers(endpoint.host()) => Ok(endpoint.as_str().to_owned()),
        Some(_) => Err(Box::new(connect_refused(
            "connect is not under this bot's instance domain",
        ))),
        None => Err(Box::new(connect_refused(
            "this bot has no instance domain, so it may not name an instance",
        ))),
    }
}
