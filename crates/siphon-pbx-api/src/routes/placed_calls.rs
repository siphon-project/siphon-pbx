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
//!
//! **A label of the caller's own.** `destination.external_ref` is how a backend that set the call up before
//! placing it recognises it afterwards: it is stored with the call and comes back in the record, in the voice
//! bot's brief and in the call detail record. While the call is still in progress the answer is the id and
//! the state only; the label is in the record once the call is over.
//!
//! **An operator places and reads back the same way.** `POST /operator/organisations/{id}/calls` takes the
//! same body, checks it with the same code, and is held to the same organisation limits and answered the same
//! way; it differs in who asks (an operator, from the console or with a `calls:originate` operator token) and
//! in what the record and the audit log name as the asker. There is one placing path, [`accept`].

use std::time::Instant;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use siphon_pbx_core::api_tokens::{self, Scope, TokenGrant};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::originate::{self, Destination, Refusal, Request, Requester};
use siphon_pbx_core::{
    FlowId, TenantId, VoiceBotId, audit, calls, extensions, flows, is_uuid, voice_bots,
};
use siphon_pbx_flow::model::FlowDirection;

use super::extensions::organisation;
use crate::AppState;
use crate::error::ApiError;
use crate::session::CurrentOperator;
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
/// translation routes, the call detail records, the prompts, the transfer settings, the queue status, the live calls and the queues' agents, which the console reaches with a session as well. The call events stream takes a token only.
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
    // These two also take a session in the integrations section, as the console's own: see
    // `transfer::ReadingTransfers`.
    TokenRoute {
        method: "GET",
        path: "/settings/transfer-destinations",
        scope: Scope::TransfersRead,
    },
    TokenRoute {
        method: "PUT",
        path: "/settings/transfer-destinations",
        scope: Scope::TransfersWrite,
    },
    // Also a session in the queues section: see `queue_status::ReadingQueues`.
    TokenRoute {
        method: "GET",
        path: "/queues/status",
        scope: Scope::QueuesRead,
    },
    // Also a session, a member's on their own calls: see `live_calls::Watching`.
    TokenRoute {
        method: "GET",
        path: "/calls/live",
        scope: Scope::CallsLive,
    },
    // A token and nothing else, the console reads `/calls/live`: see `call_events::FollowingCalls`.
    TokenRoute {
        method: "GET",
        path: "/calls/events",
        scope: Scope::CallsEvents,
    },
    // A token and nothing else, as the events: see `call_history::ReadingHistory`.
    TokenRoute {
        method: "GET",
        path: "/calls/history",
        scope: Scope::CallsHistory,
    },
    // These two also take a session in the queues section: see `queue_agents::ManagingAgents`.
    TokenRoute {
        method: "GET",
        path: "/queues/agents",
        scope: Scope::QueuesAgents,
    },
    TokenRoute {
        method: "GET",
        path: "/queues/{id}/agents",
        scope: Scope::QueuesAgents,
    },
    TokenRoute {
        method: "PUT",
        path: "/queues/{id}/agents/{number}",
        scope: Scope::QueuesAgents,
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
    /// The longest the bot may hold the call, in seconds from the answer: 1 to
    /// [`originate::MAX_CONVERSATION_SECS`], ten minutes when absent. Only beside `voice_bot`. Read as a
    /// signed integer so a negative or oversized number is refused with the rule rather than a parse error.
    #[serde(default)]
    max_secs: Option<i64>,
    #[serde(default)]
    extension: Option<String>,
    /// One of the organisation's published outbound flows, run once the number answers. Instead of
    /// `voice_bot` and `extension`, and with neither `instructions` nor `max_secs`: the flow's own voice block
    /// carries them.
    #[serde(default)]
    flow: Option<String>,
    /// The caller's own label for the call, 1 to 128 printable characters ([`originate::check_external_ref`]):
    /// stored with the call, told to a voice bot in its brief, carried in the call detail record and read
    /// back. For either kind of destination.
    #[serde(default)]
    external_ref: Option<String>,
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
    let accepted = accept(state, tenant, Requester::Token(grant.clone()), body).await?;
    // After the call is accepted, so a refused one is not audited as placed. A call that is placed and then
    // cannot be audited is still placed and still recorded, so the failure is logged rather than answered.
    if let Err(error) = audit::record_token_action(
        &state.database,
        tenant,
        &grant,
        "call.originated",
        &accepted.subject,
    )
    .await
    {
        tracing::error!(organisation = %tenant, token = %grant.id, call_id = accepted.call_id, %error, "a call placed through the API could not be audited");
    }
    Ok(accepted.call_id)
}

/// A call handed to the placer: the id it will be recorded under, and what the audit log says it was.
struct Accepted {
    call_id: String,
    subject: String,
}

/// Check the body asked for a call of `tenant` and hand it to the placer on `requester`'s behalf: the one
/// placing path both the organisation's route and the operator's take, so they cannot answer differently.
async fn accept(
    state: &AppState,
    tenant: &TenantId,
    requester: Requester,
    body: &[u8],
) -> Result<Accepted, ApiError> {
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
    let external_ref = asked.destination.external_ref.clone();
    if let Some(external_ref) = &external_ref {
        originate::check_external_ref(external_ref).map_err(ApiError::invalid)?;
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
        Destination::Flow { flow } => format!("{to} to the flow {flow}"),
    };
    placer
        .place(Request {
            call_id: call_id.clone(),
            tenant: tenant.clone(),
            to,
            destination,
            external_ref,
            requested_by: requester,
        })
        .map_err(refused)?;
    Ok(Accepted { call_id, subject })
}

