//! `POST /calls` and `GET /calls/{id}` for an API token: a program asks the PBX to place a call, and reads
//! back what became of it.
//!
//! **A token, never a session.** These are for an organisation's own backend, so they take an API token
//! with the `calls:originate` scope and nothing else: no cookie, no `X-Requested-With`, and a request
//! carrying an `Origin` is refused, as `/mcp` refuses one. The token is checked against the organisation
//! whose hostname the request was sent to, so a token of one organisation sent to another's hostname is not
//! a token at all there.
//!
//! **What may be asked for is the number and who takes it, and nothing about how it is placed.** The
//! organisation's own outbound flow decides the trunk, the number form and the number shown, exactly as for
//! a number one of its phones dials; a body naming a `from` is refused rather than ignored, so a program
//! cannot believe it chose a caller ID it did not.
//!
//! The call is placed in a task of its own and the request answered `202` with the id its record will be
//! written under. `GET /calls/{id}` answers `in_progress` until the call is over, and the call's record
//! once it is — the same shape the call history shows, limited to calls this token placed.

use std::time::Instant;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use siphon_pbx_core::api_tokens::{self, Scope, TokenGrant};
use siphon_pbx_core::originate::{self, Destination, Refusal, Request};
use siphon_pbx_core::{TenantId, VoiceBotId, audit, calls, extensions, is_uuid, voice_bots};

use crate::AppState;
use crate::error::ApiError;
use crate::site::TenantSite;

/// One route an organisation's API token reaches, and the scope it needs: the whole access rule of those
/// routes, read by `originating_token` and held to the OpenAPI document by a test.
#[derive(Debug, Clone, Copy)]
pub struct TokenRoute {
    pub method: &'static str,
    /// The path as the router writes it, under `/api/v1`.
    pub path: &'static str,
    pub scope: Scope,
}

/// The scope placing a call, and reading back a call a token placed, needs.
const REQUIRED_SCOPE: Scope = Scope::CallsOriginate;

/// Every route at an organisation's hostname that takes an API token: all of them and no session, except the two
/// translation routes, the call detail records and the prompts, which the console reaches with a session as well.
pub const ROUTES: &[TokenRoute] = &[
    TokenRoute {
        method: "POST",
        path: "/calls",
        scope: REQUIRED_SCOPE,
    },
    TokenRoute {
        method: "GET",
        path: "/calls/{id}",
        scope: REQUIRED_SCOPE,
    },
    TokenRoute {
        method: "POST",
        path: "/web-calls",
        scope: Scope::CallsWeb,
    },
    TokenRoute {
        method: "GET",
        path: "/web-calls/{id}",
        scope: Scope::CallsWeb,
    },
    // These two also take a session, as the console's own: see `live_calls::Translating`.
    TokenRoute {
        method: "POST",
        path: "/calls/live/{id}/translation",
        scope: Scope::CallsTranslate,
    },
    TokenRoute {
        method: "DELETE",
        path: "/calls/live/{id}/translation",
        scope: Scope::CallsTranslate,
    },
    // This one also takes a session in the calls section, as the console's own: see `cdrs::ReadingCdrs`.
    TokenRoute {
        method: "GET",
        path: "/cdrs",
        scope: Scope::CdrsRead,
    },
    // These five also take a session in the prompts section, as the console's own: see
    // `prompts::ReadingPrompts`.
    TokenRoute {
        method: "GET",
        path: "/prompts",
        scope: Scope::PromptsRead,
    },
    TokenRoute {
        method: "POST",
        path: "/prompts",
        scope: Scope::PromptsWrite,
    },
    TokenRoute {
        method: "GET",
        path: "/prompts/{id}/audio",
        scope: Scope::PromptsRead,
    },
    TokenRoute {
        method: "PUT",
        path: "/prompts/{id}/audio",
        scope: Scope::PromptsWrite,
    },
    TokenRoute {
        method: "DELETE",
        path: "/prompts/{id}",
        scope: Scope::PromptsWrite,
    },
];

/// A call to place, as a program asks for it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewCall {
    /// The number to call.
    to: String,
    destination: NewDestination,
}

/// Who takes the call: exactly one of a voice bot and an extension.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewDestination {
    #[serde(default)]
    voice_bot: Option<String>,
    /// What the bot is for on this call. Only beside `voice_bot`.
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    extension: Option<String>,
}

/// The organisation's token on this request, if it may place calls.
async fn originating_token(
    state: &AppState,
    tenant: &TenantId,
    headers: &HeaderMap,
) -> Result<TokenGrant, ApiError> {
    token_with(state, tenant, headers, REQUIRED_SCOPE, "place calls").await
}

/// The organisation's token on this request, if it carries `required`: for the routes a program calls with
/// an API token and no session. `purpose` finishes "this token may not ..." when the scope is missing.
pub(crate) async fn token_with(
    state: &AppState,
    tenant: &TenantId,
    headers: &HeaderMap,
    required: Scope,
    purpose: &str,
) -> Result<TokenGrant, ApiError> {
    if headers.contains_key(header::ORIGIN) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "this endpoint is for programs holding an API token, not for pages in a browser",
        ));
    }
    let Some(token) = crate::mcp::bearer(headers) else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "present an API token as Authorization: Bearer",
        ));
    };
    let grant = api_tokens::authenticate(&state.database, tenant, token)
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "that is not an API token of this organisation, or it has expired",
            )
        })?;
    if !grant.scopes.contains(&required) {
        let needed = serde_json::to_value(required)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_default();
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "insufficient_scope",
            format!("this token may not {purpose}: it needs the {needed} scope"),
        ));
    }
    if let Err(wait) = state.token_limits.admit(&grant.id, Instant::now()) {
        tracing::info!(organisation = %tenant, token = %grant.id, "an API token went past its request limit");
        return Err(ApiError::too_many(
            "rate_limited",
            "this token has sent too many requests; wait and try again",
            wait,
        ));
    }
    Ok(grant)
}

