//! Sign-in by a trusted reverse proxy, as the API sees it (see [`siphon_pbx_core::trusted_proxy`] for what
//! the identity headers mean).
//!
//! When the deployment names a trusted proxy, **every** organisation request is decided here and nowhere
//! else: a request that connected from one of the proxy's networks and carries its secret is the user its
//! identity headers name; any other request is 401, whatever cookies or identity headers it carries. No
//! session cookie of siphon-pbx's own is read or set: the proxy owns the session. The routes that sign in
//! some other way, end a session, or change how an account signs in are refused by [`gate`], with a code of
//! their own, so the page can tell "not here" from a broken session.
//!
//! `X-Requested-With` is still required of a changing request, as anywhere: the proxy passes it on from the
//! page, and it still protects the page's own origin.

use std::net::SocketAddr;

use axum::extract::{ConnectInfo, MatchedPath, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::sessions::SessionUser;
use siphon_pbx_core::trusted_proxy::{self, Identity, Refusal, TrustedProxy};

use crate::AppState;
use crate::error::ApiError;

/// The header the proxy's secret travels in.
pub const SECRET: &str = "x-siphon-pbx-proxy-secret";
/// The proxy's stable id for the person.
pub const USER: &str = "x-siphon-pbx-user";
/// Their name, percent-encoded UTF-8.
pub const USER_NAME: &str = "x-siphon-pbx-user-name";
/// Their e-mail address.
pub const USER_EMAIL: &str = "x-siphon-pbx-user-email";
/// `administrator` or `member`.
pub const ROLE: &str = "x-siphon-pbx-role";
/// Comma-separated groups, each percent-encoded UTF-8.
pub const GROUPS: &str = "x-siphon-pbx-groups";

/// Where the API is mounted, which a matched path carries.
const MOUNT: &str = "/api/v1";

/// Routes refused while the proxy signs people in, as the router writes them under `/api/v1`, with the method
/// (`*` for every method the route has): signing in by password, passkey or identity provider, signing out,
/// and everything about an account's own way in, none of which an account made by the proxy has. The name is
/// among them because the proxy's header sets it on every request.
const SIGN_IN_ROUTES: &[(&str, &str)] = &[
    ("POST", "/session"),
    ("DELETE", "/session"),
    ("*", "/session/password"),
    ("*", "/session/name"),
    ("*", "/session/identity-provider"),
    ("*", "/session/identity-provider/link/start"),
    ("*", "/session/identity-provider/link"),
    ("*", "/session/second-factor"),
    ("*", "/session/second-factor/enrolment"),
    ("*", "/session/second-factor/enrolment/confirm"),
    ("*", "/session/second-factor/recovery-codes"),
    ("*", "/session/passkeys"),
    ("*", "/session/passkeys/registration"),
    ("*", "/session/passkeys/{id}"),
    ("*", "/session/passkey/options"),
    ("*", "/session/passkey"),
    ("*", "/session/oidc/start"),
    ("*", "/session/oidc/callback"),
];

/// Whether a request to `path` (as the router matched it, with the mount) with `method` is refused while the
/// proxy signs people in.
fn refused(method: &str, path: &str) -> bool {
    let route = path.strip_prefix(MOUNT).unwrap_or(path);
    SIGN_IN_ROUTES
        .iter()
        .any(|(refused, template)| *template == route && (*refused == "*" || *refused == method))
}

/// The answer to a route refused while the proxy signs people in. 403, never 401, so the page does not read
/// it as a session that ended.
fn signed_in_by_proxy() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "signed_in_by_proxy",
        "this deployment is signed in to through the product it is embedded in: signing in, signing out and an account's own way in are managed there",
    )
}

/// Refuse what [`SIGN_IN_ROUTES`] lists. Mounted on the API only when a trusted proxy is configured.
pub(crate) async fn gate(request: Request, next: Next) -> Response {
    let refuse = request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|matched| refused(request.method().as_str(), matched.as_str()));
    if refuse {
        signed_in_by_proxy().into_response()
    } else {
        next.run(request).await
    }
}

/// A header as text, `None` when absent. A value that is not visible ASCII cannot be one of the identity
/// headers and is refused naming it.
fn text<'a>(
    headers: &'a HeaderMap,
    name: &str,
    shown: &'static str,
) -> Result<Option<&'a str>, Refusal> {
    match headers.get(name) {
        None => Ok(None),
        Some(value) => value
            .to_str()
            .map(Some)
            .map_err(|_| Refusal::Invalid(shown)),
    }
}

