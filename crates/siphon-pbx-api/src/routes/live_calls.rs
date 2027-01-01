//! An organisation's own view of the calls that are up right now, and ending one.
//!
//! The list is read from the call actors themselves ([`siphon_pbx_core::live_call_registry`]), which know
//! the organisation, the flow and its version, the block the call is in and who it is ringing or connected
//! to. That is not siphon-sip's call list, which the System view reads and which knows nothing of an
//! organisation.
//!
//! **Every node's calls, and the hang-up reaches the owning node.** Calls of one organisation may be on
//! several nodes sharing a database. This node lists its own registry and asks every other live member over
//! the cluster network ([`crate::cluster_calls`]); an end request is sent to the node the call is on and
//! answered only once that node's actor has carried the hang-up out. A node that cannot be reached is named
//! in the answer rather than silently missing from it.
//!
//! **Translation is switched on and off the same way**: `POST` and `DELETE` on a call's `translation`, a session
//! as for the hang-up or an API token with `calls:translate` for a program (a request presenting `Authorization`
//! is decided by the token alone, as the recordings routes are). The answer is the engine's: `204` only once the
//! split was accepted or taken down, `409` when the call is not in a state for it or the engine refused, `422`
//! when the organisation has no translator or a party has no spoken language on record.
//!
//! **The list is a program's too**, with an API token carrying `calls:live`: every call of the organisation, as an
//! administrator sees them. The scope reads and nothing else; ending a call takes a session.
//!
//! **A member sees and may end only the calls on their own extensions** — the ones they placed, or whose
//! phone is ringing or connected — unless a permission group grants them the `calls` section, as for the call
//! log. A call that is not theirs is answered "not found", exactly as one that does not exist, so the answer
//! does not say that a call is up.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::StatusCode;
use axum::http::header;
use axum::http::request::Parts;
use serde::Serialize;
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::api_tokens::{Scope, TokenGrant};
use siphon_pbx_core::live_call_registry::{
    EndError, LiveCall, TranslationError, TranslationLanguages, TranslationRefusal,
    TranslationState,
};
use siphon_pbx_core::{TenantId, audit, extensions, translators};

use crate::AppState;
use crate::cluster_calls;
use crate::error::{ApiError, ApiResult};
use crate::routes::placed_calls;
use crate::section;
use crate::session::{Acting, MembersToo};
use crate::site::TenantSite;

/// A call that is up, as the API says it: the registry's snapshot without the organisation, which every
/// reader of it already is.
#[derive(Debug, Serialize)]
pub struct LiveCallView {
    pub id: String,
    /// The node carrying the call.
    pub node: String,
    pub caller_number: String,
    pub caller_name: String,
    pub dialled_number: String,
    pub caller_extension: Option<String>,
    pub direction: String,
    pub flow_id: Option<String>,
    pub flow_name: String,
    pub flow_version: i32,
    pub block: Option<String>,
    pub ringing: Vec<String>,
    pub connected_to: Option<String>,
    pub started_at: jiff::Timestamp,
    pub answered_at: Option<jiff::Timestamp>,
    /// `off`, `on`, or `ending` while the media engine has not yet said a switched-off split is over.
    pub translation: TranslationState,
    /// The voice bot holding the call's audio now, by its id: which bot of a pool took the call. `null` while
    /// no bot has it.
    pub bot: Option<String>,
}

impl From<LiveCall> for LiveCallView {
    fn from(call: LiveCall) -> Self {
        // Every field named, no `..`: a field added to the snapshot has to be answered here, either shown or
        // left out on purpose, as the organisation is.
        let LiveCall {
            id,
            tenant: _,
            node,
            caller_number,
            caller_name,
            dialled_number,
            caller_extension,
            direction,
            flow_id,
            flow_name,
            flow_version,
            block,
            ringing,
            connected_to,
            started_at,
            answered_at,
            translation,
            bot,
            // The call's history has its own read (`GET /calls/history`), which this list does not repeat.
            call_id: _,
            steps: _,
        } = call;
        Self {
            id,
            node,
            caller_number,
            caller_name,
            dialled_number,
            caller_extension,
            direction,
            flow_id,
            flow_name,
            flow_version,
            block,
            ringing,
            connected_to,
            started_at,
            answered_at,
            translation,
            bot,
        }
    }
}