/// Place a call.
pub async fn originate(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match place(&state, &tenant, &headers, &body).await {
        Ok(id) => (
            StatusCode::ACCEPTED,
            Json(json!({ "id": id, "state": "in_progress" })),
        )
            .into_response(),
        Err(error) => error.into_response(),
    }
}

async fn place(
    state: &AppState,
    tenant: &TenantId,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<String, ApiError> {
    let grant = originating_token(state, tenant, headers).await?;
    let asked: NewCall = serde_json::from_slice(body).map_err(|error| {
        ApiError::invalid(format!(
            "the call is {{\"to\": \"<number>\", \"destination\": {{\"voice_bot\": \"<id>\"}} or {{\"extension\": \"<number>\"}}}}; the outbound flow decides the number shown, so there is no \"from\": {error}"
        ))
    })?;
    let to = asked.to.trim().to_owned();
    if !siphon_pbx_flow::validate::is_dialable(&to) {
        return Err(ApiError::invalid(
            "to is a number: an optional + and up to 32 digits",
        ));
    }
    let destination = destination(state, tenant, asked.destination).await?;
    let Some(placer) = &state.originate else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_connected",
            "this PBX takes no calls, so it cannot place one",
        ));
    };
    let call_id = originate::new_call_id()?;
    let subject = match &destination {
        Destination::VoiceBot { bot, .. } => format!("{to} to the voice bot {bot}"),
        Destination::Extension { number } => format!("{to} from extension {number}"),
    };
    placer
        .place(Request {
            call_id: call_id.clone(),
            tenant: tenant.clone(),
            to,
            destination,
            requested_by: originate::Requester::Token(grant.clone()),
        })
        .map_err(refused)?;
    // After the call is accepted, so a refused one is not audited as placed. A call that is placed and then
    // cannot be audited is still placed and still recorded, so the failure is logged rather than answered.
    if let Err(error) =
        audit::record_token_action(&state.database, tenant, &grant, "call.originated", &subject)
            .await
    {
        tracing::error!(organisation = %tenant, token = %grant.id, call_id, %error, "a call placed through the API could not be audited");
    }
    Ok(call_id)
}

/// The destination asked for, checked against the organisation's own bots and extensions.
async fn destination(
    state: &AppState,
    tenant: &TenantId,
    asked: NewDestination,
) -> Result<Destination, ApiError> {
    match (asked.voice_bot, asked.extension) {
        (Some(bot), None) => {
            let instructions = asked.instructions.unwrap_or_default();
            if instructions.chars().count() > siphon_pbx_flow::validate::MAX_VOICE_INSTRUCTIONS {
                return Err(ApiError::invalid(format!(
                    "instructions may have at most {} characters",
                    siphon_pbx_flow::validate::MAX_VOICE_INSTRUCTIONS
                )));
            }
            let bot = VoiceBotId::new(bot.trim());
            // One of the organisation's own bots, or the one the operator provides to every organisation:
            // the same lookup a voice block's call reaches its bot by, so a bot of another organisation is
            // not found here exactly as it is not found there.
            if !is_uuid(bot.as_str())
                || voice_bots::reach(&state.database, tenant, &bot)
                    .await?
                    .is_none()
            {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "voice bot not found",
                ));
            }
            Ok(Destination::VoiceBot { bot, instructions })
        }
        (None, Some(number)) if asked.instructions.is_none() => {
            let number = number.trim().to_owned();
            if extensions::check_number(&number).is_err()
                || !extensions::exists(&state.database, tenant, &number).await?
            {
                return Err(ApiError::new(
                    StatusCode::NOT_FOUND,
                    "not_found",
                    "extension not found",
                ));
            }
            Ok(Destination::Extension { number })
        }
        (None, Some(_)) => Err(ApiError::invalid(
            "instructions are for a voice bot; an extension is a person",
        )),
        _ => Err(ApiError::invalid(
            "the destination is exactly one of voice_bot and extension",
        )),
    }
}

fn refused(refusal: Refusal) -> ApiError {
    match refusal {
        Refusal::NotConnected => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_connected",
            refusal.to_string(),
        ),
        Refusal::AtCapacity { .. } => ApiError::too_many(
            "at_capacity",
            format!("{refusal}; wait for one to end"),
            std::time::Duration::from_secs(1),
        ),
        Refusal::TooManyRequests { retry_after, .. } => {
            ApiError::too_many("rate_limited", refusal.to_string(), retry_after)
        }
    }
}

/// What became of a call this token placed.
pub async fn placed(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let grant = match originating_token(&state, &tenant, &headers).await {
        Ok(grant) => grant,
        Err(error) => return error.into_response(),
    };
    if state
        .originate
        .as_ref()
        .is_some_and(|placer| placer.in_progress(&tenant, &id))
    {
        return Json(json!({ "id": id, "state": "in_progress" })).into_response();
    }
    match calls::placed_by(&state.database, &tenant, &grant.id, &id).await {
        Ok(call) => {
            let mut body = serde_json::to_value(&call).unwrap_or_default();
            if let Some(fields) = body.as_object_mut() {
                fields.insert("state".to_owned(), json!("ended"));
            }
            Json(body).into_response()
        }
        Err(error) => ApiError::from(error).into_response(),
    }
}
