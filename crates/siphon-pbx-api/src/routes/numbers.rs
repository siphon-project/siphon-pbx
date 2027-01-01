//! `/trunks/numbers`: the numbers the organisation owns, and which trunk each is assigned to; and a trunk's
//! own number to present. All of it is the Trunks section's, since what a number is for is decided there.
//!
//! The list is what a flow may claim ([`siphon_pbx_core::numbers`]), what an extension's outbound caller ID is
//! chosen from, and what a trunk presents one of.
//!
//! Below those, the operator's: an organisation's numbers and its default flow, from the console or with an
//! operator token. A number leads to a flow because that flow's inbound block claims it, so attaching one is a
//! new published version of the flow with the number added, made by [`flows::amend_inbound`] in one
//! transaction; these handlers only say which flow, which number and which answer.
//!
//! The rules a publish has are the ones that apply: who else may hold a number, what the validator accepts as
//! one, the flow's own checks. Nothing here checks a number a second time.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::default_outbound_flow::{self, DefaultOutboundFlow};
use siphon_pbx_core::flow_extras::FlowExtras;
use siphon_pbx_core::flows::{self, Amended, Amendment, Held};
use siphon_pbx_core::new_organisation_flow::{self, FLOW_NAME};
use siphon_pbx_core::numbers::{self, NumberEntry, OrganisationNumber};
use siphon_pbx_core::{FlowId, OrganisationNumberId, TenantId, TrunkId, directory, is_uuid};
use siphon_pbx_flow::ids::{OPERATOR_VOICE_BOT, VoiceBotId};
use siphon_pbx_flow::model::{BotPool, Listen, NumberRange};

use super::extensions::organisation;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

/// The organisation's numbers and blocks, in number order, assigned or not.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
) -> ApiResult<Json<Vec<OrganisationNumber>>> {
    let connection = state.database.get().await?;
    Ok(Json(
        numbers::list(&*connection, acting.organisation()).await?,
    ))
}

/// Add a number, or a block of consecutive numbers, optionally assigned to one of the organisation's trunks.
pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    ApiJson(body): ApiJson<NumberEntry>,
) -> ApiResult<(StatusCode, Json<OrganisationNumber>)> {
    let added = numbers::add(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(added)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignBody {
    /// The trunk to assign the entry to, or null to leave it with none.
    trunk: Option<TrunkId>,
}

/// Assign an entry to a trunk, or to none. A trunk that loses a number it presented stops presenting it.
pub async fn assign(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<AssignBody>,
) -> ApiResult<Json<OrganisationNumber>> {
    Ok(Json(
        numbers::assign(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &OrganisationNumberId::new(id),
            body.trunk.as_ref(),
        )
        .await?,
    ))
}

/// Remove an entry. Refused while a live flow claims a number in it or an extension presents one.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Trunks>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    numbers::remove(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &OrganisationNumberId::new(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentedNumberBody {
    /// One of the trunk's own numbers, or null to leave the number to the carrier.
    presented_number: Option<String>,
}

/// Say which of the trunk's own numbers a call out over it shows, or with null that the carrier picks.
pub async fn set_presented_number(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PresentedNumberBody>,
) -> ApiResult<impl IntoResponse> {
    let trunk = numbers::set_presented_number(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &TrunkId::new(id),
        body.presented_number.as_deref(),
    )
    .await?;
    Ok(Json(trunk))
}

/// The operator's [`set_presented_number`]: the same [`numbers::set_presented_number`], so a number the trunk
/// does not hold among its own is refused 422 here as there. From the console or with a `trunks:write` token.
pub async fn operator_set_presented_number(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, trunk_id)): Path<(String, String)>,
    ApiJson(body): ApiJson<PresentedNumberBody>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let trunk = numbers::set_presented_number(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &TrunkId::new(trunk_id),
        body.presented_number.as_deref(),
    )
    .await?;
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, trunk = %trunk.id, "a trunk's presented number was set by the operator");
    Ok((no_store(), Json(trunk)))
}

