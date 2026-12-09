//! `/prompts`: uploaded as the raw WAV body, named in the query string, and replaced the same way at
//! `/prompts/{id}/audio`.
//!
//! A prompt can also be spoken from text by a configured voice, at `/prompts/from-text` and
//! `/prompts/{id}/audio/from-text`. Those two are the only endpoints here that reach outside the
//! machine, and the only thing they send is the text. The prompt they produce is an ordinary prompt:
//! the same row, the same conversion, the same store, so nothing about playing it is different.
//!
//! **The order is the failure story.** The voice is called first and its answer checked to be a WAV
//! file; only then is a prompt written. So a generation that fails leaves nothing behind — no row, no
//! file in the prompt store, no half-written audio — because nothing was created yet, and the answer
//! carries the provider's own reason for the editor to show.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use siphon_pbx_core::ai::speech;
use siphon_pbx_core::api_tokens::{Scope, TokenGrant};
use siphon_pbx_core::audit::{Actor, Author};
use siphon_pbx_core::prompts::{self, Prompt, PromptUpdate};
use siphon_pbx_core::sessions::SessionUser;
use siphon_pbx_core::{AiVoiceId, TenantId, tenants};
use siphon_pbx_flow::ids::PromptId;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::routes::operator::organisation_id;
use crate::routes::placed_calls::token_with;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};
use crate::site::TenantSite;

/// How a request to the organisation's prompt routes was admitted: its own session, or one of its API
/// tokens. A request presenting `Authorization` is decided by the token alone, never by a cookie beside it.
enum Admitted {
    /// A session, for the routes that read and write (an administrator, or an operator acting as the
    /// organisation).
    Session(Acting<section::Prompts>),
    /// The organisation's own user, for the route that deletes: an operator acting as it is refused.
    Deleting(SessionUser),
    Token(TokenGrant),
}

/// Who is using one of the organisation's prompt routes, and which organisation it is.
pub struct PromptAccess {
    tenant: TenantId,
    admitted: Admitted,
}

impl PromptAccess {
    fn organisation(&self) -> &TenantId {
        &self.tenant
    }

    /// Who the audit log records the change as: the account, or the token.
    fn author(&self) -> Author<'_> {
        match &self.admitted {
            Admitted::Session(acting) => Author::Account(acting.audit_actor()),
            Admitted::Deleting(user) => Author::Account(Actor::User(user)),
            Admitted::Token(grant) => Author::Token(grant),
        }
    }
}

/// The token on the request, when it presents `Authorization`, as the organisation's own with `scope`.
async fn prompt_token(
    parts: &mut Parts,
    state: &AppState,
    scope: Scope,
    purpose: &str,
) -> Result<Option<PromptAccess>, ApiError> {
    if !parts.headers.contains_key(header::AUTHORIZATION) {
        return Ok(None);
    }
    let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
    let grant = token_with(state, &tenant, &parts.headers, scope, purpose).await?;
    Ok(Some(PromptAccess {
        tenant,
        admitted: Admitted::Token(grant),
    }))
}

/// Whoever may list prompts and hear them: a session in the prompts section, or a token with `prompts:read`.
pub struct ReadingPrompts(pub PromptAccess);

impl FromRequestParts<AppState> for ReadingPrompts {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(access) = prompt_token(parts, state, Scope::PromptsRead, "read prompts").await?
        {
            return Ok(Self(access));
        }
        let acting = Acting::<section::Prompts>::from_request_parts(parts, state).await?;
        Ok(Self(PromptAccess {
            tenant: acting.organisation().clone(),
            admitted: Admitted::Session(acting),
        }))
    }
}

/// Whoever may add a prompt or replace one's audio: a session in the prompts section, or a token with
/// `prompts:write`.
pub struct WritingPrompts(pub PromptAccess);

impl FromRequestParts<AppState> for WritingPrompts {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(access) =
            prompt_token(parts, state, Scope::PromptsWrite, "change prompts").await?
        {
            return Ok(Self(access));
        }
        let acting = Acting::<section::Prompts>::from_request_parts(parts, state).await?;
        Ok(Self(PromptAccess {
            tenant: acting.organisation().clone(),
            admitted: Admitted::Session(acting),
        }))
    }
}

/// Whoever may delete a prompt: the organisation's own user in the prompts section, or a token with
/// `prompts:write`.
pub struct DeletingPrompts(pub PromptAccess);

