//! What a session may reach while it is restricted to enrolling a second factor.
//!
//! When a deployment or an organisation requires a second factor of an account that has none and its grace
//! has run out, its session is *enrolment only* ([`siphon_pbx_core::second_factor_policy`]): it reaches the
//! routes in [`ORGANISATION_ROUTES`] (at an organisation's hostname) or [`OPERATOR_ROUTES`] (at the operator
//! address) and nothing else, and every other route answers 403 `second_factor_enrolment_required`. The
//! check is in the one place every handler's extractor resolves the session through
//! ([`crate::session`]), so a handler cannot forget it.
//!
//! The tables are the whole decision, and a test reads the router's own source: a route named here that the
//! router no longer mounts fails it, so a renamed route cannot silently lock accounts out of enrolling.
//! They hold what enrolling takes: who the session is, signing out, the factor's status, setting an
//! authenticator app up and confirming it, its recovery codes, and the passkeys to list and add. Not turning
//! a factor off, deleting a passkey, changing a password or anything else of the account.
//!
//! API tokens, operator tokens and SIP are not sessions and never come here.

use axum::http::StatusCode;

use crate::error::ApiError;

/// The prefix the API is mounted under, which a matched path carries and the tables do not.
const MOUNT: &str = "/api/v1";

/// A route an enrolment-only session may reach: its method and its path as the router writes it.
type Route = (&'static str, &'static str);

/// What an enrolment-only session reaches at an organisation's hostname.
pub const ORGANISATION_ROUTES: &[Route] = &[
    ("GET", "/session"),
    ("DELETE", "/session"),
    ("GET", "/session/second-factor"),
    ("POST", "/session/second-factor/enrolment"),
    ("POST", "/session/second-factor/enrolment/confirm"),
    ("POST", "/session/second-factor/recovery-codes"),
    ("GET", "/session/passkeys"),
    ("POST", "/session/passkeys"),
    ("POST", "/session/passkeys/registration"),
];

/// What an enrolment-only session reaches at the operator address.
pub const OPERATOR_ROUTES: &[Route] = &[
    ("GET", "/operator/session"),
    ("DELETE", "/operator/session"),
    ("GET", "/operator/session/second-factor"),
    ("POST", "/operator/session/second-factor/enrolment"),
    ("POST", "/operator/session/second-factor/enrolment/confirm"),
    ("POST", "/operator/session/second-factor/recovery-codes"),
    ("GET", "/operator/session/passkeys"),
    ("POST", "/operator/session/passkeys"),
    ("POST", "/operator/session/passkeys/registration"),
];

fn listed(routes: &[Route], method: &str, matched_path: Option<&str>) -> bool {
    let Some(path) = matched_path else {
        // A request that matched no route is not one of these; refused, never let through.
        return false;
    };
    let path = path.strip_prefix(MOUNT).unwrap_or(path);
    routes
        .iter()
        .any(|(allowed_method, allowed_path)| *allowed_method == method && *allowed_path == path)
}

/// Whether an enrolment-only organisation session may make `method` to the route the router matched.
pub fn organisation_allows(method: &str, matched_path: Option<&str>) -> bool {
    listed(ORGANISATION_ROUTES, method, matched_path)
}

/// Whether an enrolment-only operator session may make `method` to the route the router matched.
pub fn operator_allows(method: &str, matched_path: Option<&str>) -> bool {
    listed(OPERATOR_ROUTES, method, matched_path)
}