/// Move an entry of the organisation's own numbers to another of its trunks, relabel it, or both, in one
/// transaction ([`numbers::amend`]): the entry keeps its id and its flow, and the number is owned throughout,
/// which deleting it and adding it again is not. From the console or with a `numbers:write` token.
pub async fn operator_amend_owned(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, entry)): Path<(String, String)>,
    ApiJson(body): ApiJson<numbers::Amendment>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let amended = numbers::amend(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &OrganisationNumberId::new(entry),
        &body,
    )
    .await?;
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, entry = %amended.id, "an owned number was amended by the operator");
    Ok((no_store(), Json(amended)))
}

// ---- The operator's: numbers led to flows, and the default flow ----

/// The header every answer here carries: which flow answers which number is the organisation's routing, not
/// something for a cache to keep.
fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// Every number, block of numbers and catch-all an organisation's live flows claim, each with the flow it
/// leads to, read from what calls are matched against. From the console or with a `numbers:read` token.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    Ok((
        no_store(),
        Json(flows::claimed(&state.database, &tenant).await?),
    ))
}

/// Which of the organisation's flows a number goes to: one named by its id, or the default flow by its name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// The flow's id, from the flow's own list.
    flow_id: Option<String>,
    /// `"default"`: the organisation's flow named after the one a new organisation starts with.
    flow: Option<String>,
}

/// The one flow the body names, which has to be exactly one way of naming it.
async fn target(state: &AppState, tenant: &TenantId, body: Target) -> ApiResult<FlowId> {
    match (body.flow_id, body.flow) {
        (Some(id), None) => {
            if is_uuid(&id) {
                Ok(FlowId::new(id))
            } else {
                Err(ApiError::invalid("flow_id is not a flow's id"))
            }
        }
        (None, Some(flow)) if flow == "default" => {
            let connection = state.database.get().await?;
            flows::id_by_name(&*connection, tenant, FLOW_NAME)
                .await?
                .ok_or_else(|| {
                    ApiError::new(
                        StatusCode::NOT_FOUND,
                        "not_found",
                        format!(
                            "this organisation has no default flow, a flow named \u{201c}{FLOW_NAME}\u{201d}; apply it with POST /default-flow, or name a flow by flow_id"
                        ),
                    )
                })
        }
        (None, Some(_)) => Err(ApiError::invalid(
            "flow takes only \"default\"; name any other flow by flow_id",
        )),
        (Some(_), Some(_)) => Err(ApiError::invalid(
            "name the flow by flow_id or by flow, not both",
        )),
        (None, None) => Err(ApiError::invalid(
            "name the flow: flow_id, or flow set to \"default\"",
        )),
    }
}

/// What an attach answers: the claim, the flow it leads to and the version of that flow now live.
#[derive(Serialize)]
struct Attached {
    #[serde(skip_serializing_if = "Option::is_none")]
    number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    flow_id: FlowId,
    flow_name: String,
    live_version: i32,
}

/// Make the change to the flow, and answer it as the contract says: 201 with the new version when the change
/// was written, 200 when the live version already said it.
async fn attach(
    state: &AppState,
    operator: &siphon_pbx_core::operators::SessionOperator,
    tenant: &TenantId,
    flow: &FlowId,
    amendment: Amendment,
    answer: impl FnOnce(FlowId, String, i32) -> Attached,
) -> ApiResult<Response> {
    let seen = directory::load(&state.database, tenant, jiff::Timestamp::now()).await?;
    let amended = flows::amend_inbound(
        &state.database,
        Actor::Operator(operator),
        tenant,
        flow,
        &amendment,
        &seen,
    )
    .await?;
    let (status, version) = match amended {
        Amended::Published { version } => {
            state.metrics.flow_published();
            tracing::info!(organisation = %tenant, operator = %operator.operator_id, %flow, version, ?amendment, "a flow's inbound claim was added by the operator");
            (StatusCode::CREATED, version)
        }
        Amended::Unchanged { version } => (StatusCode::OK, version),
    };
    let name = flows::get(&state.database, tenant, flow)
        .await?
        .summary
        .name;
    Ok((
        status,
        no_store(),
        Json(answer(flow.clone(), name, version)),
    )
        .into_response())
}