impl FromRequestParts<AppState> for DeletingPrompts {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(access) =
            prompt_token(parts, state, Scope::PromptsWrite, "delete prompts").await?
        {
            return Ok(Self(access));
        }
        let Destroying(user, _) =
            Destroying::<section::Prompts>::from_request_parts(parts, state).await?;
        Ok(Self(PromptAccess {
            tenant: user.tenant_id.clone(),
            admitted: Admitted::Deleting(user),
        }))
    }
}

/// Content types a WAV upload may arrive with.
const WAV_TYPES: [&str; 4] = ["audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave"];

/// Refuse an upload that does not say it is a WAV file.
pub(crate) fn require_wav(headers: &HeaderMap) -> ApiResult<()> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .next()
                .unwrap_or(value)
                .trim()
                .to_ascii_lowercase()
        });
    if content_type
        .as_deref()
        .is_some_and(|value| WAV_TYPES.contains(&value))
    {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_type",
            "upload the prompt as audio/wav",
        ))
    }
}

pub async fn list(
    State(state): State<AppState>,
    ReadingPrompts(access): ReadingPrompts,
) -> ApiResult<Json<Vec<Prompt>>> {
    Ok(Json(
        prompts::list(&state.database, access.organisation()).await?,
    ))
}

/// `GET /operator/organisations/{id}/prompts`: an organisation's prompts, for the operator.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<Prompt>>> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    Ok(Json(prompts::list(&state.database, &tenant).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upload {
    name: String,
}

pub async fn create(
    State(state): State<AppState>,
    WritingPrompts(access): WritingPrompts,
    Query(upload): Query<Upload>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Prompt>)> {
    add(
        &state,
        access.author(),
        access.organisation(),
        &upload,
        &headers,
        &body,
    )
    .await
}

/// `POST /operator/organisations/{id}/prompts?name=`: add a prompt to an organisation, as the operator.
pub async fn operator_create(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    Query(upload): Query<Upload>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Prompt>)> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    add(
        &state,
        Author::Account(Actor::Operator(&operator)),
        &tenant,
        &upload,
        &headers,
        &body,
    )
    .await
}