/// The calls that are up, and the nodes that could not be asked.
#[derive(Debug, Serialize)]
pub struct LiveCalls {
    /// Oldest first.
    pub calls: Vec<LiveCallView>,
    /// Nodes that are members but did not answer, so their calls may be missing from `calls`. Empty on a
    /// single node.
    pub unreachable_nodes: Vec<String>,
    /// Whether the organisation has a translator to switch a call to, its own or the deployment's.
    pub translator_available: bool,
}

/// The calls of the organisation that `viewer` may see.
async fn visible(state: &AppState, viewer: &Viewer) -> ApiResult<LiveCalls> {
    let gathered = cluster_calls::gather(state, viewer.tenant()).await;
    let calls = match viewer {
        Viewer::Everything(_) => gathered.calls,
        Viewer::Own { .. } => {
            let held: Vec<String> = extensions::list_visible(&state.database, viewer)
                .await?
                .into_iter()
                .map(|extension| extension.number.as_str().to_owned())
                .collect();
            gathered
                .calls
                .into_iter()
                .filter(|call| call.involves(&held))
                .collect()
        }
    };
    Ok(LiveCalls {
        calls: calls.into_iter().map(LiveCallView::from).collect(),
        unreachable_nodes: gathered.unreachable,
        translator_available: false,
    })
}

/// Whoever may read the calls that are up: a session as [`Acting`] (members too, their own calls only), or one of
/// the organisation's API tokens with `calls:live`, which reads every call of the organisation. A request
/// presenting `Authorization` is decided by the token alone.
pub struct Watching(Viewer);

impl FromRequestParts<AppState> for Watching {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if parts.headers.contains_key(header::AUTHORIZATION) {
            let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
            placed_calls::token_with(
                state,
                &tenant,
                &parts.headers,
                Scope::CallsLive,
                "read the calls that are up",
            )
            .await?;
            return Ok(Self(Viewer::Everything(tenant)));
        }
        let MembersToo(acting) =
            MembersToo::<Acting<section::Calls>>::from_request_parts(parts, state).await?;
        Ok(Self(acting.viewer()))
    }
}

/// The organisation's calls that are up now: who called, what was dialled, the flow and its version, the
/// block the call is in, who it is ringing or connected to, its direction and when it started.
pub async fn list(
    State(state): State<AppState>,
    Watching(viewer): Watching,
) -> ApiResult<Json<LiveCalls>> {
    let mut calls = visible(&state, &viewer).await?;
    calls.translator_available = translators::reach(&state.database, viewer.tenant())
        .await?
        .is_some();
    Ok(Json(calls))
}

/// The call `id` among those `viewer` may see, or why it is not there: `404` for one that is not up or not
/// theirs, `502` when it may be on a node that did not answer.
async fn find(state: &AppState, viewer: &Viewer, id: &str) -> ApiResult<LiveCallView> {
    let seen = visible(state, viewer).await?;
    let unreachable = seen.unreachable_nodes;
    let Some(call) = seen.calls.into_iter().find(|call| call.id == id) else {
        // Not up, not theirs, or on a node that cannot be asked: the first two say nothing, the last is
        // said by what the list names.
        if !unreachable.is_empty() {
            return Err(ApiError::new(
                StatusCode::BAD_GATEWAY,
                "node_unreachable",
                format!(
                    "the call may be on a node that did not answer: {}",
                    unreachable.join(", ")
                ),
            ));
        }
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such call is up",
        ));
    };
    Ok(call)
}

