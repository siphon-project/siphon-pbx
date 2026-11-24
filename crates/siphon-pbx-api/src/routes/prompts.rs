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
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use siphon_pbx_core::AiVoiceId;
use siphon_pbx_core::ai::speech;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::prompts::{self, Prompt, PromptUpdate};
use siphon_pbx_flow::ids::PromptId;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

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
    acting: Acting<section::Prompts>,
) -> ApiResult<Json<Vec<Prompt>>> {
    Ok(Json(
        prompts::list(&state.database, acting.organisation()).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upload {
    name: String,
}

pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Prompts>,
    Query(upload): Query<Upload>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Prompt>)> {
    require_wav(&headers)?;
    let created = prompts::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &upload.name,
        &body,
    )
    .await?;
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
    acting: Acting<section::Prompts>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let id = PromptId::from(id);
    let entity_tag = prompts::audio_entity_tag(&state.database, acting.organisation(), &id).await?;
    if client_has(&headers, &entity_tag) {
        return Ok((StatusCode::NOT_MODIFIED, caching(&entity_tag)?).into_response());
    }
    // The audio comes with its own tag: audio replaced since the tag above was read is not served under
    // the tag of the audio before it.
    let stored = prompts::audio(&state.database, acting.organisation(), &id).await?;
    Ok((
        caching(&stored.entity_tag())?,
        [(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"))],
        stored.wav,
    )
        .into_response())
}

pub async fn replace_audio(
    State(state): State<AppState>,
    acting: Acting<section::Prompts>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Prompt>> {
    require_wav(&headers)?;
    Ok(Json(
        prompts::replace_audio(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &PromptId::from(id),
            &body,
        )
        .await?,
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
    Destroying(user, _): Destroying<section::Prompts>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    prompts::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &PromptId::from(id),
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
