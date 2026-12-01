//! The operator's caps on translated calls: how many calls may be translated at once, for one organisation and
//! for the whole deployment.
//!
//! Either is optional and none means unlimited. Reached, the Translate step takes its `failed` port and a
//! mid-call switch-on is answered `409 translation_limit_reached`; the call connects directly either way. The
//! operator reads both with what is in use against them, and sets each by session or by a token with the
//! voice-bot scope, beside the translator it limits. Every change is in the audit log.
//!
//! [`siphon_pbx_core::translation_limits`] holds why the caps hold across nodes and across a node that dies.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue};
use axum::response::IntoResponse;
use serde::{Deserialize, Deserializer};
use siphon_pbx_core::translation_limits;

use super::extensions::organisation;
use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentOperator};

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// A cap to set. The field is required and may be `null`: a body that names none is refused rather than read
/// as "unlimited", which would let a typo lift a cap.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    /// The most calls that may be translated at once, `0` to `100000`, or `null` for no limit.
    #[serde(deserialize_with = "required_but_nullable")]
    concurrent: Option<u32>,
}

fn required_but_nullable<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u32>, D::Error> {
    Option::<u32>::deserialize(deserializer)
}

/// `GET /operator/translation-limits`: the deployment's cap and each organisation's, with what is in use.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<impl IntoResponse> {
    Ok((
        no_store(),
        Json(translation_limits::overview(&state.database, jiff::Timestamp::now()).await?),
    ))
}

/// `PUT /operator/translation-limits`: set the deployment's cap, or clear it with `null`.
pub async fn operator_set_deployment(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<Limit>,
) -> ApiResult<impl IntoResponse> {
    translation_limits::set_deployment(&state.database, &operator, body.concurrent).await?;
    Ok((
        no_store(),
        Json(translation_limits::overview(&state.database, jiff::Timestamp::now()).await?),
    ))
}

/// `PUT /operator/organisations/{id}/translation-limit`: set the organisation's cap, or clear it with `null`.
pub async fn operator_set_organisation(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Limit>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    translation_limits::set_organisation(&state.database, &operator, &tenant, body.concurrent)
        .await?;
    Ok((
        no_store(),
        Json(translation_limits::overview(&state.database, jiff::Timestamp::now()).await?),
    ))
}
