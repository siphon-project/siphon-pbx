//! `/voice-bot`: where an organisation's voice bot is, and what it needs to serve one call.
//!
//! Two kinds of route live here and they are authenticated differently on purpose.
//!
//! **The settings** (`/api/v1/voice-bot`) are an administrator's, behind the organisation's session like
//! every other setting. The bot's secret is write-only: it goes in a body and never comes back out, so
//! nothing here may be cached.
//!
//! **The session routes** (`/voice/sessions/...`) are the bot's, and the bot is not a user: it is a
//! service the organisation runs, reached from outside the session cookie and outside the
//! `X-Requested-With` gate, the way the provisioning link a phone fetches is. It authenticates with two
//! things, each answering a different question:
//!
//!   * the **session token**, in the path, which says *which call*. It is minted per call, names one live
//!     call and grants nothing beyond it, and dies when the call leaves the block. It is not a credential
//!     — which is what makes it safe to travel in the address the media engine dials;
//!   * the organisation's **bot secret**, in an `Authorization: Bearer` header, which says *whose bot*.
//!     That is the credential, it is sealed under the master key, and it never appears in a URL.
//!
//! A request that fails either is answered `404` with nothing in it. Not `401` and not `403`: a bot that
//! could tell "no such session" from "wrong secret" from "that session belongs to somebody else" could
//! enumerate the live calls of every organisation on the instance by guessing tokens.
//!
//! **A session on another node.** Sessions live in the process whose call they serve, so where several
//! nodes share one database behind one name a bot's request may reach a node that does not hold its session.
//! Such a node hands the request, once and unchanged, to the node the token names
//! ([`siphon_pbx_core::session_forwarding`] has the rules and why a forward needs no signature of its own),
//! and relays only whether it was served: the owning node authenticates it exactly as above.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::VoiceBotId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::call_context::{self, ContextDescription};
use siphon_pbx_core::default_flow_template;
use siphon_pbx_core::deployment_voice_bot::{
    self, DeploymentVoiceBot, DeploymentVoiceBotSettings, ProvidedVoiceBot,
};
use siphon_pbx_core::https;
use siphon_pbx_core::instances;
use siphon_pbx_core::new_organisation_flow::{self, DefaultFlowStatus};
use siphon_pbx_core::session_forwarding::{FORWARDED_HEADER, NotForwarded};
use siphon_pbx_core::transfer_destinations::TransferMode;
use siphon_pbx_core::voice_bot_audio::{self, SettingDescription};
use siphon_pbx_core::voice_bot_media::{self, MediaDescription};
use siphon_pbx_core::voice_bots::{
    self, BotAuthentication, HostedRuntime, Role, VoiceBot, VoiceBotSettings,
};
use siphon_pbx_core::voice_sessions::{
    OriginateAnswer, OriginateRefusal, OriginateReply, OriginateRequest, SessionBrief,
    SessionOwner, SessionToken, StopRecordingAnswer, StopRecordingReply, StopRecordingRequest,
    TransferAnswer, TransferAsked, TransferReply, TransferRequest, VoiceReport,
};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

/// The longest option a bot may report, in characters.
///
/// A report comes off a network connection and, on a spoken menu, out of a language model: its length is
/// not ours to assume. The executor bounds what reaches a trace as well, but refusing a megabyte at the
/// door is cheaper than carrying it through the call's actor first. Generous against every option name
/// anyone would draw, and far under anything that would matter.
const MAX_REPORTED_OPTION: usize = 200;

/// The longest reason a bot may give for failing, in characters.
const MAX_REPORTED_REASON: usize = 400;

/// The largest body a session route accepts. A report is a few fields; anything larger is not one.
pub const MAX_REPORT_BYTES: usize = 8 * 1024;

pub(super) fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

// ── the organisation's bots ──────────────────────────────────────────────────────────────────────

/// One of the three jobs a conversation needs, as the console offers it.
///
/// The disclosure sentences come from Rust rather than the browser, for the same reason an AI provider's
/// do: they describe what the code actually sends, and a copy in the browser is a copy that drifts.
#[derive(Debug, Serialize)]
pub struct RoleDescription {
    role: Role,
    /// What a call sends to the provider serving this role.
    sends: &'static str,
    /// What it sends when the runtime loads the model itself, which is nothing.
    sends_when_local: &'static str,
    /// Whether the runtime can do this job with a model of its own at all. False for the language model:
    /// an open-weight model served over the `v1` shape is an `openai-compatible` provider with a base URL
    /// on the organisation's own hardware, so there would be two ways to say one thing.
    can_be_local: bool,
}

/// Whether this deployment runs voice bots of its own, and what each job of one would send.
#[derive(Debug, Serialize)]
pub struct Hosting {
    /// Whether a bot of the hosted kind can be created here at all.
    runs_bots: bool,
    /// Whether the operator named private networks a bot somebody else runs may be reached on over plain
    /// `ws://`, at an address written out inside one. Which networks they are is the operator's and is not
    /// said: the save is checked against them and its refusal says when an address falls outside.
    plain_ws_on_private_networks: bool,
    roles: Vec<RoleDescription>,
}

/// What the console needs to know about the deployment's own voice runtime.
///
/// A route rather than a field of `/status`, because it is about one feature and because an organisation's
/// user reads it: `/status` is the operator console's.
pub async fn hosting(
    State(state): State<AppState>,
    _acting: Acting<section::DataSharing>,
) -> ApiResult<Json<Hosting>> {
    Ok(Json(Hosting {
        runs_bots: state.voice_runtime.is_some(),
        plain_ws_on_private_networks: !state.voice_bot_private_networks.is_empty(),
        roles: Role::ALL
            .into_iter()
            .map(|role| RoleDescription {
                role,
                sends: role.sends(),
                sends_when_local: role.sends_when_local(),
                can_be_local: role != Role::LanguageModel,
            })
            .collect(),
    }))
}

