//! The organisation's transcriber, and the two routes the transcriber itself uses.
//!
//! Two very different audiences in one file, and the split is the point. [`get`], [`set`] and [`remove`]
//! are the console's: an administrator of the organisation, on one of its own hostnames, behind the
//! `X-Requested-With` gate. [`brief`] and [`transcript`] are the transcriber's: a service the organisation
//! runs, outside `/api/v1` and outside that gate, authenticated by the transcriber's own secret, naming
//! the call by a session token it was given in the address the media engine dialled. The same division
//! `routes::voice` makes for a bot, for the same reason.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::ai::providers::ProviderKind;
use siphon_pbx_core::ai::transcript::Transcript;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::transcribers::{
    self, HostedTranscription, Role, SessionBrief, Transcriber, TranscriberAuthentication,
    TranscriberKind, TranscriberSettings,
};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

/// The largest transcript accepted. A whole call's speech is bounded by
/// [`siphon_pbx_core::ai::transcript::MAX_TRANSCRIPT_CHARS`] at 200,000 characters, and the JSON around it
/// carries a speaker and two timestamps per segment; this is comfortably past the largest transcript that
/// can be stored and far under anything that would matter to hold in memory. Over it is not a transcript.
pub const MAX_TRANSCRIPT_BYTES: usize = 2 * 1024 * 1024;

pub(crate) fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// What a transcribed call sends to a transcriber of one kind, as the console offers it.
///
/// **The sentences come from Rust rather than the browser**, for the reason an AI provider's and a voice
/// bot's do: they describe what the code actually sends, and a copy in the browser is a copy that drifts.
/// Both kinds' sentences are served whether or not one is configured, because the console shows them
/// while an administrator is *choosing* a kind — the disclosure is what the choice is between.
#[derive(Debug, Serialize)]
pub struct KindDescription {
    kind: TranscriberKind,
    /// What a transcribed call sends to a transcriber of this kind.
    sends: &'static str,
    /// What asking for a summary sends as well.
    summary_sends: &'static str,
    /// Whether a transcriber of this kind can be configured here at all. False for `hosted` on a
    /// deployment without the voice runtime, and then the console offers it greyed rather than letting a
    /// save be refused.
    available: bool,
}

/// One job of a hosted transcriber, as the console offers it.
#[derive(Debug, Serialize)]
pub struct RoleDescription {
    role: Role,
    /// What a call sends to the provider serving this role.
    sends: &'static str,
    /// What it sends when the runtime loads the model itself, which is nothing beyond this machine.
    sends_when_local: &'static str,
    /// Whether the runtime can do this job with a model of its own at all.
    can_be_local: bool,
    /// Whether a hosted transcriber has to name something for this job. False for the language model: an
    /// organisation that wants no summaries names none and nothing is ever sent to one.
    required: bool,
    /// Which provider kinds the deployment's own runtime can do this job through.
    ///
    /// Served rather than hard-coded in the browser, so the console's picker offers exactly what a save
    /// would accept. Recognising is narrower than the capability: the runtime builds one shape of
    /// transcription request, and a core check refuses a model on any other kind — see
    /// `ProviderKind::serves_hosted_transcription`.
    provider_kinds: Vec<ProviderKind>,
}

/// The organisation's transcriber as the console reads it, with the disclosure beside it.
///
/// The sentences travel with the record rather than being fetched separately, so a console that shows the
/// address cannot show it without the sentence that says what crosses it.
#[derive(Debug, Serialize)]
pub struct Configured {
    /// Absent where the organisation has configured none, which is the ordinary state and means a
    /// Transcribe step takes its `failed` port.
    #[serde(skip_serializing_if = "Option::is_none")]
    transcriber: Option<Transcriber>,
    /// Whether this deployment can run transcription itself, which is the same runtime that runs a hosted
    /// voice bot and the same configuration.
    runs_transcription: bool,
    /// Each kind, and what a transcribed call sends to one of it.
    kinds: Vec<KindDescription>,
    /// Each job a hosted transcriber names something for, and what that job sends.
    roles: Vec<RoleDescription>,
}

/// Every kind and every role, with the disclosure each carries.
fn describe(runs_transcription: bool) -> (Vec<KindDescription>, Vec<RoleDescription>) {
    (
        [TranscriberKind::Endpoint, TranscriberKind::Hosted]
            .into_iter()
            .map(|kind| KindDescription {
                kind,
                sends: kind.sends(),
                summary_sends: kind.summary_sends(),
                available: match kind {
                    TranscriberKind::Endpoint => true,
                    TranscriberKind::Hosted => runs_transcription,
                },
            })
            .collect(),
        Role::ALL
            .into_iter()
            .map(|role| RoleDescription {
                role,
                sends: role.sends(),
                sends_when_local: role.sends_when_local(),
                can_be_local: role.can_be_local(),
                required: role == Role::SpeechToText,
                provider_kinds: ProviderKind::ALL
                    .into_iter()
                    .filter(|kind| role.can_be_served_by(*kind))
                    .collect(),
            })
            .collect(),
    )
}