/// Lead a number to a flow of the organisation: a new published version of it that names the number, 201; or
/// 200, writing nothing, when the flow's live version already names it. From the console or with a
/// `numbers:write` token.
///
/// 409 `draft_pending` when the flow has unpublished changes, 409 when another flow already holds the number
/// (this organisation's, or another's: the publish's own words for each), 422 when the validator does not
/// accept it as a number or the flow has not exactly one inbound block.
pub async fn operator_put_number(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
    ApiJson(body): ApiJson<Target>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let flow = target(&state, &tenant, body).await?;
    let named = number.clone();
    attach(
        &state,
        &operator,
        &tenant,
        &flow,
        Amendment::AddNumber(number),
        move |flow_id, flow_name, live_version| Attached {
            number: Some(named),
            from: None,
            to: None,
            flow_id,
            flow_name,
            live_version,
        },
    )
    .await
}

/// A block written as `FROM-TO`, which is what the path carries: both ends as a dialled number, digits with an
/// optional leading `+`, so neither contains a `-`. Whether they are a block at all is the validator's to say.
fn block(text: &str) -> ApiResult<NumberRange> {
    match text.split_once('-') {
        Some((from, to)) if !from.is_empty() && !to.is_empty() => Ok(NumberRange {
            from: from.to_owned(),
            to: to.to_owned(),
        }),
        _ => Err(ApiError::invalid(
            "a block of numbers is written FROM-TO, for example +15550140-+15550149",
        )),
    }
}

/// Lead a block of consecutive numbers to a flow, as [`operator_put_number`] does a number.
pub async fn operator_put_range(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, range)): Path<(String, String)>,
    ApiJson(body): ApiJson<Target>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let claimed = block(&range)?;
    let flow = target(&state, &tenant, body).await?;
    let (from, to) = (claimed.from.clone(), claimed.to.clone());
    attach(
        &state,
        &operator,
        &tenant,
        &flow,
        Amendment::AddRange(claimed),
        move |flow_id, flow_name, live_version| Attached {
            number: None,
            from: Some(from),
            to: Some(to),
            flow_id,
            flow_name,
            live_version,
        },
    )
    .await
}

/// 404 for a claim the organisation's flows do not hold.
fn not_attached(what: &str) -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "not_found",
        format!("{what} is not attached to any live flow of this organisation"),
    )
}

/// Take a claim away from whichever flow of the organisation holds it, as a new published version of that
/// flow, 204. 404 when none does, which includes the answer to a second delete of the same claim; 409
/// `draft_pending` when the flow holding it has unpublished changes. From the console or with a
/// `numbers:write` token.
async fn detach(
    state: &AppState,
    operator: &siphon_pbx_core::operators::SessionOperator,
    tenant: &TenantId,
    held: Held,
    what: String,
) -> ApiResult<impl IntoResponse + use<>> {
    let Some(flow) = flows::holder_of(&state.database, tenant, &held).await? else {
        return Err(not_attached(&what));
    };
    let amendment = match held {
        Held::Number(number) => Amendment::RemoveNumber(number),
        Held::Range(range) => Amendment::RemoveRange(range),
    };
    let seen = directory::load(&state.database, tenant, jiff::Timestamp::now()).await?;
    match flows::amend_inbound(
        &state.database,
        Actor::Operator(operator),
        tenant,
        &flow,
        &amendment,
        &seen,
    )
    .await?
    {
        Amended::Published { version } => {
            state.metrics.flow_published();
            tracing::info!(organisation = %tenant, operator = %operator.operator_id, %flow, version, ?amendment, "a flow's inbound claim was removed by the operator");
            Ok((StatusCode::NO_CONTENT, no_store()))
        }
        // Another request took it away between the lookup and the change.
        Amended::Unchanged { .. } => Err(not_attached(&what)),
    }
}