/// The organisation's bots, by name.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
) -> ApiResult<impl IntoResponse> {
    let bots = voice_bots::list(&state.database, acting.organisation()).await?;
    Ok((no_store(), Json::<Vec<VoiceBot>>(bots)))
}

/// One of the organisation's bots.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let bot = voice_bots::get(&state.database, acting.organisation(), &VoiceBotId::new(id)).await?;
    Ok((no_store(), Json(bot)))
}

/// Add a bot. Refused as the second one while a live flow version leaves a voice block unnamed, because
/// such a block resolves to the organisation's bot only while there is exactly one to mean.
pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
    ApiJson(body): ApiJson<VoiceBotSettings>,
) -> ApiResult<impl IntoResponse> {
    // As for a provider's key: an operator may not set the secret.
    if body.secret.is_some() {
        acting.may_set_a_secret()?;
    }
    let bot = voice_bots::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        state.voice_runtime.is_some(),
        &state.voice_bot_private_networks,
        &body,
    )
    .await?;
    Ok((no_store(), Json(bot)))
}

/// Change a bot. Sent without a secret, or with an empty one, it keeps the secret it has.
pub async fn update(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<VoiceBotSettings>,
) -> ApiResult<impl IntoResponse> {
    // As for a provider's key: an operator may not set the secret, and a bot that already holds one is
    // refused to them as a whole by the core write. A bot holding no secret may still be moved.
    if body.secret.is_some() {
        acting.may_set_a_secret()?;
    }
    let bot = voice_bots::update(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        state.voice_runtime.is_some(),
        &state.voice_bot_private_networks,
        &VoiceBotId::new(id),
        &body,
    )
    .await?;
    Ok((no_store(), Json(bot)))
}

/// Remove a bot. Refused while a flow names it, and the refusal says which flows do; a voice block that
/// names no bot holds no reference, so removing the last bot leaves such a block taking its unavailable
/// port, which is what having no bot has always meant.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::DataSharing>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    voice_bots::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &VoiceBotId::new(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The bot the operator provides, as this organisation sees it: its name and whether the organisation may
/// use bots of its own beside it, or `null` while none is set (and then it may).
///
/// A voice block naming no bot reaches it while the organisation has no bot of its own; with
/// `organisations_may_add_bots` false, every voice block reaches it and adding a bot is refused
/// (`organisation_bots_not_allowed`). Nothing about where it is or how it authenticates: that is the
/// operator's, and the same for every organisation.
pub async fn provided(
    State(state): State<AppState>,
    _acting: Acting<section::DataSharing>,
) -> ApiResult<impl IntoResponse> {
    let provided = deployment_voice_bot::provided(&state.database).await?;
    Ok((no_store(), Json::<Option<ProvidedVoiceBot>>(provided)))
}

/// What each setting of a bot's `context` sends, in the order a picker lists them.
pub async fn contexts(
    _acting: Acting<section::DataSharing>,
) -> ApiResult<Json<Vec<ContextDescription>>> {
    Ok(Json(call_context::descriptions()))
}

/// The same catalogue, at the operator address, for the bot the deployment provides.
pub async fn operator_contexts(
    _operator: CurrentOperator,
) -> ApiResult<Json<Vec<ContextDescription>>> {
    Ok(Json(call_context::descriptions()))
}

/// What each setting of a bot's `media` does, in the order a picker lists them.
pub async fn media(
    _acting: Acting<section::DataSharing>,
) -> ApiResult<Json<Vec<MediaDescription>>> {
    Ok(Json(voice_bot_media::descriptions()))
}

/// The same catalogue, at the operator address, for the bot the deployment provides.
pub async fn operator_media(_operator: CurrentOperator) -> ApiResult<Json<Vec<MediaDescription>>> {
    Ok(Json(voice_bot_media::descriptions()))
}

/// Each audio setting a bot may change from its `media` preset, in the order a console lists them.
pub async fn audio(
    _acting: Acting<section::DataSharing>,
) -> ApiResult<Json<Vec<SettingDescription>>> {
    Ok(Json(voice_bot_audio::catalogue()))
}

/// The same catalogue, at the operator address, for the bot the deployment provides.
pub async fn operator_audio(
    _operator: CurrentOperator,
) -> ApiResult<Json<Vec<SettingDescription>>> {
    Ok(Json(voice_bot_audio::catalogue()))
}

// ── the operator's bot ───────────────────────────────────────────────────────────────────────────────

/// The voice bot the deployment provides, or `null` while none is set. Never its secret.
pub async fn operator_get(
    State(state): State<AppState>,
    _operator: CurrentOperator,
) -> ApiResult<impl IntoResponse> {
    let bot = deployment_voice_bot::get(&state.database).await?;
    Ok((no_store(), Json::<Option<DeploymentVoiceBot>>(bot)))
}

/// Set the voice bot the deployment provides, or change it. The first time it needs a secret; sent without
/// one afterwards, or with an empty one, it keeps the secret it has.
pub async fn operator_set(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<DeploymentVoiceBotSettings>,
) -> ApiResult<impl IntoResponse> {
    let bot = deployment_voice_bot::set(
        &state.database,
        &operator,
        state.master_key.as_deref(),
        &state.voice_bot_private_networks,
        &body,
    )
    .await?;
    Ok((no_store(), Json(bot)))
}

/// Remove the voice bot the deployment provides. A voice block that reached it takes its unavailable port
/// from then on, as it did before it was set. Refused (409) while organisations may not add bots of their
/// own, since that setting is the bot's and would go with it.
pub async fn operator_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<StatusCode> {
    deployment_voice_bot::delete(&state.database, &operator).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ── bringing organisations up to the current default flow ────────────────────────────────────────────

/// What the operator's request to bring organisations up to the current default flow says.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultFlowRequest {
    /// List what would change and write nothing. Said every time and never assumed, so a script that means to
    /// write says so.
    pub dry_run: bool,
}

