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
use siphon_pbx_core::ai::transcript::Transcript;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::transcribers::{
    self, SessionBrief, Transcriber, TranscriberAuthentication, TranscriberSettings,
};

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{Acting, ApiJson, Destroying};

/// The largest transcript accepted. A whole call's speech is bounded by
/// [`siphon_pbx_core::ai::transcript::MAX_TRANSCRIPT_CHARS`] at 200,000 characters, and the JSON around it
/// carries a speaker and two timestamps per segment; this is comfortably past the largest transcript that
/// can be stored and far under anything that would matter to hold in memory. Over it is not a transcript.
pub const MAX_TRANSCRIPT_BYTES: usize = 2 * 1024 * 1024;

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// What a call sends to a transcriber, in a sentence the console prints as it stands.
///
/// **In Rust rather than in the browser, and worded for audio rather than for text.** It is here for the
/// reason [`siphon_pbx_core::voice_bots::Role::sends`] is: a copy in the browser is a copy that drifts
/// from what the code actually sends. And it has to read differently from a prompt's disclosure — writing
/// a prompt sends one sentence an administrator typed, once, while this sends both parties' voices for as
/// long as the call lasts. Those are not the same thing to agree to.
pub const SENDS: &str = "both parties\u{2019} voices as audio, continuously, from the moment the Transcribe step runs until the call ends \u{2014} the caller\u{2019}s and whoever answers. Nothing else about the call leaves: no number, no name and no recording is kept here.";

/// What asking for a summary sends on top, which is a second provider and a second decision.
pub const SUMMARY_SENDS: &str = "the finished transcript, as text, to whatever language model the transcriber uses. A flow step that does not ask for a summary sends none, and transcribing does not imply it.";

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
    /// What a transcribed call sends to it.
    sends: &'static str,
    /// What asking for a summary sends as well.
    summary_sends: &'static str,
}

/// The organisation's transcriber, and what a transcribed call would send to it.
pub async fn get(State(state): State<AppState>, acting: Acting) -> ApiResult<impl IntoResponse> {
    let transcriber = transcribers::get(&state.database, acting.organisation()).await?;
    Ok((
        no_store(),
        Json(Configured {
            transcriber,
            sends: SENDS,
            summary_sends: SUMMARY_SENDS,
        }),
    ))
}

/// Set the organisation's transcriber, or change the one it has. Sent without a secret, or with an empty
/// one, it keeps the secret it has.
pub async fn set(
    State(state): State<AppState>,
    acting: Acting,
    ApiJson(body): ApiJson<TranscriberSettings>,
) -> ApiResult<impl IntoResponse> {
    if body.secret.is_some() {
        acting.may_set_a_secret()?;
    }
    let transcriber = transcribers::set(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    Ok((
        no_store(),
        Json(Configured {
            transcriber: Some(transcriber),
            sends: SENDS,
            summary_sends: SUMMARY_SENDS,
        }),
    ))
}

/// Remove the organisation's transcriber. Never refused on account of a flow: a Transcribe step with no
/// transcriber takes its `failed` port and the call carries on, which is what having none has always meant.
pub async fn remove(
    State(state): State<AppState>,
    Destroying(user): Destroying,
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
fn nothing() -> Response {
    StatusCode::NOT_FOUND.into_response()
}

/// Whether a request came from a page in a browser, which a transcriber's never does.
fn from_a_browser(headers: &HeaderMap) -> bool {
    headers.contains_key(axum::http::header::ORIGIN)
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
async fn authorised(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
) -> Option<transcribers::Session> {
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
        TranscriberAuthentication::Secret(secret) => secret.matches(presented).then_some(session),
        TranscriberAuthentication::NoSecret => {
            tracing::warn!(
                organisation = %session.tenant,
                "a transcript was offered for a call, but that organisation's transcriber has no secret \
                 stored, so nothing can tell its posts from a stranger's; refusing it"
            );
            None
        }
    }
}

/// What the transcriber holding this session is to do: which call, and whether to summarise it.
pub async fn brief(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    let Some(session) = authorised(&state, &headers, &token).await else {
        return nothing();
    };
    (no_store(), Json::<SessionBrief>(session.brief)).into_response()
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
    let Some(session) = authorised(&state, &headers, &token).await else {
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
