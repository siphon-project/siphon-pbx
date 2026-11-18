use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::feature_codes::{self, FeatureCode, FeatureCodeSettings};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::FeatureCodes>,
) -> ApiResult<Json<Vec<FeatureCode>>> {
    Ok(Json(
        feature_codes::list(&state.database, acting.organisation()).await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::FeatureCodes>,
    ApiJson(body): ApiJson<FeatureCodeSettings>,
) -> ApiResult<(StatusCode, Json<FeatureCode>)> {
    let created = feature_codes::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// The code in the path is the one being changed, and the body has to agree with it.
///
/// A code is its own identity — it is what a phone dials and what the primary key is — so there is no
/// rename. Core refuses a body that names a different code rather than quietly claiming it.
pub async fn update(
    State(state): State<AppState>,
    acting: Acting<section::FeatureCodes>,
    Path(code): Path<String>,
    ApiJson(body): ApiJson<FeatureCodeSettings>,
) -> ApiResult<Json<FeatureCode>> {
    Ok(Json(
        feature_codes::update(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &code,
            &body,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::FeatureCodes>,
    Path(code): Path<String>,
) -> ApiResult<StatusCode> {
    feature_codes::delete(&state.database, Actor::User(&user), &user.tenant_id, &code).await?;
    Ok(StatusCode::NO_CONTENT)
}