/// Take a number away from the flow that names it.
pub async fn operator_delete_number(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let what = format!("the number {number}");
    detach(&state, &operator, &tenant, Held::Number(number), what).await
}

/// Take a block of numbers away from the flow that claims it.
pub async fn operator_delete_range(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, range)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let claimed = block(&range)?;
    let what = format!("the block {range}");
    detach(&state, &operator, &tenant, Held::Range(claimed), what).await
}

/// What applying the default flow answers: the flow made.
#[derive(Serialize)]
struct DefaultFlow {
    flow_id: FlowId,
    flow_name: &'static str,
}

/// What the default-flow routes take as `voice_bot`: only the reserved `operator`, the bot the deployment
/// provides, or `null` for none named (the organisation's own bot while it has one).
fn bot_named(value: Option<&str>) -> ApiResult<Option<VoiceBotId>> {
    match value {
        None => Ok(None),
        Some(OPERATOR_VOICE_BOT) => Ok(Some(VoiceBotId::from(OPERATOR_VOICE_BOT))),
        Some(_) => Err(ApiError::invalid(format!(
            "voice_bot takes only \"{OPERATOR_VOICE_BOT}\" (the bot the deployment provides) or null (the organisation's own bot)"
        ))),
    }
}

/// What applying the default flow may be given. The body itself is optional: none at all, `{}` and
/// `{"voice_bot": null}` are the same request.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ApplyDefaultFlow {
    /// `"operator"`: the flow's voice block names the deployment's bot, so adding a bot of the organisation's
    /// own later does not move this flow's calls to it. Absent or `null`: the block names none.
    #[serde(default)]
    voice_bot: Option<String>,
    /// Several bots that share the flow's voice blocks in place of one named bot ([`BotPool`], as the editor
    /// stores it). Not together with `voice_bot`. The flow is then the operator's own and no longer the default
    /// that bringing organisations up to date would write over.
    #[serde(default)]
    pool: Option<BotPool>,
    /// A listener for the call's audio, put at the start of the flow ([`Listen`], as the editor stores it).
    /// **Setting it is the organisation's consent to the call's audio leaving the machine** for its listener.
    #[serde(default)]
    listen: Option<Listen>,
}

/// Give an organisation the flow that hands every call to the deployment's voice bot, published and live: 201
/// with its id. From the console or with a `flows:write` token. The body is optional ([`ApplyDefaultFlow`]).
///
/// 409 `flow_exists`, with the id, when the organisation has a flow of that name, so a retry recognises
/// the flow it made; 409 `no_deployment_voice_bot` when the deployment has no bot; 409 when another flow holds
/// every other number of the organisation; 409 `no_voice_block` when a default-flow template has no Voice bot
/// block to name the bot in (or a pool); 422 for a `voice_bot` that is not `operator` or `null`, and 422 naming `pool`
/// or `listen` for one the flow validator refuses. It needs a bot, and not
/// the setting that gives new organisations the flow: this is the operator asking for it.
pub async fn operator_apply_default_flow(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<impl IntoResponse> {
    let request = if body.is_empty() {
        ApplyDefaultFlow::default()
    } else {
        serde_json::from_slice(&body).map_err(|error| {
            ApiError::invalid(format!(
                "the body is optional, and is {{\"voice_bot\": \"operator\"}} or {{\"voice_bot\": null}}, with an optional pool and listen: {error}"
            ))
        })?
    };
    let bot = bot_named(request.voice_bot.as_deref())?;
    let extras = FlowExtras {
        pool: request.pool,
        listen: request.listen,
    };
    let tenant = organisation(&state, &id).await?;
    let flow = new_organisation_flow::apply_to_existing_with(
        &state.database,
        &operator,
        &tenant,
        bot.as_ref(),
        &extras,
    )
    .await?;
    state.metrics.flow_published();
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, %flow, voice_bot = ?bot, "the default flow was applied by the operator");
    Ok((
        StatusCode::CREATED,
        no_store(),
        Json(DefaultFlow {
            flow_id: flow,
            flow_name: FLOW_NAME,
        }),
    ))
}