/// The destination asked for, checked against the organisation's own bots and extensions.
async fn destination(
    state: &AppState,
    tenant: &TenantId,
    asked: NewDestination,
) -> Result<Destination, ApiError> {
    match (asked.voice_bot, asked.extension, asked.flow) {
        (None, None, Some(flow)) => {
            if asked.instructions.is_some() || asked.max_secs.is_some() {
                return Err(ApiError::invalid(
                    "instructions and max_secs are for a voice bot; a flow's own voice block carries them",
                ));
            }
            let flow = FlowId::new(flow.trim());
            // Found the way a go-to-flow block finds one: of this organisation, with a live version. One that
            // is not has to be told apart, because "does not exist" and "exists, publish it" are different
            // things for the program to do next.
            match flows::live_by_id(&state.database, tenant, &flow).await? {
                Some(live) => {
                    if live.document.direction() != Some(FlowDirection::Outbound) {
                        return Err(ApiError::invalid(
                            "a flow run on a placed call starts with the outbound block; this one is an inbound flow",
                        ));
                    }
                }
                None => {
                    return Err(match flows::get(&state.database, tenant, &flow).await {
                        Ok(_) => ApiError::new(
                            StatusCode::CONFLICT,
                            "not_published",
                            "this flow has no published version; publish it first",
                        ),
                        Err(siphon_pbx_core::Error::NotFound(_)) => {
                            ApiError::new(StatusCode::NOT_FOUND, "not_found", "flow not found")
                        }
                        Err(error) => error.into(),
                    });
                }
            }
            Ok(Destination::Flow { flow })
        }
        (Some(bot), None, None) => {
            let instructions = asked.instructions.unwrap_or_default();
            if instructions.chars().count() > siphon_pbx_flow::validate::MAX_VOICE_INSTRUCTIONS {
                return Err(ApiError::invalid(format!(
                    "instructions may have at most {} characters",
                    siphon_pbx_flow::validate::MAX_VOICE_INSTRUCTIONS
                )));
            }
            let max_secs = match asked.max_secs {
                Some(seconds) => {
                    originate::check_conversation_secs(seconds).map_err(ApiError::invalid)?
                }
                None => originate::DEFAULT_CONVERSATION_SECS,
            };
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
            Ok(Destination::VoiceBot {
                bot,
                instructions,
                max_secs,
            })
        }
        (None, Some(number), None) if asked.instructions.is_none() && asked.max_secs.is_none() => {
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
        (None, Some(_), None) => Err(ApiError::invalid(
            "instructions and max_secs are for a voice bot; an extension is a person",
        )),
        _ => Err(ApiError::invalid(
            "the destination is exactly one of voice_bot, extension and flow",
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
    read_back(
        &state,
        &tenant,
        &id,
        false,
        calls::placed_by(&state.database, &tenant, &grant.id, &id),
    )
    .await
}

/// The call `id` as a program polling for it is told: `in_progress` until it is over, then its record.
/// `found` is the lookup of the finished call, which decides whose calls the reader may see.
async fn read_back(
    state: &AppState,
    tenant: &TenantId,
    id: &str,
    by_operator: bool,
    found: impl std::future::Future<Output = siphon_pbx_core::Result<calls::Call>>,
) -> Response {
    // The in-progress answer is held to the same rule as the record: the operator's reader is told of a call
    // an operator placed and of no other.
    let in_progress = state.originate.as_ref().is_some_and(|placer| {
        if by_operator {
            placer.in_progress_for_operator(tenant, id)
        } else {
            placer.in_progress(tenant, id)
        }
    });
    if in_progress {
        return Json(json!({ "id": id, "state": "in_progress" })).into_response();
    }
    match found.await {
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

/// `POST /operator/organisations/{id}/calls`: place a call for an organisation the operator names, from the
/// console or with an operator token holding `calls:originate`. The body, the originator, the limits and the
/// answers are the organisation route's; the audit log and the call's record name the operator token (else the
/// operator) as the asker.
pub async fn operator_originate(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    let tenant = match organisation(&state, &id).await {
        Ok(tenant) => tenant,
        Err(error) => return error.into_response(),
    };
    let asker = operator
        .via_token
        .as_ref()
        .map_or_else(|| operator.name.clone(), |token| token.name.clone());
    match accept(&state, &tenant, Requester::Operator { name: asker }, &body).await {
        Ok(accepted) => {
            if let Err(error) = audit::record_action(
                &state.database,
                &tenant,
                Actor::Operator(&operator),
                "call.originated",
                &accepted.subject,
            )
            .await
            {
                tracing::error!(organisation = %tenant, call_id = accepted.call_id, %error, "a call an operator placed could not be audited");
            }
            (
                StatusCode::ACCEPTED,
                Json(json!({ "id": accepted.call_id, "state": "in_progress" })),
            )
                .into_response()
        }
        Err(error) => error.into_response(),
    }
}

/// `GET /operator/organisations/{id}/calls/{call_id}`: what became of a call an operator placed for the
/// organisation, in the shape the organisation's own `GET /calls/{id}` answers. A call of another
/// organisation, or one that was not placed by an operator, is not found.
pub async fn operator_placed(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path((id, call_id)): Path<(String, String)>,
) -> Response {
    let tenant = match organisation(&state, &id).await {
        Ok(tenant) => tenant,
        Err(error) => return error.into_response(),
    };
    read_back(
        &state,
        &tenant,
        &call_id,
        true,
        calls::placed_by_operator(&state.database, &tenant, &call_id),
    )
    .await
}