/// The one upload, whoever makes it.
async fn add(
    state: &AppState,
    by: Author<'_>,
    tenant: &TenantId,
    upload: &Upload,
    headers: &HeaderMap,
    body: &[u8],
) -> ApiResult<(StatusCode, Json<Prompt>)> {
    require_wav(headers)?;
    let created = prompts::create(&state.database, by, tenant, &upload.name, body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// Text to speak with one of the organisation's voices.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FromText {
    /// One of the organisation's configured voices.
    voice_id: String,
    text: String,
}

/// Add a prompt spoken from text by a configured voice.
///
/// The name is in the query string, as an upload's is, so the two ways of adding a prompt read the same
/// in the API. Nothing is written until the audio is in hand.
pub async fn create_from_text(
    State(state): State<AppState>,
    acting: Acting<section::Prompts>,
    Query(upload): Query<Upload>,
    ApiJson(body): ApiJson<FromText>,
) -> ApiResult<(StatusCode, Json<Prompt>)> {
    let audio = speech::generate(
        &state.database,
        state.master_key.as_deref(),
        acting.organisation(),
        &AiVoiceId::new(body.voice_id),
        &body.text,
    )
    .await?;
    let created = prompts::create_generated(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &upload.name,
        &audio,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// Replace a prompt's audio with text spoken by a configured voice. The prompt keeps its id and name,
/// so everything that plays it plays the new audio; a generation that fails changes nothing.
pub async fn replace_audio_from_text(
    State(state): State<AppState>,
    acting: Acting<section::Prompts>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<FromText>,
) -> ApiResult<Json<Prompt>> {
    let audio = speech::generate(
        &state.database,
        state.master_key.as_deref(),
        acting.organisation(),
        &AiVoiceId::new(body.voice_id),
        &body.text,
    )
    .await?;
    Ok(Json(
        prompts::replace_audio_generated(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &PromptId::from(id),
            &audio,
        )
        .await?,
    ))
}

/// Whether the request's `If-None-Match` lists `entity_tag`, or is `*`: the client already has the
/// audio. RFC 9110 section 13.1.2 compares weakly for this header, so the tag also matches marked `W/`.
pub(crate) fn client_has(headers: &HeaderMap, entity_tag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .any(|candidate| {
            candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == entity_tag
        })
}

/// The headers that let a browser keep a prompt's audio: its entity tag, and that a kept copy is
/// checked before it is played.
pub(crate) fn caching(entity_tag: &str) -> ApiResult<[(HeaderName, HeaderValue); 2]> {
    let tag = HeaderValue::from_str(entity_tag).map_err(|error| {
        tracing::error!(%error, entity_tag, "a prompt's entity tag is not a header value");
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the server could not complete the request",
        )
    })?;
    Ok([
        (header::ETAG, tag),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        ),
    ])
}

/// The prompt's WAV file, in 16-bit PCM whatever it was uploaded as. Its audio can be replaced, so a
/// browser must ask before playing a copy it kept (`no-cache`). It asks with the entity tag, the
/// SHA-256 stored with the audio, and keeps its copy on a 304 for as long as the tag still matches. A
/// 304 reads only the stored hash, not the audio.
pub async fn audio(
    State(state): State<AppState>,
    ReadingPrompts(access): ReadingPrompts,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    serve_audio(&state, access.organisation(), PromptId::from(id), &headers).await
}

/// `GET /operator/organisations/{id}/prompts/{prompt_id}/audio`: a prompt's WAV file, for the operator.
pub async fn operator_audio(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path((id, prompt_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    serve_audio(&state, &tenant, PromptId::from(prompt_id), &headers).await
}

async fn serve_audio(
    state: &AppState,
    tenant: &TenantId,
    id: PromptId,
    headers: &HeaderMap,
) -> ApiResult<Response> {
    let entity_tag = prompts::audio_entity_tag(&state.database, tenant, &id).await?;
    if client_has(headers, &entity_tag) {
        return Ok((StatusCode::NOT_MODIFIED, caching(&entity_tag)?).into_response());
    }
    // The audio comes with its own tag: audio replaced since the tag above was read is not served under
    // the tag of the audio before it.
    let stored = prompts::audio(&state.database, tenant, &id).await?;
    Ok((
        caching(&stored.entity_tag())?,
        [(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"))],
        stored.wav,
    )
        .into_response())
}

pub async fn replace_audio(
    State(state): State<AppState>,
    WritingPrompts(access): WritingPrompts,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Prompt>> {
    replace(
        &state,
        access.author(),
        access.organisation(),
        &PromptId::from(id),
        &headers,
        &body,
    )
    .await
}

/// `PUT /operator/organisations/{id}/prompts/{prompt_id}/audio`: replace a prompt's audio, as the operator.
pub async fn operator_replace_audio(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, prompt_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Prompt>> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    replace(
        &state,
        Author::Account(Actor::Operator(&operator)),
        &tenant,
        &PromptId::from(prompt_id),
        &headers,
        &body,
    )
    .await
}

async fn replace(
    state: &AppState,
    by: Author<'_>,
    tenant: &TenantId,
    id: &PromptId,
    headers: &HeaderMap,
    body: &[u8],
) -> ApiResult<Json<Prompt>> {
    require_wav(headers)?;
    Ok(Json(
        prompts::replace_audio(&state.database, by, tenant, id, body).await?,
    ))
}

pub async fn update(
    State(state): State<AppState>,
    acting: Acting<section::Prompts>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PromptUpdate>,
) -> ApiResult<Json<Prompt>> {
    Ok(Json(
        prompts::update(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &PromptId::from(id),
            &body,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    DeletingPrompts(access): DeletingPrompts,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    prompts::delete(
        &state.database,
        access.author(),
        access.organisation(),
        &PromptId::from(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /operator/organisations/{id}/prompts/{prompt_id}`: delete a prompt nothing uses, as the operator.
pub async fn operator_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, prompt_id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    prompts::delete(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &PromptId::from(prompt_id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAG: &str = "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\"";

    fn if_none_match(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(
                header::IF_NONE_MATCH,
                HeaderValue::from_str(value).expect("header"),
            );
        }
        headers
    }

    #[test]
    fn if_none_match_holds_the_tag_alone_in_a_list_marked_weak_or_as_a_star() {
        assert!(client_has(&if_none_match(&[TAG]), TAG));
        assert!(client_has(
            &if_none_match(&[&format!("\"0a\", W/{TAG}")]),
            TAG
        ));
        assert!(client_has(&if_none_match(&["\"0a\"", TAG]), TAG));
        assert!(client_has(&if_none_match(&["*"]), TAG));
    }

    #[test]
    fn if_none_match_without_the_tag_does_not_hold_it() {
        assert!(!client_has(&if_none_match(&[]), TAG));
        assert!(!client_has(&if_none_match(&["\"0a\", \"0b\""]), TAG));
        // Unquoted, it is not the same entity tag.
        assert!(!client_has(&if_none_match(&[TAG.trim_matches('"')]), TAG));
    }
}