/// The organisation's transcriber, and what a transcribed call would send to one of either kind.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
) -> ApiResult<impl IntoResponse> {
    let transcriber = transcribers::get(&state.database, acting.organisation()).await?;
    let runs_transcription = state.voice_runtime.is_some();
    let (kinds, roles) = describe(runs_transcription);
    Ok((
        no_store(),
        Json(Configured {
            transcriber,
            runs_transcription,
            kinds,
            roles,
        }),
    ))
}

/// Set the organisation's transcriber, or change the one it has. Sent without a secret, or with an empty
/// one, it keeps the secret it has.
pub async fn set(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
    ApiJson(body): ApiJson<TranscriberSettings>,
) -> ApiResult<impl IntoResponse> {
    if body.secret.is_some() {
        acting.may_set_a_secret()?;
    }
    let runs_transcription = state.voice_runtime.is_some();
    let transcriber = transcribers::set(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        runs_transcription,
        &body,
    )
    .await?;
    let (kinds, roles) = describe(runs_transcription);
    Ok((
        no_store(),
        Json(Configured {
            transcriber: Some(transcriber),
            runs_transcription,
            kinds,
            roles,
        }),
    ))
}

/// Remove the organisation's transcriber. Never refused on account of a flow: a Transcribe step with no
/// transcriber takes its `failed` port and the call carries on, which is what having none has always meant.
pub async fn remove(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::DataSharing>,
) -> ApiResult<StatusCode> {
    transcribers::remove(&state.database, Actor::User(&user), &user.tenant_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Nothing, said the only way a session route says anything went wrong.
///
/// One answer for every failure: an unknown token, an expired one, a missing secret, a wrong secret, a
/// malformed body, an organisation with no transcriber, and a call the Call-ID names nothing for.
/// Distinguishing them would hand a service a way to find out which tokens exist and which organisations
/// are on this instance.
pub(crate) fn nothing() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

/// Whether a request came from a page in a browser, which a transcriber's never does.
pub(crate) fn from_a_browser(headers: &HeaderMap) -> bool {
    headers.contains_key(axum::http::header::ORIGIN)
}

/// The bearer credential a request presents, if it presents one.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// The session `token` names, once the secret of **that session's own organisation** has been presented
/// for it.
///
/// The order is the whole of the authentication: the token says which organisation to ask about, that
/// organisation's transcriber secret is opened, and the presented credential is compared against it in
/// constant time. So one organisation's transcriber cannot read or post on another's session even on the
/// same instance, and the refusal is worded identically to an unknown token either way.
///
/// A transcriber with no secret stored authenticates nothing, so it is refused. The alternative is an
/// endpoint anybody may post a call's transcript to as soon as a token leaks — and a fabricated transcript
/// of a real call is a worse thing to accept than a missing one.
///
/// **The kind decides which credential is accepted, and it decides it exclusively.** A transcriber
/// somebody else runs is authenticated by its own secret; one this deployment runs is authenticated by the
/// deployment's runtime token, which is the only credential a brief carrying provider keys is served to.
/// So the runtime's token cannot open a session of somebody else's transcriber, and no transcriber secret
/// can open one of the runtime's — swap the two arms below and both of those become possible, which is
/// what the named tests in `tests/api.rs` fail on.
struct Authorised {
    session: transcribers::Session,
    /// Whether this organisation's transcriber is one this deployment runs, and so is to be given what it
    /// needs to recognise the call. Never inferred from the credential presented: read from the row.
    is_the_runtime: bool,
}

async fn authorised(state: &AppState, headers: &HeaderMap, token: &str) -> Option<Authorised> {
    if from_a_browser(headers) {
        return None;
    }
    let presented = bearer(headers)?;
    let session = match transcribers::session(&state.database, token, jiff::Timestamp::now()).await
    {
        Ok(Some(session)) => session,
        Ok(None) => return None,
        Err(error) => {
            tracing::error!(%error, "a transcription session could not be read");
            return None;
        }
    };
    let authentication = match transcribers::authentication(
        &state.database,
        state.master_key.as_deref(),
        &session.tenant,
    )
    .await
    {
        Ok(Some(authentication)) => authentication,
        Ok(None) => {
            tracing::warn!(
                organisation = %session.tenant,
                "a transcriber asked about a call of an organisation that has no transcriber configured; \
                 refusing it"
            );
            return None;
        }
        Err(error) => {
            tracing::error!(
                organisation = %session.tenant,
                %error,
                "a transcriber's credential could not be read"
            );
            return None;
        }
    };
    match authentication {
        TranscriberAuthentication::Secret(secret) => {
            secret.matches(presented).then_some(Authorised {
                session,
                is_the_runtime: false,
            })
        }
        TranscriberAuthentication::NoSecret => {
            tracing::warn!(
                organisation = %session.tenant,
                "a transcript was offered for a call, but that organisation's transcriber has no secret \
                 stored, so nothing can tell its posts from a stranger's; refusing it"
            );
            None
        }
        TranscriberAuthentication::TheRuntime => {
            let runtime = state.voice_runtime.as_deref()?;
            runtime.authenticates(presented).then_some(Authorised {
                session,
                is_the_runtime: true,
            })
        }
    }
}

/// A brief as it goes out: the session's own, plus what a transcriber this deployment runs needs to
/// recognise the call.
///
/// Flattened, so the brief somebody else's transcriber reads is byte for byte what it was before this
/// existed — a hosted one's brief is that same document with one more field, not a second shape.
#[derive(Debug, Serialize)]
struct ServedBrief {
    #[serde(flatten)]
    brief: SessionBrief,
    /// Absent for a transcriber somebody else runs, which holds its own credentials and is never given
    /// ours.
    #[serde(skip_serializing_if = "Option::is_none")]
    runtime: Option<HostedTranscription>,
}

/// What the transcriber holding this session is to do: which call, whether to summarise it, and — for one
/// this deployment runs — what to recognise it with.
pub async fn brief(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    let Some(authorised) = authorised(&state, &headers, &token).await else {
        return nothing();
    };
    let runtime = if authorised.is_the_runtime {
        match transcribers::runtime_configuration(
            &state.database,
            state.master_key.as_deref(),
            &authorised.session.tenant,
        )
        .await
        {
            Ok(runtime) => Some(runtime),
            Err(error) => {
                // Loud, and then nothing: a runtime given a brief with no recogniser in it would build a
                // pipeline out of defaults nobody chose, so it is told this session cannot be served and
                // the call is simply not transcribed. The message names what refused; it cannot name a
                // key, because `RuntimeKey` has no `Display` and `ApiKey` has no `Debug`.
                tracing::error!(
                    organisation = %authorised.session.tenant,
                    %error,
                    "a transcriber this PBX runs asked for a call's brief and its providers could not be read"
                );
                return nothing();
            }
        }
    } else {
        None
    };
    (
        no_store(),
        Json(ServedBrief {
            brief: authorised.session.brief,
            runtime,
        }),
    )
        .into_response()
}

/// Take a transcript and store it against the call the session names.
///
/// The answer says only whether it was stored. What the organisation then does with it is not the
/// transcriber's business, and a service that learnt which calls had been kept would be learning something
/// about the organisation from the outside.
///
/// **The posted transcript is untrusted input and is treated as such**, however trusted the service is: it
/// came from a third party that got it from whatever a stranger said into a telephone. It is bounded and
/// sorted by [`siphon_pbx_core::ai::transcript::checked`] before it is stored, nothing branches on it, and
/// no verb is ever issued because of it.
pub async fn transcript(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    let Some(session) = authorised(&state, &headers, &token)
        .await
        .map(|authorised| authorised.session)
    else {
        return nothing();
    };
    let Ok(transcript) = serde_json::from_slice::<Transcript>(&body) else {
        tracing::info!(
            organisation = %session.tenant,
            bytes = body.len(),
            "a posted transcript was not a transcript; refusing it"
        );
        return nothing();
    };
    // A summary that was never asked for is dropped rather than refused: the post is otherwise a good
    // transcript of a real call, and losing it over a field would be the wrong trade. Dropped and not
    // stored, because a summary is a second provider and the flow's step is the only thing that may agree
    // to one — a transcriber that summarised anyway must not have that stored as though it had been asked.
    let transcript = if session.brief.summarise {
        transcript
    } else {
        if transcript.summary.is_some() {
            tracing::warn!(
                organisation = %session.tenant,
                "a transcriber summarised a call whose flow did not ask for one; the transcript is \
                 stored and the summary is dropped"
            );
        }
        Transcript {
            summary: None,
            ..transcript
        }
    };
    match siphon_pbx_core::transcripts::store(
        &state.database,
        &session.tenant,
        &session.brief.call_id,
        transcript,
    )
    .await
    {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        // **A real race, answered with a mechanism rather than hoped away.** The engine closes the tee
        // when the call's media is torn down, which is the same moment this process writes the call's own
        // record — and `call_transcripts` references that record. A transcriber that finished recognising
        // promptly can therefore arrive first. Saying "not found" to that would lose a whole call's
        // transcript to a few milliseconds, so it is answered `409` with `Retry-After` and the transcriber
        // is told, in the contract, to try again.
        //
        // Distinguishing this from an unknown token is safe **because it is past the credential**: the
        // thing being told apart is this organisation's own transcriber, which already knows the call
        // exists. Nothing above the authentication learns anything from it.
        Err(siphon_pbx_core::Error::NotFound("call")) => {
            tracing::info!(
                organisation = %session.tenant,
                call_id = session.brief.call_id,
                "a transcript arrived for a call whose record is not written yet; asking the transcriber \
                 to try again"
            );
            (
                StatusCode::CONFLICT,
                [(
                    axum::http::header::RETRY_AFTER,
                    HeaderValue::from_static("2"),
                )],
            )
                .into_response()
        }
        Err(error) => {
            tracing::warn!(
                organisation = %session.tenant,
                call_id = session.brief.call_id,
                %error,
                "a posted transcript was not stored"
            );
            nothing()
        }
    }
}
