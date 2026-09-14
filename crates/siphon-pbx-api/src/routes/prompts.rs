//! `/prompts`: uploaded as the raw WAV body, named in the query string.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use serde::Deserialize;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::prompts::{self, Prompt, PromptUpdate};
use siphon_pbx_flow::ids::PromptId;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::session::{ApiJson, CurrentUser};

/// Content types a WAV upload may arrive with.
const WAV_TYPES: [&str; 4] = ["audio/wav", "audio/x-wav", "audio/wave", "audio/vnd.wave"];

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Prompt>>> {
    Ok(Json(prompts::list(&state.database, &user.tenant_id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Upload {
    name: String,
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(upload): Query<Upload>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Prompt>)> {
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
    if !content_type
        .as_deref()
        .is_some_and(|value| WAV_TYPES.contains(&value))
    {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "media_type",
            "upload the prompt as audio/wav",
        ));
    }
    let created = prompts::create(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &upload.name,
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// The prompt's WAV file, in 16-bit PCM whatever it was uploaded as. A prompt's audio never changes,
/// so the browser may keep it.
pub async fn audio(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let audio = prompts::audio(&state.database, &user.tenant_id, &PromptId::from(id)).await?;
    Ok((
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("audio/wav")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, max-age=86400"),
            ),
        ],
        audio,
    ))
}

pub async fn update(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PromptUpdate>,
) -> ApiResult<Json<Prompt>> {
    Ok(Json(
        prompts::update(
            &state.database,
            Actor::User(&user),
            &user.tenant_id,
            &PromptId::from(id),
            &body,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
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