/// Bring the organisations whose default flow is still exactly what was provisioned up to the current default
/// flow, as a new published version each, or list what would be (`dry_run`): 200 with every organisation that
/// has a default flow and what became of it. Never run by anything but this request: not a deploy, not a start,
/// not `voice-bot apply`. From the console or with a `voice-bot:write` token.
///
/// 409 `no_deployment_voice_bot` while the deployment has no bot, since there is no default to bring anyone to.
pub async fn operator_update_default_flows(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<DefaultFlowRequest>,
) -> ApiResult<impl IntoResponse> {
    let update =
        new_organisation_flow::update_existing(&state.database, &operator, body.dry_run).await?;
    for entry in &update.organisations {
        if entry.status == DefaultFlowStatus::Updated {
            state.metrics.flow_published();
            tracing::info!(organisation = %entry.organisation, operator = %operator.operator_id, "an organisation's default flow was brought up to the current default by the operator");
        }
    }
    Ok((no_store(), Json(update)))
}

// ── the default-flow template ────────────────────────────────────────────────────────────────────────

/// Which flow becomes the template.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultFlowTemplateRequest {
    pub organisation_id: siphon_pbx_core::TenantId,
    pub flow_id: siphon_pbx_core::FlowId,
}

/// The default-flow template: where it came from, its digest, who set it and when, and the document. `404` while
/// none is set.
pub async fn operator_template_get(
    State(state): State<AppState>,
    _operator: CurrentOperator,
) -> ApiResult<impl IntoResponse> {
    let template = default_flow_template::get(&state.database).await?.ok_or(
        siphon_pbx_core::error::Error::NotFound("default flow template"),
    )?;
    Ok((no_store(), Json(template)))
}

/// Make the live version of an organisation's flow the template: a snapshot, not a link. `422` when the flow has
/// no published version (`invalid`) or cannot be one (`template_refused`, with every reason); `404` for an
/// organisation or flow that is not there; `409 no_deployment_voice_bot` while there is no bot.
pub async fn operator_template_set(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<DefaultFlowTemplateRequest>,
) -> ApiResult<impl IntoResponse> {
    let template = default_flow_template::set(
        &state.database,
        &operator,
        &body.organisation_id,
        &body.flow_id,
    )
    .await?;
    tracing::info!(operator = %operator.operator_id, version = %template.version, "the default flow template was set by the operator");
    Ok((no_store(), Json(template)))
}

/// Clear the template: default flows are the built-in one again. `404` when there is none.
pub async fn operator_template_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<StatusCode> {
    default_flow_template::clear(&state.database, &operator).await?;
    tracing::info!(operator = %operator.operator_id, "the default flow template was cleared by the operator");
    Ok(StatusCode::NO_CONTENT)
}

// ── the recording notice ─────────────────────────────────────────────────────────────────────────────

/// The recording notice a new organisation's flow plays before the call is recorded, as WAV (16-bit PCM). `404`
/// while none is uploaded. Its entity tag is the digest of the audio, so a console keeps a copy it can check.
pub async fn operator_notice_audio(
    State(state): State<AppState>,
    _operator: CurrentOperator,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let stored = deployment_voice_bot::recording_notice_audio(&state.database)
        .await?
        .ok_or(siphon_pbx_core::error::Error::NotFound("recording notice"))?;
    let entity_tag = stored.entity_tag();
    if super::prompts::client_has(&headers, &entity_tag) {
        return Ok((
            StatusCode::NOT_MODIFIED,
            super::prompts::caching(&entity_tag)?,
        )
            .into_response());
    }
    Ok((
        super::prompts::caching(&entity_tag)?,
        [(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("audio/wav"),
        )],
        stored.wav,
    )
        .into_response())
}

