//! `/brand/{kind}` and `/operator/branding`: the deployment's brand, read by every page and set by an
//! operator.
//!
//! The brand's files (its mark, logos, favicons and fonts) are uploaded by an operator, and an SVG can
//! carry script. Each is served so that none can run even when it is opened on its own rather than shown in
//! an `<img>`: a sandboxing content security policy that allows nothing but inline style, `nosniff`, and
//! the type read from its own bytes when it was stored, never the type the uploader claimed.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::branding::{self, Asset, AssetKind, Brand, BrandSettings};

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

/// The body limit of any of the brand's files: the largest font and the same room. An image past its own
/// smaller limit is refused by the size check, which names it.
pub const MAX_ASSET_UPLOAD_BYTES: usize = branding::MAX_FONT_BYTES + 16 * 1024;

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

/// One of the brand's files as a response: its own type, its digest as the entity tag, revalidated before
/// each use, and the headers that keep a script in it from running.
pub(crate) fn mark_response(mark: Asset, request_headers: &HeaderMap) -> Response {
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

/// The kind a path names, or the 404 a kind nobody serves gets: the same answer as a kind not set.
fn kind_of(kind: &str) -> ApiResult<AssetKind> {
    AssetKind::parse(kind).ok_or_else(|| siphon_pbx_core::Error::NotFound("brand asset").into())
}

/// One of the deployment's files: `mark`, `logo_light`, `logo_dark`, `favicon`, `favicon_dark`,
/// `font_body` or `font_display`. Needs no session: the sign-in page shows them. 404 while it is not set,
/// so a page falls back to its own.
pub async fn asset(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let asset = branding::asset(&state.database, kind_of(&kind)?)
        .await?
        .ok_or(siphon_pbx_core::Error::NotFound("brand asset"))?;
    Ok(mark_response(asset, &headers))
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

/// Set one of the brand's files from the raw body. Its type is read from the bytes and must be one its kind
/// takes; the Content-Type sent is not asked.
pub async fn operator_set_asset(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(kind): Path<String>,
    body: Bytes,
) -> ApiResult<Json<BrandingView>> {
    let kind = kind_of(&kind)?;
    Ok(Json(
        branding::set_asset(&state.database, &operator, kind, &body)
            .await?
            .into(),
    ))
}

/// Remove one of the brand's files.
pub async fn operator_clear_asset(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(kind): Path<String>,
) -> ApiResult<Json<BrandingView>> {
    let kind = kind_of(&kind)?;
    Ok(Json(
        branding::clear_asset(&state.database, &operator, kind)
            .await?
            .into(),
    ))
}