/// What amending the default flow takes. `voice_bot` has to be there, so that `{}` is not mistaken for a
/// request to clear it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmendDefaultFlow {
    /// `"operator"`, or `null` to go back to the organisation's own bot.
    #[serde(deserialize_with = "present")]
    voice_bot: Option<String>,
    /// Several bots that share the flow's voice blocks, in place of the one bot: then `voice_bot` must be `null`.
    #[serde(default)]
    pool: Option<BotPool>,
    /// Refused: amending changes the bot choice of a flow that exists, and puts no new block in it. Present
    /// so that the refusal names the field.
    #[serde(default)]
    listen: Option<serde_json::Value>,
}

/// A field that may be `null` but may not be left out.
fn present<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

/// What amending the default flow answers.
#[derive(Serialize)]
struct DefaultFlowAmended {
    flow_id: FlowId,
    flow_name: String,
    live_version: i32,
    voice_bot: Option<String>,
}

/// Change which bot the organisation's default flow hands calls to, and nothing else in it: a new published
/// version of the live one made by [`flows::amend_inbound`], 201; or 200, writing nothing, when the live version
/// already says it. From the console or with a `flows:write` token.
///
/// 404 `not_found` when the organisation has no default flow; 409 `no_voice_block` when the flow has no Voice
/// bot block (an administrator removed it); 409 `draft_pending` when the flow has unpublished changes; 409
/// `no_deployment_voice_bot` when `operator` is asked for and the deployment has none; 422 for a `voice_bot` that
/// is not `operator` or `null`, or one that is left out.
pub async fn operator_amend_default_flow(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<AmendDefaultFlow>,
) -> ApiResult<impl IntoResponse> {
    let bot = bot_named(body.voice_bot.as_deref())?;
    if body.listen.is_some_and(|listen| !listen.is_null()) {
        return Err(ApiError::invalid(
            "listen: amending a default flow changes its bot choice and adds no block; send listen with POST /default-flow or /default-flow/replace",
        ));
    }
    if body.pool.is_some() && bot.is_some() {
        return Err(ApiError::invalid(
            "pool: a flow names one bot or a pool of bots: send voice_bot null with a pool",
        ));
    }
    let tenant = organisation(&state, &id).await?;
    let flow = {
        let connection = state.database.get().await?;
        flows::id_by_name(&*connection, &tenant, FLOW_NAME).await?
    }
    .ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            format!(
                "this organisation has no default flow, a flow named \u{201c}{FLOW_NAME}\u{201d}; apply it with POST /default-flow"
            ),
        )
    })?;
    let seen = directory::load(&state.database, &tenant, jiff::Timestamp::now()).await?;
    let amended = flows::amend_inbound(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &flow,
        &match &body.pool {
            Some(pool) => Amendment::SetVoicePool(pool.clone()),
            None => Amendment::SetVoiceBot(bot.clone()),
        },
        &seen,
    )
    .await?;
    let (status, version) = match amended {
        Amended::Published { version } => {
            state.metrics.flow_published();
            tracing::info!(organisation = %tenant, operator = %operator.operator_id, %flow, version, voice_bot = ?bot, "the default flow's bot was changed by the operator");
            (StatusCode::CREATED, version)
        }
        Amended::Unchanged { version } => (StatusCode::OK, version),
    };
    Ok((
        status,
        no_store(),
        Json(DefaultFlowAmended {
            flow_id: flow,
            flow_name: FLOW_NAME.to_owned(),
            live_version: version,
            voice_bot: body.voice_bot,
        }),
    ))
}

/// What applying the default outbound flow answers: the flow made.
#[derive(Serialize)]
struct DefaultOutboundFlowMade {
    flow_id: FlowId,
    flow_name: &'static str,
}