/// Upload the recording notice as the raw WAV body, or replace it. Held to the rules of a prompt upload; one
/// that is refused changes nothing (`422`). `409` while no voice bot is set. Answers with the bot.
pub async fn operator_notice_set(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<impl IntoResponse> {
    super::prompts::require_wav(&headers)?;
    let bot = deployment_voice_bot::set_recording_notice(&state.database, &operator, &body).await?;
    Ok((no_store(), Json(bot)))
}

/// Remove the recording notice. `409` while new organisations are set to be recorded, which needs it; `404`
/// when there is none. Answers with the bot.
pub async fn operator_notice_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<impl IntoResponse> {
    let bot = deployment_voice_bot::clear_recording_notice(&state.database, &operator).await?;
    Ok((no_store(), Json(bot)))
}

// ── the bot's own routes ─────────────────────────────────────────────────────────────────────────────

/// What a bot says it made of the conversation.
#[derive(Debug, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
enum Report {
    /// The caller asked for this. Whatever the bot sends: the flow checks it against the block's own
    /// declared options and routes anything else out of `no_match`.
    Chose { option: String },
    /// The conversation is over and there is nothing to choose.
    Finished,
    /// The bot cannot serve this call.
    Failed {
        #[serde(default)]
        reason: String,
    },
    /// On a consult: the destination takes the call.
    Accept,
    /// On a consult: the destination will not take it.
    Decline {
        #[serde(default)]
        reason: String,
    },
}

/// Nothing, said the only way a session route says anything went wrong.
///
/// One answer for every failure: an unknown token, a token of another organisation, a missing secret, a
/// wrong secret, a malformed body and a call that has moved on. Distinguishing them would hand a bot a
/// way to find out which tokens exist and which organisations are on this instance.
fn nothing() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

/// Whether a request came from a page in a browser, which a bot's never does.
///
/// Refused for the same reason `/mcp` and the internal routes refuse it: these routes sit outside the
/// `X-Requested-With` gate because the thing calling them is a service rather than our own page, so the
/// gate that normally stops another site's page reaching an endpoint is not there to stop it.
fn from_a_browser(headers: &HeaderMap) -> bool {
    headers.contains_key(axum::http::header::ORIGIN)
}

/// How long a forward to the node holding a session may take, in all. The bot is waiting on the request,
/// and the owning node answers from memory and one database read.
const FORWARD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// The largest answer a forward relays: a brief, which for a bot this deployment runs carries its providers'
/// settings. Far over any real one.
const FORWARD_MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// Which of the session routes a request was for.
#[derive(Debug, Clone, Copy)]
enum SessionRoute {
    Brief,
    Report,
    Transfer,
    Originate,
    Ready,
    RecordingStop,
}

/// The longest a transfer request is held open waiting for its verdict: 210 s.
///
/// Above the longest a transfer can take on the call's side — a cold transfer rings for at most
/// [`siphon_pbx_flow::executor::MAX_TRANSFER_RING_MS`], a REFER waits at most
/// [`siphon_pbx_flow::executor::REFER_VERDICT_MS`], and a warm one rings for at most the same and then consults
/// for at most [`siphon_pbx_flow::executor::CONSULT_MS`], on one timer the call keeps — so a verdict always
/// arrives first and this bound is only ever reached by a call that has stopped answering for itself. The 30 s
/// over the longest of them is the room for a verdict to cross from the call to here. A bot's own client must
/// allow at least this long; the stack's proxy sets no response deadline on this route.
pub const TRANSFER_ANSWER_DEADLINE: std::time::Duration = std::time::Duration::from_millis(
    siphon_pbx_flow::executor::MAX_TRANSFER_RING_MS
        + siphon_pbx_flow::executor::CONSULT_MS
        + 30_000,
);

// The bound has to clear every one of the call's own deadlines, or a bot would be told `failed` about a
// transfer that then went through.
const _: () = {
    let deadline = TRANSFER_ANSWER_DEADLINE.as_millis();
    if deadline <= siphon_pbx_flow::executor::MAX_TRANSFER_RING_MS as u128
        || deadline <= siphon_pbx_flow::executor::REFER_VERDICT_MS as u128
        || deadline
            <= (siphon_pbx_flow::executor::MAX_TRANSFER_RING_MS
                + siphon_pbx_flow::executor::CONSULT_MS) as u128
    {
        panic!("a transfer's answer deadline must outlast the call's own transfer deadlines");
    }
};

/// The longest summary of the call a bot may send with a transfer, in characters.
const MAX_TRANSFER_SUMMARY: usize = 1_000;

/// The longest number a bot may name, in characters. Far over any real one.
const MAX_TRANSFER_NUMBER: usize = 32;

/// The answer from the node holding this session, when the session is not here and the token names a live
/// node to hand the request to; `None` when the request is to be answered here, as it always was.
///
/// Answered here (and so, for a session this node does not hold, with the same `404` as any other miss)
/// whenever this node has no cluster address, holds the session itself, the request comes from a page or
/// presents no credential, the token names no other node, or the request was already forwarded once. A
/// forward that is refused after that — the node is not a live member, its address is outside the cluster
/// network, it cannot be reached, or it does not serve the request — is answered `404` too, and logged.
async fn answered_elsewhere(
    state: &AppState,
    headers: &HeaderMap,
    token: &SessionToken,
    route: SessionRoute,
    body: &Bytes,
) -> Option<Response> {
    let forwarding = state.voice_forwarding.as_deref()?;
    if state.voice_sessions.owner(token).is_some() || from_a_browser(headers) {
        return None;
    }
    let presented = bearer(headers)?;
    let forwarded_by = headers
        .get(FORWARDED_HEADER)
        .map(|value| value.to_str().unwrap_or_default());
    let node = match forwarding.candidate(token, forwarded_by) {
        Ok(node) => node,
        Err(reason @ NotForwarded::AlreadyForwarded { .. }) => {
            tracing::info!(%reason, "a forwarded voice session request missed here too; not forwarding it again");
            return None;
        }
        Err(reason) => {
            tracing::debug!(%reason, "a voice session request missed here");
            return None;
        }
    };
    let members = match instances::live(&state.database).await {
        Ok(members) => members,
        Err(error) => {
            tracing::error!(
                %node,
                %error,
                "a voice session request names another node, and the membership could not be read"
            );
            return Some(nothing());
        }
    };
    let target = match forwarding.target(&node, &members) {
        Ok(target) => target,
        Err(reason) => {
            tracing::warn!(%reason, "a voice session request names another node it cannot be handed to");
            return Some(nothing());
        }
    };
    // The token was checked by `candidate` to be hex and a node id, so it is safe in a path as it stands.
    let url = match route {
        SessionRoute::Brief => format!("http://{target}/voice/sessions/{token}"),
        SessionRoute::Report => format!("http://{target}/voice/sessions/{token}/report"),
        SessionRoute::Transfer => format!("http://{target}/voice/sessions/{token}/transfer"),
        SessionRoute::Originate => format!("http://{target}/voice/sessions/{token}/originate"),
        SessionRoute::Ready => format!("http://{target}/voice/sessions/{token}/ready"),
        SessionRoute::RecordingStop => {
            format!("http://{target}/voice/sessions/{token}/recording/stop")
        }
    };
    let request = match route {
        SessionRoute::Brief => https::Request::get(&url),
        SessionRoute::Report
        | SessionRoute::Transfer
        | SessionRoute::Originate
        | SessionRoute::Ready
        | SessionRoute::RecordingStop => {
            https::Request::post(&url, "application/json", body.to_vec())
        }
    }
    .and_then(|request| request.secret_header("authorization", &format!("Bearer {presented}")))
    .and_then(|request| request.header(FORWARDED_HEADER, forwarding.node().as_str()))
    .map(https::Request::on_the_cluster_network);
    let request = match request {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(%node, %error, "a voice session request could not be handed to its node");
            return Some(nothing());
        }
    };
    let limits = https::Limits {
        // A transfer is held open on the owning node until it is settled, so its forward waits as long.
        deadline: match route {
            SessionRoute::Transfer => TRANSFER_ANSWER_DEADLINE + FORWARD_DEADLINE,
            SessionRoute::Brief
            | SessionRoute::Report
            | SessionRoute::Originate
            | SessionRoute::Ready
            | SessionRoute::RecordingStop => FORWARD_DEADLINE,
        },
        max_response_bytes: FORWARD_MAX_RESPONSE_BYTES,
    };
    match https::send(request, limits).await {
        Ok(answer) if answer.status == 200 && matches!(route, SessionRoute::Brief) => Some(
            (
                no_store(),
                [(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                answer.body,
            )
                .into_response(),
        ),
        Ok(answer)
            if answer.status == 204
                && matches!(route, SessionRoute::Report | SessionRoute::Ready) =>
        {
            Some(StatusCode::NO_CONTENT.into_response())
        }
        // A refused `connect` carries the owning node's own short reason, which the bot is owed so it can
        // retry within the wait; the bot proved the session before it was asked anything.
        Ok(answer) if answer.status == 422 && matches!(route, SessionRoute::Ready) => Some(
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                no_store(),
                [(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                answer.body,
            )
                .into_response(),
        ),
        // A transfer's verdict, its refusal and a request it could not read all carry the owning node's own
        // answer, which says nothing about whether a session exists that the bot has not already proved.
        Ok(answer)
            if matches!(route, SessionRoute::Transfer)
                && matches!(answer.status, 200 | 400 | 403) =>
        {
            Some(
                (
                    StatusCode::from_u16(answer.status).unwrap_or(StatusCode::OK),
                    no_store(),
                    [(
                        axum::http::header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    answer.body,
                )
                    .into_response(),
            )
        }
        // A request to stop the recording is answered at once on the owning node, `200` for what was
        // asked and `503` for a recording the engine would not stop. The bot proved the session first.
        Ok(answer)
            if matches!(route, SessionRoute::RecordingStop)
                && matches!(answer.status, 200 | 503) =>
        {
            Some(
                (
                    StatusCode::from_u16(answer.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                    no_store(),
                    [(
                        axum::http::header::CONTENT_TYPE,
                        HeaderValue::from_static("application/json"),
                    )],
                    answer.body,
                )
                    .into_response(),
            )
        }
        // A request for a call back is answered at once on the owning node, with a body that says why for
        // anything but a call placed. The bot proved the session before it was asked anything, so the answer
        // is relayed as it came, and a limit's wait is put back in the header it was read from.
        Ok(answer)
            if matches!(route, SessionRoute::Originate)
                && matches!(answer.status, 202 | 403 | 422 | 429 | 503) =>
        {
            let status =
                StatusCode::from_u16(answer.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
            let retry_after = serde_json::from_slice::<serde_json::Value>(&answer.body)
                .ok()
                .and_then(|body| body.get("retry_after_secs")?.as_u64())
                .filter(|_| status == StatusCode::TOO_MANY_REQUESTS);
            let mut response = (
                status,
                no_store(),
                [(
                    axum::http::header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                answer.body,
            )
                .into_response();
            if let Some(seconds) = retry_after {
                response
                    .headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, HeaderValue::from(seconds));
            }
            Some(response)
        }
        Ok(answer) => {
            tracing::debug!(
                %node,
                status = answer.status,
                "the node a voice session request was handed to did not serve it"
            );
            Some(nothing())
        }
        Err(error) => {
            tracing::warn!(%node, %error, "the node a voice session request names could not be reached");
            Some(nothing())
        }
    }
}

/// The bearer credential a request presents, if it presents one.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Who a session was minted for, once **that bot's** secret has been presented for it.
///
/// The order matters and is the whole of the authentication: the token says which bot to ask about, that
/// bot's own secret is opened, and the presented credential is compared against it in constant time. A
/// token whose bot has no secret stored authenticates nothing, so it is refused — the alternative would be
/// an endpoint anybody can report to as soon as a token leaks.
///
/// **This is where one bot's secret stops opening another bot's session**, and it is one line of it: the
/// secret fetched belongs to the bot the session names, so a sibling bot presenting its own secret is
/// compared against a value it does not equal. Nothing here widens to "any secret of this organisation",
/// which is what it would have had to be while an organisation had one bot.
/// Whose session it is, and whether the thing asking is the deployment's own voice runtime.
///
/// **The kind of bot decides which credential is accepted, and it decides it exclusively.** A bot somebody
/// else runs is authenticated by its own secret; a bot this deployment runs is authenticated by the
/// deployment's runtime token, which is the only credential that reaches a brief carrying provider keys. So
/// the runtime's token cannot open a session of somebody else's bot, and no bot secret can open one of the
/// runtime's — swap the two arms below and both of those become possible, which is what the named tests in
/// `tests/api.rs` fail on.
struct Authorised {
    owner: SessionOwner,
    /// Whether this session's bot is one this deployment runs, and so is to be given what it needs to run
    /// the conversation. Never inferred from the credential presented: read from the bot.
    is_the_runtime: bool,
}

async fn authorised(
    state: &AppState,
    headers: &HeaderMap,
    token: &SessionToken,
) -> Option<Authorised> {
    if from_a_browser(headers) {
        return None;
    }
    let presented = bearer(headers)?;
    let owner = state.voice_sessions.owner(token)?;
    let authentication = match voice_bots::authentication(
        &state.database,
        state.master_key.as_deref(),
        &owner.tenant,
        &owner.bot,
    )
    .await
    {
        Ok(Some(authentication)) => authentication,
        Ok(None) => {
            tracing::warn!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                "a voice bot reported on a call of a bot that no longer exists; refusing it"
            );
            return None;
        }
        Err(error) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                %error,
                "a voice bot's credential could not be read"
            );
            return None;
        }
    };
    match authentication {
        BotAuthentication::Secret(secret) => secret.matches(presented).then_some(Authorised {
            owner,
            is_the_runtime: false,
        }),
        BotAuthentication::NoSecret => {
            tracing::warn!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                "a voice bot reported on a call, but that bot has no secret stored, so nothing can tell \
                 its reports from a stranger's; refusing it"
            );
            None
        }
        BotAuthentication::TheRuntime => {
            let runtime = state.voice_runtime.as_deref()?;
            runtime.authenticates(presented).then_some(Authorised {
                owner,
                is_the_runtime: true,
            })
        }
    }
}

/// What the bot holding this session is for: the block's instructions, the options it may report, and the
/// call's own identifier. Nothing about the caller.
/// A brief as it goes out: the session's own, plus what a bot this deployment runs needs to run the
/// conversation.
///
/// Flattened, so the brief an endpoint bot reads is byte for byte what it was before this existed — a
/// hosted bot's brief is that same document with one more field, not a second shape.
#[derive(Debug, Serialize)]
struct ServedBrief {
    #[serde(flatten)]
    brief: SessionBrief,
    /// Absent for a bot somebody else runs, which holds its own credentials and is never given ours.
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime: Option<HostedRuntime>,
}

pub async fn brief(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) =
        answered_elsewhere(&state, &headers, &token, SessionRoute::Brief, &Bytes::new()).await
    {
        return answer;
    }
    let Some(authorised) = authorised(&state, &headers, &token).await else {
        return nothing();
    };
    let Ok(brief) = state.voice_sessions.brief(&token, &authorised.owner) else {
        return nothing();
    };
    let runtime = if authorised.is_the_runtime {
        match voice_bots::runtime_configuration(
            &state.database,
            state.master_key.as_deref(),
            &authorised.owner.tenant,
            &authorised.owner.bot,
        )
        .await
        {
            Ok(runtime) => Some(runtime),
            Err(error) => {
                // Loud, and then nothing: a runtime given a brief with no configuration in it would build
                // a pipeline out of defaults nobody chose, so it is told this session cannot be served and
                // the call takes the block's unavailable port. The message names what refused; it cannot
                // name a key, because `RuntimeKey` has no `Display` and `ApiKey` has no `Debug`.
                tracing::error!(
                    organisation = %authorised.owner.tenant,
                    bot = %authorised.owner.bot,
                    %error,
                    "a voice bot this PBX runs asked for its brief and its providers could not be read"
                );
                return nothing();
            }
        }
    } else {
        None
    };
    (no_store(), Json(ServedBrief { brief, runtime })).into_response()
}

/// Take a bot's report and hand it to the call it names.
///
/// The answer says only whether the report reached a call that was waiting for one. What the flow then
/// does with it is the flow's business, and deliberately not told to the bot: a bot that learnt which
/// port a call took would be learning the organisation's routing from the outside.
pub async fn report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) =
        answered_elsewhere(&state, &headers, &token, SessionRoute::Report, &body).await
    {
        return answer;
    }
    let Some(owner) = authorised(&state, &headers, &token).await.map(|a| a.owner) else {
        return nothing();
    };
    let Ok(report) = serde_json::from_slice::<Report>(&body) else {
        return nothing();
    };
    let report = match report {
        Report::Chose { option } if option.chars().count() > MAX_REPORTED_OPTION => {
            tracing::info!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                characters = option.chars().count(),
                "a voice bot reported an option longer than any option name, so it is not one; the \
                 call takes its no-match port"
            );
            // Truncated rather than refused: it is still a report, and still one no menu offers, so the
            // call leaves by `no_match` with a reason an operator can read instead of waiting out the
            // block's whole deadline for a bot that has already answered.
            VoiceReport::Chose {
                option: option.chars().take(MAX_REPORTED_OPTION).collect(),
            }
        }
        Report::Chose { option } => VoiceReport::Chose { option },
        Report::Finished => VoiceReport::Finished,
        Report::Accept => VoiceReport::Accept,
        Report::Decline { reason } => VoiceReport::Decline {
            reason: reason.chars().take(MAX_REPORTED_REASON).collect(),
        },
        Report::Failed { reason } => VoiceReport::Failed {
            reason: if reason.trim().is_empty() {
                "the bot reported that it could not serve the call".to_owned()
            } else {
                reason.chars().take(MAX_REPORTED_REASON).collect()
            },
        },
    };
    match state.voice_sessions.report(&token, &owner, report) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => {
            tracing::debug!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                %error,
                "a voice bot's report was not delivered"
            );
            nothing()
        }
    }
}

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
}