/// End a call that is up: every leg is told with a BYE (or, for a call not yet answered, a final response)
/// carrying a reason, the call's record says who ended it, and the audit log records it.
///
/// Answered `204` once the call's own actor has carried the hang-up out, `404` for a call that is not up or
/// not the caller's to end, `410` for one that was over before the actor could end it, `502` when
/// siphon-sip refused or the owning node could not be reached.
pub async fn hang_up(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Calls>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let viewer = acting.viewer();
    let tenant = viewer.tenant().clone();
    let call = find(&state, &viewer, &id).await?;
    let by = acting.audit_actor().name().to_owned();
    let ended = if call.node == state.node.as_str() {
        state.live_call_registry.end(&tenant, &id, &by).await
    } else {
        cluster_calls::end_on(&state, &call.node, &tenant, &id, &by).await
    };
    match ended {
        Ok(()) => {
            // The call is over by now, so a failure to write the entry is logged rather than failing a
            // request that has done what it was asked.
            if let Err(error) =
                audit::record_call_ended(&state.database, &tenant, acting.audit_actor(), &id).await
            {
                tracing::error!(call = %id, %error, "a call was ended from the console and the audit log could not record it");
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Err(EndError::NotFound) => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such call is up",
        )),
        Err(EndError::Gone) => Err(ApiError::new(
            StatusCode::GONE,
            "call_over",
            "the call was over before it could be ended",
        )),
        Err(error @ (EndError::Failed(_) | EndError::TimedOut)) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "hang_up_failed",
            error.to_string(),
        )),
    }
}

/// Whoever may switch a call's translation: a session as [`Acting`] (members too, on their own calls, as for
/// the hang-up), or one of the organisation's API tokens with `calls:translate`, which reaches every call of
/// the organisation. A request presenting `Authorization` is decided by the token alone, never by a cookie
/// beside it, and one carrying an `Origin` is refused, so a page in a browser cannot use a token it holds.
pub enum Translating {
    Session(Acting<section::Calls>),
    Token { tenant: TenantId, grant: TokenGrant },
}

impl FromRequestParts<AppState> for Translating {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if parts.headers.contains_key(header::AUTHORIZATION) {
            let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
            let grant = placed_calls::token_with(
                state,
                &tenant,
                &parts.headers,
                Scope::CallsTranslate,
                "switch a call's translation",
            )
            .await?;
            return Ok(Self::Token { tenant, grant });
        }
        let MembersToo(acting) =
            MembersToo::<Acting<section::Calls>>::from_request_parts(parts, state).await?;
        Ok(Self::Session(acting))
    }
}

impl Translating {
    fn viewer(&self) -> Viewer {
        match self {
            Self::Session(acting) => acting.viewer(),
            Self::Token { tenant, .. } => Viewer::Everything(tenant.clone()),
        }
    }

    /// Who asked, as the call's actor logs it.
    fn by(&self) -> String {
        match self {
            Self::Session(acting) => acting.audit_actor().name().to_owned(),
            Self::Token { grant, .. } => format!("API token {}", grant.name),
        }
    }

    async fn record(
        &self,
        state: &AppState,
        action: &str,
        call: &str,
    ) -> siphon_pbx_core::Result<()> {
        match self {
            Self::Session(acting) => {
                audit::record_action(
                    &state.database,
                    acting.organisation(),
                    acting.audit_actor(),
                    action,
                    call,
                )
                .await
            }
            Self::Token { tenant, grant } => {
                audit::record_token_action(&state.database, tenant, grant, action, call).await
            }
        }
    }
}

/// The status a refusal is answered with: `409` for a call that is not in a state for it (or whose engine
/// said no), `422` for what the organisation has to set up first, `502` for what this side could not do.
pub(crate) fn refusal_status(refusal: &TranslationRefusal) -> StatusCode {
    match refusal {
        TranslationRefusal::NotConnected
        | TranslationRefusal::AlreadyOn
        | TranslationRefusal::AlreadyOff
        | TranslationRefusal::LimitReached(_)
        | TranslationRefusal::Engine { .. } => StatusCode::CONFLICT,
        TranslationRefusal::NoTranslator | TranslationRefusal::LanguageUnknown { .. } => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        TranslationRefusal::Failed { .. } => StatusCode::BAD_GATEWAY,
    }
}

