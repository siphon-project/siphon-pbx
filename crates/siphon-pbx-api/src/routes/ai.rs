//! `/ai`: the AI providers an organisation configures, and the voices it has set up on them.
//!
//! A provider's key is write-only: it comes in a body and never goes out in one, so no answer here may
//! be cached. The kinds endpoint carries no organisation's data at all — it is this build's catalogue,
//! so the console can draw the form for a kind, and show the whole URL a generation will use, without a
//! second copy of any request's shape living in the browser.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::ai::providers::{
    self, KindDescription, Model, ModelSettings, Provider, ProviderSettings, Voice, VoiceSettings,
};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::{AiModelId, AiProviderId, AiVoiceId};

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentUser};

/// The header every provider answer carries: a provider is the organisation's account with a service,
/// not something for a cache to keep.
fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// What this build can speak to, and what each kind's form needs. The same for every organisation.
pub async fn kinds(CurrentUser(_): CurrentUser) -> ApiResult<Json<Vec<KindDescription>>> {
    Ok(Json(providers::kinds()))
}

/// The organisation's providers, by name. Whether each has a key, never the key.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<impl IntoResponse> {
    let providers = providers::list(&state.database, &user.tenant_id).await?;
    Ok((no_store(), Json(providers)))
}

pub async fn get(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let provider = providers::get(&state.database, &user.tenant_id, &AiProviderId::new(id)).await?;
    Ok((no_store(), Json::<Provider>(provider)))
}

/// Add a provider. Its key is sealed under the master key, so without one a provider with a key is
/// refused rather than stored in the clear.
pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<ProviderSettings>,
) -> ApiResult<impl IntoResponse> {
    let created = providers::create(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, no_store(), Json(created)))
}

/// Change a provider. Sent without a key, or with an empty one, it keeps the key it has.
pub async fn update(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ProviderSettings>,
) -> ApiResult<impl IntoResponse> {
    let updated = providers::update(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        state.master_key.as_deref(),
        &AiProviderId::new(id),
        &body,
    )
    .await?;
    Ok((no_store(), Json(updated)))
}

/// Delete a provider, its key and its voices with it. Prompts already generated keep their audio.
pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    providers::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &AiProviderId::new(id),
    )
    .await?;
    Ok((StatusCode::NO_CONTENT, no_store()))
}

/// The organisation's voices, by name, each with the provider it is on.
pub async fn list_voices(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<impl IntoResponse> {
    let voices = providers::list_voices(&state.database, &user.tenant_id).await?;
    Ok((no_store(), Json::<Vec<Voice>>(voices)))
}

pub async fn create_voice(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<VoiceSettings>,
) -> ApiResult<impl IntoResponse> {
    let created =
        providers::create_voice(&state.database, Actor::User(&user), &user.tenant_id, &body)
            .await?;
    Ok((StatusCode::CREATED, no_store(), Json(created)))
}

pub async fn update_voice(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<VoiceSettings>,
) -> ApiResult<impl IntoResponse> {
    let updated = providers::update_voice(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &AiVoiceId::new(id),
        &body,
    )
    .await?;
    Ok((no_store(), Json(updated)))
}

pub async fn delete_voice(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    providers::delete_voice(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &AiVoiceId::new(id),
    )
    .await?;
    Ok((StatusCode::NO_CONTENT, no_store()))
}

/// The organisation's recognisers and language models, by name, each with the provider it is on and what
/// using it sends off this machine.
pub async fn list_models(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<impl IntoResponse> {
    let models = providers::list_models(&state.database, &user.tenant_id).await?;
    Ok((no_store(), Json::<Vec<Model>>(models)))
}

/// Set a recogniser or a language model up on one of the organisation's providers. Refused where the
/// provider's kind does not serve what is asked for.
pub async fn create_model(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<ModelSettings>,
) -> ApiResult<impl IntoResponse> {
    let created =
        providers::create_model(&state.database, Actor::User(&user), &user.tenant_id, &body)
            .await?;
    Ok((StatusCode::CREATED, no_store(), Json(created)))
}

pub async fn update_model(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ModelSettings>,
) -> ApiResult<impl IntoResponse> {
    let updated = providers::update_model(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &AiModelId::new(id),
        &body,
    )
    .await?;
    Ok((no_store(), Json(updated)))
}

pub async fn delete_model(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    providers::delete_model(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &AiModelId::new(id),
    )
    .await?;
    Ok((StatusCode::NO_CONTENT, no_store()))
}