/// A refused `connect`, with a reason short enough for a log line. Never names the deployment's networks or
/// the bot's configured domain beyond what the bot itself set.
fn connect_refused(reason: &'static str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        no_store(),
        Json(serde_json::json!({ "reason": reason })),
    )
        .into_response()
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
/// private network the operator named), and be a name **under the bot's own instance domain**: the bot may
/// steer a call among its own instances and nowhere else. A bot with no instance domain may name none.
/// Said twice, the second is accepted and tells the call nothing more.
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
        Some(address) => {
            let Ok(endpoint) = voice_bots::Endpoint::parse(address) else {
                return connect_refused("connect is not a ws:// or wss:// address");
            };
            if voice_bots::check_bot_endpoint(&endpoint, &state.voice_bot_private_networks).is_err()
            {
                return connect_refused(
                    "connect must be wss://, or ws:// to a private address this deployment allows",
                );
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
                Ok(None) => return nothing(),
                Err(error) => {
                    tracing::error!(
                        organisation = %owner.tenant,
                        bot = %owner.bot,
                        %error,
                        "a voice bot's instance domain could not be read"
                    );
                    return nothing();
                }
            };
            match domain {
                Some(domain) if domain.covers(endpoint.host()) => {
                    Some(endpoint.as_str().to_owned())
                }
                Some(_) => {
                    return connect_refused("connect is not under this bot's instance domain");
                }
                None => {
                    return connect_refused(
                        "this bot has no instance domain, so it may not name an instance",
                    );
                }
            }
        }
    };
    match state
        .voice_sessions
        .ready(&token, &owner, connect, said.record)
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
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