fn refusal_code(refusal: &TranslationRefusal) -> &'static str {
    match refusal {
        TranslationRefusal::NotConnected => "not_connected",
        TranslationRefusal::AlreadyOn => "already_translating",
        TranslationRefusal::AlreadyOff => "not_translating",
        TranslationRefusal::LimitReached(_) => "translation_limit_reached",
        TranslationRefusal::Engine { .. } => "engine_refused",
        TranslationRefusal::NoTranslator => "no_translator",
        TranslationRefusal::LanguageUnknown { .. } => "language_unknown",
        TranslationRefusal::Failed { .. } => "translation_failed",
    }
}

/// Switch a live call's translation on (`on`) or off, on the node that carries it, and say how it went.
async fn switch(
    state: &AppState,
    translating: &Translating,
    id: &str,
    on: bool,
    languages: TranslationLanguages,
) -> ApiResult<StatusCode> {
    let viewer = translating.viewer();
    let tenant = viewer.tenant().clone();
    let call = find(state, &viewer, id).await?;
    let by = translating.by();
    let answered = if call.node == state.node.as_str() {
        state
            .live_call_registry
            .translate(&tenant, id, on, languages, &by)
            .await
    } else {
        cluster_calls::translate_on(state, &call.node, &tenant, id, on, languages, &by).await
    };
    match answered {
        Ok(()) => {
            // The engine has already done it, so a failure to write the entry is logged rather than failing
            // a request that has done what it was asked.
            let action = if on {
                "call.translation_on"
            } else {
                "call.translation_off"
            };
            if let Err(error) = translating.record(state, action, id).await {
                tracing::error!(call = %id, %error, "a call's translation was switched and the audit log could not record it");
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Err(TranslationError::NotFound) => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such call is up",
        )),
        Err(TranslationError::Gone) => Err(ApiError::new(
            StatusCode::GONE,
            "call_over",
            "the call was over before its translation could be switched",
        )),
        Err(TranslationError::Refused(refusal)) => Err(ApiError::new(
            refusal_status(&refusal),
            refusal_code(&refusal),
            refusal.to_string(),
        )),
        Err(TranslationError::TimedOut) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "translation_failed",
            TranslationError::TimedOut.to_string(),
        )),
    }
}

/// Start translating a call that is up and connected to a second party: both parties are handed to the
/// organisation's translator, each speaking to and hearing only it, in the languages their users have set.
///
/// Answered `204` once the media engine accepted the split; `404` for a call that is not up or not the caller's,
/// `409` when the call is not connected two-party, is already translated, or the engine refused (its reason in
/// the message), `410` for a call over before its actor could answer, `422` when the organisation has no
/// translator or a party has no spoken language on record, `502` when this side could not do it.
pub async fn translate_on(
    State(state): State<AppState>,
    translating: Translating,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<StatusCode> {
    // No body at all is the console's request: what each party speaks is what the users holding their extensions
    // have said. A program names them (`caller_language`, `callee_language`, either or both) for a party that
    // has no such user, a carrier's call.
    let languages = if body.is_empty() {
        TranslationLanguages::default()
    } else {
        serde_json::from_slice(&body).map_err(|error| {
            ApiError::invalid(format!(
                "the body is {{\"caller_language\": ..., \"callee_language\": ...}}, each a language such as en or nl-NL and each optional: {error}"
            ))
        })?
    };
    switch(&state, &translating, &id, true, languages).await
}

/// Stop translating a call: the split is taken down and the two parties hear each other directly. `409` when the
/// call is not being translated; otherwise as [`translate_on`].
pub async fn translate_off(
    State(state): State<AppState>,
    translating: Translating,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    switch(
        &state,
        &translating,
        &id,
        false,
        TranslationLanguages::default(),
    )
    .await
}
