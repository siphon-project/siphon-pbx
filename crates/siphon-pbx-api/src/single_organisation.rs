//! Single-organisation mode: one deployment serving exactly one organisation, for an install embedded in
//! another product's interface behind that product's own reverse proxy, where the Host header is whatever
//! the proxy says and an organisation has no hostnames of its own.
//!
//! The site of every request is then the organisation's (see `site::resolve`), and what exists only to
//! give an organisation hostnames, or to let people in by a link, is not served: it answers as a route that
//! does not exist. That is this module's [`gate`], on the API only when the mode is on. The operator's
//! console is among what is not served, but the operator's API is: a request presenting an operator token to
//! a route a token may use is the operator's, as it is at the operator address.
//!
//! The same lists decide the UI's paths (`ui::serve`) and the certificate gate the TLS proxy asks, which is
//! not mounted at all (`metrics::router`).

use axum::extract::{MatchedPath, Request};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::error::ApiError;
use crate::operator_access::{self, Access};

/// Where the API is mounted, which a matched path carries.
const MOUNT: &str = "/api/v1";

/// Routes of the organisation's own API that let somebody in by a link: an invite to set the first
/// administrator up, one to join, an operator's one-time way in, and an administrator's invites. As the
/// router writes them, under `/api/v1`.
const LINKS: &[&str] = &[
    "/setup",
    "/setup/invite",
    "/join",
    "/join/invite",
    "/view",
    "/users/invites",
    "/users/invites/{id}",
];

/// Routes of the operator's API a token may use that only make sense where an organisation has hostnames or
/// is let in by a link: giving and taking a hostname, issuing an invite, Teams (which needs a certificate
/// per hostname) and Arnacon (refused with it at load, so nothing there to read), as the router writes them.
const OPERATOR_NEEDING_HOSTNAMES: &[(&str, &str)] = &[
    ("POST", "/operator/organisations/{id}/hostnames"),
    (
        "DELETE",
        "/operator/organisations/{id}/hostnames/{hostname}",
    ),
    ("POST", "/operator/organisations/{id}/invite"),
    ("GET", "/operator/teams"),
    ("GET", "/operator/arnacon"),
    ("PUT", "/operator/organisations/{id}/teams-label"),
    ("DELETE", "/operator/organisations/{id}/teams-label"),
];

/// Whether `path` (as the router matched it, with the mount) is the operator's API.
fn is_operator(path: &str) -> bool {
    path.strip_prefix(MOUNT)
        .is_some_and(|rest| rest == "/operator" || rest.starts_with("/operator/"))
}

/// Whether a request to `path` with `method` (the matched path, under the mount) is served in
/// single-organisation mode. `with_token` is whether it presents a bearer credential.
///
/// The operator's API is served to a token only, on a route the token table opens to tokens; the console's
/// sessions, sign-in, setup, invites, passkeys and everything else the operator does by hand answer as a route
/// that is not there.
fn served(method: &Method, path: &str, with_token: bool) -> bool {
    let route = path.strip_prefix(MOUNT).unwrap_or(path);
    if LINKS.contains(&route) {
        return false;
    }
    if !is_operator(path) {
        return true;
    }
    with_token
        && matches!(
            operator_access::access(method.as_str(), path),
            Access::Token(_)
        )
        && !OPERATOR_NEEDING_HOSTNAMES
            .iter()
            .any(|(refused, template)| *refused == method.as_str() && *template == route)
}

/// Whether a request carries what makes it the operator's in this mode: a bearer credential on the
/// operator's API. The credential is still checked by the route, as it is anywhere.
pub(crate) fn is_the_operators(path: &str, headers: &axum::http::HeaderMap) -> bool {
    path.starts_with("/operator") && operator_access::bearer(headers).is_some()
}

/// Whether the UI serves `path` (no leading slash): not the operator's console, and not the pages a link
/// opens. Everything else is the organisation's own app.
pub(crate) fn ui_is_served(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("");
    !matches!(first, "operator" | "setup" | "join" | "view")
}

/// Answer what is not served as a route that does not exist: the API's own 404 for an unknown path.
pub(crate) async fn gate(request: Request, next: Next) -> Response {
    let matched = request
        .extensions()
        .get::<MatchedPath>()
        .map(|matched| matched.as_str().to_owned());
    let Some(matched) = matched else {
        // No route matched: the API's own fallback answers it.
        return next.run(request).await;
    };
    let with_token = operator_access::bearer(request.headers()).is_some();
    if served(request.method(), &matched, with_token) {
        next.run(request).await
    } else {
        ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such endpoint").into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_organisations_own_routes_are_served() {
        for path in [
            "/api/v1/status",
            "/api/v1/session",
            "/api/v1/flows",
            "/api/v1/openapi.json",
        ] {
            assert!(served(&Method::GET, path, false), "{path}");
        }
    }

    #[test]
    fn the_pages_a_link_opens_are_not_served() {
        for path in LINKS {
            let full = format!("{MOUNT}{path}");
            assert!(!served(&Method::POST, &full, false), "{full}");
            assert!(!served(&Method::POST, &full, true), "{full}");
        }
    }

    #[test]
    fn the_operators_api_is_served_to_a_token_on_a_route_a_token_may_use() {
        let listing = "/api/v1/operator/organisations";
        assert!(served(&Method::GET, listing, true));
        // The positive control's negative: no token, no operator API.
        assert!(!served(&Method::GET, listing, false));
        // A route that is the console's alone is not a token's, with or without one.
        for path in [
            "/api/v1/operator/session",
            "/api/v1/operator/setup",
            "/api/v1/operator/operators/invite",
            "/api/v1/operator/security/certificate",
        ] {
            assert!(!served(&Method::POST, path, true), "{path}");
            assert!(!served(&Method::GET, path, true), "{path}");
        }
    }

    #[test]
    fn what_gives_an_organisation_hostnames_is_not_served_even_to_a_token() {
        for (method, path) in OPERATOR_NEEDING_HOSTNAMES {
            let full = format!("{MOUNT}{path}");
            let method = Method::from_bytes(method.as_bytes()).expect("a method");
            assert!(!served(&method, &full, true), "{full}");
        }
    }

    #[test]
    fn the_console_and_the_link_pages_are_not_in_the_ui_and_the_app_is() {
        for path in [
            "operator",
            "operator/organisations",
            "setup",
            "join",
            "view",
        ] {
            assert!(!ui_is_served(path), "{path}");
        }
        for path in ["", "flows", "sign-in", "settings/access", "assets/app.js"] {
            assert!(ui_is_served(path), "{path}");
        }
    }

    #[test]
    fn a_bearer_on_the_operators_api_is_the_operators() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_static("Bearer spo_abc"),
        );
        assert!(is_the_operators("/operator/organisations", &headers));
        assert!(!is_the_operators("/flows", &headers));
        assert!(!is_the_operators(
            "/operator/organisations",
            &axum::http::HeaderMap::new()
        ));
    }
}