/// Give an organisation the outbound flow that dials every number out over every trunk of its that carries
/// calls out, published and made its default outbound flow: 201 with its id. From the console or with a
/// `flows:write` token. The body chooses the number form and caller id, `{}` for E.164 and the trunk's own.
///
/// 409 `flow_exists`, with the id, when the organisation already has a default outbound flow (which it keeps)
/// or a flow of that name, so a retry recognises the flow it made.
pub async fn operator_apply_default_outbound_flow(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<DefaultOutboundFlow>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let flow = default_outbound_flow::apply(&state.database, &operator, &tenant, &body).await?;
    state.metrics.flow_published();
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, %flow, "the default outbound flow was applied by the operator");
    Ok((
        StatusCode::CREATED,
        no_store(),
        Json(DefaultOutboundFlowMade {
            flow_id: flow,
            flow_name: default_outbound_flow::FLOW_NAME,
        }),
    ))
}

/// What replacing an organisation's default flow asks for.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaceDefaultFlow {
    /// Must be `true`: the replacement discards the flow's unpublished draft edits, so it is never done by a
    /// request that did not say so.
    pub confirm: bool,
    /// Several bots that share the template's voice blocks in place of the one bot they name ([`BotPool`]).
    #[serde(default)]
    pub pool: Option<BotPool>,
    /// A listener for the call's audio, put at the start of the flow ([`Listen`]). **Setting it is the
    /// organisation's consent to the call's audio leaving the machine** for its listener.
    #[serde(default)]
    pub listen: Option<Listen>,
}

/// Replace the flow that answers the organisation's catch-all with the default-flow template, as a new
/// published version (so the previous one can be made live again): 200 with the flow, the version replaced and
/// the version now live, or 201 when the organisation had no such flow and one was made. From the console or
/// with a `flows:write` token.
///
/// 422 without `confirm: true`; 409 when no template is set (`conflict`) or the deployment has no bot
/// (`no_deployment_voice_bot`).
pub async fn operator_replace_default_flow(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ReplaceDefaultFlow>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    if !body.confirm {
        return Err(ApiError::invalid(
            "replacing the default flow discards the flow's unpublished draft edits: send confirm: true to go ahead",
        ));
    }
    let extras = FlowExtras {
        pool: body.pool,
        listen: body.listen,
    };
    let replaced = new_organisation_flow::replace_with_template_with(
        &state.database,
        &operator,
        &tenant,
        &extras,
    )
    .await?;
    state.metrics.flow_published();
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, flow = %replaced.flow, created = replaced.created, "the default flow was replaced with the template by the operator");
    let status = if replaced.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, no_store(), Json(replaced)))
}

/// The numbers the organisation owns, which is the list its administrator keeps under Trunks and the one a
/// flow's claims are held to. From the console or with a `numbers:read` token.
pub async fn operator_list_owned(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let connection = state.database.get().await?;
    Ok((
        no_store(),
        Json(numbers::list(&*connection, &tenant).await?),
    ))
}

/// Make the organisation the owner of a number, or of a block of consecutive numbers, which is what lets one
/// of its flows claim it ([`operator_put_number`]). The same [`numbers::add`] the administrator's
/// `POST /trunks/numbers` calls, so a number held anywhere on the system is a 409 and one that is not a number
/// is a 422 here as there. From the console or with a `numbers:write` token.
pub async fn operator_add_owned(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<NumberEntry>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let added = numbers::add(&state.database, Actor::Operator(&operator), &tenant, &body).await?;
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, entry = %added.id, "a number was added to the organisation's own by the operator");
    Ok((StatusCode::CREATED, no_store(), Json(added)))
}

/// Take an entry out of the organisation's own numbers, 204. Refused with 409, as the administrator's is,
/// while a live flow claims a number in it or an extension presents one. From the console or with a
/// `numbers:write` token.
pub async fn operator_remove_owned(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, entry)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    numbers::remove(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &OrganisationNumberId::new(entry),
    )
    .await?;
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, "a number was removed from the organisation's own by the operator");
    Ok((StatusCode::NO_CONTENT, no_store()))
}