/// What a bot asks for when it wants the caller transferred.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferBody {
    /// One of the organisation's destinations, by the name the brief gave it.
    #[serde(default)]
    destination: Option<String>,
    /// A number, when the brief says any number may be named.
    #[serde(default)]
    number: Option<String>,
    mode: TransferMode,
    /// What the bot says the call is about, for the record.
    #[serde(default)]
    summary: String,
}

/// What a transfer request is answered with when it was placed: its verdict.
#[derive(Debug, Serialize)]
struct TransferVerdictBody {
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// What a transfer request is answered with when it was not allowed, or could not be read.
#[derive(Debug, Serialize)]
struct TransferRefusalBody {
    reason: &'static str,
    message: String,
}

fn transfer_refused(
    status: StatusCode,
    reason: &'static str,
    message: impl Into<String>,
) -> Response {
    (
        status,
        no_store(),
        Json(TransferRefusalBody {
            reason,
            message: message.into(),
        }),
    )
        .into_response()
}

fn transfer_settled(outcome: &'static str, reason: Option<String>) -> Response {
    (
        StatusCode::OK,
        no_store(),
        Json(TransferVerdictBody { outcome, reason }),
    )
        .into_response()
}

/// Transfer the caller where the bot asks, and answer once the transfer is settled.
///
/// **A long request, on purpose.** The bot is answered only with the final verdict — `completed`,
/// `declined`, `no_answer`, `busy`, `refused` or `failed` — so it is held open while the destination rings,
/// for at most [`TRANSFER_ANSWER_DEADLINE`]. Until the verdict the caller is still with the bot, and after
/// any verdict but `completed` it still is, so the bot can say what happened and carry on.
///
/// Authenticated as a report is: the session token names the call, that session's bot's own secret proves
/// who is asking, and anything that fails either is the same `404` a report gets. Once that has passed the
/// answers say what was wrong: `400` for a request this cannot read, `403 {reason}` for a transfer the
/// organisation does not allow — an unlisted name, a mode the destination does not offer, a number while
/// "any number" is off, a number the organisation's outbound flow will not place — with nothing placed and
/// the caller left with the bot.
///
/// `warm` holds the caller with the organisation's hold prompt while the same bot calls the destination on a
/// consult session of its own (`kind: consult`) and reports `accept` or `decline` there; the verdict comes
/// back here once the caller is joined (`completed`) or given back to the bot. A consult's own bot asking for a
/// transfer is refused `403 not_on_a_consult`.
pub async fn transfer(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) =
        answered_elsewhere(&state, &headers, &token, SessionRoute::Transfer, &body).await
    {
        return answer;
    }
    let Some(owner) = authorised(&state, &headers, &token).await.map(|a| a.owner) else {
        return nothing();
    };
    let asked = match serde_json::from_slice::<TransferBody>(&body) {
        Ok(asked) => asked,
        Err(error) => {
            return transfer_refused(
                StatusCode::BAD_REQUEST,
                "bad_request",
                format!("the transfer request could not be read: {error}"),
            );
        }
    };
    let to = match (asked.destination, asked.number) {
        (Some(destination), None) => TransferAsked::Destination(
            siphon_pbx_flow::ids::TransferDestinationName::new(destination.trim()),
        ),
        (None, Some(number)) if number.chars().count() <= MAX_TRANSFER_NUMBER => {
            TransferAsked::Number(number.trim().to_owned())
        }
        (None, Some(_)) => {
            return transfer_refused(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "that is longer than any number",
            );
        }
        _ => {
            return transfer_refused(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "name exactly one of destination and number",
            );
        }
    };
    let (reply, verdict) = TransferReply::new();
    let request = TransferRequest {
        to,
        mode: asked.mode,
        summary: asked.summary.chars().take(MAX_TRANSFER_SUMMARY).collect(),
        reply,
    };
    if let Err(error) = state
        .voice_sessions
        .report(&token, &owner, VoiceReport::Transfer(request))
    {
        // A consult's bot asks for a transfer. Its session is proven, so saying why is no disclosure; and a
        // consult is a question put to a destination, which places nothing.
        if error == siphon_pbx_core::voice_sessions::ReportError::NotForThisSession {
            return transfer_refused(
                StatusCode::FORBIDDEN,
                "not_on_a_consult",
                "a bot consulting a destination cannot transfer anyone; report accept or decline",
            );
        }
        tracing::debug!(
            organisation = %owner.tenant,
            bot = %owner.bot,
            %error,
            "a voice bot's transfer request was not delivered"
        );
        return nothing();
    }
    match tokio::time::timeout(TRANSFER_ANSWER_DEADLINE, verdict).await {
        Ok(Ok(TransferAnswer::Refused { code, message })) => {
            transfer_refused(StatusCode::FORBIDDEN, code, message)
        }
        Ok(Ok(TransferAnswer::Settled { verdict, reason })) => {
            transfer_settled(verdict.as_str(), reason)
        }
        // The call ended, or left the bot's block, before the transfer was settled: nothing was put
        // through that the bot is still owed news of.
        Ok(Err(_)) => transfer_settled(
            "failed",
            Some("the call ended or moved on before the transfer was settled".to_owned()),
        ),
        Err(_) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                "a voice bot's transfer had no verdict within its deadline; telling the bot it failed"
            );
            transfer_settled(
                "failed",
                Some("the transfer had no verdict in time".to_owned()),
            )
        }
    }
}

