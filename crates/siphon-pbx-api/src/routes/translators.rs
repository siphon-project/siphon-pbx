//! The organisation's translator, and the one the operator provides.
//!
//! [`get`], [`set`] and [`remove`] are the console's: an administrator of the organisation (or a member
//! whose group grants the data-sharing section), on one of its own hostnames. [`operator_get`],
//! [`operator_set`] and [`operator_delete`] are the operator's, by session or by a token with the voice-bot
//! scope. **Nothing translates a call yet**: these routes configure the service a later flow step will use,
//! and the answers say so by carrying only configuration.

use axum::Json;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use serde::Serialize;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::translators::{
    self, DeploymentTranslator, DeploymentTranslatorSettings, ProvidedTranslator, SAMPLE_RATES,
    Translator, TranslatorSettings,
};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// The organisation's translator as the console reads it.
#[derive(Debug, Serialize)]
pub struct Configured {
    /// Absent where the organisation has set none, which is the ordinary state.
    #[serde(skip_serializing_if = "Option::is_none")]
    translator: Option<Translator>,
    /// The operator's translator as an organisation sees it: only whether organisations may add their own.
    /// Absent where the operator provides none.
    #[serde(skip_serializing_if = "Option::is_none")]
    provided: Option<ProvidedTranslator>,
    /// The sample rates a translator may take, in hertz, so the console offers exactly what a save accepts.
    sample_rates: [u32; 4],
}

async fn configured(state: &AppState, translator: Option<Translator>) -> ApiResult<Configured> {
    Ok(Configured {
        translator,
        provided: translators::provided(&state.database).await?,
        sample_rates: SAMPLE_RATES,
    })
}

/// The organisation's own translator, and whether the operator provides one.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
) -> ApiResult<impl IntoResponse> {
    let translator = translators::get(&state.database, acting.organisation()).await?;
    Ok((no_store(), Json(configured(&state, translator).await?)))
}

/// Set the organisation's translator, or change the one it has. Sent without a secret, or with an empty
/// one, it keeps the secret it has. 409 `translators_provided_by_deployment` while the operator lets
/// organisations use only its own.
pub async fn set(
    State(state): State<AppState>,
    acting: Acting<section::DataSharing>,
    ApiJson(body): ApiJson<TranslatorSettings>,
) -> ApiResult<impl IntoResponse> {
    if body.secret.is_some() {
        acting.may_set_a_secret()?;
    }
    let translator = translators::set(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    Ok((
        no_store(),
        Json(configured(&state, Some(translator)).await?),
    ))
}

/// Remove the organisation's own translator. Not refused on account of the operator's setting.
pub async fn remove(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::DataSharing>,
) -> ApiResult<StatusCode> {
    translators::remove(&state.database, Actor::User(&user), &user.tenant_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The translator the deployment provides, or `null` while none is set. Never its secret.
pub async fn operator_get(
    State(state): State<AppState>,
    _operator: CurrentOperator,
) -> ApiResult<impl IntoResponse> {
    let translator = translators::get_deployment(&state.database).await?;
    Ok((no_store(), Json::<Option<DeploymentTranslator>>(translator)))
}

/// Set the translator the deployment provides, or change it. The first time it needs a secret; sent without
/// one afterwards, or with an empty one, it keeps the secret it has.
pub async fn operator_set(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<DeploymentTranslatorSettings>,
) -> ApiResult<impl IntoResponse> {
    let translator = translators::set_deployment(
        &state.database,
        &operator,
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    Ok((no_store(), Json(translator)))
}

/// Remove the translator the deployment provides. Refused (409) while organisations may not add translators
/// of their own, since that setting is the translator's and would go with it.
pub async fn operator_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<StatusCode> {
    translators::delete_deployment(&state.database, &operator).await?;
    Ok(StatusCode::NO_CONTENT)
}