/// The identity headers of a request the proxy sent, checked and decoded. Several `X-Siphon-Pbx-Groups` lines
/// are one list, in the order they arrived (RFC 9110 section 5.3).
fn identity(headers: &HeaderMap) -> Result<Identity, Refusal> {
    let mut groups = Vec::new();
    for value in headers.get_all(GROUPS) {
        groups.push(
            value
                .to_str()
                .map_err(|_| Refusal::Invalid("X-Siphon-Pbx-Groups"))?,
        );
    }
    let groups = groups.join(",");
    Identity::parse(
        text(headers, USER, "X-Siphon-Pbx-User")?,
        text(headers, USER_NAME, "X-Siphon-Pbx-User-Name")?,
        text(headers, USER_EMAIL, "X-Siphon-Pbx-User-Email")?,
        text(headers, ROLE, "X-Siphon-Pbx-Role")?,
        Some(groups.as_str()),
    )
}

/// The answer to identity headers that name nobody who may be let in. No user is 401, as any request with
/// nobody signed in; the rest are the proxy's mistakes, logged as errors since nobody but its owner can fix
/// them, and answered 403 with a code saying which.
fn refusal(refusal: Refusal, tenant: &TenantId, path: &str) -> ApiError {
    if refusal == Refusal::NoUser {
        return ApiError::unauthorized();
    }
    tracing::error!(
        organisation = %tenant,
        path,
        code = refusal.code(),
        "the trusted proxy's identity headers were refused: {}",
        refusal.message()
    );
    ApiError::new(StatusCode::FORBIDDEN, refusal.code(), refusal.message())
}

/// Who a request to `tenant` is, when the deployment names a trusted proxy: the user its identity headers
/// name if it is the proxy's, created or brought up to date as they say; 401 otherwise.
pub(crate) async fn user(
    parts: &Parts,
    state: &AppState,
    proxy: &TrustedProxy,
    tenant: &TenantId,
) -> Result<SessionUser, ApiError> {
    // The server is always served with the connecting address, as the client address needs it too; without
    // it nobody could be told to be the proxy, which is a fault in how the server was started.
    let Some(ConnectInfo(peer)) = parts.extensions.get::<ConnectInfo<SocketAddr>>() else {
        tracing::error!(
            path = parts.uri.path(),
            "the HTTP server was started without the connecting address, so no request can be told to be the trusted proxy's"
        );
        return Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "internal error",
        ));
    };
    let presented = parts.headers.get(SECRET).map(|value| value.as_bytes());
    if !proxy.admits(peer.ip(), presented) {
        return Err(ApiError::unauthorized());
    }
    let identity =
        identity(&parts.headers).map_err(|why| refusal(why, tenant, parts.uri.path()))?;
    trusted_proxy::resolve(&state.database, tenant, &identity)
        .await?
        .map_err(|why| refusal(why, tenant, parts.uri.path()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn signing_in_signing_out_and_an_accounts_own_way_in_are_refused() {
        for (method, route) in SIGN_IN_ROUTES {
            let method = if *method == "*" { "PUT" } else { method };
            assert!(
                refused(method, &format!("{MOUNT}{route}")),
                "{method} {route}"
            );
        }
        // The positive control: who is signed in, the organisation's own routes, and a language choice stay.
        for (method, path) in [
            ("GET", "/api/v1/session"),
            ("PUT", "/api/v1/session/locale"),
            ("PUT", "/api/v1/session/spoken-language"),
            ("GET", "/api/v1/session/methods"),
            ("GET", "/api/v1/flows"),
            ("PUT", "/api/v1/group-mappings"),
        ] {
            assert!(!refused(method, path), "{method} {path}");
        }
    }

    #[test]
    fn the_refusal_is_a_403_with_its_own_code() {
        let error = signed_in_by_proxy();
        assert_eq!(error.status(), StatusCode::FORBIDDEN);
        assert_eq!(error.code(), "signed_in_by_proxy");
    }

    #[test]
    fn identity_headers_are_read_with_every_groups_line() {
        let mut headers = HeaderMap::new();
        headers.insert(USER, HeaderValue::from_static("local:admin"));
        headers.insert(USER_NAME, HeaderValue::from_static("Jos%C3%A9"));
        headers.insert(
            USER_EMAIL,
            HeaderValue::from_static("admin@pbx.example.invalid"),
        );
        headers.insert(ROLE, HeaderValue::from_static("administrator"));
        headers.append(GROUPS, HeaderValue::from_static("Sales%2C%20North"));
        headers.append(GROUPS, HeaderValue::from_static("support"));
        let read = identity(&headers).expect("valid");
        assert_eq!(read.name, "José");
        assert_eq!(read.groups, ["Sales, North", "support"]);

        // A value past visible ASCII cannot be read as text, and is refused naming the header.
        headers.insert(
            USER_NAME,
            HeaderValue::from_bytes("Jos\u{e9}".as_bytes()).expect("opaque bytes"),
        );
        assert_eq!(
            identity(&headers),
            Err(Refusal::Invalid("X-Siphon-Pbx-User-Name"))
        );
    }
}