/// The longest a request for a new call is held open waiting to be answered. The call it is asked on answers
/// from its own mailbox, which is checked and placed at once and never waits on anything the far end does, so
/// this is only ever reached by a call that has stopped answering for itself.
pub const ORIGINATE_ANSWER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);

/// A new call, as a bot asks for it: where to, and what the bot on it is for.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginateBody {
    /// One of the organisation's destinations, by the name the brief gave it.
    #[serde(default)]
    destination: Option<String>,
    /// A number, when the brief says any number may be named.
    #[serde(default)]
    number: Option<String>,
    /// What the bot on the new call is for, in the words a block's instructions would use.
    #[serde(default)]
    instructions: String,
}

fn originate_refused(
    status: StatusCode,
    reason: &'static str,
    message: impl Into<String>,
    retry_after_secs: Option<u64>,
) -> Response {
    let mut body = serde_json::json!({ "refused": reason, "message": message.into() });
    if let (Some(seconds), Some(fields)) = (retry_after_secs, body.as_object_mut()) {
        // In the body as well as the header, so the node a request was handed on from can put the header
        // back.
        fields.insert("retry_after_secs".to_owned(), seconds.into());
    }
    let mut response = (status, no_store(), Json(body)).into_response();
    if let Some(seconds) = retry_after_secs {
        response
            .headers_mut()
            .insert(axum::http::header::RETRY_AFTER, HeaderValue::from(seconds));
    }
    response
}

