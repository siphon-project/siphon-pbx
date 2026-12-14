//! Provisioning links: issuing one for an extension, and the link itself.
//!
//! Two routes with two very different callers. An administrator asks for a link through the API
//! with their session, and gets back the URL and the scheme link that hands it straight to
//! Linphone. The phone then fetches that URL with no session at all — it is the token that
//! authorises it, once.
//!
//! What comes back is the URL, not a picture of it. Drawing the QR code belongs to whoever shows
//! the link: the console encodes it in the browser with the encoder it already has for the
//! two-step enrolment code, exactly as that flow does.
//!
//! The link route is not under `/api/v1`: a phone follows a URL, it does not speak our API, and the
//! shorter the URL the coarser the QR code's modules and the easier it is to read off a screen. It
//! is still resolved to a site like everything else, so a token only works on the hostnames of the
//! organisation it was issued for.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, ORIGIN};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::{linphone, provisioning};
use siphon_pbx_flow::ids::ExtensionId;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::forwarded_prefix::LinkPrefix;
use crate::section;
use crate::session::HandlingASecret;
use crate::site::{RequestHost, TenantSite};

/// Where a provisioning link lives, under the organisation's own hostname.
pub const PROVISIONING_PATH: &str = "/provision";

/// The scheme that hands a provisioning URL to Linphone rather than to a browser.
const LINPHONE_SCHEME: &str = "linphone-config://";

/// A link just issued, as the console shows it. No `Debug`: the URL carries the token, and a
/// credential that can be printed ends up in a log.
#[derive(Serialize)]
pub struct IssuedLink {
    /// The URL that returns the phone's configuration, once.
    url: String,
    /// The same URL behind the scheme that opens Linphone with it, for tapping on a phone.
    linphone_url: String,
    /// When it stops working, whether or not it has been used.
    expires_at: jiff::Timestamp,
}

/// Issue a provisioning link for an extension, on the hostname the administrator is using.
pub async fn issue(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::Extensions>,
    RequestHost(host): RequestHost,
    LinkPrefix(prefix): LinkPrefix,
    Path(number): Path<String>,
) -> ApiResult<Json<IssuedLink>> {
    let number = ExtensionId::from(number);
    let link = provisioning::issue(&state.database, &user, &user.tenant_id, &number).await?;
    let url = state.public_address.link(
        &host,
        &format!("{prefix}{PROVISIONING_PATH}/{}", link.token),
    );
    Ok(Json(IssuedLink {
        linphone_url: format!("{LINPHONE_SCHEME}{url}"),
        expires_at: link.expires_at,
        url,
    }))
}

/// Spend a provisioning link and answer with the phone's configuration.
///
/// A request carrying an `Origin` is refused, as on the other routes no browser page has business
/// calling: following the link is a navigation, which carries none, so this costs a phone nothing
/// and stops a page on another site from quietly spending somebody's link.
pub async fn fetch(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    if headers.contains_key(ORIGIN) {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "a provisioning link is followed by a phone, not fetched by a page",
        )
        .into_response();
    }
    let profile = match provisioning::redeem(&state.database, &tenant, &token).await {
        Ok(profile) => profile,
        // The same answer whether the token is wrong, used, expired or another organisation's.
        Err(error) => return ApiError::from(error).into_response(),
    };
    (
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static(linphone::CONTENT_TYPE),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        linphone::document(&profile),
    )
        .into_response()
}
