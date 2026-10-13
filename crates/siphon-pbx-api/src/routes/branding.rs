//! `/brand/mark` and `/operator/branding`: the deployment's brand, read by every page and set by an
//! operator.
//!
//! The mark is an image an operator uploaded, and an SVG can carry script. It is served so that none can
//! run even when the mark is opened on its own rather than shown in an `<img>`: a sandboxing content
//! security policy that allows nothing but inline style, `nosniff`, and the type read from its own bytes
//! when it was stored, never the type the uploader claimed.

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::branding::{self, Brand, BrandSettings, Mark};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::session::{ApiJson, CurrentOperator};

/// The policy a mark is served under: nothing may load or run, inline style aside (an SVG styles itself
/// with it), and a document opened from it is sandboxed.
pub const MARK_CONTENT_SECURITY_POLICY: &str =
    "default-src 'none'; style-src 'unsafe-inline'; sandbox";

/// The body limit of a mark upload: the largest mark and a little room, so a file just over it is refused
/// by the size check, which says what the limit is.
pub const MAX_MARK_UPLOAD_BYTES: usize = branding::MAX_MARK_BYTES + 16 * 1024;

/// Whether the browser already holds `entity_tag`.
fn client_has(headers: &HeaderMap, entity_tag: &str) -> bool {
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

/// The mark as a response: its own type, its digest as the entity tag, revalidated before each use, and
/// the headers that keep a script in it from running.
pub(crate) fn mark_response(mark: Mark, request_headers: &HeaderMap) -> Response {
    let entity_tag = mark.entity_tag();
    let Ok(tag) = HeaderValue::from_str(&entity_tag) else {
        tracing::error!(
            entity_tag,
            "the brand mark's entity tag is not a header value"
        );
        return ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the server could not complete the request",
        )
        .into_response();
    };
    let headers = [
        (header::ETAG, tag),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(MARK_CONTENT_SECURITY_POLICY),
        ),
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static(mark.content_type.content_type()),
        ),
    ];
    if client_has(request_headers, &entity_tag) {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    (headers, mark.data).into_response()
}

/// The deployment's mark. Needs no session: the sign-in page shows it. 404 while the stock mark applies,
/// so a page falls back to its own.
pub async fn mark(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Response> {
    let mark = branding::mark(&state.database)
        .await?
        .ok_or(siphon_pbx_core::Error::NotFound("brand mark"))?;
    Ok(mark_response(mark, &headers))
}

/// The brand as the operator's Branding page reads it: what is set, and the stock brand to go back to.
#[derive(Serialize)]
pub struct BrandingView {
    #[serde(flatten)]
    brand: Brand,
    defaults: BrandSettings,
}

impl From<Brand> for BrandingView {
    fn from(brand: Brand) -> Self {
        Self {
            brand,
            defaults: BrandSettings::stock(),
        }
    }
}

/// The brand, or the stock one while none is set.
pub async fn operator_get(
    State(state): State<AppState>,
    _operator: CurrentOperator,
) -> ApiResult<Json<BrandingView>> {
    Ok(Json(branding::get(&state.database).await?.into()))
}

/// Set the name, colours, SIP product and whether organisations see the release. The mark is kept.
pub async fn operator_set(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<BrandSettings>,
) -> ApiResult<Json<BrandingView>> {
    Ok(Json(
        branding::save(&state.database, &operator, &body)
            .await?
            .into(),
    ))
}

/// Set the mark from the raw body. Its type is read from the bytes; the Content-Type sent is not asked.
pub async fn operator_set_mark(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    body: Bytes,
) -> ApiResult<Json<BrandingView>> {
    Ok(Json(
        branding::set_mark(&state.database, &operator, &body)
            .await?
            .into(),
    ))
}

/// Go back to the stock mark.
pub async fn operator_clear_mark(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<Json<BrandingView>> {
    Ok(Json(
        branding::clear_mark(&state.database, &operator)
            .await?
            .into(),
    ))
}