/// Place a new call because the bot on this one asks for it: a callback.
///
/// Authenticated exactly as a report and a transfer are: the session token names the call, that session's
/// bot's own secret proves who is asking, and a request that fails either, or whose session is no longer live,
/// is the same `404`. Once that has passed the answers say what was wrong, and **the call asked from is
/// untouched whichever it is**:
///
///   * `202 {"placed": "<call id>"}`: accepted and being placed, under the id its record will be written
///     under, as `POST /api/v1/calls` answers `202`. The new call has a voice session of its own, served by the
///     same bot, whose brief says what `instructions` said and lists the organisation's destinations.
///   * `403 {"refused": "<reason>"}`: the organisation does not allow it. Authorised by exactly the check a
///     transfer is (`bot_transfer::authorise` in the control crate) for the mode `cold`, so an unlisted
///     name, a name outside the block's subset, a destination that does not allow `cold` or is not a number,
///     a number while "any number" is off, and a number the outbound flow will not place are refused, as are
///     the emergency services. A consult's bot is refused `not_on_a_consult`.
///   * `429 {"refused": "at_capacity" | "rate_limited"}` with `Retry-After`: the organisation's limits on
///     calls the PBX places, the same five at once and twenty a minute that `POST /api/v1/calls` is held to.
///   * `422 {"refused": "invalid"}`: a body this cannot read, or one that names both or neither of
///     `destination` and `number`, a number longer than any number, or instructions over the longest a block
///     may give.
///   * `503 {"refused": ...}`: this PBX cannot place a call just now.
pub async fn originate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) =
        answered_elsewhere(&state, &headers, &token, SessionRoute::Originate, &body).await
    {
        return answer;
    }
    let Some(owner) = authorised(&state, &headers, &token).await.map(|a| a.owner) else {
        return nothing();
    };
    let invalid = |message: String| {
        originate_refused(StatusCode::UNPROCESSABLE_ENTITY, "invalid", message, None)
    };
    let asked = match serde_json::from_slice::<OriginateBody>(&body) {
        Ok(asked) => asked,
        Err(error) => {
            return invalid(format!(
                "the request is {{\"destination\": \"<name>\" or \"number\": \"<number>\", \"instructions\": \"<words>\"}}: {error}"
            ));
        }
    };
    if asked.instructions.chars().count() > siphon_pbx_flow::validate::MAX_VOICE_INSTRUCTIONS {
        return invalid(format!(
            "instructions may have at most {} characters",
            siphon_pbx_flow::validate::MAX_VOICE_INSTRUCTIONS
        ));
    }
    let to = match (asked.destination, asked.number) {
        (Some(destination), None) => TransferAsked::Destination(
            siphon_pbx_flow::ids::TransferDestinationName::new(destination.trim()),
        ),
        (None, Some(number)) if number.chars().count() <= MAX_TRANSFER_NUMBER => {
            TransferAsked::Number(number.trim().to_owned())
        }
        (None, Some(_)) => return invalid("that is longer than any number".to_owned()),
        _ => return invalid("name exactly one of destination and number".to_owned()),
    };
    let (reply, answer) = OriginateReply::new();
    let request = OriginateRequest {
        to,
        instructions: asked.instructions,
        reply,
    };
    if let Err(error) = state
        .voice_sessions
        .report(&token, &owner, VoiceReport::Originate(request))
    {
        // A consult's bot is not the one on the caller's call: its session is proven, so saying why is no
        // disclosure, and a consult is a question put to a destination, which places nothing.
        if error == siphon_pbx_core::voice_sessions::ReportError::NotForThisSession {
            return originate_refused(
                StatusCode::FORBIDDEN,
                "not_on_a_consult",
                "a bot consulting a destination cannot ask for a call; report accept or decline",
                None,
            );
        }
        tracing::debug!(
            organisation = %owner.tenant,
            bot = %owner.bot,
            %error,
            "a voice bot's request for a call was not delivered"
        );
        return nothing();
    }
    match tokio::time::timeout(ORIGINATE_ANSWER_DEADLINE, answer).await {
        Ok(Ok(OriginateAnswer::Placed { call_id })) => (
            StatusCode::ACCEPTED,
            no_store(),
            Json(serde_json::json!({ "placed": call_id })),
        )
            .into_response(),
        Ok(Ok(OriginateAnswer::Refused {
            code,
            message,
            kind,
        })) => match kind {
            OriginateRefusal::NotAllowed => {
                originate_refused(StatusCode::FORBIDDEN, code, message, None)
            }
            OriginateRefusal::Limit { retry_after_secs } => originate_refused(
                StatusCode::TOO_MANY_REQUESTS,
                code,
                message,
                Some(retry_after_secs),
            ),
            OriginateRefusal::Unavailable => {
                originate_refused(StatusCode::SERVICE_UNAVAILABLE, code, message, None)
            }
        },
        // The call ended, or left the bot's block, before the request was read.
        Ok(Err(_)) => originate_refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "call_moved_on",
            "the call ended or moved on before the request was read",
            None,
        ),
        Err(_) => {
            tracing::error!(
                organisation = %owner.tenant,
                bot = %owner.bot,
                "a voice bot's request for a call had no answer within its deadline"
            );
            originate_refused(
                StatusCode::SERVICE_UNAVAILABLE,
                "not_answered",
                "the call did not answer the request in time",
                None,
            )
        }
    }
}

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