/// The answer to an enrolment-only session reaching any other route. 403, never 401: the session is good,
/// and the console must not sign anybody out over it; the code tells it to show the enrolment screen.
pub fn enrolment_required() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "second_factor_enrolment_required",
        "a second factor is required: set up an authenticator app or a passkey to continue",
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// Every `(method, path)` the router mounts, read from the router's own source as the operator access
    /// table's test reads it: each `.route(` call's path and the method routers chained on it.
    fn mounted_routes() -> BTreeSet<(String, String)> {
        let source = include_str!("lib.rs");
        let mut mounted = BTreeSet::new();
        for chunk in source.split(".route(").skip(1) {
            let Some(path) = chunk.split('"').nth(1).filter(|path| path.starts_with('/')) else {
                continue;
            };
            let body = chunk.split(".route(").next().unwrap_or(chunk);
            for (word, method) in [
                ("get(", "GET"),
                ("post(", "POST"),
                ("put(", "PUT"),
                ("delete(", "DELETE"),
            ] {
                let named = body.match_indices(word).any(|(at, _)| {
                    at == 0 || matches!(body.as_bytes()[at - 1], b'.' | b'(' | b' ' | b'\n' | b',')
                });
                if named {
                    mounted.insert((method.to_owned(), path.to_owned()));
                }
            }
        }
        mounted
    }

    #[test]
    fn every_route_an_enrolment_only_session_may_reach_is_one_the_router_mounts() {
        let mounted = mounted_routes();
        // A positive control on the reader itself: it finds routes, including a chained method router.
        assert!(mounted.len() > 200, "{}", mounted.len());
        for expected in [
            ("DELETE", "/session"),
            ("POST", "/session/passkeys"),
            ("DELETE", "/operator/session/second-factor"),
        ] {
            assert!(
                mounted.contains(&(expected.0.to_owned(), expected.1.to_owned())),
                "the reader missed {expected:?}"
            );
        }
        for (method, path) in ORGANISATION_ROUTES.iter().chain(OPERATOR_ROUTES) {
            assert!(
                mounted.contains(&((*method).to_owned(), (*path).to_owned())),
                "{method} {path} is not a route the router mounts, so enrolling could be locked out"
            );
        }
    }

    #[test]
    fn the_two_tables_hold_each_site_s_routes_and_no_other() {
        assert!(
            ORGANISATION_ROUTES
                .iter()
                .all(|(_, path)| path.starts_with("/session"))
        );
        assert!(
            OPERATOR_ROUTES
                .iter()
                .all(|(_, path)| path.starts_with("/operator/session"))
        );
        for table in [ORGANISATION_ROUTES, OPERATOR_ROUTES] {
            let distinct: BTreeSet<_> = table.iter().collect();
            assert_eq!(distinct.len(), table.len(), "a route is in a table twice");
        }
    }

    #[test]
    fn enrolling_is_reachable_and_the_rest_of_the_account_and_everything_else_is_not() {
        // The routes enrolling takes, as the router matches them (under the mount).
        for (method, path) in [
            ("GET", "/api/v1/session"),
            ("DELETE", "/api/v1/session"),
            ("GET", "/api/v1/session/second-factor"),
            ("POST", "/api/v1/session/second-factor/enrolment"),
            ("POST", "/api/v1/session/second-factor/enrolment/confirm"),
            ("POST", "/api/v1/session/passkeys/registration"),
        ] {
            assert!(organisation_allows(method, Some(path)), "{method} {path}");
        }
        for (method, path) in [
            ("GET", "/api/v1/operator/session"),
            (
                "POST",
                "/api/v1/operator/session/second-factor/enrolment/confirm",
            ),
        ] {
            assert!(operator_allows(method, Some(path)), "{method} {path}");
        }
        // Turning a factor off, deleting a passkey and every other route are refused, as is a method the
        // route does not list, a route of the other site and a request that matched no route.
        for (method, path) in [
            ("DELETE", "/api/v1/session/second-factor"),
            ("DELETE", "/api/v1/session/passkeys/{id}"),
            ("PUT", "/api/v1/session/password"),
            ("GET", "/api/v1/extensions"),
            ("POST", "/api/v1/session"),
            ("PUT", "/api/v1/session"),
            ("GET", "/api/v1/operator/session"),
        ] {
            assert!(!organisation_allows(method, Some(path)), "{method} {path}");
        }
        assert!(!organisation_allows("GET", None));
        assert!(!operator_allows("GET", None));
        assert!(!operator_allows("GET", Some("/api/v1/session")));
        assert!(!operator_allows(
            "DELETE",
            Some("/api/v1/operator/session/second-factor")
        ));
    }

    #[test]
    fn the_refusal_is_a_403_with_its_own_code() {
        let refusal = enrolment_required();
        assert_eq!(refusal.code(), "second_factor_enrolment_required");
        assert_eq!(refusal.status(), StatusCode::FORBIDDEN);
    }
}
